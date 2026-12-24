#[test]
fn fails_with_no_arguments() {
    assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .assert()
        .failure();
}

#[test]
fn verify_help() {
    assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .arg("--help")
        .assert()
        .success();
}

#[test]
fn verify_install_help() {
    assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .args(["install", "--help"])
        .assert()
        .success();
}

#[test]
fn verify_update_help() {
    assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .args(["update", "--help"])
        .assert()
        .success();
}

#[test]
fn verify_uninstall_help() {
    assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .args(["uninstall", "--help"])
        .assert()
        .success();
}

/// Runs `espup install` in an empty home, for a version without `x86_64-apple-darwin` builds.
fn install_on_unsupported_host(home: &std::path::Path, target: &str) -> String {
    let output = assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .args(["install", "-d", "x86_64-apple-darwin", "-t", target])
        .args(["-v", "1.91.0.0", "--skip-version-parse"])
        .env("HOME", home)
        .env("RUSTUP_HOME", home.join("rustup"))
        .env("CARGO_HOME", home.join("cargo"))
        // Without rustup, installations that are not rejected earlier fail before any change.
        .env("PATH", home)
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(!home.join("rustup").exists());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn unsupported_host_is_rejected_before_installing() {
    let home = tempfile::tempdir().unwrap();
    let stderr = install_on_unsupported_host(home.path(), "esp32");
    assert!(stderr.contains("unsupported_host_version"), "{stderr}");
}

#[test]
fn riscv_targets_do_not_need_xtensa_rust_for_the_host() {
    let home = tempfile::tempdir().unwrap();
    let stderr = install_on_unsupported_host(home.path(), "esp32c3");
    assert!(stderr.contains("missing_rust"), "{stderr}");
}

/// Runs `espup` with a home directory and a `rustup` stub that always succeeds.
#[cfg(unix)]
fn espup_in(home: &std::path::Path, args: &[&str]) -> String {
    use std::os::unix::fs::PermissionsExt;

    let bin = home.join("bin");
    let rustup = bin.join("rustup");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(&rustup, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
        .args(args)
        .env_remove("ESPUP_EXPORT_FILE")
        .env("HOME", home)
        .env("RUSTUP_HOME", home.join(".rustup"))
        .env("CARGO_HOME", home.join(".cargo"))
        .env("PATH", bin)
        .assert()
        .success()
        .get_output()
        .clone();
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(unix)]
#[test]
fn riscv_install_keeps_an_existing_export_file() {
    let home = tempfile::tempdir().unwrap();
    let export_file = home.path().join("export-esp.sh");
    // An explicit version doesn't need to be looked up on GitHub.
    let args = [
        "install",
        "-t",
        "esp32c3",
        "-v",
        "1.90.0.0",
        "--skip-version-parse",
    ];

    // Scripts may source the file unconditionally, so it is created even if it is empty.
    let stdout = espup_in(home.path(), &args);
    assert_eq!(std::fs::read_to_string(&export_file).unwrap(), "");
    assert!(!stdout.contains("export-esp.sh"), "{stdout}");

    std::fs::write(&export_file, "export TEST=1\n").unwrap();
    let stdout = espup_in(home.path(), &args);
    assert_eq!(
        std::fs::read_to_string(&export_file).unwrap(),
        "export TEST=1\n"
    );
    assert!(stdout.contains("was not modified"), "{stdout}");
    assert!(!stdout.contains("To get started"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn uninstall_keeps_the_clang_link_of_another_toolchain() {
    let home = tempfile::tempdir().unwrap();
    let toolchains = home.path().join(".rustup/toolchains");
    let clang = "xtensa-esp32-elf-clang/esp-20.1.1_20250829/esp-clang/lib";
    for name in ["esp", "b"] {
        std::fs::create_dir_all(toolchains.join(name).join(clang)).unwrap();
    }
    let espup_dir = home.path().join(".espup");
    let link = espup_dir.join("esp-clang");
    std::fs::create_dir(&espup_dir).unwrap();
    std::os::unix::fs::symlink(toolchains.join("esp").join(clang), &link).unwrap();

    espup_in(home.path(), &["uninstall", "-a", "b"]);
    assert!(!toolchains.join("b").exists());
    assert!(link.is_dir());

    espup_in(home.path(), &["uninstall", "-a", "esp"]);
    assert!(!toolchains.join("esp").exists());
    assert!(!espup_dir.exists());
}

#[cfg(unix)]
#[test]
fn install_only_replaces_the_clang_link_of_its_own_toolchain() {
    let home = tempfile::tempdir().unwrap();
    let toolchains = home.path().join(".rustup/toolchains");
    // Complete installations are reused, so nothing is downloaded.
    let create_llvm = |name: &str, version: &str| {
        let path = toolchains
            .join(name)
            .join("xtensa-esp32-elf-clang")
            .join(version);
        let lib = path.join("esp-clang/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(path.join(".espup-installed"), "").unwrap();
        lib
    };
    let install = |name: &str, rust_version: &str| {
        let host = "x86_64-unknown-linux-gnu";
        let toolchain = toolchains.join(name);
        std::fs::create_dir_all(toolchain.join("bin")).unwrap();
        std::fs::write(toolchain.join("bin/rustc"), "").unwrap();
        let marker = format!("{rust_version}-{host}");
        std::fs::write(toolchain.join(".espup-installed"), marker).unwrap();

        let mut args = vec!["install", "-a", name, "-t", "esp32", "--std", "-d", host];
        args.extend(["-v", rust_version, "--skip-version-parse"]);
        espup_in(home.path(), &args);
        std::fs::read_link(home.path().join(".espup/esp-clang")).unwrap()
    };
    let old = create_llvm("esp", "esp-19.1.2_20250225");
    let new = create_llvm("esp", "esp-20.1.1_20250829");
    let other = create_llvm("b", "esp-20.1.1_20250829");

    assert_eq!(install("esp", "1.88.0.0"), old);
    assert_eq!(install("b", "1.90.0.0"), old);
    assert_eq!(install("esp", "1.90.0.0"), new);

    std::fs::remove_dir_all(toolchains.join("esp")).unwrap();
    assert_eq!(install("b", "1.90.0.0"), other);
}

/// Creates the GCC and LLVM installations of a toolchain, which are reused by `install`.
#[cfg(unix)]
fn create_components(toolchain: &std::path::Path) {
    for (version, directory) in [
        ("xtensa-esp-elf/esp-15.2.0_20250920", "xtensa-esp-elf/bin"),
        ("riscv32-esp-elf/esp-15.2.0_20250920", "riscv32-esp-elf/bin"),
        (
            "xtensa-esp32-elf-clang/esp-20.1.1_20250829",
            "esp-clang/lib",
        ),
    ] {
        let version = toolchain.join(version);
        std::fs::create_dir_all(version.join(directory)).unwrap();
        std::fs::write(version.join(".espup-installed"), "").unwrap();
    }
}

#[cfg(unix)]
#[test]
fn riscv_gcc_install_keeps_the_xtensa_exports() {
    let home = tempfile::Builder::new()
        .prefix("espup home")
        .tempdir()
        .unwrap();
    let toolchains = home.path().join(".rustup/toolchains");
    create_components(&toolchains.join("esp"));
    create_components(&toolchains.join("b"));
    let path = |toolchain: &str, path: &str| {
        let path = toolchains.join(toolchain).join(path);
        assert!(path.is_dir());
        path.to_str().unwrap().to_string()
    };
    let xtensa = path(
        "esp",
        "xtensa-esp-elf/esp-15.2.0_20250920/xtensa-esp-elf/bin",
    );
    let llvm = path(
        "esp",
        "xtensa-esp32-elf-clang/esp-20.1.1_20250829/esp-clang/lib",
    );
    let riscv = "riscv32-esp-elf/esp-15.2.0_20250920/riscv32-esp-elf/bin";

    // As written by `espup install -t esp32`.
    let export_file = home.path().join("custom file.sh");
    std::fs::write(
        &export_file,
        format!("export LIBCLANG_PATH=\"{llvm}\"\nexport PATH=\"{xtensa}:$PATH\"\n"),
    )
    .unwrap();

    // Installs the RISC-V GCC, and returns the variables after sourcing the export file.
    let install = |name: &str| {
        let file = export_file.to_str().unwrap();
        let mut args = vec!["install", "-t", "esp32c3", "-r", "-a", name, "-f", file];
        args.extend(["-v", "1.90.0.0", "-k", "-c", "15.2.0_20250920"]);
        espup_in(home.path(), &args);
        let output = std::process::Command::new("/bin/sh")
            .args(["-euc", r#". "$1"; echo "${LIBCLANG_PATH-}|$PATH""#, "sh"])
            .arg(&export_file)
            .env_clear()
            .env("PATH", "original")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    // Installing again doesn't add anything.
    for _ in 0..2 {
        let riscv = path("esp", riscv);
        assert_eq!(
            install("esp"),
            format!("{llvm}|{riscv}:{xtensa}:original\n")
        );
    }
    // Another toolchain replaces everything.
    assert_eq!(install("b"), format!("|{}:original\n", path("b", riscv)));
}

#[cfg(unix)]
#[test]
fn uninstall_switches_the_clang_link_to_another_toolchain() {
    let home = tempfile::tempdir().unwrap();
    let toolchains = home.path().join(".rustup/toolchains");
    create_components(&toolchains.join("esp"));
    create_components(&toolchains.join("b"));
    let clang = "xtensa-esp32-elf-clang/esp-20.1.1_20250829/esp-clang/lib";
    let espup_dir = home.path().join(".espup");
    let link = espup_dir.join("esp-clang");
    std::fs::create_dir(&espup_dir).unwrap();
    std::os::unix::fs::symlink(toolchains.join("esp").join(clang), &link).unwrap();

    espup_in(home.path(), &["uninstall", "-a", "esp"]);
    assert!(!toolchains.join("esp").exists());
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        toolchains.join("b").join(clang)
    );

    espup_in(home.path(), &["uninstall", "-a", "b"]);
    assert!(!espup_dir.exists());
}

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

/// Runs `espup` with a home directory and stubs of `rustup` and `rustc`.
#[cfg(unix)]
fn espup_in(home: &std::path::Path, args: &[&str]) -> String {
    use std::os::unix::fs::PermissionsExt;

    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // `rustc` reports the installed Xtensa Rust version, so it isn't installed again.
    for (name, script) in [
        ("rustup", "#!/bin/sh\nexit 0\n"),
        ("rustc", "#!/bin/sh\necho 1.90.0.0\n"),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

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
fn install_keeps_the_exports_of_other_components() {
    let home = tempfile::Builder::new()
        .prefix("espup home")
        .tempdir()
        .unwrap();
    let toolchains = home.path().join(".rustup/toolchains");
    create_components(&toolchains.join("esp"));
    create_components(&toolchains.join("b"));
    let export_file = home.path().join("custom file.sh");
    // Returns the variables after installing and sourcing the export file.
    let install = |args: &[&str]| {
        let version = ["-v", "1.90.0.0", "-k", "-c", "15.2.0_20250920"];
        let file = ["-f", export_file.to_str().unwrap()];
        espup_in(
            home.path(),
            &[&["install"], args, &version[..], &file].concat(),
        );
        let output = std::process::Command::new("/bin/sh")
            .args(["-euc", r#". "$1"; echo "${LIBCLANG_PATH-}:$PATH""#, "sh"])
            .arg(&export_file)
            .env_clear()
            .env("PATH", "original")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .split(':')
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let path = |toolchain: &str, path: &str| {
        let path = toolchains.join(toolchain).join(path);
        assert!(path.is_dir());
        path.to_str().unwrap().to_string()
    };
    let xtensa = path(
        "esp",
        "xtensa-esp-elf/esp-15.2.0_20250920/xtensa-esp-elf/bin",
    );
    let riscv = path(
        "esp",
        "riscv32-esp-elf/esp-15.2.0_20250920/riscv32-esp-elf/bin",
    );
    let llvm = path(
        "esp",
        "xtensa-esp32-elf-clang/esp-20.1.1_20250829/esp-clang/lib",
    );
    let original = "original".to_string();

    let xtensa_only = [llvm.clone(), xtensa.clone(), original.clone()];
    assert_eq!(install(&["-t", "esp32"]), xtensa_only);
    let all = [
        llvm.clone(),
        riscv.clone(),
        xtensa.clone(),
        original.clone(),
    ];
    for _ in 0..2 {
        assert_eq!(install(&["-t", "esp32c3", "-r"]), all);
    }
    // `--std` doesn't install any GCC, but the existing ones are still available.
    assert_eq!(install(&["-t", "all", "--std"]), all);
    let all = [llvm, xtensa, riscv, original.clone()];
    for _ in 0..2 {
        assert_eq!(install(&["-t", "esp32"]), all);
    }

    // Another toolchain replaces everything.
    let riscv = path(
        "b",
        "riscv32-esp-elf/esp-15.2.0_20250920/riscv32-esp-elf/bin",
    );
    assert_eq!(
        install(&["-t", "esp32c3", "-r", "-a", "b"]),
        [String::new(), riscv, original]
    );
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

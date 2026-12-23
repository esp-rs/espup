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

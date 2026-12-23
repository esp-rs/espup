//! Checks when `espup update` removes the GCC versions that it replaces.
//!
//! Runs the binary in a temporary home with a fake `rustup`, where the current RISC-V GCC is
//! already installed, so nothing is downloaded.
#![cfg(unix)]

use espup::{
    host_triple::HostTriple,
    toolchain::gcc::{Gcc, RISCV_GCC},
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};
use tempfile::TempDir;

struct Home {
    dir: TempDir,
    current: PathBuf,
    old: PathBuf,
}

impl Home {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        fs::create_dir(home.join("bin")).unwrap();
        let rustup = home.join("bin/rustup");
        fs::write(&rustup, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&rustup, fs::Permissions::from_mode(0o755)).unwrap();

        let toolchain_dir = home.join(".rustup/toolchains/esp");
        let current = Gcc::new(RISCV_GCC, &HostTriple::default(), &toolchain_dir, None).path;
        let old = current.with_file_name("esp-14.2.0_20241119");
        for path in [&current, &old] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join(".espup-installed"), "").unwrap();
        }
        Self { dir, current, old }
    }

    /// Runs `espup` for a RISC-V target, returning whether it succeeded and its stdout.
    fn run(&self, args: &[&str]) -> (bool, String) {
        let home = self.dir.path();
        let output = assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"))
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", home.join("bin").display()),
            )
            .env("HOME", home)
            .env("RUSTUP_HOME", home.join(".rustup"))
            .env("CARGO_HOME", home.join(".cargo"))
            .args(args)
            .args(["-t", "esp32c3", "-v", "1.95.0.0", "-k"])
            .output()
            .unwrap();
        assert!(self.current.join(".espup-installed").is_file());
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
        )
    }
}

const MESSAGE: &str = "Old GCC or LLVM versions were removed";

#[test]
fn update_removes_them() {
    let home = Home::new();
    let (success, stdout) = home.run(&["update", "-r"]);
    assert!(success);
    assert!(stdout.contains(MESSAGE));
    assert!(!home.old.exists());

    let (success, stdout) = home.run(&["update", "-r"]);
    assert!(success);
    assert!(!stdout.contains(MESSAGE));
}

#[test]
fn they_are_kept_unless_updating_the_component() {
    let home = Home::new();
    for args in [
        &["install", "-r"][..],
        &["update", "-r", "--keep-old-versions"],
        &["update", "-r", "--std"],
        &["update"],
    ] {
        let (success, stdout) = home.run(args);
        assert!(success, "{args:?}");
        assert!(!stdout.contains(MESSAGE), "{args:?}");
        assert!(home.old.join(".espup-installed").is_file(), "{args:?}");
    }
}

#[test]
fn failed_update_keeps_them() {
    // The export file, written after installing every component, can't be created.
    let home = Home::new();
    symlink("missing/export", home.dir.path().join("export-esp.sh")).unwrap();
    assert!(!home.run(&["update", "-r"]).0);
    assert!(home.old.join(".espup-installed").is_file());

    // A component can't be installed.
    let home = Home::new();
    fs::write(
        home.dir.path().join("bin/rustup"),
        "#!/bin/sh\n[ $1 = --version ]\n",
    )
    .unwrap();
    assert!(!home.run(&["update", "-r"]).0);
    assert!(home.old.join(".espup-installed").is_file());
}

#[test]
fn failed_removal_does_not_fail_the_update() {
    let home = Home::new();
    let parent = home.old.parent().unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o555)).unwrap();
    let success = home.run(&["update", "-r"]).0;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(success);
}

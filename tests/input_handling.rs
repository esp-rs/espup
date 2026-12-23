//! Checks how the binary handles flags and names that have no effect.
//!
//! Every run uses a temporary home and stops before downloading anything.

use std::path::Path;

/// Runs `espup`, returning whether it succeeded and its logs.
fn espup(home: &Path, rust_log: Option<&str>, args: &[&str]) -> (bool, String) {
    let mut command = assert_cmd::Command::new(assert_cmd::cargo_bin!("espup"));
    command
        .args(args)
        .env("HOME", home)
        .env("RUSTUP_HOME", home.join("rustup"))
        .env("CARGO_HOME", home.join("cargo"))
        .env_remove("RUST_LOG")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    // Port 0 can't be reached, so the check for a new `espup` version fails without using the network.
    for proxy in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
        command.env(proxy, "http://127.0.0.1:0");
    }
    if let Some(rust_log) = rust_log {
        command.env("RUST_LOG", rust_log);
    }
    let output = command.output().unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn explicit_log_level_overrides_rust_log() {
    let home = tempfile::tempdir().unwrap();
    // Installations fail before any change, because the export file can't be a directory.
    let export_file = home.path().to_str().unwrap();
    for (args, info) in [
        (&["completions", "bash"][..], "Generating completions"),
        (&["install", "-f", export_file], "Installing the Espressif"),
        (&["update", "-f", export_file], "Updating the Espressif"),
        (&["uninstall"], "Uninstalling the Espressif"),
    ] {
        for (rust_log, log_level, expected) in [
            (None, None, true),
            (None, Some("error"), false),
            (Some("error"), None, false),
            (Some("espup=debug"), None, true),
            (Some("other=debug"), None, false),
            (Some("error"), Some("info"), true),
            (Some("debug"), Some("error"), false),
            // The default level also wins when it is explicit.
            (Some("espup=error"), Some("info"), true),
        ] {
            let mut args = args.to_vec();
            if let Some(log_level) = log_level {
                args.extend(["-l", log_level]);
            }
            let (_, logs) = espup(home.path(), rust_log, &args);
            assert_eq!(
                logs.contains(info),
                expected,
                "RUST_LOG={rust_log:?} {args:?}: {logs}"
            );
        }
    }
}

#[test]
fn std_warns_that_riscv_gcc_is_ignored() {
    let home = tempfile::tempdir().unwrap();
    // Installations fail before any change, because the export file can't be a directory.
    let export_file = home.path().to_str().unwrap();
    for subcommand in ["install", "update"] {
        for (flags, expected) in [
            (&["-r", "-s"][..], true),
            (&["--esp-riscv-gcc", "--std"], true),
            (&["-r"], false),
            (&["-s"], false),
        ] {
            let args = [&[subcommand, "-f", export_file], flags].concat();
            let (_, logs) = espup(home.path(), None, &args);
            assert_eq!(
                logs.contains("[warn]: Ignoring `-r/--esp-riscv-gcc`"),
                expected,
                "{args:?}: {logs}"
            );
        }
    }
}

#[test]
fn uninstall_reports_a_missing_toolchain() {
    const SUCCESS: &str = "Uninstallation successfully completed!";
    let home = tempfile::tempdir().unwrap();
    let toolchains = home.path().join("rustup").join("toolchains");
    std::fs::create_dir_all(toolchains.join("esp").join("bin")).unwrap();

    let missing = toolchains.join("missing");
    let (success, logs) = espup(home.path(), None, &["uninstall", "-a", "missing"]);
    assert!(success, "{logs}");
    assert!(
        logs.contains(&format!(
            "[warn]: Toolchain 'missing' was not found in '{}'",
            missing.display()
        )),
        "{logs}"
    );
    assert!(!logs.contains(SUCCESS), "{logs}");
    assert!(toolchains.join("esp").exists());

    let (success, logs) = espup(home.path(), None, &["uninstall"]);
    assert!(success, "{logs}");
    assert!(logs.contains(SUCCESS), "{logs}");
    assert!(!logs.contains("was not found"), "{logs}");
    assert!(!toolchains.join("esp").exists());
}

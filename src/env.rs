//! Environment variables set up and export file support.

use crate::error::Error;
use directories::BaseDirs;
use log::debug;
use std::{
    env,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};
#[cfg(windows)]
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
};

#[cfg(windows)]
const DEFAULT_EXPORT_FILE: &str = "export-esp.ps1";
#[cfg(not(windows))]
const DEFAULT_EXPORT_FILE: &str = "export-esp.sh";

#[cfg(windows)]
/// Sets an environment variable for the current user.
pub fn set_env_variable(key: &str, value: &str) -> Result<(), Error> {
    use std::ptr;
    use winapi::shared::minwindef::*;
    use winapi::um::winuser::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutA, WM_SETTINGCHANGE,
    };

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let environment_key = hkcu.open_subkey_with_flags("Environment", KEY_WRITE)?;
    environment_key.set_value(key, &value)?;

    // Tell other processes to update their environment
    #[allow(clippy::unnecessary_cast)]
    unsafe {
        SendMessageTimeoutA(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0 as WPARAM,
            c"Environment".as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG,
            5000,
            ptr::null_mut(),
        );
    }

    Ok(())
}

#[cfg(windows)]
/// Deletes an environment variable for the current user.
pub fn delete_env_variable(key: &str) -> Result<(), Error> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let environment = root.open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)?;

    let reg_value = environment.get_raw_value(key);
    if reg_value.is_err() {
        return Ok(());
    }

    unsafe {
        env::remove_var(key);
    }

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let environment_key = hkcu.open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)?;
    environment_key.delete_value(key)?;
    Ok(())
}

/// Deletes an environment variable for the current user if it points into `dir`.
///
/// The variables are shared by all the toolchains, so they can belong to another one.
#[cfg(windows)]
pub(crate) fn delete_env_variable_in(key: &str, dir: &Path) -> Result<(), Error> {
    let environment = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment")?;
    if points_into(&environment, key, dir) {
        delete_env_variable(key)?;
    } else {
        debug!(
            "Not deleting '{key}', which doesn't point into '{}'",
            dir.display()
        );
    }
    Ok(())
}

/// Checks if the value `key` of `environment` is a path in `dir`.
#[cfg(windows)]
fn points_into(environment: &RegKey, key: &str, dir: &Path) -> bool {
    environment
        .get_value::<String, _>(key)
        .is_ok_and(|path| is_in_windows_dir(&path, &dir.to_string_lossy()))
}

/// Checks if the Windows path `path` is `dir` or is inside of it.
///
/// Ignores the case and the kind of separators. Doesn't access the file system, so it returns
/// `false` for paths with `..`, which could be anywhere.
#[cfg(any(windows, test))]
fn is_in_windows_dir(path: &str, dir: &str) -> bool {
    let components = |path: &str| -> Vec<String> {
        path.split(['/', '\\'])
            .filter(|component| !component.is_empty() && *component != ".")
            .map(str::to_lowercase)
            .collect()
    };
    let (path, dir) = (components(path), components(dir));
    !dir.is_empty() && path.starts_with(&dir) && !path.iter().any(|component| component == "..")
}

/// Returns the absolute path to the export file, uses the DEFAULT_EXPORT_FILE if no arg is provided.
pub fn get_export_file(export_file: Option<PathBuf>) -> Result<PathBuf, Error> {
    if let Some(export_file) = export_file {
        if export_file.is_dir() {
            return Err(Error::InvalidDestination(export_file.display().to_string()));
        }
        if export_file.is_absolute() {
            Ok(export_file)
        } else {
            let current_dir = env::current_dir()?;
            Ok(current_dir.join(export_file))
        }
    } else {
        Ok(BaseDirs::new()
            .unwrap()
            .home_dir()
            .join(DEFAULT_EXPORT_FILE))
    }
}

/// Creates the export file with the necessary environment variables.
///
/// Without `exports`, an existing file is kept, as it may belong to another installation. A
/// missing file is still created, because scripts may source it unconditionally.
pub fn create_export_file(export_file: &PathBuf, exports: &[String]) -> Result<(), Error> {
    if exports.is_empty() && export_file.is_file() {
        debug!("Nothing to export, keeping the existing export file");
        return Ok(());
    }
    debug!("Creating export file");
    let mut file = File::create(export_file)?;
    for e in exports.iter() {
        #[cfg(windows)]
        let e = e.replace('/', r"\");
        file.write_all(e.as_bytes())?;
        file.write_all(b"\n")?;
    }

    Ok(())
}

#[cfg(windows)]
// Get the windows PATH variable out of the registry as a String.
pub fn get_windows_path_var() -> Result<String, Error> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu.open_subkey("Environment")?;
    let path: String = env.get_value("Path")?;
    Ok(path)
}

#[cfg(windows)]
/// Persists toolchain environment variables for the current Windows user.
pub fn set_env() -> Result<(), Error> {
    persist_windows_env(
        get_windows_path_var()?,
        |key| env::var(key).ok(),
        set_env_variable,
    )
}

// Keep registry writes injectable so persistence can be tested without changing the host.
#[cfg(any(windows, test))]
fn persist_windows_env(
    mut path: String,
    get_variable: impl Fn(&str) -> Option<String>,
    mut set_variable: impl FnMut(&str, &str) -> Result<(), Error>,
) -> Result<(), Error> {
    if let Some(xtensa_gcc) = get_variable("XTENSA_GCC") {
        let xtensa_gcc: &str = &xtensa_gcc;
        if !path.contains(xtensa_gcc) {
            path = format!("{xtensa_gcc};{path}");
        }
    }

    if let Some(riscv_gcc) = get_variable("RISCV_GCC") {
        let riscv_gcc: &str = &riscv_gcc;
        if !path.contains(riscv_gcc) {
            path = format!("{riscv_gcc};{path}");
        }
    }

    // `LIBCLANG_BIN_PATH` is only set if LLVM was installed now. Otherwise, the other variables are
    // inherited, and may be older than the persisted ones.
    let llvm_bin_path = get_variable("LIBCLANG_BIN_PATH");
    let is_installed = |path: &String| {
        llvm_bin_path
            .as_ref()
            .is_some_and(|bin_path| path.starts_with(bin_path))
    };

    if let Some(libclang_path) = get_variable("LIBCLANG_PATH").filter(is_installed) {
        set_variable("LIBCLANG_PATH", &libclang_path)?;
    }

    if let Some(libclang_bin_path) = get_variable("LIBCLANG_BIN_PATH") {
        let libclang_bin_path: &str = &libclang_bin_path;
        if !path.contains(libclang_bin_path) {
            path = format!("{libclang_bin_path};{path}");
        }
    }

    if let Some(clang_path) = get_variable("CLANG_PATH").filter(is_installed) {
        set_variable("CLANG_PATH", &clang_path)?;
    }

    set_variable("PATH", &path)?;
    Ok(())
}

/// Instructions to export the environment variables.
pub fn print_post_install_msg(export_file: &Path) -> Result<(), Error> {
    #[cfg(windows)]
    if cfg!(windows) {
        println!(
            "\n\tYour environments variables have been updated! Shell may need to be restarted for changes to be effective"
        );
        println!(
            "\tA file was created at '{}' showing the injected environment variables",
            export_file.display()
        );
        println!(
            "\tIf you get still get errors, try manually adding the environment variables by running '{}'",
            export_file.display()
        );
    }
    #[cfg(unix)]
    if cfg!(unix) {
        println!(
            "\n\tTo get started, you need to set up some environment variables by running: '. {}'",
            export_file.display()
        );
        println!(
            "\tThis step must be done every time you open a new terminal.\n\t    See other methods for setting the environment in https://github.com/esp-rs/espup/?tab=readme-ov-file#environment-variables-setup",
        );
    }
    Ok(())
}

/// Message for installations that don't need any environment variable.
pub(crate) fn no_exports_msg(export_file: &Path) -> String {
    let mut msg =
        "\n\tNo environment variables need to be set up for this installation".to_string();
    if export_file.metadata().is_ok_and(|file| file.len() > 0) {
        msg.push_str(&format!(
            "\n\tThe existing file '{}' was not modified",
            export_file.display()
        ));
    }
    msg
}

#[cfg(test)]
mod tests {
    use crate::{
        env::{
            DEFAULT_EXPORT_FILE, create_export_file, get_export_file, is_in_windows_dir,
            no_exports_msg, persist_windows_env,
        },
        error::Error,
    };
    use directories::BaseDirs;
    use std::{
        env::current_dir,
        fs::{create_dir_all, read_to_string, write},
        path::PathBuf,
    };
    use tempfile::TempDir;

    #[test]
    fn windows_clang_path_is_persisted_as_a_variable_not_a_path_entry() {
        let variables = std::collections::HashMap::from([
            ("CLANG_PATH", r"C:\esp\bin\clang.exe"),
            ("LIBCLANG_PATH", r"C:\esp\bin\libclang.dll"),
            ("LIBCLANG_BIN_PATH", r"C:\esp\bin"),
            ("XTENSA_GCC", r"C:\gcc\bin"),
        ]);
        let mut written = std::collections::HashMap::new();
        persist_windows_env(
            "existing".into(),
            |key| variables.get(key).map(|value| value.to_string()),
            |key, value| {
                written.insert(key.to_string(), value.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written["CLANG_PATH"], variables["CLANG_PATH"]);
        assert_eq!(written["LIBCLANG_PATH"], variables["LIBCLANG_PATH"]);
        assert_eq!(written["PATH"], r"C:\esp\bin;C:\gcc\bin;existing");
        assert!(!written["PATH"].contains("clang.exe"));
    }

    #[test]
    fn missing_windows_variables_leave_path_unchanged() {
        let mut written = Vec::new();
        persist_windows_env(
            "existing".into(),
            |_| None,
            |key, value| {
                written.push((key.to_string(), value.to_string()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written, [("PATH".into(), "existing".into())]);
    }

    #[test]
    fn inherited_windows_llvm_variables_are_not_persisted() {
        // Without `-e`, only `CLANG_PATH` is inherited.
        for (llvm_bin_path, expected) in [
            (None, &["PATH"][..]),
            (Some(r"C:\esp\bin"), &["LIBCLANG_PATH", "PATH"]),
        ] {
            let mut written = Vec::new();
            persist_windows_env(
                "existing".into(),
                |key| match key {
                    "RISCV_GCC" => Some(r"C:\riscv\bin".into()),
                    "LIBCLANG_BIN_PATH" => llvm_bin_path.map(str::to_string),
                    "LIBCLANG_PATH" => Some(r"C:\esp\bin\libclang.dll".into()),
                    "CLANG_PATH" => Some(r"C:\other\bin\clang.exe".into()),
                    _ => None,
                },
                |key, _| {
                    written.push(key.to_string());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(written, expected);
        }
    }

    #[test]
    fn windows_paths_are_only_found_in_their_own_toolchain() {
        let dir = r"C:\Users\Me\.rustup\toolchains\esp";
        for path in [
            r"C:\Users\Me\.rustup\toolchains\esp\xtensa-esp32-elf-clang\esp-clang\bin\libclang.dll",
            r"c:\users\ME\.rustup\Toolchains\ESP\clang.exe",
            "C:/Users/Me/.rustup/toolchains/esp/clang.exe",
            r"C:\Users\Me/.rustup\\toolchains\.\esp\clang.exe",
            dir,
        ] {
            assert!(is_in_windows_dir(path, dir), "{path}");
            let dir = format!("{}/", dir.replace('\\', "/"));
            assert!(is_in_windows_dir(path, &dir), "{path}");
        }
        for path in [
            "",
            r"C:\Users\Me\.rustup\toolchains",
            r"C:\Users\Me\.rustup\toolchains\esp-test\clang.exe",
            r"C:\Users\Me\.rustup\toolchains\b\clang.exe",
            r"C:\Users\Me\.rustup\toolchains\esp\..\b\clang.exe",
            r"D:\Users\Me\.rustup\toolchains\esp\clang.exe",
            r"%USERPROFILE%\.rustup\toolchains\esp\clang.exe",
            r"C:\Program Files\LLVM\bin\libclang.dll",
        ] {
            assert!(!is_in_windows_dir(path, dir), "{path}");
        }
        assert!(!is_in_windows_dir(dir, ""));
        assert!(!is_in_windows_dir(
            dir,
            r"C:\Users\Me\.rustup\toolchains\esp-test"
        ));
    }

    // Must never touch `HKCU\Environment`, so it only uses its own temporary key.
    #[cfg(windows)]
    #[test]
    fn registry_variables_are_only_found_in_their_own_toolchain() {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key_path = format!(r"Software\espup-test-{}-points-into", std::process::id());
        let (key, _) = hkcu.create_subkey(&key_path).unwrap();
        key.set_value("CLANG_PATH", &r"C:\toolchains\esp-test\clang.exe")
            .unwrap();
        key.set_value("NUMBER", &1u32).unwrap();
        let found = [
            ("CLANG_PATH", r"c:/toolchains/esp-test"),
            ("CLANG_PATH", r"C:\toolchains\esp"),
            ("NUMBER", r"C:\toolchains\esp"),
            ("MISSING", r"C:\toolchains\esp"),
        ]
        .map(|(name, dir)| super::points_into(&key, name, dir.as_ref()));
        hkcu.delete_subkey_all(&key_path).unwrap();
        assert_eq!(found, [true, false, false, false]);
    }

    #[test]
    fn windows_variable_write_errors_are_propagated() {
        let result = persist_windows_env(
            "existing".into(),
            |key| match key {
                "LIBCLANG_BIN_PATH" => Some(r"C:\esp\bin".into()),
                "CLANG_PATH" => Some(r"C:\esp\bin\clang.exe".into()),
                _ => None,
            },
            |key, _| {
                assert_eq!(key, "CLANG_PATH");
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into())
            },
        );
        assert!(
            matches!(result, Err(Error::IoError(err)) if err.kind() == std::io::ErrorKind::PermissionDenied)
        );
    }

    #[test]
    fn test_get_export_file() {
        // No arg provided
        let home_dir = BaseDirs::new().unwrap().home_dir().to_path_buf();
        assert_eq!(
            get_export_file(None).unwrap(),
            home_dir.join(DEFAULT_EXPORT_FILE)
        );

        // Relative path
        assert_eq!(
            get_export_file(Some(PathBuf::from("export.sh"))).unwrap(),
            current_dir().unwrap().join("export.sh")
        );

        // Absolute path
        let absolute = if cfg!(windows) {
            PathBuf::from(r"C:\home\user\export.ps1")
        } else {
            PathBuf::from("/home/user/export.sh")
        };
        assert_eq!(get_export_file(Some(absolute.clone())).unwrap(), absolute);

        // Path is a directory instead of a file
        assert!(matches!(
            get_export_file(Some(home_dir)),
            Err(Error::InvalidDestination(_))
        ));
    }

    #[test]
    fn test_create_export_file() {
        // Creates the export file and writes the correct content to it
        let temp_dir = TempDir::new().unwrap();
        let export_file = temp_dir.path().join("export.sh");
        let exports = vec![
            "export VAR1=value1".to_string(),
            "export VAR2=value2".to_string(),
        ];
        create_export_file(&export_file, &exports).unwrap();
        let contents = read_to_string(export_file).unwrap();
        assert_eq!(contents, "export VAR1=value1\nexport VAR2=value2\n");

        // Returns the correct error when it fails to create the export file (it already exists)
        let temp_dir = TempDir::new().unwrap();
        let export_file = temp_dir.path().join("export.sh");
        create_dir_all(&export_file).unwrap();
        let exports = vec![
            "export VAR1=value1".to_string(),
            "export VAR2=value2".to_string(),
        ];
        assert!(create_export_file(&export_file, &exports).is_err());
    }

    #[test]
    fn empty_exports_keep_an_existing_export_file() {
        let temp_dir = TempDir::new().unwrap();
        let export_file = temp_dir.path().join("export.sh");
        write(&export_file, "export VAR1=value1\n").unwrap();

        create_export_file(&export_file, &[]).unwrap();
        assert_eq!(
            read_to_string(&export_file).unwrap(),
            "export VAR1=value1\n"
        );
        assert!(no_exports_msg(&export_file).contains("was not modified"));

        create_export_file(&export_file, &["export VAR2=value2".to_string()]).unwrap();
        assert_eq!(
            read_to_string(&export_file).unwrap(),
            "export VAR2=value2\n"
        );
    }

    #[test]
    fn empty_exports_create_a_missing_export_file() {
        let temp_dir = TempDir::new().unwrap();
        let export_file = temp_dir.path().join("export.sh");

        create_export_file(&export_file, &[]).unwrap();
        assert_eq!(read_to_string(&export_file).unwrap(), "");
        assert!(!no_exports_msg(&export_file).contains("export.sh"));
    }
}

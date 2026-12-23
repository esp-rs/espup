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
    RegKey, RegValue,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SZ},
    types::{FromRegValue, ToRegValue},
};

#[cfg(windows)]
const DEFAULT_EXPORT_FILE: &str = "export-esp.ps1";
#[cfg(not(windows))]
const DEFAULT_EXPORT_FILE: &str = "export-esp.sh";

/// Registry types that Windows supports for the user `Path`.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathType {
    /// `REG_SZ`: `%VARIABLE%` references are not expanded.
    Plain,
    /// `REG_EXPAND_SZ`: `%VARIABLE%` references are expanded.
    Expandable,
}

/// Returns the type to write the user `Path` with, or `None` if it already holds `new`.
#[cfg(any(windows, test))]
fn path_type_to_write(current: Option<&(String, PathType)>, new: &str) -> Option<PathType> {
    let (path, path_type) = match current {
        Some((path, path_type)) => (path.as_str(), *path_type),
        None => ("", PathType::Expandable),
    };
    (path != new).then_some(path_type)
}

/// Reads `Path` and its type from `environment`, or `None` if the value doesn't exist.
#[cfg(windows)]
fn read_windows_path(environment: &RegKey) -> Result<Option<(String, PathType)>, Error> {
    let value = match environment.get_raw_value("Path") {
        Ok(value) => value,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let path_type = match value.vtype {
        REG_SZ => PathType::Plain,
        REG_EXPAND_SZ => PathType::Expandable,
        other => {
            return Err(Error::UnsupportedWindowsPath(format!(
                "expected type REG_SZ or REG_EXPAND_SZ, found {other:?}"
            )));
        }
    };
    // Reading a `String` would replace invalid characters, and writing it back would corrupt `Path`
    let path = std::ffi::OsString::from_reg_value(&value)?
        .into_string()
        .map_err(|_| Error::UnsupportedWindowsPath("it is not valid Unicode".to_string()))?;
    Ok(Some((path, path_type)))
}

/// Writes `Path` to `environment` keeping its type. Returns whether anything was written.
#[cfg(windows)]
fn write_windows_path(environment: &RegKey, path: &str) -> Result<bool, Error> {
    let current = read_windows_path(environment)?;
    let Some(path_type) = path_type_to_write(current.as_ref(), path) else {
        return Ok(false);
    };
    let value = RegValue {
        vtype: match path_type {
            PathType::Plain => REG_SZ,
            PathType::Expandable => REG_EXPAND_SZ,
        },
        ..path.to_reg_value()
    };
    environment.set_raw_value("Path", &value)?;
    Ok(true)
}

#[cfg(windows)]
/// Sets an environment variable for the current user.
///
/// `Path` keeps its registry type, and is created as `REG_EXPAND_SZ` if it doesn't exist. Any
/// other variable is stored as `REG_SZ`.
pub fn set_env_variable(key: &str, value: &str) -> Result<(), Error> {
    use std::ptr;
    use winapi::shared::minwindef::*;
    use winapi::um::winuser::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutA, WM_SETTINGCHANGE,
    };

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let environment_key = hkcu.open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)?;
    if key.eq_ignore_ascii_case("Path") {
        if !write_windows_path(&environment_key, value)? {
            return Ok(());
        }
    } else {
        environment_key.set_value(key, &value)?;
    }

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
/// Gets the unexpanded user `Path` out of the registry, which is empty if it doesn't exist.
pub fn get_windows_path_var() -> Result<String, Error> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu.open_subkey("Environment")?;
    Ok(read_windows_path(&env)?
        .map(|(path, _)| path)
        .unwrap_or_default())
}

/// Adds `entry` to the front of `path`.
#[cfg(any(windows, test))]
fn prepend_path_entry(entry: &str, path: &str) -> String {
    if path.is_empty() {
        entry.to_string()
    } else {
        format!("{entry};{path}")
    }
}

/// Appends a separator to `path`, so that removing `entry;` also matches the last entry.
///
/// Undo it with [`strip_path_separator`] after removing the entries.
#[cfg(any(windows, test))]
pub(crate) fn append_path_separator(path: &str) -> String {
    format!("{path};")
}

/// Removes the separator added by [`append_path_separator`].
#[cfg(any(windows, test))]
pub(crate) fn strip_path_separator(path: &str) -> &str {
    path.strip_suffix(';').unwrap_or(path)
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
    original_path: String,
    get_variable: impl Fn(&str) -> Option<String>,
    mut set_variable: impl FnMut(&str, &str) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut path = original_path.clone();

    if let Some(xtensa_gcc) = get_variable("XTENSA_GCC") {
        let xtensa_gcc: &str = &xtensa_gcc;
        if !path.contains(xtensa_gcc) {
            path = prepend_path_entry(xtensa_gcc, &path);
        }
    }

    if let Some(riscv_gcc) = get_variable("RISCV_GCC") {
        let riscv_gcc: &str = &riscv_gcc;
        if !path.contains(riscv_gcc) {
            path = prepend_path_entry(riscv_gcc, &path);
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
            path = prepend_path_entry(libclang_bin_path, &path);
        }
    }

    if let Some(clang_path) = get_variable("CLANG_PATH").filter(is_installed) {
        set_variable("CLANG_PATH", &clang_path)?;
    }

    if path != original_path {
        set_variable("PATH", &path)?;
    }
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
            DEFAULT_EXPORT_FILE, PathType, append_path_separator, create_export_file,
            get_export_file, is_in_windows_dir, no_exports_msg, path_type_to_write,
            persist_windows_env, strip_path_separator,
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
    fn unchanged_windows_path_is_not_written() {
        for xtensa_gcc in [None, Some(r"C:\gcc\bin".to_string())] {
            persist_windows_env(
                r"%USERPROFILE%\bin;C:\gcc\bin;".into(),
                |key| xtensa_gcc.clone().filter(|_| key == "XTENSA_GCC"),
                |key, _| panic!("{key} should not be written"),
            )
            .unwrap();
        }
    }

    #[test]
    fn windows_path_is_extended_without_expanding_or_adding_empty_entries() {
        for (path, expected) in [
            ("", r"C:\riscv\bin;C:\xtensa\bin"),
            (
                r"%USERPROFILE%\bin;",
                r"C:\riscv\bin;C:\xtensa\bin;%USERPROFILE%\bin;",
            ),
        ] {
            let mut written = Vec::new();
            persist_windows_env(
                path.into(),
                |key| match key {
                    "XTENSA_GCC" => Some(r"C:\xtensa\bin".into()),
                    "RISCV_GCC" => Some(r"C:\riscv\bin".into()),
                    _ => None,
                },
                |key, value| {
                    written.push((key.to_string(), value.to_string()));
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(written, [("PATH".to_string(), expected.to_string())]);
        }
    }

    #[test]
    fn windows_path_entries_are_removed_from_any_position() {
        for (path, expected) in [
            ("", ""),
            (r"C:\gcc\bin", ""),
            (r"C:\gcc\bin;", ""),
            (r"C:\gcc\bin;%USERPROFILE%\bin", r"%USERPROFILE%\bin"),
            (r"%USERPROFILE%\bin;C:\gcc\bin", r"%USERPROFILE%\bin"),
            (r"%USERPROFILE%\bin;C:\gcc\bin;", r"%USERPROFILE%\bin;"),
            (r"%USERPROFILE%\bin", r"%USERPROFILE%\bin"),
            (r"%USERPROFILE%\bin;", r"%USERPROFILE%\bin;"),
        ] {
            let updated = append_path_separator(path).replace(r"C:\gcc\bin;", "");
            assert_eq!(strip_path_separator(&updated), expected, "{path}");
        }
    }

    #[test]
    fn windows_path_type_is_preserved_and_defaults_to_expandable() {
        for path_type in [PathType::Plain, PathType::Expandable] {
            let current = ("existing".to_string(), path_type);
            assert_eq!(path_type_to_write(Some(&current), "new"), Some(path_type));
            assert_eq!(path_type_to_write(Some(&current), "existing"), None);
        }
        assert_eq!(path_type_to_write(None, "new"), Some(PathType::Expandable));
        assert_eq!(path_type_to_write(None, ""), None);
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

// These tests must never touch `HKCU\Environment`, so they only use their own temporary keys.
#[cfg(all(test, windows))]
mod registry_tests {
    use super::*;
    use winreg::enums::{REG_BINARY, REG_MULTI_SZ, RegType};

    struct TempKey {
        key: RegKey,
        path: String,
    }

    impl TempKey {
        fn new(test: &str) -> Self {
            let path = format!(r"Software\espup-test-{}-{test}", std::process::id());
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(&path)
                .unwrap();
            Self { key, path }
        }

        fn set(&self, vtype: RegType, path: &str) {
            let value = RegValue {
                vtype,
                ..path.to_reg_value()
            };
            self.key.set_raw_value("Path", &value).unwrap();
        }

        fn get(&self) -> (RegType, String) {
            let value = self.key.get_raw_value("Path").unwrap();
            let path = String::from_reg_value(&value).unwrap();
            (value.vtype, path)
        }
    }

    impl Drop for TempKey {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.path);
        }
    }

    #[test]
    fn path_type_and_unexpanded_text_are_preserved() {
        for (test, vtype) in [("expand-sz", REG_EXPAND_SZ), ("sz", REG_SZ)] {
            let temp = TempKey::new(test);
            let original = r"%USERPROFILE%\AppData\Local\Microsoft\WindowsApps;C:\tools";
            temp.set(vtype.clone(), original);

            // Install
            let (path, _) = read_windows_path(&temp.key).unwrap().unwrap();
            assert_eq!(path, original);
            let installed = prepend_path_entry(r"C:\gcc\bin", &path);
            assert!(write_windows_path(&temp.key, &installed).unwrap());
            assert_eq!(
                temp.get(),
                (vtype.clone(), format!(r"C:\gcc\bin;{original}"))
            );
            assert!(!write_windows_path(&temp.key, &installed).unwrap());

            // Uninstall
            assert!(write_windows_path(&temp.key, original).unwrap());
            assert_eq!(temp.get(), (vtype, original.to_string()));
        }
    }

    #[test]
    fn missing_path_is_created_as_expandable() {
        let temp = TempKey::new("missing");
        assert_eq!(read_windows_path(&temp.key).unwrap(), None);
        assert!(!write_windows_path(&temp.key, "").unwrap());
        assert_eq!(read_windows_path(&temp.key).unwrap(), None);

        assert!(write_windows_path(&temp.key, r"C:\gcc\bin").unwrap());
        assert_eq!(temp.get(), (REG_EXPAND_SZ, r"C:\gcc\bin".to_string()));
    }

    #[test]
    fn unsupported_path_is_rejected_and_left_untouched() {
        let temp = TempKey::new("unsupported");
        // An unpaired surrogate is valid in the registry, but not in a `String`
        let invalid_unicode = vec![0x00, 0xD8, 0x00, 0x00];
        for (vtype, bytes) in [
            (REG_BINARY, vec![0x12, 0x34]),
            (REG_MULTI_SZ, vec![0x41, 0x00, 0x00, 0x00, 0x00, 0x00]),
            (REG_EXPAND_SZ, invalid_unicode),
        ] {
            let value = RegValue {
                vtype,
                bytes: bytes.into(),
            };
            temp.key.set_raw_value("Path", &value).unwrap();

            assert!(matches!(
                read_windows_path(&temp.key),
                Err(Error::UnsupportedWindowsPath(_))
            ));
            assert!(matches!(
                write_windows_path(&temp.key, "new"),
                Err(Error::UnsupportedWindowsPath(_))
            ));
            assert!(temp.key.get_raw_value("Path").unwrap() == value);
        }
    }
}

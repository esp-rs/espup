//! Environment variables of the components that an installation doesn't include.

use super::{
    gcc::{Gcc, RISCV_GCC, XTENSA_GCC},
    llvm::{CLANG_NAME, Llvm},
};
use crate::host_triple::HostTriple;
use log::info;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Returns the lines of `export_file` to keep when replacing its content with `exports`.
///
/// These are the lines that espup generates for the components of `toolchain_dir` that are
/// installed, but that aren't part of `exports`. The lines are generated again and only looked up
/// in the file, so its content is never copied.
pub(super) fn kept_exports(
    export_file: &Path,
    toolchain_dir: &Path,
    exports: &[String],
) -> Vec<String> {
    // Don't read special files, such as `/dev/stdout`.
    if exports.is_empty() || !export_file.is_file() {
        return vec![];
    }
    let content = fs::read(export_file).unwrap_or_default();
    let content = String::from_utf8_lossy(&content);
    let lines: Vec<&str> = content.lines().collect();

    let mut kept = Vec::new();
    for component in [XTENSA_GCC, RISCV_GCC, CLANG_NAME] {
        let component_dir = toolchain_dir.join(component).join("").display().to_string();
        #[cfg(windows)]
        let component_dir = component_dir.replace('/', "\\");
        if exports.iter().any(|export| export.contains(&component_dir)) {
            continue;
        }
        // If there are several versions in the file, the last one is in effect.
        let version = installation_paths(toolchain_dir, component)
            .into_iter()
            .filter_map(|path| {
                let mut exports = existing_exports(component, path);
                exports.retain(|export| lines.contains(&export.as_str()));
                let position = lines
                    .iter()
                    .rposition(|line| exports.iter().any(|export| export == line))?;
                Some((position, exports))
            })
            .max();
        if let Some((_, exports)) = version {
            info!(
                "Keeping the environment variables of '{component}' in '{}'",
                export_file.display()
            );
            kept.extend(exports);
        }
    }
    kept
}

/// Returns the lines that espup generates for the installation of `component` in `path`, if the
/// paths that they contain exist.
fn existing_exports(component: &str, path: PathBuf) -> Vec<String> {
    if component == CLANG_NAME {
        return Llvm::existing_exports(path);
    }
    let gcc = Gcc {
        host_triple: HostTriple::default(),
        arch: component.to_string(),
        path,
        release_version: String::new(),
    };
    if Path::new(&gcc.get_bin_path()).is_dir() {
        vec![gcc.export()]
    } else {
        vec![]
    }
}

/// Returns the paths where the versions of `component` are installed.
#[cfg(unix)]
fn installation_paths(toolchain_dir: &Path, component: &str) -> Vec<PathBuf> {
    let Ok(versions) = fs::read_dir(toolchain_dir.join(component)) else {
        return vec![];
    };
    versions
        .flatten()
        // Any other character could have a meaning for the shell that sources the file.
        .filter(|version| {
            version.file_name().to_str().is_some_and(|name| {
                name.starts_with("esp-")
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
            })
        })
        .map(|version| version.path())
        .collect()
}

/// Returns the path where `component` is installed, which is shared by all its versions.
#[cfg(windows)]
fn installation_paths(toolchain_dir: &Path, component: &str) -> Vec<PathBuf> {
    vec![if component == CLANG_NAME {
        toolchain_dir.join(component)
    } else {
        toolchain_dir.to_path_buf()
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Creates an installation of a GCC, returning its line.
    fn gcc(toolchain_dir: &Path, arch: &str, version: &str) -> String {
        let host = HostTriple::default();
        let gcc = Gcc::new(arch, &host, toolchain_dir, Some(version.to_string()));
        fs::create_dir_all(gcc.get_bin_path()).unwrap();
        gcc.export()
    }

    /// Creates an extended installation of LLVM, returning its lines.
    fn llvm(toolchain_dir: &Path, rust_version: &str) -> Vec<String> {
        let host = HostTriple::default();
        let path = Llvm::new(toolchain_dir, &host, true, rust_version)
            .unwrap()
            .path;
        let clang = path.join("esp-clang");
        fs::create_dir_all(clang.join("lib")).unwrap();
        fs::create_dir_all(clang.join("bin")).unwrap();
        fs::write(clang.join("bin/clang"), "").unwrap();
        fs::write(clang.join("bin/clang.exe"), "").unwrap();
        Llvm::existing_exports(path)
    }

    #[test]
    fn components_not_installed_now_are_kept_and_the_others_replaced() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("export");
        let toolchain = dir.path().join("tool chains").join("esp");
        let xtensa = gcc(&toolchain, XTENSA_GCC, "15.2.0_20250920");
        let riscv = gcc(&toolchain, RISCV_GCC, "15.2.0_20250920");
        let llvm = llvm(&toolchain, "1.90.0.0");
        assert_eq!(llvm.len(), if cfg!(windows) { 3 } else { 2 });

        let all = [vec![xtensa.clone(), riscv.clone()], llvm.clone()].concat();
        for separator in ["\n", "\r\n"] {
            // There is no trailing newline.
            fs::write(&file, all.join(separator)).unwrap();
            let kept = |exports: &[String]| kept_exports(&file, &toolchain, exports);
            assert_eq!(
                kept(std::slice::from_ref(&riscv)),
                [vec![xtensa.clone()], llvm.clone()].concat()
            );
            // Without `--extended-llvm`, `CLANG_PATH` isn't kept, as before.
            assert_eq!(kept(&llvm[..1]), [xtensa.clone(), riscv.clone()]);
            assert!(kept(&all).is_empty());
            assert!(kept(&[]).is_empty());
        }
    }

    #[test]
    fn only_generated_lines_of_existing_installations_are_kept() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("export");
        let toolchain = dir.path().join("esp");
        let riscv = [gcc(&toolchain, RISCV_GCC, "15.2.0_20250920")];
        let xtensa = gcc(&toolchain, XTENSA_GCC, "15.2.0_20250920");
        // `esp` is a string prefix of `esp-test`, but not its parent directory.
        let other = gcc(&dir.path().join("esp-test"), XTENSA_GCC, "15.2.0_20250920");
        let removed_dir = dir.path().join("removed");
        let removed = gcc(&removed_dir, XTENSA_GCC, "15.2.0_20250920");
        fs::remove_dir_all(&removed_dir).unwrap();

        for line in [
            "",
            "touch file",
            &other,
            &format!("{xtensa}; touch file"),
            &format!("touch file; {xtensa}"),
            &format!(" {xtensa}"),
            &format!("# {xtensa}"),
            &xtensa.replace("bin", "bin/../bin"),
            &xtensa.replace("bin", "$(touch file)/bin"),
        ] {
            fs::write(&file, format!("{line}\n")).unwrap();
            assert!(kept_exports(&file, &toolchain, &riscv).is_empty(), "{line}");
        }
        fs::write(&file, format!("{removed}\n")).unwrap();
        assert!(kept_exports(&file, &removed_dir, &riscv).is_empty());

        // Invalid UTF-8 doesn't affect the other lines.
        fs::write(&file, [b"\xff\n", xtensa.as_bytes()].concat()).unwrap();
        assert_eq!(kept_exports(&file, &toolchain, &riscv), [xtensa]);

        assert!(kept_exports(&dir.path().join("missing"), &toolchain, &riscv).is_empty());
        assert!(kept_exports(dir.path(), &toolchain, &riscv).is_empty());
    }

    // Windows versions share a directory.
    #[cfg(unix)]
    #[test]
    fn only_the_last_version_of_a_component_is_kept() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("export");
        let riscv = [gcc(dir.path(), RISCV_GCC, "15.2.0_20250920")];
        let new = gcc(dir.path(), XTENSA_GCC, "16.1.0_20260609");
        let old = gcc(dir.path(), XTENSA_GCC, "15.2.0_20250920");
        for (first, last) in [(&new, &old), (&old, &new)] {
            fs::write(&file, format!("{first}\n{last}\n")).unwrap();
            assert_eq!(kept_exports(&file, dir.path(), &riscv), [last.as_str()]);
        }

        let unsafe_version = gcc(dir.path(), XTENSA_GCC, "$(touch file)");
        fs::write(&file, unsafe_version).unwrap();
        assert!(kept_exports(&file, dir.path(), &riscv).is_empty());
    }
}

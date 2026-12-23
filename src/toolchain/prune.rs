//! Removal of the GCC and LLVM versions replaced by an update.

use super::{
    gcc::{RISCV_GCC, XTENSA_GCC},
    llvm::CLANG_NAME,
};
use log::{debug, info, warn};
use regex::Regex;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Directories of a toolchain that contain one directory per installed version.
const COMPONENTS: [&str; 3] = [XTENSA_GCC, RISCV_GCC, CLANG_NAME];

/// Names of the version directories, e.g. `esp-15.2.0_20250920` or `esp-16.0.4-20231113`.
const RE_VERSION_DIRECTORY: &str = r"^esp-[0-9]+\.[0-9]+\.[0-9]+[-_][0-9]{8}$";

/// Files that make `install` reuse a version.
const MARKERS: [&str; 2] = [".espup-installed", ".espup-installed-extended"];

/// Removes every other version of the components in `installed`, the version directories in use.
///
/// Failures are only logged, as the update is already complete. Returns whether any version was
/// removed, even if only partially.
pub(super) fn remove_replaced_versions(toolchain_dir: &Path, installed: &[PathBuf]) -> bool {
    let mut removed = false;
    for in_use in installed {
        match replaced_versions(toolchain_dir, in_use) {
            Ok(versions) => {
                for version in versions {
                    removed |= remove_version(&version);
                }
            }
            Err(err) => warn!(
                "Failed to look for old versions of '{}': {err}",
                in_use.display()
            ),
        }
    }
    removed
}

/// Finds the version directories next to `in_use`.
fn replaced_versions(toolchain_dir: &Path, in_use: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(component_dir) = COMPONENTS
        .iter()
        .map(|component| toolchain_dir.join(component))
        .find(|component_dir| in_use.parent() == Some(component_dir))
    else {
        return Ok(vec![]);
    };
    // A symlink could lead outside of the toolchain directory.
    if !fs::symlink_metadata(&component_dir)?.is_dir() {
        debug!(
            "Keeping old versions, as '{}' is not a real directory",
            component_dir.display()
        );
        return Ok(vec![]);
    }

    let version_directory = Regex::new(RE_VERSION_DIRECTORY).unwrap();
    // The version in use can be a symlink to one of its siblings.
    let real_in_use = in_use.canonicalize()?;
    let mut versions = Vec::new();
    for entry in fs::read_dir(&component_dir)? {
        let entry = entry?;
        let path = entry.path();
        // `DirEntry::file_type` doesn't follow symlinks.
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| version_directory.is_match(name))
            && entry.file_type()?.is_dir()
            && path != in_use
            && !real_in_use.starts_with(path.canonicalize()?)
        {
            versions.push(path);
        }
    }
    Ok(versions)
}

/// Removes a version directory, returning whether its content was modified.
fn remove_version(path: &Path) -> bool {
    // Remove the markers first, so `install` doesn't reuse a partially removed version.
    for marker in MARKERS {
        match fs::remove_file(path.join(marker)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                warn!("Failed to remove old version '{}': {err}", path.display());
                return false;
            }
            _ => {}
        }
    }
    match fs::remove_dir_all(path) {
        Ok(()) => info!("Removed old version '{}'", path.display()),
        Err(err) => warn!("Failed to remove old version '{}': {err}", path.display()),
    }
    true
}

/// Explains how to stop using the removed versions.
pub(super) fn print_removed_versions_msg(export_file: &Path) {
    println!(
        "\n\tOld GCC or LLVM versions were removed. Terminals that were already open need to run: '. \"{}\"'",
        export_file.display()
    );
    println!(
        "\tIf you copied the content of that file to your shell profile, replace the copied lines with: '. \"{}\"'",
        export_file.display()
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        host_triple::HostTriple,
        toolchain::{
            Installable,
            gcc::Gcc,
            llvm::Llvm,
            rust::{RiscVTarget, XtensaRust},
        },
    };
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        slice,
    };
    use tempfile::TempDir;

    const OLD: &str = "esp-14.2.0_20241119";

    /// Creates a complete version directory.
    fn create_version(component_dir: &Path, version: &str) -> PathBuf {
        let path = component_dir.join(version);
        fs::create_dir_all(path.join("bin")).unwrap();
        fs::write(path.join("bin/gcc"), "").unwrap();
        fs::write(path.join(".espup-installed"), "").unwrap();
        path
    }

    fn gcc(toolchain_dir: &Path, arch: &str) -> PathBuf {
        let gcc = Gcc::new(arch, &HostTriple::default(), toolchain_dir, None);
        let path = gcc.versioned_path().unwrap();
        create_version(
            path.parent().unwrap(),
            &format!("esp-{}", gcc.release_version),
        )
    }

    #[test]
    fn only_versioned_components_report_a_path() {
        let dir = TempDir::new().unwrap();
        let host = HostTriple::default();
        let gcc = Gcc::new(XTENSA_GCC, &host, dir.path(), None);
        assert_eq!(gcc.versioned_path(), Some(gcc.path.clone()));
        let llvm = Llvm::new(dir.path(), &host, false, "1.95.0.0").unwrap();
        assert_eq!(llvm.versioned_path(), Some(llvm.path.clone()));
        let rust = XtensaRust::new("1.95.0.0", &host, dir.path());
        assert_eq!(rust.versioned_path(), None);
        assert_eq!(RiscVTarget::new("stable").versioned_path(), None);
    }

    #[test]
    fn pinned_versions_match_the_directory_format() {
        let dir = TempDir::new().unwrap();
        let host = HostTriple::default();
        let mut paths = vec![Gcc::new(XTENSA_GCC, &host, dir.path(), None).path];
        for rust_version in [
            "1.68.0.0", "1.76.0.0", "1.80.0.0", "1.83.0.0", "1.87.0.0", "1.92.0.0", "1.95.0.0",
            "1.99.0.0",
        ] {
            paths.push(
                Llvm::new(dir.path(), &host, false, rust_version)
                    .unwrap()
                    .path,
            );
        }
        let version_directory = Regex::new(RE_VERSION_DIRECTORY).unwrap();
        for path in paths {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(version_directory.is_match(name), "{name}");
        }
    }

    #[test]
    fn old_versions_are_removed_and_the_current_one_is_kept() {
        let dir = TempDir::new().unwrap();
        let gcc = gcc(dir.path(), XTENSA_GCC);
        let gcc_dir = gcc.parent().unwrap();
        let llvm = Llvm::new(dir.path(), &HostTriple::default(), false, "1.95.0.0").unwrap();
        let llvm_dir = llvm.path.parent().unwrap();
        create_version(llvm_dir, &llvm.version);

        let partial = gcc_dir.join("esp-15.2.0_20250920");
        fs::create_dir(&partial).unwrap();
        fs::write(partial.join("xtensa-esp-elf.tar.xz.part"), "").unwrap();
        let old = [
            create_version(gcc_dir, OLD),
            partial,
            create_version(llvm_dir, "esp-16.0.4-20231113"),
            create_version(llvm_dir, "esp-20.1.1_20250829"),
        ];

        let installed = [gcc.clone(), llvm.path.clone()];
        assert!(remove_replaced_versions(dir.path(), &installed));
        for path in old {
            assert!(!path.exists(), "{}", path.display());
        }
        assert!(gcc.join("bin/gcc").is_file());
        assert!(gcc.join(".espup-installed").is_file());
        assert!(llvm.path.join("bin/gcc").is_file());
        // There is nothing left to remove.
        assert!(!remove_replaced_versions(dir.path(), &installed));
    }

    #[test]
    fn components_and_toolchains_not_updated_are_kept() {
        let dir = TempDir::new().unwrap();
        let toolchain_dir = dir.path().join("esp");
        let gcc = gcc(&toolchain_dir, XTENSA_GCC);
        let kept = [
            create_version(&toolchain_dir.join(RISCV_GCC), OLD),
            create_version(&toolchain_dir.join(CLANG_NAME), "esp-20.1.1_20250829"),
            create_version(&toolchain_dir.join("other"), OLD),
            create_version(&toolchain_dir, OLD),
            create_version(&dir.path().join("esp-other").join(XTENSA_GCC), OLD),
        ];
        assert!(!remove_replaced_versions(&toolchain_dir, &[gcc]));
        assert!(!remove_replaced_versions(&toolchain_dir, &[]));
        // Paths outside of the known component directories of the toolchain are ignored.
        for path in [&kept[2], &kept[3], &kept[4]] {
            create_version(path.parent().unwrap(), "esp-13.2.0_20230928");
            assert!(!remove_replaced_versions(
                &toolchain_dir,
                slice::from_ref(path)
            ));
            assert!(path.with_file_name("esp-13.2.0_20230928").is_dir());
        }
        for path in kept {
            assert!(path.join("bin/gcc").is_file(), "{}", path.display());
        }
    }

    #[test]
    fn unknown_names_files_and_symlinks_are_kept() {
        let dir = TempDir::new().unwrap();
        let toolchain_dir = dir.path().join("esp");
        let gcc = gcc(&toolchain_dir, XTENSA_GCC);
        let gcc_dir = gcc.parent().unwrap();
        for name in [
            "backup",
            "esp-",
            "esp-custom",
            "esp-14.2.0",
            "esp-14.2.0_20241119.bak",
            "esp-14.2.0_20241119-custom",
            "esp-14.2.0_2024111",
            "my-esp-14.2.0_20241119",
            "14.2.0_20241119",
            "ESP-13.2.0_20230928",
        ] {
            create_version(gcc_dir, name);
        }
        fs::write(gcc_dir.join("esp-12.2.0_20230208"), "").unwrap();
        let outside = create_version(dir.path(), "outside");
        symlink(&outside, gcc_dir.join(OLD)).unwrap();
        symlink("missing", gcc_dir.join("esp-15.2.0_20250920")).unwrap();

        let count = || fs::read_dir(gcc_dir).unwrap().count();
        let before = count();
        assert!(!remove_replaced_versions(
            &toolchain_dir,
            slice::from_ref(&gcc)
        ));
        assert_eq!(count(), before);
        assert!(outside.join("bin/gcc").is_file());
        assert!(outside.join(".espup-installed").is_file());
    }

    #[test]
    fn symlinks_inside_an_old_version_are_not_followed() {
        let dir = TempDir::new().unwrap();
        let gcc = gcc(dir.path(), XTENSA_GCC);
        let old = create_version(gcc.parent().unwrap(), OLD);
        let outside = create_version(dir.path(), "outside");
        symlink(&outside, old.join("link")).unwrap();
        assert!(remove_replaced_versions(dir.path(), &[gcc]));
        assert!(!old.exists());
        assert!(outside.join("bin/gcc").is_file());
    }

    #[test]
    fn linked_component_directory_is_not_followed() {
        let dir = TempDir::new().unwrap();
        let toolchain_dir = dir.path().join("esp");
        fs::create_dir(&toolchain_dir).unwrap();
        let outside = dir.path().join("outside");
        let old = create_version(&outside, OLD);
        symlink(&outside, toolchain_dir.join(XTENSA_GCC)).unwrap();
        let gcc = gcc(&toolchain_dir, XTENSA_GCC);
        assert!(!remove_replaced_versions(&toolchain_dir, &[gcc]));
        assert!(old.join("bin/gcc").is_file());
    }

    #[test]
    fn target_of_a_linked_current_version_is_kept() {
        let dir = TempDir::new().unwrap();
        let gcc = Gcc::new(XTENSA_GCC, &HostTriple::default(), dir.path(), None);
        let gcc_dir = gcc.path.parent().unwrap();
        let target = create_version(gcc_dir, OLD);
        let old = create_version(gcc_dir, "esp-13.2.0_20230928");
        symlink(&target, &gcc.path).unwrap();
        assert!(remove_replaced_versions(dir.path(), &[gcc.path]));
        assert!(target.join("bin/gcc").is_file());
        assert!(!old.exists());
    }

    #[test]
    fn nothing_is_removed_without_the_current_version() {
        let dir = TempDir::new().unwrap();
        let old = create_version(&dir.path().join(XTENSA_GCC), OLD);
        let missing = old.with_file_name("esp-16.1.0_20260609");
        assert!(!remove_replaced_versions(dir.path(), &[missing]));
        assert!(old.join("bin/gcc").is_file());
    }

    #[test]
    fn failed_removal_does_not_stop_the_others_or_leave_a_marker() {
        let dir = TempDir::new().unwrap();
        let gcc = gcc(dir.path(), XTENSA_GCC);
        let gcc_dir = gcc.parent().unwrap();
        let locked = create_version(gcc_dir, OLD);
        let old = create_version(gcc_dir, "esp-13.2.0_20230928");
        let set_mode = |mode| {
            fs::set_permissions(locked.join("bin"), fs::Permissions::from_mode(mode)).unwrap()
        };
        set_mode(0o555);
        // Permissions don't apply to root.
        let is_root = fs::write(locked.join("bin/probe"), "").is_ok();
        assert!(remove_replaced_versions(dir.path(), slice::from_ref(&gcc)));
        assert!(!old.exists());
        assert!(gcc.join("bin/gcc").is_file());
        if !is_root {
            assert!(locked.join("bin/gcc").is_file());
            assert!(!locked.join(".espup-installed").exists());
            set_mode(0o755);
            assert!(remove_replaced_versions(dir.path(), &[gcc]));
            assert!(!locked.exists());
        }
    }
}

//! Replacement of the Xtensa Rust files of a toolchain directory, undone if it fails.

use crate::toolchain::{
    rust::{RUST_MARKER, is_rust_entry},
    version_marker::VersionMarker,
};
use retry::{OperationResult, delay::Fixed, retry};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(super) enum SwapError {
    /// The replacement failed, and the previous files are back in place.
    Restored(io::Error),
    /// The replacement failed, and some previous files are only in `backup`.
    NotRestored {
        error: io::Error,
        restore_error: io::Error,
        backup: PathBuf,
    },
}

/// Replaces the Xtensa Rust entries of `toolchain` with the ones in `staged`, and marks the
/// installation as complete.
///
/// GCC and LLVM share the directory and are installed concurrently, so only Rust entries can be
/// touched. Previous entries are moved to `work_dir`, an entry of `toolchain` that the caller
/// must delete unless they couldn't be restored.
pub(super) fn swap_toolchain(
    toolchain: &Path,
    work_dir: &Path,
    staged: &Path,
    marker_content: &str,
) -> Result<(), SwapError> {
    let backup = work_dir.join("old");
    let mut previous = Vec::new();
    let mut placed = Vec::new();

    let result = (|| {
        fs::create_dir(&backup)?;
        previous = entry_names(toolchain)?;
        previous
            .retain(|name| is_rust_entry(name) && Some(name.as_os_str()) != work_dir.file_name());
        // Move the marker first and restore it last, so an interrupted swap is never reused.
        previous.sort_by_key(|name| (name != RUST_MARKER, name.clone()));
        for name in &previous {
            relocate(&toolchain.join(name), &backup.join(name))?;
            remove(&toolchain.join(name))?;
        }

        for name in entry_names(staged)? {
            relocate(&staged.join(&name), &toolchain.join(&name))?;
            placed.push(name);
        }
        placed.push(RUST_MARKER.into());
        VersionMarker::new(toolchain.join(RUST_MARKER)).complete(marker_content)
    })();

    result.map_err(
        |error| match restore(toolchain, &backup, &previous, &placed) {
            Ok(()) => SwapError::Restored(error),
            Err(restore_error) => SwapError::NotRestored {
                error,
                restore_error,
                backup,
            },
        },
    )
}

/// Undoes a partial swap, restoring as many entries as possible.
fn restore(
    toolchain: &Path,
    backup: &Path,
    previous: &[OsString],
    placed: &[OsString],
) -> io::Result<()> {
    let mut result = Ok(());
    for name in placed {
        result = result.and(remove(&toolchain.join(name)));
    }
    for name in previous.iter().rev() {
        let saved = backup.join(name);
        // Entries without a backup were never removed from the toolchain.
        if saved.symlink_metadata().is_err() || (name == RUST_MARKER && result.is_err()) {
            continue;
        }
        let entry = toolchain.join(name);
        result = result.and(remove(&entry).and_then(|()| relocate(&saved, &entry)));
    }
    result
}

/// Names of the entries of a directory, in a deterministic order.
fn entry_names(directory: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// Moves `from` to `to`, which must not exist. `to` only exists if the whole entry was moved.
///
/// Renaming a directory of a lower layer of an overlay filesystem, such as a toolchain that is
/// part of a container image, fails as if it was in another filesystem. In that case, `from` is
/// copied and the caller has to remove it.
fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    match rename(from, to) {
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let mut partial_name = OsString::from(".espup-partial-");
            partial_name.push(to.file_name().unwrap_or(OsStr::new("")));
            let partial = to.with_file_name(partial_name);
            let result = remove(&partial)
                .and_then(|()| copy(from, &partial))
                .and_then(|()| rename(&partial, to));
            if result.is_err() {
                let _ = remove(&partial);
            }
            result
        }
        result => result,
    }
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    // On Windows, antivirus software opens new files for a moment, and directories with open
    // files can't be renamed.
    let retries = if cfg!(windows) { 50 } else { 0 };
    retry(Fixed::from_millis(100).take(retries), || {
        match fs::rename(from, to) {
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                OperationResult::Retry(err)
            }
            Err(err) => OperationResult::Err(err),
            Ok(()) => OperationResult::Ok(()),
        }
    })
    .map_err(|err| err.error)
}

/// Copies a file, symlink or directory, keeping permissions.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = from.symlink_metadata()?;
    #[cfg(unix)]
    if metadata.is_symlink() {
        return std::os::unix::fs::symlink(fs::read_link(from)?, to);
    }
    if !metadata.is_dir() {
        return fs::copy(from, to).map(|_| ());
    }
    fs::create_dir(to)?;
    for name in entry_names(from)? {
        copy(&from.join(&name), &to.join(&name))?;
    }
    fs::set_permissions(to, metadata.permissions())
}

/// Removes a file, symlink or directory, if it exists.
fn remove(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPONENTS: [&str; 3] = [
        "riscv32-esp-elf",
        "xtensa-esp-elf",
        "xtensa-esp32-elf-clang",
    ];

    fn write(path: impl AsRef<Path>, content: &str) {
        fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(path: impl AsRef<Path>) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Creates an installed toolchain with GCC and LLVM, and a staged one.
    fn setup(toolchain: &Path) -> (PathBuf, PathBuf) {
        write(toolchain.join("bin/rustc"), "old");
        write(toolchain.join("lib/removed-in-new"), "old");
        write(toolchain.join(RUST_MARKER), "old");
        for component in COMPONENTS {
            write(toolchain.join(component).join("bin/tool"), component);
        }
        // GCC archives are downloaded here on Windows while Rust is replaced.
        write(toolchain.join("xtensa-esp-elf-1.zip.part"), "partial");
        let work_dir = toolchain.join(".espup-staging-test");
        let staged = work_dir.join("new");
        write(staged.join("bin/rustc"), "new");
        write(staged.join("share/added-in-new"), "new");
        (work_dir, staged)
    }

    fn assert_other_components_are_intact(toolchain: &Path) {
        for component in COMPONENTS {
            assert_eq!(read(toolchain.join(component).join("bin/tool")), component);
        }
        assert_eq!(read(toolchain.join("xtensa-esp-elf-1.zip.part")), "partial");
    }

    #[test]
    fn swap_only_replaces_rust_entries() {
        let dir = tempfile::tempdir().unwrap();
        // The names of the components in the path must not protect the Rust entries.
        let toolchain = dir.path().join("my-xtensa-esp-elf");
        let (work_dir, staged) = setup(&toolchain);
        write(toolchain.join(".espup-staging-killed/new/bin/rustc"), "");

        swap_toolchain(&toolchain, &work_dir, &staged, "new").unwrap();

        assert_eq!(read(toolchain.join("bin/rustc")), "new");
        assert_eq!(read(toolchain.join("share/added-in-new")), "new");
        assert_eq!(read(toolchain.join(RUST_MARKER)), "new");
        assert!(!toolchain.join("lib").exists());
        assert!(!toolchain.join(".espup-staging-killed").exists());
        assert_other_components_are_intact(&toolchain);
    }

    #[test]
    fn failed_swap_restores_the_previous_entries() {
        let dir = tempfile::tempdir().unwrap();
        let toolchain = dir.path().join("esp");
        let (work_dir, staged) = setup(&toolchain);
        // Not a Rust entry, so it's still in the toolchain when the staged one is moved, which
        // fails after `bin` and `share` were already replaced.
        write(staged.join("xtensa-esp-elf/conflict"), "new");

        assert!(matches!(
            swap_toolchain(&toolchain, &work_dir, &staged, "new"),
            Err(SwapError::Restored(_))
        ));

        assert_eq!(read(toolchain.join("bin/rustc")), "old");
        assert_eq!(read(toolchain.join("lib/removed-in-new")), "old");
        assert_eq!(read(toolchain.join(RUST_MARKER)), "old");
        assert!(!toolchain.join("share").exists());
        assert_other_components_are_intact(&toolchain);
    }

    #[test]
    fn restore_keeps_entries_that_were_not_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let toolchain = dir.path().join("esp");
        let backup = dir.path().join("old");
        // `bin` was copied but only partially removed, `lib` could not be moved.
        write(toolchain.join("bin/rustc"), "partially removed");
        write(toolchain.join("lib/std"), "old");
        write(backup.join("bin/rustc"), "old");

        restore(&toolchain, &backup, &["bin".into(), "lib".into()], &[]).unwrap();

        assert_eq!(read(toolchain.join("bin/rustc")), "old");
        assert_eq!(read(toolchain.join("lib/std")), "old");
    }

    #[cfg(unix)]
    #[test]
    fn copy_keeps_symlinks_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        write(from.join("bin/rustc"), "rustc");
        fs::set_permissions(from.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("rustc", from.join("bin/link")).unwrap();
        symlink("missing", from.join("dangling")).unwrap();

        let to = dir.path().join("to");
        copy(&from, &to).unwrap();

        assert_eq!(read(to.join("bin/rustc")), "rustc");
        let mode = to
            .join("bin/rustc")
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read_link(to.join("bin/link")).unwrap(),
            Path::new("rustc")
        );
        assert_eq!(
            fs::read_link(to.join("dangling")).unwrap(),
            Path::new("missing")
        );
    }
}

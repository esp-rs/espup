//! LLVM Toolchain source and installation tools.

#[cfg(windows)]
use crate::{
    env::{
        append_path_separator, delete_env_variable_in, get_windows_path_var, set_env_variable,
        strip_path_separator,
    },
    toolchain::version_marker::VersionMarker,
};
use crate::{
    error::Error,
    host_triple::HostTriple,
    toolchain::{Installable, download_file, rust::RE_EXTENDED_SEMANTIC_VERSION},
};
use async_trait::async_trait;
#[cfg(unix)]
use directories::BaseDirs;
#[cfg(unix)]
use log::debug;
use log::{info, warn};
use miette::Result;
use regex::Regex;
#[cfg(windows)]
use std::env;
#[cfg(unix)]
use std::fs::{self, File};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::{fs::create_dir_all, os::unix::fs::symlink};
use tokio::fs::remove_dir_all;

const DEFAULT_LLVM_REPOSITORY: &str = "https://github.com/espressif/llvm-project/releases/download";
const DEFAULT_LLVM_15_VERSION: &str = "esp-15.0.0-20221201";
#[cfg(windows)]
const OLD_LLVM_16_VERSION: &str = "esp-16.0.0-20230516";
const DEFAULT_LLVM_16_VERSION: &str = "esp-16.0.4-20231113";
const DEFAULT_LLVM_17_VERSION: &str = "esp-17.0.1_20240419";
const DEFAULT_LLVM_18_VERSION: &str = "esp-18.1.2_20240912";
const DEFAULT_LLVM_19_VERSION: &str = "esp-19.1.2_20250225";
const DEFAULT_LLVM_20_VERSION: &str = "esp-20.1.1_20250829";
const DEFAULT_LLVM_21_VERSION: &str = "esp-21.1.3_20260408";
const DEFAULT_LLVM_22_VERSION: &str = "esp-22.1.4_20260825";

pub const CLANG_NAME: &str = "xtensa-esp32-elf-clang";

/// Default of the `--name` option.
#[cfg(unix)]
const DEFAULT_TOOLCHAIN_NAME: &str = "esp";

#[derive(Debug, Clone, Default)]
pub struct Llvm {
    // /// If `true`, full LLVM, instead of only libraries, are installed.
    extended: bool,
    /// LLVM libs-only toolchain file name.
    pub file_name_libs: Option<String>,
    /// LLVM "full" toolchain file name.
    pub file_name_full: Option<String>,
    /// Host triple.
    pub host_triple: HostTriple,
    /// LLVM Toolchain path.
    pub path: PathBuf,
    /// The repository containing LLVM sources.
    pub repository_url: String,
    /// LLVM Version ["15", "16", "17"].
    pub version: String,
}

impl Llvm {
    #[cfg(unix)]
    fn installation_marker(&self) -> PathBuf {
        self.path.join(if self.extended {
            ".espup-installed-extended"
        } else {
            ".espup-installed"
        })
    }

    #[cfg(unix)]
    fn invalidate_installation_markers(&self) -> Result<(), Error> {
        for marker in [
            self.path.join(".espup-installed"),
            self.path.join(".espup-installed-extended"),
        ] {
            match fs::symlink_metadata(&marker) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                    fs::remove_dir_all(marker)?;
                }
                Ok(_) => fs::remove_file(marker)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Gets the name of the LLVM arch based on the host triple.
    fn get_arch(host_triple: &HostTriple, version: &str) -> String {
        if version == DEFAULT_LLVM_17_VERSION
            || version == DEFAULT_LLVM_18_VERSION
            || version == DEFAULT_LLVM_19_VERSION
            || version == DEFAULT_LLVM_20_VERSION
            || version == DEFAULT_LLVM_21_VERSION
            || version == DEFAULT_LLVM_22_VERSION
        {
            let arch = match host_triple {
                HostTriple::Aarch64AppleDarwin => "aarch64-apple-darwin",
                HostTriple::X86_64AppleDarwin => "x86_64-apple-darwin",
                HostTriple::X86_64UnknownLinuxGnu => "x86_64-linux-gnu",
                HostTriple::Aarch64UnknownLinuxGnu => "aarch64-linux-gnu",
                // There is no ARM64 Windows build; ARM64 Windows runs the x86_64 one emulated.
                HostTriple::X86_64PcWindowsMsvc
                | HostTriple::X86_64PcWindowsGnu
                | HostTriple::Aarch64PcWindowsMsvc => "x86_64-w64-mingw32",
            };
            arch.to_string()
        } else {
            let arch = match host_triple {
                HostTriple::Aarch64AppleDarwin => "macos-arm64",
                HostTriple::X86_64AppleDarwin => "macos",
                HostTriple::X86_64UnknownLinuxGnu => "linux-amd64",
                HostTriple::Aarch64UnknownLinuxGnu => "linux-arm64",
                HostTriple::X86_64PcWindowsMsvc
                | HostTriple::X86_64PcWindowsGnu
                | HostTriple::Aarch64PcWindowsMsvc => "win64",
            };
            arch.to_string()
        }
    }

    /// Gets the binary path.
    fn get_lib_path(&self) -> String {
        match std::cfg!(windows) {
            true => format!("{}/esp-clang/bin", self.path.to_str().unwrap()).replace('/', "\\"),
            false => format!("{}/esp-clang/lib", self.path.to_str().unwrap()),
        }
    }

    /// Gets the binary path of clang
    fn get_bin_path(&self) -> String {
        match std::cfg!(windows) {
            true => format!("{}/esp-clang/bin/clang.exe", self.path.to_str().unwrap())
                .replace('/', "\\"),
            false => format!("{}/esp-clang/bin/clang", self.path.to_str().unwrap()),
        }
    }

    /// Gets the lines of the export file for this installation.
    fn exports(&self) -> Vec<String> {
        let mut exports = if cfg!(windows) {
            vec![
                format!(
                    "$Env:LIBCLANG_PATH = \"{}\\libclang.dll\"",
                    self.get_lib_path()
                ),
                format!("$Env:PATH = \"{};\" + $Env:PATH", self.get_lib_path()),
            ]
        } else {
            vec![format!("export LIBCLANG_PATH=\"{}\"", self.get_lib_path())]
        };
        if self.extended {
            exports.push(if cfg!(windows) {
                format!("$Env:CLANG_PATH = \"{}\"", self.get_bin_path())
            } else {
                format!("export CLANG_PATH=\"{}\"", self.get_bin_path())
            });
        }
        exports
    }

    /// Gets the lines of the export file for the files that exist in `path`, an installation
    /// directory.
    pub(super) fn existing_exports(path: PathBuf) -> Vec<String> {
        let mut llvm = Self {
            path,
            ..Default::default()
        };
        if !Path::new(&llvm.get_lib_path()).is_dir() {
            return vec![];
        }
        llvm.extended = Path::new(&llvm.get_bin_path()).is_file();
        llvm.exports()
    }

    /// Create a new instance with default values and proper toolchain version.
    pub fn new(
        toolchain_path: &Path,
        host_triple: &HostTriple,
        extended: bool,
        xtensa_rust_version: &str,
    ) -> Result<Self, Error> {
        let re_extended: Regex = Regex::new(RE_EXTENDED_SEMANTIC_VERSION).unwrap();
        let (major, minor, patch, subpatch) = match re_extended.captures(xtensa_rust_version) {
            Some(version) => (
                version.get(1).unwrap().as_str().parse::<u8>().unwrap(),
                version.get(2).unwrap().as_str().parse::<u8>().unwrap(),
                version.get(3).unwrap().as_str().parse::<u8>().unwrap(),
                version.get(4).unwrap().as_str().parse::<u8>().unwrap(),
            ),
            None => return Err(Error::InvalidVersion(xtensa_rust_version.to_string())),
        };

        // Use LLVM 15 for versions 1.69.0.0 and below and LLVM 16 for versions 1.77.0 and bellow
        let version = if (major == 1 && minor == 69 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 69)
        {
            DEFAULT_LLVM_15_VERSION.to_string()
        } else if (major == 1 && minor == 77 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 77)
        {
            DEFAULT_LLVM_16_VERSION.to_string()
        } else if (major == 1 && minor == 81 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 81)
        {
            DEFAULT_LLVM_17_VERSION.to_string()
        } else if (major == 1 && minor == 84 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 84)
        {
            DEFAULT_LLVM_18_VERSION.to_string()
        } else if (major == 1 && minor == 88 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 88)
        {
            DEFAULT_LLVM_19_VERSION.to_string()
        } else if (major == 1 && minor == 93 && patch == 0 && subpatch == 0)
            || (major == 1 && minor < 93)
        {
            DEFAULT_LLVM_20_VERSION.to_string()
        } else if major == 1 && minor < 99 {
            DEFAULT_LLVM_21_VERSION.to_string()
        } else {
            DEFAULT_LLVM_22_VERSION.to_string()
        };

        let name = if version == DEFAULT_LLVM_17_VERSION
            || version == DEFAULT_LLVM_18_VERSION
            || version == DEFAULT_LLVM_19_VERSION
            || version == DEFAULT_LLVM_20_VERSION
            || version == DEFAULT_LLVM_21_VERSION
            || version == DEFAULT_LLVM_22_VERSION
        {
            "clang-"
        } else {
            "llvm-"
        };

        let (file_name_libs, file_name_full) = {
            let file_name_full = format!(
                "{}{}-{}.tar.xz",
                name,
                version,
                Self::get_arch(host_triple, &version)
            );

            let file_name_libs = if version != DEFAULT_LLVM_17_VERSION
                && version != DEFAULT_LLVM_18_VERSION
                && version != DEFAULT_LLVM_19_VERSION
                && version != DEFAULT_LLVM_20_VERSION
                && version != DEFAULT_LLVM_21_VERSION
                && version != DEFAULT_LLVM_22_VERSION
            {
                format!("libs_{file_name_full}")
            } else {
                format!("libs-{file_name_full}")
            };

            // For LLVM 15 and 16 the "full" tarball was a superset of the "libs" tarball, so if
            // we're in extended LLVM mode we only need the "full" tarballs for those versions.
            //
            // Later LLVM versions are built such that the "full" tarball has a statically linked
            // `clang` binary and therefore doesn't contain libclang, and so then we need to fetch
            // both tarballs.
            if version == DEFAULT_LLVM_15_VERSION || version == DEFAULT_LLVM_16_VERSION {
                if extended {
                    (None, Some(file_name_full))
                } else {
                    (Some(file_name_libs), None)
                }
            } else if extended {
                (Some(file_name_libs), Some(file_name_full))
            } else {
                (Some(file_name_libs), None)
            }
        };

        let repository_url = format!("{DEFAULT_LLVM_REPOSITORY}/{version}");
        #[cfg(unix)]
        let path = toolchain_path.join(CLANG_NAME).join(&version);
        #[cfg(windows)]
        let path = toolchain_path.join(CLANG_NAME);

        Ok(Self {
            extended,
            file_name_libs,
            file_name_full,
            host_triple: host_triple.clone(),
            path,
            repository_url,
            version,
        })
    }

    /// Uninstall LLVM toolchain.
    pub async fn uninstall(toolchain_path: &Path) -> Result<(), Error> {
        info!("Uninstalling Xtensa LLVM");
        // The link has to be resolved before removing the directory that it points to.
        #[cfg(unix)]
        remove_clang_link(
            &BaseDirs::new().unwrap().home_dir().join(".espup"),
            toolchain_path,
        )?;
        let llvm_path = toolchain_path.join(CLANG_NAME);
        if llvm_path.exists() {
            #[cfg(windows)]
            if cfg!(windows) {
                let mut updated_path = append_path_separator(&get_windows_path_var()?).replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_15_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        OLD_LLVM_16_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_16_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_17_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_18_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_19_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_20_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_21_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                        DEFAULT_LLVM_22_VERSION,
                    ),
                    "",
                );
                updated_path = updated_path.replace(
                    &format!(
                        "{}\\esp-clang\\bin;",
                        llvm_path.display().to_string().replace('/', "\\"),
                    ),
                    "",
                );
                set_env_variable("PATH", strip_path_separator(&updated_path))?;
                delete_env_variable_in("LIBCLANG_PATH", toolchain_path)?;
                delete_env_variable_in("CLANG_PATH", toolchain_path)?;
            }
            remove_dir_all(&llvm_path)
                .await
                .map_err(|_| Error::RemoveDirectory(llvm_path.display().to_string()))?;
        }
        Ok(())
    }
}

/// Points the `esp-clang` link of `espup_dir` to `lib_path`, which is in `toolchain_path`.
///
/// `espup_dir` is shared by all the toolchains, so a link that works is only replaced if it
/// points into `toolchain_path`. Anything that isn't a link is kept.
#[cfg(unix)]
fn update_clang_link(
    espup_dir: &Path,
    toolchain_path: &Path,
    lib_path: &Path,
) -> Result<(), Error> {
    create_dir_all(espup_dir)
        .map_err(|_| Error::CreateDirectory(espup_dir.display().to_string()))?;
    let link = espup_dir.join("esp-clang");
    // Doesn't follow the link, so dangling links are found too.
    if let Ok(metadata) = link.symlink_metadata() {
        if !metadata.is_symlink() {
            warn!("Keeping '{}', which is not a symlink", link.display());
            return Ok(());
        }
        let target = resolve_existing(&link);
        if target.is_dir() && !target.starts_with(resolve_existing(toolchain_path)) {
            info!(
                "Keeping '{}', which points to another toolchain: '{}'. To use this one, run: ln -sfn '{}' '{}'",
                link.display(),
                target.display(),
                lib_path.display(),
                link.display()
            );
            return Ok(());
        }
        fs::remove_file(&link)?;
    }
    info!(
        "Creating symlink between '{}' and '{}'",
        lib_path.display(),
        link.display()
    );
    symlink(lib_path, link)?;
    Ok(())
}

/// Finds the LLVM of another toolchain next to `toolchain_path`, returning the path of the
/// toolchain and of the libraries.
///
/// Prefers the default toolchain, then the first one by name, and its newest complete version.
#[cfg(unix)]
fn find_other_clang(toolchain_path: &Path) -> Option<(PathBuf, PathBuf)> {
    let uninstalled = resolve_existing(toolchain_path);
    let mut toolchains: Vec<PathBuf> = fs::read_dir(toolchain_path.parent()?)
        .ok()?
        .flatten()
        // Doesn't follow symlinks, which are how rustup links custom toolchains.
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_dir()))
        .map(|entry| entry.path())
        .collect();
    toolchains.sort_by_key(|path| (!path.ends_with(DEFAULT_TOOLCHAIN_NAME), path.clone()));
    toolchains.into_iter().find_map(|toolchain| {
        let lib_path = fs::read_dir(toolchain.join(CLANG_NAME))
            .ok()?
            .flatten()
            .filter_map(|entry| Some((version_numbers(entry.file_name().to_str()?)?, entry.path())))
            .filter(|(_, path)| path.join(".espup-installed").is_file())
            .map(|(version, path)| (version, path.join("esp-clang/lib")))
            .filter(|(_, lib)| lib.is_dir() && !resolve_existing(lib).starts_with(&uninstalled))
            .max()?
            .1;
        Some((toolchain, lib_path))
    })
}

/// Returns the numbers of a version directory, such as `esp-20.1.1_20250829`, to compare them.
#[cfg(unix)]
fn version_numbers(name: &str) -> Option<Vec<u32>> {
    name.strip_prefix("esp-")?
        .split(['.', '_', '-'])
        .map(|number| number.parse().ok())
        .collect()
}

/// Points the `esp-clang` link of `espup_dir` to another toolchain if it points into
/// `toolchain_path`. If there is none, removes the link, and then `espup_dir` if it is empty.
///
/// `espup_dir` is shared by all the toolchains, so anything else in it is kept.
#[cfg(unix)]
fn remove_clang_link(espup_dir: &Path, toolchain_path: &Path) -> Result<(), Error> {
    let link = espup_dir.join("esp-clang");
    // Fails if `link` doesn't exist or isn't a link, so other files are never removed.
    if let Ok(target) = fs::read_link(&link) {
        let target = resolve_existing(&espup_dir.join(target));
        if !target.starts_with(resolve_existing(toolchain_path)) {
            debug!(
                "Keeping '{}', which points to '{}'",
                link.display(),
                target.display()
            );
            return Ok(());
        }
        debug!("Removing '{}'", link.display());
        fs::remove_file(&link)?;
        if let Some((toolchain, lib_path)) = find_other_clang(toolchain_path) {
            info!(
                "'{}' pointed to this toolchain, switching it to '{}'",
                link.display(),
                toolchain.display()
            );
            match update_clang_link(espup_dir, &toolchain, &lib_path) {
                Ok(()) => return Ok(()),
                Err(err) => warn!("Failed to switch '{}': {err}", link.display()),
            }
        }
    }
    // Only succeeds if the directory is empty. A leftover directory is harmless.
    if let Err(err) = fs::remove_dir(espup_dir) {
        debug!("Keeping '{}': {err}", espup_dir.display());
    }
    Ok(())
}

/// Resolves the symlinks of the part of `path` that exists.
///
/// `canonicalize` fails for paths that don't exist, such as the target of a dangling link.
#[cfg(unix)]
fn resolve_existing(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let resolved = ancestor.canonicalize().ok()?;
            Some(resolved.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Creates `toolchains/<name>` with an LLVM installation, and returns both directories.
    fn create_toolchain(root: &Path, name: &str) -> (PathBuf, PathBuf) {
        let toolchain = root.join("toolchains").join(name);
        let lib = toolchain.join(CLANG_NAME).join("version/esp-clang/lib");
        fs::create_dir_all(&lib).unwrap();
        (toolchain, lib)
    }

    /// Creates `.espup/esp-clang` pointing to `target`, and returns both paths.
    fn create_link(root: &Path, target: &Path) -> (PathBuf, PathBuf) {
        let espup_dir = root.join(".espup");
        let link = espup_dir.join("esp-clang");
        fs::create_dir(&espup_dir).unwrap();
        symlink(target, &link).unwrap();
        (espup_dir, link)
    }

    #[test]
    fn missing_and_dangling_clang_links_are_created() {
        let root = tempfile::tempdir().unwrap();
        let (toolchain, lib) = create_toolchain(root.path(), "esp");
        let espup_dir = root.path().join(".espup");
        let link = espup_dir.join("esp-clang");
        update_clang_link(&espup_dir, &toolchain, &lib).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), lib);

        let (removed, _) = create_toolchain(root.path(), "removed");
        fs::remove_file(&link).unwrap();
        symlink(removed.join("lib"), &link).unwrap();
        fs::remove_dir_all(removed).unwrap();
        update_clang_link(&espup_dir, &toolchain, &lib).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), lib);
    }

    #[test]
    fn clang_link_is_only_replaced_by_its_own_toolchain() {
        // `esp` is a string prefix of `esp-test`, but not its parent directory.
        for (linked, installed) in [("esp", "esp-test"), ("esp-test", "esp")] {
            let root = tempfile::tempdir().unwrap();
            let (linked, old) = create_toolchain(root.path(), linked);
            let (installed, other) = create_toolchain(root.path(), installed);
            let (espup_dir, link) = create_link(root.path(), &old);
            update_clang_link(&espup_dir, &installed, &other).unwrap();
            assert_eq!(fs::read_link(&link).unwrap(), old);

            let new = linked.join(CLANG_NAME).join("new/esp-clang/lib");
            fs::create_dir_all(&new).unwrap();
            // The same toolchain can be reached through another path.
            let alias = root.path().join("alias");
            symlink(&linked, &alias).unwrap();
            update_clang_link(&espup_dir, &alias, &new).unwrap();
            assert_eq!(fs::read_link(&link).unwrap(), new);
        }
    }

    #[test]
    fn install_does_not_replace_a_clang_path_that_is_not_a_link() {
        let root = tempfile::tempdir().unwrap();
        let (toolchain, lib) = create_toolchain(root.path(), "esp");
        let espup_dir = root.path().join(".espup");
        let other = espup_dir.join("esp-clang/other");
        fs::create_dir_all(&other).unwrap();
        update_clang_link(&espup_dir, &toolchain, &lib).unwrap();
        assert!(other.is_dir());
    }

    #[test]
    fn clang_link_to_another_toolchain_is_kept() {
        // `esp` is a string prefix of `esp-test`, but not its parent directory.
        for (linked, uninstalled) in [("esp", "b"), ("esp-test", "esp"), ("esp", "esp-test")] {
            for dangling in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let (linked, lib) = create_toolchain(root.path(), linked);
                let (uninstalled, _) = create_toolchain(root.path(), uninstalled);
                let (espup_dir, link) = create_link(root.path(), &lib);
                if dangling {
                    fs::remove_dir_all(linked).unwrap();
                }
                remove_clang_link(&espup_dir, &uninstalled).unwrap();
                assert_eq!(fs::read_link(link).unwrap(), lib);
            }
        }
    }

    #[test]
    fn own_clang_link_and_empty_directory_are_removed() {
        for dangling in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (toolchain, lib) = create_toolchain(root.path(), "esp");
            let (espup_dir, _) = create_link(root.path(), &lib);
            if dangling {
                fs::remove_dir_all(toolchain.join(CLANG_NAME)).unwrap();
            }
            remove_clang_link(&espup_dir, &toolchain).unwrap();
            assert!(!espup_dir.exists());
            assert!(toolchain.exists());
            // There is nothing left to remove.
            remove_clang_link(&espup_dir, &toolchain).unwrap();
        }
    }

    /// Creates a complete LLVM `version` in `toolchains/<name>`, and returns its libraries.
    fn create_llvm(root: &Path, name: &str, version: &str) -> PathBuf {
        let path = root.join("toolchains").join(name).join(CLANG_NAME);
        let lib = path.join(version).join("esp-clang/lib");
        fs::create_dir_all(&lib).unwrap();
        File::create(path.join(version).join(".espup-installed")).unwrap();
        lib
    }

    #[test]
    fn own_clang_link_is_switched_to_the_preferred_toolchain() {
        let root = tempfile::tempdir().unwrap();
        let old = create_llvm(root.path(), "b", "esp-20.1.1_20250829");
        let (espup_dir, link) = create_link(root.path(), &old);
        create_llvm(root.path(), "b", "esp-22.1.4_20260825");
        let default = create_llvm(root.path(), "esp", "esp-19.1.2_20250225");
        create_llvm(root.path(), "a", "esp-9.0.0_20200101");
        create_llvm(root.path(), "a", "esp-16.0.4-20231113");
        let newest = create_llvm(root.path(), "a", "esp-20.1.1_20250829");
        create_llvm(root.path(), "a", "esp-99.1.1_20250829.bak");

        for (uninstalled, expected) in [("b", &default), ("esp", &newest)] {
            let toolchain = root.path().join("toolchains").join(uninstalled);
            remove_clang_link(&espup_dir, &toolchain).unwrap();
            assert_eq!(&fs::read_link(&link).unwrap(), expected);
            fs::remove_dir_all(toolchain).unwrap();
        }
        remove_clang_link(&espup_dir, &root.path().join("toolchains/a")).unwrap();
        assert!(!espup_dir.exists());
    }

    #[test]
    fn own_clang_link_is_not_switched_to_incomplete_or_linked_toolchains() {
        let root = tempfile::tempdir().unwrap();
        let toolchains = root.path().join("toolchains");
        let lib = create_llvm(root.path(), "esp", "esp-20.1.1_20250829");
        let (espup_dir, _) = create_link(root.path(), &lib);

        create_toolchain(root.path(), "no-marker");
        let no_lib = create_llvm(root.path(), "no-lib", "esp-20.1.1_20250829");
        fs::remove_dir(no_lib).unwrap();
        fs::create_dir(toolchains.join("no-llvm")).unwrap();
        fs::write(toolchains.join("file"), "").unwrap();
        // These lead to the uninstalled toolchain.
        symlink(toolchains.join("esp"), toolchains.join("alias")).unwrap();
        fs::create_dir(toolchains.join("alias-llvm")).unwrap();
        symlink(
            toolchains.join("esp").join(CLANG_NAME),
            toolchains.join("alias-llvm").join(CLANG_NAME),
        )
        .unwrap();

        remove_clang_link(&espup_dir, &toolchains.join("esp")).unwrap();
        assert!(!espup_dir.exists());
    }

    #[test]
    fn own_clang_link_is_found_through_symlinked_parents() {
        for dangling in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let real = root.path().join("real");
            let alias = root.path().join("alias");
            let (toolchain, lib) = create_toolchain(&real, "esp");
            symlink(&real, &alias).unwrap();
            let (espup_dir, _) = create_link(root.path(), &lib);
            if dangling {
                fs::remove_dir_all(toolchain.join(CLANG_NAME)).unwrap();
            }
            remove_clang_link(&espup_dir, &alias.join("toolchains/esp")).unwrap();
            assert!(!espup_dir.exists());
        }
    }

    #[test]
    fn other_files_in_the_espup_directory_are_kept() {
        let root = tempfile::tempdir().unwrap();
        let (toolchain, lib) = create_toolchain(root.path(), "esp");
        let (espup_dir, link) = create_link(root.path(), &lib);
        let other = espup_dir.join("other");
        fs::write(&other, "data").unwrap();
        remove_clang_link(&espup_dir, &toolchain).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "data");
    }

    #[test]
    fn clang_path_that_is_not_a_link_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (toolchain, _) = create_toolchain(root.path(), "esp");
        let espup_dir = root.path().join(".espup");
        let clang = espup_dir.join("esp-clang");

        fs::create_dir_all(&clang).unwrap();
        remove_clang_link(&espup_dir, &toolchain).unwrap();
        assert!(clang.is_dir());

        fs::remove_dir(&clang).unwrap();
        fs::write(&clang, "data").unwrap();
        remove_clang_link(&espup_dir, &toolchain).unwrap();
        assert_eq!(fs::read_to_string(&clang).unwrap(), "data");
    }

    #[tokio::test]
    async fn failed_download_is_not_reused_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut llvm = Llvm::new(dir.path(), &HostTriple::default(), true, "1.88.0.0").unwrap();
        fs::create_dir_all(&llvm.path).unwrap();
        let base_marker = llvm.path.join(".espup-installed");
        File::create(&base_marker).unwrap();
        // An unsupported URL scheme fails without contacting a server.
        llvm.repository_url = "invalid://archive".into();
        assert!(llvm.install().await.is_err());
        assert!(llvm.path.is_dir());
        assert!(!base_marker.exists());
        assert!(!llvm.installation_marker().is_file());
        assert!(llvm.install().await.is_err());
        assert!(!llvm.installation_marker().is_file());
    }

    #[test]
    fn partial_installation_and_headers_are_not_completion_markers() {
        let dir = tempfile::tempdir().unwrap();
        let mut llvm = Llvm::new(dir.path(), &HostTriple::default(), false, "1.88.0.0").unwrap();
        std::fs::create_dir_all(llvm.path.join("esp-clang/include")).unwrap();
        assert!(!llvm.installation_marker().is_file());
        std::fs::create_dir(llvm.installation_marker()).unwrap();
        assert!(!llvm.installation_marker().is_file());
        std::fs::remove_dir(llvm.installation_marker()).unwrap();
        File::create(llvm.installation_marker()).unwrap();
        assert!(llvm.installation_marker().is_file());
        llvm.extended = true;
        assert!(!llvm.installation_marker().is_file());
        File::create(llvm.installation_marker()).unwrap();
        assert!(llvm.installation_marker().is_file());
    }
}

#[async_trait]
impl Installable for Llvm {
    async fn install(&self) -> Result<Vec<String>, Error> {
        #[cfg(unix)]
        let is_installed = self.installation_marker().is_file();
        #[cfg(windows)]
        let marker = VersionMarker::new(self.path.join(".espup-installed"));
        #[cfg(windows)]
        let extended_marker = VersionMarker::new(self.path.join(".espup-installed-extended"));
        #[cfg(windows)]
        let is_installed = marker.matches(&self.version)
            && (!self.extended || extended_marker.matches(&self.version));

        if is_installed {
            warn!(
                "Previous installation of LLVM exists in: '{}'. Reusing this installation",
                self.path.to_str().unwrap()
            );
        } else {
            #[cfg(unix)]
            self.invalidate_installation_markers()?;
            #[cfg(windows)]
            {
                marker.invalidate()?;
                extended_marker.invalidate()?;
            }
            info!("Installing Xtensa LLVM");
            if let Some(file_name_libs) = &self.file_name_libs {
                #[cfg(unix)]
                let download_name = "idf_tool_xtensa_elf_clang.libs.tar.xz";
                // Do not resume another version's partial archive in the shared Windows directory.
                #[cfg(windows)]
                let download_name = file_name_libs;
                download_file(
                    format!("{}/{}", self.repository_url, file_name_libs),
                    download_name,
                    self.path.to_str().unwrap(),
                    true,
                    false,
                )
                .await?;
            }
            if let Some(file_name_full) = &self.file_name_full {
                #[cfg(unix)]
                let download_name = "idf_tool_xtensa_elf_clang.full.tar.xz";
                #[cfg(windows)]
                let download_name = file_name_full;
                download_file(
                    format!("{}/{}", self.repository_url, file_name_full),
                    download_name,
                    self.path.to_str().unwrap(),
                    true,
                    false,
                )
                .await?;
            }
            #[cfg(windows)]
            {
                marker.complete(&self.version)?;
                if self.extended {
                    extended_marker.complete(&self.version)?;
                }
            }
        }
        #[cfg(unix)]
        {
            // Only completed extraction counts as an installation, not a download directory.
            File::create(self.installation_marker())?;
            if self.extended {
                File::create(self.path.join(".espup-installed"))?;
            }
        }
        // Set environment variables.
        #[cfg(windows)]
        if cfg!(windows) {
            let libclang_dll = format!("{}\\libclang.dll", self.get_lib_path());
            unsafe {
                env::set_var("LIBCLANG_BIN_PATH", self.get_lib_path());
                env::set_var("LIBCLANG_PATH", libclang_dll);
            }
        }
        #[cfg(unix)]
        if cfg!(unix) {
            let espup_dir = BaseDirs::new().unwrap().home_dir().join(".espup");
            // The versions of a toolchain are in `<toolchain>/<CLANG_NAME>`.
            let toolchain_path = self.path.ancestors().nth(2).unwrap_or(&self.path);
            update_clang_link(&espup_dir, toolchain_path, Path::new(&self.get_lib_path()))?;
        }

        #[cfg(windows)]
        if self.extended {
            unsafe {
                env::set_var("CLANG_PATH", self.get_bin_path());
            }
        }

        Ok(self.exports())
    }

    fn name(&self) -> String {
        "LLVM".to_string()
    }
}

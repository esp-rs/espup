//! LLVM Toolchain source and installation tools.

#[cfg(windows)]
use crate::{
    env::{
        append_path_separator, delete_env_variable, get_windows_path_var, set_env_variable,
        strip_path_separator,
    },
    toolchain::version_marker::VersionMarker,
};
use crate::{
    error::Error,
    host_triple::HostTriple,
    toolchain::{
        Installable, checksum::fetch_sha256, download_verified_file,
        rust::RE_EXTENDED_SEMANTIC_VERSION,
    },
};
use async_trait::async_trait;
#[cfg(unix)]
use directories::BaseDirs;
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

    /// Gets the name of the file with the checksum of an archive of the release, if any.
    fn checksum_file_name(&self, archive: &str) -> Option<String> {
        let version = &self.version;
        match version.as_str() {
            DEFAULT_LLVM_15_VERSION | DEFAULT_LLVM_16_VERSION => None,
            // The "libs" archives of these releases are listed in their own file.
            DEFAULT_LLVM_18_VERSION | DEFAULT_LLVM_19_VERSION | DEFAULT_LLVM_20_VERSION
                if archive.starts_with("libs-") =>
            {
                Some(format!("libs-clang-{version}-checksum.sha256"))
            }
            _ => Some(format!("clang-{version}-checksum.sha256")),
        }
    }

    /// Gets the expected hash of an archive of the release, if it was published.
    async fn archive_sha256(&self, archive: &str) -> Result<Option<String>, Error> {
        let Some(checksum_file) = self.checksum_file_name(archive) else {
            info!(
                "Can't verify '{archive}': there are no published checksums for LLVM {}",
                self.version
            );
            return Ok(None);
        };
        fetch_sha256(&format!("{}/{checksum_file}", self.repository_url), archive).await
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
                delete_env_variable("LIBCLANG_PATH")?;
                delete_env_variable("CLANG_PATH")?;
            }
            remove_dir_all(&llvm_path)
                .await
                .map_err(|_| Error::RemoveDirectory(llvm_path.display().to_string()))?;
            #[cfg(unix)]
            if cfg!(unix) {
                let espup_dir = BaseDirs::new().unwrap().home_dir().join(".espup");

                if espup_dir.exists() {
                    remove_dir_all(espup_dir.display().to_string())
                        .await
                        .map_err(|_| Error::RemoveDirectory(espup_dir.display().to_string()))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::toolchain::checksum::tests::TestServer;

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
    fn checksum_files_match_the_published_ones() {
        for (rust_version, libs, full) in [
            ("1.69.0.0", None, None),
            ("1.77.0.0", None, None),
            ("1.81.0.0", Some("clang-"), Some("clang-")),
            ("1.84.0.0", Some("libs-clang-"), Some("clang-")),
            ("1.88.0.0", Some("libs-clang-"), Some("clang-")),
            ("1.93.0.0", Some("libs-clang-"), Some("clang-")),
            ("1.98.0.0", Some("clang-"), Some("clang-")),
            ("1.99.0.0", Some("clang-"), Some("clang-")),
        ] {
            for extended in [false, true] {
                let host = HostTriple::default();
                let llvm = Llvm::new(Path::new(""), &host, extended, rust_version).unwrap();
                for (archive, prefix) in
                    [(&llvm.file_name_libs, libs), (&llvm.file_name_full, full)]
                {
                    if let Some(archive) = archive {
                        assert_eq!(
                            llvm.checksum_file_name(archive),
                            prefix.map(|name| format!("{name}{}-checksum.sha256", llvm.version)),
                            "{archive}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn unverified_archives_are_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let mut llvm = Llvm::new(dir.path(), &HostTriple::default(), false, "1.99.0.0").unwrap();
        let archive = llvm.file_name_libs.clone().unwrap();
        let checksum_file = llvm.checksum_file_name(&archive).unwrap();
        // If it wasn't verified, extracting this archive would fail with another error.
        let content = b"not an archive".to_vec();

        let sums = format!("{} *{archive}\n", "0".repeat(64)).into_bytes();
        let server = TestServer::new([
            (checksum_file.clone(), "200 OK", sums),
            (archive.clone(), "200 OK", content.clone()),
        ]);
        llvm.repository_url = server.url.clone();
        assert!(matches!(
            llvm.install().await,
            Err(Error::ChecksumMismatch { archive: name, .. }) if name == archive
        ));
        assert!(fs::read_dir(&llvm.path).unwrap().next().is_none());

        // The archive isn't even downloaded if the checksum file is unavailable.
        let server = TestServer::new([
            (checksum_file, "503 Service Unavailable", vec![]),
            (archive.clone(), "200 OK", content),
        ]);
        llvm.repository_url = server.url.clone();
        assert!(matches!(llvm.install().await, Err(Error::HttpError(_))));
        assert!(!server.requests().iter().any(|(path, _)| *path == archive));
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
        let mut exports: Vec<String> = Vec::new();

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
                let sha256 = self.archive_sha256(file_name_libs).await?;
                download_verified_file(
                    format!("{}/{}", self.repository_url, file_name_libs),
                    download_name,
                    self.path.to_str().unwrap(),
                    true,
                    false,
                    sha256.as_deref(),
                )
                .await?;
            }
            if let Some(file_name_full) = &self.file_name_full {
                #[cfg(unix)]
                let download_name = "idf_tool_xtensa_elf_clang.full.tar.xz";
                #[cfg(windows)]
                let download_name = file_name_full;
                let sha256 = self.archive_sha256(file_name_full).await?;
                download_verified_file(
                    format!("{}/{}", self.repository_url, file_name_full),
                    download_name,
                    self.path.to_str().unwrap(),
                    true,
                    false,
                    sha256.as_deref(),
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
            exports.push(format!("$Env:LIBCLANG_PATH = \"{libclang_dll}\""));
            exports.push(format!(
                "$Env:PATH = \"{};\" + $Env:PATH",
                self.get_lib_path()
            ));
            unsafe {
                env::set_var("LIBCLANG_BIN_PATH", self.get_lib_path());
                env::set_var("LIBCLANG_PATH", libclang_dll);
            }
        }
        #[cfg(unix)]
        if cfg!(unix) {
            exports.push(format!("export LIBCLANG_PATH=\"{}\"", self.get_lib_path()));
            let espup_dir = BaseDirs::new().unwrap().home_dir().join(".espup");

            if !espup_dir.exists() {
                create_dir_all(espup_dir.display().to_string())
                    .map_err(|_| Error::CreateDirectory(espup_dir.display().to_string()))?;
            }
            let llvm_symlink_path = espup_dir.join("esp-clang");
            // `exists()` follows the link, so a dangling symlink would be kept.
            if llvm_symlink_path.symlink_metadata().is_ok() {
                remove_dir_all(&llvm_symlink_path)
                    .await
                    .map_err(|_| Error::RemoveDirectory(llvm_symlink_path.display().to_string()))?;
            }
            info!(
                "Creating symlink between '{}' and '{}'",
                self.get_lib_path(),
                llvm_symlink_path.display()
            );
            symlink(self.get_lib_path(), llvm_symlink_path)?;
        }

        if self.extended {
            #[cfg(windows)]
            if cfg!(windows) {
                exports.push(format!("$Env:CLANG_PATH = \"{}\"", self.get_bin_path()));
                unsafe {
                    env::set_var("CLANG_PATH", self.get_bin_path());
                }
            }
            #[cfg(unix)]
            exports.push(format!("export CLANG_PATH=\"{}\"", self.get_bin_path()));
        }

        Ok(exports)
    }

    fn name(&self) -> String {
        "LLVM".to_string()
    }
}

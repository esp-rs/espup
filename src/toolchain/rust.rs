//! Xtensa Rust Toolchain source and installation tools.

use crate::{
    error::Error,
    host_triple::HostTriple,
    toolchain::{
        Installable, download_file,
        gcc::{RISCV_GCC, XTENSA_GCC},
        github_latest_release_tag, github_query,
        llvm::CLANG_NAME,
        swap::{SwapError, swap_toolchain},
        version_marker::VersionMarker,
    },
};
use async_trait::async_trait;
use directories::BaseDirs;
use log::{debug, info, warn};
use miette::Result;
use regex::Regex;
use std::{
    env,
    ffi::OsStr,
    fmt::Debug,
    fs::{create_dir_all, read_dir},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{Builder, TempDir};
use tokio::{
    fs::{remove_dir_all, remove_file},
    task::block_in_place,
};

/// Xtensa Rust Toolchain repository
const DEFAULT_XTENSA_RUST_REPOSITORY: &str =
    "https://github.com/esp-rs/rust-build/releases/download";

/// Xtensa Rust Toolchain GitHub repository
const XTENSA_RUST_GITHUB_REPOSITORY: &str = "esp-rs/rust-build";

/// Xtensa Rust Toolchain API URL
const XTENSA_RUST_API_URL: &str =
    "https://api.github.com/repos/esp-rs/rust-build/releases?page=1&per_page=100";

/// Xtensa Rust Toolchain version regex.
pub const RE_EXTENDED_SEMANTIC_VERSION: &str = r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)\.(?P<subpatch>0|[1-9]\d*)$";
/// Matches version strings with 1-4 parts.
pub const RE_ANY_SEMANTIC_VERSION: &str =
    r"^(0|[1-9]\d*)(\.(0|[1-9]\d*)(\.(0|[1-9]\d*)(\.(0|[1-9]\d*))?)?)?$";

/// File recording a complete installation of the Xtensa Rust toolchain.
pub(super) const RUST_MARKER: &str = ".espup-installed";

#[derive(Debug, Clone, Default)]
pub struct XtensaRust {
    /// Path to the cargo home directory.
    pub cargo_home: PathBuf,
    /// Xtensa Rust toolchain file.
    pub dist_file: String,
    /// Xtensa Rust toolchain URL.
    pub dist_url: String,
    /// Host triple.
    pub host_triple: String,
    /// LLVM Toolchain path.
    pub path: PathBuf,
    /// Path to the rustup home directory.
    pub rustup_home: PathBuf,
    #[cfg(unix)]
    /// Xtensa Src Rust toolchain file.
    pub src_dist_file: String,
    #[cfg(unix)]
    /// Xtensa Src Rust toolchain URL.
    pub src_dist_url: String,
    /// Xtensa Rust toolchain destination path.
    pub toolchain_destination: PathBuf,
    /// Xtensa Rust Toolchain version.
    pub version: String,
}

impl XtensaRust {
    /// Get the latest version of Xtensa Rust toolchain.
    pub async fn get_latest_version() -> Result<String, Error> {
        let tag = github_latest_release_tag(XTENSA_RUST_GITHUB_REPOSITORY).await?;
        let version = tag.strip_prefix('v').unwrap_or(&tag).to_string();

        if !Regex::new(RE_EXTENDED_SEMANTIC_VERSION)
            .unwrap()
            .is_match(&version)
        {
            return Err(Error::InvalidVersion(version));
        }

        debug!("Latest Xtensa Rust version: {version}");
        Ok(version)
    }

    /// Create a new instance.
    pub fn new(toolchain_version: &str, host_triple: &HostTriple, toolchain_path: &Path) -> Self {
        let artifact_extension = get_artifact_extension(host_triple);
        let version = toolchain_version.to_string();
        let dist = format!("rust-{version}-{host_triple}");
        let dist_file = format!("{dist}.{artifact_extension}");
        let dist_url = format!("{DEFAULT_XTENSA_RUST_REPOSITORY}/v{version}/{dist_file}");
        #[cfg(unix)]
        let src_dist = format!("rust-src-{version}");
        #[cfg(unix)]
        let src_dist_file = format!("{src_dist}.{artifact_extension}");
        #[cfg(unix)]
        let src_dist_url = format!("{DEFAULT_XTENSA_RUST_REPOSITORY}/v{version}/{src_dist_file}");
        let cargo_home = get_cargo_home();
        let rustup_home = get_rustup_home();
        let toolchain_destination = toolchain_path.to_path_buf();

        Self {
            cargo_home,
            dist_file,
            dist_url,
            host_triple: host_triple.to_string(),
            path: toolchain_path.to_path_buf(),
            rustup_home,
            #[cfg(unix)]
            src_dist_file,
            #[cfg(unix)]
            src_dist_url,
            toolchain_destination,
            version,
        }
    }

    /// Retrieves the latest version of the Xtensa toolchain.
    ///
    /// Note that this function issues a GitHub API request to retrieve the latest version of the Xtensa toolchain.
    pub fn find_latest_version_on_github(version: &str) -> Result<String, Error> {
        debug!("Parsing Xtensa Rust version: {version}");
        let json = github_query(XTENSA_RUST_API_URL)?;

        let mut candidates: Vec<String> = Vec::new();
        for release in json.as_array().unwrap() {
            candidates.push(release["tag_name"].to_string().replace(['\"', 'v'], ""));
        }

        Self::find_latest_version(version, &candidates)
    }

    /// Find the latest matching version of the Xtensa toolchain.
    ///
    /// This function takes a version string and a list of candidate versions and returns the latest matching version.
    /// If no matching version is found, it returns an error.
    ///
    /// The list of candidate versions is expected to be given in the extended semantic version format.
    fn find_latest_version(version: &str, candidates: &[String]) -> Result<String, Error> {
        lazy_static::lazy_static! {
            static ref RE_EXTENDED: Regex = Regex::new(RE_EXTENDED_SEMANTIC_VERSION).unwrap();
            static ref RE_ANY_SEMVER: Regex = Regex::new(RE_ANY_SEMANTIC_VERSION).unwrap();
        };

        if !RE_ANY_SEMVER.is_match(version) {
            return Err(Error::InvalidVersion(version.to_string()));
        }

        let extract_version_components = |version: &str| -> (u8, u8, u8, u8) {
            RE_EXTENDED
                .captures(version)
                .and_then(|cap| {
                    let major = cap.name("major").unwrap().as_str().parse().ok()?;
                    let minor = cap.name("minor").unwrap().as_str().parse().ok()?;
                    let patch = cap.name("patch").unwrap().as_str().parse().ok()?;
                    let subpatch = cap.name("subpatch").unwrap().as_str().parse().ok()?;
                    Some((major, minor, patch, subpatch))
                })
                .unwrap_or_else(|| panic!("Version {version} is not in the extended semver format"))
        };

        // Match complete components: `1.8` must not match `1.82`, and a full
        // version such as `1.82.0.1` must not match `1.82.0.10`.
        let component_count = version.split('.').count();
        let candidates = candidates.iter().filter(|candidate| {
            candidate
                .split('.')
                .take(component_count)
                .eq(version.split('.'))
        });

        // Now find the latest
        let max_version = candidates
            .map(move |candidate| {
                let components = extract_version_components(candidate.as_str());

                (candidate, components)
            })
            .max_by_key(|(_, components)| *components)
            .map(|(version, _)| version.clone());

        match max_version {
            Some(version) => Ok(version),
            None => Err(Error::VersionNotFound(version.to_string())),
        }
    }

    /// Checks that the requested version was released for the host.
    pub(super) fn check_host_support(version: &str, host_triple: &HostTriple) -> Result<(), Error> {
        // Hosts that esp-rs/rust-build no longer releases toolchains for.
        let last_version = match host_triple {
            // See https://github.com/esp-rs/rust-build/issues/311
            HostTriple::X86_64AppleDarwin => "1.90.0.0",
            HostTriple::X86_64PcWindowsGnu => "1.87.0.0",
            _ => return Ok(()),
        };
        let components = |version: &str| -> Option<Vec<u64>> {
            version.split('.').map(|part| part.parse().ok()).collect()
        };
        if components(version) > components(last_version) {
            return Err(Error::UnsupportedHostVersion {
                host: host_triple.to_string(),
                version: version.to_string(),
                last_version: last_version.to_string(),
            });
        }
        Ok(())
    }

    /// Content of the marker of a complete installation.
    ///
    /// Includes the host, so an installation for the wrong host is not reused.
    fn marker_content(&self) -> String {
        format!("{}-{}", self.version, self.host_triple)
    }

    /// Whether this version is completely installed.
    ///
    /// Does not run `rustc`, which can fail on hosts that need to patch the
    /// installed binaries, such as NixOS.
    fn is_installed(&self) -> bool {
        VersionMarker::new(self.toolchain_destination.join(RUST_MARKER))
            .matches(&self.marker_content())
            && rustc_path(&self.toolchain_destination).is_file()
    }

    /// Downloads the complete toolchain into `staged`, using `work_dir` for temporary files.
    async fn stage(&self, work_dir: &Path, staged: &Path) -> Result<(), Error> {
        #[cfg(unix)]
        {
            let dist_dir = work_dir.join("dist");
            let dist_dir_path = &dist_dir.display().to_string();

            download_file(
                self.src_dist_url.clone(),
                "rust-src.tar.xz",
                dist_dir_path,
                true,
                false,
            )
            .await?;

            download_file(
                self.dist_url.clone(),
                "rust.tar.xz",
                dist_dir_path,
                true,
                false,
            )
            .await?;

            info!("Installing 'rust' component for Xtensa Rust toolchain");

            if !block_in_place(|| {
                Command::new("/usr/bin/env")
                    .arg("bash")
                    .arg(format!(
                        "{}/rust-nightly-{}/install.sh",
                        dist_dir_path, self.host_triple,
                    ))
                    .arg(format!("--destdir={}", staged.display()))
                    .arg("--prefix=''")
                    .arg("--without=rust-docs-json-preview,rust-docs")
                    .arg("--disable-ldconfig")
                    .stdout(Stdio::null())
                    .output()
            })?
            .status
            .success()
            {
                return Err(Error::XtensaRust);
            }

            info!("Installing 'rust-src' component for Xtensa Rust toolchain");
            if !block_in_place(|| {
                Command::new("/usr/bin/env")
                    .arg("bash")
                    .arg(format!("{dist_dir_path}/rust-src-nightly/install.sh"))
                    .arg(format!("--destdir={}", staged.display()))
                    .arg("--prefix=''")
                    .arg("--disable-ldconfig")
                    .stdout(Stdio::null())
                    .output()
            })?
            .status
            .success()
            {
                return Err(Error::XtensaRustSrc);
            }
        }
        // Some platfroms like Windows are available in single bundle rust + src, because install
        // script in dist is not available for the plaform. It's sufficient to extract the toolchain
        #[cfg(windows)]
        {
            let _ = work_dir;
            download_file(
                self.dist_url.clone(),
                "rust.zip",
                &staged.display().to_string(),
                true,
                true,
            )
            .await?;
        }

        // Never replace a working toolchain with an archive that has an unexpected layout.
        if !rustc_path(staged).is_file() {
            return Err(Error::XtensaRust);
        }
        Ok(())
    }

    /// Replaces the installed toolchain with the one in `staged`, and deletes `work_dir`.
    ///
    /// Must not be `async`: if another component fails, this task is cancelled at the next
    /// `await`, which would leave the toolchain half replaced.
    fn replace_toolchain(&self, work_dir: TempDir, staged: &Path) -> Result<(), Error> {
        let toolchain = &self.toolchain_destination;
        match swap_toolchain(toolchain, work_dir.path(), staged, &self.marker_content()) {
            Ok(()) => {}
            Err(SwapError::Restored(error)) => {
                return Err(Error::ReplaceToolchain {
                    toolchain: toolchain.display().to_string(),
                    error,
                });
            }
            Err(SwapError::NotRestored {
                error,
                restore_error,
                backup,
            }) => {
                // The working directory has the only copy of the previous files.
                let _ = work_dir.keep();
                return Err(Error::RestoreToolchain {
                    toolchain: toolchain.display().to_string(),
                    error,
                    restore_error,
                    backup: backup.display().to_string(),
                });
            }
        }
        if let Err(err) = work_dir.close() {
            warn!("Failed to remove the files of the previous toolchain: {err}");
        }
        Ok(())
    }

    /// Removes the Xtensa Rust toolchain.
    pub async fn uninstall(toolchain_path: &Path) -> Result<(), Error> {
        info!("Uninstalling Xtensa Rust toolchain");
        // Without the marker, a partially removed toolchain can't be reused.
        VersionMarker::new(toolchain_path.join(RUST_MARKER)).invalidate()?;
        for entry in read_dir(toolchain_path)? {
            let entry = entry?;
            if is_rust_entry(&entry.file_name()) {
                let entry_path = entry.path();
                if entry_path.is_dir() {
                    remove_dir_all(&entry_path)
                        .await
                        .map_err(|_| Error::RemoveDirectory(entry_path.display().to_string()))?;
                } else {
                    remove_file(&entry_path).await?;
                }
            }
        }
        Ok(())
    }
}

/// Whether an entry of the toolchain directory belongs to Xtensa Rust, and not to GCC or LLVM.
///
/// GCC archives are downloaded next to the directories on Windows, with names that only
/// start with the directory name, so partial matches must be excluded too.
pub(super) fn is_rust_entry(file_name: &OsStr) -> bool {
    let file_name = file_name.to_string_lossy();
    ![RISCV_GCC, XTENSA_GCC, CLANG_NAME]
        .iter()
        .any(|component| file_name.contains(component))
}

/// Path of the `rustc` binary of a toolchain.
fn rustc_path(toolchain_path: &Path) -> PathBuf {
    toolchain_path
        .join("bin")
        .join(format!("rustc{}", env::consts::EXE_SUFFIX))
}

#[async_trait]
impl Installable for XtensaRust {
    async fn install(&self) -> Result<Vec<String>, Error> {
        let toolchain = &self.toolchain_destination;
        if self.is_installed() {
            warn!(
                "Previous installation of Xtensa Rust {} exists in: '{}'. Reusing this installation",
                self.version,
                toolchain.display()
            );
            return Ok(vec![]);
        }
        if toolchain.join("bin").exists() && !toolchain.join(RUST_MARKER).exists() {
            warn!(
                "The Xtensa Rust toolchain in '{}' is incomplete or was installed by an older version of espup, reinstalling it",
                toolchain.display()
            );
        }

        info!("Installing Xtensa Rust {} toolchain", self.version);

        // Work inside the toolchain directory: it's in the same filesystem as the files to
        // replace, rustup doesn't list it as a toolchain and, unlike `$RUSTUP_HOME/tmp`,
        // `rustup update` doesn't empty it. If espup is killed, the next successful
        // installation or `espup uninstall` removes it with the other Rust entries.
        create_dir_all(toolchain)
            .map_err(|_| Error::CreateDirectory(toolchain.display().to_string()))?;
        let work_dir = Builder::new()
            .prefix(".espup-staging-")
            .tempdir_in(toolchain)?;
        let staged = work_dir.path().join("new");
        self.stage(work_dir.path(), &staged).await?;

        block_in_place(|| self.replace_toolchain(work_dir, &staged))?;

        Ok(vec![]) // No exports
    }

    fn name(&self) -> String {
        "Xtensa Rust".to_string()
    }
}

#[derive(Debug, Clone)]
pub struct RiscVTarget {
    /// Stable Rust toolchain version.
    pub stable_version: String,
}

impl RiscVTarget {
    /// Create a crate instance.
    pub fn new(stable_version: &str) -> Self {
        RiscVTarget {
            stable_version: stable_version.to_string(),
        }
    }

    /// Uninstalls the RISC-V target.
    pub fn uninstall(stable_version: &str) -> Result<(), Error> {
        info!("Uninstalling RISC-V target");

        if !Command::new("rustup")
            .args([
                "target",
                "remove",
                "--toolchain",
                stable_version,
                "riscv32imc-unknown-none-elf",
                "riscv32imac-unknown-none-elf",
                "riscv32imafc-unknown-none-elf",
            ])
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Err(Error::UninstallRiscvTarget);
        }
        Ok(())
    }
}

#[async_trait]
impl Installable for RiscVTarget {
    async fn install(&self) -> Result<Vec<String>, Error> {
        info!(
            "Installing RISC-V Rust targets ('riscv32imc-unknown-none-elf', 'riscv32imac-unknown-none-elf' and 'riscv32imafc-unknown-none-elf') for '{}' toolchain",
            self.stable_version
        );

        if !block_in_place(|| {
            Command::new("rustup")
                .args([
                    "toolchain",
                    "install",
                    &self.stable_version,
                    "--profile",
                    "minimal",
                    "--component",
                    "rust-src",
                    "--target",
                    "riscv32imc-unknown-none-elf",
                    "--target",
                    "riscv32imac-unknown-none-elf",
                    "--target",
                    "riscv32imafc-unknown-none-elf",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        })?
        .success()
        {
            return Err(Error::InstallRiscvTarget(self.stable_version.clone()));
        }

        Ok(vec![]) // No exports
    }

    fn name(&self) -> String {
        "RISC-V Rust target".to_string()
    }
}

/// Gets the artifact extension based on the host architecture.
fn get_artifact_extension(host_triple: &HostTriple) -> &str {
    match host_triple {
        HostTriple::X86_64PcWindowsMsvc
        | HostTriple::X86_64PcWindowsGnu
        | HostTriple::Aarch64PcWindowsMsvc => "zip",
        _ => "tar.xz",
    }
}

/// Gets the default cargo home path.
fn get_cargo_home() -> PathBuf {
    PathBuf::from(env::var("CARGO_HOME").unwrap_or_else(|_e| {
        format!(
            "{}",
            BaseDirs::new().unwrap().home_dir().join(".cargo").display()
        )
    }))
}

/// Validates a toolchain name as a single directory name on all supported hosts.
pub fn validate_toolchain_name(name: &str) -> Result<String, Error> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '\0'])
        || name.ends_with(['.', ' '])
    {
        return Err(Error::InvalidToolchainName(name.to_string()));
    }
    Ok(name.to_string())
}

/// Gets a named toolchain path without allowing traversal outside the toolchains directory.
pub fn get_toolchain_path(name: &str) -> Result<PathBuf, Error> {
    let name = validate_toolchain_name(name)?;
    Ok(get_rustup_home().join("toolchains").join(name))
}

/// Gets the default rustup home path.
pub fn get_rustup_home() -> PathBuf {
    PathBuf::from(env::var("RUSTUP_HOME").unwrap_or_else(|_e| {
        format!(
            "{}",
            BaseDirs::new()
                .unwrap()
                .home_dir()
                .join(".rustup")
                .display()
        )
    }))
}

/// Checks if rustup is installed.
pub async fn check_rust_installation() -> Result<(), Error> {
    info!("Checking Rust installation");

    if let Err(e) = Command::new("rustup")
        .arg("--version")
        .stdout(Stdio::piped())
        .output()
    {
        if let io::ErrorKind::NotFound = e.kind() {
            return Err(Error::MissingRust);
        } else {
            return Err(Error::RustupDetection(e.to_string()));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{
        error::Error,
        host_triple::HostTriple,
        logging::initialize_logger,
        toolchain::{
            Installable,
            rust::{RUST_MARKER, XtensaRust, get_cargo_home, get_rustup_home, rustc_path},
        },
    };
    use directories::BaseDirs;
    use std::{
        collections::HashMap,
        env, fs,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        path::Path,
        str::FromStr,
    };
    use tempfile::TempDir;

    const RUST_SRC: &str = "lib/rustlib/src/rust/version";

    /// Serves files from a local HTTP server, returning its URL.
    fn serve(files: HashMap<&'static str, Vec<u8>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let mut request = String::new();
                while stream.read_line(&mut request).unwrap() > 2 {}
                let path = request.split_whitespace().nth(1).unwrap();
                let (status, body) = match files.get(path.trim_start_matches('/')) {
                    Some(body) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", [].as_slice()),
                };
                let stream = stream.get_mut();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        url
    }

    /// Creates a release archive with an `install.sh` that runs `commands` in the destination.
    #[cfg(unix)]
    fn archive(directory: &str, commands: &str) -> Vec<u8> {
        let script = format!(
            r#"for arg in "$@"; do case "$arg" in --destdir=*) dest="${{arg#--destdir=}}" ;; esac; done
            mkdir -p "$dest" && cd "$dest" && {commands}"#
        );
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        let encoder = xz2::write::XzEncoder::new(Vec::new(), 1);
        let mut archive = tar::Builder::new(encoder);
        archive
            .append_data(
                &mut header,
                format!("{directory}/install.sh"),
                script.as_bytes(),
            )
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap()
    }

    /// Creates an installer for a local release, whose installation fails midway if `broken`.
    #[cfg(unix)]
    fn local_release(toolchain: &Path, version: &str, broken: bool) -> XtensaRust {
        let host = HostTriple::default();
        let src_commands = if broken {
            "mkdir -p lib/partial && exit 1".to_string()
        } else {
            format!("mkdir -p lib/rustlib/src/rust && printf {version} > {RUST_SRC}")
        };
        let url = serve(HashMap::from([
            (
                "rust",
                archive(
                    &format!("rust-nightly-{host}"),
                    &format!("mkdir -p bin && printf {version} > bin/rustc"),
                ),
            ),
            ("rust-src", archive("rust-src-nightly", &src_commands)),
        ]));
        let mut xtensa_rust = XtensaRust::new(version, &host, toolchain);
        xtensa_rust.dist_url = format!("{url}/rust");
        xtensa_rust.src_dist_url = format!("{url}/rust-src");
        xtensa_rust
    }

    /// Creates an installer for a local release, whose installation fails midway if `broken`.
    #[cfg(windows)]
    fn local_release(toolchain: &Path, version: &str, broken: bool) -> XtensaRust {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let src = if broken { "../unsafe" } else { RUST_SRC };
        for name in ["bin/rustc.exe", src] {
            zip.start_file(
                format!("esp/{name}"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(version.as_bytes()).unwrap();
        }
        let url = serve(HashMap::from([(
            "rust",
            zip.finish().unwrap().into_inner(),
        )]));
        let mut xtensa_rust = XtensaRust::new(version, &HostTriple::X86_64PcWindowsMsvc, toolchain);
        xtensa_rust.dist_url = format!("{url}/rust");
        xtensa_rust
    }

    /// Creates an installer whose downloads fail without contacting a server.
    fn unreachable_release(toolchain: &Path, version: &str) -> XtensaRust {
        let mut xtensa_rust = local_release(toolchain, version, false);
        xtensa_rust.dist_url = "invalid://rust".into();
        #[cfg(unix)]
        {
            xtensa_rust.src_dist_url = "invalid://rust-src".into();
        }
        xtensa_rust
    }

    fn assert_installed(toolchain: &Path, version: &str) {
        for path in [rustc_path(toolchain), toolchain.join(RUST_SRC)] {
            assert_eq!(fs::read_to_string(path).unwrap(), version);
        }
        assert_no_staging_directories(toolchain);
    }

    fn assert_no_staging_directories(toolchain: &Path) {
        for entry in fs::read_dir(toolchain).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.starts_with(".espup-staging"), "{name}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_update_keeps_the_previous_toolchain() {
        let dir = TempDir::new().unwrap();
        let toolchain = dir.path().join("esp");
        // Installed by an older version of espup, which doesn't create the marker.
        fs::create_dir_all(toolchain.join("bin")).unwrap();
        fs::create_dir_all(toolchain.join(RUST_SRC).parent().unwrap()).unwrap();
        fs::write(rustc_path(&toolchain), "1.90.0.0").unwrap();
        fs::write(toolchain.join(RUST_SRC), "1.90.0.0").unwrap();
        fs::create_dir_all(toolchain.join("xtensa-esp-elf")).unwrap();

        for broken in [
            unreachable_release(&toolchain, "1.91.0.0"),
            local_release(&toolchain, "1.91.0.0", true),
        ] {
            assert!(broken.install().await.is_err());
            assert_installed(&toolchain, "1.90.0.0");
            assert!(!toolchain.join("lib/partial").exists());
            assert!(toolchain.join("xtensa-esp-elf").is_dir());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_complete_installations_are_reused() {
        let dir = TempDir::new().unwrap();
        let toolchain = dir.path().join("esp");

        let old = local_release(&toolchain, "1.90.0.0", false);
        assert!(!old.is_installed());
        old.install().await.unwrap();
        assert_installed(&toolchain, "1.90.0.0");
        assert!(old.is_installed());

        // Reusing doesn't download anything, nor run the fake `rustc`.
        unreachable_release(&toolchain, "1.90.0.0")
            .install()
            .await
            .unwrap();

        // A failed update doesn't invalidate the installed version.
        let failed = local_release(&toolchain, "1.91.0.0", true);
        assert!(failed.install().await.is_err());
        assert!(!failed.is_installed());
        assert!(old.is_installed());

        let new = local_release(&toolchain, "1.91.0.0", false);
        new.install().await.unwrap();
        assert_installed(&toolchain, "1.91.0.0");
        assert!(new.is_installed());
        assert!(!old.is_installed());

        // The same version for another host is not the same installation.
        let mut other_host = new.clone();
        other_host.host_triple = "other".into();
        assert!(!other_host.is_installed());

        // The marker isn't enough if `rustc` is gone.
        fs::remove_file(rustc_path(&toolchain)).unwrap();
        assert!(!new.is_installed());
        new.install().await.unwrap();
        assert!(new.is_installed());

        // Without the marker, the installation may be incomplete.
        fs::remove_file(toolchain.join(RUST_MARKER)).unwrap();
        fs::remove_file(toolchain.join(RUST_SRC)).unwrap();
        assert!(!new.is_installed());
        new.install().await.unwrap();
        assert_installed(&toolchain, "1.91.0.0");
    }

    #[tokio::test]
    async fn uninstall_ignores_component_names_in_the_toolchain_path() {
        let dir = TempDir::new().unwrap();
        let toolchain = dir.path().join("my-xtensa-esp-elf");
        for name in ["bin", "lib", "xtensa-esp-elf", "xtensa-esp32-elf-clang"] {
            fs::create_dir_all(toolchain.join(name)).unwrap();
        }
        fs::write(toolchain.join(RUST_MARKER), "").unwrap();

        XtensaRust::uninstall(&toolchain).await.unwrap();

        let mut names = fs::read_dir(&toolchain)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["xtensa-esp-elf", "xtensa-esp32-elf-clang"]);
    }

    #[test]
    fn unsupported_hosts_are_limited_to_their_last_release() {
        for (host, last_version, newer_versions) in [
            (
                "x86_64-apple-darwin",
                "1.90.0.0",
                ["1.90.0.1", "1.91.1.0", "1.100.0.0", "2.0.0.0"],
            ),
            (
                "x86_64-pc-windows-gnu",
                "1.87.0.0",
                ["1.87.0.1", "1.88.0.0", "1.100.0.0", "2.0.0.0"],
            ),
        ] {
            let host_triple = HostTriple::from_str(host).unwrap();
            for version in ["1.9.0.0", "1.82.0.3", last_version] {
                XtensaRust::check_host_support(version, &host_triple).unwrap();
            }
            for version in newer_versions {
                let error = XtensaRust::check_host_support(version, &host_triple).unwrap_err();
                assert!(matches!(error, Error::UnsupportedHostVersion { .. }));
                let message = error.to_string();
                for expected in [host, version, &format!("-v {last_version}")] {
                    assert!(message.contains(expected), "{message}");
                }
            }
        }
        for host in [
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
            "aarch64-apple-darwin",
        ] {
            let host_triple = HostTriple::from_str(host).unwrap();
            XtensaRust::check_host_support("1.100.0.0", &host_triple).unwrap();
        }
    }

    #[test]
    fn test_xtensa_rust_parse_version() {
        initialize_logger("debug");
        let candidates = [
            String::from("1.64.0.0"),
            String::from("1.65.0.0"),
            String::from("1.65.0.1"),
            String::from("1.65.1.0"),
            String::from("1.82.0.3"),
        ];
        assert_eq!(
            XtensaRust::find_latest_version("1.65.0.0", &candidates).unwrap(),
            "1.65.0.0"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.65", &candidates).unwrap(),
            "1.65.1.0"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.65.0.1", &candidates).unwrap(),
            "1.65.0.1"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.64.0.0", &candidates).unwrap(),
            "1.64.0.0"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.82.0", &candidates).unwrap(),
            "1.82.0.3"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.65.0", &candidates).unwrap(),
            "1.65.0.1"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1.64.0", &candidates).unwrap(),
            "1.64.0.0"
        );
        assert_eq!(
            XtensaRust::find_latest_version("1", &candidates).unwrap(),
            "1.82.0.3"
        );
        assert!(XtensaRust::find_latest_version("1.", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("1.0.", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("1.0.0.", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("422.0.0", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("422.0.0.0", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("a.1.1.1", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("1.1.1.1.1", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("1..1.1", &candidates).is_err());
        assert!(XtensaRust::find_latest_version("1._.*.1", &candidates).is_err());
    }

    #[test]
    fn version_requests_match_complete_components() {
        let candidates =
            ["1.8.0.0", "1.80.0.0", "1.82.0.1", "1.82.0.10", "1.88.0.0"].map(String::from);
        for (request, expected) in [
            ("1.8", "1.8.0.0"),
            ("1.82.0.1", "1.82.0.1"),
            ("1.82.0", "1.82.0.10"),
            ("1.82", "1.82.0.10"),
            ("1", "1.88.0.0"),
        ] {
            assert_eq!(
                XtensaRust::find_latest_version(request, &candidates).unwrap(),
                expected
            );
        }
        for request in ["1.82.0.2", "1.8.0.1", "1.88.0.1"] {
            assert!(
                matches!(XtensaRust::find_latest_version(request, &candidates),
                Err(crate::error::Error::VersionNotFound(version)) if version == request)
            );
        }
        assert!(XtensaRust::find_latest_version("1.8", &["1.82.0.1".into()]).is_err());
        assert!(XtensaRust::find_latest_version("1.82.0.1", &["1.82.0.10".into()]).is_err());
    }

    #[test]
    fn test_get_cargo_home() {
        // No CARGO_HOME set
        unsafe {
            env::remove_var("CARGO_HOME");
        }
        assert_eq!(
            get_cargo_home(),
            BaseDirs::new().unwrap().home_dir().join(".cargo")
        );
        // CARGO_HOME set
        let temp_dir = TempDir::new().unwrap();
        let cargo_home = temp_dir.path().to_path_buf();
        unsafe {
            env::set_var("CARGO_HOME", cargo_home.to_str().unwrap());
        }
        assert_eq!(get_cargo_home(), cargo_home);
    }

    #[test]
    fn test_get_rustup_home() {
        // No RUSTUP_HOME set
        unsafe {
            env::remove_var("RUSTUP_HOME");
        }
        assert_eq!(
            get_rustup_home(),
            BaseDirs::new().unwrap().home_dir().join(".rustup")
        );
        // RUSTUP_HOME set
        let temp_dir = TempDir::new().unwrap();
        let rustup_home = temp_dir.path().to_path_buf();
        unsafe {
            env::set_var("RUSTUP_HOME", rustup_home.to_str().unwrap());
        }
        assert_eq!(get_rustup_home(), rustup_home);
    }
}

//! Xtensa Rust Toolchain source and installation tools.

use crate::{
    error::Error,
    host_triple::HostTriple,
    toolchain::{
        Installable, download_file,
        gcc::{RISCV_GCC, XTENSA_GCC},
        github_latest_release_tag, github_query,
        llvm::CLANG_NAME,
    },
};
use async_trait::async_trait;
use directories::BaseDirs;
use log::{debug, info, warn};
use miette::Result;
use regex::Regex;
#[cfg(unix)]
use std::fs::create_dir_all;
use std::{
    env,
    fmt::Debug,
    fs::read_dir,
    io,
    path::{Path, PathBuf},
    process::{Command, Output},
};
#[cfg(unix)]
use tempfile::tempdir_in;
use tokio::fs::{remove_dir_all, remove_file};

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

    /// Removes the Xtensa Rust toolchain.
    pub async fn uninstall(toolchain_path: &Path) -> Result<(), Error> {
        info!("Uninstalling Xtensa Rust toolchain");
        let dir = read_dir(toolchain_path)?;
        for entry in dir {
            let entry_path = entry.unwrap().path();
            let entry_name = entry_path.display().to_string();
            if !entry_name.contains(RISCV_GCC)
                && !entry_name.contains(XTENSA_GCC)
                && !entry_name.contains(CLANG_NAME)
            {
                if entry_path.is_dir() {
                    remove_dir_all(Path::new(&entry_name))
                        .await
                        .map_err(|_| Error::RemoveDirectory(entry_name))?;
                } else {
                    remove_file(&entry_name).await?;
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Installable for XtensaRust {
    async fn install(&self) -> Result<Vec<String>, Error> {
        if self.toolchain_destination.exists() {
            let toolchain_name = format!(
                "+{}",
                self.toolchain_destination
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
            );
            let rustc_version = Command::new("rustc")
                .args([&toolchain_name, "--version"])
                .output()?;
            let output = String::from_utf8_lossy(&rustc_version.stdout);
            if rustc_version.status.success() && output.contains(&self.version) {
                warn!(
                    "Previous installation of Xtensa Rust {} exists in: '{}'. Reusing this installation",
                    self.version,
                    self.toolchain_destination.display()
                );
                return Ok(vec![]);
            } else {
                if !rustc_version.status.success() {
                    warn!(
                        "Failed to detect version of Xtensa Rust, reinstalling it: {}",
                        command_output(&rustc_version)
                    );
                }
                Self::uninstall(&self.toolchain_destination).await?;
            }
        }

        info!("Installing Xtensa Rust {} toolchain", self.version);

        #[cfg(unix)]
        if cfg!(unix) {
            // Extract the archives inside the destination: `run_install_script` needs paths without
            // spaces, relative to a directory that contains both.
            create_dir_all(&self.toolchain_destination).map_err(|_| {
                Error::CreateDirectory(self.toolchain_destination.display().to_string())
            })?;
            let tmp_dir = tempdir_in(&self.toolchain_destination)?;
            let tmp_dir_path = &tmp_dir.path().display().to_string();
            let tmp_dir_name = tmp_dir.path().file_name().unwrap().display();

            download_file(
                self.src_dist_url.clone(),
                "rust-src.tar.xz",
                tmp_dir_path,
                true,
                false,
            )
            .await?;

            download_file(
                self.dist_url.clone(),
                "rust.tar.xz",
                tmp_dir_path,
                true,
                false,
            )
            .await?;

            info!("Installing 'rust' component for Xtensa Rust toolchain");

            if let Err(err) = run_install_script(
                &self.toolchain_destination,
                &format!("{tmp_dir_name}/rust-nightly-{}", self.host_triple),
                ".",
                &["--without=rust-docs-json-preview,rust-docs"],
                Error::XtensaRust,
            ) {
                Self::uninstall(&self.toolchain_destination).await?;
                return Err(err);
            }

            info!("Installing 'rust-src' component for Xtensa Rust toolchain");
            if let Err(err) = run_install_script(
                &self.toolchain_destination,
                &format!("{tmp_dir_name}/rust-src-nightly"),
                ".",
                &[],
                Error::XtensaRustSrc,
            ) {
                Self::uninstall(&self.toolchain_destination).await?;
                return Err(err);
            }
        }
        // Some platfroms like Windows are available in single bundle rust + src, because install
        // script in dist is not available for the plaform. It's sufficient to extract the toolchain
        #[cfg(windows)]
        if cfg!(windows) {
            download_file(
                self.dist_url.clone(),
                "rust.zip",
                &self.toolchain_destination.display().to_string(),
                true,
                true,
            )
            .await?;
        }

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

        run_command(
            Command::new("rustup").args([
                "target",
                "remove",
                "--toolchain",
                stable_version,
                "riscv32imc-unknown-none-elf",
                "riscv32imac-unknown-none-elf",
                "riscv32imafc-unknown-none-elf",
            ]),
            Error::UninstallRiscvTarget,
        )
    }
}

#[async_trait]
impl Installable for RiscVTarget {
    async fn install(&self) -> Result<Vec<String>, Error> {
        info!(
            "Installing RISC-V Rust targets ('riscv32imc-unknown-none-elf', 'riscv32imac-unknown-none-elf' and 'riscv32imafc-unknown-none-elf') for '{}' toolchain",
            self.stable_version
        );

        run_command(
            Command::new("rustup").args([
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
            ]),
            Error::InstallRiscvTarget(self.stable_version.clone()),
        )?;

        Ok(vec![]) // No exports
    }

    fn name(&self) -> String {
        "RISC-V Rust target".to_string()
    }
}

/// Runs the `install.sh` of the archive extracted in `archive_dir`, installing it into `destdir`.
///
/// The script splits its arguments and its own path at spaces, so `archive_dir` and `destdir` must
/// not contain them. Both are relative to `working_dir`, which can contain spaces.
#[cfg(unix)]
fn run_install_script(
    working_dir: &Path,
    archive_dir: &str,
    destdir: &str,
    args: &[&str],
    error: Error,
) -> Result<(), Error> {
    run_command(
        Command::new("/usr/bin/env")
            .arg("bash")
            .arg(format!("{archive_dir}/install.sh"))
            .arg(format!("--destdir={destdir}"))
            .arg("--prefix=''")
            .args(args)
            .arg("--disable-ldconfig")
            .current_dir(working_dir),
        error,
    )
}

/// Runs a command hiding its output, which is added to `error` if the command fails.
fn run_command(command: &mut Command, error: Error) -> Result<(), Error> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(Error::CommandFailed {
            error: Box::new(error),
            status: output.status,
            output: command_output(&output),
        });
    }
    Ok(())
}

/// Gets the end of what a failed command printed to stderr or, if empty, to stdout.
fn command_output(output: &Output) -> String {
    const MAX_CHARS: usize = 2000;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = match stderr.trim() {
        "" => stdout.trim(),
        stderr => stderr,
    };
    match text.char_indices().rev().nth(MAX_CHARS - 1) {
        Some((start, _)) if start > 0 => format!("[...]{}", &text[start..]),
        _ => text.to_string(),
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

    match Command::new("rustup").arg("--version").output() {
        Ok(output) if !output.status.success() => warn!(
            "`rustup --version` failed ({}): {}",
            output.status,
            command_output(&output)
        ),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::MissingRust),
        Err(e) => return Err(Error::RustupDetection(e.to_string())),
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{
        error::Error,
        logging::initialize_logger,
        toolchain::rust::{
            XtensaRust, command_output, get_cargo_home, get_rustup_home, run_command,
        },
    };
    #[cfg(unix)]
    use crate::{host_triple::HostTriple, toolchain::Installable};
    use directories::BaseDirs;
    use std::{
        env,
        process::{Command, Output},
    };
    #[cfg(unix)]
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        path::Path,
    };
    use tempfile::TempDir;

    /// Serves the files of a release from a local HTTP server, returning its URL.
    #[cfg(unix)]
    fn serve(files: [(&'static str, Vec<u8>); 2]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let mut request = String::new();
                while stream.read_line(&mut request).unwrap() > 2 {}
                let path = request.split_whitespace().nth(1).unwrap();
                let (_, body) = files.iter().find(|(name, _)| *name == path).unwrap();
                let stream = stream.get_mut();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        url
    }

    /// Creates a release archive with an `install.sh` that runs `commands` in the destination.
    ///
    /// It handles paths like the real script, which doesn't quote them.
    #[cfg(unix)]
    fn archive(directory: &str, commands: &str) -> Vec<u8> {
        let script = format!(
            r#"CFG_ARGS="${{@:-}}"
            for arg in $CFG_ARGS; do case "$arg" in
                --destdir=*) eval dest=$(echo "$arg" | cut -f2 -d=) ;;
                --prefix=* | --without=* | --disable-ldconfig) ;;
                *) echo "install: error: Option '$arg' is not recognized" >&2; exit 1 ;;
            esac; done
            src="$(cd $(dirname "$0") && pwd)" && [ -f "$src/install.sh" ] || exit 1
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

    /// Creates an installer for a local release, whose `rust-src` archive runs `src_commands`.
    #[cfg(unix)]
    fn local_release(toolchain: &Path, src_commands: &str) -> XtensaRust {
        let host = HostTriple::default();
        let url = serve([
            (
                "/rust",
                archive(
                    &format!("rust-nightly-{host}"),
                    "mkdir -p bin && touch bin/rustc",
                ),
            ),
            ("/rust-src", archive("rust-src-nightly", src_commands)),
        ]);
        let mut xtensa_rust = XtensaRust::new("1.90.0.0", &host, toolchain);
        xtensa_rust.dist_url = format!("{url}/rust");
        xtensa_rust.src_dist_url = format!("{url}/rust-src");
        xtensa_rust
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn toolchain_path_can_contain_spaces() {
        let dir = TempDir::new().unwrap();
        // The script also evaluates its arguments and cuts them at `=`.
        let toolchain = dir.path().join("my home/a=b $(exit)/my esp");
        local_release(&toolchain, "mkdir -p lib && touch lib/src")
            .install()
            .await
            .unwrap();
        assert!(toolchain.join("bin/rustc").is_file());
        assert!(toolchain.join("lib/src").is_file());
        // The archives are removed.
        assert_eq!(fs::read_dir(&toolchain).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_script_errors_are_reported() {
        let dir = TempDir::new().unwrap();
        let toolchain = dir.path().join("esp");
        let err = local_release(&toolchain, "echo 'no space left' >&2 && exit 3")
            .install()
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::CommandFailed { error, status, .. }
                if matches!(**error, Error::XtensaRustSrc) && status.code() == Some(3)),
            "{err:?}"
        );
        assert!(err.to_string().ends_with("no space left"), "{err}");
    }

    #[test]
    fn failed_commands_report_their_output() {
        // The test binary is a command available on every host that fails with a message.
        let mut command = Command::new(env::current_exe().unwrap());
        assert!(run_command(command.arg("--list"), Error::XtensaRust).is_ok());
        let err = run_command(command.arg("--unknown-flag"), Error::XtensaRust).unwrap_err();
        assert!(
            matches!(&err, Error::CommandFailed { error, .. } if matches!(**error, Error::XtensaRust))
        );
        let err = err.to_string();
        assert!(err.starts_with(&Error::XtensaRust.to_string()), "{err}");
        assert!(err.contains("unknown-flag"), "{err}");
    }

    #[test]
    fn command_output_is_limited_and_lossy() {
        let output = |stdout: &[u8], stderr: &[u8]| {
            command_output(&Output {
                status: Default::default(),
                stdout: stdout.to_vec(),
                stderr: stderr.to_vec(),
            })
        };
        assert_eq!(output(b"", b""), "");
        assert_eq!(output(b"progress", b"error: \xff\n"), "error: \u{fffd}");
        assert_eq!(output(b"message\n", b" \n"), "message");
        // Only the end is kept, without splitting characters.
        let long = output(b"", format!("{}end", "é".repeat(100_000)).as_bytes());
        assert_eq!(long, format!("[...]{}end", "é".repeat(1997)));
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

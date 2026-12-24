//! Custom error implementations.

#[derive(Debug, miette::Diagnostic, thiserror::Error)]
pub enum Error {
    #[diagnostic(code(espup::toolchain::create_directory))]
    #[error("Creating directory '{0}' failed")]
    CreateDirectory(String),

    #[diagnostic(code(espup::toolchain::rust::query_github))]
    #[error(
        "Failed to query GitHub API: rate limit exceeded. Wait for the limit to reset or set `GITHUB_TOKEN` to a valid GitHub token"
    )]
    GithubRateLimit,

    #[diagnostic(code(espup::toolchain::rust::query_github))]
    #[error(
        "Failed to query GitHub API: invalid `GITHUB_TOKEN`. Unset it or set it to a valid GitHub token"
    )]
    GithubTokenInvalid,

    #[diagnostic(code(espup::toolchain::rust::query_github))]
    #[error("Failed to connect to GitHub API: {0}")]
    GithubConnectivityError(String),

    #[diagnostic(code(espup::toolchain::http_error))]
    #[error("HTTP GET Error: {0}")]
    HttpError(String),

    #[diagnostic(code(espup::toolchain::rust::install_riscv_target))]
    #[error("Failed to Install RISC-V targets for '{0}' toolchain")]
    InstallRiscvTarget(String),

    #[diagnostic(code(espup::ivalid_destination))]
    #[error(
        "Invalid export file destination: '{0}'. Please, use an absolute or relative path (including the file and its extension) in an existing directory"
    )]
    InvalidDestination(String),

    #[diagnostic(code(espup::toolchain::invalid_download_name))]
    #[error("Invalid download file name: '{0}'")]
    InvalidDownloadName(String),

    #[diagnostic(code(espup::toolchain::invalid_proxy))]
    #[error("Invalid proxy URL in environment variable '{0}'")]
    InvalidProxy(&'static str),

    #[diagnostic(code(espup::toolchain::rust::invalid_version))]
    #[error(
        "Invalid toolchain version '{0}'. Verify that the format is correct: '<major>.<minor>.<patch>.<subpatch>' or '<major>.<minor>.<patch>', and that the release exists in https://github.com/esp-rs/rust-build/releases"
    )]
    InvalidVersion(String),

    #[diagnostic(code(espup::toolchain::rust::invalid_name))]
    #[error(
        "Invalid toolchain name '{0}': expected a single directory name without path separators"
    )]
    InvalidToolchainName(String),

    #[diagnostic(code(espup::toolchain::gcc::invalid_version))]
    #[error(
        "Invalid GCC toolchain version '{0}': expected a release version such as '15.2.0_20250920'"
    )]
    InvalidGccVersion(String),

    #[diagnostic(code(espup::toolchain::rust::version_not_found))]
    #[error(
        "The toolchain version '{0}' was not found. Verify that the release exists in https://github.com/esp-rs/rust-build/releases"
    )]
    VersionNotFound(String),

    #[error(transparent)]
    IoError(#[from] std::io::Error),

    #[diagnostic(code(espup::toolchain::install_task))]
    #[error("Installer task failed: {0}")]
    InstallTask(#[from] tokio::task::JoinError),

    #[diagnostic(code(espup::toolchain::rust::missing_rust))]
    #[error("Rust is not installed. Please, install Rust via rustup: https://rustup.rs/")]
    MissingRust,

    #[diagnostic(code(espup::remove_directory))]
    #[error("Failed to remove '{0}'")]
    RemoveDirectory(String),

    #[diagnostic(code(espup::toolchain::rust::replace_toolchain))]
    #[error(
        "Failed to replace the Xtensa Rust toolchain in '{toolchain}', the previous files were restored: {error}"
    )]
    ReplaceToolchain {
        toolchain: String,
        error: std::io::Error,
    },

    #[diagnostic(code(espup::toolchain::rust::restore_toolchain))]
    #[error(
        "Failed to replace the Xtensa Rust toolchain in '{toolchain}' ({error}) and to restore the previous files ({restore_error}). They were kept in '{backup}', which the next successful installation or uninstallation deletes. Copy them elsewhere to keep them"
    )]
    RestoreToolchain {
        toolchain: String,
        error: std::io::Error,
        restore_error: std::io::Error,
        backup: String,
    },

    #[error(transparent)]
    ZipError(#[from] zip::result::ZipError),

    #[diagnostic(code(espup::toolchain::unsafe_archive_path))]
    #[error("Archive entry '{0}' contains an unsafe path")]
    UnsafeArchivePath(String),

    #[error(transparent)]
    RewquestError(#[from] reqwest::Error),

    #[diagnostic(code(espup::toolchain::rust::rustup_detection_error))]
    #[error("Error detecting rustup: {0}")]
    RustupDetection(String),

    #[diagnostic(code(espup::toolchain::rust::serialize_json))]
    #[error("Failed to serialize json from string")]
    SerializeJson,

    #[diagnostic(code(espup::toolchain::rust::uninstall_riscv_target))]
    #[error("Failed to uninstall RISC-V target")]
    UninstallRiscvTarget,

    #[diagnostic(code(espup::toolchain::unsupported_file_extension))]
    #[error("Unsuported file extension: '{0}'")]
    UnsuportedFileExtension(String),

    #[diagnostic(code(espup::host_triple::unsupported_host_triple))]
    #[error("Host triple '{0}' is not supported")]
    UnsupportedHostTriple(String),

    #[diagnostic(code(espup::toolchain::rust::unsupported_host_version))]
    #[error(
        "Xtensa Rust {version} is not available for host '{host}': {last_version} was the last version released for it. Use '-v {last_version}' to install that version"
    )]
    UnsupportedHostVersion {
        host: String,
        version: String,
        last_version: String,
    },

    #[diagnostic(code(espup::targets::unsupported_target))]
    #[error("Target '{0}' is not supported")]
    UnsupportedTarget(String),

    #[diagnostic(code(espup::env::unsupported_windows_path))]
    #[error("Not modifying the user `Path` in the registry (HKEY_CURRENT_USER\\Environment): {0}")]
    UnsupportedWindowsPath(String),

    #[diagnostic(code(espup::toolchain::rust::rust))]
    #[error("Failed to install 'rust' component of Xtensa Rust")]
    XtensaRust,

    #[diagnostic(code(espup::toolchain::rust::rust_src))]
    #[error("Failed to install 'rust-src' component of Xtensa Rust")]
    XtensaRustSrc,
}

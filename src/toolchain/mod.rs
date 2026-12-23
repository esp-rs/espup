//! Different toolchains source and installation tools.

#[cfg(windows)]
use crate::env::set_env;
use crate::{
    cli::InstallOpts,
    env::{create_export_file, get_export_file, no_exports_msg, print_post_install_msg},
    error::Error,
    host_triple::get_host_triple,
    targets::Target,
    toolchain::{
        gcc::{Gcc, RISCV_GCC, XTENSA_GCC},
        llvm::Llvm,
        rust::{RiscVTarget, XtensaRust, check_rust_installation, get_toolchain_path},
    },
};
use async_trait::async_trait;
use flate2::bufread::GzDecoder;
use log::{debug, info, warn};
use miette::Result;
use reqwest::{StatusCode, blocking::Client, header, redirect::Policy};
use retry::{OperationResult, delay::Fixed, retry};
use std::{
    env,
    fs::{File, OpenOptions, create_dir_all, remove_file},
    io::{BufReader, Write, copy},
    path::{Path, PathBuf},
    sync::atomic::{self, AtomicBool, AtomicUsize},
    time::Duration,
};
use tar::Archive;
use tokio::{
    fs::remove_dir_all,
    task::{JoinSet, block_in_place},
};
use tokio_retry2::{Retry, RetryError, strategy::FixedInterval};
use tokio_stream::StreamExt;
use xz2::read::XzDecoder;
use zip::ZipArchive;

mod exports;
pub mod gcc;
pub mod llvm;
pub mod rust;
mod swap;
mod version_marker;

lazy_static::lazy_static! {
    pub static ref PROCESS_BARS: indicatif::MultiProgress = indicatif::MultiProgress::new();
    pub static ref DOWNLOAD_CNT: AtomicUsize = AtomicUsize::new(0);
}

static DISABLE_HTTP_TIMEOUTS: AtomicBool = AtomicBool::new(false);

/// Limit for establishing a connection, including the TLS and proxy handshakes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub enum InstallMode {
    Install,
    Update,
}

#[async_trait]
pub trait Installable {
    /// Install some application, returning a vector of any required exports
    async fn install(&self) -> Result<Vec<String>, Error>;
    /// Returns the name of the toolchain being installeds
    fn name(&self) -> String;
}

fn non_empty_env_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// Get https proxy from environment variables(if any)
///
/// sadly there is not standard on the environment variable name for the proxy, but it seems
/// that the most common are:
///
/// - https_proxy(or http_proxy for http)
/// - HTTPS_PROXY(or HTTP_PROXY for http)
/// - all_proxy
/// - ALL_PROXY
///
/// hence we will check for all of them, treating empty values as unset. Hosts matching
/// `NO_PROXY`/`no_proxy` bypass the proxy.
///
/// The proxy detection built into `reqwest` isn't enough: it silently connects directly when
/// it can't parse the URL, e.g. because of unescaped characters in the password, and doesn't
/// use the default SOCKS port.
fn https_proxy() -> Result<Option<reqwest::Proxy>, Error> {
    for name in ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
        let Some(url) = non_empty_env_var(name) else {
            continue;
        };
        // Never log or return the URL, it may contain credentials.
        let proxy = reqwest::Proxy::https(&url).map_err(|_| Error::InvalidProxy(name))?;
        info!("Found HTTPS proxy in environment variable {name}");
        // `NoProxy::from_env` ignores `no_proxy` if `NO_PROXY` is empty.
        let no_proxy = non_empty_env_var("NO_PROXY")
            .or_else(|| non_empty_env_var("no_proxy"))
            .and_then(|hosts| reqwest::NoProxy::from_string(&hosts));
        return Ok(Some(proxy.no_proxy(no_proxy)));
    }
    Ok(None)
}

fn disable_http_timeouts() -> bool {
    DISABLE_HTTP_TIMEOUTS.load(atomic::Ordering::Relaxed)
}

fn set_disable_http_timeouts(disable: bool) {
    DISABLE_HTTP_TIMEOUTS.store(disable, atomic::Ordering::Relaxed);
}

/// Build a reqwest client with proxy if env var is set
fn build_proxy_blocking_client() -> Result<Client, Error> {
    let mut builder = reqwest::blocking::Client::builder();
    if disable_http_timeouts() {
        debug!("HTTP timeouts disabled for blocking client");
        builder = builder.timeout(None);
    }
    if let Some(proxy) = https_proxy()? {
        builder = builder.proxy(proxy);
    }
    let client = builder.build()?;
    Ok(client)
}

/// Build a reqwest client with proxy if env var is set
fn build_proxy_async_client(redirect: Policy) -> Result<reqwest::Client, Error> {
    Ok(proxy_async_client_builder(redirect)?.build()?)
}

/// Only connecting has a timeout. Callers have to limit the rest of the request.
fn proxy_async_client_builder(redirect: Policy) -> Result<reqwest::ClientBuilder, Error> {
    let mut builder = reqwest::Client::builder()
        .redirect(redirect)
        // Without this, retries reuse the HTTP/2 connection of the failed request, which never
        // recovers if the connection itself is dead.
        .pool_max_idle_per_host(0);
    if disable_http_timeouts() {
        debug!("HTTP timeouts disabled for async client");
    } else {
        builder = builder.connect_timeout(CONNECT_TIMEOUT);
    }
    if let Some(proxy) = https_proxy()? {
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

fn create_download_progress_bar(file_name: &str, total_len: Option<u64>) -> indicatif::ProgressBar {
    let sty = indicatif::ProgressStyle::with_template(
        "[{elapsed_precise}] {bar:40.cyan/blue} {pos:>7}/{len:7} {msg}",
    )
    .unwrap()
    .progress_chars("##-");
    let bar = total_len
        .map(indicatif::ProgressBar::new)
        .unwrap_or(indicatif::ProgressBar::no_length());
    let bar = PROCESS_BARS.add(bar);
    bar.set_style(sty);
    bar.set_message(file_name.to_string());
    DOWNLOAD_CNT.fetch_add(1, atomic::Ordering::Relaxed);
    bar
}

fn finish_download_progress_bar(bar: indicatif::ProgressBar, message: String) {
    bar.finish_with_message(message);
    if DOWNLOAD_CNT.fetch_sub(1, atomic::Ordering::Relaxed) == 1 {
        PROCESS_BARS.clear().unwrap();
        info!("All downloads complete");
    }
}

/// Timeout and retry settings of a download.
struct DownloadPolicy {
    /// Longest time to wait for the server to send response headers or more data.
    ///
    /// There is no limit for the whole download, since slow downloads can take long.
    stall_timeout: Option<Duration>,
    max_retries: u32,
    /// Delay before the first retry, doubled for each further retry up to `max_delay`.
    base_delay: Duration,
    max_delay: Duration,
    /// Upper bound for the delay requested by the server in `Retry-After`.
    max_retry_after: Duration,
}

impl DownloadPolicy {
    fn new(disable_timeouts: bool) -> Self {
        Self {
            stall_timeout: (!disable_timeouts).then_some(Duration::from_secs(30)),
            max_retries: 10,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(30),
        }
    }

    /// Returns the delay before the given retry, counting from 1.
    fn retry_delay(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        let backoff = self
            .base_delay
            .saturating_mul(2u32.saturating_pow(retry - 1))
            .min(self.max_delay);
        backoff.max(retry_after.unwrap_or_default().min(self.max_retry_after))
    }
}

/// Runs a network operation, failing if it takes longer than `stall_timeout`.
///
/// Blocking a runtime thread can keep data that has arrived in time from being received, which
/// looks like a stall. Installers have to run long blocking work in `block_in_place`.
async fn with_stall_timeout<T>(
    stall_timeout: Option<Duration>,
    operation: impl Future<Output = reqwest::Result<T>>,
) -> Result<T, RetryError<Error>> {
    let result = match stall_timeout {
        Some(limit) => tokio::time::timeout(limit, operation).await.map_err(|_| {
            RetryError::transient(Error::HttpError(format!("no data received for {limit:?}")))
        })?,
        None => operation.await,
    };
    result.map_err(|err| {
        if err.is_builder() || err.is_redirect() {
            RetryError::permanent(err.into())
        } else {
            RetryError::transient(err.into())
        }
    })
}

/// Converts an unsuccessful HTTP status into an error, transient if retrying may help.
fn http_status_error(response: &reqwest::Response) -> RetryError<Error> {
    let status = response.status();
    let err = Error::HttpError(status.to_string());
    if !status.is_server_error()
        && status != StatusCode::REQUEST_TIMEOUT
        && status != StatusCode::TOO_MANY_REQUESTS
    {
        return RetryError::permanent(err);
    }
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map(Duration::from_secs);
    RetryError::Transient { err, retry_after }
}

/// Downloads a file, resuming a partial download and retrying transient failures.
async fn download_file_with_resume(
    url: &str,
    file_name: &str,
    destination: &Path,
    policy: &DownloadPolicy,
) -> Result<(), Error> {
    let client = build_proxy_async_client(Policy::default())?;
    let bar = create_download_progress_bar(file_name, None);

    let mut retries = 0;
    loop {
        let result = download_attempt(
            &client,
            url,
            file_name,
            destination,
            policy.stall_timeout,
            &bar,
        )
        .await;
        match result {
            Ok(()) => {
                finish_download_progress_bar(bar, format!("{file_name} download complete"));
                return Ok(());
            }
            Err(RetryError::Transient { err, retry_after }) if retries < policy.max_retries => {
                retries += 1;
                let delay = policy.retry_delay(retries, retry_after);
                warn!(
                    "Download of '{file_name}' failed, retrying in {delay:?} ({retries}/{}): {err}",
                    policy.max_retries
                );
                tokio::time::sleep(delay).await;
            }
            Err(RetryError::Transient { err, .. } | RetryError::Permanent(err)) => {
                finish_download_progress_bar(bar, format!("{file_name} download failed"));
                return Err(err);
            }
        }
    }
}

/// Downloads the part of a file that `destination` doesn't contain yet.
async fn download_attempt(
    client: &reqwest::Client,
    url: &str,
    file_name: &str,
    destination: &Path,
    stall_timeout: Option<Duration>,
    bar: &indicatif::ProgressBar,
) -> Result<(), RetryError<Error>> {
    let permanent = |err: std::io::Error| RetryError::permanent(Error::from(err));

    let mut downloaded = destination
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let response = loop {
        bar.set_position(downloaded);
        let mut request = client.get(url);
        if downloaded > 0 {
            info!("Found partial download for '{file_name}', resuming from byte {downloaded}");
            request = request.header(header::RANGE, format!("bytes={downloaded}-"));
        }

        let response = with_stall_timeout(stall_timeout, request.send()).await?;
        match response.status() {
            status if downloaded == 0 && status.is_success() => break response,
            StatusCode::PARTIAL_CONTENT if downloaded > 0 => break response,
            StatusCode::RANGE_NOT_SATISFIABLE if downloaded > 0 => {
                warn!(
                    "Partial download for '{file_name}' can no longer be resumed, restarting from scratch"
                );
            }
            status if downloaded > 0 && status.is_success() => {
                warn!("Server ignored resume request for '{file_name}', restarting from scratch");
            }
            _ => return Err(http_status_error(&response)),
        }
        remove_file(destination).map_err(permanent)?;
        downloaded = 0;
    };

    let total_len = response
        .content_length()
        .map(|remaining| remaining + downloaded);
    if let Some(total_len) = total_len {
        bar.set_length(total_len);
    }

    let mut output = OpenOptions::new()
        .create(true)
        .append(downloaded > 0)
        .truncate(downloaded == 0)
        .write(true)
        .open(destination)
        .map_err(permanent)?;

    let mut stream = response.bytes_stream();
    while let Some(chunk) = with_stall_timeout(stall_timeout, stream.try_next()).await? {
        output.write_all(&chunk).map_err(permanent)?;
        downloaded += chunk.len() as u64;
        bar.set_position(downloaded);
    }
    output.flush().map_err(permanent)?;

    match total_len {
        Some(total_len) if downloaded < total_len => {
            Err(RetryError::transient(Error::HttpError(format!(
                "Incomplete download for '{file_name}': received {downloaded} of {total_len} bytes"
            ))))
        }
        _ => Ok(()),
    }
}

fn extract_downloaded_file(
    file_name: &str,
    archive_path: &Path,
    output_directory: &str,
    strip: bool,
) -> Result<(), Error> {
    let mut extension = archive_path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();

    // Resumable downloads are stored as '<name>.<ext>.part'.
    // Detect the real archive extension from the stem when needed.
    if extension == "part" {
        extension = archive_path
            .file_stem()
            .and_then(|stem| Path::new(stem).extension())
            .and_then(|ext| ext.to_str())
            .unwrap_or("part");
    }

    match extension {
        "zip" => {
            let file = File::open(archive_path)?;
            let mut zipfile = ZipArchive::new(file)?;
            if strip {
                for i in 0..zipfile.len() {
                    let mut file = zipfile.by_index(i)?;
                    let name = file.name()?.into_owned();
                    let Some(stripped_name) = name.strip_prefix("esp/") else {
                        continue;
                    };

                    // Check after stripping as well: `esp/../outside` is enclosed in
                    // the archive root, but escapes the destination once `esp/` is removed.
                    // Reject Windows separators, drive prefixes and normalized dot/space
                    // suffixes on every host so the same archive is safe everywhere.
                    if file.enclosed_name().is_none()
                        || stripped_name.starts_with('/')
                        || stripped_name.contains(['\\', ':'])
                        || stripped_name
                            .split('/')
                            .any(|part| part.ends_with(['.', ' ']))
                    {
                        return Err(Error::UnsafeArchivePath(name));
                    }
                    let outpath = Path::new(output_directory).join(stripped_name);

                    if name.ends_with('/') {
                        create_dir_all(&outpath)?;
                    } else {
                        create_dir_all(outpath.parent().unwrap())?;
                        let mut outfile = File::create(&outpath)?;
                        copy(&mut file, &mut outfile)?;
                    }
                }
            } else {
                zipfile.extract(output_directory)?;
            }
        }
        "gz" => {
            debug!("Extracting tar.gz file to '{output_directory}'");
            let tarfile = File::open(archive_path)?;
            let tarfile = GzDecoder::new(BufReader::new(tarfile));
            let mut archive = Archive::new(tarfile);
            archive.unpack(output_directory)?;
        }
        "xz" => {
            debug!("Extracting tar.xz file to '{output_directory}'");
            let tarfile = File::open(archive_path)?;
            let tarfile = XzDecoder::new(tarfile);
            let mut archive = Archive::new(tarfile);
            archive.unpack(output_directory)?;
        }
        _ => {
            return Err(Error::UnsuportedFileExtension(extension.to_string()));
        }
    }

    debug!("Extracted '{file_name}' to '{output_directory}'");
    Ok(())
}

fn validate_download_file_name(file_name: &str) -> Result<(), Error> {
    // This value becomes a local child path. Reject separators and Windows drive/stream
    // syntax on every host so user-controlled artifact versions cannot escape the directory.
    if file_name.is_empty()
        || file_name == "."
        || file_name == ".."
        || file_name.contains(['/', '\\', ':'])
    {
        return Err(Error::InvalidDownloadName(file_name.to_string()));
    }
    Ok(())
}

/// Downloads a file from a URL and uncompresses it, if necesary, to the output directory.
pub async fn download_file(
    url: String,
    file_name: &str,
    output_directory: &str,
    uncompress: bool,
    strip: bool,
) -> Result<String, Error> {
    validate_download_file_name(file_name)?;
    let file_path = Path::new(output_directory).join(file_name);
    let partial_file_path = PathBuf::from(format!("{}.part", file_path.display()));

    if !Path::new(output_directory).exists() {
        debug!("Creating directory: '{output_directory}'");
        create_dir_all(output_directory)
            .map_err(|_| Error::CreateDirectory(output_directory.to_string()))?;
    } else if file_path.exists() {
        warn!(
            "File '{}' already exists, deleting it before download",
            file_path.display()
        );
        remove_file(&file_path)?;
    }

    let policy = DownloadPolicy::new(disable_http_timeouts());
    download_file_with_resume(&url, file_name, &partial_file_path, &policy).await?;

    if uncompress {
        block_in_place(|| {
            extract_downloaded_file(file_name, &partial_file_path, output_directory, strip)
        })?;
        remove_file(&partial_file_path)?;
    } else {
        debug!("Creating file: '{}'", file_path.display());
        std::fs::rename(&partial_file_path, &file_path)?;
    }

    Ok(file_path.display().to_string())
}

/// Installs components concurrently, including observing panics in installer tasks.
async fn install_all(
    to_install: Vec<Box<dyn Installable + Send + Sync>>,
) -> Result<Vec<String>, Error> {
    let mut tasks = JoinSet::new();
    for app in to_install {
        tasks.spawn(async move {
            let retry_strategy = FixedInterval::from_millis(50).take(3);
            Retry::spawn(retry_strategy, || async {
                app.install().await.map_err(|err| match err {
                    // Downloads have already retried the network errors if it made sense. Retrying
                    // a failed replacement would download the toolchain again, and take a half
                    // replaced toolchain for the previous one.
                    Error::HttpError(_)
                    | Error::RewquestError(_)
                    | Error::InvalidProxy(_)
                    | Error::ReplaceToolchain { .. }
                    | Error::RestoreToolchain { .. } => {
                        warn!("Installation for '{}' failed. Error: {err}", app.name());
                        RetryError::permanent(err)
                    }
                    _ => {
                        warn!(
                            "Installation for '{}' failed, retrying. Error: {err}",
                            app.name()
                        );
                        RetryError::transient(err)
                    }
                })
            })
            .await
        });
    }

    let mut exports = Vec::new();
    while let Some(result) = tasks.join_next().await {
        // Dropping the JoinSet on error also aborts any remaining async tasks.
        exports.extend(result??);
    }
    Ok(exports)
}

/// Installs or updates the Espressif Rust ecosystem.
pub async fn install(args: InstallOpts, install_mode: InstallMode) -> Result<()> {
    let toolchain_dir = get_toolchain_path(&args.name)?;
    set_disable_http_timeouts(args.disable_timeouts);
    if args.disable_timeouts {
        info!("HTTP timeouts disabled");
    }

    match install_mode {
        InstallMode::Install => info!("Installing the Espressif Rust ecosystem"),
        InstallMode::Update => info!("Updating the Espressif Rust ecosystem"),
    }
    let export_file = get_export_file(args.export_file)?;
    let host_triple = get_host_triple(args.default_host)?;
    let xtensa_rust_version = if let Some(toolchain_version) = &args.toolchain_version {
        if !args.skip_version_parse {
            let toolchain_version = toolchain_version.clone();
            tokio::task::spawn_blocking(move || {
                XtensaRust::find_latest_version_on_github(&toolchain_version)
            })
            .await
            .map_err(|err| {
                Error::GithubConnectivityError(format!("Failed to query GitHub API: {err}"))
            })??
        } else {
            toolchain_version.clone()
        }
    } else {
        // Get the latest version of the Xtensa Rust toolchain
        XtensaRust::get_latest_version().await.map_err(|e| {
            warn!("Failed to get latest Xtensa Rust version: {e}");
            e
        })?
    };
    let llvm: Llvm = Llvm::new(
        &toolchain_dir,
        &host_triple,
        args.extended_llvm,
        &xtensa_rust_version,
    )?;
    let targets = args.targets;
    let xtensa_rust = if targets.contains(&Target::ESP32)
        || targets.contains(&Target::ESP32S2)
        || targets.contains(&Target::ESP32S3)
    {
        XtensaRust::check_host_support(&xtensa_rust_version, &host_triple)?;
        Some(XtensaRust::new(
            &xtensa_rust_version,
            &host_triple,
            &toolchain_dir,
        ))
    } else {
        None
    };

    debug!(
        "Arguments:
            - Export file: {:?}
            - Disable timeouts: {}
            - Host triple: {}
            - LLVM Toolchain: {:?}
            - Stable version: {:?}
            - Rust Toolchain: {:?}
            - Skip version parsing: {}
            - Targets: {:?}
            - Toolchain path: {:?}
            - Toolchain version: {:?}",
        export_file,
        args.disable_timeouts,
        host_triple,
        llvm,
        args.stable_version,
        xtensa_rust,
        args.skip_version_parse,
        targets,
        toolchain_dir,
        args.crosstool_toolchain_version,
    );

    check_rust_installation().await?;

    // Build up a vector of installable applications, all of which implement the
    // `Installable` async trait.
    let mut to_install = Vec::<Box<dyn Installable + Send + Sync>>::new();

    if let Some(ref xtensa_rust) = xtensa_rust {
        to_install.push(Box::new(xtensa_rust.to_owned()));
    }

    // Check if ther is any Xtensa target
    if targets.iter().any(|t| t.is_xtensa()) {
        to_install.push(Box::new(llvm.to_owned()));
    }

    if targets.iter().any(|t| t.is_riscv()) {
        let riscv_target = RiscVTarget::new(&args.stable_version);
        to_install.push(Box::new(riscv_target));
    }

    if !args.std {
        if targets
            .iter()
            .any(|t| t == &Target::ESP32 || t == &Target::ESP32S2 || t == &Target::ESP32S3)
        {
            let xtensa_gcc = Gcc::new(
                XTENSA_GCC,
                &host_triple,
                &toolchain_dir,
                args.crosstool_toolchain_version.clone(),
            );
            to_install.push(Box::new(xtensa_gcc));
        }

        // By default only install the Espressif RISC-V toolchain if the user explicitly wants to
        if args.esp_riscv_gcc && targets.iter().any(|t| t != &Target::ESP32) {
            let riscv_gcc = Gcc::new(
                RISCV_GCC,
                &host_triple,
                &toolchain_dir,
                args.crosstool_toolchain_version.clone(),
            );
            to_install.push(Box::new(riscv_gcc));
        }
    }

    let exports = install_all(to_install).await?;
    let exports = [
        exports::kept_exports(&export_file, &toolchain_dir, &exports),
        exports,
    ]
    .concat();

    create_export_file(&export_file, &exports)?;
    #[cfg(windows)]
    if !exports.is_empty() {
        set_env()?;
    }
    match install_mode {
        InstallMode::Install => info!("Installation successfully completed!"),
        InstallMode::Update => info!("Update successfully completed!"),
    }

    if exports.is_empty() {
        println!("{}", no_exports_msg(&export_file));
    } else {
        print_post_install_msg(&export_file)?;
    }
    Ok(())
}

/// Queries the GitHub API and returns the JSON response.
pub fn github_query(url: &str) -> Result<serde_json::Value, Error> {
    debug!("Querying GitHub API: '{url}'");
    let mut headers = header::HeaderMap::new();
    headers.insert(header::USER_AGENT, "espup".parse().unwrap());
    headers.insert(
        header::ACCEPT,
        "application/vnd.github+json".parse().unwrap(),
    );

    headers.insert("X-GitHub-Api-Version", "2022-11-28".parse().unwrap());
    // An empty token would still be sent and rejected with 401.
    let token = env::var("GITHUB_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    if let Some(token) = &token {
        info!("Using `GITHUB_TOKEN` to authenticate GitHub API requests");
        headers.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    }

    let client = build_proxy_blocking_client()?;

    // Only retry transient failures: retrying authentication or rate limit
    // errors cannot succeed and consumes more of the rate limit.
    retry(Fixed::from_millis(100).take(5), || {
        let response = match client.get(url).headers(headers.clone()).send() {
            Ok(response) => response,
            Err(err) => return OperationResult::Retry(Error::from(err)),
        };
        let status = response.status();
        match status {
            StatusCode::UNAUTHORIZED if token.is_some() => {
                return OperationResult::Err(Error::GithubTokenInvalid);
            }
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                return OperationResult::Err(Error::GithubRateLimit);
            }
            _ if status.is_server_error() => {
                return OperationResult::Retry(Error::HttpError(format!(
                    "GitHub API returned status code: {status}"
                )));
            }
            _ if !status.is_success() => {
                return OperationResult::Err(Error::HttpError(format!(
                    "GitHub API returned status code: {status}"
                )));
            }
            _ => {}
        }

        let body = match response.text() {
            Ok(body) => body,
            Err(err) => return OperationResult::Retry(Error::from(err)),
        };
        match serde_json::from_str(&body) {
            Ok(json) => OperationResult::Ok(json),
            Err(_) => OperationResult::Err(Error::SerializeJson),
        }
    })
    .map_err(|err| err.error)
}

/// Returns the tag of the latest release of a GitHub `owner/name` repository.
///
/// GitHub redirects `https://github.com/<repository>/releases/latest` to the
/// latest release page. Unlike the GitHub API, this request doesn't count
/// against the API rate limit, which unauthenticated clients sharing an IP
/// address can exhaust.
pub async fn github_latest_release_tag(repository: &str) -> Result<String, Error> {
    let url = format!("https://github.com/{repository}/releases/latest");
    debug!("Resolving latest release from '{url}'");
    let client = build_proxy_async_client(Policy::none())?;

    // Only retry transient failures, like in `github_query`.
    let response = Retry::spawn(FixedInterval::from_millis(100).take(5), || async {
        let mut request = client.get(&url);
        // Unlike the blocking client, the async client has no default request timeout.
        if !disable_http_timeouts() {
            request = request.timeout(Duration::from_secs(30));
        }
        let response = request
            .send()
            .await
            .map_err(|err| RetryError::transient(Error::from(err)))?;
        let status = response.status();
        if status.is_server_error() {
            return Err(RetryError::transient(Error::HttpError(format!(
                "'{url}' returned status code: {status}"
            ))));
        }
        Ok(response)
    })
    .await?;

    let status = response.status();
    if !status.is_redirection() {
        return Err(Error::HttpError(format!(
            "Expected '{url}' to redirect to the latest release, got status code: {status}"
        )));
    }
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .ok_or_else(|| {
            Error::HttpError(format!("'{url}' redirect has no valid `Location` header"))
        })?;
    release_tag_from_location(repository, location)
}

/// Extracts the tag from a `https://github.com/<repository>/releases/tag/<tag>` URL.
fn release_tag_from_location(repository: &str, location: &str) -> Result<String, Error> {
    location
        .strip_prefix(&format!("https://github.com/{repository}/releases/tag/"))
        .filter(|tag| !tag.is_empty() && !tag.contains('/'))
        .map(str::to_string)
        .ok_or_else(|| {
            Error::HttpError(format!(
                "Unexpected redirect for the latest '{repository}' release: '{location}'"
            ))
        })
}

/// Checks if the directory exists and deletes it if it does.
pub async fn remove_dir(path: &Path) -> Result<()> {
    if path.exists() {
        debug!(
            "Deleting the Xtensa Rust toolchain located in '{}'",
            path.display()
        );
        remove_dir_all(&path)
            .await
            .map_err(|_| Error::RemoveDirectory(path.display().to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::{ZipWriter, write::SimpleFileOptions};

    struct TestInstaller {
        attempts: std::sync::Arc<AtomicUsize>,
        failures: usize,
        error: fn() -> Error,
        panic: bool,
    }

    #[async_trait]
    impl Installable for TestInstaller {
        async fn install(&self) -> Result<Vec<String>, Error> {
            assert!(!self.panic, "simulated installer panic");
            if self.attempts.fetch_add(1, atomic::Ordering::SeqCst) < self.failures {
                return Err((self.error)());
            }
            Ok(vec!["export TEST=1".into()])
        }

        fn name(&self) -> String {
            "test installer".into()
        }
    }

    #[test]
    fn release_tag_is_extracted_from_the_latest_release_redirect() {
        let repository = "esp-rs/rust-build";
        assert_eq!(
            release_tag_from_location(
                repository,
                "https://github.com/esp-rs/rust-build/releases/tag/v1.100.0.0"
            )
            .unwrap(),
            "v1.100.0.0"
        );
        for location in [
            // Repositories without releases redirect to the release list.
            "https://github.com/esp-rs/rust-build/releases",
            "https://github.com/esp-rs/rust-build/releases/tag/",
            "https://github.com/esp-rs/rust-build/releases/tag/v1.100.0.0/extra",
            "https://github.com/other/repo/releases/tag/v1.100.0.0",
            "/esp-rs/rust-build/releases/tag/v1.100.0.0",
        ] {
            assert!(
                matches!(
                    release_tag_from_location(repository, location),
                    Err(Error::HttpError(_))
                ),
                "{location}"
            );
        }
    }

    #[tokio::test]
    async fn download_names_cannot_escape_the_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "",
            ".",
            "..",
            "../archive.zip",
            r"..\archive.zip",
            "C:archive.zip",
        ] {
            assert!(matches!(
                download_file(
                    "invalid://archive".into(),
                    name,
                    dir.path().to_str().unwrap(),
                    false,
                    false,
                )
                .await,
                Err(Error::InvalidDownloadName(invalid)) if invalid == name
            ));
        }
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn installer_panic_returns_an_error_instead_of_hanging() {
        let installer = TestInstaller {
            attempts: Default::default(),
            failures: 0,
            error: || Error::XtensaRust,
            panic: true,
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            install_all(vec![Box::new(installer)]),
        )
        .await
        .expect("installer panic must not hang");
        assert!(matches!(result, Err(Error::InstallTask(err)) if err.is_panic()));
    }

    #[tokio::test]
    async fn installers_retry_failures_and_collect_exports() {
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let installer = TestInstaller {
            attempts: attempts.clone(),
            failures: 2,
            error: || Error::XtensaRust,
            panic: false,
        };
        assert_eq!(
            install_all(vec![Box::new(installer)]).await.unwrap(),
            ["export TEST=1"]
        );
        assert_eq!(attempts.load(atomic::Ordering::SeqCst), 3);
        assert!(install_all(vec![]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn installer_errors_are_propagated_after_retries() {
        let installer = TestInstaller {
            attempts: Default::default(),
            failures: usize::MAX,
            error: || Error::XtensaRust,
            panic: false,
        };
        assert!(matches!(
            install_all(vec![Box::new(installer)]).await,
            Err(Error::XtensaRust)
        ));
    }

    #[tokio::test]
    async fn failed_toolchain_replacements_are_not_retried() {
        let errors: [fn() -> Error; 2] = [
            || Error::ReplaceToolchain {
                toolchain: "esp".into(),
                error: std::io::ErrorKind::PermissionDenied.into(),
            },
            || Error::RestoreToolchain {
                toolchain: "esp".into(),
                error: std::io::ErrorKind::PermissionDenied.into(),
                restore_error: std::io::ErrorKind::PermissionDenied.into(),
                backup: "esp/old".into(),
            },
        ];
        for error in errors {
            let attempts = std::sync::Arc::new(AtomicUsize::new(0));
            let installer = TestInstaller {
                attempts: attempts.clone(),
                failures: usize::MAX,
                error,
                panic: false,
            };
            let result = install_all(vec![Box::new(installer)]).await;
            assert_eq!(result.unwrap_err().to_string(), error().to_string());
            assert_eq!(attempts.load(atomic::Ordering::SeqCst), 1);
        }
    }

    const STALL_TIMEOUT: Duration = Duration::from_millis(500);

    fn test_policy() -> DownloadPolicy {
        DownloadPolicy {
            stall_timeout: Some(STALL_TIMEOUT),
            max_retries: 3,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(4),
            max_retry_after: Duration::from_millis(50),
        }
    }

    /// Response of the test server to one request.
    #[derive(Clone, Copy, Default)]
    struct Reply {
        /// Status line without the HTTP version, and additional headers.
        head: &'static str,
        content_length: usize,
        body: &'static str,
        /// Wait before each byte of the body.
        byte_delay: Duration,
        /// Keep the connection open without sending anything after the body.
        stall: bool,
    }

    /// Sends one reply per connection, repeating the last one, and records the requests.
    async fn test_server(
        replies: Vec<Reply>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            let last = *replies.last().unwrap();
            let mut replies = replies.into_iter();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let reply = replies.next().unwrap_or(last);
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    recorded
                        .lock()
                        .unwrap()
                        .push(String::from_utf8(request).unwrap().to_lowercase());

                    let head = format!(
                        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        reply.head, reply.content_length
                    );
                    stream.write_all(head.as_bytes()).await.unwrap();
                    for byte in reply.body.bytes() {
                        tokio::time::sleep(reply.byte_delay).await;
                        stream.write_all(&[byte]).await.unwrap();
                    }
                    if reply.stall {
                        std::future::pending::<()>().await;
                    }
                });
            }
        });
        (url, requests)
    }

    /// Downloads from a test server, returning the result, file content and requests.
    async fn test_download(
        policy: &DownloadPolicy,
        replies: Vec<Reply>,
    ) -> (Result<(), Error>, String, Vec<String>) {
        let (url, requests) = test_server(replies).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.part");
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            download_file_with_resume(&url, "file", &path, policy),
        )
        .await
        .expect("download must not hang");
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let requests = requests.lock().unwrap().clone();
        (result, content, requests)
    }

    const COMPLETE: Reply = Reply {
        head: "200 OK",
        content_length: 11,
        body: "hello world",
        byte_delay: Duration::ZERO,
        stall: false,
    };
    const REMAINING: Reply = Reply {
        head: "206 Partial Content\r\nContent-Range: bytes 5-10/11",
        content_length: 6,
        body: " world",
        ..COMPLETE
    };

    #[tokio::test]
    async fn stalled_and_interrupted_downloads_are_resumed() {
        for stall in [true, false] {
            let partial = Reply {
                body: "hello",
                stall,
                ..COMPLETE
            };
            let (result, content, requests) =
                test_download(&test_policy(), vec![partial, REMAINING]).await;
            result.unwrap();
            assert_eq!(content, "hello world");
            assert!(!requests[0].contains("range:"), "{requests:?}");
            assert!(requests[1].contains("range: bytes=5-\r\n"), "{requests:?}");
        }
    }

    /// Accepts an HTTP/2 connection and returns it after receiving a request on stream 1.
    async fn accept_http2_request(listener: &tokio::net::TcpListener) -> tokio::net::TcpStream {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const PREFACE_LEN: usize = 24;
        const HEADERS: u8 = 1;
        const EMPTY_SETTINGS: [u8; 9] = [0, 0, 0, 4, 0, 0, 0, 0, 0];

        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_exact(&mut [0; PREFACE_LEN]).await.unwrap();
        stream.write_all(&EMPTY_SETTINGS).await.unwrap();
        loop {
            let mut header = [0; 9];
            stream.read_exact(&mut header).await.unwrap();
            let len = u32::from_be_bytes([0, header[0], header[1], header[2]]);
            let mut payload = vec![0; len as usize];
            stream.read_exact(&mut payload).await.unwrap();
            if header[3] == HEADERS {
                return stream;
            }
        }
    }

    #[tokio::test]
    async fn retries_do_not_reuse_a_dead_http2_connection() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        tokio::spawn(async move {
            // The first connection stays open, but never answers.
            let _dead = accept_http2_request(&listener).await;
            let mut stream = accept_http2_request(&listener).await;
            // HEADERS with `:status: 200`, then DATA with the end of the stream.
            let mut reply = vec![0, 0, 1, 1, 4, 0, 0, 0, 1, 0x88];
            reply.extend([0, 0, 11, 0, 1, 0, 0, 0, 1]);
            reply.extend(b"hello world");
            stream.write_all(&reply).await.unwrap();
            std::future::pending::<()>().await;
        });

        let client = proxy_async_client_builder(Policy::default())
            .unwrap()
            .http2_prior_knowledge()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.part");
        let bar = indicatif::ProgressBar::hidden();
        let attempt = || download_attempt(&client, &url, "file", &path, Some(STALL_TIMEOUT), &bar);

        assert!(matches!(attempt().await, Err(RetryError::Transient { .. })));
        attempt().await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello world");
    }

    #[tokio::test]
    async fn slow_downloads_are_not_interrupted() {
        let slow = Reply {
            byte_delay: STALL_TIMEOUT / 6,
            ..COMPLETE
        };
        let (result, content, requests) = test_download(&test_policy(), vec![slow]).await;
        result.unwrap();
        assert_eq!(content, "hello world");
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn disabled_timeouts_wait_for_stalled_downloads() {
        assert!(DownloadPolicy::new(false).stall_timeout.is_some());
        let policy = DownloadPolicy {
            stall_timeout: DownloadPolicy::new(true).stall_timeout,
            ..test_policy()
        };
        let (url, requests) = test_server(vec![Reply {
            body: "hello",
            stall: true,
            ..COMPLETE
        }])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let result = tokio::time::timeout(
            STALL_TIMEOUT * 2,
            download_file_with_resume(&url, "file", &dir.path().join("file.part"), &policy),
        )
        .await;
        assert!(result.is_err(), "the download must still be waiting");
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn transient_http_errors_are_retried() {
        for head in [
            "500 Internal Server Error",
            "503 Service Unavailable",
            "408 Request Timeout",
            "429 Too Many Requests",
        ] {
            let error = Reply {
                head,
                ..Default::default()
            };
            let (result, content, requests) =
                test_download(&test_policy(), vec![error, error, COMPLETE]).await;
            result.unwrap();
            assert_eq!(content, "hello world");
            assert_eq!(requests.len(), 3, "{head}");

            let (result, _, requests) = test_download(&test_policy(), vec![error]).await;
            assert!(matches!(result, Err(Error::HttpError(err)) if err == head));
            assert_eq!(requests.len(), 4, "{head}");
        }
    }

    #[tokio::test]
    async fn retry_after_is_honoured_up_to_the_limit() {
        let policy = DownloadPolicy {
            max_retry_after: STALL_TIMEOUT,
            ..test_policy()
        };
        let rate_limited = Reply {
            head: "429 Too Many Requests\r\nRetry-After: 3600",
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let (result, _, requests) = test_download(&policy, vec![rate_limited, COMPLETE]).await;
        result.unwrap();
        assert!(start.elapsed() >= STALL_TIMEOUT);
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn retry_delays_grow_and_are_bounded() {
        let policy = DownloadPolicy::new(false);
        let delays: Vec<_> = (1..=policy.max_retries)
            .map(|retry| policy.retry_delay(retry, None).as_millis())
            .collect();
        assert_eq!(
            delays,
            [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000, 8000, 8000]
        );
        for (retry_after, delay) in [(0, 4), (20, 20), (3600, 30)] {
            assert_eq!(
                policy.retry_delay(4, Some(Duration::from_secs(retry_after))),
                Duration::from_secs(delay)
            );
        }
    }

    /// Downloads a file with the default policy.
    struct DownloadInstaller {
        url: String,
        directory: tempfile::TempDir,
    }

    #[async_trait]
    impl Installable for DownloadInstaller {
        async fn install(&self) -> Result<Vec<String>, Error> {
            let directory = self.directory.path().to_str().unwrap();
            download_file(self.url.clone(), "file", directory, false, false).await?;
            Ok(vec![])
        }

        fn name(&self) -> String {
            "download".into()
        }
    }

    #[tokio::test]
    async fn permanent_http_errors_are_not_retried() {
        for head in ["404 Not Found", "403 Forbidden"] {
            let (url, requests) = test_server(vec![Reply {
                head,
                ..Default::default()
            }])
            .await;
            let installer = DownloadInstaller {
                url,
                directory: tempfile::tempdir().unwrap(),
            };
            let result = install_all(vec![Box::new(installer)]).await;
            assert!(matches!(result, Err(Error::HttpError(err)) if err == head));
            assert_eq!(requests.lock().unwrap().len(), 1, "{head}");
        }
    }

    /// Runs the calling test again in a child process with only the given proxy variables.
    ///
    /// This isolates the global logger and environment from parallel tests. Returns the
    /// child's output, or `None` in the child.
    fn run_in_child(test: &str, proxy_env: &[(&str, &str)]) -> Option<String> {
        const CHILD_ENV: &str = "ESPUP_TEST_PROXY_CHILD";
        if env::var_os(CHILD_ENV).is_some() {
            crate::logging::initialize_logger("debug");
            return None;
        }

        let mut command = std::process::Command::new(env::current_exe().unwrap());
        for name in ["https_proxy", "http_proxy", "all_proxy", "no_proxy"] {
            command.env_remove(name).env_remove(name.to_uppercase());
        }
        let output = command
            .args([
                "--exact",
                &format!("toolchain::tests::{test}"),
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("RUST_LOG", "debug")
            .envs(proxy_env.iter().copied())
            .output()
            .unwrap();
        let logs = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{proxy_env:?}: {logs}");
        assert!(logs.contains("1 passed"), "{proxy_env:?}: {logs}");
        Some(logs)
    }

    fn assert_no_credentials(logs: &str) {
        for secret in ["test-user", "test-password", "dGVzdC11c2Vy"] {
            assert!(!logs.contains(secret), "{logs}");
        }
    }

    #[test]
    fn proxy_logging_does_not_disclose_credentials() {
        const PROXY: &str = "http://test-user:test-password@localhost:1234";
        let Some(logs) = run_in_child(
            "proxy_logging_does_not_disclose_credentials",
            &[("https_proxy", PROXY)],
        ) else {
            assert!(https_proxy().unwrap().is_some());
            return;
        };
        assert!(
            logs.contains("Found HTTPS proxy in environment variable https_proxy"),
            "{logs}"
        );
        assert_no_credentials(&logs);
    }

    #[test]
    fn empty_proxy_variables_are_ignored() {
        for proxy_env in [
            [("https_proxy", ""), ("HTTPS_PROXY", "")],
            [("all_proxy", ""), ("ALL_PROXY", "")],
        ] {
            if run_in_child("empty_proxy_variables_are_ignored", &proxy_env).is_none() {
                assert!(https_proxy().unwrap().is_none());
                build_proxy_blocking_client().unwrap();
                build_proxy_async_client(Policy::none()).unwrap();
                return;
            }
        }
    }

    #[test]
    fn malformed_proxy_returns_an_error_without_credentials() {
        let Some(logs) = run_in_child(
            "malformed_proxy_returns_an_error_without_credentials",
            &[("https_proxy", "http://test-user:test-password@[bad")],
        ) else {
            for err in [
                build_proxy_blocking_client().unwrap_err(),
                build_proxy_async_client(Policy::none()).unwrap_err(),
            ] {
                assert!(matches!(err, Error::InvalidProxy("https_proxy")));
                println!("{err} {err:?}");
            }
            return;
        };
        assert_no_credentials(&logs);
    }

    #[test]
    fn no_proxy_bypasses_the_proxy() {
        use std::io::Read;

        // The proxy records the request and closes the connection.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut buffer = [0; 1024];
                let len = stream.unwrap().read(&mut buffer).unwrap();
                sender
                    .send(String::from_utf8_lossy(&buffer[..len]).to_lowercase())
                    .unwrap();
            }
        });

        // Unescaped characters in the password must not disable the proxy.
        let proxy = format!("http://test-user:test^password@{address}");
        for (no_proxy_env, uses_proxy) in [
            (vec![("NO_PROXY", "")], true),
            (vec![("NO_PROXY", "example.com")], true),
            (vec![("NO_PROXY", "*")], false),
            (vec![("NO_PROXY", "example.com,localhost")], false),
            (vec![("NO_PROXY", ""), ("no_proxy", "localhost")], false),
        ] {
            let mut proxy_env = vec![("https_proxy", proxy.as_str())];
            proxy_env.extend(&no_proxy_env);
            let Some(logs) = run_in_child("no_proxy_bypasses_the_proxy", &proxy_env) else {
                // Nothing listens on port 1, so this fails with and without the proxy.
                let client = build_proxy_blocking_client().unwrap();
                client.get("https://localhost:1/").send().unwrap_err();
                return;
            };
            assert_no_credentials(&logs);
            let request = requests.try_iter().last();
            assert_eq!(request.is_some(), uses_proxy, "{no_proxy_env:?}");
            if let Some(request) = request {
                assert!(request.starts_with("connect localhost:1 "), "{request}");
                // Lowercase Base64 of `test-user:test^password`.
                let credentials = "basic dgvzdc11c2vyonrlc3recgfzc3dvcmq=";
                assert!(request.contains(credentials), "{request}");
            }
        }
    }

    fn write_zip(path: &Path, name: &str) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"archive content").unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn stripped_zip_rejects_escaping_paths() {
        for name in [
            "esp/../outside",
            "esp/../../outside",
            "esp//outside",
            r"esp/..\outside",
            "esp/C:/outside",
            r"esp/C:\outside",
            "esp/.. /outside",
            "esp/bin/../../outside",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("rust.zip.part");
            let output = dir.path().join("output");
            let outside = dir.path().join("outside");
            std::fs::write(&outside, b"untouched").unwrap();
            write_zip(&archive, name);
            assert!(
                matches!(
                    extract_downloaded_file("rust.zip", &archive, output.to_str().unwrap(), true),
                    Err(Error::UnsafeArchivePath(_))
                ),
                "{name}"
            );
            assert_eq!(std::fs::read(&outside).unwrap(), b"untouched");
            assert!(!output.exists());
        }
    }

    #[test]
    fn stripped_zip_extracts_regular_entries_and_ignores_other_roots() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("rust.zip.part");
        let output = dir.path().join("output");
        write_zip(&archive, "esp/bin/rustc.exe");
        extract_downloaded_file("rust.zip", &archive, output.to_str().unwrap(), true).unwrap();
        assert_eq!(
            std::fs::read(output.join("bin/rustc.exe")).unwrap(),
            b"archive content"
        );
        write_zip(&archive, "other/ignored");
        extract_downloaded_file("rust.zip", &archive, output.to_str().unwrap(), true).unwrap();
        assert!(!output.join("other").exists());
    }

    #[test]
    fn malformed_zip_returns_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("rust.zip.part");
        std::fs::write(&archive, b"not a zip").unwrap();
        assert!(matches!(
            extract_downloaded_file("rust.zip", &archive, dir.path().to_str().unwrap(), true),
            Err(Error::ZipError(_))
        ));
    }
}

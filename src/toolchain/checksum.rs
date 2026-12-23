//! SHA-256 verification of downloaded archives.
//!
//! The expected hashes come from the release that contains the archive. They detect corrupted
//! downloads and partial files completed with different content, not a compromised release.

use crate::{
    error::Error,
    toolchain::{build_proxy_async_client, disable_http_timeouts},
};
use log::{debug, info, warn};
use reqwest::{StatusCode, redirect::Policy};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    time::Duration,
};
use tokio::fs::remove_file;
use tokio_retry2::{Retry, RetryError};

/// Delays before retrying to download a checksum file.
#[cfg(not(test))]
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
#[cfg(test)]
const RETRY_DELAYS: [Duration; 4] = [Duration::from_millis(1); 4];

/// Returns the hash that a checksum file of a release lists for an archive.
///
/// Returns `None` if the release has no such file or it doesn't list the archive, since old
/// releases must remain installable. Any other failure is an error: the file is in the same
/// server as the archive, so ignoring it would only weaken the verification.
pub(super) async fn fetch_sha256(url: &str, archive: &str) -> Result<Option<String>, Error> {
    debug!("Downloading checksum file: '{url}'");
    let client = build_proxy_async_client(Policy::default())?;
    let checksums = Retry::spawn(RETRY_DELAYS, || async {
        let transient = |err| {
            RetryError::transient(Error::HttpError(format!(
                "Failed to download checksum file '{url}': {err}"
            )))
        };
        let mut request = client.get(url);
        if !disable_http_timeouts() {
            request = request.timeout(Duration::from_secs(30));
        }
        let response = request
            .send()
            .await
            .map_err(|err| transient(err.to_string()))?;
        match response.status() {
            status if status.is_success() => response
                .text()
                .await
                .map(Some)
                .map_err(|err| transient(err.to_string())),
            StatusCode::NOT_FOUND => Ok(None),
            status
                if status.is_server_error()
                    || status == StatusCode::REQUEST_TIMEOUT
                    || status == StatusCode::TOO_MANY_REQUESTS =>
            {
                Err(transient(status.to_string()))
            }
            status => Err(RetryError::permanent(Error::HttpError(format!(
                "Failed to download checksum file '{url}': {status}"
            )))),
        }
    })
    .await?;

    let Some(checksums) = checksums else {
        warn!("Can't verify '{archive}': its release has no checksum file '{url}'");
        return Ok(None);
    };
    let sha256 = find_sha256(&checksums, archive);
    if sha256.is_none() {
        warn!("Can't verify '{archive}': it isn't listed in '{url}'");
    }
    Ok(sha256)
}

/// Finds the hash of an archive in the output format of `sha256sum`: `<hash> *<name>` lines,
/// with an optional `*`. Other lines, such as `# <name>: <size> bytes` comments, are ignored.
fn find_sha256(checksums: &str, archive: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let is_sha256 = hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
        (is_sha256 && name.strip_prefix('*').unwrap_or(name) == archive)
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Fails if the hash of a downloaded archive isn't the expected one, deleting the file.
pub(super) async fn verify_sha256(path: &Path, archive: &str, expected: &str) -> Result<(), Error> {
    let file = path.to_path_buf();
    // Hashing takes long enough to delay the other installers.
    let actual = tokio::task::spawn_blocking(move || file_sha256(&file)).await??;
    if actual != expected {
        // Otherwise, the next attempt would resume or reuse the bad content.
        remove_file(path).await?;
        return Err(Error::ChecksumMismatch {
            archive: archive.to_string(),
            expected: expected.to_string(),
            actual,
        });
    }
    info!("Verified SHA-256 checksum of '{archive}'");
    Ok(())
}

/// Hashes a file without loading it into memory.
fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(len) => hasher.update(&buffer[..len]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::toolchain::{Installable, download_verified_file, github_headers, install_all};
    use async_trait::async_trait;
    use std::{
        collections::HashMap,
        fs,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };
    use tempfile::TempDir;

    /// Path and start of the requested range, 0 by default.
    type Request = (String, usize);

    /// Local HTTP server that supports resuming downloads and records the requests.
    pub(in crate::toolchain) struct TestServer {
        pub(in crate::toolchain) url: String,
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl TestServer {
        /// Serves files given by their path, status and content. Other paths return 404.
        pub(in crate::toolchain) fn new<const N: usize>(
            files: [(String, &'static str, Vec<u8>); N],
        ) -> Self {
            let files = files.map(|(path, status, body)| (path, (status, body)));
            let files = HashMap::from(files);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let recorded = requests.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = BufReader::new(stream.unwrap());
                    let mut request = String::new();
                    while stream.read_line(&mut request).unwrap() > 2 {}
                    let request = request.to_lowercase();
                    let path = request.split_whitespace().nth(1).unwrap();
                    let path = path.trim_start_matches('/').to_string();
                    let start = request
                        .split_once("range: bytes=")
                        .and_then(|(_, range)| range.split_once('-')?.0.parse().ok())
                        .unwrap_or(0);

                    let (status, body) = match files.get(&path) {
                        Some((_, body)) if start > 0 => ("206 Partial Content", &body[start..]),
                        Some((status, body)) => (*status, body.as_slice()),
                        None => ("404 Not Found", [].as_slice()),
                    };
                    recorded.lock().unwrap().push((path, start));
                    let stream = stream.get_mut();
                    let length = body.len();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    stream.write_all(body).unwrap();
                }
            });
            Self { url, requests }
        }

        pub(in crate::toolchain) fn requests(&self) -> Vec<Request> {
            self.requests.lock().unwrap().clone()
        }

        /// URL that refuses connections.
        pub(in crate::toolchain) fn unreachable_url() -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        }
    }

    const ARCHIVE: &str = "xtensa-esp-elf-16.1.0_20260609-aarch64-apple-darwin.tar.xz";
    /// Excerpt of `crosstool-NG-esp-16.1.0_20260609-checksum.sha256`.
    const CHECKSUMS: &str = "\
# xtensa-esp-elf-16.1.0_20260609-aarch64-apple-darwin.tar.xz: 77656644 bytes
be4eb81c12c9bbf6ead79c758bfa81b8e6ec9a695372f946ac924c70c32f273d *xtensa-esp-elf-16.1.0_20260609-aarch64-apple-darwin.tar.xz
# xtensa-esp-elf-16.1.0_20260609-x86_64-w64-mingw32.zip: 247075663 bytes
cb59cbfe7f8ce35700dc407e4ce17af95576cc11285e024caea8a2bd6e590da9 *xtensa-esp-elf-16.1.0_20260609-x86_64-w64-mingw32.zip
";

    /// Creates an archive that contains the file `bin/gcc`.
    fn archive() -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o755);
        let mut archive = tar::Builder::new(xz2::write::XzEncoder::new(Vec::new(), 1));
        archive
            .append_data(&mut header, "bin/gcc", b"gcc".as_slice())
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap()
    }

    fn sha256(content: &[u8]) -> String {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), content).unwrap();
        file_sha256(file.path()).unwrap()
    }

    fn archive_server(content: Vec<u8>) -> TestServer {
        TestServer::new([(ARCHIVE.to_string(), "200 OK", content)])
    }

    async fn download(
        server: &TestServer,
        dir: &TempDir,
        sha256: Option<&str>,
    ) -> Result<(), Error> {
        let url = format!("{}/{ARCHIVE}", server.url);
        let output = dir.path().to_str().unwrap();
        download_verified_file(url, "gcc.tar.xz", output, true, false, sha256)
            .await
            .map(drop)
    }

    fn assert_extracted(dir: &TempDir) {
        assert_eq!(fs::read(dir.path().join("bin/gcc")).unwrap(), b"gcc");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn published_checksum_files_are_parsed() {
        for checksums in [CHECKSUMS.to_string(), CHECKSUMS.replace('\n', "\r\n")] {
            for (name, hash) in [
                (
                    ARCHIVE,
                    "be4eb81c12c9bbf6ead79c758bfa81b8e6ec9a695372f946ac924c70c32f273d",
                ),
                (
                    "xtensa-esp-elf-16.1.0_20260609-x86_64-w64-mingw32.zip",
                    "cb59cbfe7f8ce35700dc407e4ce17af95576cc11285e024caea8a2bd6e590da9",
                ),
            ] {
                assert_eq!(find_sha256(&checksums, name).as_deref(), Some(hash));
            }
            // Names must match completely.
            for name in ["", "xtensa-esp-elf-16.1.0_20260609", "riscv32-esp-elf.zip"] {
                assert_eq!(find_sha256(&checksums, name), None);
            }
        }
    }

    #[test]
    fn checksum_file_variants_are_parsed() {
        let hash = "AB".repeat(32);
        for separator in [" *", "  ", " "] {
            let line = format!("{hash}{separator}a.zip");
            assert_eq!(find_sha256(&line, "a.zip"), Some(hash.to_lowercase()));
        }
        for line in [
            "",
            "a.zip",
            "1234 *a.zip",
            &format!("{} *a.zip", "x".repeat(64)),
        ] {
            assert_eq!(find_sha256(line, "a.zip"), None);
        }
    }

    #[test]
    fn files_larger_than_the_buffer_are_hashed_completely() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[tokio::test]
    async fn checksum_files_are_fetched() {
        let server = TestServer::new([
            ("sums".into(), "200 OK", CHECKSUMS.into()),
            ("busy".into(), "503 Service Unavailable", vec![]),
            ("forbidden".into(), "403 Forbidden", vec![]),
        ]);
        let url = |path: &str| format!("{}/{path}", server.url);

        assert_eq!(
            fetch_sha256(&url("sums"), ARCHIVE)
                .await
                .unwrap()
                .as_deref(),
            Some("be4eb81c12c9bbf6ead79c758bfa81b8e6ec9a695372f946ac924c70c32f273d")
        );
        // Unlisted archives and releases without checksums can still be installed.
        assert_eq!(fetch_sha256(&url("sums"), "a.zip").await.unwrap(), None);
        assert_eq!(fetch_sha256(&url("missing"), ARCHIVE).await.unwrap(), None);

        for (path, attempts) in [("busy", 5), ("forbidden", 1)] {
            assert!(matches!(
                fetch_sha256(&url(path), ARCHIVE).await,
                Err(Error::HttpError(err)) if err.contains(&url(path))
            ));
            let requests = server.requests();
            let requests = requests.iter().filter(|(request, _)| request == path);
            assert_eq!(requests.count(), attempts, "{path}");
        }
        assert!(matches!(
            fetch_sha256(&TestServer::unreachable_url(), ARCHIVE).await,
            Err(Error::HttpError(_))
        ));
    }

    #[tokio::test]
    async fn matching_and_unverifiable_archives_are_extracted() {
        let archive = archive();
        for sha256 in [Some(sha256(&archive)), None] {
            let server = archive_server(archive.clone());
            let dir = TempDir::new().unwrap();
            download(&server, &dir, sha256.as_deref()).await.unwrap();
            assert_extracted(&dir);
            assert_eq!(server.requests().len(), 1);
        }
    }

    #[tokio::test]
    async fn resumed_downloads_are_verified_completely() {
        let archive = archive();
        let hash = sha256(&archive);
        let resumed = (ARCHIVE.to_string(), 20);
        let restarted = (ARCHIVE.to_string(), 0);
        let good = archive[..20].to_vec();
        let mut corrupted = good.clone();
        corrupted[15] ^= 1;
        for (partial, requests) in [
            (good, vec![resumed.clone()]),
            (corrupted, vec![resumed, restarted]),
        ] {
            let server = archive_server(archive.clone());
            let dir = TempDir::new().unwrap();
            fs::write(dir.path().join("gcc.tar.xz.part"), partial).unwrap();
            download(&server, &dir, Some(&hash)).await.unwrap();
            assert_extracted(&dir);
            assert_eq!(server.requests(), requests);
        }
    }

    struct Installer {
        server: TestServer,
        dir: TempDir,
        sha256: String,
    }

    #[async_trait]
    impl Installable for Arc<Installer> {
        async fn install(&self) -> Result<Vec<String>, Error> {
            download(&self.server, &self.dir, Some(&self.sha256)).await?;
            Ok(vec![])
        }

        fn name(&self) -> String {
            "test".into()
        }
    }

    #[tokio::test]
    async fn mismatched_archives_are_deleted_and_downloaded_again_only_once() {
        let archive = archive();
        let actual = sha256(&archive);
        let expected = "0".repeat(64);
        let installer = Arc::new(Installer {
            server: archive_server(archive),
            dir: TempDir::new().unwrap(),
            sha256: expected.clone(),
        });

        let error = install_all(vec![Box::new(installer.clone())])
            .await
            .unwrap_err();
        assert!(matches!(error, Error::ChecksumMismatch { .. }));
        for text in [ARCHIVE, &expected, &actual] {
            assert!(error.to_string().contains(text), "{error}");
        }
        assert_eq!(fs::read_dir(installer.dir.path()).unwrap().count(), 0);
        assert_eq!(
            installer.server.requests(),
            vec![(ARCHIVE.to_string(), 0); 2]
        );
    }

    #[test]
    fn malformed_github_tokens_are_reported() {
        assert!(github_headers(None).is_ok());
        assert!(github_headers(Some("token")).is_ok());
        assert!(matches!(
            github_headers(Some("token\n")),
            Err(Error::GithubTokenInvalid)
        ));
    }
}

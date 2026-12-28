//! Hardened HTTPS [`OtaTransport`] trait, production `curl` transport, and deterministic mock transport.

use super::manifest::{OtaError, validate_https_url};
use super::staging::STREAM_CHUNK_BYTES;
use crate::wifi::DEFAULT_CA_BUNDLE_PATH;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Default `curl` binary invoked by [`CurlOtaTransport`].
pub const DEFAULT_CURL_BIN: &str = "curl";

/// Default TCP/TLS connect timeout for HTTPS OTA downloads (10 s).
pub const DEFAULT_CURL_CONNECT_TIMEOUT_SECS: u64 = 10;

/// Maximum allowable TCP/TLS connect timeout (60 s).
pub const MAX_CURL_CONNECT_TIMEOUT_SECS: u64 = 60;

/// Default overall transfer timeout per HTTPS request (45 s, inside post-drive hold budget).
pub const DEFAULT_CURL_MAX_TIME_SECS: u64 = 45;

/// Maximum allowable overall transfer timeout per HTTPS request (120 s).
pub const MAX_CURL_MAX_TIME_SECS: u64 = 120;

/// Default maximum HTTPS-only redirect hops (`--max-redirs`).
pub const DEFAULT_CURL_MAX_REDIRS: u8 = 3;

/// Maximum allowable HTTPS-only redirect hops.
pub const MAX_CURL_MAX_REDIRS: u8 = 5;

/// Upper bound on captured `curl` stderr diagnostic bytes (4 KiB).
const MAX_CURL_STDERR_BYTES: usize = 4_096;

/// `libcurl` exit code for `CURLE_FILESIZE_EXCEEDED`.
const CURL_EXIT_FILESIZE_EXCEEDED: i32 = 63;

/// Testable HTTPS fetch boundary for downloading signed manifests and assets.
///
/// ## Milestone 3 Linux HTTPS Transport Hardening Contract
/// Any production Linux implementation (e.g. `curl` subprocess or Rust TLS client) MUST enforce:
/// - TLS 1.2+ only (`--tlsv1.2`)
/// - Pinned/system CA bundle (`--cacert <ca_bundle_path>`)
/// - HTTPS-only protocol & redirects (`--proto =https --proto-redir =https`)
/// - Strict response size cap (`--max-filesize <max_bytes>`)
/// - Explicit `--` option terminator immediately before the URL argument
pub trait OtaTransport: Send {
    fn fetch_bytes(&mut self, url: &str, max_bytes: u64) -> Result<Vec<u8>, OtaError>;

    /// Stream an HTTPS asset into `writer` with a strict `max_bytes` upper bound.
    /// Production transports should override this to stream in 64 KiB chunks without
    /// buffering multi-megabyte payloads on the heap.
    fn fetch_to_writer(
        &mut self,
        url: &str,
        max_bytes: u64,
        writer: &mut dyn Write,
    ) -> Result<u64, OtaError> {
        let data = self.fetch_bytes(url, max_bytes)?;
        if data.len() as u64 > max_bytes {
            return Err(OtaError::BudgetExceeded {
                total_bytes: data.len() as u64,
                limit: max_bytes,
            });
        }
        writer
            .write_all(&data)
            .map_err(|e| OtaError::Io(e.to_string()))?;
        Ok(data.len() as u64)
    }
}

/// Configuration for the production hardened [`CurlOtaTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlOtaConfig {
    /// Executable path or name for `curl` (default `"curl"`).
    pub curl_bin: PathBuf,
    /// Absolute path to a non-symlink PEM CA bundle (default `"/etc/ssl/certs/ca-certificates.crt"`).
    pub ca_bundle_path: PathBuf,
    /// Connect timeout in seconds (clamped `1..=60`, default `10`).
    pub connect_timeout_secs: u64,
    /// Overall request timeout in seconds (clamped `1..=120`, default `45`).
    pub max_time_secs: u64,
    /// Maximum HTTPS-only redirects (clamped `0..=5`, default `3`).
    pub max_redirs: u8,
    /// Optional network interface binding passed via `--interface` (e.g. `Some("wlan0".into())`).
    pub interface: Option<String>,
}

impl Default for CurlOtaConfig {
    fn default() -> Self {
        Self {
            curl_bin: PathBuf::from(DEFAULT_CURL_BIN),
            ca_bundle_path: PathBuf::from(DEFAULT_CA_BUNDLE_PATH),
            connect_timeout_secs: DEFAULT_CURL_CONNECT_TIMEOUT_SECS,
            max_time_secs: DEFAULT_CURL_MAX_TIME_SECS,
            max_redirs: DEFAULT_CURL_MAX_REDIRS,
            interface: None,
        }
    }
}

impl CurlOtaConfig {
    pub fn new(ca_bundle_path: impl Into<PathBuf>) -> Self {
        Self {
            ca_bundle_path: ca_bundle_path.into(),
            ..Self::default()
        }
    }

    pub fn with_curl_bin(mut self, curl_bin: impl Into<PathBuf>) -> Self {
        self.curl_bin = curl_bin.into();
        self
    }

    pub fn with_interface(mut self, iface: impl Into<String>) -> Self {
        self.interface = Some(iface.into());
        self
    }

    pub fn with_timeouts(mut self, connect_timeout_secs: u64, max_time_secs: u64) -> Self {
        self.connect_timeout_secs = connect_timeout_secs;
        self.max_time_secs = max_time_secs;
        self
    }

    pub fn with_max_redirs(mut self, max_redirs: u8) -> Self {
        self.max_redirs = max_redirs;
        self
    }
}

/// RAII child guard ensuring `curl` is always killed and reaped on early abort, error, or panic.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let mut c = self
            .child
            .take()
            .ok_or_else(|| io::Error::other("curl child process already waited"))?;
        c.wait()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn validate_curl_iface(iface: &str) -> Result<(), OtaError> {
    let bytes = iface.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 15
        || !bytes[0].is_ascii_alphabetic()
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(OtaError::Transport(format!(
            "invalid curl interface name {iface:?}"
        )));
    }
    Ok(())
}

fn validate_ca_bundle_path(path: &Path) -> Result<&str, OtaError> {
    let Some(s) = path.to_str() else {
        return Err(OtaError::Transport(format!(
            "CA bundle path {} is not valid UTF-8",
            path.display()
        )));
    };
    if s.is_empty()
        || !path.is_absolute()
        || s.starts_with('-')
        || s.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(OtaError::Transport(format!(
            "invalid CA bundle path {s:?} (must be an absolute control-char-free path)"
        )));
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| {
            OtaError::Transport(format!("open CA bundle {} failed: {e}", path.display()))
        })?;
    let meta = f.metadata().map_err(|e| {
        OtaError::Transport(format!("stat CA bundle {} failed: {e}", path.display()))
    })?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(OtaError::Transport(format!(
            "CA bundle {} must be a non-empty regular file",
            path.display()
        )));
    }
    Ok(s)
}

/// Production hardened HTTPS [`OtaTransport`] backed by `curl`.
///
/// Enforces every Milestone 3 transport security invariant fail-closed:
/// - Disables `~/.curlrc` (`-q` at argv index 0) and scrubs proxy/CA env vars (`HTTP_PROXY`,
///   `HTTPS_PROXY`, `CURL_CA_BUNDLE`, `SSL_CERT_FILE`, etc.) before spawn
/// - TLS 1.2+ only (`--tlsv1.2`) with explicit non-symlink regular-file CA bundle (`--cacert`)
/// - HTTPS-only protocol & redirects (`--proto =https --proto-redir =https`), URL globbing off (`--globoff`)
/// - Response size cap (`--max-filesize`) PLUS live 64 KiB chunk streaming cap in Rust that
///   immediately kills and reaps `curl` if a chunked server omits `Content-Length` and overflows `max_bytes`
/// - Explicit `--` option terminator immediately before `<url>`
#[derive(Debug, Clone)]
pub struct CurlOtaTransport {
    config: CurlOtaConfig,
    cancel: Option<Arc<AtomicBool>>,
}

impl Default for CurlOtaTransport {
    fn default() -> Self {
        Self::new(CurlOtaConfig::default())
    }
}

impl CurlOtaTransport {
    pub fn new(config: CurlOtaConfig) -> Self {
        Self {
            config,
            cancel: None,
        }
    }

    /// Attach a cooperative cancellation flag polled every `<= 50 ms` via `poll(2)` during
    /// `curl` streaming/handshake so `ACC ON` / Reverse / low-voltage yield kills `curl` promptly.
    pub fn with_cancel_flag(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
    }

    pub fn config(&self) -> &CurlOtaConfig {
        &self.config
    }

    /// Validate URL, CA bundle, binary path, and interface, and construct the exact hardened
    /// `curl` argv vector.
    pub fn build_curl_args(&self, url: &str, max_bytes: u64) -> Result<Vec<String>, OtaError> {
        validate_https_url(url)?;

        let bin_str = self.config.curl_bin.to_str().ok_or_else(|| {
            OtaError::Transport(format!(
                "curl binary path {} is not valid UTF-8",
                self.config.curl_bin.display()
            ))
        })?;
        if bin_str.is_empty()
            || bin_str.starts_with('-')
            || bin_str.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return Err(OtaError::Transport(format!(
                "invalid curl binary path {bin_str:?}"
            )));
        }

        let ca_str = validate_ca_bundle_path(&self.config.ca_bundle_path)?;

        if let Some(ref iface) = self.config.interface {
            validate_curl_iface(iface)?;
        }

        let connect_timeout_s = self
            .config
            .connect_timeout_secs
            .clamp(1, MAX_CURL_CONNECT_TIMEOUT_SECS);
        let max_time_s = self.config.max_time_secs.clamp(1, MAX_CURL_MAX_TIME_SECS);
        let max_redirs = self.config.max_redirs.min(MAX_CURL_MAX_REDIRS);
        // Older libcurl treats `--max-filesize 0` as unlimited; pass `>= 1` to curl while the
        // Rust streaming loop still enforces the exact `max_bytes` bound (including `0`).
        let curl_max_filesize = max_bytes.max(1);

        let mut args = vec![
            "-q".to_string(),
            "--silent".to_string(),
            "--show-error".to_string(),
            "--fail".to_string(),
            "--globoff".to_string(),
            "--tlsv1.2".to_string(),
            "--cacert".to_string(),
            ca_str.to_string(),
            "--proto".to_string(),
            "=https".to_string(),
            "--proto-redir".to_string(),
            "=https".to_string(),
            "--max-filesize".to_string(),
            curl_max_filesize.to_string(),
            "--connect-timeout".to_string(),
            connect_timeout_s.to_string(),
            "--max-time".to_string(),
            max_time_s.to_string(),
            "--max-redirs".to_string(),
            max_redirs.to_string(),
        ];
        if max_redirs > 0 {
            args.push("--location".to_string());
        }
        if let Some(ref iface) = self.config.interface {
            args.push("--interface".to_string());
            args.push(iface.clone());
        }
        args.push("--".to_string());
        args.push(url.to_string());
        Ok(args)
    }
}

impl OtaTransport for CurlOtaTransport {
    fn fetch_bytes(&mut self, url: &str, max_bytes: u64) -> Result<Vec<u8>, OtaError> {
        let mut out = Vec::with_capacity(max_bytes.min(STREAM_CHUNK_BYTES as u64) as usize);
        self.fetch_to_writer(url, max_bytes, &mut out)?;
        Ok(out)
    }

    fn fetch_to_writer(
        &mut self,
        url: &str,
        max_bytes: u64,
        writer: &mut dyn Write,
    ) -> Result<u64, OtaError> {
        if self.is_cancelled() {
            return Err(OtaError::Transport("OTA fetch cancelled".to_string()));
        }
        let args = self.build_curl_args(url, max_bytes)?;

        let mut cmd = Command::new(&self.config.curl_bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in [
            "CURL_CA_BUNDLE",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "SSLKEYLOGFILE",
            "CURL_HOME",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(var);
        }

        let mut child = cmd.spawn().map_err(|e| {
            OtaError::Transport(format!("spawn {}: {e}", self.config.curl_bin.display()))
        })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| OtaError::Transport("failed to capture curl stdout".to_string()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| OtaError::Transport("failed to capture curl stderr".to_string()))?;

        // Drain stderr concurrently in a scoped thread (bounded to 4 KiB retained) so curl can
        // never deadlock on a full stderr pipe. `child_guard` lives INSIDE the scope closure so
        // even a panic inside `writer.write_all` kills/reaps curl BEFORE `scope` joins `stderr_handle`.
        let (stream_res, stderr_text) = std::thread::scope(|scope| {
            let stderr_handle = scope.spawn(move || {
                let mut captured = Vec::new();
                let mut scratch = [0u8; 1024];
                loop {
                    match stderr.read(&mut scratch) {
                        Ok(0) => break,
                        Ok(n) => {
                            if captured.len() < MAX_CURL_STDERR_BYTES {
                                let take = (MAX_CURL_STDERR_BYTES - captured.len()).min(n);
                                captured.extend_from_slice(&scratch[..take]);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                String::from_utf8_lossy(&captured).into_owned()
            });

            let mut child_guard = ChildGuard::new(child);
            let mut buf = [0u8; STREAM_CHUNK_BYTES];
            let mut total: u64 = 0;

            let res: Result<u64, OtaError> = loop {
                if self.is_cancelled() {
                    child_guard.kill_and_wait();
                    break Err(OtaError::Transport("OTA fetch cancelled".to_string()));
                }
                if self.cancel.is_some() {
                    let mut pfd = libc::pollfd {
                        fd: stdout.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `pfd` points to a valid single `libc::pollfd` for the live stdout fd.
                    let prc = unsafe { libc::poll(&mut pfd, 1, 50) };
                    if prc == 0 {
                        continue;
                    }
                    if prc < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                    }
                }
                match stdout.read(&mut buf) {
                    Ok(0) => break Ok(total),
                    Ok(n) => {
                        let next = total.saturating_add(n as u64);
                        if next > max_bytes {
                            child_guard.kill_and_wait();
                            break Err(OtaError::BudgetExceeded {
                                total_bytes: next,
                                limit: max_bytes,
                            });
                        }
                        if let Err(e) = writer.write_all(&buf[..n]) {
                            child_guard.kill_and_wait();
                            break Err(OtaError::Io(e.to_string()));
                        }
                        total = next;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        child_guard.kill_and_wait();
                        break Err(OtaError::Io(e.to_string()));
                    }
                }
            };

            drop(stdout);

            let final_res = match res {
                Ok(written) => match child_guard.wait() {
                    Ok(status) => Ok((written, status)),
                    Err(e) => Err(OtaError::Transport(format!("wait curl: {e}"))),
                },
                Err(e) => Err(e),
            };

            let stderr_msg = stderr_handle.join().unwrap_or_default();
            (final_res, stderr_msg)
        });

        let (written, status) = stream_res?;
        if !status.success() {
            if status.code() == Some(CURL_EXIT_FILESIZE_EXCEEDED) {
                return Err(OtaError::BudgetExceeded {
                    total_bytes: max_bytes.saturating_add(1),
                    limit: max_bytes,
                });
            }
            let detail = stderr_text.trim();
            return Err(OtaError::Transport(if detail.is_empty() {
                format!("curl exited {:?}", status.code())
            } else {
                format!("curl exited {:?}: {detail}", status.code())
            }));
        }

        Ok(written)
    }
}

// ── Deterministic Mock Transport for Tests ───────────────────────────────────

#[derive(Debug, Default)]
pub struct MockOtaTransport {
    pub responses: BTreeMap<String, Vec<u8>>,
    pub fetched_urls: Vec<String>,
}

impl OtaTransport for MockOtaTransport {
    fn fetch_bytes(&mut self, url: &str, max_bytes: u64) -> Result<Vec<u8>, OtaError> {
        self.fetched_urls.push(url.to_string());
        let Some(data) = self.responses.get(url) else {
            return Err(OtaError::Transport(format!("404 not found: {url}")));
        };
        if data.len() as u64 > max_bytes {
            return Err(OtaError::BudgetExceeded {
                total_bytes: data.len() as u64,
                limit: max_bytes,
            });
        }
        Ok(data.clone())
    }

    fn fetch_to_writer(
        &mut self,
        url: &str,
        max_bytes: u64,
        writer: &mut dyn Write,
    ) -> Result<u64, OtaError> {
        self.fetched_urls.push(url.to_string());
        let Some(data) = self.responses.get(url) else {
            return Err(OtaError::Transport(format!("404 not found: {url}")));
        };
        if data.len() as u64 > max_bytes {
            return Err(OtaError::BudgetExceeded {
                total_bytes: data.len() as u64,
                limit: max_bytes,
            });
        }
        let mut written = 0u64;
        for chunk in data.chunks(STREAM_CHUNK_BYTES) {
            writer
                .write_all(chunk)
                .map_err(|e| OtaError::Io(e.to_string()))?;
            written = written.saturating_add(chunk.len() as u64);
        }
        Ok(written)
    }
}

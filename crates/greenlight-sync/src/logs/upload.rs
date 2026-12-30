// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust HTTP/HTTPS drive log uploader powered by `ureq 3` + `rustls` (`ring` provider,
//! loading PEM roots from `/etc/ssl/certs/ca-certificates.crt` with ZERO `curl`/OpenSSL/libcurl).

use super::LogBundleError;
use super::queue::validate_bundle_filename;
use crate::config::{
    CARPLAY_AP_IP, UploadUrlPolicy, is_rfc1918_ipv4, is_ssrf_forbidden_ipv4, validate_bearer_token,
    validate_upload_url_with_policy,
};
use crate::wifi::DEFAULT_CA_BUNDLE_PATH;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use ureq::config::{Config as UreqConfig, IpFamily};
use ureq::http::Uri;
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, TlsProvider, parse_pem};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use ureq::{Agent, SendBody};

/// Default TCP/TLS connect timeout (8 s, fits comfortably inside post-drive hold budget).
pub const DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS: u64 = 8;

/// Default total per-bundle upload timeout (25 s, fits inside <= 35 s PowerHold budget).
pub const DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS: u64 = 25;

/// Hard ceiling on total upload timeout so an upload can never exceed PowerHold safety limits.
pub const MAX_UPLOAD_TOTAL_TIMEOUT_SECS: u64 = 35;

/// Upper bound on CA bundle file size read from disk (4 MiB).
const MAX_CA_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;

/// Chunk size used by [`CancelableReader`] to poll cooperative cancellation promptly.
const CANCEL_CHUNK_BYTES: usize = 16 * 1024;

/// HTTP method & URL path convention used when uploading a `.tar.gz` log bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UploadMethod {
    /// `PUT <base_url>/<filename>` (compatible with LAN `fw-upload`, WebDAV, and S3 buckets).
    #[default]
    PutWithFilename,
    /// Unified S3-compatible public-PUT path: `PUT <base_url>/<device_id>/<filename>`
    /// (works identically with `telemetry.greenlight.harding.dev`, S3/R2/MinIO/Garage, WebDAV, and LAN servers).
    PutDeviceScoped,
    /// `PUT <url>` directly without appending `<filename>`.
    PutExact,
    /// `POST <url>` with `X-Greenlight-Filename: <filename>`.
    Post,
}

/// Receipt returned after a confirmed HTTP `2xx` log bundle upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadReceipt {
    pub status: u16,
    pub bytes_sent: usize,
    pub target_url: String,
}

/// Testable transport boundary for uploading compressed drive log bundles.
pub trait LogUploader: Send {
    fn upload_bundle(
        &mut self,
        base_url: &str,
        filename: &str,
        gz_bytes: &[u8],
        bearer_token: Option<&str>,
    ) -> Result<UploadReceipt, LogBundleError>;
}

/// Configuration for the production pure-Rust [`HttpLogUploader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpUploadConfig {
    pub ca_bundle_path: PathBuf,
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
    pub method: UploadMethod,
    pub url_policy: UploadUrlPolicy,
    /// Optional anonymous persistent UUIDv4 `device_id` (sent in `X-Greenlight-Device-Id` and
    /// used as the S3 path prefix `<base_url>/<device_id>/<filename>` under `PutDeviceScoped`).
    pub device_id: Option<String>,
    /// Greenlight OS version string sent in `X-Greenlight-Version`.
    pub os_version: String,
}

impl Default for HttpUploadConfig {
    fn default() -> Self {
        Self {
            ca_bundle_path: PathBuf::from(DEFAULT_CA_BUNDLE_PATH),
            connect_timeout: Duration::from_secs(DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS),
            total_timeout: Duration::from_secs(DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS),
            method: UploadMethod::PutWithFilename,
            url_policy: UploadUrlPolicy::Strict,
            device_id: None,
            os_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Production pure-Rust HTTP/HTTPS log uploader (`ureq 3` + `rustls` + `ring`).
///
/// Enforces:
/// - Strict URL validation (`https://` port 443 OR explicit RFC1918 LAN `http://<ip>:<port>/...`)
/// - IPv4-only sockets, ambient proxy disabled (`proxy(None)`), redirects disabled (`max_redirects(0)`)
/// - Explicit PEM CA root bundle loaded via `O_NOFOLLOW | O_CLOEXEC` (default `/etc/ssl/certs/ca-certificates.crt`)
/// - Bounded connect + total timeouts (`<= 35 s`) and cooperative `AtomicBool` cancellation
#[derive(Debug, Clone)]
pub struct HttpLogUploader {
    config: HttpUploadConfig,
    cancel: Option<Arc<AtomicBool>>,
}

impl Default for HttpLogUploader {
    fn default() -> Self {
        Self::new(HttpUploadConfig::default())
    }
}

impl HttpLogUploader {
    pub fn new(config: HttpUploadConfig) -> Self {
        Self {
            config,
            cancel: None,
        }
    }

    pub fn with_cancel_flag(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
    }

    fn build_agent(&self, https_only: bool) -> Result<Agent, LogBundleError> {
        let connect_timeout = self
            .config
            .connect_timeout
            .clamp(Duration::from_secs(1), Duration::from_secs(20));
        let total_timeout = self.config.total_timeout.clamp(
            Duration::from_secs(1),
            Duration::from_secs(MAX_UPLOAD_TOTAL_TIMEOUT_SECS),
        );

        let per_read = Duration::from_secs(10).min(total_timeout);
        let per_write = Duration::from_secs(5).min(total_timeout);

        let mut builder = Agent::config_builder()
            .ip_family(IpFamily::Ipv4Only)
            .proxy(None)
            .max_redirects(0)
            .https_only(https_only)
            .http_status_as_error(false)
            .timeout_connect(Some(connect_timeout))
            .timeout_global(Some(total_timeout))
            .timeout_per_read(Some(per_read))
            .timeout_per_write(Some(per_write));

        if https_only {
            let certs = load_pem_root_certs(&self.config.ca_bundle_path)?;
            // `ring` is used intentionally on ARMv7 cross-builds where cmake/aws-lc-rs are absent
            // and zero external OpenSSL/libcrypto/libcurl DT_NEEDED dependencies are required.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let tls = TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::new_with_certs(&certs))
                .unversioned_rustls_crypto_provider(provider)
                .build();
            builder = builder.tls_config(tls);
        }

        let agent_cfg = builder.build();
        let resolver = SsrfGuardedResolver {
            https_only,
            url_policy: self.config.url_policy,
        };
        Ok(Agent::with_parts(
            agent_cfg,
            DefaultConnector::default(),
            resolver,
        ))
    }
}

impl LogUploader for HttpLogUploader {
    fn upload_bundle(
        &mut self,
        base_url: &str,
        filename: &str,
        gz_bytes: &[u8],
        bearer_token: Option<&str>,
    ) -> Result<UploadReceipt, LogBundleError> {
        if self.is_cancelled() {
            return Err(LogBundleError::Cancelled);
        }
        validate_bundle_filename(filename)?;
        let parsed = validate_upload_url_with_policy(base_url, self.config.url_policy)
            .map_err(|e| LogBundleError::Upload(e.to_string()))?;
        if let Some(tok) = bearer_token {
            validate_bearer_token(tok).map_err(|e| LogBundleError::Upload(e.to_string()))?;
        }

        let target_url = match self.config.method {
            UploadMethod::PutDeviceScoped => {
                let dev_id = self.config.device_id.as_deref().ok_or_else(|| {
                    LogBundleError::Upload(
                        "PutDeviceScoped upload requires a valid device_id".to_string(),
                    )
                })?;
                build_s3_object_url(&parsed.to_url_string(), dev_id, filename)?
            }
            other => build_target_url(&parsed.to_url_string(), filename, other),
        };
        let agent = self.build_agent(parsed.is_https())?;
        let mut reader = CancelableReader::new(gz_bytes, self.cancel.clone());
        let body = SendBody::from_reader(&mut reader);
        let ver_header = sanitize_header_value(&self.config.os_version);

        let resp_res = match self.config.method {
            UploadMethod::PutWithFilename
            | UploadMethod::PutDeviceScoped
            | UploadMethod::PutExact => {
                let mut req = agent
                    .put(&target_url)
                    .header("Content-Type", "application/gzip")
                    .header("Content-Length", &gz_bytes.len().to_string())
                    .header("X-Greenlight-Filename", filename)
                    .header("X-Greenlight-Version", &ver_header);
                if let Some(ref dev_id) = self.config.device_id {
                    validate_device_id_segment(dev_id)?;
                    req = req.header("X-Greenlight-Device-Id", dev_id);
                }
                if let Some(tok) = bearer_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.send(body)
            }
            UploadMethod::Post => {
                let mut req = agent
                    .post(&target_url)
                    .header("Content-Type", "application/gzip")
                    .header("Content-Length", &gz_bytes.len().to_string())
                    .header("X-Greenlight-Filename", filename)
                    .header("X-Greenlight-Version", &ver_header);
                if let Some(ref dev_id) = self.config.device_id {
                    validate_device_id_segment(dev_id)?;
                    req = req.header("X-Greenlight-Device-Id", dev_id);
                }
                if let Some(tok) = bearer_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.send(body)
            }
        };

        if self.is_cancelled() {
            return Err(LogBundleError::Cancelled);
        }

        let resp = resp_res.map_err(|e| {
            // Never leak bearer tokens; ureq errors only describe transport/TLS failures.
            LogBundleError::Upload(format!("HTTP upload to {target_url} failed: {e}"))
        })?;

        let status = resp.status().as_u16();
        if !(200..=299).contains(&status) {
            return Err(LogBundleError::Upload(format!(
                "HTTP upload to {target_url} rejected with status {status}"
            )));
        }

        Ok(UploadReceipt {
            status,
            bytes_sent: gz_bytes.len(),
            target_url,
        })
    }
}

/// Return `true` if a DNS-resolved IPv4 address is permitted for upload under the active
/// transport scheme (`https_only`) and [`UploadUrlPolicy`], defending against DNS rebinding
/// onto loopback, link-local metadata, or the isolated CarPlay SoftAP.
pub fn is_resolved_upload_ipv4_allowed(
    ip: Ipv4Addr,
    https_only: bool,
    policy: UploadUrlPolicy,
) -> bool {
    if https_only {
        !is_ssrf_forbidden_ipv4(ip)
    } else {
        match policy {
            UploadUrlPolicy::Strict => is_rfc1918_ipv4(ip) && ip != CARPLAY_AP_IP,
            UploadUrlPolicy::AllowLoopbackForTests => {
                (is_rfc1918_ipv4(ip) && ip != CARPLAY_AP_IP) || ip == Ipv4Addr::LOCALHOST
            }
        }
    }
}

/// Custom `ureq` resolver wrapping [`DefaultResolver`] to reject SSRF/DNS-rebinding IPv4
/// addresses BEFORE any TCP socket connect attempt.
#[derive(Debug, Clone, Copy)]
struct SsrfGuardedResolver {
    https_only: bool,
    url_policy: UploadUrlPolicy,
}

impl Resolver for SsrfGuardedResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &UreqConfig,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let resolved = DefaultResolver::default().resolve(uri, config, timeout)?;
        let mut allowed = self.empty();
        for &addr in &resolved {
            if let SocketAddr::V4(v4) = addr
                && is_resolved_upload_ipv4_allowed(*v4.ip(), self.https_only, self.url_policy)
            {
                allowed.push(addr);
            }
        }
        if allowed.is_empty() {
            return Err(ureq::Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "resolved upload address blocked by SSRF guard",
            )));
        }
        Ok(allowed)
    }
}

/// Format the canonical S3-compatible bundle filename `<unix_ts>-<ver>.tar.gz`.
pub fn format_s3_bundle_filename(unix_ts: u64, os_version: &str) -> String {
    let clean_ver: String = os_version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(32)
        .collect();
    let ver = if clean_ver.is_empty() {
        "0.0.0"
    } else {
        clean_ver.as_str()
    };
    format!("{unix_ts}-{ver}.tar.gz")
}

/// Build the unified S3-compatible public-PUT URL: `<base_url>/<device_id>/<filename>`.
pub fn build_s3_object_url(
    base_url: &str,
    device_id: &str,
    filename: &str,
) -> Result<String, LogBundleError> {
    validate_device_id_segment(device_id)?;
    validate_bundle_filename(filename)?;
    let trimmed = base_url.trim_end_matches('/');
    Ok(format!("{trimmed}/{device_id}/{filename}"))
}

fn validate_device_id_segment(device_id: &str) -> Result<(), LogBundleError> {
    if device_id.is_empty()
        || device_id.len() > 64
        || !device_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(LogBundleError::Upload(format!(
            "invalid upload device_id segment {device_id:?}"
        )));
    }
    Ok(())
}

fn sanitize_header_value(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| (0x21..=0x7e).contains(&(*c as u32)))
        .take(64)
        .collect();
    if clean.is_empty() {
        "unknown".to_string()
    } else {
        clean
    }
}

/// Build the concrete target URL for single-segment upload methods (`PutWithFilename`, `PutExact`,
/// `Post`). Callers using [`UploadMethod::PutDeviceScoped`] should call [`build_s3_object_url`]
/// directly so the `<device_id>` path prefix is included.
pub fn build_target_url(base_url: &str, filename: &str, method: UploadMethod) -> String {
    match method {
        UploadMethod::PutWithFilename | UploadMethod::PutDeviceScoped => {
            let trimmed = base_url.trim_end_matches('/');
            format!("{trimmed}/{filename}")
        }
        UploadMethod::PutExact | UploadMethod::Post => base_url.to_string(),
    }
}

/// Load PEM X.509 root certificates from a regular non-symlink file (`O_NOFOLLOW | O_CLOEXEC`).
pub fn load_pem_root_certs(path: &Path) -> Result<Vec<Certificate<'static>>, LogBundleError> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| LogBundleError::Upload(format!("open CA bundle {}: {e}", path.display())))?;
    let meta = f
        .metadata()
        .map_err(|e| LogBundleError::Upload(format!("stat CA bundle {}: {e}", path.display())))?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(LogBundleError::Upload(format!(
            "CA bundle {} must be a non-empty regular file",
            path.display()
        )));
    }
    let mut pem = Vec::new();
    f.take(MAX_CA_BUNDLE_BYTES.saturating_add(1))
        .read_to_end(&mut pem)
        .map_err(|e| LogBundleError::Upload(format!("read CA bundle {}: {e}", path.display())))?;
    if pem.len() as u64 > MAX_CA_BUNDLE_BYTES {
        return Err(LogBundleError::Upload(format!(
            "CA bundle {} exceeds {} byte limit",
            path.display(),
            MAX_CA_BUNDLE_BYTES
        )));
    }

    let mut certs = Vec::new();
    for item in parse_pem(&pem) {
        if let Ok(PemItem::Certificate(cert)) = item {
            certs.push(cert);
        }
    }
    if certs.is_empty() {
        return Err(LogBundleError::Upload(format!(
            "CA bundle {} contained zero valid PEM certificates",
            path.display()
        )));
    }
    Ok(certs)
}

/// Reader wrapper that yields at most `16 KiB` per `read()` call and checks the cooperative
/// cancellation flag before each chunk so in-flight uploads abort cleanly on ACC-ON / Reverse.
struct CancelableReader<'a> {
    data: &'a [u8],
    offset: usize,
    cancel: Option<Arc<AtomicBool>>,
}

impl<'a> CancelableReader<'a> {
    fn new(data: &'a [u8], cancel: Option<Arc<AtomicBool>>) -> Self {
        Self {
            data,
            offset: 0,
            cancel,
        }
    }
}

impl Read for CancelableReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "upload cancelled",
            ));
        }
        if self.offset >= self.data.len() {
            return Ok(0);
        }
        let avail = self.data.len() - self.offset;
        let n = buf.len().min(avail).min(CANCEL_CHUNK_BYTES);
        buf[..n].copy_from_slice(&self.data[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}

/// Deterministic mock [`LogUploader`] for offline unit and integration tests.
#[derive(Debug, Default)]
pub struct MockLogUploader {
    pub uploads: Vec<(String, String, Vec<u8>, Option<String>)>,
    pub fail_next: Option<String>,
    pub fail_all: Option<String>,
}

impl LogUploader for MockLogUploader {
    fn upload_bundle(
        &mut self,
        base_url: &str,
        filename: &str,
        gz_bytes: &[u8],
        bearer_token: Option<&str>,
    ) -> Result<UploadReceipt, LogBundleError> {
        if let Some(msg) = self.fail_next.take() {
            return Err(LogBundleError::Upload(msg));
        }
        if let Some(ref msg) = self.fail_all {
            return Err(LogBundleError::Upload(msg.clone()));
        }
        let target_url = build_target_url(base_url, filename, UploadMethod::PutWithFilename);
        self.uploads.push((
            target_url.clone(),
            filename.to_string(),
            gz_bytes.to_vec(),
            bearer_token.map(str::to_string),
        ));
        Ok(UploadReceipt {
            status: 200,
            bytes_sent: gz_bytes.len(),
            target_url,
        })
    }
}

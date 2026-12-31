// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded HTTP/1.x request parsing (`httparse`), `http::StatusCode` response framing, gzip HTML
//! delivery, and cancelable streaming uploads/downloads for the parked Kodo Companion server.

use crate::config::{
    DEFAULT_TELEMETRY_UPLOAD_URL, DevSyncConfig, UploadUrlPolicy, validate_upload_url,
    validate_upload_url_with_policy,
};
use crate::crypto::{zeroize_bytes, zeroize_string};
use flate2::Compression;
use flate2::write::GzEncoder;
use http::StatusCode;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Hard cap on incoming buffered HTTP request bytes (320 KiB: fits up to three 64 KiB base64
/// 802.1X certificate uploads plus JSON envelope while staying tiny in RAM).
const MAX_HTTP_REQUEST_BYTES: usize = 320 * 1024;

/// Hard pre-parse cap on incoming HTTP request header bytes (16 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// Maximum number of HTTP request headers parsed per connection.
const MAX_HTTP_HEADERS: usize = 64;

/// Short read slice so workers observe `cancel` / `saved` within <= 50 ms.
const READ_SLICE_TIMEOUT: Duration = Duration::from_millis(50);

/// Streaming upload read buffer size (64 KiB) to match eMMC write chunking with tiny RAM footprint.
const UPLOAD_STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Bounded RFC 7230 section 6.6 half-close drain caps so early error responses reach Safari
/// without TCP RST while never hanging shutdown.
const GRACEFUL_CLOSE_DEADLINE: Duration = Duration::from_millis(200);
const GRACEFUL_CLOSE_SLICE: Duration = Duration::from_millis(25);
const GRACEFUL_CLOSE_MAX_DRAIN_BYTES: usize = 64 * 1024;

/// Chunked write slice & overall deadline for up to 2 MiB binary log downloads over SoftAP Wi-Fi.
const DOWNLOAD_WRITE_SLICE: Duration = Duration::from_millis(100);
const DOWNLOAD_WRITE_DEADLINE: Duration = Duration::from_secs(10);
const DOWNLOAD_CHUNK_BYTES: usize = 16 * 1024;

const DEFAULT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// Build the strict Companion HTML Content-Security-Policy, pinning `connect-src` strictly to
/// `'self'`, the default Greenlight telemetry origin, and (when configured) the single validated
/// custom upload endpoint origin.
pub(super) fn build_companion_csp(cfg: &DevSyncConfig, policy: UploadUrlPolicy) -> String {
    let default_origin = validate_upload_url(DEFAULT_TELEMETRY_UPLOAD_URL)
        .map(|u| u.origin_string())
        .unwrap_or_else(|_| "https://telemetry.greenlight.harding.dev".to_string());
    let custom_origin = cfg
        .upload_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|raw| validate_upload_url_with_policy(raw, policy).ok())
        .map(|u| u.origin_string())
        .filter(|o| o != &default_origin);

    match custom_origin {
        Some(extra) => format!(
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self' {default_origin} {extra}; img-src 'self' data:"
        ),
        None => format!(
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self' {default_origin}; img-src 'self' data:"
        ),
    }
}

pub(super) enum ReadReqError {
    Cancelled,
    StorageFull,
    HttpStatus(u16),
}

pub(super) struct HttpRequestHead {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: BTreeMap<String, String>,
    pub(super) content_len: u64,
    pub(super) buffered_body: Vec<u8>,
}

impl Drop for HttpRequestHead {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.buffered_body);
    }
}

pub(super) struct HttpRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: BTreeMap<String, String>,
    pub(super) body: Vec<u8>,
}

impl Drop for HttpRequest {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.body);
    }
}

type ParsedHttpHead = (String, String, BTreeMap<String, String>, u64);

pub(super) fn read_http_head(
    stream: &mut TcpStream,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<HttpRequestHead, ReadReqError> {
    let _ = stream.set_read_timeout(Some(READ_SLICE_TIMEOUT));
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = Zeroizing::new([0u8; 1024]);

    loop {
        if !buf.is_empty() {
            match try_parse_http_head(&buf) {
                Ok(Some((header_len, (method, path, headers, content_len)))) => {
                    let buffered_body = buf[header_len..].to_vec();
                    zeroize_bytes(&mut buf);
                    return Ok(HttpRequestHead {
                        method,
                        path,
                        headers,
                        content_len,
                        buffered_body,
                    });
                }
                Ok(None) => {
                    if buf.len() >= MAX_HTTP_HEADER_BYTES {
                        zeroize_bytes(&mut buf);
                        return Err(ReadReqError::HttpStatus(431));
                    }
                }
                Err(err) => {
                    zeroize_bytes(&mut buf);
                    return Err(err);
                }
            }
        }
        let want = (MAX_HTTP_HEADER_BYTES - buf.len()).min(chunk.len());
        let n = read_chunk_bounded(stream, &mut chunk[..want], cancel, saved, deadline)
            .inspect_err(|_| zeroize_bytes(&mut buf))?;
        if n == 0 {
            zeroize_bytes(&mut buf);
            return Err(ReadReqError::HttpStatus(400));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn try_parse_http_head(buf: &[u8]) -> Result<Option<(usize, ParsedHttpHead)>, ReadReqError> {
    let mut raw_headers = [httparse::EMPTY_HEADER; MAX_HTTP_HEADERS];
    let mut req = httparse::Request::new(&mut raw_headers);
    let header_len = match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => n,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(httparse::Error::TooManyHeaders) => return Err(ReadReqError::HttpStatus(431)),
        Err(_) => return Err(ReadReqError::HttpStatus(400)),
    };
    if header_len > MAX_HTTP_HEADER_BYTES {
        return Err(ReadReqError::HttpStatus(431));
    }

    let method = req.method.ok_or(ReadReqError::HttpStatus(400))?;
    let target = req.path.ok_or(ReadReqError::HttpStatus(400))?;
    let version = req.version.ok_or(ReadReqError::HttpStatus(400))?;
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !target.starts_with('/')
        || target.bytes().any(|b| !(0x21..=0x7e).contains(&b))
        || !matches!(version, 0 | 1)
    {
        return Err(ReadReqError::HttpStatus(400));
    }
    let path = target
        .split_once('?')
        .map_or(target, |(p, _)| p)
        .to_string();

    let (headers, content_len) = extract_validated_headers(req.headers)?;
    Ok(Some((
        header_len,
        (method.to_string(), path, headers, content_len),
    )))
}

fn extract_validated_headers(
    raw_headers: &[httparse::Header<'_>],
) -> Result<(BTreeMap<String, String>, u64), ReadReqError> {
    let mut headers = BTreeMap::new();
    let mut content_len: Option<u64> = None;
    for h in raw_headers {
        let key = h.name.to_ascii_lowercase();
        if key.is_empty() {
            return Err(ReadReqError::HttpStatus(400));
        }
        let val = std::str::from_utf8(h.value)
            .map_err(|_| ReadReqError::HttpStatus(400))?
            .trim()
            .to_string();
        if key == "transfer-encoding" {
            return Err(ReadReqError::HttpStatus(501));
        }
        if matches!(
            key.as_str(),
            "host" | "origin" | "sec-fetch-site" | "content-type"
        ) && headers.contains_key(&key)
        {
            return Err(ReadReqError::HttpStatus(400));
        }
        if key == "content-length" {
            if content_len.is_some() || val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ReadReqError::HttpStatus(400));
            }
            let parsed = val
                .parse::<u64>()
                .map_err(|_| ReadReqError::HttpStatus(400))?;
            content_len = Some(parsed);
        }
        headers.insert(key, val);
    }
    Ok((headers, content_len.unwrap_or(0)))
}

pub(super) fn read_buffered_body(
    stream: &mut TcpStream,
    mut head: HttpRequestHead,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<HttpRequest, ReadReqError> {
    let content_len =
        usize::try_from(head.content_len).map_err(|_| ReadReqError::HttpStatus(413))?;
    if content_len > MAX_HTTP_REQUEST_BYTES {
        return Err(ReadReqError::HttpStatus(413));
    }
    let mut body = std::mem::take(&mut head.buffered_body);
    if body.len() > MAX_HTTP_REQUEST_BYTES {
        zeroize_bytes(&mut body);
        return Err(ReadReqError::HttpStatus(413));
    }
    let mut chunk = Zeroizing::new([0u8; 1024]);
    while body.len() < content_len {
        let want = (content_len - body.len()).min(chunk.len());
        let n = read_chunk_bounded(stream, &mut chunk[..want], cancel, saved, deadline)
            .inspect_err(|_| zeroize_bytes(&mut body))?;
        if n == 0 {
            zeroize_bytes(&mut body);
            return Err(ReadReqError::HttpStatus(400));
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > MAX_HTTP_REQUEST_BYTES {
            zeroize_bytes(&mut body);
            return Err(ReadReqError::HttpStatus(413));
        }
    }
    body.truncate(content_len);
    Ok(HttpRequest {
        method: std::mem::take(&mut head.method),
        path: std::mem::take(&mut head.path),
        headers: std::mem::take(&mut head.headers),
        body,
    })
}

pub(super) fn stream_body_to_writer<W: Write>(
    stream: &mut TcpStream,
    head: &HttpRequestHead,
    writer: &mut W,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<(), ReadReqError> {
    let _ = stream.set_read_timeout(Some(READ_SLICE_TIMEOUT));
    let mut remaining = head.content_len;
    if !head.buffered_body.is_empty() && remaining > 0 {
        let take = (head.buffered_body.len() as u64).min(remaining) as usize;
        writer
            .write_all(&head.buffered_body[..take])
            .map_err(map_upload_write_err)?;
        remaining -= take as u64;
    }
    let mut chunk = vec![0u8; UPLOAD_STREAM_CHUNK_BYTES];
    while remaining > 0 {
        let want = (chunk.len() as u64).min(remaining) as usize;
        let n = read_chunk_bounded(stream, &mut chunk[..want], cancel, saved, deadline)?;
        if n == 0 {
            return Err(ReadReqError::HttpStatus(400));
        }
        writer
            .write_all(&chunk[..n])
            .map_err(map_upload_write_err)?;
        remaining -= n as u64;
    }
    writer.flush().map_err(map_upload_write_err)?;
    Ok(())
}

fn map_upload_write_err(err: io::Error) -> ReadReqError {
    if err.raw_os_error() == Some(libc::ENOSPC) {
        ReadReqError::StorageFull
    } else {
        ReadReqError::HttpStatus(500)
    }
}

/// RFC 7230 section 6.6 bounded half-close: send TCP FIN and briefly drain unread upload bytes
/// so Safari receives early 4xx/5xx JSON responses instead of a TCP RST, while always exiting
/// promptly on cancellation.
pub(super) fn graceful_close_client(stream: &mut TcpStream, cancel: &AtomicBool) {
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(GRACEFUL_CLOSE_SLICE));
    let deadline = Instant::now() + GRACEFUL_CLOSE_DEADLINE;
    let mut sink = [0u8; 4096];
    let mut drained = 0usize;
    while drained < GRACEFUL_CLOSE_MAX_DRAIN_BYTES
        && Instant::now() < deadline
        && !cancel.load(Ordering::Acquire)
    {
        match stream.read(&mut sink) {
            Ok(0) => break,
            Ok(n) => drained = drained.saturating_add(n),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
}

fn read_chunk_bounded(
    stream: &mut TcpStream,
    chunk: &mut [u8],
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<usize, ReadReqError> {
    loop {
        if cancel.load(Ordering::Acquire) || saved.load(Ordering::Acquire) {
            return Err(ReadReqError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ReadReqError::HttpStatus(408));
        }
        match stream.read(chunk) {
            Ok(n) => return Ok(n),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return Err(ReadReqError::HttpStatus(400)),
        }
    }
}

pub(super) fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let reason = status_reason(status);
    let mut resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: {DEFAULT_CSP}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let res = stream
        .write_all(resp.as_bytes())
        .and_then(|()| stream.flush());
    zeroize_string(&mut resp);
    res
}

pub(super) fn write_companion_html_response(
    stream: &mut TcpStream,
    html: &str,
    csp: &str,
    use_gzip: bool,
    cancel: &AtomicBool,
    saved: &AtomicBool,
) -> io::Result<()> {
    let (body_bytes, encoding_hdr) = if use_gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        if enc.write_all(html.as_bytes()).is_ok()
            && let Ok(gz) = enc.finish()
        {
            (gz, "Content-Encoding: gzip\r\nVary: Accept-Encoding\r\n")
        } else {
            (html.as_bytes().to_vec(), "")
        }
    } else {
        (html.as_bytes().to_vec(), "")
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         {encoding_hdr}\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: {csp}\r\n\
         Connection: close\r\n\r\n",
        body_bytes.len()
    );
    let _ = stream.set_write_timeout(Some(DOWNLOAD_WRITE_SLICE));
    let deadline = Instant::now() + DOWNLOAD_WRITE_DEADLINE;
    write_all_cancelable(stream, head.as_bytes(), cancel, saved, deadline)?;
    write_all_cancelable(stream, &body_bytes, cancel, saved, deadline)?;
    stream.flush()
}

pub(super) fn write_binary_download_response(
    stream: &mut TcpStream,
    content_type: &str,
    filename: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
    saved: &AtomicBool,
) -> io::Result<()> {
    let safe_name: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let disp_name = if safe_name.is_empty() {
        "greenlight-logs.tar.gz"
    } else {
        safe_name.as_str()
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {content_type}\r\n\
         Content-Disposition: attachment; filename=\"{disp_name}\"\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.set_write_timeout(Some(DOWNLOAD_WRITE_SLICE));
    let deadline = Instant::now() + DOWNLOAD_WRITE_DEADLINE;
    write_all_cancelable(stream, head.as_bytes(), cancel, saved, deadline)?;
    write_all_cancelable(stream, bytes, cancel, saved, deadline)?;
    stream.flush()
}

fn write_all_cancelable(
    stream: &mut TcpStream,
    mut data: &[u8],
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> io::Result<()> {
    while !data.is_empty() {
        if cancel.load(Ordering::Acquire) || saved.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "download cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "download write deadline exceeded",
            ));
        }
        let chunk_len = data.len().min(DOWNLOAD_CHUNK_BYTES);
        match stream.write(&data[..chunk_len]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "socket closed during download",
                ));
            }
            Ok(n) => {
                data = &data[n..];
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn accepts_gzip(headers: &BTreeMap<String, String>) -> bool {
    headers.get("accept-encoding").is_some_and(|v| {
        v.split(',').any(|tok| {
            tok.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("gzip")
        })
    })
}

fn status_reason(status: u16) -> &'static str {
    StatusCode::from_u16(status)
        .ok()
        .and_then(|c| c.canonical_reason())
        .unwrap_or("Error")
}

pub(super) fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"validation error\"".to_string())
}

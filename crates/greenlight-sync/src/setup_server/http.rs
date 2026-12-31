// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded body reading, gzip HTML delivery, and cancelable binary downloads backed by `tiny_http`
//! for the parked Kodo Companion micro-HTTP server.

use crate::crypto::zeroize_bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tiny_http::{Header, Request, Response, StatusCode};

/// Hard cap on incoming buffered HTTP request bytes (320 KiB: fits up to three 64 KiB base64
/// 802.1X certificate uploads plus JSON envelope while staying tiny in RAM).
const MAX_HTTP_REQUEST_BYTES: usize = 320 * 1024;

/// Hard cap on incoming HTTP request header bytes (16 KiB).
pub(super) const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// Streaming upload read buffer size (64 KiB) to match eMMC write chunking with tiny RAM footprint.
const UPLOAD_STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Overall deadline and chunk size for up to 2 MiB binary log downloads over SoftAP Wi-Fi.
const DOWNLOAD_WRITE_DEADLINE: Duration = Duration::from_secs(10);
const DOWNLOAD_CHUNK_BYTES: usize = 16 * 1024;

const DEFAULT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";
const COMPANION_HTML_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:";

pub(super) enum ReadReqError {
    Cancelled,
    StorageFull,
    HttpStatus(u16),
}

pub(super) struct ZeroizedBody(pub(super) Vec<u8>);

impl Drop for ZeroizedBody {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

pub(super) fn read_buffered_body(
    req: &mut Request,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<ZeroizedBody, ReadReqError> {
    let expected = req.body_length().unwrap_or(0);
    if expected > MAX_HTTP_REQUEST_BYTES {
        return Err(ReadReqError::HttpStatus(413));
    }
    if expected == 0 {
        return Ok(ZeroizedBody(Vec::new()));
    }
    let mut body = Vec::with_capacity(expected);
    let mut chunk = [0u8; 8192];
    let reader = req.as_reader();
    while body.len() < expected {
        check_cancel_and_deadline(cancel, saved, deadline).inspect_err(|_| {
            zeroize_bytes(&mut body);
            zeroize_bytes(&mut chunk);
        })?;
        let want = (expected - body.len()).min(chunk.len());
        match reader.read(&mut chunk[..want]) {
            Ok(0) => {
                zeroize_bytes(&mut body);
                zeroize_bytes(&mut chunk);
                return Err(ReadReqError::HttpStatus(400));
            }
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                if body.len() > MAX_HTTP_REQUEST_BYTES {
                    zeroize_bytes(&mut body);
                    zeroize_bytes(&mut chunk);
                    return Err(ReadReqError::HttpStatus(413));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                zeroize_bytes(&mut body);
                zeroize_bytes(&mut chunk);
                return Err(ReadReqError::HttpStatus(400));
            }
        }
    }
    zeroize_bytes(&mut chunk);
    Ok(ZeroizedBody(body))
}

pub(super) fn stream_body_to_writer<W: Write>(
    req: &mut Request,
    expected_len: u64,
    writer: &mut W,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<(), ReadReqError> {
    // Calling `req.as_reader()` sends `HTTP/1.1 100 Continue` natively when the client sent
    // `Expect: 100-continue`, strictly after upfront validation and free-space checks pass.
    let reader = req.as_reader();
    let mut remaining = expected_len;
    let mut chunk = vec![0u8; UPLOAD_STREAM_CHUNK_BYTES];
    while remaining > 0 {
        check_cancel_and_deadline(cancel, saved, deadline)?;
        let want = (chunk.len() as u64).min(remaining) as usize;
        match reader.read(&mut chunk[..want]) {
            Ok(0) => return Err(ReadReqError::HttpStatus(400)),
            Ok(n) => {
                writer
                    .write_all(&chunk[..n])
                    .map_err(map_upload_write_err)?;
                remaining -= n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ReadReqError::HttpStatus(400)),
        }
    }
    writer.flush().map_err(map_upload_write_err)?;
    Ok(())
}

fn check_cancel_and_deadline(
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<(), ReadReqError> {
    if cancel.load(Ordering::Acquire) || saved.load(Ordering::Acquire) {
        return Err(ReadReqError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ReadReqError::HttpStatus(408));
    }
    Ok(())
}

fn map_upload_write_err(err: io::Error) -> ReadReqError {
    if err.raw_os_error() == Some(libc::ENOSPC) {
        ReadReqError::StorageFull
    } else {
        ReadReqError::HttpStatus(500)
    }
}

pub(super) fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

pub(super) fn header_count(headers: &[Header], name: &str) -> usize {
    headers
        .iter()
        .filter(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .count()
}

pub(super) fn header_bytes_total(req: &Request) -> usize {
    req.url().len()
        + req
            .headers()
            .iter()
            .map(|h| h.field.as_str().len() + h.value.as_str().len() + 4)
            .sum::<usize>()
}

pub(super) fn accepts_gzip(headers: &[Header]) -> bool {
    headers
        .iter()
        .filter(|h| h.field.equiv("Accept-Encoding"))
        .any(|h| {
            h.value.as_str().split(',').any(|tok| {
                tok.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("gzip")
            })
        })
}

fn make_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes())
        .expect("static ASCII companion HTTP header is always valid")
}

pub(super) fn respond_text(req: Request, status: u16, content_type: &str, body: &str) {
    let resp = Response::from_data(body.as_bytes().to_vec())
        .with_status_code(StatusCode(status))
        .with_header(make_header("Content-Type", content_type))
        .with_header(make_header("Cache-Control", "no-store"))
        .with_header(make_header("X-Content-Type-Options", "nosniff"))
        .with_header(make_header("Content-Security-Policy", DEFAULT_CSP))
        .with_chunked_threshold(usize::MAX);
    let _ = req.respond(resp);
}

pub(super) fn respond_companion_html(req: Request, html: &str, use_gzip: bool) {
    let (body_bytes, gzipped) = if use_gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        if enc.write_all(html.as_bytes()).is_ok()
            && let Ok(gz) = enc.finish()
        {
            (gz, true)
        } else {
            (html.as_bytes().to_vec(), false)
        }
    } else {
        (html.as_bytes().to_vec(), false)
    };
    let mut resp = Response::from_data(body_bytes)
        .with_status_code(StatusCode(200))
        .with_header(make_header("Content-Type", "text/html; charset=utf-8"))
        .with_header(make_header("Cache-Control", "no-store"))
        .with_header(make_header("X-Content-Type-Options", "nosniff"))
        .with_header(make_header("Content-Security-Policy", COMPANION_HTML_CSP))
        .with_chunked_threshold(usize::MAX);
    if gzipped {
        resp.add_header(make_header("Content-Encoding", "gzip"));
        resp.add_header(make_header("Vary", "Accept-Encoding"));
    }
    let _ = req.respond(resp);
}

struct CancelableBytesReader {
    bytes: Vec<u8>,
    pos: usize,
    cancel: Arc<AtomicBool>,
    saved: Arc<AtomicBool>,
    deadline: Instant,
}

impl Read for CancelableBytesReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.bytes.len() {
            return Ok(0);
        }
        if self.cancel.load(Ordering::Acquire) || self.saved.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "download cancelled",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "download write deadline exceeded",
            ));
        }
        let n = (self.bytes.len() - self.pos)
            .min(DOWNLOAD_CHUNK_BYTES)
            .min(buf.len());
        buf[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

pub(super) fn respond_binary_download(
    req: Request,
    content_type: &str,
    filename: &str,
    bytes: Vec<u8>,
    cancel: Arc<AtomicBool>,
    saved: Arc<AtomicBool>,
) {
    let safe_name: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let disp_name = if safe_name.is_empty() {
        "greenlight-logs.tar.gz"
    } else {
        safe_name.as_str()
    };
    let len = bytes.len();
    let reader = CancelableBytesReader {
        bytes,
        pos: 0,
        cancel,
        saved,
        deadline: Instant::now() + DOWNLOAD_WRITE_DEADLINE,
    };
    let headers = vec![
        make_header("Content-Type", content_type),
        make_header(
            "Content-Disposition",
            &format!("attachment; filename=\"{disp_name}\""),
        ),
        make_header("Cache-Control", "no-store"),
        make_header("X-Content-Type-Options", "nosniff"),
    ];
    let resp = Response::new(StatusCode(200), headers, reader, Some(len), None)
        .with_chunked_threshold(usize::MAX);
    let _ = req.respond(resp);
}

pub(super) fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"validation error\"".to_string())
}

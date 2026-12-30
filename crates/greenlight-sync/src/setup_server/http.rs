// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal bounded HTTP/1.1 framing, gzip HTML delivery, and cancelable binary downloads for the
//! parked Kodo Companion micro-HTTP server.

use crate::crypto::zeroize_bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Hard cap on incoming HTTP request bytes (320 KiB: fits up to three 64 KiB base64
/// 802.1X certificate uploads plus JSON envelope while staying tiny in RAM).
const MAX_HTTP_REQUEST_BYTES: usize = 320 * 1024;

/// Hard cap on incoming HTTP request header bytes (16 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// Short read slice so workers observe `cancel` / `saved` within <= 50 ms.
const READ_SLICE_TIMEOUT: Duration = Duration::from_millis(50);

/// Chunked write slice & overall deadline for up to 2 MiB binary log downloads over SoftAP Wi-Fi.
const DOWNLOAD_WRITE_SLICE: Duration = Duration::from_millis(100);
const DOWNLOAD_WRITE_DEADLINE: Duration = Duration::from_secs(10);
const DOWNLOAD_CHUNK_BYTES: usize = 16 * 1024;

pub(super) enum ReadReqError {
    Cancelled,
    HttpStatus(u16),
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

pub(super) fn read_http_request(
    stream: &mut TcpStream,
    cancel: &AtomicBool,
    saved: &AtomicBool,
    deadline: Instant,
) -> Result<HttpRequest, ReadReqError> {
    let _ = stream.set_read_timeout(Some(READ_SLICE_TIMEOUT));
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];

    let mut scan_from = 0usize;
    let header_end = loop {
        if let Some(rel) = buf[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
            let end = scan_from + rel;
            if end + 4 > MAX_HTTP_HEADER_BYTES {
                zeroize_bytes(&mut buf);
                return Err(ReadReqError::HttpStatus(431));
            }
            break end;
        }
        scan_from = buf.len().saturating_sub(3);
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            zeroize_bytes(&mut buf);
            return Err(ReadReqError::HttpStatus(431));
        }
        let n = read_chunk_bounded(stream, &mut chunk, cancel, saved, deadline)
            .inspect_err(|_| zeroize_bytes(&mut buf))?;
        if n == 0 {
            zeroize_bytes(&mut buf);
            return Err(ReadReqError::HttpStatus(400));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let (method, path, headers, content_len) =
        parse_http_head(&buf[..header_end]).inspect_err(|_| zeroize_bytes(&mut buf))?;

    let body_start = header_end + 4;
    if body_start.saturating_add(content_len) > MAX_HTTP_REQUEST_BYTES {
        zeroize_bytes(&mut buf);
        return Err(ReadReqError::HttpStatus(413));
    }
    while buf.len() < body_start + content_len {
        let n = read_chunk_bounded(stream, &mut chunk, cancel, saved, deadline)
            .inspect_err(|_| zeroize_bytes(&mut buf))?;
        if n == 0 {
            zeroize_bytes(&mut buf);
            return Err(ReadReqError::HttpStatus(400));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_HTTP_REQUEST_BYTES {
            zeroize_bytes(&mut buf);
            return Err(ReadReqError::HttpStatus(413));
        }
    }

    let body = buf[body_start..body_start + content_len].to_vec();
    zeroize_bytes(&mut buf);
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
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

type ParsedHttpHead = (String, String, BTreeMap<String, String>, usize);

fn parse_http_head(head_bytes: &[u8]) -> Result<ParsedHttpHead, ReadReqError> {
    let head_str = std::str::from_utf8(head_bytes).map_err(|_| ReadReqError::HttpStatus(400))?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().ok_or(ReadReqError::HttpStatus(400))?;

    // Strict HTTP/1.x request line: exactly 3 single-space-delimited tokens.
    let mut req_parts = req_line.split(' ');
    let method = req_parts.next().ok_or(ReadReqError::HttpStatus(400))?;
    let target = req_parts.next().ok_or(ReadReqError::HttpStatus(400))?;
    let version = req_parts.next().ok_or(ReadReqError::HttpStatus(400))?;
    if req_parts.next().is_some()
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !target.starts_with('/')
        || target.bytes().any(|b| !(0x21..=0x7e).contains(&b))
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
    {
        return Err(ReadReqError::HttpStatus(400));
    }

    let path = target
        .split_once('?')
        .map_or(target, |(p, _)| p)
        .to_string();

    let mut headers = BTreeMap::new();
    let mut content_len: Option<usize> = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            return Err(ReadReqError::HttpStatus(400));
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_string();
        if key.is_empty() {
            return Err(ReadReqError::HttpStatus(400));
        }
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
                .parse::<usize>()
                .map_err(|_| ReadReqError::HttpStatus(400))?;
            content_len = Some(parsed);
        }
        headers.insert(key, val);
    }

    Ok((method.to_string(), path, headers, content_len.unwrap_or(0)))
}

pub(super) fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let reason = status_reason(status);
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

pub(super) fn write_companion_html_response(
    stream: &mut TcpStream,
    html: &str,
    use_gzip: bool,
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
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:\r\n\
         Connection: close\r\n\r\n",
        body_bytes.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body_bytes)?;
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
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

pub(super) fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"validation error\"".to_string())
}

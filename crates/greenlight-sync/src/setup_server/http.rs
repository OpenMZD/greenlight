// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal bounded HTTP/1.1 framing, form URL-decoding, HTML escaping, and mobile Safari
//! page templates for the parked setup micro-HTTP server.

use crate::config::DevSyncConfig;
use crate::crypto::zeroize_bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Hard cap on incoming HTTP request bytes (320 KiB: fits up to three 64 KiB base64/multipart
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
    pub(super) query: String,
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

    let (method, path, query, headers, content_len) =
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
        query,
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

type ParsedHttpHead = (String, String, String, BTreeMap<String, String>, usize);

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

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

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

    Ok((
        method.to_string(),
        path,
        query,
        headers,
        content_len.unwrap_or(0),
    ))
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

pub(super) fn write_redirect_with_cookie(
    stream: &mut TcpStream,
    location: &str,
    cookie_value: &str,
) -> io::Result<()> {
    let resp = format!(
        "HTTP/1.1 302 Found\r\n\
         Location: {location}\r\n\
         Set-Cookie: gl_session={cookie_value}; HttpOnly; SameSite=Strict; Path=/\r\n\
         Content-Length: 0\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n"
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

pub(super) fn extract_cookie<'a>(
    headers: &'a BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    let raw = headers.get("cookie")?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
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
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

pub(super) fn parse_form_urlencoded(input: &str) -> Result<BTreeMap<String, String>, ()> {
    let mut map = BTreeMap::new();
    for pair in input.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let dk = percent_decode(k)?;
        let dv = percent_decode(v)?;
        map.insert(dk, dv);
    }
    Ok(map)
}

fn percent_decode(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(());
                }
                let hi = hex_val(bytes[i + 1]).ok_or(())?;
                let lo = hex_val(bytes[i + 2]).ok_or(())?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"validation error\"".to_string())
}

pub(super) fn render_setup_html(
    initial: &DevSyncConfig,
    token: &str,
    require_pin: bool,
    error_msg: Option<&str>,
) -> String {
    let ssid = html_escape(initial.wifi_ssid.as_deref().unwrap_or(""));
    let url = html_escape(initial.upload_url.as_deref().unwrap_or(""));
    let auth_keys = html_escape(&initial.ssh_authorized_keys.join("\n"));
    let ca_keys = html_escape(&initial.ssh_trusted_user_ca_keys.join("\n"));
    let dev_checked = if initial.developer_mode_enabled {
        " checked"
    } else {
        ""
    };
    let auto_checked = if initial.auto_upload_on_park {
        " checked"
    } else {
        ""
    };
    let err_banner = match error_msg {
        Some(msg) => format!("<div class=\"err\">{}</div>", html_escape(msg)),
        None => String::new(),
    };
    let pin_field = if require_pin {
        "<label>Setup PIN<input name=\"pin\" inputmode=\"numeric\" autocomplete=\"off\" required></label>"
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Greenlight Developer Setup</title>\
         <style>body{{background:#0d0e11;color:#f3f4f6;font-family:-apple-system,sans-serif;margin:0;padding:20px}}\
         main{{max-width:520px;margin:0 auto}}h1{{font-size:22px;margin:0 0 12px}}\
         label{{display:block;margin:12px 0;font-size:14px;color:#d1d5db}}\
         input[type=text],input[type=password],input[type=url],textarea{{width:100%;box-sizing:border-box;margin-top:6px;\
         padding:10px;border-radius:8px;border:1px solid #374151;background:#181a20;color:#fff;font-size:15px}}\
         textarea{{min-height:84px;font-family:ui-monospace,monospace;font-size:12px}}\
         .row{{display:flex;align-items:center;gap:10px;margin:10px 0}}\
         button{{width:100%;margin-top:16px;padding:13px;border:0;border-radius:10px;background:#22c55e;color:#052e16;\
         font-weight:700;font-size:16px}}.err{{background:#7f1d1d;color:#fecaca;padding:10px;border-radius:8px;margin-bottom:12px}}</style>\
         </head><body><main><h1>Greenlight Developer Setup</h1>{err_banner}\
         <form method=\"POST\" action=\"/save\">\
         <input type=\"hidden\" name=\"token\" value=\"{token}\">{pin_field}\
         <label class=\"row\"><input type=\"checkbox\" name=\"developer_mode_enabled\" value=\"1\"{dev_checked}> Enable Developer Mode</label>\
         <label class=\"row\"><input type=\"checkbox\" name=\"auto_upload_on_park\" value=\"1\"{auto_checked}> Auto-Upload Drive Logs When Parked</label>\
         <label>Home Wi-Fi SSID<input type=\"text\" name=\"wifi_ssid\" value=\"{ssid}\" autocomplete=\"off\"></label>\
         <label>Wi-Fi Passphrase (WPA2)<input type=\"password\" name=\"wifi_psk\" placeholder=\"Leave blank to keep existing\" autocomplete=\"off\"></label>\
         <label>Log Upload URL (HTTPS or LAN HTTP)<input type=\"url\" name=\"upload_url\" value=\"{url}\" placeholder=\"https://logs.example.com/upload\"></label>\
         <label>Optional Bearer Token<input type=\"password\" name=\"upload_bearer_token\" placeholder=\"Optional\" autocomplete=\"off\"></label>\
         <label>SSH Authorized Keys (optional, one per line; or approve on-screen via SSH Authorize)<textarea name=\"ssh_authorized_keys\">{auth_keys}</textarea></label>\
         <label>OpenSSH Trusted User CA Keys (optional, one per line; or trust CA on-screen)<textarea name=\"ssh_trusted_user_ca_keys\">{ca_keys}</textarea></label>\
         <button type=\"submit\">Save to Car</button></form></main></body></html>"
    )
}

pub(super) fn render_saved_html() -> String {
    "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
     <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
     <title>Saved</title>\
     <style>body{background:#0d0e11;color:#f3f4f6;font-family:-apple-system,sans-serif;padding:32px;text-align:center}\
     h1{color:#22c55e;font-size:24px}</style></head>\
     <body><h1>Configuration Saved</h1><p>You can close this page and return to Greenlight.</p></body></html>"
        .to_string()
}

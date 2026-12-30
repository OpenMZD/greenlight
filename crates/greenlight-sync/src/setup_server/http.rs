// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal bounded HTTP/1.1 framing, form URL-decoding, HTML escaping, and mobile Safari
//! page templates for the parked setup micro-HTTP server.

use crate::config::DevSyncConfig;
use crate::crypto::zeroize_bytes;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;

/// Hard cap on incoming HTTP request bytes (32 KiB).
const MAX_HTTP_REQUEST_BYTES: usize = 32 * 1024;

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

pub(super) fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, u16> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HTTP_REQUEST_BYTES {
            return Err(413);
        }
        let n = stream.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..header_end]).map_err(|_| 400u16)?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().ok_or(400u16)?;
    let mut req_parts = req_line.split_whitespace();
    let method = req_parts.next().ok_or(400u16)?.to_string();
    let target = req_parts.next().ok_or(400u16)?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .map(|v| v.parse::<usize>().map_err(|_| 400u16))
        .transpose()?
        .unwrap_or(0);
    let body_start = header_end + 4;
    if body_start.saturating_add(content_len) > MAX_HTTP_REQUEST_BYTES {
        return Err(413);
    }
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_HTTP_REQUEST_BYTES {
            return Err(413);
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

pub(super) fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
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

pub(super) fn parse_form_urlencoded(input: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in input.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if let (Ok(dk), Ok(dv)) = (percent_decode(k), percent_decode(v)) {
            map.insert(dk, dv);
        }
    }
    map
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
            b'%' if i + 2 < bytes.len() => {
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

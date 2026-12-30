// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-secret diagnostic log redactor scrubbing Wi-Fi PSKs, HTTP Bearer tokens,
//! Bluetooth LinkKeys, and PEM private key blocks before archive inclusion.

const REDACTED: &str = "<redacted>";

const SECRET_KEYS: &[&str] = &[
    "wifi_psk",
    "wpa_passphrase",
    "passphrase",
    "key_passphrase",
    "private_key_passwd",
    "password",
    "passwd",
    "psk",
    "upload_bearer_token",
    "bearer_token",
    "access_token",
    "auth_token",
    "setup_token",
    "linkkey",
    "link_key",
    "pairing_key",
    "homekit_key",
    "private_key",
    "private_key_b64",
    "client_pkcs12_b64",
];

/// Scrub secrets from a UTF-8/ASCII diagnostic log buffer while preserving normal telemetry.
pub fn redact_log_bytes(input: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(input);
    let mut out = String::with_capacity(text.len());
    let mut in_private_key = false;

    for segment in text.split_inclusive('\n') {
        let (line, newline) = match segment.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (segment, ""),
        };
        let trimmed = line.trim();

        if is_private_key_begin(trimmed) {
            in_private_key = true;
            out.push_str("<redacted-private-key>");
            out.push_str(newline);
            continue;
        }
        if in_private_key {
            if is_private_key_end(trimmed) {
                in_private_key = false;
            }
            continue;
        }

        let scrubbed = redact_line(line);
        out.push_str(&scrubbed);
        out.push_str(newline);
    }

    out.into_bytes()
}

fn is_private_key_begin(trimmed: &str) -> bool {
    trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----")
}

fn is_private_key_end(trimmed: &str) -> bool {
    trimmed.starts_with("-----END ") && trimmed.contains("PRIVATE KEY-----")
}

fn redact_line(line: &str) -> String {
    let mut cur = redact_auth_header(line);
    cur = redact_bearer_occurrences(&cur);
    cur = redact_bluez_key_hex(&cur);
    redact_secret_kv(&cur)
}

fn redact_auth_header(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if let Some(pos) = lower.find("authorization:") {
        let prefix_end = pos + "authorization:".len();
        return format!("{} {REDACTED}", &line[..prefix_end]);
    }
    line.to_string()
}

fn redact_bearer_occurrences(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let needle = b"bearer ";
    let mut i = 0;

    while i < bytes.len() {
        if i + needle.len() <= bytes.len()
            && &lower_bytes[i..i + needle.len()] == needle
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            out.push_str(&line[i..i + needle.len()]);
            i += needle.len();
            while i < bytes.len() && bytes[i] == b' ' {
                out.push(' ');
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                out.push(quote as char);
                i += 1;
                let start = i;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        break;
                    }
                    i += 1;
                }
                if i > start {
                    out.push_str(REDACTED);
                }
                if i < bytes.len() && bytes[i] == quote {
                    out.push(quote as char);
                    i += 1;
                }
                continue;
            }
            let start = i;
            while i < bytes.len() && !is_token_delimiter(bytes[i]) {
                i += 1;
            }
            if i > start {
                out.push_str(REDACTED);
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrub BlueZ `info`-style `Key=<16..64 hex chars>` entries (Bluetooth LinkKey / LTK).
fn redact_bluez_key_hex(line: &str) -> String {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("Key=")
        .or_else(|| trimmed.strip_prefix("key="))
    {
        let hex_len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex_len >= 16 {
            let lead = line.len() - trimmed.len();
            return format!(
                "{}{}{REDACTED}{}",
                &line[..lead],
                &trimmed[..4],
                &rest[hex_len..]
            );
        }
    }
    line.to_string()
}

fn redact_secret_kv(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if let Some(key_len) = match_secret_key_at(lower_bytes, i) {
            let key_end = i + key_len;
            if let Some((val_start, val_end, quote)) = find_secret_value_span(bytes, key_end) {
                out.push_str(&line[i..val_start]);
                out.push_str(REDACTED);
                if let Some(q) = quote
                    && val_end < bytes.len()
                    && bytes[val_end] == q
                {
                    out.push(q as char);
                    i = val_end + 1;
                } else {
                    i = val_end;
                }
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_secret_key_at(lower: &[u8], pos: usize) -> Option<usize> {
    if pos > 0 && is_ident_char(lower[pos - 1]) {
        return None;
    }
    for &key in SECRET_KEYS {
        let kb = key.as_bytes();
        if pos + kb.len() <= lower.len() && &lower[pos..pos + kb.len()] == kb {
            let end = pos + kb.len();
            if end == lower.len() || !is_ident_char(lower[end]) {
                return Some(kb.len());
            }
        }
    }
    None
}

fn find_secret_value_span(bytes: &[u8], mut pos: usize) -> Option<(usize, usize, Option<u8>)> {
    // Allow optional closing quote on JSON/Python keys like `"wifi_psk": "..."` or `'psk': '...'`.
    if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
        pos += 1;
    }
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() || (bytes[pos] != b'=' && bytes[pos] != b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }
    if bytes[pos] == b'"' || bytes[pos] == b'\'' {
        let quote = bytes[pos];
        let val_start = pos + 1;
        let mut cur = val_start;
        while cur < bytes.len() {
            if bytes[cur] == b'\\' && cur + 1 < bytes.len() {
                cur += 2;
                continue;
            }
            if bytes[cur] == quote {
                return Some((val_start, cur, Some(quote)));
            }
            cur += 1;
        }
        return Some((val_start, bytes.len(), None));
    }
    // Preserve JSON `null` unredacted so structure stays readable.
    if bytes[pos..].starts_with(b"null")
        && (pos + 4 == bytes.len() || is_token_delimiter(bytes[pos + 4]))
    {
        return None;
    }
    let val_start = pos;
    let mut cur = val_start;
    while cur < bytes.len() && !is_token_delimiter(bytes[cur]) {
        cur += 1;
    }
    if cur == val_start {
        return None;
    }
    Some((val_start, cur, None))
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_delimiter(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')'
    )
}

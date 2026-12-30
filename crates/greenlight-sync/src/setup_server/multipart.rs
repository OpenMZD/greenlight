// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict RFC 7578 `multipart/form-data` parser with quote-safe parameter decoding,
//! `\r\n--boundary` framing, mandatory `--boundary--` termination, and drop zeroization.

use crate::crypto::zeroize_bytes;
use std::collections::BTreeMap;

/// Maximum number of fields accepted in a `multipart/form-data` request.
pub(super) const MAX_MULTIPART_PARTS: usize = 32;

/// Parsed multipart form fields that zeroize all remaining/unused secret byte buffers on [`Drop`].
pub(super) struct ZeroizingMultipart {
    parts: BTreeMap<String, Vec<u8>>,
}

impl ZeroizingMultipart {
    pub(super) fn remove(&mut self, key: &str) -> Option<Vec<u8>> {
        self.parts.remove(key)
    }
}

impl Drop for ZeroizingMultipart {
    fn drop(&mut self) {
        for buf in self.parts.values_mut() {
            zeroize_bytes(buf);
        }
    }
}

pub(super) fn parse_multipart_form_data(
    content_type: &str,
    body: &[u8],
) -> Result<ZeroizingMultipart, ()> {
    let boundary = extract_multipart_boundary(content_type).ok_or(())?;
    let first_delim = format!("--{boundary}");
    let first_bytes = first_delim.as_bytes();
    let next_delim = format!("\r\n--{boundary}");
    let next_bytes = next_delim.as_bytes();

    if !body.starts_with(first_bytes) {
        return Err(());
    }

    let mut parsed = ZeroizingMultipart {
        parts: BTreeMap::new(),
    };
    let mut pos = first_bytes.len();

    loop {
        if body[pos..].starts_with(b"--") {
            return Ok(parsed);
        }
        if parsed.parts.len() >= MAX_MULTIPART_PARTS {
            return Err(());
        }
        if !body[pos..].starts_with(b"\r\n") {
            return Err(());
        }
        pos += 2;
        let hdr_rel = find_subslice(&body[pos..], b"\r\n\r\n").ok_or(())?;
        let hdr_str = std::str::from_utf8(&body[pos..pos + hdr_rel]).map_err(|_| ())?;
        let field_name = extract_disposition_name(hdr_str).ok_or(())?;
        let data_start = pos + hdr_rel + 4;
        let next_rel = find_boundary_marker(&body[data_start..], next_bytes).ok_or(())?;
        let data_end = data_start + next_rel;
        if let Some(mut old) = parsed
            .parts
            .insert(field_name, body[data_start..data_end].to_vec())
        {
            zeroize_bytes(&mut old);
        }
        pos = data_end + next_bytes.len();
    }
}

fn find_boundary_marker(haystack: &[u8], marker: &[u8]) -> Option<usize> {
    let mut offset = 0usize;
    while offset + marker.len() <= haystack.len() {
        let rel = find_subslice(&haystack[offset..], marker)?;
        let idx = offset + rel;
        let after = idx + marker.len();
        if haystack[after..].starts_with(b"\r\n") || haystack[after..].starts_with(b"--") {
            return Some(idx);
        }
        offset = idx + 1;
    }
    None
}

fn extract_multipart_boundary(ct: &str) -> Option<String> {
    for (k, v) in parse_header_params(ct) {
        if k.eq_ignore_ascii_case("boundary") {
            let b = v.trim();
            if !b.is_empty() && b.len() <= 70 && b.bytes().all(|c| (0x21..=0x7e).contains(&c)) {
                return Some(b.to_string());
            }
        }
    }
    None
}

fn extract_disposition_name(headers: &str) -> Option<String> {
    for line in headers.split("\r\n") {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        for (pk, pv) in parse_header_params(v) {
            if pk.eq_ignore_ascii_case("name") {
                let name = pv.trim();
                if !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

/// Quote-safe RFC 2045/6266 semicolon parameter parser (`foo; filename="a;name=b"; name="real"`).
fn parse_header_params(raw: &str) -> Vec<(String, String)> {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    // Skip the primary header value before the first unquoted `;`.
    while i < bytes.len() && bytes[i] != b';' {
        i += 1;
    }

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b';' | b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b';') {
            i += 1;
        }
        let key = raw[key_start..i].trim().to_string();
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut s = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    let ch = raw[i..].chars().next().unwrap();
                    s.push(ch);
                    i += ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                let ch = raw[i..].chars().next().unwrap();
                s.push(ch);
                i += ch.len_utf8();
            }
            while i < bytes.len() && bytes[i] != b';' {
                i += 1;
            }
            s
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b';' {
                i += 1;
            }
            raw[val_start..i].trim().to_string()
        };
        if !key.is_empty() {
            out.push((key, val));
        }
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

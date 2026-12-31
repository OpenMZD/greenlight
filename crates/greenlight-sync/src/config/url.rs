// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict upload URL and HTTP Bearer token validation with SSRF and CarPlay AP self-target guards.

use super::ConfigError;
use crate::crypto::fill_os_random;
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

/// Privacy mode controlling whether GPS, phone names, Home SSIDs, VINs, and raw BT MACs are
/// scrubbed on-car before uploading diagnostic bundles to public HTTPS endpoints.
///
/// Passwords, PSKs, Bearer tokens, LinkKeys, and PEM private keys are ALWAYS redacted
/// unconditionally regardless of this setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadPrivacyMode {
    /// Default ON for public HTTPS: scrub GPS, phone names, Home SSIDs, VINs, and hash MACs.
    #[default]
    ScrubPublicPii,
    /// Preserve non-secret diagnostic details (e.g. for private LAN or local iPhone download).
    FullLocalDebug,
}

impl UploadPrivacyMode {
    pub fn is_scrubbed(self) -> bool {
        self == Self::ScrubPublicPii
    }
}

/// Generate a fresh RFC 4122 Version-4 anonymous UUID string via OS CSPRNG.
pub fn generate_uuid_v4() -> Result<String, ConfigError> {
    let mut b = [0u8; 16];
    fill_os_random(&mut b).map_err(|e| ConfigError::Io(format!("UUIDv4 RNG: {e}")))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    ))
}

/// Validate a canonical lowercase RFC 4122 UUIDv4 string (`8-4-4-4-12`).
pub fn validate_uuid_v4(id: &str) -> Result<(), ConfigError> {
    let b = id.as_bytes();
    if b.len() != 36
        || b[8] != b'-'
        || b[13] != b'-'
        || b[18] != b'-'
        || b[23] != b'-'
        || b[14] != b'4'
        || !matches!(b[19], b'8' | b'9' | b'a' | b'b')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "invalid device_id UUIDv4 {id:?}"
        )));
    }
    for (idx, &ch) in b.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            continue;
        }
        if !matches!(ch, b'0'..=b'9' | b'a'..=b'f') {
            return Err(ConfigError::InvalidWifi(format!(
                "invalid hex character in device_id {id:?}"
            )));
        }
    }
    Ok(())
}

/// Maximum byte length of an upload URL.
pub const MAX_UPLOAD_URL_BYTES: usize = 512;

/// Maximum byte length of an optional HTTP Bearer token.
pub const MAX_BEARER_TOKEN_BYTES: usize = 1_024;

/// Isolated CarPlay SoftAP address on `wlan0` (never permitted as an upload target).
pub const CARPLAY_AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 100, 1);

/// Upload endpoint transport scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadScheme {
    Https,
    HttpLan,
}

/// Validated upload URL components shared by [`super::DevSyncConfig`] and `logs::upload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUploadUrl {
    pub scheme: UploadScheme,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub lan_ipv4: Option<Ipv4Addr>,
}

impl ParsedUploadUrl {
    pub fn is_https(&self) -> bool {
        self.scheme == UploadScheme::Https
    }

    /// Return the exact `(ipv4, port)` firewall exception required in `GREENLIGHT_STA_OUT`
    /// when uploading to an explicit RFC1918 LAN HTTP endpoint.
    pub fn lan_firewall_target(&self) -> Option<(Ipv4Addr, u16)> {
        match (self.scheme, self.lan_ipv4) {
            (UploadScheme::HttpLan, Some(ip)) => Some((ip, self.port)),
            _ => None,
        }
    }

    /// Render the normalized URL string (omitting default `:443` for HTTPS).
    pub fn to_url_string(&self) -> String {
        match self.scheme {
            UploadScheme::Https => format!("https://{}{}", self.host, self.path),
            UploadScheme::HttpLan => format!("http://{}:{}{}", self.host, self.port, self.path),
        }
    }

    /// Render the canonical WHATWG / CSP3 origin string (`https://<host>`, `http://<ip>` on port 80,
    /// or `http://<ip>:<port>` on non-80 ports).
    pub fn origin_string(&self) -> String {
        match self.scheme {
            UploadScheme::Https => format!("https://{}", self.host),
            UploadScheme::HttpLan if self.port == 80 => format!("http://{}", self.host),
            UploadScheme::HttpLan => format!("http://{}:{}", self.host, self.port),
        }
    }
}

/// Policy controlling whether loopback HTTP endpoints are accepted (strict `false` in production).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UploadUrlPolicy {
    /// Production policy: HTTPS port 443 OR explicit RFC1918 LAN `http://<ip>:<port>/...` only.
    #[default]
    Strict,
    /// Test-only policy permitting `http://127.0.0.1:<port>/...` for local mock HTTP servers.
    AllowLoopbackForTests,
}

/// Validate a production log upload URL (`https://...` port 443 OR explicit RFC1918 LAN
/// `http://<lan-ip>:<port>/...`), rejecting SSRF targets, control chars, userinfo, and non-HTTP schemes.
pub fn validate_upload_url(raw: &str) -> Result<ParsedUploadUrl, ConfigError> {
    validate_upload_url_with_policy(raw, UploadUrlPolicy::Strict)
}

/// Validate an upload URL under an explicit [`UploadUrlPolicy`].
pub fn validate_upload_url_with_policy(
    raw: &str,
    policy: UploadUrlPolicy,
) -> Result<ParsedUploadUrl, ConfigError> {
    if raw.is_empty() || raw.len() > MAX_UPLOAD_URL_BYTES {
        return Err(ConfigError::InvalidUploadUrl(
            "URL must be 1..=512 bytes".to_string(),
        ));
    }
    if raw.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(ConfigError::InvalidUploadUrl(
            "URL contains whitespace, control chars, or non-ASCII bytes".to_string(),
        ));
    }
    if raw.contains('#') || raw.contains('?') {
        return Err(ConfigError::InvalidUploadUrl(
            "URL must not contain query strings or fragments".to_string(),
        ));
    }

    let (scheme, rest) = if let Some(r) = raw.strip_prefix("https://") {
        (UploadScheme::Https, r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        (UploadScheme::HttpLan, r)
    } else {
        return Err(ConfigError::InvalidUploadUrl(
            "only https:// and RFC1918 LAN http:// URLs are permitted".to_string(),
        ));
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('[')
        || authority.contains(']')
    {
        return Err(ConfigError::InvalidUploadUrl(
            "invalid URL authority (userinfo and IPv6 literals are rejected)".to_string(),
        ));
    }
    if path.contains("..") || path.contains('\\') {
        return Err(ConfigError::InvalidUploadUrl(
            "URL path must not contain traversal or backslashes".to_string(),
        ));
    }

    let (host, explicit_port) = split_host_port(authority)?;
    match scheme {
        UploadScheme::Https => validate_https_target(host, explicit_port, path),
        UploadScheme::HttpLan => validate_http_lan_target(host, explicit_port, path, policy),
    }
}

/// True if `ip` is strictly inside RFC 1918 private IPv4 space (`10/8`, `172.16/12`, `192.168/16`).
pub fn is_rfc1918_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// Validate an optional HTTP Bearer token (non-empty printable ASCII, zero whitespace/CRLF).
pub fn validate_bearer_token(token: &str) -> Result<(), ConfigError> {
    if token.is_empty() || token.len() > MAX_BEARER_TOKEN_BYTES {
        return Err(ConfigError::InvalidBearerToken(
            "bearer token must be 1..=1024 bytes".to_string(),
        ));
    }
    if token.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(ConfigError::InvalidBearerToken(
            "bearer token must contain only printable non-whitespace ASCII".to_string(),
        ));
    }
    Ok(())
}

fn split_host_port(authority: &str) -> Result<(&str, Option<u16>), ConfigError> {
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.contains(':') || host.is_empty() || port_str.is_empty() {
            return Err(ConfigError::InvalidUploadUrl(
                "malformed host:port authority".to_string(),
            ));
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| ConfigError::InvalidUploadUrl(format!("invalid port {port_str:?}")))?;
        if port == 0 {
            return Err(ConfigError::InvalidUploadUrl(
                "port 0 is forbidden".to_string(),
            ));
        }
        Ok((host, Some(port)))
    } else {
        Ok((authority, None))
    }
}

fn validate_https_target(
    host: &str,
    explicit_port: Option<u16>,
    path: &str,
) -> Result<ParsedUploadUrl, ConfigError> {
    if let Some(p) = explicit_port
        && p != 443
    {
        return Err(ConfigError::InvalidUploadUrl(format!(
            "HTTPS upload URL must use port 443 (got {p})"
        )));
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        if is_ssrf_forbidden_ipv4(ip) {
            return Err(ConfigError::InvalidUploadUrl(format!(
                "IPv4 target {ip} is forbidden by SSRF guard"
            )));
        }
        let lan_ipv4 = is_rfc1918_ipv4(ip).then_some(ip);
        return Ok(ParsedUploadUrl {
            scheme: UploadScheme::Https,
            host: host.to_string(),
            port: 443,
            path: path.to_string(),
            lan_ipv4,
        });
    }
    validate_public_dns_host(host)?;
    Ok(ParsedUploadUrl {
        scheme: UploadScheme::Https,
        host: host.to_ascii_lowercase(),
        port: 443,
        path: path.to_string(),
        lan_ipv4: None,
    })
}

fn validate_http_lan_target(
    host: &str,
    explicit_port: Option<u16>,
    path: &str,
    policy: UploadUrlPolicy,
) -> Result<ParsedUploadUrl, ConfigError> {
    let Some(port) = explicit_port else {
        return Err(ConfigError::InvalidUploadUrl(
            "LAN HTTP upload URL must specify an explicit port".to_string(),
        ));
    };
    let ip: Ipv4Addr = host.parse().map_err(|_| {
        ConfigError::InvalidUploadUrl(
            "plaintext http:// is restricted to explicit RFC1918 IPv4 literals".to_string(),
        )
    })?;
    let allowed = match policy {
        UploadUrlPolicy::Strict => is_rfc1918_ipv4(ip) && ip != CARPLAY_AP_IP,
        UploadUrlPolicy::AllowLoopbackForTests => {
            (is_rfc1918_ipv4(ip) && ip != CARPLAY_AP_IP) || ip == Ipv4Addr::LOCALHOST
        }
    };
    if !allowed {
        return Err(ConfigError::InvalidUploadUrl(format!(
            "plaintext http:// target {ip} must be an RFC1918 LAN IPv4 (not loopback or CarPlay AP)"
        )));
    }
    Ok(ParsedUploadUrl {
        scheme: UploadScheme::HttpLan,
        host: ip.to_string(),
        port,
        path: path.to_string(),
        lan_ipv4: Some(ip),
    })
}

/// True if `ip` is forbidden as an HTTPS upload target (loopback, unspecified, link-local,
/// multicast, broadcast, documentation, CGNAT, or the isolated CarPlay SoftAP address).
pub fn is_ssrf_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip == CARPLAY_AP_IP
        || (a == 100 && (64..=127).contains(&b))
}

fn validate_public_dns_host(host: &str) -> Result<(), ConfigError> {
    let lower = host.to_ascii_lowercase();
    if lower.len() > 253
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".localdomain")
        || lower.starts_with('.')
        || lower.ends_with('.')
        || !lower.contains('.')
    {
        return Err(ConfigError::InvalidUploadUrl(format!(
            "invalid or forbidden hostname {host:?}"
        )));
    }
    let mut last_label = "";
    for label in lower.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ConfigError::InvalidUploadUrl(format!(
                "invalid DNS label {label:?} in hostname"
            )));
        }
        last_label = label;
    }
    // Reject numeric/octal/hex `inet_aton` IPv4 shorthands (e.g. `127.1`, `0177.0.0.1`,
    // `0x7f.0.0.1`, `192.168.25601`, `169.254.43518`) by requiring a valid non-numeric TLD:
    // either purely ASCII letters (>= 2 chars) or an `xn--` punycode label.
    if !is_valid_dns_tld(last_label) {
        return Err(ConfigError::InvalidUploadUrl(format!(
            "hostname {host:?} must end with a valid non-numeric TLD"
        )));
    }
    Ok(())
}

fn is_valid_dns_tld(tld: &str) -> bool {
    if tld.len() < 2 {
        return false;
    }
    if tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return true;
    }
    tld.starts_with("xn--")
        && tld.len() > 4
        && tld[4..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

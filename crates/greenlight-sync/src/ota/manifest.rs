//! Ed25519-signed OTA manifest schema, policy verification, URL & relative path guards.

use crate::crypto::{
    CryptoError, Ed25519PublicKey, Ed25519Signature, Ed25519SigningKey, Sha256Digest,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path};

/// Supported signed OTA manifest schema version.
pub const OTA_SCHEMA_V1: u32 = 1;

/// Domain separation prefix signed by Ed25519 release keys.
pub const OTA_SIGNING_DOMAIN: &[u8] = b"greenlight-ota-v1\n";

/// Default target board identifier.
pub const MAZDA_GEN1_BOARD_ID: &str = "mazda-gen1-imx6q";

/// Default maximum total bytes allowed in RAM staging on 1 GiB DDR3 CMU (64 MiB).
pub const DEFAULT_MAX_RAM_STAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum signed manifest envelope size (256 KiB).
pub const MAX_MANIFEST_ENVELOPE_BYTES: u64 = 256 * 1024;

/// Atomic A/B OS partition slots per `docs/boot-spec.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BootSlot {
    /// Partition 2 (`p2` = `/dev/sda2`)
    SlotA,
    /// Partition 3 (`p3` = `/dev/sda3`)
    SlotB,
}

impl BootSlot {
    pub fn other(self) -> Self {
        match self {
            Self::SlotA => Self::SlotB,
            Self::SlotB => Self::SlotA,
        }
    }

    pub fn boot_subdir(self) -> &'static str {
        match self {
            Self::SlotA => "boot-a",
            Self::SlotB => "boot-b",
        }
    }

    pub fn root_device(self) -> &'static str {
        match self {
            Self::SlotA => "/dev/sda2",
            Self::SlotB => "/dev/sda3",
        }
    }
}

/// Asset categories supported by Home Wi-Fi signed sync (Issue #4 Milestone 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OtaAssetKind {
    KexecModule,
    Kernel,
    Dtb,
    Initramfs,
    FmStationDb,
    OsmTiles,
}

impl OtaAssetKind {
    pub fn is_boot_payload(self) -> bool {
        matches!(
            self,
            Self::KexecModule | Self::Kernel | Self::Dtb | Self::Initramfs
        )
    }
}

/// Single asset entry in a signed OTA manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaAsset {
    pub kind: OtaAssetKind,
    /// Filename / relative path (strictly validated; no `..` or absolute paths).
    pub rel_path: String,
    /// Must be a valid `https://` URL — plaintext `http://` and malformed URLs are strictly rejected.
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Signed OTA release manifest payload (schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaManifest {
    pub schema: u32,
    pub release_id: String,
    /// Monotonic anti-rollback release version counter.
    pub version_code: u64,
    pub board: String,
    pub issued_epoch_s: u64,
    pub expires_epoch_s: u64,
    #[serde(default)]
    pub cmdline: Option<String>,
    pub assets: Vec<OtaAsset>,
}

/// Signed outer envelope binding `manifest_json` exact bytes to an Ed25519 release key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedOtaEnvelope {
    pub key_id: String,
    pub signature_hex: String,
    pub manifest_json: String,
}

impl SignedOtaEnvelope {
    /// Sign a manifest into a canonical [`SignedOtaEnvelope`].
    pub fn sign(
        key_id: impl Into<String>,
        signing_key: &Ed25519SigningKey,
        manifest: &OtaManifest,
    ) -> Result<Self, OtaError> {
        let manifest_json =
            serde_json::to_string_pretty(manifest).map_err(|e| OtaError::Json(e.to_string()))?;
        let mut msg = Vec::with_capacity(OTA_SIGNING_DOMAIN.len() + manifest_json.len());
        msg.extend_from_slice(OTA_SIGNING_DOMAIN);
        msg.extend_from_slice(manifest_json.as_bytes());
        let sig = signing_key.sign(&msg);
        Ok(Self {
            key_id: key_id.into(),
            signature_hex: sig.to_hex(),
            manifest_json,
        })
    }
}

/// Trusted Ed25519 release signing keyring (supports multi-key rotation by `key_id`).
#[derive(Debug, Clone, Default)]
pub struct TrustedKeyring {
    keys: BTreeMap<String, Ed25519PublicKey>,
}

impl TrustedKeyring {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_key(&mut self, key_id: impl Into<String>, key: Ed25519PublicKey) {
        self.keys.insert(key_id.into(), key);
    }

    pub fn get(&self, key_id: &str) -> Option<&Ed25519PublicKey> {
        self.keys.get(key_id)
    }
}

/// Verification policy applied to every incoming signed OTA manifest.
#[derive(Debug, Clone)]
pub struct OtaVerifyPolicy {
    pub expected_board: String,
    pub current_version_code: u64,
    /// Current verified UTC epoch seconds (`0` is rejected unless `allow_unverified_clock` is explicitly `true`).
    pub now_epoch_s: u64,
    /// Explicit opt-in to skip expiry checks when RTC/TLS time is unavailable (`now_epoch_s == 0`).
    /// Defaults to `false` (fail closed).
    pub allow_unverified_clock: bool,
    pub max_total_bytes: u64,
    pub allow_downgrade: bool,
}

impl Default for OtaVerifyPolicy {
    fn default() -> Self {
        Self {
            expected_board: MAZDA_GEN1_BOARD_ID.to_string(),
            current_version_code: 0,
            now_epoch_s: 0,
            allow_unverified_clock: false,
            max_total_bytes: DEFAULT_MAX_RAM_STAGE_BYTES,
            allow_downgrade: false,
        }
    }
}

/// Errors produced during OTA verification, RAM staging, or A/B commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtaError {
    UntrustedKeyId(String),
    Crypto(CryptoError),
    Json(String),
    UnsupportedSchema {
        got: u32,
        expected: u32,
    },
    InvalidManifestField {
        field: String,
        reason: String,
    },
    BoardMismatch {
        got: String,
        expected: String,
    },
    RollbackRejected {
        incoming: u64,
        current: u64,
    },
    UnverifiedClock,
    ManifestExpired {
        expires: u64,
        now: u64,
    },
    InsecureUrl(String),
    UnsafePath(String),
    DuplicateAsset(String),
    EmptyAssets,
    BudgetExceeded {
        total_bytes: u64,
        limit: u64,
    },
    SizeMismatch {
        rel_path: String,
        expected: u64,
        actual: u64,
    },
    HashMismatch {
        rel_path: String,
        expected: String,
        actual: String,
    },
    IncompleteBootBundle(String),
    Transport(String),
    Io(String),
}

impl fmt::Display for OtaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UntrustedKeyId(id) => write!(f, "untrusted OTA signing key_id {id:?}"),
            Self::Crypto(e) => write!(f, "OTA cryptographic verification failed: {e}"),
            Self::Json(s) => write!(f, "OTA JSON error: {s}"),
            Self::UnsupportedSchema { got, expected } => {
                write!(f, "unsupported OTA schema {got} (expected {expected})")
            }
            Self::InvalidManifestField { field, reason } => {
                write!(f, "invalid OTA manifest field `{field}`: {reason}")
            }
            Self::BoardMismatch { got, expected } => {
                write!(f, "OTA board mismatch: got {got:?}, expected {expected:?}")
            }
            Self::RollbackRejected { incoming, current } => write!(
                f,
                "OTA anti-rollback rejected version_code {incoming} <= current {current}"
            ),
            Self::UnverifiedClock => write!(
                f,
                "OTA verification requires a valid wall-clock epoch (now_epoch_s > 0) unless allow_unverified_clock is explicitly enabled"
            ),
            Self::ManifestExpired { expires, now } => {
                write!(f, "OTA manifest expired at {expires} (now={now})")
            }
            Self::InsecureUrl(u) => {
                write!(
                    f,
                    "OTA URL must be a valid https:// URL with host (got {u:?})"
                )
            }
            Self::UnsafePath(p) => write!(f, "unsafe OTA asset relative path {p:?}"),
            Self::DuplicateAsset(s) => write!(f, "duplicate or colliding OTA asset: {s}"),
            Self::EmptyAssets => write!(f, "OTA manifest contains zero assets"),
            Self::BudgetExceeded { total_bytes, limit } => write!(
                f,
                "OTA payload total {total_bytes} bytes exceeds limit {limit}"
            ),
            Self::SizeMismatch {
                rel_path,
                expected,
                actual,
            } => write!(
                f,
                "OTA asset `{rel_path}` size mismatch: expected {expected}, got {actual}"
            ),
            Self::HashMismatch {
                rel_path,
                expected,
                actual,
            } => write!(
                f,
                "OTA asset `{rel_path}` SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::IncompleteBootBundle(s) => write!(f, "incomplete A/B boot bundle: {s}"),
            Self::Transport(s) => write!(f, "OTA transport error: {s}"),
            Self::Io(s) => write!(f, "OTA I/O error: {s}"),
        }
    }
}

impl std::error::Error for OtaError {}

impl From<CryptoError> for OtaError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}

pub(super) fn validate_no_control_chars(
    field: &str,
    value: &str,
    require_non_empty: bool,
) -> Result<(), OtaError> {
    if require_non_empty && value.trim().is_empty() {
        return Err(OtaError::InvalidManifestField {
            field: field.to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(OtaError::InvalidManifestField {
            field: field.to_string(),
            reason: "ASCII control characters (including newline/CR/NUL) are forbidden".to_string(),
        });
    }
    Ok(())
}

/// Validate that `url` is a clean `https://` URL with printable ASCII characters and a valid host.
pub fn validate_https_url(url: &str) -> Result<(), OtaError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(OtaError::InsecureUrl(url.to_string()));
    };
    if rest.is_empty() || !url.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(OtaError::InsecureUrl(url.to_string()));
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(OtaError::InsecureUrl(url.to_string()));
    }

    let (host, port_opt) = if let Some(after_lbracket) = authority.strip_prefix('[') {
        let Some(rbracket) = after_lbracket.find(']') else {
            return Err(OtaError::InsecureUrl(url.to_string()));
        };
        let host = &after_lbracket[..rbracket];
        let tail = &after_lbracket[rbracket + 1..];
        if tail.is_empty() {
            (host, None)
        } else if let Some(port) = tail.strip_prefix(':') {
            (host, Some(port))
        } else {
            return Err(OtaError::InsecureUrl(url.to_string()));
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(OtaError::InsecureUrl(url.to_string()));
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    if host.is_empty()
        || host.starts_with('-')
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return Err(OtaError::InsecureUrl(url.to_string()));
    }

    if let Some(port_str) = port_opt {
        let port: u16 = port_str
            .parse()
            .map_err(|_| OtaError::InsecureUrl(url.to_string()))?;
        if port == 0 {
            return Err(OtaError::InsecureUrl(url.to_string()));
        }
    }
    Ok(())
}

/// Strictly verify an Ed25519 [`SignedOtaEnvelope`] against `keyring` and `policy`.
pub fn verify_signed_envelope(
    envelope: &SignedOtaEnvelope,
    keyring: &TrustedKeyring,
    policy: &OtaVerifyPolicy,
) -> Result<OtaManifest, OtaError> {
    if envelope.manifest_json.len() as u64 > MAX_MANIFEST_ENVELOPE_BYTES {
        return Err(OtaError::BudgetExceeded {
            total_bytes: envelope.manifest_json.len() as u64,
            limit: MAX_MANIFEST_ENVELOPE_BYTES,
        });
    }

    let pubkey = keyring
        .get(&envelope.key_id)
        .ok_or_else(|| OtaError::UntrustedKeyId(envelope.key_id.clone()))?;
    let sig = Ed25519Signature::from_hex(&envelope.signature_hex)?;

    let mut msg = Vec::with_capacity(OTA_SIGNING_DOMAIN.len() + envelope.manifest_json.len());
    msg.extend_from_slice(OTA_SIGNING_DOMAIN);
    msg.extend_from_slice(envelope.manifest_json.as_bytes());
    pubkey.verify(&msg, &sig)?;

    let manifest: OtaManifest =
        serde_json::from_str(&envelope.manifest_json).map_err(|e| OtaError::Json(e.to_string()))?;

    if manifest.schema != OTA_SCHEMA_V1 {
        return Err(OtaError::UnsupportedSchema {
            got: manifest.schema,
            expected: OTA_SCHEMA_V1,
        });
    }

    // Reject ASCII control characters (prevent TOML comment/key injection).
    validate_no_control_chars("release_id", &manifest.release_id, true)?;
    validate_no_control_chars("board", &manifest.board, true)?;
    if let Some(ref cmd) = manifest.cmdline {
        validate_no_control_chars("cmdline", cmd, false)?;
    }

    if manifest.board != policy.expected_board {
        return Err(OtaError::BoardMismatch {
            got: manifest.board,
            expected: policy.expected_board.clone(),
        });
    }
    if !policy.allow_downgrade && manifest.version_code <= policy.current_version_code {
        return Err(OtaError::RollbackRejected {
            incoming: manifest.version_code,
            current: policy.current_version_code,
        });
    }
    if manifest.issued_epoch_s == 0 || manifest.expires_epoch_s < manifest.issued_epoch_s {
        return Err(OtaError::InvalidManifestField {
            field: "expires_epoch_s".to_string(),
            reason: format!(
                "invalid validity window (issued={}, expires={})",
                manifest.issued_epoch_s, manifest.expires_epoch_s
            ),
        });
    }
    if policy.now_epoch_s == 0 {
        if !policy.allow_unverified_clock {
            return Err(OtaError::UnverifiedClock);
        }
    } else if policy.now_epoch_s > manifest.expires_epoch_s {
        return Err(OtaError::ManifestExpired {
            expires: manifest.expires_epoch_s,
            now: policy.now_epoch_s,
        });
    }
    if manifest.assets.is_empty() {
        return Err(OtaError::EmptyAssets);
    }

    let mut total_bytes = 0u64;
    let mut seen_rel_paths = BTreeSet::new();
    let mut seen_boot_kinds = BTreeSet::new();
    let mut seen_boot_basenames = BTreeSet::new();

    for asset in &manifest.assets {
        validate_safe_rel_path(&asset.rel_path)?;
        if !seen_rel_paths.insert(asset.rel_path.as_str()) {
            return Err(OtaError::DuplicateAsset(format!(
                "duplicate rel_path {:?}",
                asset.rel_path
            )));
        }
        if asset.kind.is_boot_payload() {
            if !seen_boot_kinds.insert(asset.kind) {
                return Err(OtaError::DuplicateAsset(format!(
                    "duplicate boot payload kind {:?}",
                    asset.kind
                )));
            }
            let fname = Path::new(&asset.rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| OtaError::UnsafePath(asset.rel_path.clone()))?;
            if !seen_boot_basenames.insert(fname) {
                return Err(OtaError::DuplicateAsset(format!(
                    "colliding boot payload basename {fname:?}"
                )));
            }
        }
        validate_https_url(&asset.url)?;
        let _ = Sha256Digest::from_hex(&asset.sha256)?;
        total_bytes = total_bytes.saturating_add(asset.size_bytes);
    }
    if total_bytes > policy.max_total_bytes {
        return Err(OtaError::BudgetExceeded {
            total_bytes,
            limit: policy.max_total_bytes,
        });
    }

    Ok(manifest)
}

/// Validate a clean POSIX relative path (zero `..`, `.`, leading `/`, `\`, `:`, or control chars).
pub fn validate_safe_rel_path(raw: &str) -> Result<(), OtaError> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(OtaError::UnsafePath(raw.to_string()));
    }
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(OtaError::UnsafePath(raw.to_string()));
        }
    }
    for comp in Path::new(raw).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(OtaError::UnsafePath(raw.to_string()));
        }
    }
    Ok(())
}

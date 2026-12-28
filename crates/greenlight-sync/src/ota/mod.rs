//! Ed25519-signed OTA & asset manifest verification, bounded RAM staging (safe across
//! Mazda Gen-1's 0.41 s ACC-OFF USB/SD power cut), and rollback-safe A/B handoff into
//! `docs/boot-spec.md` / `greenlight-boot` v1.

mod manifest;
mod staging;
mod transport;

pub use manifest::{
    BootSlot, DEFAULT_MAX_RAM_STAGE_BYTES, MAX_MANIFEST_ENVELOPE_BYTES, MAZDA_GEN1_BOARD_ID,
    OTA_SCHEMA_V1, OTA_SIGNING_DOMAIN, OtaAsset, OtaAssetKind, OtaError, OtaManifest,
    OtaVerifyPolicy, SignedOtaEnvelope, TrustedKeyring, validate_https_url, validate_safe_rel_path,
    verify_signed_envelope,
};
pub use staging::{
    AbCommitResult, StagedAsset, StagedRelease, atomic_write_sync,
    commit_staged_release_to_cmuboot, stage_verified_release_in_ram,
};
pub use transport::{
    CurlOtaConfig, CurlOtaTransport, DEFAULT_CURL_BIN, DEFAULT_CURL_CONNECT_TIMEOUT_SECS,
    DEFAULT_CURL_MAX_REDIRS, DEFAULT_CURL_MAX_TIME_SECS, MAX_CURL_CONNECT_TIMEOUT_SECS,
    MAX_CURL_MAX_REDIRS, MAX_CURL_MAX_TIME_SECS, MockOtaTransport, OtaTransport,
};

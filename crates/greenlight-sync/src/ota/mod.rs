//! Ed25519-signed OTA manifest verification, bounded RAM staging, safe Two-Stage `p4` `.zip`
//! update extraction (delegating authoritative manifest/SHA-256 verification to Layer-1 `mzdd`),
//! and Stage 2 `last-boot-error.txt` helpers.

mod manifest;
mod staged_update;
mod staging;
mod transport;

pub use manifest::{
    DEFAULT_MAX_RAM_STAGE_BYTES, MAX_MANIFEST_ENVELOPE_BYTES, MAZDA_GEN1_BOARD_ID, OTA_SCHEMA_V1,
    OTA_SIGNING_DOMAIN, OtaAsset, OtaAssetKind, OtaError, OtaManifest, OtaVerifyPolicy,
    SignedOtaEnvelope, TrustedKeyring, validate_https_url, validate_safe_rel_path,
    verify_signed_envelope,
};
pub use staged_update::{
    DEFAULT_MZD_PERSIST_DIR, LAST_BOOT_ERROR_FILENAME, MAX_LAST_BOOT_ERROR_BYTES,
    MAX_STAGED_UNCOMPRESSED_BYTES, MAX_STAGED_UPDATE_ZIP_BYTES, MAX_STAGED_ZIP_ENTRIES,
    MIN_STAGED_UPDATE_FREE_BYTES, STAGED_UPDATE_DIRNAME, StagedBundleReceipt,
    clear_last_boot_error, read_last_boot_error, stage_zip_update_to_p4,
    stage_zip_update_to_p4_cancelable, stage_zip_update_to_p4_with_min_free,
    stage_zip_update_to_p4_with_min_free_cancelable,
};
pub(crate) use staged_update::{
    check_staged_update_free_space, cleanup_stale_staged_dirs, remove_staged_update_dir,
};
pub use staging::{StagedAsset, StagedRelease, atomic_write_sync, stage_verified_release_in_ram};
pub use transport::{
    CurlOtaConfig, CurlOtaTransport, DEFAULT_CURL_BIN, DEFAULT_CURL_CONNECT_TIMEOUT_SECS,
    DEFAULT_CURL_MAX_REDIRS, DEFAULT_CURL_MAX_TIME_SECS, MAX_CURL_CONNECT_TIMEOUT_SECS,
    MAX_CURL_MAX_REDIRS, MAX_CURL_MAX_TIME_SECS, MockOtaTransport, OtaTransport,
};

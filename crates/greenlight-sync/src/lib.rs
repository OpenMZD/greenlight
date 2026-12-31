// SPDX-License-Identifier: GPL-3.0-or-later
//! `greenlight-sync`: Layer-2 Developer Sync, Pure-Rust Log Uploader, Per-Interface STA +
//! OpenSSH CA Manager, Parked iPhone QR Setup Server, and Ed25519-Signed OTA Staging.
//!
//! Post-drive power-hold and 12 V battery voltage protection live canonically in Layer 1
//! (`mzdd-core::power` in `OpenMZD/mzd-kit`); this crate owns Guest-level developer sync,
//! Wi-Fi STA orchestration, OpenSSH debug supervision, FIPS 180-4 / RFC 8032 crypto, and OTA:
//! - [`config`]: Typed `DevSyncConfig`, strict URL/SSH/CA validation, atomic `0600` persistence
//! - [`crypto`]: Pure-Rust FIPS 180-4 SHA-256/SHA-512, RFC 8032 Ed25519, Base64, OpenSSH keygen
//! - [`logs`]: Sanitized RAM-to-`.tar.gz` drive log bundler, bounded away-from-home `p4` queue,
//!   and pure-Rust `ureq 3` + `rustls` HTTP/HTTPS uploader
//! - [`ota`]: Ed25519-signed OTA manifest verifier, Two-Stage `p4` `.zip` staging, and `last-boot-error.txt` helpers
//! - [`setup_server`]: Parked-only Quiet Kodo Companion micro-HTTP server (`192.168.100.1:80`)
//! - [`ssh`]: Standard OpenSSH `sshd` debug manager (all-interface `0.0.0.0:22` or single-IP bind)
//! - [`wifi`]: Per-interface AP/STA controller with dual-radio USB STA support, EROFS DNS,
//!   and strict `INPUT`/`OUTPUT`/`FORWARD` firewall

pub mod config;
pub mod crypto;
pub mod logs;
pub mod ota;
pub mod setup_server;
pub mod sntp;
pub mod ssh;
pub mod ssh_auth;
pub mod wifi;

pub use config::{
    AUTHORIZED_KEYS_FILENAME, CARPLAY_AP_IP, ConfigError, DEFAULT_STATE_DIR,
    DEFAULT_TELEMETRY_UPLOAD_URL, DEFAULT_WIFI_CERTS_SUBDIR, DEV_SYNC_CONFIG_FILENAME,
    DevSyncConfig, MAX_AUTHORIZED_KEYS_FILE_BYTES, MAX_BEARER_TOKEN_BYTES,
    MAX_DEV_SYNC_CONFIG_BYTES, MAX_SAVED_WIFI_NETWORKS, MAX_SSH_KEY_LINE_BYTES,
    MAX_UPLOAD_URL_BYTES, MAX_WIFI_CERT_BYTES, ParsedUploadUrl, SavedWifiNetwork,
    UploadPrivacyMode, UploadScheme, UploadUrlPolicy, WifiAuth, WifiCertKind, WifiConnectMode,
    append_authorized_key_file, append_authorized_key_in_dir, authorized_keys_path, config_path,
    count_authorized_keys_file, count_authorized_keys_in_dir, count_authorized_keys_str,
    generate_uuid_v4, has_legacy_ssh_keys_in_dir, is_default_telemetry_url, is_rfc1918_ipv4,
    is_ssrf_forbidden_ipv4, migrate_legacy_ssh_keys_in_dir, remove_all_wifi_certs,
    remove_slot_certs, store_wifi_cert, validate_bearer_token, validate_slot_id,
    validate_ssh_authorized_key_line, validate_ssid_utf8, validate_upload_url,
    validate_upload_url_with_policy, validate_uuid_v4, validate_wifi_cert_bytes, validate_wpa_psk,
    wifi_certs_dir,
};
pub use crypto::{
    CryptoError, Ed25519PublicKey, Ed25519Signature, Ed25519SigningKey, ParsedSshCertificate,
    Sha256, Sha256Digest, Sha512, base64_decode_strict, base64_encode, ct_eq_bytes, fill_os_random,
    format_openssh_ed25519_private_pem, format_openssh_ed25519_public,
    format_ssh_sha256_fingerprint, generate_openssh_ed25519_keypair, is_openssh_cert_type,
    parse_openssh_host_cert, parse_openssh_user_cert, zeroize_bytes, zeroize_string,
};
pub use logs::{
    ArchiveEntry, BuiltLogBundle, DEFAULT_CMD_TIMEOUT_MS, DEFAULT_DIAG_QUEUE_DIR,
    DEFAULT_GUEST_LOG_DIR, DEFAULT_MAX_BUNDLE_COMPRESSED_BYTES, DEFAULT_MAX_QUEUE_TOTAL_BYTES,
    DEFAULT_MAX_QUEUED_BUNDLES, DEFAULT_MIN_QUEUE_FREE_BYTES, DEFAULT_PER_FILE_TAIL_BYTES,
    DEFAULT_RAM_LOG_DIR, DEFAULT_SHUTDOWN_TAIL_DIR, DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS,
    DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS, DiagQueue, DiagQueueConfig, DiagQueueGate,
    DriveLogSyncOutcome, HttpLogUploader, HttpUploadConfig, LogBundleError, LogBundleSources,
    LogUploader, MAX_SUMMARY_JSON_BYTES, MAX_UPLOAD_TOTAL_TIMEOUT_SECS, MockLogUploader,
    PrivacyScrubConfig, QueueEnqueueResult, QueuedBundle, RAM_DIAG_EXTRA_FILES,
    RAM_LOG_ALLOWLIST_STEMS, SHUTDOWN_TAIL_ALLOWLIST, UploadMethod, UploadReceipt,
    build_bounded_tar_gz, build_ram_log_bundle, build_ram_log_bundle_cancelable,
    build_s3_object_url, build_target_url, cleanup_shutdown_tail_after_upload, encode_ustar_gz,
    format_s3_bundle_filename, hash_mac_address, is_resolved_upload_ipv4_allowed,
    load_pem_root_certs, redact_log_bytes, scrub_public_log_bytes, sync_drive_logs_on_park,
    validate_bundle_filename,
};
pub use ota::{
    CurlOtaConfig, CurlOtaTransport, DEFAULT_CURL_BIN, DEFAULT_CURL_CONNECT_TIMEOUT_SECS,
    DEFAULT_CURL_MAX_REDIRS, DEFAULT_CURL_MAX_TIME_SECS, DEFAULT_MAX_RAM_STAGE_BYTES,
    DEFAULT_MZD_PERSIST_DIR, LAST_BOOT_ERROR_FILENAME, MAX_CURL_CONNECT_TIMEOUT_SECS,
    MAX_CURL_MAX_REDIRS, MAX_CURL_MAX_TIME_SECS, MAX_LAST_BOOT_ERROR_BYTES,
    MAX_MANIFEST_ENVELOPE_BYTES, MAX_STAGED_UNCOMPRESSED_BYTES, MAX_STAGED_UPDATE_ZIP_BYTES,
    MAX_STAGED_ZIP_ENTRIES, MAZDA_GEN1_BOARD_ID, MIN_STAGED_UPDATE_FREE_BYTES, MockOtaTransport,
    OTA_SCHEMA_V1, OtaAsset, OtaAssetKind, OtaError, OtaManifest, OtaTransport, OtaVerifyPolicy,
    STAGED_UPDATE_DIRNAME, SignedOtaEnvelope, StagedAsset, StagedBundleReceipt, StagedRelease,
    TrustedKeyring, atomic_write_sync, clear_last_boot_error, read_last_boot_error,
    stage_verified_release_in_ram, stage_zip_update_to_p4, stage_zip_update_to_p4_cancelable,
    stage_zip_update_to_p4_with_min_free, stage_zip_update_to_p4_with_min_free_cancelable,
    validate_https_url, validate_safe_rel_path, verify_signed_envelope,
};
pub use setup_server::{
    ApplyStagedUpdateError, ApplyStagedUpdateFn, COMPANION_MDNS_HOSTNAME, COMPANION_MDNS_URL,
    CONCURRENT_24GHZ_SCAN_FREQS_MHZ, CONCURRENT_CHANNEL_SCAN_TIMEOUT, CONCURRENT_SCAN_PASSES,
    CONCURRENT_SCAN_TIMEOUT, CompanionEvent, CompanionStatusSnapshot, DEDICATED_SCAN_TIMEOUT,
    DEFAULT_CONCURRENT_SCAN_VIF, DEFAULT_SETUP_SERVER_PORT, IW_EXIT_EBUSY, IW_EXIT_ENOENT,
    MDNS_A_RESPONSE_LEN, MDNS_LEGACY_UNICAST_RESPONSE_LEN, MDNS_LEGACY_UNICAST_TTL_SECS,
    MDNS_MULTICAST_V4, MDNS_PORT, MDNS_RECORD_TTL_SECS, MDNS_STARTUP_ANNOUNCE_COUNT,
    MDNS_STARTUP_ANNOUNCE_INTERVAL, MdnsQueryMatch, MdnsResponderHandle, SCAN_ABORT_TIMEOUT,
    ScannedWifiNetwork, SetupServerConfig, SetupServerError, SetupServerHandle,
    UpdateInstallGateFn, WifiScanBackend, WifiScanMode, WifiScanOutcome, WifiScanSecurity,
    WifiScannerFn, build_iw_scan_abort_args, build_iw_scan_args, build_mdns_a_response,
    build_mdns_legacy_unicast_a_response, choose_mdns_reply_target, classify_iw_scan_abort_exit,
    default_setup_bind_addr, format_companion_setup_url, format_companion_sync_age,
    parse_iw_scan_networks, parse_iw_scan_networks_excluding, parse_iw_scan_ssids,
    parse_mdns_query, scan_nearby_networks, scan_nearby_networks_with_backend,
    scan_nearby_networks_with_backend_timeout, scan_nearby_ssids, scan_nearby_ssids_cancelable,
    unescape_iw_ssid,
};
pub use sntp::{
    DEFAULT_SNTP_SERVERS, DEFAULT_SNTP_TOTAL_TIMEOUT, MAX_VALID_UTC_SECS, MIN_VALID_UTC_SECS,
    NTP_TO_UNIX_EPOCH_SECS, SNTP_PACKET_LEN, SntpError, SntpRequestToken, SntpSyncOutcome,
    SntpTime, build_sntp_request, current_wall_clock_unix_secs, is_clock_unsynced,
    parse_sntp_response, query_sntp_addrs, query_sntp_hosts, sync_clock_if_unsynced,
    sync_clock_if_unsynced_with, unix_secs_to_ntp_u32,
};
pub use ssh::{
    DEFAULT_SSH_AUTH_CMD_BIN, DEFAULT_SSH_PORT, DEFAULT_SSH_RUNTIME_DIR, DEFAULT_SSHD_BIN,
    PreparedSshFiles, SshAuthCommandConfig, SshDebugConfig, SshDebugManager, SshError,
    detect_optional_host_certificate, host_certificate_path, render_sshd_config,
    render_sshd_config_with_auth, validate_ssh_listen_ip,
};
pub use ssh_auth::{
    DEFAULT_ALLOW_ONCE_GRACE_SECS, DEFAULT_AUTHORIZE_WINDOW_SECS, DEFAULT_HELPER_READ_TIMEOUT_SECS,
    DEFAULT_SSH_AUTH_SOCK_PATH, SSH_AUTH_SOCK_ENV, SshAuthBroker, SshAuthBrokerConfig,
    SshAuthCliInvocation, SshAuthDecision, SshAuthError, SshAuthPrompt, evaluate_ssh_auth,
    format_cert_authority_line, parse_ssh_auth_cli_args, run_ssh_auth_cli,
};
#[cfg(target_os = "linux")]
pub use wifi::LinuxWifiPlatform;
pub use wifi::{
    CHAIN_STA_FWD, CHAIN_STA_IN, CHAIN_STA_OUT, DEFAULT_AP_IFACE, DEFAULT_CA_BUNDLE_PATH,
    DEFAULT_EROFS_RESOLV_CONF_PATH, DEFAULT_MZD_WIFI_AP_BIN, DEFAULT_MZD_WIFI_AP_SCRIPT,
    DEFAULT_RUNTIME_DIR, DEFAULT_USB_STA_IFACE, DEFAULT_WLAN_IFACE, DEFAULT_WPA_CONF_PATH,
    HomeWifiProfile, MockWifiPlatform, StaFirewallPolicy, StaLease, WifiError, WifiOp,
    WifiPlatform, WifiStaController, build_sta_in_rules, build_sta_out_rules,
    detect_wlan_ifaces_at, enforce_iface_ipv4_only_at, ensure_secure_dir, remove_wpa_config_secure,
    render_erofs_eth0_udhcpc_script, render_erofs_udhcpc_script, resolve_trusted_helper_path,
    select_sta_iface, stop_pidfile, validate_iface_name, write_wpa_config_secure,
};

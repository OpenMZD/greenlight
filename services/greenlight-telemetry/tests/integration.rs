// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end HTTP integration and security regression tests for `greenlight-telemetry`.

use std::fs;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue};
use flate2::Compression;
use flate2::write::GzEncoder;
use greenlight_telemetry::auth::{
    RateLimiter, extract_client_ip, is_trusted_proxy, rate_limit_ip_key,
};
use greenlight_telemetry::build_app;
use greenlight_telemetry::config::Config;
use greenlight_telemetry::storage::BundleMeta;
use greenlight_telemetry::validate::{
    GzipCheckError, day_to_epoch_days, is_valid_bundle_file, is_valid_day, is_valid_uuid_v4,
    unix_secs_to_day_string, validate_gzip_and_scan_summary,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const VALID_UUID_A: &str = "11111111-2222-4333-8444-555555555555";
const VALID_UUID_B: &str = "aaaaaaaa-bbbb-4ccc-9ddd-eeeeeeeeeeee";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "gl-telemetry-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len()].copy_from_slice(nb);
        hdr[100..107].copy_from_slice(b"0000644");
        hdr[108..115].copy_from_slice(b"0000000");
        hdr[116..123].copy_from_slice(b"0000000");
        let size_oct = format!("{:011o}", data.len());
        hdr[124..135].copy_from_slice(size_oct.as_bytes());
        hdr[136..147].copy_from_slice(b"00000000000");
        hdr[148..156].fill(b' ');
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
        let sum_oct = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(sum_oct.as_bytes());
        tar.extend_from_slice(&hdr);
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.resize(tar.len() + pad, 0);
    }
    tar.resize(tar.len() + 1024, 0);

    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar).expect("gzip write");
    enc.finish().expect("gzip finish")
}

async fn spawn_server(config: Config) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let (router, _state) = build_app(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, handle)
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write req");
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if !raw.is_empty() && e.kind() == std::io::ErrorKind::ConnectionReset => {
                // Early HTTP 413/401 closes socket without draining unread request body.
                break;
            }
            Err(e) => panic!("read resp: {e}"),
        }
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header separator");
    let head_str = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status code");
    (status, head_str, raw[split + 4..].to_vec())
}

fn base_config(dir: &TempDir) -> Config {
    Config {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        data_dir: dir.0.clone(),
        max_upload_bytes: 16 * 1024,
        max_storage_bytes: 1024 * 1024,
        retention_days: 30,
        rate_limit_per_hour: 10,
        rate_limit_per_day: 30,
        upload_body_timeout: Duration::from_secs(5),
        read_token: Some("secret-read-token-123".to_string()),
        ingest_token: Some("secret-ingest-token-456".to_string()),
    }
}

#[test]
fn validators_and_calendar_date_math_reject_traversal_and_bad_dates() {
    assert!(is_valid_uuid_v4(VALID_UUID_A));
    assert!(!is_valid_uuid_v4("11111111-2222-4333-8444-55555555555G"));
    assert!(!is_valid_uuid_v4("11111111-2222-1333-8444-555555555555")); // not v4
    assert!(!is_valid_uuid_v4("11111111-2222-4333-0444-555555555555")); // bad variant
    assert!(!is_valid_uuid_v4("11111111-2222-4333-8444-55555555555A")); // uppercase
    assert!(!is_valid_uuid_v4("../../etc/passwd"));

    assert!(is_valid_day("2026-12-29"));
    assert!(is_valid_day("2024-02-29"));
    assert!(!is_valid_day("2025-02-29"));
    assert!(!is_valid_day("../2026-12"));
    assert_eq!(unix_secs_to_day_string(0), "1970-01-01");
    assert_eq!(day_to_epoch_days("1970-01-01"), Some(0));
    assert_eq!(day_to_epoch_days("2024-03-01"), Some(19_783));
    assert_eq!(unix_secs_to_day_string(19_783 * 86_400), "2024-03-01");

    assert!(is_valid_bundle_file("1735491234-0123456789ab.tar.gz"));
    assert!(is_valid_bundle_file("1735491234-abcdef012345.meta.json"));
    assert!(!is_valid_bundle_file("1735491234-ABCDEF012345.tar.gz"));
    assert!(!is_valid_bundle_file("../1735491234-0123456789ab.tar.gz"));
    assert!(!is_valid_bundle_file("1735491234-0123456789ab.txt"));
}

#[tokio::test]
async fn upload_validation_and_rate_limiting_enforce_exact_status_codes() {
    let dir = TempDir::new("upload");
    let mut cfg = base_config(&dir);
    cfg.rate_limit_per_hour = 2;
    cfg.max_upload_bytes = 2048;
    assert!(
        !format!("{cfg:?}").contains("secret-read-token-123")
            && !format!("{cfg:?}").contains("secret-ingest-token-456"),
        "Config Debug must redact tokens"
    );
    let (addr, server) = spawn_server(cfg).await;

    // 1. /healthz -> 200 {"ok":true}
    let (st, _, body) = send_http(addr, "GET", "/healthz", &[], &[]).await;
    assert_eq!(st, 200);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["ok"], true);

    // 2. Missing/wrong INGEST_TOKEN -> 401
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[("X-Greenlight-Device-Id", VALID_UUID_A)],
        b"nope",
    )
    .await;
    assert_eq!(st, 401);

    let auth = ("Authorization", "Bearer secret-ingest-token-456");

    // 3. Invalid device ID / traversal -> 400
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[auth, ("X-Greenlight-Device-Id", "../../etc/passwd")],
        b"nope",
    )
    .await;
    assert_eq!(st, 400);

    // 4. Oversized payload -> 413
    let big = vec![0x1f; 4096];
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[auth, ("X-Greenlight-Device-Id", VALID_UUID_A)],
        &big,
    )
    .await;
    assert_eq!(st, 413);

    // 5. Non-gzip magic -> 415
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[auth, ("X-Greenlight-Device-Id", VALID_UUID_A)],
        b"not-a-gzip-stream",
    )
    .await;
    assert_eq!(st, 415);

    // 6. Corrupt gzip (valid magic, broken deflate) -> 400
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[auth, ("X-Greenlight-Device-Id", VALID_UUID_A)],
        &[0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad, 0xbe, 0xef],
    )
    .await;
    assert_eq!(st, 400);

    // 7. Valid POST + PUT exhaust 2/hour limit; 3rd returns 429
    let gz_a = make_tar_gz(&[("daemon.log", b"drive 1\n")]);
    let (st, _, body) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[
            auth,
            ("X-Greenlight-Device-Id", VALID_UUID_A),
            ("X-Real-IP", "198.51.100.7"),
        ],
        &gz_a,
    )
    .await;
    assert_eq!(st, 201);
    let resp_a: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(resp_a["ok"], true);
    assert_eq!(resp_a["bytes"].as_u64(), Some(gz_a.len() as u64));

    let gz_b = make_tar_gz(&[("daemon.log", b"drive 2\n")]);
    let (st, _, _) = send_http(
        addr,
        "PUT",
        "/v1/upload/drive-02.tar.gz",
        &[
            auth,
            ("X-Greenlight-Device-Id", VALID_UUID_A),
            ("X-Real-IP", "198.51.100.7"),
        ],
        &gz_b,
    )
    .await;
    assert_eq!(st, 201);

    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[
            auth,
            ("X-Greenlight-Device-Id", VALID_UUID_A),
            ("X-Real-IP", "198.51.100.7"),
        ],
        &gz_b,
    )
    .await;
    assert_eq!(st, 429);

    server.abort();
}

#[tokio::test]
async fn authenticated_bundle_listing_download_summary_and_symlink_rejection() {
    let dir = TempDir::new("read");
    let cfg = base_config(&dir);
    let (addr, server) = spawn_server(cfg).await;
    let auth = ("Authorization", "Bearer secret-ingest-token-456");
    let read_auth = ("Authorization", "Bearer secret-read-token-123");

    let gz_a = make_tar_gz(&[
        ("summary.json", br#"{"drive_s":612,"fps_avg":60.0}"#),
        ("daemon.log", b"GREENLIGHT_BOOT ok\n"),
    ]);
    let (st, _, body) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[
            auth,
            ("X-Greenlight-Device-Id", VALID_UUID_A),
            ("X-Greenlight-Version", "2.0.0-rc7"),
        ],
        &gz_a,
    )
    .await;
    assert_eq!(st, 201);
    let resp_a: Value = serde_json::from_slice(&body).expect("json");
    let id_a = resp_a["id"].as_str().expect("id").to_string();
    let day_a = resp_a["day"].as_str().expect("day").to_string();

    // S3-compatible PUT /v1/upload/{device_id}/{filename} works with NO X-Greenlight-Device-Id header
    // and returns ETag + 201 Created; rejects invalid path device_id, traversal filename, and mismatched header.
    let gz_s3 = make_tar_gz(&[("daemon.log", b"s3-parity drive\n")]);
    let (st, hdrs, body) = send_http(
        addr,
        "PUT",
        &format!("/v1/upload/{VALID_UUID_B}/1735491234-2.0.0-rc7.tar.gz"),
        &[auth],
        &gz_s3,
    )
    .await;
    assert_eq!(st, 201);
    assert!(
        hdrs.to_ascii_lowercase().contains("\netag: \""),
        "201 response must include quoted ETag header, got:\n{hdrs}"
    );
    let resp_s3: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(resp_s3["ok"], true);

    // Header/path device_id mismatch -> 400; dot-prefixed/traversal filename -> 400; bad path UUID -> 400
    let (st, _, _) = send_http(
        addr,
        "PUT",
        &format!("/v1/upload/{VALID_UUID_B}/drive.tar.gz"),
        &[auth, ("X-Greenlight-Device-Id", VALID_UUID_A)],
        &gz_s3,
    )
    .await;
    assert_eq!(st, 400);
    let (st, _, _) = send_http(
        addr,
        "PUT",
        &format!("/v1/upload/{VALID_UUID_B}/.hidden.tar.gz"),
        &[auth],
        &gz_s3,
    )
    .await;
    assert_eq!(st, 400);
    let (st, _, _) = send_http(
        addr,
        "PUT",
        "/v1/upload/not-a-uuid/drive.tar.gz",
        &[auth],
        &gz_s3,
    )
    .await;
    assert_eq!(st, 400);

    // Missing/wrong READ_TOKEN -> 401
    let (st, _, _) = send_http(addr, "GET", "/v1/bundles", &[], &[]).await;
    assert_eq!(st, 401);

    // GET /v1/bundles returns metadata including extracted summary.json
    let (st, _, body) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles?device_id={VALID_UUID_A}&limit=10"),
        &[read_auth],
        &[],
    )
    .await;
    assert_eq!(st, 200);
    let list: Vec<BundleMeta> = serde_json::from_slice(&body).expect("list json");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_a);
    assert_eq!(list[0].version.as_deref(), Some("2.0.0-rc7"));
    assert_eq!(
        list[0].summary.as_ref().and_then(|s| s["drive_s"].as_u64()),
        Some(612)
    );

    // Download exact .tar.gz and .meta.json (verify Content-Type and byte identity)
    let (st, hdrs, dl_gz) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles/{day_a}/{VALID_UUID_A}/{id_a}.tar.gz"),
        &[read_auth],
        &[],
    )
    .await;
    assert_eq!(st, 200);
    assert!(hdrs.to_ascii_lowercase().contains("application/gzip"));
    assert_eq!(dl_gz, gz_a);

    let (st, hdrs, dl_meta) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles/{day_a}/{VALID_UUID_A}/{id_a}.meta.json"),
        &[read_auth],
        &[],
    )
    .await;
    assert_eq!(st, 200);
    assert!(hdrs.to_ascii_lowercase().contains("application/json"));
    let parsed_meta: BundleMeta = serde_json::from_slice(&dl_meta).expect("meta");
    assert_eq!(parsed_meta.id, id_a);

    // Invalid path params -> 400; symlink rejected (O_NOFOLLOW -> 404)
    let (st, _, _) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles/{day_a}/{VALID_UUID_A}/evil.txt"),
        &[read_auth],
        &[],
    )
    .await;
    assert_eq!(st, 400);

    let sym_name = "1700000000-abcdef012345.tar.gz";
    let sym_path = dir.0.join(&day_a).join(VALID_UUID_A).join(sym_name);
    symlink("/etc/hosts", &sym_path).expect("create symlink");
    let (st, _, _) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles/{day_a}/{VALID_UUID_A}/{sym_name}"),
        &[read_auth],
        &[],
    )
    .await;
    assert_eq!(st, 404, "O_NOFOLLOW must reject symlinks cleanly");

    server.abort();
}

#[tokio::test]
async fn read_token_unset_fails_closed_with_404_and_quota_and_reaper_enforce_limits() {
    let dir = TempDir::new("quota");
    let mut cfg = base_config(&dir);
    cfg.read_token = None;
    cfg.ingest_token = None;
    let (addr, server) = spawn_server(cfg.clone()).await;

    // READ_TOKEN unset -> GET /v1/bundles* fails closed with 404
    let (st, _, _) = send_http(addr, "GET", "/v1/bundles", &[], &[]).await;
    assert_eq!(st, 404);
    let (st, _, _) = send_http(
        addr,
        "GET",
        &format!("/v1/bundles/2026-12-29/{VALID_UUID_A}/1700000000-0123456789ab.tar.gz"),
        &[],
        &[],
    )
    .await;
    assert_eq!(st, 404);
    server.abort();

    // Direct storage quota FIFO eviction + TTL reaper test
    let gz = make_tar_gz(&[("a.log", &[b'X'; 512])]);
    let single_budget = gz.len() as u64 + 260; // fits 1 bundle (~gz + ~210 B meta), NOT 2
    let store = greenlight_telemetry::storage::Storage::new(dir.0.clone(), single_budget, 30);
    let b1 = store
        .commit_bundle(
            VALID_UUID_A,
            1_700_000_000,
            "1111111111111111111111111111111111111111111111111111111111111111",
            None,
            None,
            gz.clone(),
        )
        .await
        .expect("commit 1");
    let b2 = store
        .commit_bundle(
            VALID_UUID_B,
            1_700_100_000,
            "2222222222222222222222222222222222222222222222222222222222222222",
            None,
            None,
            gz.clone(),
        )
        .await
        .expect("commit 2");
    // Verify 0700 permissions on day_dir
    let day_mode = fs::metadata(dir.0.join(&b2.day))
        .expect("day_dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(day_mode, 0o700);
    let listed = store.list_bundles(None, None, 10).await.expect("list");
    assert_eq!(listed.len(), 1, "FIFO quota eviction must prune oldest");
    assert_eq!(listed[0].id, b2.id);
    assert_ne!(listed[0].id, b1.id);

    // Defense-in-depth: u64::MAX retention_days must never wrap negative and wipe today's data
    let huge_ret_store =
        greenlight_telemetry::storage::Storage::new(dir.0.clone(), 1024 * 1024, u64::MAX);
    assert_eq!(
        huge_ret_store
            .reap_expired(1_700_100_000)
            .await
            .expect("reap"),
        0
    );
    assert_eq!(
        store
            .list_bundles(None, None, 10)
            .await
            .expect("list")
            .len(),
        1
    );

    // TTL reaper removes day folder older than 30 days
    let pruned = store
        .reap_expired(1_700_100_000 + 35 * 86_400)
        .await
        .expect("reap");
    assert_eq!(pruned, 1);
    assert!(
        store
            .list_bundles(None, None, 10)
            .await
            .expect("list")
            .is_empty()
    );
}

#[test]
fn trusted_proxy_x_real_ip_and_gzip_smuggling_and_ustar_prefix_hardening() {
    // 1. Trusted proxy gate & duplicate X-Real-IP fail-closed
    let public_peer: IpAddr = "203.0.113.5".parse().unwrap();
    let local_proxy: IpAddr = "127.0.0.1".parse().unwrap();
    let bridge_proxy: IpAddr = "172.18.0.2".parse().unwrap();
    let mapped_proxy: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
    assert!(!is_trusted_proxy(public_peer));
    assert!(is_trusted_proxy(local_proxy));
    assert!(is_trusted_proxy(bridge_proxy));
    assert!(is_trusted_proxy(mapped_proxy));

    let mut hdrs = HeaderMap::new();
    hdrs.insert("x-real-ip", HeaderValue::from_static("198.51.100.99"));
    assert_eq!(
        extract_client_ip(&hdrs, public_peer),
        public_peer,
        "Untrusted public peer must NOT spoof X-Real-IP"
    );
    assert_eq!(
        extract_client_ip(&hdrs, local_proxy),
        "198.51.100.99".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        extract_client_ip(&hdrs, bridge_proxy),
        "198.51.100.99".parse::<IpAddr>().unwrap()
    );
    // Duplicate X-Real-IP headers fail closed to peer_ip
    hdrs.append("x-real-ip", HeaderValue::from_static("198.51.100.100"));
    assert_eq!(extract_client_ip(&hdrs, local_proxy), local_proxy);

    // 2. Trailing unvalidated bytes after gzip member (both small < 8 KiB and large > 16 KiB) rejected
    let valid_gz = make_tar_gz(&[("summary.json", br#"{"ok":1}"#)]);
    assert!(validate_gzip_and_scan_summary(&valid_gz).is_ok());

    let mut smuggled_small = valid_gz.clone();
    smuggled_small.extend_from_slice(b"SMUGGLED_GARBAGE");
    assert!(matches!(
        validate_gzip_and_scan_summary(&smuggled_small),
        Err(GzipCheckError::CorruptGzip(_))
    ));

    let mut smuggled_large = valid_gz.clone();
    smuggled_large.extend_from_slice(&vec![b'Z'; 20_000]);
    assert!(matches!(
        validate_gzip_and_scan_summary(&smuggled_large),
        Err(GzipCheckError::CorruptGzip(_))
    ));

    // Concatenated second gzip member also rejected
    let mut multi_member = valid_gz.clone();
    multi_member.extend_from_slice(&valid_gz);
    assert!(matches!(
        validate_gzip_and_scan_summary(&multi_member),
        Err(GzipCheckError::CorruptGzip(_))
    ));

    // 3. USTAR prefix="subdir" + name="summary.json" must NOT match top-level summary.json
    let mut tar = vec![0u8; 2048];
    let body = br#"{"spoofed":true}"#;
    tar[..12].copy_from_slice(b"summary.json");
    tar[100..107].copy_from_slice(b"0000644");
    tar[108..115].copy_from_slice(b"0000000");
    tar[116..123].copy_from_slice(b"0000000");
    tar[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
    tar[136..147].copy_from_slice(b"00000000000");
    tar[148..156].fill(b' ');
    tar[156] = b'0';
    tar[257..263].copy_from_slice(b"ustar\0");
    tar[263..265].copy_from_slice(b"00");
    tar[345..351].copy_from_slice(b"subdir");
    let sum: u32 = tar[..512].iter().map(|&b| u32::from(b)).sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar[512..512 + body.len()].copy_from_slice(body);
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar).expect("gz write");
    let prefixed_gz = enc.finish().expect("gz finish");
    assert_eq!(
        validate_gzip_and_scan_summary(&prefixed_gz).expect("valid tar.gz"),
        None,
        "USTAR prefixed subdir/summary.json must not match top-level summary.json"
    );
}

#[tokio::test]
async fn upload_concurrency_cap_503_and_slowloris_body_timeout_408_and_descending_list() {
    let dir = TempDir::new("limits");
    let mut cfg = base_config(&dir);
    cfg.upload_body_timeout = Duration::from_millis(150);
    let (router, state) = build_app(cfg);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let auth = ("Authorization", "Bearer secret-ingest-token-456");

    // 1. Slowloris client declaring Content-Length: 1000 but stalling -> 408 Request Timeout
    let mut slow = TcpStream::connect(addr).await.expect("connect");
    let mut partial_req = format!(
        "POST /v1/upload HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer secret-ingest-token-456\r\nX-Greenlight-Device-Id: {VALID_UUID_A}\r\nContent-Length: 1000\r\n\r\n"
    )
    .into_bytes();
    partial_req.extend_from_slice(&[0x1f, 0x8b]);
    slow.write_all(&partial_req).await.expect("write partial");
    let mut resp_buf = Vec::new();
    let _ = slow.read_to_end(&mut resp_buf).await;
    let resp_head = String::from_utf8_lossy(&resp_buf);
    assert!(
        resp_head.starts_with("HTTP/1.1 408"),
        "Stalled body must return 408 Request Timeout, got:\n{resp_head}"
    );

    // 2. Exhausting upload semaphore causes immediate 503 Service Unavailable without buffering
    let _held = state
        .upload_sem
        .acquire_many(greenlight_telemetry::routes::MAX_CONCURRENT_UPLOADS as u32)
        .await
        .expect("acquire all");
    let gz = make_tar_gz(&[("a.log", b"hi")]);
    let (st, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload",
        &[auth, ("X-Greenlight-Device-Id", VALID_UUID_A)],
        &gz,
    )
    .await;
    assert_eq!(st, 503);
    drop(_held);

    // 3. Descending day scan + since/limit bounds in list_bundles()
    for (i, ts) in [1_700_000_000u64, 1_700_100_000, 1_700_200_000]
        .iter()
        .enumerate()
    {
        state
            .storage
            .commit_bundle(
                VALID_UUID_A,
                *ts,
                &format!("{i:064x}"),
                None,
                None,
                gz.clone(),
            )
            .await
            .expect("commit");
    }
    let top2 = state
        .storage
        .list_bundles(Some(1_700_050_000), Some(VALID_UUID_A), 2)
        .await
        .expect("list");
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].received_unix_s, 1_700_200_000);
    assert_eq!(top2[1].received_unix_s, 1_700_100_000);

    server.abort();
}

#[tokio::test]
async fn ipv6_slash64_rate_limit_trailing_slash_download_headers_and_healthcheck_cli() {
    // 1. Pure IPv6 /64 prefix bucketing + IPv4-mapped unwrapping across upload, bad_upload, auth
    let v6_a: IpAddr = "2001:db8:abcd:1234::1".parse().unwrap();
    let v6_b: IpAddr = "2001:db8:abcd:1234:dead:beef:cafe:b".parse().unwrap();
    let v6_other: IpAddr = "2001:db8:abcd:1235::1".parse().unwrap();
    let v4: IpAddr = "198.51.100.7".parse().unwrap();
    let v4_mapped: IpAddr = "::ffff:198.51.100.7".parse().unwrap();
    let v4_mapped_other: IpAddr = "::ffff:198.51.100.8".parse().unwrap();

    assert_eq!(rate_limit_ip_key(v6_a), "2001:db8:abcd:1234::/64");
    assert_eq!(rate_limit_ip_key(v6_a), rate_limit_ip_key(v6_b));
    assert_ne!(rate_limit_ip_key(v6_a), rate_limit_ip_key(v6_other));
    assert_eq!(rate_limit_ip_key(v4_mapped), "198.51.100.7");
    assert_eq!(rate_limit_ip_key(v4_mapped), rate_limit_ip_key(v4));
    assert_ne!(
        rate_limit_ip_key(v4_mapped),
        rate_limit_ip_key(v4_mapped_other)
    );

    // Verify auth_fail_by_ip and bad_upload_by_ip also share the /64 bucket.
    let rl = RateLimiter::new(10, 30);
    for i in 1u16..=30 {
        let ip: IpAddr = format!("2001:db8:abcd:1234::{i:x}").parse().unwrap();
        rl.record_auth_failure(ip);
    }
    assert!(rl.is_auth_limited("2001:db8:abcd:1234::ff".parse().unwrap()));
    assert!(!rl.is_auth_limited(v6_other));

    for i in 1u16..=60 {
        let ip: IpAddr = format!("2001:db8:abcd:5678::{i:x}").parse().unwrap();
        rl.record_bad_upload(ip);
    }
    assert!(rl.is_upload_limited("2001:db8:abcd:5678::fe".parse().unwrap(), VALID_UUID_A));
    assert!(!rl.is_upload_limited(v6_other, VALID_UUID_A));

    // 2. End-to-end HTTP test: 11 uploads rotating 2001:db8:abcd:1234::1..::b with distinct
    //    device UUIDs hit 429 on the 11th; a different /64 still succeeds (201).
    let dir = TempDir::new("ipv6-hc");
    let mut cfg = base_config(&dir);
    cfg.rate_limit_per_hour = 10;
    cfg.rate_limit_per_day = 30;
    let (router, _state) = build_app(cfg);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let ingest_auth = ("Authorization", "Bearer secret-ingest-token-456");
    let read_auth = ("Authorization", "Bearer secret-read-token-123");
    let gz = make_tar_gz(&[("summary.json", br#"{"ok":true}"#)]);

    let mut last_id = String::new();
    let mut last_day = String::new();
    let mut last_dev = String::new();
    for i in 1u8..=11 {
        let ip = format!("2001:db8:abcd:1234::{i:x}");
        let dev = format!("11111111-2222-4333-8444-5555555555{i:02x}");
        // Exercise trailing-slash POST /v1/upload/ on upload #1, standard /v1/upload on rest.
        let path = if i == 1 { "/v1/upload/" } else { "/v1/upload" };
        let (st, hdrs, body) = send_http(
            addr,
            "POST",
            path,
            &[
                ingest_auth,
                ("X-Greenlight-Device-Id", &dev),
                ("X-Real-IP", &ip),
            ],
            &gz,
        )
        .await;
        if i <= 10 {
            assert_eq!(st, 201, "upload #{i} from {ip} on {path} must succeed");
            assert!(
                hdrs.to_ascii_lowercase().contains("\netag: \""),
                "missing quoted ETag on upload #{i}"
            );
            let parsed: Value = serde_json::from_slice(&body).expect("json");
            last_id = parsed["id"].as_str().unwrap().to_string();
            last_day = parsed["day"].as_str().unwrap().to_string();
            last_dev = dev;
        } else {
            assert_eq!(
                st, 429,
                "11th upload rotating within same IPv6 /64 must return 429"
            );
        }
    }

    // 12th upload from a distinct IPv6 /64 and fresh device UUID succeeds (proves /64 scoping).
    let (st_other, _, _) = send_http(
        addr,
        "POST",
        "/v1/upload/",
        &[
            ingest_auth,
            ("X-Greenlight-Device-Id", VALID_UUID_B),
            ("X-Real-IP", "2001:db8:abcd:1235::1"),
        ],
        &gz,
    )
    .await;
    assert_eq!(st_other, 201);

    // 3. GET /v1/bundles/{day}/{device_id}/{file} sets Content-Disposition + Cache-Control: no-store
    for suffix in ["tar.gz", "meta.json"] {
        let fname = format!("{last_id}.{suffix}");
        let dl_path = format!("/v1/bundles/{last_day}/{last_dev}/{fname}");
        let (st_dl, hdrs_dl, _) = send_http(addr, "GET", &dl_path, &[read_auth], &[]).await;
        assert_eq!(st_dl, 200);
        let lower = hdrs_dl.to_ascii_lowercase();
        let want_disp = format!("content-disposition: attachment; filename=\"{fname}\"");
        assert!(
            lower.contains(&want_disp),
            "missing `{want_disp}` in headers:\n{hdrs_dl}"
        );
        assert!(
            lower.contains("cache-control: no-store"),
            "missing `cache-control: no-store` in headers:\n{hdrs_dl}"
        );
    }

    // 4. Native `--healthcheck` CLI exits 0 against live server and exits 1 when unreachable.
    //    Run the child process in `spawn_blocking` so the single-threaded test runtime serves `/healthz`.
    let bin = env!("CARGO_BIN_EXE_greenlight-telemetry").to_string();
    let live_addr_str = addr.to_string();
    let bin_live = bin.clone();
    let ok_status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(&bin_live)
            .arg("--healthcheck")
            .env("LISTEN_ADDR", &live_addr_str)
            .status()
            .expect("spawn --healthcheck live")
    })
    .await
    .expect("join live healthcheck");
    assert_eq!(ok_status.code(), Some(0));

    server.abort();
    // Bind and drop an ephemeral port so nothing is listening on it.
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind dead");
    let dead_addr = dead_listener.local_addr().expect("dead addr");
    drop(dead_listener);

    let dead_addr_str = dead_addr.to_string();
    let fail_status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(&bin)
            .arg("--healthcheck")
            .env("LISTEN_ADDR", &dead_addr_str)
            .status()
            .expect("spawn --healthcheck dead")
    })
    .await
    .expect("join dead healthcheck");
    assert_eq!(fail_status.code(), Some(1));
}

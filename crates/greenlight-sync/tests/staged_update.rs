// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted regression tests for atomic single-file `.mzd` Two-Stage `p4` update staging,
//! upfront `p4` free-space math, stale temp cleanup, Stage 2 `last-boot-error.txt` read/clear,
//! and Companion HTTP `/api/update` + `/api/clear-boot-error`.

use greenlight_sync::{
    ApplyStagedUpdateError, CompanionStatusSnapshot, ESTIMATED_UNCOMPRESSED_OS_RATIO,
    LAST_BOOT_ERROR_FILENAME, MAX_LAST_BOOT_ERROR_BYTES, MAX_STAGED_UPDATE_MZD_BYTES,
    MZD_ZIP_MAGIC, OtaError, STAGED_UPDATE_FILENAME, STAGED_UPDATE_SPACE_MARGIN_BYTES,
    STAGED_UPDATE_TMP_PREFIX, SetupServerConfig, SetupServerHandle, clear_last_boot_error,
    read_last_boot_error, required_p4_free_bytes_for_mzd, stage_mzd_update_to_p4_with_options,
};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("gl-staged-mzd-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_mzd_stub(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(MZD_ZIP_MAGIC.len() + payload.len());
    out.extend_from_slice(&MZD_ZIP_MAGIC);
    out.extend_from_slice(payload);
    out
}

fn write_mzd(dir: &Path, name: &str, payload: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, build_mzd_stub(payload)).unwrap();
    p
}

fn http_send(addr: SocketAddr, raw: &[u8]) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = stream.write_all(raw);
    let _ = stream.flush();
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn required_p4_free_space_math_accounts_for_mzd_uncompressed_os_and_margin() {
    const MIB: u64 = 1024 * 1024;
    assert_eq!(ESTIMATED_UNCOMPRESSED_OS_RATIO, 3);
    assert_eq!(STAGED_UPDATE_SPACE_MARGIN_BYTES, 32 * MIB);

    // 40 MiB .mzd -> 40 MiB staged + 120 MiB estimated uncompressed os.next + 32 MiB margin = 192 MiB.
    assert_eq!(required_p4_free_bytes_for_mzd(40 * MIB), 192 * MIB);
    // 55 MiB .mzd -> 55 + 165 + 32 = 252 MiB.
    assert_eq!(required_p4_free_bytes_for_mzd(55 * MIB), 252 * MIB);
    // 0 bytes still requires the 32 MiB margin.
    assert_eq!(required_p4_free_bytes_for_mzd(0), 32 * MIB);
    // Overflow saturates cleanly instead of wrapping.
    assert_eq!(required_p4_free_bytes_for_mzd(u64::MAX), u64::MAX);

    let err = OtaError::InsufficientSpace {
        available_bytes: 140 * MIB,
        required_bytes: 192 * MIB,
    };
    let msg = err.to_string();
    assert!(msg.contains("140 MB available"));
    assert!(msg.contains("192 MB needed"));
    assert!(msg.contains("USB"));
}

#[test]
fn stage_mzd_reclaims_stale_temps_and_replaces_staged_file_atomically() {
    let td = TempDir::new("stage-file");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();
    fs::write(
        persist.join(format!("{STAGED_UPDATE_TMP_PREFIX}999.1")),
        b"interrupted-upload",
    )
    .unwrap();
    fs::write(persist.join(STAGED_UPDATE_FILENAME), b"stale-old-bundle").unwrap();

    // 1. Stage v1 .mzd (larger than 64 KiB stream chunk to cover multi-chunk copy).
    let payload_v1: Vec<u8> = (0..140_000u32).map(|i| (i & 0xff) as u8).collect();
    let mzd_v1 = write_mzd(td.path(), "greenlight-2.0.0.mzd", &payload_v1);
    let r1 = stage_mzd_update_to_p4_with_options(&mzd_v1, &persist, Some(0), None).unwrap();
    assert_eq!(r1.staged_path, persist.join(STAGED_UPDATE_FILENAME));
    assert_eq!(r1.total_bytes, (4 + payload_v1.len()) as u64);
    assert!(
        !persist
            .join(format!("{STAGED_UPDATE_TMP_PREFIX}999.1"))
            .exists()
    );
    assert_eq!(
        fs::read(&r1.staged_path).unwrap(),
        build_mzd_stub(&payload_v1)
    );
    assert_eq!(
        fs::metadata(&r1.staged_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 2. Staging v2 atomically replaces prior staged-update.mzd.
    let mzd_v2 = write_mzd(td.path(), "greenlight-2.0.1.mzd", b"MZD-V2-PAYLOAD");
    let r2 = stage_mzd_update_to_p4_with_options(&mzd_v2, &persist, Some(0), None).unwrap();
    assert_eq!(r2.staged_path, persist.join(STAGED_UPDATE_FILENAME));
    assert_eq!(
        fs::read(&r2.staged_path).unwrap(),
        build_mzd_stub(b"MZD-V2-PAYLOAD")
    );
}

#[test]
fn stage_mzd_rejects_bad_magic_symlinks_dirs_oversize_space_and_cancel() {
    let td = TempDir::new("reject");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    // Bad magic rejected fail-closed.
    let bad_magic = td.path().join("not-mzd.mzd");
    fs::write(&bad_magic, b"NOTAZIP1234").unwrap();
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&bad_magic, &persist, Some(0), None),
        Err(OtaError::InvalidBundle(_))
    ));

    // Tiny < 4-byte file rejected.
    let tiny = td.path().join("tiny.mzd");
    fs::write(&tiny, b"PK").unwrap();
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&tiny, &persist, Some(0), None),
        Err(OtaError::InvalidBundle(_))
    ));

    // Symlink source rejected fail-closed (O_NOFOLLOW).
    let ok_mzd = write_mzd(td.path(), "ok.mzd", b"VALID-MZD");
    let sym_src = td.path().join("sym.mzd");
    symlink(&ok_mzd, &sym_src).unwrap();
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&sym_src, &persist, Some(0), None),
        Err(OtaError::UnsafePath(_))
    ));

    // Symlink at destination staged-update.mzd refused fail-closed.
    let victim = td.path().join("victim.bin");
    fs::write(&victim, b"do-not-touch").unwrap();
    symlink(&victim, persist.join(STAGED_UPDATE_FILENAME)).unwrap();
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&ok_mzd, &persist, Some(0), None),
        Err(OtaError::UnsafePath(_))
    ));
    assert_eq!(fs::read(&victim).unwrap(), b"do-not-touch");
    fs::remove_file(persist.join(STAGED_UPDATE_FILENAME)).unwrap();

    // Directory at destination staged-update.mzd refused fail-closed.
    fs::create_dir_all(persist.join(STAGED_UPDATE_FILENAME)).unwrap();
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&ok_mzd, &persist, Some(0), None),
        Err(OtaError::UnsafePath(_))
    ));
    fs::remove_dir_all(persist.join(STAGED_UPDATE_FILENAME)).unwrap();

    // Insufficient space rejected upfront before writing to p4.
    assert!(matches!(
        stage_mzd_update_to_p4_with_options(&ok_mzd, &persist, Some(u64::MAX / 2), None),
        Err(OtaError::InsufficientSpace { .. })
    ));
    assert!(!persist.join(STAGED_UPDATE_FILENAME).exists());

    // Cooperative cancel aborts immediately.
    let cancel = AtomicBool::new(true);
    assert_eq!(
        stage_mzd_update_to_p4_with_options(&ok_mzd, &persist, Some(0), Some(&cancel)),
        Err(OtaError::Cancelled)
    );
}

#[test]
fn last_boot_error_read_clear_and_symlink_guards() {
    let td = TempDir::new("booterr");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    assert_eq!(read_last_boot_error(&persist).unwrap(), None);
    assert!(!clear_last_boot_error(&persist).unwrap());

    // Bounded to MAX_LAST_BOOT_ERROR_BYTES (4 KiB).
    let oversized = format!("error_code=E_VERIFY\nerror_detail={}", "A".repeat(6000));
    fs::write(persist.join(LAST_BOOT_ERROR_FILENAME), &oversized).unwrap();
    let read = read_last_boot_error(&persist).unwrap().unwrap();
    assert_eq!(read.len(), MAX_LAST_BOOT_ERROR_BYTES);
    assert!(read.starts_with("error_code=E_VERIFY"));

    assert!(clear_last_boot_error(&persist).unwrap());
    assert_eq!(read_last_boot_error(&persist).unwrap(), None);

    // Symlink target refused by both read and clear.
    let secret = td.path().join("secret.txt");
    fs::write(&secret, "do-not-read").unwrap();
    symlink(&secret, persist.join(LAST_BOOT_ERROR_FILENAME)).unwrap();
    assert!(matches!(
        read_last_boot_error(&persist),
        Err(OtaError::UnsafePath(_))
    ));
    assert!(matches!(
        clear_last_boot_error(&persist),
        Err(OtaError::UnsafePath(_))
    ));
    assert!(secret.exists());
}

#[test]
fn companion_http_update_rejects_bad_magic_on_first_4_bytes_without_draining_body() {
    let td = TempDir::new("http-bad-magic-stream");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    let cfg = SetupServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        mzd_persist_dir: Some(persist.clone()),
        min_update_free_bytes: Some(0),
        status: CompanionStatusSnapshot {
            can_install_update: true,
            ..CompanionStatusSnapshot::default()
        },
        on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
        ..SetupServerConfig::default()
    };
    let srv = SetupServerHandle::start(cfg, None).unwrap();
    let addr = srv.bind_addr();

    // Send a 1 MiB declared upload whose first 4 bytes are not `PK\x03\x04` (even split across
    // writes) without ever sending the remaining ~1 MiB; server must abort immediately with 400
    // and leave zero temp or staged files on p4.
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let head = format!(
        "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\nPK"
    );
    s.write_all(head.as_bytes()).unwrap();
    s.flush().unwrap();
    s.write_all(b"\x03\x99rest").unwrap();
    s.flush().unwrap();

    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let text = String::from_utf8_lossy(&resp);
    assert!(
        text.starts_with("HTTP/1.1 400 "),
        "expected immediate 400 on bad streamed magic, got: {text}"
    );
    assert!(!persist.join(STAGED_UPDATE_FILENAME).exists());
    assert_eq!(fs::read_dir(&persist).unwrap().count(), 0);

    srv.shutdown();
}

#[test]
fn companion_http_update_stages_single_mzd_reclaims_temps_enforces_sync_trigger_and_space() {
    let td = TempDir::new("http-upd");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();
    fs::write(
        persist.join(LAST_BOOT_ERROR_FILENAME),
        "error_code=E_HASH\nerror_detail=SHA-256 mismatch\n",
    )
    .unwrap();
    // Stale upload temp file + leftover staged-update.mzd must both be reclaimed upfront before statvfs.
    File::create(persist.join(format!("{STAGED_UPDATE_TMP_PREFIX}999.1"))).unwrap();
    fs::write(persist.join(STAGED_UPDATE_FILENAME), b"old-failed-mzd").unwrap();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<Result<(), ApplyStagedUpdateError>>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

    let expected_staged = persist.join(STAGED_UPDATE_FILENAME);
    let cfg = SetupServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        mzd_persist_dir: Some(persist.clone()),
        min_update_free_bytes: Some(0),
        status: CompanionStatusSnapshot {
            can_install_update: true,
            ..CompanionStatusSnapshot::default()
        },
        on_apply_staged_update: Some(Arc::new(move |receipt| {
            assert_eq!(receipt.staged_path, expected_staged);
            let _ = entered_tx.send(());
            release_rx.lock().unwrap().recv().unwrap()
        })),
        ..SetupServerConfig::default()
    };
    let srv = SetupServerHandle::start(cfg, None).unwrap();
    let addr = srv.bind_addr();

    // 1. GET / serves Companion UI with .mzd picker; GET /api/state surfaces
    //    last_boot_error + can_install_update; POST /api/clear-boot-error clears it.
    let (st_ui, ui_html) = http_send(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_ui, 200);
    assert!(ui_html.contains("accept=\".mzd,application/octet-stream\""));
    assert!(ui_html.contains("Install System Update (.mzd)"));

    let (st, body) = http_send(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
    );
    assert_eq!(st, 200);
    assert!(body.contains("\"can_install_update\":true"));
    assert!(body.contains("E_HASH"));

    let (st, body) = http_send(
        addr,
        format!(
            "POST /api/clear-boot-error HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    );
    assert_eq!(st, 200);
    assert!(body.contains("\"last_boot_error\":null"));
    assert!(!persist.join(LAST_BOOT_ERROR_FILENAME).exists());

    // 2. Wrong Content-Type -> 415; cross-origin -> 403; bad magic -> 400 (with zero stranded file).
    let (st, _) = http_send(
        addr,
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nExpect: 100-continue\r\nContent-Length: 8\r\nConnection: close\r\n\r\nhi123456"
        )
        .as_bytes(),
    );
    assert_eq!(st, 415);

    let (st, _) = http_send(
        addr,
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://evil.example\r\nContent-Type: application/octet-stream\r\nContent-Length: 8\r\nConnection: close\r\n\r\nPK\x03\x041234"
        )
        .as_bytes(),
    );
    assert_eq!(st, 403);

    let (st_bad, _) = http_send(
        addr,
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: 8\r\nConnection: close\r\n\r\nNOT_MZD!"
        )
        .as_bytes(),
    );
    assert_eq!(st_bad, 400);
    assert!(!persist.join(STAGED_UPDATE_FILENAME).exists());

    // 3. Valid POST /api/update stages staged-update.mzd atomically & blocks until trigger responds.
    let mzd_bytes = build_mzd_stub(b"GREENLIGHT-MZD-V2");
    let mut raw_req = format!(
        "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        mzd_bytes.len()
    )
    .into_bytes();
    raw_req.extend_from_slice(&mzd_bytes);

    let req_clone = raw_req.clone();
    let t1 = thread::spawn(move || http_send(addr, &req_clone));
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();

    // Concurrent upload while first is awaiting Layer-1 verification -> 409 Conflict.
    let (st_busy, _) = http_send(addr, &raw_req);
    assert_eq!(st_busy, 409);

    release_tx.send(Ok(())).unwrap();
    let (st_ok, body_ok) = t1.join().unwrap();
    assert_eq!(st_ok, 200);
    assert!(body_ok.contains("\"ok\":true"));
    assert!(body_ok.contains("\"rebooting\":true"));
    assert!(
        !persist
            .join(format!("{STAGED_UPDATE_TMP_PREFIX}999.1"))
            .exists()
    );
    assert_eq!(
        fs::read(persist.join(STAGED_UPDATE_FILENAME)).unwrap(),
        mzd_bytes
    );

    // 4. Trigger rejection surfaces HTTP 409 AND removes staged-update.mzd so failed bundles never strand space.
    release_tx
        .send(Err(ApplyStagedUpdateError::Unavailable(
            "bundle hash mismatch".to_string(),
        )))
        .unwrap();
    let (st_rej, body_rej) = http_send(addr, &raw_req);
    assert_eq!(st_rej, 409);
    assert!(body_rej.contains("bundle hash mismatch"));
    assert!(
        !persist.join(STAGED_UPDATE_FILENAME).exists(),
        "rejected upload must remove staged-update.mzd on p4"
    );

    srv.shutdown();

    // 5. Leftover staged-update.mzd is reclaimed upfront even when statvfs subsequently rejects (507)
    //    with a calm actionable error message.
    fs::write(persist.join(STAGED_UPDATE_FILENAME), b"stale").unwrap();
    let tight_cfg = SetupServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        mzd_persist_dir: Some(persist.clone()),
        min_update_free_bytes: Some(u64::MAX / 2),
        status: CompanionStatusSnapshot {
            can_install_update: true,
            ..CompanionStatusSnapshot::default()
        },
        on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
        ..SetupServerConfig::default()
    };
    let tight_srv = SetupServerHandle::start(tight_cfg, None).unwrap();
    let tight_addr = tight_srv.bind_addr();
    let mut tight_req = format!(
        "POST /api/update HTTP/1.1\r\nHost: {tight_addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        mzd_bytes.len()
    )
    .into_bytes();
    tight_req.extend_from_slice(&mzd_bytes);
    let (st_507, body_507) = http_send(tight_addr, &tight_req);
    assert_eq!(st_507, 507);
    assert!(body_507.contains("Not enough free space"));
    assert!(body_507.contains("USB"));
    assert!(
        !persist.join(STAGED_UPDATE_FILENAME).exists(),
        "upfront reclaim must delete leftover staged-update.mzd before statvfs check"
    );
    tight_srv.shutdown();
}

#[test]
fn companion_http_update_handles_expect_100_continue_only_after_validation() {
    let td = TempDir::new("http-expect-100");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();
    let mzd_bytes = build_mzd_stub(b"GREENLIGHT-MZD-100-CONTINUE");

    let exp_cfg = SetupServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        mzd_persist_dir: Some(persist),
        min_update_free_bytes: Some(0),
        status: CompanionStatusSnapshot {
            can_install_update: true,
            ..CompanionStatusSnapshot::default()
        },
        on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
        ..SetupServerConfig::default()
    };
    let exp_srv = SetupServerHandle::start(exp_cfg, None).unwrap();
    let exp_addr = exp_srv.bind_addr();

    let mut s = TcpStream::connect(exp_addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {exp_addr}\r\nContent-Type: application/octet-stream\r\nExpect: 100-continue\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            mzd_bytes.len()
        )
        .as_bytes(),
    )
    .unwrap();
    s.flush().unwrap();
    let mut interim = [0u8; 256];
    let n = s.read(&mut interim).unwrap();
    let interim_str = String::from_utf8_lossy(&interim[..n]);
    assert!(
        interim_str.starts_with("HTTP/1.1 100"),
        "expected 100 Continue interim response, got {interim_str:?}"
    );
    s.write_all(&mzd_bytes).unwrap();
    s.flush().unwrap();
    let mut final_buf = Vec::new();
    let _ = s.read_to_end(&mut final_buf);
    let final_str = String::from_utf8_lossy(&final_buf);
    assert!(
        final_str.starts_with("HTTP/1.1 200 OK") && final_str.contains("\"rebooting\":true"),
        "expected 200 OK after 100 Continue body stream, got {final_str:?}"
    );
    exp_srv.shutdown();
}

#[test]
fn companion_http_update_stalled_body_shuts_down_promptly() {
    let td = TempDir::new("http-stalled");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            mzd_persist_dir: Some(persist.clone()),
            min_update_free_bytes: Some(0),
            status: CompanionStatusSnapshot {
                can_install_update: true,
                ..CompanionStatusSnapshot::default()
            },
            on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    let mut stalled = TcpStream::connect(addr).unwrap();
    stalled
        .write_all(
            format!(
                "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: 1048576\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    stalled.write_all(&build_mzd_stub(&[0x50u8; 60])).unwrap();
    stalled.flush().unwrap();

    let wait_start = Instant::now();
    let has_tmp = || {
        fs::read_dir(&persist).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(STAGED_UPDATE_TMP_PREFIX)
        })
    };
    while !has_tmp() && wait_start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        has_tmp(),
        "expected in-flight upload temp file before shutdown"
    );

    let t_shut = Instant::now();
    srv.shutdown();
    assert!(
        t_shut.elapsed() < Duration::from_millis(500),
        "shutdown stalled on in-flight /api/update body: {:?}",
        t_shut.elapsed()
    );
    assert!(
        !has_tmp(),
        "aborted upload must clean up {STAGED_UPDATE_TMP_PREFIX}* on shutdown"
    );
    drop(stalled);
}

fn send_expect_headers_keep_open(addr: SocketAddr, req: &str) -> (TcpStream, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    s.flush().unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    (s, String::from_utf8_lossy(&buf).into_owned())
}

#[test]
fn companion_http_update_expect_100_continue_rejections_never_hang_shutdown() {
    let td = TempDir::new("http-expect-rej");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    let srv_ok = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            mzd_persist_dir: Some(persist.clone()),
            min_update_free_bytes: Some(0),
            status: CompanionStatusSnapshot {
                can_install_update: true,
                ..CompanionStatusSnapshot::default()
            },
            on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr_ok = srv_ok.bind_addr();

    let (s415, r415) = send_expect_headers_keep_open(
        addr_ok,
        &format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr_ok}\r\nContent-Type: text/plain\r\nExpect: 100-continue\r\nContent-Length: 1024\r\n\r\n"
        ),
    );
    assert!(
        r415.starts_with("HTTP/1.1 415"),
        "expected 415, got {r415:?}"
    );
    assert!(!r415.contains("100 Continue"));
    assert!(r415.to_ascii_lowercase().contains("connection: close"));

    let oversize = MAX_STAGED_UPDATE_MZD_BYTES + 1;
    let (s413, r413) = send_expect_headers_keep_open(
        addr_ok,
        &format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr_ok}\r\nContent-Type: application/octet-stream\r\nExpect: 100-continue\r\nContent-Length: {oversize}\r\n\r\n"
        ),
    );
    assert!(
        r413.starts_with("HTTP/1.1 413"),
        "expected 413, got {r413:?}"
    );
    assert!(!r413.contains("100 Continue"));
    assert!(r413.to_ascii_lowercase().contains("connection: close"));

    let t_shut_ok = Instant::now();
    srv_ok.shutdown();
    assert!(
        t_shut_ok.elapsed() < Duration::from_millis(500),
        "shutdown stalled after rejected Expect: 100-continue (415/413): {:?}",
        t_shut_ok.elapsed()
    );
    drop((s415, s413));

    // Also cover 409 Conflict (update unavailable) with persistent Expect: 100-continue socket held open.
    let srv_unavail = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            mzd_persist_dir: Some(persist),
            min_update_free_bytes: Some(0),
            status: CompanionStatusSnapshot {
                can_install_update: false,
                install_update_reason: Some("Park vehicle to install updates".to_string()),
                ..CompanionStatusSnapshot::default()
            },
            on_apply_staged_update: Some(Arc::new(|_| Ok(()))),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr_unavail = srv_unavail.bind_addr();

    let (s409, r409) = send_expect_headers_keep_open(
        addr_unavail,
        &format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr_unavail}\r\nContent-Type: application/octet-stream\r\nExpect: 100-continue\r\nContent-Length: 1024\r\n\r\n"
        ),
    );
    assert!(
        r409.starts_with("HTTP/1.1 409"),
        "expected 409, got {r409:?}"
    );
    assert!(!r409.contains("100 Continue"));
    assert!(r409.to_ascii_lowercase().contains("connection: close"));

    let t_shut_unavail = Instant::now();
    srv_unavail.shutdown();
    assert!(
        t_shut_unavail.elapsed() < Duration::from_millis(500),
        "shutdown stalled after rejected Expect: 100-continue (409): {:?}",
        t_shut_unavail.elapsed()
    );
    drop(s409);
}

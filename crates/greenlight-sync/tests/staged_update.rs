// SPDX-License-Identifier: GPL-3.0-or-later
//! Targeted regression tests for Two-Stage `p4` `.zip` update extraction, stale temp cleanup,
//! Stage 2 `last-boot-error.txt` read/clear, and Companion HTTP `/api/update` + `/api/clear-boot-error`.

use greenlight_sync::{
    ApplyStagedUpdateError, CompanionStatusSnapshot, LAST_BOOT_ERROR_FILENAME,
    MAX_LAST_BOOT_ERROR_BYTES, MAX_STAGED_ZIP_ENTRIES, OtaError, STAGED_UPDATE_DIRNAME,
    SetupServerConfig, SetupServerHandle, clear_last_boot_error, read_last_boot_error,
    stage_zip_update_to_p4_with_min_free, stage_zip_update_to_p4_with_min_free_cancelable,
};
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("gl-staged-zip-{tag}-{}-{seq}", std::process::id()));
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

fn build_zip_bytes(entries: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        for (name, data, unix_mode) in entries {
            let mut opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            if let Some(m) = unix_mode {
                opts = opts.external_attributes(m << 16);
            }
            if name.ends_with('/') {
                zw.add_directory(*name, opts).unwrap();
            } else {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(data).unwrap();
            }
        }
        zw.finish().unwrap();
    }
    cur.into_inner()
}

fn write_zip(dir: &Path, name: &str, entries: &[(&str, &[u8], Option<u32>)]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, build_zip_bytes(entries)).unwrap();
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
fn stage_zip_extracts_flat_and_wrapper_reclaims_stale_dirs_and_swaps_atomically() {
    let td = TempDir::new("extract");
    let persist = td.path().join("persist");
    fs::create_dir_all(persist.join("staged-update.tmp")).unwrap();
    fs::write(persist.join("staged-update.tmp/old.bin"), b"stale-tmp").unwrap();
    fs::create_dir_all(persist.join("staged-update.prev")).unwrap();
    fs::write(persist.join("staged-update.prev/old.bin"), b"stale-prev").unwrap();

    // 1. Flat archive with nested subdir (mirrors real greenlight-*-usb.zip / .mzd layout).
    let flat_zip = write_zip(
        td.path(),
        "flat.zip",
        &[
            ("cmu-boot.toml", b"schema = 1\nversion = \"2.0.0\"\n", None),
            ("zImage", b"KERNEL-BYTES-V1", None),
            ("boot/install-tips.txt", b"Keep ignition steady\n", None),
        ],
    );
    let r1 = stage_zip_update_to_p4_with_min_free(&flat_zip, &persist, 0).unwrap();
    assert_eq!(r1.staged_dir, persist.join(STAGED_UPDATE_DIRNAME));
    assert_eq!(r1.file_count, 3);
    assert!(!persist.join("staged-update.tmp").exists());
    assert!(!persist.join("staged-update.prev").exists());
    assert_eq!(
        fs::read(r1.staged_dir.join("zImage")).unwrap(),
        b"KERNEL-BYTES-V1"
    );
    assert_eq!(
        fs::read(r1.staged_dir.join("boot/install-tips.txt")).unwrap(),
        b"Keep ignition steady\n"
    );
    assert_eq!(
        fs::metadata(r1.staged_dir.join("zImage"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    // 2. Single optional top-level wrapper dir replaces prior staged-update/ atomically.
    let wrap_zip = write_zip(
        td.path(),
        "wrap.zip",
        &[
            ("greenlight-2.0.1/", b"", Some(0o040_755)),
            (
                "greenlight-2.0.1/cmu-boot.toml",
                b"schema = 1\nversion = \"2.0.1\"\n",
                Some(0o100_644),
            ),
            (
                "greenlight-2.0.1/zImage",
                b"KERNEL-BYTES-V2",
                Some(0o100_644),
            ),
        ],
    );
    let r2 = stage_zip_update_to_p4_with_min_free(&wrap_zip, &persist, 0).unwrap();
    assert_eq!(r2.file_count, 2);
    assert_eq!(
        fs::read(r2.staged_dir.join("zImage")).unwrap(),
        b"KERNEL-BYTES-V2"
    );
    assert!(!r2.staged_dir.join("boot/install-tips.txt").exists());
    assert!(!persist.join("staged-update.prev").exists());

    // 3. Nested `boot/cmu-boot.toml` accepted (both flat `boot/` and single-wrapper `rel/boot/`).
    let boot_flat = write_zip(
        td.path(),
        "boot-flat.zip",
        &[
            (
                "boot/cmu-boot.toml",
                b"schema = 1\nversion = \"2.0.2\"\n",
                None,
            ),
            ("boot/zImage", b"KERNEL-BOOT-FLAT", None),
        ],
    );
    let r3 = stage_zip_update_to_p4_with_min_free(&boot_flat, &persist, 0).unwrap();
    assert_eq!(
        fs::read(r3.staged_dir.join("boot/zImage")).unwrap(),
        b"KERNEL-BOOT-FLAT"
    );

    let boot_wrap = write_zip(
        td.path(),
        "boot-wrap.zip",
        &[
            ("greenlight-2.0.3/boot/cmu-boot.toml", b"schema = 1\n", None),
            ("greenlight-2.0.3/boot/zImage", b"KERNEL-BOOT-WRAP", None),
        ],
    );
    let r4 = stage_zip_update_to_p4_with_min_free(&boot_wrap, &persist, 0).unwrap();
    assert_eq!(
        fs::read(r4.staged_dir.join("boot/zImage")).unwrap(),
        b"KERNEL-BOOT-WRAP"
    );
}

#[test]
fn stage_zip_rejects_traversal_symlinks_special_modes_missing_manifest_and_cancel() {
    let td = TempDir::new("reject");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();

    // Path traversal rejected fail-closed.
    let trav = write_zip(
        td.path(),
        "trav.zip",
        &[
            ("cmu-boot.toml", b"schema = 1\n", None),
            ("../escape.txt", b"bad", None),
        ],
    );
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&trav, &persist, 0),
        Err(OtaError::UnsafePath(_))
    ));

    // Symlink entry (via ZipWriter::add_symlink) and FIFO (S_IFIFO external attrs) rejected fail-closed.
    let sym = td.path().join("sym.zip");
    {
        let mut zw = ZipWriter::new(File::create(&sym).unwrap());
        zw.start_file("cmu-boot.toml", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"schema = 1\n").unwrap();
        zw.add_symlink("link", "/etc/passwd", SimpleFileOptions::default())
            .unwrap();
        zw.finish().unwrap();
    }
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&sym, &persist, 0),
        Err(OtaError::UnsafePath(_))
    ));

    let fifo = write_zip(
        td.path(),
        "fifo.zip",
        &[
            ("cmu-boot.toml", b"schema = 1\n", Some(0o100_644)),
            ("pipe", b"", Some(0o010_644)),
        ],
    );
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&fifo, &persist, 0),
        Err(OtaError::UnsafePath(_))
    ));

    // Missing cmu-boot.toml at archive root rejected.
    let no_manifest = write_zip(td.path(), "noman.zip", &[("zImage", b"hello", None)]);
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&no_manifest, &persist, 0),
        Err(OtaError::IncompleteBootBundle(_))
    ));

    // > MAX_STAGED_ZIP_ENTRIES rejected.
    let names: Vec<String> = (0..=MAX_STAGED_ZIP_ENTRIES)
        .map(|i| format!("f{i}.bin"))
        .collect();
    let too_many_refs: Vec<(&str, &[u8], Option<u32>)> = names
        .iter()
        .map(|n| (n.as_str(), b"x".as_slice(), None))
        .collect();
    let too_many = write_zip(td.path(), "many.zip", &too_many_refs);
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&too_many, &persist, 0),
        Err(OtaError::InvalidZip(_))
    ));

    // Symlink at staged-update.prev refused fail-closed before staging.
    let victim = td.path().join("victim");
    fs::create_dir_all(&victim).unwrap();
    symlink(&victim, persist.join("staged-update.prev")).unwrap();
    let ok_zip = write_zip(
        td.path(),
        "ok.zip",
        &[("cmu-boot.toml", b"schema = 1\n", None)],
    );
    assert!(matches!(
        stage_zip_update_to_p4_with_min_free(&ok_zip, &persist, 0),
        Err(OtaError::UnsafePath(_))
    ));
    assert!(victim.exists());
    fs::remove_file(persist.join("staged-update.prev")).unwrap();

    // Cooperative cancel aborts immediately.
    let cancel = AtomicBool::new(true);
    assert_eq!(
        stage_zip_update_to_p4_with_min_free_cancelable(&ok_zip, &persist, 0, Some(&cancel)),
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
fn companion_http_update_reclaims_stale_temps_enforces_sync_trigger_and_clears_boot_error() {
    let td = TempDir::new("http-upd");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();
    fs::write(
        persist.join(LAST_BOOT_ERROR_FILENAME),
        "error_code=E_HASH\nerror_detail=SHA-256 mismatch\n",
    )
    .unwrap();
    // Stale upload temp file + stale staged-update.{tmp,prev} + leftover staged-update/ must all
    // be reclaimed upfront before statvfs checks.
    File::create(persist.join(".upload-update.zip.tmp.999.1")).unwrap();
    fs::create_dir_all(persist.join("staged-update.tmp")).unwrap();
    fs::create_dir_all(persist.join("staged-update.prev")).unwrap();
    fs::create_dir_all(persist.join(STAGED_UPDATE_DIRNAME)).unwrap();
    fs::write(persist.join("staged-update/stale.bin"), b"old-failed").unwrap();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<Result<(), ApplyStagedUpdateError>>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

    let cfg = SetupServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        mzd_persist_dir: Some(persist.clone()),
        min_update_free_bytes: Some(0),
        status: CompanionStatusSnapshot {
            can_install_update: true,
            ..CompanionStatusSnapshot::default()
        },
        on_apply_staged_update: Some(Arc::new(move |_receipt| {
            let _ = entered_tx.send(());
            release_rx.lock().unwrap().recv().unwrap()
        })),
        ..SetupServerConfig::default()
    };
    let srv = SetupServerHandle::start(cfg, None).unwrap();
    let addr = srv.bind_addr();

    // 1. GET / serves Companion UI with .mzd/.zip picker; GET /api/state surfaces
    //    last_boot_error + can_install_update; POST /api/clear-boot-error clears it.
    let (st_ui, ui_html) = http_send(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_ui, 200);
    assert!(ui_html.contains("accept=\".mzd,.zip,application/zip,application/octet-stream\""));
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

    // 2. Wrong Content-Type -> 415 (never sends 100 Continue); cross-origin -> 403.
    let (st, _) = http_send(
        addr,
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nExpect: 100-continue\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi"
        )
        .as_bytes(),
    );
    assert_eq!(st, 415);

    let (st, _) = http_send(
        addr,
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://evil.example\r\nContent-Type: application/zip\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi"
        )
        .as_bytes(),
    );
    assert_eq!(st, 403);

    // 3. Valid POST /api/update blocks until trigger responds, rejecting concurrent upload with 409.
    let zip_bytes = build_zip_bytes(&[
        ("cmu-boot.toml", b"schema = 1\nversion = \"2.0.1\"\n", None),
        ("zImage", b"KERNEL-HTTP", None),
    ]);
    let mut raw_req = format!(
        "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zip_bytes.len()
    )
    .into_bytes();
    raw_req.extend_from_slice(&zip_bytes);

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
    assert!(!body_ok.contains("\"version\""));
    assert!(!persist.join(".upload-update.zip.tmp.999.1").exists());
    assert!(!persist.join("staged-update.tmp").exists());
    assert!(!persist.join("staged-update.prev").exists());
    assert!(!persist.join("staged-update/stale.bin").exists());
    assert_eq!(
        fs::read(persist.join("staged-update/zImage")).unwrap(),
        b"KERNEL-HTTP"
    );

    // 4. Trigger rejection surfaces HTTP 409 AND cleans up staged-update/ so failed bundles never strand ~55 MiB.
    release_tx
        .send(Err(ApplyStagedUpdateError::Unavailable(
            "bundle hash mismatch".to_string(),
        )))
        .unwrap();
    let (st_rej, body_rej) = http_send(addr, &raw_req);
    assert_eq!(st_rej, 409);
    assert!(body_rej.contains("bundle hash mismatch"));
    assert!(
        !persist.join(STAGED_UPDATE_DIRNAME).exists(),
        "rejected upload must clean up staged-update/ on p4"
    );

    srv.shutdown();

    // 5. Leftover staged-update/ is reclaimed upfront even when statvfs subsequently rejects (507).
    fs::create_dir_all(persist.join(STAGED_UPDATE_DIRNAME)).unwrap();
    fs::write(persist.join("staged-update/leftover.bin"), b"stale").unwrap();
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
        "POST /api/update HTTP/1.1\r\nHost: {tight_addr}\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zip_bytes.len()
    )
    .into_bytes();
    tight_req.extend_from_slice(&zip_bytes);
    let (st_507, _) = http_send(tight_addr, &tight_req);
    assert_eq!(st_507, 507);
    assert!(
        !persist.join(STAGED_UPDATE_DIRNAME).exists(),
        "upfront reclaim must delete leftover staged-update/ before statvfs check"
    );
    tight_srv.shutdown();
}

#[test]
fn companion_http_update_handles_expect_100_continue_only_after_validation() {
    let td = TempDir::new("http-expect-100");
    let persist = td.path().join("persist");
    fs::create_dir_all(&persist).unwrap();
    let zip_bytes = build_zip_bytes(&[
        ("cmu-boot.toml", b"schema = 1\nversion = \"2.0.1\"\n", None),
        ("zImage", b"KERNEL-HTTP", None),
    ]);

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

    // Accepted Expect: 100-continue upload emits HTTP/1.1 100 Continue before reading body.
    let mut s = TcpStream::connect(exp_addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(
        format!(
            "POST /api/update HTTP/1.1\r\nHost: {exp_addr}\r\nContent-Type: application/zip\r\nExpect: 100-continue\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            zip_bytes.len()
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
    s.write_all(&zip_bytes).unwrap();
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

    // Stream headers + 64 bytes of a declared 1 MiB body and keep the socket open (stalled upload).
    let mut stalled = TcpStream::connect(addr).unwrap();
    stalled
        .write_all(
            format!(
                "POST /api/update HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/zip\r\nContent-Length: 1048576\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    stalled.write_all(&[0x50u8; 64]).unwrap();
    stalled.flush().unwrap();

    // Wait until the server worker has created the temp file and entered the body read loop.
    let wait_start = Instant::now();
    let has_tmp = || {
        fs::read_dir(&persist).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".upload-update.zip.tmp.")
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
        "aborted upload must clean up .upload-update.zip.tmp.* on shutdown"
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

    // Persistent HTTP/1.1 Expect: 100-continue rejections (headers only, no Connection: close,
    // no body sent, sockets kept open) must respond immediately with 415/413 and never stall shutdown.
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

    let (s413, r413) = send_expect_headers_keep_open(
        addr_ok,
        &format!(
            "POST /api/update HTTP/1.1\r\nHost: {addr_ok}\r\nContent-Type: application/zip\r\nExpect: 100-continue\r\nContent-Length: 100000000\r\n\r\n"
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
            "POST /api/update HTTP/1.1\r\nHost: {addr_unavail}\r\nContent-Type: application/zip\r\nExpect: 100-continue\r\nContent-Length: 1024\r\n\r\n"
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

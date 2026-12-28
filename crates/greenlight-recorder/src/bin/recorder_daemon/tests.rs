use super::incidents::{FinalizeJob, spawn_incident_worker};
use super::storage::{
    device_is_mounted, is_forbidden_block_name, is_reserved_system_label,
    mountpoint_backing_is_safe, open_session_with_fallback, parse_fs_label_from_header,
};
use super::*;
use greenlight_recorder::{
    FlightEvent, FlightRecord, H264_ENTRY_MAGIC, H264_FLAG_IDR, H264_RING_HEADER_BYTES,
    H264_RING_MAGIC, read_glrec, read_glvid,
};
use std::fs::File;

fn write_test_ring(path: &Path, frames: &[(u32, u64, u32)]) {
    let ring_size = 64 * 1024usize;
    let mut buf = vec![0u8; H264_RING_HEADER_BYTES + ring_size];
    let sps = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e];
    buf[0..4].copy_from_slice(&H264_RING_MAGIC.to_le_bytes());
    buf[4..8].copy_from_slice(&1u32.to_le_bytes());
    buf[8..12].copy_from_slice(&(ring_size as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&800u32.to_le_bytes());
    buf[36..40].copy_from_slice(&480u32.to_le_bytes());
    buf[40..44].copy_from_slice(&(sps.len() as u32).to_le_bytes());
    buf[48..48 + sps.len()].copy_from_slice(&sps);

    let mut pos = 0usize;
    for &(seq, ts_us, flags) in frames {
        let payload = [
            0,
            0,
            0,
            1,
            if flags != 0 { 0x65 } else { 0x41 },
            (seq & 0xff) as u8,
        ];
        let off = H264_RING_HEADER_BYTES + pos;
        buf[off..off + 4].copy_from_slice(&H264_ENTRY_MAGIC.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[off + 8..off + 16].copy_from_slice(&ts_us.to_le_bytes());
        buf[off + 16..off + 20].copy_from_slice(&seq.to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&flags.to_le_bytes());
        buf[off + 24..off + 24 + payload.len()].copy_from_slice(&payload);
        pos += (24 + payload.len() + 7) & !7;
    }
    buf[12..16].copy_from_slice(&(pos as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&(pos as u64).to_le_bytes());
    fs::write(path, &buf).unwrap();
}

#[test]
fn background_incident_worker_finalizes_events_and_bounded_video_nonblockingly() {
    let tmp = std::env::temp_dir().join(format!(
        "glrec-worker-test-{}-{}",
        std::process::id(),
        mono_us()
    ));
    let incidents_dir = tmp.join("incidents");
    fs::create_dir_all(&incidents_dir).unwrap();
    let ring_path = tmp.join("h264.ring");

    // 90s clip with only session-start IDR -> must save bounded 20s clip (21 frames)!
    let frames: Vec<(u32, u64, u32)> = (0..=90u32)
        .map(|s| {
            (
                s + 1,
                u64::from(s) * 1_000_000,
                if s == 0 { H264_FLAG_IDR } else { 0 },
            )
        })
        .collect();
    write_test_ring(&ring_path, &frames);

    let rec = FlightRecord {
        ts_us: 90_000_000,
        src: "daemon".into(),
        ev: FlightEvent::Mark {
            reason: "test_mark".into(),
            manual: true,
        },
    };
    let ev_bytes: Arc<[u8]> = Arc::from(serde_json::to_vec(&rec).unwrap());

    let (tx, worker) = spawn_incident_worker();
    let job = FinalizeJob {
        id: "boot-00001-inc001-test".into(),
        boot_id: "boot-00001".into(),
        reason: "test_mark".into(),
        manual: true,
        trigger_ts_us: 90_000_000,
        incidents_dir: incidents_dir.clone(),
        ring_shm_path: ring_path,
        collector_host: None,
        capture_sys_snapshot: false,
        events: vec![ev_bytes],
    };
    tx.try_send(job).expect("non-blocking enqueue");
    drop(tx);
    worker.join().expect("worker finished cleanly");

    let inc_dir = incidents_dir.join("boot-00001-inc001-test");
    let (recs, skipped) = read_glrec(File::open(inc_dir.join("events.glrec")).unwrap());
    assert_eq!(skipped, 0);
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0], rec);

    let clip = read_glvid(File::open(inc_dir.join("video.glvid")).unwrap()).unwrap();
    assert_eq!(clip.frames.len(), 21);
    assert_eq!(clip.frames.first().unwrap().mono_us, 70_000_000);
    assert_eq!(clip.frames.last().unwrap().mono_us, 90_000_000);

    let meta_str = fs::read_to_string(inc_dir.join("incident.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&meta_str).unwrap();
    assert_eq!(meta["events_captured"], 1);
    assert_eq!(meta["video_frames"], 21);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn bounded_backoff_caps_at_15s_and_resets_after_healthy_window() {
    let mut b = BoundedBackoff::new();
    assert_eq!(b.next_delay(), Duration::from_secs(1));
    assert_eq!(b.next_delay(), Duration::from_secs(2));
    assert_eq!(b.next_delay(), Duration::from_secs(4));
    assert_eq!(b.next_delay(), Duration::from_secs(8));
    assert_eq!(b.next_delay(), Duration::from_secs(15));
    assert_eq!(b.next_delay(), Duration::from_secs(15));
    b.maybe_reset_after(Duration::from_secs(10));
    assert_eq!(b.next_delay(), Duration::from_secs(15));
    b.maybe_reset_after(Duration::from_secs(30));
    assert_eq!(b.next_delay(), Duration::from_secs(1));
}

#[test]
fn zero_brick_block_filter_rejects_emmc_mtd_and_reserved_boot_labels() {
    assert!(is_forbidden_block_name("mmcblk0"));
    assert!(is_forbidden_block_name("mmcblk0p1"));
    assert!(is_forbidden_block_name("mmcblk2"));
    assert!(is_forbidden_block_name("mtd0"));
    assert!(is_forbidden_block_name("ubi0_0"));
    assert!(is_forbidden_block_name("loop0"));
    assert!(!is_forbidden_block_name("sdb1"));

    assert!(is_reserved_system_label("CMUBOOT"));
    assert!(is_reserved_system_label("gl_sys_a"));
    assert!(is_reserved_system_label("GL_SYS_B"));
    assert!(is_reserved_system_label("GL_DATA"));
    assert!(!is_reserved_system_label("MY_USB_LOG"));

    let mut fat32 = [0u8; 2048];
    fat32[510] = 0x55;
    fat32[511] = 0xAA;
    fat32[0x42] = 0x29;
    fat32[0x52..0x57].copy_from_slice(b"FAT32");
    fat32[0x47..0x52].copy_from_slice(b"CMUBOOT    ");
    assert_eq!(
        parse_fs_label_from_header(&fat32).as_deref(),
        Some("CMUBOOT")
    );

    let mut ext4 = [0u8; 2048];
    ext4[1024 + 0x38] = 0x53;
    ext4[1024 + 0x39] = 0xEF;
    ext4[1024 + 0x78..1024 + 0x7F].copy_from_slice(b"GL_DATA");
    assert_eq!(
        parse_fs_label_from_header(&ext4).as_deref(),
        Some("GL_DATA")
    );

    let mounts = "/dev/mmcblk0p1 /mnt/emmc ext4 ro 0 0\n/dev/sdb1 /mnt/usb vfat rw 0 0\n";
    assert!(!mountpoint_backing_is_safe("/mnt/emmc", mounts));
    assert!(mountpoint_backing_is_safe("/mnt/usb", mounts));
    assert!(device_is_mounted("/dev/sdb1", mounts));
    assert!(!device_is_mounted("/dev/sdc1", mounts));
}

#[test]
fn open_session_falls_back_to_ram_when_primary_path_fails() {
    let tmp = std::env::temp_dir().join(format!(
        "glrec-fallback-test-{}-{}",
        std::process::id(),
        mono_us()
    ));
    fs::create_dir_all(&tmp).unwrap();
    // Create a regular file at `primary` so `create_dir_all(primary/sessions)` fails cleanly.
    let bad_primary = tmp.join("blocked-primary");
    fs::write(&bad_primary, b"not-a-dir").unwrap();
    let ram_root = tmp.join("ram-fallback");

    let sess = open_session_with_fallback(&bad_primary, true, &ram_root)
        .expect("should fall back to RAM root without panicking");
    assert!(!sess.on_removable);
    assert_eq!(sess.root_dir, ram_root);
    assert!(sess.session_dir.join("events.glrec").exists());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn run_cmd_bounded_captures_output_and_reaps_timed_out_child() {
    let ok = run_cmd_bounded("/bin/sh", &["-c", "printf hello"], Duration::from_secs(2))
        .expect("spawn sh");
    assert!(ok.success);
    assert!(!ok.timed_out);
    assert_eq!(ok.stdout, b"hello");

    let t0 = Instant::now();
    let to = run_cmd_bounded("/bin/sh", &["-c", "sleep 5"], Duration::from_millis(120))
        .expect("spawn sleep");
    assert!(!to.success);
    assert!(to.timed_out);
    assert!(t0.elapsed() < Duration::from_secs(2));
}

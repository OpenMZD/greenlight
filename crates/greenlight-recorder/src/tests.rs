use super::*;

#[test]
fn glrec_roundtrip_and_power_loss_truncation_recovery() {
    let mut raw = Vec::new();
    {
        let mut w = GlrecWriter::new(&mut raw);
        w.push_record(&FlightRecord {
            ts_us: 1000,
            src: "daemon".into(),
            ev: FlightEvent::TouchRaw {
                slot: 0,
                phase: 0,
                x: 400,
                y: 240,
                poll_us: 900,
            },
        })
        .unwrap();
        w.flush_block().unwrap();
        w.push_record(&FlightRecord {
            ts_us: 2000,
            src: "carplay".into(),
            ev: FlightEvent::CpEvRx {
                req_seq: 1,
                status: 200,
                rtt_us: 3900,
            },
        })
        .unwrap();
        w.flush_block().unwrap();
        w.push_record(&FlightRecord {
            ts_us: 3000,
            src: "vpu".into(),
            ev: FlightEvent::VpuFrame {
                seq: 10,
                in_seq: 10,
                lag: 0,
                bytes: 18432,
                idr: true,
                read_gap_us: 16600,
                vpu_us: 3800,
                present_us: 15,
            },
        })
        .unwrap();
        w.flush_block().unwrap();
    }
    // Simulate abrupt IGN-OFF cutting the last 10 bytes off block #3!
    let truncated = &raw[..raw.len() - 10];
    let (recs, skipped) = read_glrec(truncated);
    assert_eq!(
        recs.len(),
        2,
        "first two CRC-verified blocks must survive power loss"
    );
    assert_eq!(skipped, 1);
    assert_eq!(recs[0].ts_us, 1000);
    assert_eq!(recs[1].ts_us, 2000);
}

#[test]
fn glvid_roundtrip_and_ring_snapshot_trims_to_idr() {
    // Construct a small synthetic ring buffer (4096 hdr + 1024 data)
    let ring_size = 1024usize;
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
    let write_frame = |buf: &mut [u8], pos: &mut usize, seq: u32, flags: u32, payload: &[u8]| {
        let off = H264_RING_HEADER_BYTES + *pos;
        buf[off..off + 4].copy_from_slice(&H264_ENTRY_MAGIC.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[off + 8..off + 16].copy_from_slice(&(u64::from(seq) * 16_667).to_le_bytes());
        buf[off + 16..off + 20].copy_from_slice(&seq.to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&flags.to_le_bytes());
        buf[off + 24..off + 24 + payload.len()].copy_from_slice(payload);
        *pos += (24 + payload.len() + 7) & !7;
    };
    // Frame 1: non-IDR P-frame (should be trimmed!)
    write_frame(&mut buf, &mut pos, 1, 0, &[0, 0, 0, 1, 0x41, 0x11]);
    // Frame 2: IDR keyframe (snapshot must start here!)
    write_frame(
        &mut buf,
        &mut pos,
        2,
        H264_FLAG_IDR,
        &[0, 0, 0, 1, 0x65, 0x22, 0x33],
    );
    // Frame 3: P-frame following IDR
    write_frame(&mut buf, &mut pos, 3, 0, &[0, 0, 0, 1, 0x41, 0x44]);
    buf[12..16].copy_from_slice(&(pos as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&(pos as u64).to_le_bytes());

    let clip = snapshot_h264_ring_bytes(&buf).expect("snapshot");
    assert_eq!(clip.width, 800);
    assert_eq!(clip.height, 480);
    assert_eq!(clip.sps_pps, sps);
    assert_eq!(clip.frames.len(), 2);
    assert_eq!(clip.frames[0].seq, 2);
    assert_eq!(clip.frames[1].seq, 3);

    let mut encoded = Vec::new();
    write_glvid(
        &mut encoded,
        clip.width,
        clip.height,
        &clip.sps_pps,
        &clip.frames,
    )
    .unwrap();
    let decoded = read_glvid(encoded.as_slice()).unwrap();
    assert_eq!(decoded, clip);
}

#[test]
fn anomaly_triggers_detect_hitches_and_crashes() {
    let mild_loss = FlightRecord {
        ts_us: 100,
        src: "carplay".into(),
        ev: FlightEvent::CpStats {
            tx_bps: 350_000,
            enc_fps: 60,
            sent_fps: 20,
            queued_fps: 20,
            loss_x10000: 850,
        },
    };
    assert!(mild_loss.anomaly_trigger().is_none());

    let severe_loss = FlightRecord {
        ts_us: 100,
        src: "carplay".into(),
        ev: FlightEvent::CpStats {
            tx_bps: 350_000,
            enc_fps: 60,
            sent_fps: 20,
            queued_fps: 20,
            loss_x10000: 2500,
        },
    };
    assert!(severe_loss.anomaly_trigger().is_some());

    let ok = FlightRecord {
        ts_us: 100,
        src: "carplay".into(),
        ev: FlightEvent::CpEvRx {
            req_seq: 5,
            status: 200,
            rtt_us: 3900,
        },
    };
    assert!(ok.anomaly_trigger().is_none());
}

fn build_synthetic_ring(ring_size: usize, frames: &[(u32, u64, u32)]) -> Vec<u8> {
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
    for &(seq, mono_us, flags) in frames {
        let payload = if (flags & H264_FLAG_IDR) != 0 {
            [0, 0, 0, 1, 0x65, (seq & 0xff) as u8]
        } else {
            [0, 0, 0, 1, 0x41, (seq & 0xff) as u8]
        };
        let off = H264_RING_HEADER_BYTES + pos;
        buf[off..off + 4].copy_from_slice(&H264_ENTRY_MAGIC.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[off + 8..off + 16].copy_from_slice(&mono_us.to_le_bytes());
        buf[off + 16..off + 20].copy_from_slice(&seq.to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&flags.to_le_bytes());
        buf[off + 24..off + 24 + payload.len()].copy_from_slice(&payload);
        pos += (24 + payload.len() + 7) & !7;
    }
    buf[12..16].copy_from_slice(&(pos as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&(pos as u64).to_le_bytes());
    buf
}

#[test]
fn ring_snapshot_caps_clip_when_only_session_start_idr_exists() {
    // 120 seconds at 1 fps: ONLY frame 0 (t=0s) is an IDR; all others are P-frames.
    // Previously unbounded rposition(IDR) returned all 121 frames (bypassing the 20s cap!).
    let frames: Vec<(u32, u64, u32)> = (0..=120u32)
        .map(|s| {
            let flags = if s == 0 { H264_FLAG_IDR } else { 0 };
            (s + 1, u64::from(s) * 1_000_000, flags)
        })
        .collect();
    let buf = build_synthetic_ring(64 * 1024, &frames);

    let clip = snapshot_h264_ring_bytes(&buf).expect("snapshot");
    // Must start at cutoff (t = 100s), NOT jump back to session-start IDR at t = 0s!
    assert_eq!(clip.frames.first().unwrap().mono_us, 100_000_000);
    assert_eq!(clip.frames.last().unwrap().mono_us, 120_000_000);
    assert_eq!(clip.frames.len(), 21);

    // Zero-clone streaming writer produces byte-identical GLVID output
    let mut streamed = Vec::new();
    let (cnt, bytes) = write_h264_ring_snapshot(&buf, &mut streamed)
        .unwrap()
        .expect("streamed");
    assert_eq!(cnt, clip.frames.len());
    assert_eq!(bytes, clip.frames.len() * 6);
    assert_eq!(read_glvid(streamed.as_slice()).unwrap(), clip);
}

#[test]
fn ring_snapshot_uses_recent_idr_within_10s_lookback_but_caps_at_30s() {
    // IDR at t=0s and t=94s (6s before 100s cutoff, within 10s lookback) -> starts at t=94s!
    let frames: Vec<(u32, u64, u32)> = (0..=120u32)
        .map(|s| {
            let flags = if s == 0 || s == 94 { H264_FLAG_IDR } else { 0 };
            (s + 1, u64::from(s) * 1_000_000, flags)
        })
        .collect();
    let buf = build_synthetic_ring(64 * 1024, &frames);
    let clip = snapshot_h264_ring_bytes(&buf).expect("snapshot");
    assert_eq!(clip.frames.first().unwrap().mono_us, 94_000_000);
    assert_eq!(
        clip.frames.first().unwrap().flags & H264_FLAG_IDR,
        H264_FLAG_IDR
    );
    assert_eq!(clip.frames.last().unwrap().mono_us, 120_000_000);

    // IDR at t=89s (11s before 100s cutoff, OUTSIDE 10s lookback) -> stays capped at t=100s!
    let frames_old: Vec<(u32, u64, u32)> = (0..=120u32)
        .map(|s| {
            let flags = if s == 89 { H264_FLAG_IDR } else { 0 };
            (s + 1, u64::from(s) * 1_000_000, flags)
        })
        .collect();
    let buf_old = build_synthetic_ring(64 * 1024, &frames_old);
    let clip_old = snapshot_h264_ring_bytes(&buf_old).expect("snapshot");
    assert_eq!(clip_old.frames.first().unwrap().mono_us, 100_000_000);
    assert_eq!(clip_old.frames.last().unwrap().mono_us, 120_000_000);
}

#[test]
fn ring_snapshot_preserves_pre_incident_p_frames_when_late_idr_arrives() {
    // Wrapped ring with P-frames from t=40s..58s and a late IDR at t=58s (2s before dump).
    // Must NOT amputate 40s..58s!
    let frames: Vec<(u32, u64, u32)> = (40..=60u32)
        .map(|s| {
            let flags = if s == 58 { H264_FLAG_IDR } else { 0 };
            (s, u64::from(s) * 1_000_000, flags)
        })
        .collect();
    let buf = build_synthetic_ring(64 * 1024, &frames);
    let clip = snapshot_h264_ring_bytes(&buf).expect("snapshot");
    assert_eq!(clip.frames.first().unwrap().mono_us, 40_000_000);
    assert_eq!(clip.frames.last().unwrap().mono_us, 60_000_000);
    assert_eq!(clip.frames.len(), 21);

    // Conversely, an early IDR at t=42s (2s into the 40s..60s window, <=3s) trims cleanly to t=42s!
    let frames_early: Vec<(u32, u64, u32)> = (40..=60u32)
        .map(|s| {
            let flags = if s == 42 { H264_FLAG_IDR } else { 0 };
            (s, u64::from(s) * 1_000_000, flags)
        })
        .collect();
    let buf_early = build_synthetic_ring(64 * 1024, &frames_early);
    let clip_early = snapshot_h264_ring_bytes(&buf_early).expect("snapshot");
    assert_eq!(clip_early.frames.first().unwrap().mono_us, 42_000_000);
    assert_eq!(clip_early.frames.last().unwrap().mono_us, 60_000_000);
}

#[test]
fn ring_snapshot_active_read_len_avoids_reading_unused_tail_before_wrap() {
    let frames = vec![(1, 1_000_000, H264_FLAG_IDR), (2, 2_000_000, 0)];
    let full_buf = build_synthetic_ring(64 * 1024, &frames);
    let read_len = h264_ring_snapshot_read_len(&full_buf[..H264_RING_HEADER_BYTES], full_buf.len())
        .expect("read_len");
    assert!(read_len < H264_RING_HEADER_BYTES + 256);

    // Snapshotting the truncated active-only buffer works identically without allocating 64 KiB!
    let clip = snapshot_h264_ring_bytes(&full_buf[..read_len]).expect("partial snapshot");
    assert_eq!(clip.frames.len(), 2);
    assert_eq!(clip.frames[0].seq, 1);
    assert_eq!(clip.frames[1].seq, 2);
}

#[test]
fn ring_snapshot_wrapped_ring_streams_in_seq_order_and_respects_cap() {
    // Construct a wrapped ring larger than the 256 KiB guard window (512 KiB data)
    let ring_size = 512 * 1024usize;
    let mut buf = vec![0u8; H264_RING_HEADER_BYTES + ring_size];
    let sps = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e];
    buf[0..4].copy_from_slice(&H264_RING_MAGIC.to_le_bytes());
    buf[4..8].copy_from_slice(&1u32.to_le_bytes());
    buf[8..12].copy_from_slice(&(ring_size as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&800u32.to_le_bytes());
    buf[36..40].copy_from_slice(&480u32.to_le_bytes());
    buf[40..44].copy_from_slice(&(sps.len() as u32).to_le_bytes());
    buf[48..48 + sps.len()].copy_from_slice(&sps);

    let write_at = |buf: &mut [u8], pos: &mut usize, seq: u32, mono_us: u64, flags: u32| {
        let payload = [
            0,
            0,
            0,
            1,
            if flags != 0 { 0x65 } else { 0x41 },
            (seq & 0xff) as u8,
        ];
        let off = H264_RING_HEADER_BYTES + *pos;
        buf[off..off + 4].copy_from_slice(&H264_ENTRY_MAGIC.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[off + 8..off + 16].copy_from_slice(&mono_us.to_le_bytes());
        buf[off + 16..off + 20].copy_from_slice(&seq.to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&flags.to_le_bytes());
        buf[off + 24..off + 24 + payload.len()].copy_from_slice(&payload);
        *pos += (24 + payload.len() + 7) & !7;
    };

    // Older tail segment after the 256 KiB guard (starting at 300 KiB):
    // seq 10 at t=5s (IDR, outside 30s cap), seq 11 at t=45s (P), seq 12 at t=50s (P)
    let mut tail_pos = 300 * 1024usize;
    write_at(&mut buf, &mut tail_pos, 10, 5_000_000, H264_FLAG_IDR);
    write_at(&mut buf, &mut tail_pos, 11, 45_000_000, 0);
    write_at(&mut buf, &mut tail_pos, 12, 50_000_000, 0);
    // Wrap sentinel at end of tail
    let wrap_off = H264_RING_HEADER_BYTES + tail_pos;
    buf[wrap_off..wrap_off + 4].copy_from_slice(&H264_WRAP_MAGIC.to_le_bytes());

    // Newer wrapped head segment [0..write_pos):
    // seq 13 at t=55s (P), seq 14 at t=60s (P), seq 15 at t=62s (IDR, late!), seq 16 at t=64s (P)
    let mut head_pos = 0usize;
    write_at(&mut buf, &mut head_pos, 13, 55_000_000, 0);
    write_at(&mut buf, &mut head_pos, 14, 60_000_000, 0);
    write_at(&mut buf, &mut head_pos, 15, 62_000_000, H264_FLAG_IDR);
    write_at(&mut buf, &mut head_pos, 16, 64_000_000, 0);

    buf[12..16].copy_from_slice(&(head_pos as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&((ring_size + head_pos) as u64).to_le_bytes());

    assert_eq!(
        h264_ring_snapshot_read_len(&buf[..H264_RING_HEADER_BYTES], buf.len()),
        Some(H264_RING_HEADER_BYTES + ring_size)
    );

    let mut streamed = Vec::new();
    let (cnt, _) = write_h264_ring_snapshot(&buf, &mut streamed)
        .unwrap()
        .expect("wrapped snapshot");
    let clip = read_glvid(streamed.as_slice()).unwrap();
    // last_ts = 64s -> cutoff = 44s, earliest_idr = 34s -> drops t=5s IDR, preserves 45s..64s
    // despite late IDR at 62s!
    let seqs: Vec<u32> = clip.frames.iter().map(|f| f.seq).collect();
    assert_eq!(cnt, 6);
    assert_eq!(seqs, vec![11, 12, 13, 14, 15, 16]);
}

#[test]
fn ring_snapshot_tolerates_corrupt_huge_frame_len_without_overflow() {
    let mut buf = build_synthetic_ring(1024, &[(1, 1_000_000, H264_FLAG_IDR)]);
    // Append a corrupt entry right after frame 1 with len = 0xFFFF_FFF0 (would overflow 32-bit `24 + len + 7`)
    let write_pos = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    let off = H264_RING_HEADER_BYTES + write_pos;
    buf[off..off + 4].copy_from_slice(&H264_ENTRY_MAGIC.to_le_bytes());
    buf[off + 4..off + 8].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    let new_pos = write_pos + 32;
    buf[12..16].copy_from_slice(&(new_pos as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&(new_pos as u64).to_le_bytes());

    let clip = snapshot_h264_ring_bytes(&buf).expect("should keep valid frame 1 cleanly");
    assert_eq!(clip.frames.len(), 1);
    assert_eq!(clip.frames[0].seq, 1);
}

#[test]
fn boot_stage_event_roundtrips_json_and_never_triggers_anomaly() {
    let rec = FlightRecord {
        ts_us: 420_000,
        src: "daemon".into(),
        ev: FlightEvent::BootStage {
            stage: "drm_ready".into(),
            detail: Some("backend=kodo_gles2,exec_ms=138".into()),
        },
    };
    assert_eq!(rec.anomaly_trigger(), None);
    let json = serde_json::to_string(&rec).unwrap();
    assert!(json.contains("\"t\":\"boot_stage\""));
    assert!(json.contains("\"stage\":\"drm_ready\""));
    let decoded: FlightRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, rec);
}

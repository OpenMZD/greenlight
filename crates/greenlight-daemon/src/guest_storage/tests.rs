// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for isolated guest settings persistence and off-thread coalesced flushing.

use super::io::SETTINGS_FILE_NAME;
use super::*;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = PathBuf::from(format!("/tmp/gl-gstore-{tag}-{}-{ns}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn atomic_save_load_and_symlink_rejection() {
    let dir = tmp_dir("rw");
    let mut store = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert!(!store.flush().unwrap());

    store.settings_mut().day_brightness_pct = 82;
    store
        .settings_mut()
        .save_fm_preset(0, 89_900, Some("WORT".into()));
    assert!(store.flush().unwrap());

    let reloaded = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded.settings().day_brightness_pct, 82);
    assert_eq!(reloaded.settings().fm_presets.len(), 1);
    assert_eq!(reloaded.settings().fm_presets[0].freq_khz, 89_900);

    #[cfg(unix)]
    {
        let link_dir = tmp_dir("sym");
        let decoy = link_dir.join("decoy");
        fs::write(&decoy, "safe").unwrap();
        std::os::unix::fs::symlink(&decoy, link_dir.join(SETTINGS_FILE_NAME)).unwrap();
        let mut bad = GuestStorage::open(link_dir.clone(), 4 * 1024 * 1024);
        bad.settings_mut().day_brightness_pct = 50;
        assert!(bad.flush().is_err());
        assert_eq!(fs::read_to_string(&decoy).unwrap(), "safe");
        let _ = fs::remove_dir_all(&link_dir);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wave11_async_flusher_coalesces_bursts_signals_sync_and_surfaces_sync_errors() {
    let dir = tmp_dir("async");
    let mut store = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    let mut flusher = AsyncGuestStorageFlusher::spawn();

    assert!(!flusher.enqueue_dirty(&mut store));
    assert!(!flusher.take_sync_ready());

    // Rapid burst of dirty mutations coalesces cleanly onto the latest snapshot.
    for pct in [45u8, 60, 75, 88] {
        store.settings_mut().day_brightness_pct = pct;
        assert!(flusher.enqueue_dirty(&mut store));
        assert!(!store.is_dirty());
    }
    flusher.wait_idle();
    assert!(
        flusher.take_sync_ready(),
        "completed async write must signal SyncGuestStorage once"
    );
    assert!(
        !flusher.take_sync_ready(),
        "take_sync_ready must clear edge-triggered flag"
    );

    let reloaded = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded.settings().day_brightness_pct, 88);

    // Synchronous lifecycle barrier persists final dirty edit and signals cleanly.
    store.settings_mut().day_brightness_pct = 93;
    assert!(flusher.flush_sync(&mut store).unwrap());
    assert!(flusher.take_sync_ready());
    let reloaded2 = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded2.settings().day_brightness_pct, 93);

    // Fail loudly on symlink attack even through AsyncGuestStorageFlusher::flush_sync!
    #[cfg(unix)]
    {
        let link_dir = tmp_dir("async-sym");
        let decoy = link_dir.join("decoy");
        fs::write(&decoy, "intact").unwrap();
        std::os::unix::fs::symlink(&decoy, link_dir.join(SETTINGS_FILE_NAME)).unwrap();
        let mut bad = GuestStorage::open(link_dir.clone(), 4 * 1024 * 1024);
        bad.settings_mut().day_brightness_pct = 33;
        assert!(
            flusher.flush_sync(&mut bad).is_err(),
            "flush_sync must propagate symlink write refusal loudly"
        );
        assert_eq!(fs::read_to_string(&decoy).unwrap(), "intact");
        let _ = fs::remove_dir_all(&link_dir);
    }

    drop(flusher);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn wave11_p1_1_async_flusher_recovers_after_transient_error_on_tick_and_flush_sync() {
    // 1. Transient failure -> automatic recovery on next 1 Hz `enqueue_dirty` tick
    let dir1 = tmp_dir("async-retry-tick");
    let decoy1 = dir1.join("decoy");
    fs::write(&decoy1, "keep").unwrap();
    let target1 = dir1.join(SETTINGS_FILE_NAME);
    std::os::unix::fs::symlink(&decoy1, &target1).unwrap();

    let mut store1 = GuestStorage::open(dir1.clone(), 4 * 1024 * 1024);
    let mut flusher = AsyncGuestStorageFlusher::spawn();
    store1.settings_mut().day_brightness_pct = 71;
    assert!(flusher.enqueue_dirty(&mut store1));
    flusher.wait_idle();
    assert!(
        !flusher.take_sync_ready(),
        "failed write must not signal sync"
    );

    // Clear transient obstacle (simulates `p4` transitioning RO -> RW) without re-mutating `store1`
    fs::remove_file(&target1).unwrap();
    assert!(
        flusher.enqueue_dirty(&mut store1),
        "next 1 Hz tick must automatically retry after transient async write failure"
    );
    flusher.wait_idle();
    assert!(flusher.take_sync_ready());
    let reloaded1 = GuestStorage::open(dir1.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded1.settings().day_brightness_pct, 71);

    // 2. Transient failure -> immediate recovery inside `flush_sync()` barrier (`ShutdownRequested`)
    let dir2 = tmp_dir("async-retry-sync");
    let decoy2 = dir2.join("decoy");
    fs::write(&decoy2, "keep").unwrap();
    let target2 = dir2.join(SETTINGS_FILE_NAME);
    std::os::unix::fs::symlink(&decoy2, &target2).unwrap();

    let mut store2 = GuestStorage::open(dir2.clone(), 4 * 1024 * 1024);
    store2.settings_mut().day_brightness_pct = 64;
    assert!(flusher.enqueue_dirty(&mut store2));
    flusher.wait_idle();
    assert!(!store2.is_dirty());

    // Clear obstacle and invoke `flush_sync()` with `store2.is_dirty() == false` -> must retry & persist!
    fs::remove_file(&target2).unwrap();
    assert!(
        flusher.flush_sync(&mut store2).unwrap(),
        "flush_sync must actively retry previously failed async write"
    );
    assert!(flusher.take_sync_ready());
    let reloaded2 = GuestStorage::open(dir2.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded2.settings().day_brightness_pct, 64);

    drop(flusher);
    let _ = fs::remove_dir_all(&dir1);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn wave20c_cached_paired_devices_persist_dedup_and_avoid_redundant_dirty_writes() {
    let dir = tmp_dir("cached-bt");
    // Legacy settings.json without `cached_paired_devices` loads cleanly with empty cache.
    fs::write(
        dir.join(SETTINGS_FILE_NAME),
        r#"{"schema":1,"day_brightness_pct":75}"#,
    )
    .unwrap();
    let mut store = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert!(store.settings().cached_paired_devices.is_empty());
    assert!(!store.is_dirty());

    // First sync sanitizes whitespace/casing, deduplicates by MAC, and marks dirty ONCE.
    let devs = vec![
        CachedPairedDevice {
            name: "  Driver's iPhone  ".into(),
            address: "aa:bb:cc:dd:ee:01".into(),
        },
        CachedPairedDevice {
            name: "Duplicate MAC".into(),
            address: "AA:BB:CC:DD:EE:01".into(),
        },
        CachedPairedDevice {
            name: "   ".into(),
            address: "aa:bb:cc:dd:ee:02".into(),
        },
        CachedPairedDevice {
            name: "Work iPhone".into(),
            address: "aa:bb:cc:dd:ee:03".into(),
        },
    ];
    assert!(store.sync_cached_paired_devices(&devs));
    assert!(store.is_dirty());
    assert_eq!(store.settings().cached_paired_devices.len(), 2);
    assert_eq!(
        store.settings().cached_paired_devices[0],
        CachedPairedDevice {
            name: "Driver's iPhone".into(),
            address: "AA:BB:CC:DD:EE:01".into(),
        }
    );
    assert!(store.flush().unwrap());
    assert!(!store.is_dirty());

    // Re-syncing identical data MUST NOT mark dirty (zero steady-state eMMC wear!).
    assert!(!store.sync_cached_paired_devices(&devs));
    assert!(!store.is_dirty());

    // Reloading from disk hydrates exact persisted cache before Frame 1.
    let mut reloaded = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(
        reloaded.settings().cached_paired_devices,
        store.settings().cached_paired_devices
    );

    // Promoting second phone moves it to index 0 while preserving its MAC; repeating is a no-op.
    assert!(reloaded.promote_cached_paired_device_name("Work iPhone"));
    assert_eq!(
        reloaded.settings().cached_paired_devices[0],
        CachedPairedDevice {
            name: "Work iPhone".into(),
            address: "AA:BB:CC:DD:EE:03".into(),
        }
    );
    assert!(reloaded.flush().unwrap());
    assert!(!reloaded.promote_cached_paired_device_name("Work iPhone"));
    assert!(!reloaded.is_dirty());

    // Remove by MAC and clear all behave cleanly.
    assert!(reloaded.remove_cached_paired_device(Some("aa:bb:cc:dd:ee:03"), None));
    assert_eq!(reloaded.settings().cached_paired_devices.len(), 1);
    assert!(reloaded.clear_cached_paired_devices());
    assert!(reloaded.settings().cached_paired_devices.is_empty());
    assert!(reloaded.flush().unwrap());
    assert!(!reloaded.clear_cached_paired_devices());
    assert!(!reloaded.is_dirty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wave30_recent_drives_and_maintenance_schedules_roundtrip_and_legacy_compat() {
    let dir = tmp_dir("vehicle-history");

    // 1. Legacy JSON without recent drives / maintenance schedules loads cleanly with sane defaults
    let legacy_json = r#"{
        "schema_version": 1,
        "volume": 24,
        "tone": "Neutral",
        "audio_source": "Fm"
    }"#;
    fs::write(dir.join("settings.json"), legacy_json).unwrap();
    let mut store = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert!(store.settings().recent_drives.is_empty());
    assert!(store.settings().maintenance_schedules.oil_flexible);
    assert!(!store.settings().maintenance_schedules.oil.enabled);
    assert!(!store.settings().maintenance_schedules.tires.enabled);
    assert!(!store.settings().maintenance_schedules.scheduled.enabled);

    // 2. Record 8 drives (filtering out <1.0 km short hops and out-of-range fuel) -> keeps latest 6!
    assert!(!store.record_recent_drive(7.5, 0.4, 20_800));
    assert!(!store.record_recent_drive(f32::NAN, 12.0, 20_800));
    for i in 0..8u32 {
        assert!(store.record_recent_drive(6.0 + (i as f32) * 0.25, 10.0 + i as f32, 20_800 + i));
    }
    assert_eq!(store.settings().recent_drives.len(), 6);
    assert_eq!(store.settings().recent_drives[0].utc_day, 20_802);
    assert_eq!(store.settings().recent_drives[5].utc_day, 20_807);

    // 3. Persist updated Maintenance schedules & verify no-op when unchanged (zero eMMC wear!)
    let mut sched = KodoMaintenanceSchedules {
        oil_flexible: false,
        ..KodoMaintenanceSchedules::default()
    };
    sched.oil.interval_km = 12_070;
    sched.oil.last_reset_odo_km = Some(95_000);
    sched.tires.last_reset_odo_km = Some(92_400);
    assert!(store.set_maintenance_schedules(sched));
    assert!(store.flush().unwrap());
    assert!(!store.set_maintenance_schedules(sched));
    assert!(!store.is_dirty());

    // 4. Reload from disk and verify bit-exact round-trip
    let reloaded = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded.settings().recent_drives.len(), 6);
    assert_eq!(reloaded.settings().recent_drives[5].utc_day, 20_807);
    assert_eq!(reloaded.settings().maintenance_schedules.to_kodo(), sched);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn schema_v1_to_v2_upgrade_resets_legacy_auto_seeded_maintenance_slots_and_persists_oil_opt_out() {
    let dir = tmp_dir("maint-v1-migrate");

    // Realistic v2.0.0-rc6 schema:1 settings.json with silently auto-seeded Oil & Tires slots.
    let v1_json = r#"{
        "schema": 1,
        "day_brightness_pct": 84,
        "night_mode": "night",
        "maintenance_schedules": {
            "oil_flexible": false,
            "oil": { "enabled": true, "interval_km": 8047, "interval_months": 6, "last_reset_odo_km": 96000, "last_reset_utc_day": 20700 },
            "tires": { "enabled": true, "interval_km": 8047, "interval_months": 0, "last_reset_odo_km": 95000 },
            "scheduled": { "enabled": true, "interval_km": 12070, "interval_months": 12, "last_reset_odo_km": 94000, "last_reset_utc_day": 20650 }
        }
    }"#;
    fs::write(dir.join(SETTINGS_FILE_NAME), v1_json).unwrap();

    let mut store = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(store.settings().schema, CURRENT_SETTINGS_SCHEMA);
    assert_eq!(store.settings().day_brightness_pct, 84);
    assert_eq!(store.settings().night_mode, "night");
    let migrated = store.settings().maintenance_schedules.to_kodo();
    assert!(!migrated.has_any_fixed_schedule_enabled());
    assert!(!migrated.oil.enabled);
    assert!(!migrated.tires.enabled);
    assert!(!migrated.scheduled.enabled);
    assert_eq!(migrated.oil.last_reset_odo_km, None);
    assert_eq!(migrated.tires.last_reset_odo_km, None);
    assert_eq!(migrated.scheduled.last_reset_odo_km, None);

    // Future schema:2 user-opted-in schedules + explicit Oil opt-out MUST survive reboots intact.
    let mut opted_in = KodoMaintenanceSchedules {
        oil_user_disabled: true,
        ..KodoMaintenanceSchedules::default()
    };
    opted_in.tires.enabled = true;
    opted_in.tires.last_reset_odo_km = Some(98_420);
    assert!(store.set_maintenance_schedules(opted_in));
    assert!(store.flush().unwrap());

    let reloaded = GuestStorage::open(dir.clone(), 4 * 1024 * 1024);
    assert_eq!(reloaded.settings().schema, CURRENT_SETTINGS_SCHEMA);
    let kept = reloaded.settings().maintenance_schedules.to_kodo();
    assert!(kept.tires.enabled);
    assert_eq!(kept.tires.last_reset_odo_km, Some(98_420));
    assert!(kept.oil_user_disabled);
    assert!(!kept.oil.enabled);

    let _ = fs::remove_dir_all(&dir);
}

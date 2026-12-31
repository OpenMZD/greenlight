// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit test suite for the Layer-2 CMU compositor supervisor.

mod boot_and_drm_tests;
mod bt_pairing_tests;
mod camera_tests;
mod dev_sync_tests;
mod fm_tests;
mod input_and_modal_tests;
mod power_and_backlight_tests;
mod settings_and_vehicle_tests;

use super::FrameClock;
use super::drm_flip::{DemandHostReadiness, DemandSceneState, is_demand_carplay_eligible};
use crate::guest_storage::GuestStorage;
use greenlight_kodo::state::KodoFrameState;
use mzd_protocol::BluetoothDevice;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(super) fn tmp_storage(tag: &str) -> GuestStorage {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(format!("/tmp/gl-sup-{tag}-{}-{ns}", std::process::id()));
    GuestStorage::open(dir, 1024 * 1024)
}

pub(super) fn make_clock(now: Instant, now_ms: u64, elapsed_s: f64) -> FrameClock {
    FrameClock {
        now,
        now_ms,
        elapsed_s,
    }
}

pub(super) fn make_bt_device(
    address: &str,
    name: &str,
    connected: bool,
    connecting: bool,
) -> BluetoothDevice {
    BluetoothDevice {
        address: address.into(),
        name: name.into(),
        connected,
        connecting,
    }
}

pub(super) fn settled_demand_eligible(ef: &KodoFrameState) -> bool {
    is_demand_carplay_eligible(
        DemandHostReadiness {
            host_ready: true,
            video_ipc_connected: true,
            guest_warmed_emitted: true,
        },
        DemandSceneState {
            rev_hw: false,
            in_live_carplay: true,
            in_transition: false,
        },
        ef,
    )
}

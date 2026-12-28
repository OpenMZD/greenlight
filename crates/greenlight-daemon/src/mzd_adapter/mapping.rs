// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure stateless conversions between Layer-1 `mzd-protocol` wire types and `greenlight-kodo` UI
//! state (audio streams, volume taper scaling, Rule-05 capability masks, lifecycle, and USB bundles).

use greenlight_kodo::state::{
    AUDIO_EQ_UI_ORDER, AudioStream as KodoAudioStream, InterlockBlockReason, KodoInput,
    KodoVehicleState, LifecycleOpState, StorageMode as KodoStorageMode, SystemLifecycleUiState,
    UsbOsBundleUi, VEHICLE_BCM_COUNT, VEHICLE_BCM_UI_ORDER, VehicleInterlockState,
    audio_eq_param_slot, vehicle_setting_key_slot,
};
use mzd_protocol::{
    AudioStream as MzdAudioStream, CapabilitySupport, GuestStorageBacking, HalCommand, HalHello,
    InterlockBlock, StateSnapshot, UsbBundleInfo, VehicleSettingKey as MzdVehicleSettingKey,
    VolumeEventOrigin, VolumeUiEvent,
};

/// Stable, zero-allocation command name for fail-loud HAL send & NACK diagnostics.
pub fn hal_command_label(cmd: &HalCommand) -> &'static str {
    match cmd {
        HalCommand::GuestReady { .. } => "GuestReady",
        HalCommand::GuestHeartbeat { .. } => "GuestHeartbeat",
        HalCommand::PowerdownReady => "PowerdownReady",
        HalCommand::ClaimDrmMaster => "ClaimDrmMaster",
        HalCommand::DrmYielded => "DrmYielded",
        HalCommand::SetVolume { .. } => "SetVolume",
        HalCommand::AdjustVolume { .. } => "AdjustVolume",
        HalCommand::SetMute { .. } => "SetMute",
        HalCommand::SetAudioFocus { .. } => "SetAudioFocus",
        HalCommand::SetEq { .. } => "SetEq",
        HalCommand::SetVolumeHudHold { .. } => "SetVolumeHudHold",
        HalCommand::TuneRadio { .. } => "TuneRadio",
        HalCommand::SeekRadio { .. } => "SeekRadio",
        HalCommand::SetBrightness { .. } => "SetBrightness",
        HalCommand::SetNightMode { .. } => "SetNightMode",
        HalCommand::SetNightTrimStep { .. } => "SetNightTrimStep",
        HalCommand::SetScreenOff { .. } => "SetScreenOff",
        HalCommand::SetScreenOffTimeout { .. } => "SetScreenOffTimeout",
        HalCommand::SetBacklightScale { .. } => "SetBacklightScale",
        HalCommand::SetHudNav { .. } => "SetHudNav",
        HalCommand::ClearHud { .. } => "ClearHud",
        HalCommand::SetHudBrightness { .. } => "SetHudBrightness",
        HalCommand::SetVehicleSetting { .. } => "SetVehicleSetting",
        HalCommand::MaintenanceAction(_) => "MaintenanceAction",
        HalCommand::SetRadioCoex { .. } => "SetRadioCoex",
        HalCommand::BtStartPairing => "BtStartPairing",
        HalCommand::BtCancelPairing => "BtCancelPairing",
        HalCommand::BtDisconnect { .. } => "BtDisconnect",
        HalCommand::BtForget { .. } => "BtForget",
        HalCommand::BtClearAll => "BtClearAll",
        HalCommand::BtRespondSsp { .. } => "BtRespondSsp",
        HalCommand::SyncGuestStorage => "SyncGuestStorage",
        HalCommand::RebootStock => "RebootStock",
        HalCommand::EnterBootMenu => "EnterBootMenu",
        HalCommand::UsbUpdate { .. } => "UsbUpdate",
        _ => "HalCommand",
    }
}

/// Map `mzd_protocol::AudioStream` onto Kodo's 3-stream visual indicator (`Music`/`Nav`/`Phone`).
pub const fn mzd_stream_to_kodo(stream: MzdAudioStream) -> KodoAudioStream {
    match stream {
        MzdAudioStream::Media => KodoAudioStream::Music,
        MzdAudioStream::Nav | MzdAudioStream::Chime => KodoAudioStream::Nav,
        MzdAudioStream::Voice | MzdAudioStream::Call => KodoAudioStream::Phone,
    }
}

/// Map Kodo's 3-stream indicator onto `mzd_protocol::AudioStream`.
pub const fn kodo_stream_to_mzd(stream: KodoAudioStream) -> MzdAudioStream {
    match stream {
        KodoAudioStream::Music => MzdAudioStream::Media,
        KodoAudioStream::Nav => MzdAudioStream::Nav,
        KodoAudioStream::Phone => MzdAudioStream::Call,
    }
}

/// Map Kodo's 3-stream indicator back to `mzd_protocol::AudioStream`, preserving the exact
/// Layer-1 latched sub-stream (`Voice` vs `Call`, `Chime` vs `Nav`) when the Kodo bucket matches.
pub const fn kodo_stream_to_mzd_with_latch(
    stream: KodoAudioStream,
    last_latched: Option<MzdAudioStream>,
) -> MzdAudioStream {
    if let Some(latched) = last_latched
        && matches!(
            (stream, latched),
            (KodoAudioStream::Music, MzdAudioStream::Media)
                | (
                    KodoAudioStream::Nav,
                    MzdAudioStream::Nav | MzdAudioStream::Chime
                )
                | (
                    KodoAudioStream::Phone,
                    MzdAudioStream::Voice | MzdAudioStream::Call
                )
        )
    {
        return latched;
    }
    kodo_stream_to_mzd(stream)
}

/// Scale authoritative Layer-1 hardware volume (`0..=max_volume`) onto Kodo's `0..=40` volume bar
/// without imposing any synthetic Guest-side floor clamp (Layer 1 owns stream floors).
pub const fn mzd_vol_to_kodo(level: u8, max_volume: u8) -> u8 {
    let max_v = if max_volume == 0 { 63 } else { max_volume };
    let clamped = if level > max_v { max_v } else { level };
    let scaled = ((clamped as u32 * 40 + (max_v as u32 / 2)) / max_v as u32) as u8;
    if scaled > 40 { 40 } else { scaled }
}

/// Scale Kodo's `0..=40` touch-drag volume bar onto hardware volume (`0..=max_volume`).
pub const fn kodo_vol_to_mzd(level: u8, max_volume: u8) -> u8 {
    let max_v = if max_volume == 0 { 63 } else { max_volume };
    let clamped = if level > 40 { 40 } else { level };
    let scaled = ((clamped as u32 * max_v as u32 + 20) / 40) as u8;
    if scaled > max_v { max_v } else { scaled }
}

/// Convert an authoritative, deglitched `mzdd` [`VolumeUiEvent`] into [`KodoInput::VolumeUiSync`].
pub const fn mzd_volume_ui_to_kodo_input(ui: VolumeUiEvent) -> KodoInput {
    KodoInput::VolumeUiSync {
        display_stream: mzd_stream_to_kodo(ui.display_stream),
        latched_stream: mzd_stream_to_kodo(ui.latched_stream),
        level: mzd_vol_to_kodo(ui.level, ui.max_level),
        music_muted: ui.music_muted,
        show_overlay: ui.user_initiated,
        is_user_mute: matches!(ui.event_origin, VolumeEventOrigin::UserMute),
    }
}

/// Hydrate a strictly Rule-05-compliant [`KodoVehicleState`] from `mzdd`'s [`HalHello`],
/// preserving live EQ/BCM values from `prev`.
pub fn mzd_hello_to_kodo_vehicle_state(
    hello: &HalHello,
    prev: &KodoVehicleState,
) -> KodoVehicleState {
    let mut st = *prev;
    st.bose_amp_present = hello.bose_amp;
    st.hud_verified = hello.has_hud
        && hello.hud_support == CapabilitySupport::Verified
        && hello.hud_live_tx_enabled;
    st.eq_verified = [false; 7];
    st.bcm_verified = [false; VEHICLE_BCM_COUNT];

    for &param in &AUDIO_EQ_UI_ORDER {
        st.eq_verified[audio_eq_param_slot(param)] = hello.is_eq_live(param);
    }

    for &key in &VEHICLE_BCM_UI_ORDER {
        if let Some(slot) = vehicle_setting_key_slot(key) {
            st.bcm_verified[slot] = hello.is_setting_live(key);
        }
    }
    // Preserve string-key descriptor compatibility if a Layer-1 server sends `key_id == Custom`.
    for desc in &hello.vehicle_settings {
        if desc.key_id == MzdVehicleSettingKey::Custom
            && desc.support == CapabilitySupport::Verified
            && desc.live_tx
            && let Some(slot) =
                vehicle_setting_key_slot(MzdVehicleSettingKey::from_key_str(&desc.key))
        {
            st.bcm_verified[slot] = true;
        }
    }
    st
}

/// Map `HalEvent::Lifecycle` + live `StateSnapshot` onto Kodo's System Settings UI state.
pub fn mzd_lifecycle_to_kodo_ui(
    snap: &StateSnapshot,
    storage: GuestStorageBacking,
    can_uninstall: bool,
    first_boot_notice: bool,
    interlock_block: InterlockBlock,
) -> SystemLifecycleUiState {
    let block = match interlock_block {
        InterlockBlock::None => None,
        InterlockBlock::Reverse => Some(InterlockBlockReason::ReverseEngaged),
        InterlockBlock::NotParked => {
            if snap.speed_kph_x10 > 0 {
                Some(InterlockBlockReason::VehicleMoving)
            } else {
                Some(InterlockBlockReason::NotParked)
            }
        }
        InterlockBlock::AccOff => Some(InterlockBlockReason::AccOff),
        InterlockBlock::LowBattery => Some(InterlockBlockReason::LowBattery),
        InterlockBlock::StaleVip => Some(InterlockBlockReason::VipTelemetryStale),
        InterlockBlock::UnverifiedBackup => Some(InterlockBlockReason::BackupUnverified),
    };
    let vehicle_parked = !snap.is_reverse()
        && snap.speed_kph_x10 == 0
        && !matches!(
            interlock_block,
            InterlockBlock::NotParked | InterlockBlock::StaleVip | InterlockBlock::Reverse
        );
    SystemLifecycleUiState {
        storage_mode: match storage {
            GuestStorageBacking::Boot1 => KodoStorageMode::InternalPersistent,
            GuestStorageBacking::Removable => KodoStorageMode::LiveUsbPersistent,
            GuestStorageBacking::Memory => KodoStorageMode::RamOnly,
        },
        sd_card_present: false,
        direct_ibc_installed: can_uninstall,
        live_usb_try: snap.is_live_usb(),
        first_boot_usb_notice: first_boot_notice,
        safety: VehicleInterlockState {
            parked: vehicle_parked,
            speed_kph_x10: snap.speed_kph_x10,
            block,
        },
        usb_key: None,
        op_state: LifecycleOpState::Idle,
    }
}

/// Map Layer-1 `EvtUsbBundleReady` (`0x0015`) into Kodo's zero-allocation [`UsbOsBundleUi`].
pub fn mzd_usb_bundle_to_kodo_ui(info: &UsbBundleInfo) -> Option<UsbOsBundleUi> {
    if !info.present {
        return None;
    }
    let label = info.display_label();
    let fp = if !info.sha256.trim().is_empty() {
        info.sha256.trim().to_owned()
    } else {
        format!(
            "{}|{}|{}",
            info.bundle_dir.trim(),
            label,
            u8::from(info.can_install)
        )
    };
    Some(UsbOsBundleUi::new(
        &info.name,
        &info.version,
        &fp,
        info.can_install,
    ))
}

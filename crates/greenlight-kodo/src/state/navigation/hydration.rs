//! External telemetry, status notice, FM RDS, and USB track hydration setters.

use super::super::{
    AudioSource, FM_PRESETS, FmMode, KodoAction, KodoEngine, LiveRdsOverlay, RowText, SettingKind,
    SettingRowId, StackStr, UsbDriveState, UsbTrack, freq_to_x, preset_center_x,
};

impl KodoEngine {
    /// Immediately snap the manual/auto `SCREEN_OFF` optical curtain without animation
    /// (used on cold boot when Layer-1 `MzdFlags::SCREEN_OFF` is already asserted).
    pub fn snap_screen_off_curtain(&mut self, off: bool) {
        self.screen_curtain.snap(off);
        self.sync_frame_immediate();
    }

    /// Update the displayed `Settings -> System -> Greenlight` OS version row.
    pub fn set_os_version(&mut self, os_version: &str) {
        self.system_os_text.set_trunc(os_version);
        let os_text = self.system_os_text;
        if let Some(r) = self.find_setting_row_mut(SettingRowId::SystemOsVersion) {
            r.kind = SettingKind::Info {
                val: RowText::Dynamic(os_text),
            };
        }
        self.sync_frame_immediate();
    }

    /// Update live hardware & persistence telemetry rows in `CarPlay` and `System` (#29).
    pub fn set_system_telemetry(
        &mut self,
        storage: &str,
        os_version: &str,
        vip_link: &str,
        carplay_status: &str,
    ) {
        self.carplay_status_text.set_trunc(carplay_status);
        self.system_storage_text.set_trunc(storage);
        self.system_os_text.set_trunc(os_version);
        self.system_vip_text.set_trunc(vip_link);
        if let Some(r) = self.find_setting_row_mut(SettingRowId::CarPlayStatus) {
            r.kind = SettingKind::Info {
                val: RowText::from_dynamic(carplay_status),
            };
        }
        if let Some(r) = self.find_setting_row_mut(SettingRowId::SystemStorage) {
            r.kind = SettingKind::Info {
                val: RowText::from_dynamic(storage),
            };
        }
        if let Some(r) = self.find_setting_row_mut(SettingRowId::SystemOsVersion) {
            r.kind = SettingKind::Info {
                val: RowText::from_dynamic(os_version),
            };
        }
        if let Some(r) = self.find_setting_row_mut(SettingRowId::SystemVipLink) {
            r.kind = SettingKind::Info {
                val: RowText::from_dynamic(vip_link),
            };
        }
        self.sync_frame_immediate();
    }

    /// Update the real USB drive state and scanned track list (#29).
    pub fn set_usb_tracks(&mut self, drive_state: UsbDriveState, tracks: &[UsbTrack]) {
        self.audio.usb_drive_state = drive_state;
        self.usb_tracks.clear();
        self.usb_tracks.extend_from_slice(tracks);
        if self.usb_tracks.is_empty() {
            self.audio.usb_idx = 0;
            self.audio.usb_playing = false;
        } else if self.audio.usb_idx >= self.usb_tracks.len() {
            self.audio.usb_idx = 0;
        }
        self.sync_frame_immediate();
    }

    /// Display a brief, calm, zero-box status notice (e.g. if `CMUBOOT` is unavailable in bench/sim).
    pub fn set_status_notice(&mut self, msg: Option<&str>) {
        match msg {
            Some(s) if !s.is_empty() => {
                self.status_notice.set_trunc(s);
                self.status_notice_timer = 3.5;
            }
            _ => {
                self.status_notice.clear();
                self.status_notice_timer = 0.0;
            }
        }
        self.sync_frame_immediate();
    }

    /// Display a calm bottom status notice for an explicit duration in seconds (#55: 3.0 s Park guard).
    pub fn set_status_notice_for(&mut self, msg: &str, secs: f32) {
        if msg.is_empty() || secs <= 0.0 {
            self.status_notice.clear();
            self.status_notice_timer = 0.0;
        } else {
            self.status_notice.set_trunc(msg);
            self.status_notice_timer = secs;
        }
        self.sync_frame_immediate();
    }

    /// Update whether native FM tuning is currently available on this session.
    /// When unavailable, the FM screen explains the restriction before offering tuning.
    pub fn set_fm_tuner_available(&mut self, available: bool) {
        if self.audio.fm_tuner_available == available {
            return;
        }
        self.audio.fm_tuner_available = available;
        if !available {
            self.audio.fm_mode = FmMode::Presets;
        }
        self.sync_frame_immediate();
    }

    pub(crate) fn set_audio_source(&mut self, src: AudioSource) {
        let changed = self.audio.source != src;
        self.audio.source = src;
        self.audio.fm_mode = FmMode::Presets;
        if changed {
            self.push_action(KodoAction::SetAudioSource(src));
        }
    }

    pub(crate) fn set_tuned_freq(&mut self, freq: f32) {
        let changed = (self.audio.tuned_freq - freq).abs() > 0.005;
        self.audio.tuned_freq = freq;
        if changed {
            self.push_action(KodoAction::SetFmFrequencyKhz((freq * 1000.0).round() as u32));
        }
    }

    /// Update live UART5 RS-485 `jciTds` RDS metadata for the currently tuned FM station (zero-alloc).
    pub fn set_live_rds(
        &mut self,
        freq_khz: u32,
        ps: Option<&str>,
        pty: Option<&str>,
        rt: Option<&str>,
        stereo: bool,
    ) {
        let mut ps_buf = StackStr::<16>::new();
        if let Some(s) = ps {
            ps_buf.set_trunc(s.trim());
        }
        let mut pty_buf = StackStr::<24>::new();
        if let Some(s) = pty {
            pty_buf.set_trunc(s.trim());
        }
        let mut rt_buf = StackStr::<80>::new();
        if let Some(s) = rt {
            rt_buf.set_trunc(s.trim());
        }
        self.audio.live_rds = Some(LiveRdsOverlay {
            freq_khz,
            ps: ps_buf,
            pty: pty_buf,
            rt: rt_buf,
            stereo,
        });
    }

    pub fn clear_live_rds(&mut self) {
        self.audio.live_rds = None;
    }

    /// Silently hydrate the last tuned FM frequency (kHz) and matching preset highlight
    /// without emitting `KodoAction::SetFmFrequencyKhz` (used for boot hydration).
    pub fn set_tuned_freq_silent(&mut self, freq_khz: u32) {
        let freq_mhz = (freq_khz.clamp(87_500, 108_000) as f32) / 1000.0;
        self.audio.tuned_freq = freq_mhz;
        if let Some((idx, _)) = FM_PRESETS
            .iter()
            .enumerate()
            .find(|(_, p)| (p.freq - freq_mhz).abs() < 0.06)
        {
            self.audio.preset_idx = idx;
            self.springs.fm_preset_x.snap(preset_center_x(idx));
        }
        if self.audio.source == AudioSource::Fm {
            self.springs.fm_needle_x.snap(freq_to_x(freq_mhz));
        }
        self.sync_frame_immediate();
    }

    /// Silently hydrate the active native audio source (`Fm` vs `Usb`) without emitting
    /// `KodoAction::SetAudioSource` (used for boot hydration).
    pub fn set_audio_source_silent(&mut self, src: AudioSource) {
        self.audio.source = src;
        self.springs
            .usb_w
            .snap(if src == AudioSource::Usb { 1.0 } else { 0.0 });
        self.sync_frame_immediate();
    }

    /// Step the active native USB Audio track forward (`delta > 0`) or backward (`delta < 0`)
    /// regardless of the current foreground screen (used by steering-wheel `SwcTrackNext` /
    /// `SwcTrackPrev` when native USB audio owns playback).
    ///
    /// Resets elapsed track progress, marks USB playback active, updates `frame().audio.usb_idx`, and
    /// queues `KodoAction::UsbSelectTrack(new_idx)` so `UsbAudioPlayer` switches tracks cleanly.
    pub fn step_usb_track(&mut self, delta: i32) -> Option<usize> {
        if self.usb_tracks.is_empty() || delta == 0 {
            return None;
        }
        let len = self.usb_tracks.len() as i32;
        let next = ((self.audio.usb_idx as i32) + delta).rem_euclid(len) as usize;
        self.audio.usb_idx = next;
        self.usb_tracks[next].pos_s = 0.0;
        self.audio.usb_playing = true;
        self.ripple_energy = 1.0;
        self.push_action(KodoAction::UsbSelectTrack(next));
        self.sync_frame_immediate();
        Some(next)
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-2 CarPlay Continuity, Mode Arbitration, Button Routing & Night-Mode Sync.
//!
//! Pure Layer-2 coordinator composing private-field owning sub-controllers (`OemIconStore`,
//! `ContinuityLinkState`, `CarPlayVideoWatchdog`, `PairingCoexState`, `CarPlayReconnectPolicy`,
//! `ExplicitTargetTracker`, `CarPlayFocusController`, `ButtonTimingState`, `AudioNavController`,
//! `CarPlayHudNavController`, `LocationFeedController`) and emitting pure `mzd_protocol::HalCommand`s.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod audio_nav;
mod buttons;
mod continuity_controls;
mod continuity_session;
mod explicit_target;
mod focus;
mod hud_nav;
mod link_video;
mod location;
mod oem_icons;
mod reconnect;
#[cfg(unix)]
pub mod unix_ipc;

#[cfg(test)]
mod tests;

pub use audio_nav::{DEFAULT_NAV_MAZDA_STEP, mazda_nav_step_to_gain_db};
pub use buttons::{
    AC_HOME_PULSE_MS, BUTTON_DEBOUNCE_MS, DaemonDirective, button_router_config_from_env,
    car_key_to_hard_key, is_logged_hard_button,
};
pub use explicit_target::{
    ActiveCarPlayTransport, ConnectCarPlayRequest, EXPLICIT_CONNECT_TARGET_TIMEOUT_MS,
    ForgetCarPlayScope, PendingTargetState, normalize_device_name,
};
pub use focus::{CARPLAY_FOCUS_GRACE_MS, CarPlayFocus, PENDING_CARPLAY_VIDEO_TIMEOUT_MS};
pub use link_video::VIDEO_DISCONNECT_GRACE_MS;
pub use location::{
    GnssMapsAction, REAL_GNSS_BENCH_SUPPRESS_MS, build_carplay_nmea_sentences,
    gnss_obs_to_carplay_fix,
};
pub use oem_icons::{
    CANONICAL_OEM_ICON_DIR, LEGACY_OEM_ICON_DIR, load_oem_icons_with_search,
    materialize_embedded_oem_icons, try_load_oem_icons_in,
};
pub use reconnect::{
    CANCELLED_QUIESCE_AP_SETTLE_MS, CancelledQuiesceAction, CancelledQuiescePoll,
    CarPlayReconnectPolicy, PairingCoexState, PairingHandoffState, RecoveryDeferReason,
    RecoveryPowerReadiness, WIFI_STA_CONNECT_STALL_MS, WIFI_STA_EVICT_ALL_NON_SERVICE,
    WIFI_STA_EVICT_COOLDOWN_MS, is_valid_bt_mac, parse_ap_client_ipv4,
};

use audio_nav::AudioNavController;
use buttons::ButtonTimingState;
use explicit_target::{ActiveSessionIdentity, ExplicitTargetTracker};
use focus::{CarPlayFocusController, FocusClock, FocusOutboxes};
use hud_nav::CarPlayHudNavController;
use link_video::{CarPlayVideoWatchdog, ContinuityLinkState, VideoWatchdogStep};
use location::LocationFeedController;
use oem_icons::OemIconStore;
use reconnect::WifiStaEvictGuard;

use crate::clock_sync::PhoneTimeUpdate;
use greenlight_carplay::{
    ButtonRouter, ButtonRouterConfig, CallTimerTracker, CarPlayUiUrl, ContinuityCommand, Entity,
    ModeArbitrator, NightModeOverride, NightModeSync, OemIconSet,
};
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen};
use mzd_protocol::{BluetoothDevice, GnssFixObservation, HalCommand, HudGuidanceSource};
use std::collections::VecDeque;

/// Post-bond BT coexistence guard (`ms`) keeping `bt_coex_state = 1` so BlueZ post-SSP SDP
/// (`search_cb`) and iAP2 RFCOMM ch 19 never starve (`ETIMEDOUT 110`) on WL1285Q.
pub const PAIRING_HANDOFF_COEX_GUARD_MS: u64 = 2_500;
/// Earliest post-bond age (`ms`) at which a clean `connected: true -> false` BT ACL drop on the
/// newly paired phone (iAP2 `WifiCredentialsSent` + `LMP_DETACH`) may release the BT coex guard early.
pub const PAIRING_HANDOFF_EARLY_DROP_MIN_MS: u64 = 500;
/// Hard upper bound (`ms`) for post-bond pairing handoff protection if the new phone never connects.
pub const PAIRING_HANDOFF_TIMEOUT_MS: u64 = 15_000;
const MAX_OUTBOX_LEN: usize = 64;

pub(super) fn push_bounded<T>(q: &mut VecDeque<T>, item: T, queue_name: &'static str) {
    if q.len() >= MAX_OUTBOX_LEN {
        gl_warn!("SUBSYS_OUTBOX_OVERFLOW: queue={queue_name} cap={MAX_OUTBOX_LEN} dropping_oldest");
        let _ = q.pop_front();
    }
    q.push_back(item);
}

/// Pure Layer-2 CarPlay & Button Coordinator emitting `mzd_protocol::HalCommand`s.
pub struct GuestSubsystems {
    pub modes: ModeArbitrator,
    pub buttons: ButtonRouter,
    pub night_sync: NightModeSync,
    pub call_timer: CallTimerTracker,
    oem_icons: OemIconStore,
    link: ContinuityLinkState,
    video_watchdog: CarPlayVideoWatchdog,
    pairing_coex: PairingCoexState,
    reconnect_policy: CarPlayReconnectPolicy,
    sta_evict: WifiStaEvictGuard,
    active_session: ActiveSessionIdentity,
    explicit_target: ExplicitTargetTracker,
    focus: CarPlayFocusController,
    button_timing: ButtonTimingState,
    audio_nav: AudioNavController,
    hud_nav: CarPlayHudNavController,
    location: LocationFeedController,
    native_fm_active: bool,

    pub outbox_continuity: VecDeque<ContinuityCommand>,
    pub outbox_hal: VecDeque<HalCommand>,
    pub outbox_directives: VecDeque<DaemonDirective>,
    pub outbox_phone_time: VecDeque<PhoneTimeUpdate>,
}

impl GuestSubsystems {
    pub fn new(button_cfg: ButtonRouterConfig, oem_icons: Option<OemIconSet>) -> Self {
        Self {
            modes: ModeArbitrator::new(),
            buttons: ButtonRouter::new(button_cfg),
            night_sync: NightModeSync::new(false),
            call_timer: CallTimerTracker::new(),
            oem_icons: OemIconStore::new(oem_icons),
            link: ContinuityLinkState::default(),
            video_watchdog: CarPlayVideoWatchdog::default(),
            pairing_coex: PairingCoexState::Idle,
            reconnect_policy: CarPlayReconnectPolicy::Auto,
            sta_evict: WifiStaEvictGuard::default(),
            active_session: ActiveSessionIdentity::default(),
            explicit_target: ExplicitTargetTracker::default(),
            focus: CarPlayFocusController::default(),
            button_timing: ButtonTimingState::default(),
            audio_nav: AudioNavController::new(),
            hud_nav: CarPlayHudNavController::default(),
            location: LocationFeedController::new(),
            native_fm_active: false,
            outbox_continuity: VecDeque::new(),
            outbox_hal: VecDeque::new(),
            outbox_directives: VecDeque::new(),
            outbox_phone_time: VecDeque::new(),
        }
    }

    pub fn push_continuity(&mut self, cmd: ContinuityCommand) {
        push_bounded(&mut self.outbox_continuity, cmd, "continuity");
    }

    pub fn push_hal(&mut self, cmd: HalCommand) {
        push_bounded(&mut self.outbox_hal, cmd, "hal");
    }

    pub fn push_directive(&mut self, dir: DaemonDirective) {
        push_bounded(&mut self.outbox_directives, dir, "directives");
    }

    pub fn push_phone_time(&mut self, update: PhoneTimeUpdate) {
        push_bounded(&mut self.outbox_phone_time, update, "phone_time");
    }

    pub fn drain_phone_time_updates(&mut self) -> impl Iterator<Item = PhoneTimeUpdate> + '_ {
        self.outbox_phone_time.drain(..)
    }

    pub const fn is_audio_output_ready(&self) -> bool {
        self.audio_nav.is_audio_output_ready()
    }

    pub const fn is_media_muted(&self) -> bool {
        self.audio_nav.is_media_muted()
    }

    pub fn set_native_fm_active(&mut self, active: bool) {
        self.native_fm_active = active;
    }

    pub const fn latest_session_id(&self) -> u64 {
        self.active_session.latest_session_id()
    }

    pub fn is_carplay_tbt_active(&self) -> bool {
        self.modes.turn_by_turn_owner() == Some(Entity::Controller)
    }

    pub const fn is_bt_pairing_active(&self) -> bool {
        self.pairing_coex.is_pairing_window()
    }

    pub const fn is_pairing_handoff_active(&self) -> bool {
        self.pairing_coex.is_handoff_active()
    }

    pub const fn reconnect_policy(&self) -> &CarPlayReconnectPolicy {
        &self.reconnect_policy
    }

    pub fn is_call_active(&self) -> bool {
        self.audio_nav.is_call_active() || self.modes.phone_call_owner().is_some()
    }

    /// Advance cancelled-quiesce CarPlay recovery from the 60 Hz supervisor loop strictly after
    /// dispatching frame `KodoAction`s (so manual Connect/Disconnect/Forget/Pair actions in the
    /// same frame always supersede automatic recovery).
    pub fn tick_cancelled_quiesce_recovery(
        &mut self,
        now_ms: u64,
        power_awake: bool,
        engine: &KodoEngine,
        live_bt_devices: Option<&[BluetoothDevice]>,
    ) -> bool {
        let power = if power_awake && self.is_audio_output_ready() {
            RecoveryPowerReadiness::Awake
        } else {
            RecoveryPowerReadiness::Sleeping
        };
        let defer = if engine.hw_reverse_engaged() {
            RecoveryDeferReason::ReverseEngaged
        } else if self.is_call_active() {
            RecoveryDeferReason::ActiveCall
        } else if engine.frame().pairing.session.is_active() || self.is_bt_pairing_active() {
            RecoveryDeferReason::PairingActive
        } else {
            RecoveryDeferReason::None
        };
        let carplay_connected = self.modes.carplay_connected() || self.link.is_session_active();
        match self
            .reconnect_policy
            .poll_cancelled_quiesce_recovery(CancelledQuiescePoll {
                now_ms,
                power,
                defer,
                carplay_connected,
                live_bt_devices,
            }) {
            CancelledQuiesceAction::Wait => false,
            CancelledQuiesceAction::Connect { bt_mac } => {
                gl_log!(
                    "CARPLAY_CANCELLED_QUIESCE_RECOVER: sending ConnectSession(bt_mac={})",
                    bt_mac.as_deref().unwrap_or("<none>")
                );
                self.push_continuity(ContinuityCommand::ConnectSession { bt_mac });
                true
            }
            CancelledQuiesceAction::SuppressedForgotten { target_bt_mac } => {
                gl_log!(
                    "CARPLAY_CANCELLED_QUIESCE_RECOVER_SKIP: forgotten target_bt_mac={target_bt_mac}"
                );
                false
            }
        }
    }

    pub fn pairing_coex_state(&self) -> &PairingCoexState {
        &self.pairing_coex
    }

    pub const fn is_pending_carplay_foreground(&self) -> bool {
        self.focus.is_pending_foreground()
    }

    pub fn last_carplay_device(&self) -> Option<&str> {
        self.explicit_target.last_device()
    }

    pub const fn active_carplay_transport(&self) -> &ActiveCarPlayTransport {
        self.active_session.transport()
    }

    pub fn active_wireless_bt_mac(&self) -> Option<&str> {
        self.active_session.transport().wireless_bt_mac()
    }

    pub fn explicit_target_relation(
        &self,
        bt_mac: &str,
        device_name: Option<&str>,
    ) -> PendingTargetState {
        self.explicit_target.relation_to_device(bt_mac, device_name)
    }

    pub fn pairing_handoff_relation(&self, bt_mac: &str) -> PendingTargetState {
        self.pairing_coex.handoff_relation(bt_mac)
    }

    pub const fn carplay_focus(&self) -> CarPlayFocus {
        self.focus.focus()
    }

    pub fn take_carplay_media_request(&mut self) -> bool {
        self.focus.take_media_request()
    }

    pub fn can_switch_main_audio(&self) -> bool {
        self.audio_nav.can_switch_main_audio()
            && !self.modes.is_reverse_active()
            && self.modes.phone_call_owner().is_none()
            && self.modes.speech_state().is_none()
            && !self.carplay_focus().is_borrowed_by_controller()
            && !self
                .modes
                .is_borrowed(greenlight_carplay::ResourceKind::MainAudio)
    }

    /// Transfer main audio only. Keep video, calls and guidance in the same session.
    pub fn request_main_audio(&mut self, entity: Entity, now_ms: u64) {
        if self.modes.carplay_connected() {
            self.focus.expect_audio_echo(entity, now_ms, &self.modes);
            self.push_continuity(ContinuityCommand::ChangeModes {
                request: greenlight_carplay::ModeChangeRequest {
                    main_audio: Some(focus::take_anytime(entity)),
                    ..Default::default()
                },
            });
        }
    }

    pub const fn is_carplay_backgrounded(&self) -> bool {
        self.focus.is_backgrounded()
    }

    /// Attach OEM return icons loaded asynchronously after Frame 1 swaps, immediately
    /// pushing `SetOemIcons` if `/run/cprxd/control.sock` is already connected.
    pub fn set_oem_icons(&mut self, oem_icons: Option<OemIconSet>) {
        if let Some(cmd) = self
            .oem_icons
            .set_icons(oem_icons, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
    }

    pub fn set_audio_output_ready(&mut self, ready: bool) {
        if let Some(cmd) = self
            .audio_nav
            .set_audio_output_ready(ready, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
    }

    pub fn set_media_muted(&mut self, muted: bool) {
        if let Some(cmd) = self
            .audio_nav
            .set_media_muted(muted, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
    }

    pub fn on_night_mode_changed(&mut self, night_mode: bool) {
        if let Some(cmd) = self.night_sync.on_illumination_changed(night_mode) {
            self.push_continuity(cmd);
        }
    }

    pub fn set_night_override(&mut self, ov: NightModeOverride) {
        if let Some(cmd) = self.night_sync.set_override(ov) {
            self.push_continuity(cmd);
        }
    }

    pub fn on_bose_amp_changed(&mut self, bose_amp: bool, now_ms: u64) {
        let connected = self.link.is_connected();
        let out = &mut self.outbox_continuity;
        self.audio_nav
            .on_bose_amp_changed(bose_amp, now_ms, connected, |cmd| {
                push_bounded(out, cmd, "continuity");
            });
    }

    pub fn sync_nav_hud_hold(&mut self, nav_hud_hold_active: bool, now_ms: u64) {
        if let Some(cmd) =
            self.audio_nav
                .sync_nav_hud_hold(nav_hud_hold_active, now_ms, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
    }

    pub fn on_nav_volume_ui(&mut self, level: u8, max_level: u8) {
        if let Some(cmd) =
            self.audio_nav
                .on_nav_volume_ui(level, max_level, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
    }

    /// Idempotent, level-driven hardware Reverse synchronization reconciling `KodoEngine`
    /// (single authoritative Reverse owner), `ModeArbitrator`, and CarPlay `Borrow`/`Unborrow`.
    pub fn sync_reverse_state(
        &mut self,
        hw_reverse: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        let mut out = FocusOutboxes {
            continuity: &mut self.outbox_continuity,
            directives: &mut self.outbox_directives,
        };
        self.focus.sync_reverse_state(
            hw_reverse,
            FocusClock { now_ms, now_s },
            &mut self.modes,
            engine,
            &mut out,
        );
        if let Some(cmd) = self.hud_nav.on_reverse_changed(hw_reverse) {
            self.push_hal(cmd);
        }
    }

    pub fn defer_hud_nav_while_reverse(&mut self, cmd: HalCommand) {
        self.hud_nav.defer_queued_set_hud_nav(cmd);
    }

    pub fn on_reverse_changed(
        &mut self,
        engaged: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        self.sync_reverse_state(engaged, now_ms, engine, now_s);
    }

    pub fn on_video_stream_live(
        &mut self,
        video_live: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> bool {
        if self.is_bt_pairing_active() && video_live {
            return false;
        }
        let was_connected = self.modes.carplay_connected();
        let step = self
            .video_watchdog
            .observe(video_live, now_ms, self.link, was_connected);
        match step {
            VideoWatchdogStep::NoOp | VideoWatchdogStep::BecameInactive => false,
            VideoWatchdogStep::RemainedLive => {
                if self.focus.is_pending_foreground() {
                    let mut out = FocusOutboxes {
                        continuity: &mut self.outbox_continuity,
                        directives: &mut self.outbox_directives,
                    };
                    self.focus.resolve_pending_foreground_on_video_live(
                        FocusClock { now_ms, now_s },
                        &mut self.modes,
                        engine,
                        &mut out,
                    )
                } else {
                    false
                }
            }
            VideoWatchdogStep::BecameLive => {
                let promoted = if self.focus.is_pending_foreground() {
                    let mut out = FocusOutboxes {
                        continuity: &mut self.outbox_continuity,
                        directives: &mut self.outbox_directives,
                    };
                    self.focus.resolve_pending_foreground_on_video_live(
                        FocusClock { now_ms, now_s },
                        &mut self.modes,
                        engine,
                        &mut out,
                    )
                } else {
                    false
                };
                if !self.link.is_session_active() {
                    self.on_carplay_connected(true, now_ms, engine, now_s);
                }
                (!was_connected && engine.frame().screen == Screen::CarPlay) || promoted
            }
        }
    }

    pub fn sync_local_screen_owner(
        &mut self,
        screen: Screen,
        now_ms: u64,
        engine: &mut KodoEngine,
        _now_s: f64,
    ) {
        let mut out = FocusOutboxes {
            continuity: &mut self.outbox_continuity,
            directives: &mut self.outbox_directives,
        };
        self.focus
            .sync_local_screen_owner(screen, now_ms, &mut self.modes, engine, &mut out);
    }

    pub fn on_wake_from_sleep(&mut self, now_ms: u64, engine: &mut KodoEngine, _now_s: f64) {
        let mut out = FocusOutboxes {
            continuity: &mut self.outbox_continuity,
            directives: &mut self.outbox_directives,
        };
        self.focus
            .on_wake_from_sleep(now_ms, &mut self.modes, engine, &mut out);
    }

    pub fn focus_carplay(
        &mut self,
        request_ui: Option<CarPlayUiUrl>,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        let mut out = FocusOutboxes {
            continuity: &mut self.outbox_continuity,
            directives: &mut self.outbox_directives,
        };
        self.focus.focus_carplay(
            request_ui,
            FocusClock { now_ms, now_s },
            &mut self.modes,
            engine,
            &mut out,
        );
    }

    pub fn return_from_carplay(&mut self, now_ms: u64, engine: &mut KodoEngine, now_s: f64) {
        if engine.frame().screen == Screen::CarPlay {
            engine.handle_input(KodoInput::ToggleReturnFromCarPlay, now_s);
        }
        let target = engine.frame().screen;
        self.sync_local_screen_owner(target, now_ms, engine, now_s);
    }

    pub fn on_native_nav_cancelled(&mut self, clear_hud: bool) {
        if clear_hud {
            self.push_hal(HalCommand::ClearHud {
                source: HudGuidanceSource::NativeMaps,
            });
        }
    }

    pub fn on_gnss_fix(&mut self, obs: &GnssFixObservation, now_ms: u64) -> GnssMapsAction {
        let (action, cont_cmd) = self.location.on_gnss_fix(obs, now_ms);
        if let Some(cmd) = cont_cmd {
            self.push_continuity(cmd);
        }
        action
    }

    pub fn tick(&mut self, now_ms: u64, engine: &mut KodoEngine, now_s: f64) {
        if self.pairing_coex.tick(now_ms) {
            self.push_hal(HalCommand::SetRadioCoex {
                wifi_priority: true,
            });
        }
        self.explicit_target.tick_expire(now_ms);
        {
            let mut out = FocusOutboxes {
                continuity: &mut self.outbox_continuity,
                directives: &mut self.outbox_directives,
            };
            self.focus.tick_pending_foreground(
                FocusClock { now_ms, now_s },
                &mut self.modes,
                engine,
                &mut out,
            );
        }
        if let Some(dir) = self.button_timing.poll_ac_home_release(now_ms) {
            self.push_directive(dir);
        }
        if let Some(cmd) = self
            .audio_nav
            .tick_nav_split_tail(now_ms, self.link.is_connected())
        {
            self.push_continuity(cmd);
        }
        if self.video_watchdog.tick_expired(now_ms, self.link) {
            self.on_carplay_connected(false, now_ms, engine, now_s);
        }
        self.tick_button_router(now_ms, engine, now_s);
        if self.audio_nav.is_call_active() {
            engine.handle_input(
                KodoInput::CallTimerSync(self.call_timer.elapsed_secs(now_ms)),
                now_s,
            );
        }
        if let Some(cmd) = self.location.tick_bench_feed(now_ms) {
            self.push_continuity(cmd);
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_location_streaming(&self) -> bool {
        self.location.is_streaming()
    }

    #[cfg(test)]
    pub(crate) fn active_location_mask(&self) -> greenlight_carplay::NmeaSentenceMask {
        self.location.active_mask()
    }

    #[cfg(test)]
    pub(crate) fn last_carplay_bt_mac(&self) -> Option<&str> {
        self.explicit_target.last_bt_mac()
    }
}

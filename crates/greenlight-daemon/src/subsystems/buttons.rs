// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical Mazda Commander & steering-wheel button debounce, AC Home pulse timing,
//! modal/pending-foreground preemption, SWC native track routing, and [`RouteAction`] dispatch.

use super::GuestSubsystems;
use greenlight_carplay::{
    ButtonRouterConfig, CarPlayHidAction, CarPlayUiUrl, CommanderHomeMapping, ContinuityCommand,
    Entity, FavoritesMapping, NativeDestination, RouteAction,
};
use greenlight_kodo::state::{
    AudioSource, HOME_STOP_CARPLAY, HardKey, KodoEngine, KodoInput, LifecycleOpState, Screen,
};
use mzd_protocol::{CarKey, HalCommand};

pub const BUTTON_DEBOUNCE_MS: u64 = 40;
pub const AC_HOME_PULSE_MS: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonDirective {
    CarPlayHidHome { pressed: bool },
    CarPlayHidBack { pressed: bool },
    StopNativeUsbAudio,
    PauseNativeUsbAudio,
    ResumeNativeUsbAudio,
    ForwardToKodo(HardKey),
    ForwardKeyReleaseToKodo(HardKey),
}

pub fn button_router_config_from_env() -> ButtonRouterConfig {
    let mut cfg = ButtonRouterConfig::default();
    if let Ok(v) = std::env::var("GREENLIGHT_HOME_MODE") {
        match v.trim().to_ascii_lowercase().as_str() {
            "fav" | "favorites" => {
                cfg.home_mapping = CommanderHomeMapping::StockMazda;
                cfg.favorites_mapping = FavoritesMapping::ToggleCarPlayGreenlight;
            }
            "short" => {
                cfg.home_mapping = CommanderHomeMapping::ShortExitsToGreenlight;
                cfg.favorites_mapping = FavoritesMapping::NativeFavorites;
            }
            "" => {}
            other => {
                gl_warn!(
                    "GREENLIGHT_HOME_MODE_ERR: unsupported value '{other}' (expected 'fav'|'short') — using default"
                );
            }
        }
    }
    cfg
}

/// Human-rate steering-wheel & console mode keys logged to `mzd-guest.log` for real-car routing
/// transparency (excludes high-rate Commander D-pad scrolling/push navigation).
pub const fn is_logged_hard_button(key: CarKey) -> bool {
    matches!(
        key,
        CarKey::SwcVoice
            | CarKey::SwcTrackNext
            | CarKey::SwcTrackPrev
            | CarKey::SwcCallAnswer
            | CarKey::SwcCallHangup
            | CarKey::Music
            | CarKey::Nav
            | CarKey::Home
            | CarKey::Favorites
    )
}

pub const fn car_key_to_hard_key(key: CarKey) -> Option<HardKey> {
    match key {
        CarKey::Home => Some(HardKey::Home),
        CarKey::Back => Some(HardKey::Back),
        CarKey::Nav => Some(HardKey::Nav),
        CarKey::Music => Some(HardKey::Music),
        CarKey::CommanderPush => Some(HardKey::CommanderPush),
        CarKey::CommanderUp => Some(HardKey::Up),
        CarKey::CommanderDown => Some(HardKey::Down),
        CarKey::CommanderLeft => Some(HardKey::Left),
        CarKey::CommanderRight => Some(HardKey::Right),
        _ => None,
    }
}

/// Owned button-press debouncer and AC Home 100 ms HID release pulse timer.
#[derive(Debug, Default)]
pub(super) struct ButtonTimingState {
    ac_home_release_at_ms: Option<u64>,
    last_button_press: Option<(CarKey, u64)>,
}

impl ButtonTimingState {
    /// Returns `true` when this key-down should be dropped as a mechanical bounce (`< 40 ms`).
    pub(super) fn should_debounce_press(&mut self, key: CarKey, now_ms: u64) -> bool {
        if let Some((prev_k, prev_ms)) = self.last_button_press
            && prev_k == key
            && now_ms.saturating_sub(prev_ms) < BUTTON_DEBOUNCE_MS
        {
            return true;
        }
        self.last_button_press = Some((key, now_ms));
        false
    }

    pub(super) fn arm_ac_home_release(&mut self, now_ms: u64) {
        self.ac_home_release_at_ms = Some(now_ms.saturating_add(AC_HOME_PULSE_MS));
    }

    pub(super) fn poll_ac_home_release(&mut self, now_ms: u64) -> Option<DaemonDirective> {
        if let Some(rel_at) = self.ac_home_release_at_ms
            && now_ms >= rel_at
        {
            self.ac_home_release_at_ms = None;
            return Some(DaemonDirective::CarPlayHidHome { pressed: false });
        }
        None
    }
}

impl GuestSubsystems {
    pub fn handle_button(
        &mut self,
        key: CarKey,
        pressed: bool,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        if pressed && self.button_timing.should_debounce_press(key, now_ms) {
            return;
        }
        let rev_hw = engine.hw_reverse_engaged();
        let modal_blocking = !rev_hw
            && (engine.frame().confirm.active.is_some()
                || !matches!(engine.frame().lifecycle_op_visible, LifecycleOpState::Idle));

        if !pressed {
            if let Some(hk) = car_key_to_hard_key(key) {
                self.push_directive(DaemonDirective::ForwardKeyReleaseToKodo(hk));
            }
            if modal_blocking {
                self.buttons.cancel_pending_home();
                return;
            }
            let act = self.buttons.handle_button(key, false, now_ms, &self.modes);
            if is_logged_hard_button(key) && !matches!(act, RouteAction::None) {
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=false action={act:?} screen={:?} cp_conn={} main_audio={:?}",
                    engine.frame().screen,
                    self.modes.carplay_connected(),
                    self.modes.main_audio_owner(),
                );
            }
            self.apply_route_action(act, now_ms, engine, now_s);
            return;
        }

        if modal_blocking && self.forward_button_to_modal(key, engine) {
            return;
        }
        if !rev_hw
            && self.focus.is_pending_foreground()
            && engine.frame().screen != Screen::CarPlay
            && (car_key_to_hard_key(key).is_some() || key == CarKey::Favorites)
            && self.handle_button_during_pending_foreground(key, now_ms, engine, now_s)
        {
            return;
        }

        let act = self.buttons.handle_button(key, true, now_ms, &self.modes);
        if matches!(act, RouteAction::None) {
            if self.try_handle_native_swc_track(key, engine) {
                return;
            }
            if is_logged_hard_button(key) {
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=true action=None screen={:?} cp_conn={} main_audio={:?}",
                    engine.frame().screen,
                    self.modes.carplay_connected(),
                    self.modes.main_audio_owner(),
                );
            }
            if key != CarKey::Home
                && let Some(hk) = car_key_to_hard_key(key)
            {
                self.push_directive(DaemonDirective::ForwardToKodo(hk));
            }
        } else {
            if is_logged_hard_button(key) {
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=true action={act:?} screen={:?} cp_conn={} main_audio={:?}",
                    engine.frame().screen,
                    self.modes.carplay_connected(),
                    self.modes.main_audio_owner(),
                );
            }
            self.apply_route_action(act, now_ms, engine, now_s);
        }
    }

    pub(super) fn tick_button_router(&mut self, now_ms: u64, engine: &mut KodoEngine, now_s: f64) {
        if !engine.hw_reverse_engaged()
            && (engine.frame().confirm.active.is_some()
                || !matches!(engine.frame().lifecycle_op_visible, LifecycleOpState::Idle))
        {
            self.buttons.cancel_pending_home();
        } else {
            let timed = self.buttons.tick(now_ms, &self.modes);
            if !matches!(timed, RouteAction::None) {
                gl_log!(
                    "BUTTON_ROUTE: key=Home pressed=hold action={timed:?} screen={:?} cp_conn={} main_audio={:?}",
                    engine.frame().screen,
                    self.modes.carplay_connected(),
                    self.modes.main_audio_owner(),
                );
                self.apply_route_action(timed, now_ms, engine, now_s);
            }
        }
    }

    fn forward_button_to_modal(&mut self, key: CarKey, engine: &KodoEngine) -> bool {
        self.buttons.cancel_pending_home();
        let modal_hk = car_key_to_hard_key(key)
            .or_else(|| (key == CarKey::Favorites).then_some(HardKey::Back));
        let Some(hk) = modal_hk else {
            return false;
        };
        if is_logged_hard_button(key) {
            gl_log!(
                "BUTTON_ROUTE: key={key:?} pressed=true action=ModalForward({hk:?}) screen={:?} cp_conn={} main_audio={:?}",
                engine.frame().screen,
                self.modes.carplay_connected(),
                self.modes.main_audio_owner(),
            );
        }
        self.push_directive(DaemonDirective::ForwardToKodo(hk));
        true
    }

    fn handle_button_during_pending_foreground(
        &mut self,
        key: CarKey,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) -> bool {
        let (cur_screen, is_home_carplay_tile, back_on_native_home) = {
            let f = engine.frame();
            let on_home_clear = f.screen == Screen::Home
                && !f.pairing.horizon.is_device_horizon_open()
                && !f.pairing.horizon.is_pairing_open()
                && !f.pairing.session.is_active()
                && f.confirm.active.is_none();
            (
                f.screen,
                on_home_clear && f.home_idx == HOME_STOP_CARPLAY && !engine.is_boot_veil_active(),
                f.screen == Screen::Home
                    && !f.pairing.horizon.is_pairing_open()
                    && !f.pairing.horizon.is_device_horizon_open()
                    && f.confirm.active.is_none(),
            )
        };
        let fav_toggles_carplay =
            self.buttons.config().favorites_mapping == FavoritesMapping::ToggleCarPlayGreenlight;

        if key == CarKey::CommanderPush && is_home_carplay_tile {
            self.push_continuity(ContinuityCommand::RequestKeyframe);
            return true;
        }
        if self.modes.carplay_connected() {
            let pending_deep_link = match key {
                CarKey::Music if self.modes.main_audio_owner() == Entity::Controller => {
                    Some(CarPlayUiUrl::NowPlaying)
                }
                CarKey::Nav if self.modes.turn_by_turn_owner() != Some(Entity::Accessory) => {
                    Some(CarPlayUiUrl::Maps)
                }
                _ => None,
            };
            if let Some(url) = pending_deep_link {
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=true action=EnterCarPlay(pending_fg, {url:?}) screen={cur_screen:?} cp_conn=true main_audio={:?}",
                    self.modes.main_audio_owner(),
                );
                self.focus_carplay(Some(url), now_ms, engine, now_s);
                return true;
            }
        }
        self.focus.clear_pending_foreground();
        engine.clear_pending_carplay_foreground();
        if self.modes.carplay_connected() {
            let target_sync = if cur_screen == Screen::CarPlayStandby {
                Screen::Home
            } else {
                cur_screen
            };
            self.sync_local_screen_owner(target_sync, now_ms, engine, now_s);
        }
        (key == CarKey::Favorites && fav_toggles_carplay)
            || (key == CarKey::Back && back_on_native_home)
    }

    fn try_handle_native_swc_track(&mut self, key: CarKey, engine: &mut KodoEngine) -> bool {
        if !matches!(key, CarKey::SwcTrackNext | CarKey::SwcTrackPrev)
            || self.modes.main_audio_owner() != Entity::Accessory
        {
            return false;
        }
        let up = key == CarKey::SwcTrackNext;
        match engine.frame().audio.source {
            AudioSource::Fm => {
                let frame = engine.frame();
                if !frame.audio.fm_tuner_available
                    || (frame.screen != Screen::Fm && !self.native_fm_active)
                {
                    return false;
                }
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=true action=NativeFmSeek(up={up}) screen={:?} cp_conn={} main_audio=Accessory",
                    frame.screen,
                    self.modes.carplay_connected(),
                );
                self.push_hal(HalCommand::SeekRadio { up });
            }
            AudioSource::Usb => {
                let delta = if up { 1 } else { -1 };
                let stepped = engine.step_usb_track(delta);
                gl_log!(
                    "BUTTON_ROUTE: key={key:?} pressed=true action=NativeUsbTrack(idx={stepped:?}) screen={:?} cp_conn={} main_audio=Accessory",
                    engine.frame().screen,
                    self.modes.carplay_connected(),
                );
            }
        }
        true
    }

    fn apply_route_action(
        &mut self,
        act: RouteAction,
        now_ms: u64,
        engine: &mut KodoEngine,
        now_s: f64,
    ) {
        match act {
            RouteAction::EnterNative(dest) => {
                let target = match dest {
                    NativeDestination::Home => Screen::Home,
                    NativeDestination::Entertainment | NativeDestination::Favorites => Screen::Fm,
                    NativeDestination::Navigation => Screen::Maps,
                    NativeDestination::Settings => Screen::Settings,
                };
                if target == Screen::Home && engine.frame().confirm.active.is_none() {
                    engine.handle_input(KodoInput::KeyPress(HardKey::Home), now_s);
                    let resulting = engine.frame().screen;
                    if resulting == Screen::CarPlay {
                        self.focus_carplay(None, now_ms, engine, now_s);
                    } else {
                        self.sync_local_screen_owner(resulting, now_ms, engine, now_s);
                    }
                } else {
                    engine.handle_input(KodoInput::GoScreen(target), now_s);
                    self.sync_local_screen_owner(engine.frame().screen, now_ms, engine, now_s);
                }
            }
            RouteAction::ToggleReturnToNative => {
                engine.handle_input(KodoInput::ToggleReturnFromCarPlay, now_s);
                let resulting = engine.frame().screen;
                self.sync_local_screen_owner(resulting, now_ms, engine, now_s);
            }
            RouteAction::EnterCarPlay { request_ui } => {
                self.focus_carplay(request_ui, now_ms, engine, now_s);
            }
            RouteAction::CarPlayRequestUi(url) => {
                self.push_continuity(ContinuityCommand::RequestUi {
                    url: url.as_url_str().to_string(),
                });
            }
            RouteAction::CarPlayHid(hid) => match hid {
                CarPlayHidAction::AcHomePulse => {
                    self.push_directive(DaemonDirective::CarPlayHidHome { pressed: true });
                    self.button_timing.arm_ac_home_release(now_ms);
                }
                CarPlayHidAction::AcBack { pressed } => {
                    self.push_directive(DaemonDirective::CarPlayHidBack { pressed });
                }
                other => {
                    self.push_continuity(ContinuityCommand::SendHid { action: other });
                }
            },
            RouteAction::NativeBack => {
                self.push_directive(DaemonDirective::ForwardToKodo(HardKey::Back));
            }
            RouteAction::None | RouteAction::BlockedByReverse => {}
        }
    }
}

//! Typed Pass-3 modal confirmation stack (`ModalStack`) with explicit [`ModalScope`].
//!
//! Enforces precedence between Critical vehicle warnings, single-slot BlueZ SSP passkey
//! handshakes, vehicle-global stationary USB prompts, and screen-scoped confirmations so
//! SSP handshakes can neither orphan behind Reverse/sleep nor suffer spurious rejection.

use super::ConfirmKind;

/// Visual-only post-selection confirmation beat (85 ms) held before `confirm_w` begins its
/// cohesive dissolve so even fast taps visibly select and shift the chosen row toward center.
pub const CONFIRM_DISMISS_HOLD_SECS: f32 = 0.085;

/// Lifetime & precedence scope of a Pass-3 confirmation overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalScope {
    /// Highest-priority safety alert (`CriticalWarning`): preempts non-critical modals into
    /// `paused` without discarding them, and restores `paused` once all Critical alerts clear.
    CriticalAlert,
    /// Single-slot BlueZ SSP passkey handshake (`SspPasskey`): survives FMVSS 111 Reverse /
    /// lifecycle preemption and guarantees exact `RespondSspConfirm` semantics.
    BluetoothHandshake,
    /// Vehicle-global stationary USB prompt (`UsbKeyPrompt`, `UsbOsBundlePrompt`).
    GlobalPrompt,
    /// Screen-scoped destructive, maintenance, or settings confirmation (`RebootToStock`,
    /// `ClearPairings`, `UsbUpdateConfirm`, `MaintenanceReset`, `AutoScreenOffInfo`).
    ScreenScoped,
}

/// Classify a [`ConfirmKind`] into its explicit [`ModalScope`].
#[inline]
pub const fn modal_scope(kind: ConfirmKind) -> ModalScope {
    match kind {
        ConfirmKind::CriticalWarning { .. } => ModalScope::CriticalAlert,
        ConfirmKind::SspPasskey { .. } => ModalScope::BluetoothHandshake,
        ConfirmKind::UsbKeyPrompt { .. }
        | ConfirmKind::UsbOsBundlePrompt { .. }
        | ConfirmKind::ApproveSshKey(_) => ModalScope::GlobalPrompt,
        ConfirmKind::RebootToStock
        | ConfirmKind::ClearPairings
        | ConfirmKind::UsbUpdateConfirm { .. }
        | ConfirmKind::MaintenanceReset { .. }
        | ConfirmKind::AutoScreenOffInfo { .. }
        | ConfirmKind::ForgetHomeWifi => ModalScope::ScreenScoped,
    }
}

/// Result of attempting to open a modal on [`ModalStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalOpenOutcome {
    /// Modal is now active in the foreground; caller resets overlay springs and Boot Veil.
    Opened {
        default_focus_idx: u8,
        decline_superseded_ssp: bool,
    },
    /// Lower-priority modal was parked cleanly behind an already-visible `CriticalWarning`.
    ParkedBehindCritical { decline_superseded_ssp: bool },
}

/// Zero-allocation Pass-3 confirmation overlay stack (`active`, `visual`, `paused`, `focus_idx`,
/// plus committed-dismiss visual selection & 85 ms hold timer).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModalStack {
    active: Option<ConfirmKind>,
    visual: Option<ConfirmKind>,
    paused: Option<ConfirmKind>,
    focus_idx: u8,
    committed_idx: Option<u8>,
    dismiss_hold_s: f32,
}

impl ModalStack {
    #[inline]
    pub const fn new() -> Self {
        Self {
            active: None,
            visual: None,
            paused: None,
            focus_idx: 0,
            committed_idx: None,
            dismiss_hold_s: 0.0,
        }
    }

    #[inline]
    pub const fn active(self) -> Option<ConfirmKind> {
        self.active
    }

    #[inline]
    pub const fn visual(self) -> Option<ConfirmKind> {
        self.visual
    }

    #[inline]
    pub const fn paused(self) -> Option<ConfirmKind> {
        self.paused
    }

    #[inline]
    pub const fn is_open(self) -> bool {
        self.active.is_some()
    }

    #[inline]
    pub const fn is_critical_active(self) -> bool {
        matches!(self.active, Some(ConfirmKind::CriticalWarning { .. }))
    }

    #[inline]
    pub const fn focus_idx(self) -> u8 {
        self.focus_idx
    }

    #[inline]
    pub const fn focus_right(self) -> bool {
        self.focus_idx > 0
    }

    #[inline]
    pub const fn committed_idx(self) -> Option<u8> {
        self.committed_idx
    }

    #[inline]
    pub const fn dismiss_hold_s(self) -> f32 {
        self.dismiss_hold_s
    }

    #[inline]
    pub fn is_dismiss_holding(self) -> bool {
        self.dismiss_hold_s > 0.0
    }

    /// Arm the brief post-selection visual hold beat after a user action selection.
    #[inline]
    pub fn arm_committed_dismiss(&mut self, idx: u8) {
        self.committed_idx = Some(idx);
        self.dismiss_hold_s = CONFIRM_DISMISS_HOLD_SECS;
    }

    /// Clear any committed-selection highlight and dismiss hold timer.
    #[inline]
    pub fn clear_committed_dismiss(&mut self) {
        self.committed_idx = None;
        self.dismiss_hold_s = 0.0;
    }

    /// Advance the post-selection visual hold timer by `dt` seconds.
    /// Returns `true` while the overlay should remain held at full visibility before dissolving.
    #[inline]
    pub fn tick_dismiss_hold(&mut self, dt: f32) -> bool {
        if self.active.is_some() || self.visual.is_none() || self.dismiss_hold_s <= 0.0 {
            self.dismiss_hold_s = 0.0;
            return false;
        }
        let safe_dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.dismiss_hold_s = (self.dismiss_hold_s - safe_dt).max(0.0);
        self.dismiss_hold_s > 0.0
    }

    /// Set the focused action index, clamped to the active modal's action count.
    pub fn set_focus_idx(&mut self, idx: u8) {
        let max_idx = self
            .active
            .map_or(1, ConfirmKind::action_count)
            .saturating_sub(1);
        self.focus_idx = idx.min(max_idx);
    }

    /// Step focus horizontally/vertically across the active modal's actions.
    pub fn step_focus(&mut self, delta: i32) {
        let max_idx = self
            .active
            .map_or(1, ConfirmKind::action_count)
            .saturating_sub(1) as i32;
        let next = (i32::from(self.focus_idx) + delta).clamp(0, max_idx) as u8;
        self.set_focus_idx(next);
    }

    /// Open `kind` honoring [`ModalScope`] precedence and single-slot SSP handshake rules.
    pub fn open(&mut self, kind: ConfirmKind) -> ModalOpenOutcome {
        let incoming_scope = modal_scope(kind);
        let active_is_critical = self.is_critical_active();

        if incoming_scope != ModalScope::CriticalAlert && active_is_critical {
            let decline = self.replace_paused(Some(kind));
            return ModalOpenOutcome::ParkedBehindCritical {
                decline_superseded_ssp: decline,
            };
        }

        let decline_superseded_ssp = match incoming_scope {
            ModalScope::CriticalAlert => {
                if let Some(prev) = self.active
                    && modal_scope(prev) != ModalScope::CriticalAlert
                {
                    self.replace_paused(Some(prev))
                } else {
                    false
                }
            }
            ModalScope::BluetoothHandshake => {
                // BlueZ holds a single active SSP address slot that was already replaced before
                // `open(SspPasskey)` arrived; clear any paused earlier SSP passkey directly
                // without emitting `RespondSspConfirm { accepted: false }`.
                self.paused = None;
                false
            }
            ModalScope::GlobalPrompt | ModalScope::ScreenScoped => self.replace_paused(None),
        };

        let default_focus_idx = kind.default_focus_idx();
        self.active = Some(kind);
        self.visual = Some(kind);
        self.committed_idx = None;
        self.dismiss_hold_s = 0.0;
        self.set_focus_idx(default_focus_idx);
        ModalOpenOutcome::Opened {
            default_focus_idx,
            decline_superseded_ssp,
        }
    }

    /// Replace the paused lower-priority modal slot. Returns `true` iff a paused BlueZ
    /// [`ModalScope::BluetoothHandshake`] was superseded by `None` or a non-SSP modal and
    /// therefore requires emitting `KodoAction::RespondSspConfirm { accepted: false }`.
    pub fn replace_paused(&mut self, next: Option<ConfirmKind>) -> bool {
        let prev = core::mem::replace(&mut self.paused, next);
        prev.is_some_and(|p| modal_scope(p) == ModalScope::BluetoothHandshake)
            && !next.is_some_and(|n| modal_scope(n) == ModalScope::BluetoothHandshake)
    }

    #[inline]
    pub fn take_active(&mut self) -> Option<(ConfirmKind, u8)> {
        self.active.take().map(|kind| (kind, self.focus_idx))
    }

    #[inline]
    pub fn clear_active(&mut self) {
        self.active = None;
    }

    #[inline]
    pub fn clear_visual(&mut self) {
        self.visual = None;
        self.committed_idx = None;
        self.dismiss_hold_s = 0.0;
    }

    #[inline]
    pub fn take_paused(&mut self) -> Option<ConfirmKind> {
        self.paused.take()
    }

    /// Dismiss matching modals from BOTH `active` and `paused` slots atomically.
    pub fn dismiss_matching(&mut self, pred: impl Fn(ConfirmKind) -> bool) {
        if self.active.is_some_and(&pred) {
            self.active = None;
        }
        if self.paused.is_some_and(pred) {
            self.paused = None;
        }
    }

    /// Refresh an already-paused modal in-place when its live metadata changes.
    pub fn refresh_paused(&mut self, pred: impl Fn(ConfirmKind) -> bool, next: ConfirmKind) {
        if self.paused.is_some_and(pred) {
            self.paused = Some(next);
        }
    }

    /// FMVSS 111 Reverse preemption: clear visual immediately and dismiss every non-SSP modal
    /// from both `active` and `paused` (suppressing `CriticalWarning` without acknowledging it).
    pub fn dismiss_on_reverse(&mut self) {
        self.visual = None;
        self.committed_idx = None;
        self.dismiss_hold_s = 0.0;
        self.dismiss_matching(|k| modal_scope(k) != ModalScope::BluetoothHandshake);
    }

    /// Step-3 lifecycle op screen preempts all non-SSP overlays in both `active` and `paused`.
    pub fn dismiss_on_lifecycle_op(&mut self) {
        self.dismiss_hold_s = 0.0;
        self.dismiss_matching(|k| modal_scope(k) != ModalScope::BluetoothHandshake);
    }

    /// ACC-off / sleep dismisses stationary USB prompts (`ModalScope::GlobalPrompt`).
    pub fn dismiss_on_sleep(&mut self) {
        self.dismiss_hold_s = 0.0;
        self.dismiss_matching(|k| modal_scope(k) == ModalScope::GlobalPrompt);
    }

    /// Entering CarPlay clears any non-Critical active overlay and (unless coming from Reverse)
    /// clears `paused`. Returns `true` iff a paused SSP handshake must be declined.
    pub fn dismiss_non_critical_on_carplay(&mut self, preserve_paused: bool) -> bool {
        if self
            .active
            .is_some_and(|k| modal_scope(k) != ModalScope::CriticalAlert)
        {
            self.active = None;
        }
        if !preserve_paused {
            self.replace_paused(None)
        } else {
            false
        }
    }

    /// Effective modal rendered while holding or fading out (`confirm_w > 0.005`).
    #[inline]
    pub fn effective_visual(self, confirm_w: f32) -> Option<ConfirmKind> {
        self.active
            .or(if confirm_w > 0.005 || self.dismiss_hold_s > 0.0 {
                self.visual
            } else {
                None
            })
    }
}

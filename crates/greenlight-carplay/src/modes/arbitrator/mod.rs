// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic CarPlay Modes & Resource Arbitration state machine (`screen` & `mainAudio` slots,
//! Take vs. Borrow/Unborrow, and unconditional FMVSS 111 Reverse lockout).

mod app_states;

use super::types::{
    BorrowEntry, BorrowReason, Entity, ModeChangeRequest, ModeEffect, ModeStateSnapshot,
    ModeTransferType, ResourceConstraint, ResourceKind, ResourceTransfer, SpeechState,
};

#[derive(Debug, Clone)]
struct ResourceSlot {
    permanent_owner: Entity,
    borrows: Vec<BorrowEntry>,
}

impl ResourceSlot {
    fn new(owner: Entity) -> Self {
        Self {
            permanent_owner: owner,
            borrows: Vec::new(),
        }
    }

    fn effective_owner(&self) -> Entity {
        self.borrows
            .iter()
            .max_by_key(|b| (b.reason.priority(), b.seq))
            .map(|b| b.entity)
            .unwrap_or(self.permanent_owner)
    }

    fn upsert_borrow(&mut self, entry: BorrowEntry) {
        if let Some(existing) = self
            .borrows
            .iter_mut()
            .find(|b| b.entity == entry.entity && b.reason == entry.reason)
        {
            *existing = entry;
        } else {
            self.borrows.push(entry);
        }
    }

    fn remove_borrow(&mut self, entity: Entity, reason: BorrowReason) -> bool {
        let before = self.borrows.len();
        self.borrows
            .retain(|b| !(b.entity == entity && b.reason == reason));
        self.borrows.len() != before
    }

    fn remove_entity_borrows(&mut self, entity: Entity) -> bool {
        let before = self.borrows.len();
        self.borrows.retain(|b| b.entity != entity);
        self.borrows.len() != before
    }
}

/// Deterministic CarPlay Modes & Resource Arbitration state machine.
///
/// Enforces:
/// - **FMVSS 111 Unconditional Reverse Lockout:** hardware Reverse is held in a private
///   `reverse_engaged` flag exclusively controlled by [`ModeArbitrator::set_reverse_engaged`];
///   remote or local `Borrow`/`Unborrow` transfers targeting `ReverseCamera` are unconditionally
///   rejected so CarPlay can never cancel or hijack the backup camera.
/// - **Last-started wins** for permanent `Take` on `screen` and `mainAudio`.
/// - **Priority borrow stack** keyed by `(Entity, BorrowReason)` so overlapping Phone Call (70),
///   Siri (60), and Nav prompts (40) always resolve and restore cleanly without cross-entity clashes.
/// - **Mutual exclusion** on `turnByTurn` so CarPlay Maps and Native OSM never speak simultaneously.
#[derive(Debug, Clone)]
pub struct ModeArbitrator {
    carplay_connected: bool,
    reverse_engaged: bool,
    pending_screen_take_sync: bool,
    screen: ResourceSlot,
    main_audio: ResourceSlot,
    turn_by_turn: Option<Entity>,
    phone_call: Option<Entity>,
    speech: Option<SpeechState>,
    native_audio_paused_by_borrow: bool,
    next_seq: u64,
}

impl Default for ModeArbitrator {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeArbitrator {
    pub fn new() -> Self {
        Self {
            carplay_connected: false,
            reverse_engaged: false,
            pending_screen_take_sync: false,
            screen: ResourceSlot::new(Entity::Accessory),
            main_audio: ResourceSlot::new(Entity::Accessory),
            turn_by_turn: None,
            phone_call: None,
            speech: None,
            native_audio_paused_by_borrow: false,
            next_seq: 1,
        }
    }

    pub fn carplay_connected(&self) -> bool {
        self.carplay_connected
    }

    pub fn screen_owner(&self) -> Entity {
        if self.reverse_engaged {
            Entity::Accessory
        } else {
            self.screen.effective_owner()
        }
    }

    pub fn screen_permanent_owner(&self) -> Entity {
        self.screen.permanent_owner
    }

    pub fn main_audio_owner(&self) -> Entity {
        self.main_audio.effective_owner()
    }

    pub fn main_audio_permanent_owner(&self) -> Entity {
        self.main_audio.permanent_owner
    }

    pub fn turn_by_turn_owner(&self) -> Option<Entity> {
        self.turn_by_turn
    }

    pub fn phone_call_owner(&self) -> Option<Entity> {
        self.phone_call
    }

    pub fn speech_state(&self) -> Option<SpeechState> {
        self.speech
    }

    pub fn is_reverse_active(&self) -> bool {
        self.reverse_engaged
    }

    pub fn is_borrowed(&self, resource: ResourceKind) -> bool {
        match resource {
            ResourceKind::Screen => self.reverse_engaged || !self.screen.borrows.is_empty(),
            ResourceKind::MainAudio => !self.main_audio.borrows.is_empty(),
        }
    }

    pub fn active_borrows(&self, resource: ResourceKind) -> &[BorrowEntry] {
        match resource {
            ResourceKind::Screen => &self.screen.borrows,
            ResourceKind::MainAudio => &self.main_audio.borrows,
        }
    }

    pub fn snapshot(&self) -> ModeStateSnapshot {
        ModeStateSnapshot {
            carplay_connected: self.carplay_connected,
            screen_owner: self.screen_owner(),
            screen_permanent_owner: self.screen.permanent_owner,
            screen_borrowed: self.is_borrowed(ResourceKind::Screen),
            main_audio_owner: self.main_audio_owner(),
            main_audio_permanent_owner: self.main_audio.permanent_owner,
            main_audio_borrowed: self.is_borrowed(ResourceKind::MainAudio),
            turn_by_turn: self.turn_by_turn,
            phone_call: self.phone_call,
            speech: self.speech,
            reverse_active: self.reverse_engaged,
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        s
    }

    /// Marks the CarPlay session connected. Does NOT hijack `screen` if the driver is on another view.
    pub fn on_carplay_connected(&mut self) -> Vec<ModeEffect> {
        self.carplay_connected = true;
        Vec::new()
    }

    /// Cleanly tears down all `Controller`-owned resources, borrows, call state, and TBT guidance.
    pub fn on_carplay_disconnected(&mut self) -> Vec<ModeEffect> {
        self.carplay_connected = false;
        self.pending_screen_take_sync = false;
        let mut effects = Vec::new();

        let prev_screen = self.screen_owner();
        let prev_audio = self.main_audio.effective_owner();

        self.screen.remove_entity_borrows(Entity::Controller);
        self.main_audio.remove_entity_borrows(Entity::Controller);
        if self.screen.permanent_owner == Entity::Controller {
            self.screen.permanent_owner = Entity::Accessory;
        }
        if self.main_audio.permanent_owner == Entity::Controller {
            self.main_audio.permanent_owner = Entity::Accessory;
        }

        if self.turn_by_turn == Some(Entity::Controller) {
            self.turn_by_turn = None;
            effects.push(ModeEffect::ClearHudGuidance);
        }
        if self.phone_call == Some(Entity::Controller) {
            self.phone_call = None;
            effects.push(ModeEffect::ClearActiveCall);
        }
        if self.speech.map(|s| s.entity) == Some(Entity::Controller) {
            self.speech = None;
        }

        if prev_screen == Entity::Controller && !self.reverse_engaged {
            effects.push(ModeEffect::ReturnToNativeHome);
        }
        if self.native_audio_paused_by_borrow {
            self.native_audio_paused_by_borrow = false;
            if prev_audio == Entity::Controller && self.main_audio_owner() == Entity::Accessory {
                effects.push(ModeEffect::ResumeNativeAudio);
            }
        }

        effects
    }

    /// Permanent resource takeover (`Take`): last-started wins for the base owner.
    ///
    /// If hardware Reverse or a higher-priority transient borrow (such as `PhoneCall`) is active
    /// on `resource`, `permanent_owner` is updated immediately so unborrowing lands on the new
    /// owner without preempting the active safety/call borrow.
    pub fn take_resource(&mut self, resource: ResourceKind, entity: Entity) -> Vec<ModeEffect> {
        self.take_resource_inner(resource, entity, false)
    }

    fn take_resource_inner(
        &mut self,
        resource: ResourceKind,
        entity: Entity,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        if entity == Entity::Controller && !self.carplay_connected {
            return Vec::new();
        }
        let mut effects = Vec::new();
        match resource {
            ResourceKind::Screen => {
                let prev_eff = self.screen_owner();
                self.screen.permanent_owner = entity;
                let new_eff = self.screen_owner();
                self.push_screen_transition_effects(prev_eff, new_eff, &mut effects);
                if !from_remote && self.carplay_connected {
                    if self.reverse_engaged {
                        self.pending_screen_take_sync = true;
                    } else {
                        self.pending_screen_take_sync = false;
                        effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                            screen: Some(ResourceTransfer {
                                transfer: ModeTransferType::Take,
                                entity,
                                reason: None,
                                take_constraint: Some(ResourceConstraint::Anytime),
                                borrow_constraint: Some(ResourceConstraint::Anytime),
                            }),
                            ..Default::default()
                        }));
                    }
                }
            }
            ResourceKind::MainAudio => {
                let prev_perm = self.main_audio.permanent_owner;
                let prev_eff = self.main_audio.effective_owner();
                self.main_audio.permanent_owner = entity;
                let new_eff = self.main_audio.effective_owner();

                if prev_perm == Entity::Accessory && entity == Entity::Controller {
                    // Permanent Take by CarPlay stops native FM/USB permanently (never auto-resumed),
                    // even if a transient borrow (Siri/Call) was already holding effective MainAudio.
                    self.native_audio_paused_by_borrow = false;
                    effects.push(ModeEffect::StopNativeAudio);
                } else if entity == Entity::Controller {
                    self.native_audio_paused_by_borrow = false;
                    if prev_eff == Entity::Accessory && new_eff == Entity::Controller {
                        effects.push(ModeEffect::StopNativeAudio);
                    }
                } else if prev_perm == Entity::Controller && entity == Entity::Accessory {
                    // Permanent MainAudio returned to native Accessory. If a Controller borrow still
                    // holds effective audio (e.g., active Siri/Call), mark paused so unborrow resumes.
                    self.native_audio_paused_by_borrow = new_eff == Entity::Controller;
                    if !from_remote && self.carplay_connected {
                        effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                            main_audio: Some(ResourceTransfer {
                                transfer: ModeTransferType::Take,
                                entity: Entity::Accessory,
                                reason: None,
                                take_constraint: Some(ResourceConstraint::Anytime),
                                borrow_constraint: Some(ResourceConstraint::Anytime),
                            }),
                            ..Default::default()
                        }));
                    }
                } else if !from_remote
                    && prev_eff == Entity::Controller
                    && new_eff == Entity::Accessory
                    && self.carplay_connected
                {
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        main_audio: Some(ResourceTransfer {
                            transfer: ModeTransferType::Take,
                            entity: Entity::Accessory,
                            reason: None,
                            take_constraint: Some(ResourceConstraint::Anytime),
                            borrow_constraint: Some(ResourceConstraint::Anytime),
                        }),
                        ..Default::default()
                    }));
                }
            }
        }
        effects
    }

    /// Acquires a transient resource borrow tagged with `(entity, reason)`.
    ///
    /// Rejects `BorrowReason::ReverseCamera` (FMVSS 111: Reverse is hardware-owned exclusively
    /// through [`Self::set_reverse_engaged`]).
    pub fn borrow_resource(
        &mut self,
        resource: ResourceKind,
        entity: Entity,
        reason: BorrowReason,
    ) -> Vec<ModeEffect> {
        self.borrow_resource_inner(resource, entity, reason, false)
    }

    fn borrow_resource_inner(
        &mut self,
        resource: ResourceKind,
        entity: Entity,
        reason: BorrowReason,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        // FMVSS 111 lockout: ReverseCamera can ONLY be controlled by hardware set_reverse_engaged.
        if reason == BorrowReason::ReverseCamera {
            return Vec::new();
        }
        if entity == Entity::Controller && !self.carplay_connected {
            return Vec::new();
        }
        let seq = self.alloc_seq();
        let entry = BorrowEntry {
            entity,
            reason,
            seq,
        };
        let mut effects = Vec::new();
        match resource {
            ResourceKind::Screen => {
                let prev_eff = self.screen_owner();
                self.screen.upsert_borrow(entry);
                let new_eff = self.screen_owner();
                self.push_screen_transition_effects(prev_eff, new_eff, &mut effects);
                if !from_remote
                    && entity == Entity::Accessory
                    && prev_eff == Entity::Controller
                    && new_eff == Entity::Accessory
                    && self.carplay_connected
                {
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        screen: Some(ResourceTransfer {
                            transfer: ModeTransferType::Borrow,
                            entity: Entity::Accessory,
                            reason: Some(reason),
                            take_constraint: None,
                            borrow_constraint: None,
                        }),
                        ..Default::default()
                    }));
                }
            }
            ResourceKind::MainAudio => {
                let prev_eff = self.main_audio.effective_owner();
                self.main_audio.upsert_borrow(entry);
                let new_eff = self.main_audio.effective_owner();
                if prev_eff == Entity::Accessory && new_eff == Entity::Controller {
                    self.native_audio_paused_by_borrow = true;
                    effects.push(ModeEffect::PauseNativeAudio);
                } else if !from_remote
                    && prev_eff == Entity::Controller
                    && new_eff == Entity::Accessory
                    && self.carplay_connected
                {
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        main_audio: Some(ResourceTransfer {
                            transfer: ModeTransferType::Borrow,
                            entity: Entity::Accessory,
                            reason: Some(reason),
                            take_constraint: None,
                            borrow_constraint: None,
                        }),
                        ..Default::default()
                    }));
                }
            }
        }
        effects
    }

    /// Releases a prior transient borrow for `(entity, reason)`, restoring the next-highest borrow
    /// or permanent owner cleanly. Rejects `BorrowReason::ReverseCamera` (FMVSS 111).
    pub fn unborrow_resource(
        &mut self,
        resource: ResourceKind,
        entity: Entity,
        reason: BorrowReason,
    ) -> Vec<ModeEffect> {
        self.unborrow_resource_inner(resource, entity, reason, false)
    }

    fn unborrow_resource_inner(
        &mut self,
        resource: ResourceKind,
        entity: Entity,
        reason: BorrowReason,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        if reason == BorrowReason::ReverseCamera {
            return Vec::new();
        }
        let mut effects = Vec::new();
        match resource {
            ResourceKind::Screen => {
                let prev_eff = self.screen_owner();
                if !self.screen.remove_borrow(entity, reason) {
                    return effects;
                }
                let new_eff = self.screen_owner();
                self.push_screen_transition_effects(prev_eff, new_eff, &mut effects);
                if !from_remote
                    && entity == Entity::Accessory
                    && prev_eff == Entity::Accessory
                    && new_eff == Entity::Controller
                    && self.carplay_connected
                {
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        screen: Some(ResourceTransfer {
                            transfer: ModeTransferType::Unborrow,
                            entity: Entity::Accessory,
                            reason: Some(reason),
                            take_constraint: None,
                            borrow_constraint: None,
                        }),
                        ..Default::default()
                    }));
                }
            }
            ResourceKind::MainAudio => {
                let prev_eff = self.main_audio.effective_owner();
                if !self.main_audio.remove_borrow(entity, reason) {
                    return effects;
                }
                let new_eff = self.main_audio.effective_owner();
                if prev_eff == Entity::Controller
                    && new_eff == Entity::Accessory
                    && self.native_audio_paused_by_borrow
                {
                    self.native_audio_paused_by_borrow = false;
                    effects.push(ModeEffect::ResumeNativeAudio);
                } else if !from_remote
                    && prev_eff == Entity::Accessory
                    && new_eff == Entity::Controller
                    && self.carplay_connected
                {
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        main_audio: Some(ResourceTransfer {
                            transfer: ModeTransferType::Unborrow,
                            entity: Entity::Accessory,
                            reason: Some(reason),
                            take_constraint: None,
                            borrow_constraint: None,
                        }),
                        ..Default::default()
                    }));
                }
            }
        }
        effects
    }

    /// FMVSS 111 hardware Reverse gear preemption on `Screen` (unconditional — never preempted or
    /// cancelled by remote `ModeChangeRequest` or non-hardware callers).
    pub fn set_reverse_engaged(&mut self, engaged: bool) -> Vec<ModeEffect> {
        if engaged == self.reverse_engaged {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if engaged {
            self.reverse_engaged = true;
            effects.push(ModeEffect::ShowReverseCamera);
            if self.carplay_connected {
                effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                    screen: Some(ResourceTransfer {
                        transfer: ModeTransferType::Borrow,
                        entity: Entity::Accessory,
                        reason: Some(BorrowReason::ReverseCamera),
                        take_constraint: Some(ResourceConstraint::Never),
                        borrow_constraint: Some(ResourceConstraint::Never),
                    }),
                    ..Default::default()
                }));
            }
        } else {
            self.reverse_engaged = false;
            let new_eff = self.screen_owner();
            if self.carplay_connected {
                effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                    screen: Some(ResourceTransfer {
                        transfer: ModeTransferType::Unborrow,
                        entity: Entity::Accessory,
                        reason: Some(BorrowReason::ReverseCamera),
                        take_constraint: None,
                        borrow_constraint: None,
                    }),
                    ..Default::default()
                }));
                if self.pending_screen_take_sync {
                    self.pending_screen_take_sync = false;
                    effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                        screen: Some(ResourceTransfer {
                            transfer: ModeTransferType::Take,
                            entity: self.screen.permanent_owner,
                            reason: None,
                            take_constraint: Some(ResourceConstraint::Anytime),
                            borrow_constraint: Some(ResourceConstraint::Anytime),
                        }),
                        ..Default::default()
                    }));
                }
            } else {
                self.pending_screen_take_sync = false;
            }
            match new_eff {
                Entity::Controller => {
                    effects.push(ModeEffect::FocusCarPlayScreen);
                    effects.push(ModeEffect::RequestCarPlayKeyframe);
                }
                Entity::Accessory => {
                    effects.push(ModeEffect::ShowNativeScreen);
                }
            }
        }
        effects
    }

    fn push_screen_transition_effects(
        &self,
        prev_eff: Entity,
        new_eff: Entity,
        effects: &mut Vec<ModeEffect>,
    ) {
        if prev_eff == new_eff {
            return;
        }
        match new_eff {
            Entity::Controller => {
                effects.push(ModeEffect::FocusCarPlayScreen);
                effects.push(ModeEffect::RequestCarPlayKeyframe);
            }
            Entity::Accessory => {
                if self.reverse_engaged {
                    effects.push(ModeEffect::ShowReverseCamera);
                } else {
                    effects.push(ModeEffect::ShowNativeScreen);
                }
            }
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! CarPlay application state arbitration (`turnByTurn`, `phoneCall`, `speech`) and remote
//! `ModeChangeRequest` / `ModeStateSnapshot` reconciliation.

use super::ModeArbitrator;
use crate::modes::types::{
    BorrowEntry, BorrowReason, Entity, ModeChangeRequest, ModeEffect, ModeTransferType,
    ResourceKind, ResourceTransfer, SpeechState,
};

impl ModeArbitrator {
    /// Mutual-exclusion ownership of `turnByTurn` navigation guidance.
    pub fn set_turn_by_turn(&mut self, owner: Option<Entity>) -> Vec<ModeEffect> {
        self.set_turn_by_turn_inner(owner, false)
    }

    fn set_turn_by_turn_inner(
        &mut self,
        owner: Option<Entity>,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        if owner == Some(Entity::Controller) && !self.carplay_connected {
            return Vec::new();
        }
        let prev = self.turn_by_turn;
        if prev == owner {
            return Vec::new();
        }
        self.turn_by_turn = owner;
        let mut effects = Vec::new();
        match (prev, owner) {
            (Some(Entity::Accessory), Some(Entity::Controller)) => {
                effects.push(ModeEffect::CancelNativeNavigation);
            }
            (Some(Entity::Controller), Some(Entity::Accessory) | None) => {
                effects.push(ModeEffect::ClearHudGuidance);
            }
            _ => {}
        }
        if !from_remote && self.carplay_connected {
            effects.push(ModeEffect::SendModeChange(ModeChangeRequest {
                turn_by_turn: Some(owner),
                ..Default::default()
            }));
        }
        effects
    }

    /// Transient `phoneCall` state: borrows `Screen` and `MainAudio` (priority 70) while active,
    /// and cleanly unborrows both when the call ends.
    pub fn set_phone_call(&mut self, owner: Option<Entity>) -> Vec<ModeEffect> {
        self.set_phone_call_inner(owner, false)
    }

    fn set_phone_call_inner(
        &mut self,
        owner: Option<Entity>,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        if owner == Some(Entity::Controller) && !self.carplay_connected {
            return Vec::new();
        }
        let prev = self.phone_call;
        if prev == owner {
            return Vec::new();
        }
        self.phone_call = owner;
        let mut effects = Vec::new();
        if let Some(prev_ent) = prev
            && owner != Some(prev_ent)
        {
            effects.extend(self.unborrow_resource_inner(
                ResourceKind::Screen,
                prev_ent,
                BorrowReason::PhoneCall,
                from_remote,
            ));
            effects.extend(self.unborrow_resource_inner(
                ResourceKind::MainAudio,
                prev_ent,
                BorrowReason::PhoneCall,
                from_remote,
            ));
        }
        if let Some(ent) = owner {
            effects.extend(self.borrow_resource_inner(
                ResourceKind::Screen,
                ent,
                BorrowReason::PhoneCall,
                from_remote,
            ));
            effects.extend(self.borrow_resource_inner(
                ResourceKind::MainAudio,
                ent,
                BorrowReason::PhoneCall,
                from_remote,
            ));
        }
        effects
    }

    /// Transient `speech` (Siri / Voice) state: borrows `Screen` and `MainAudio` (priority 60)
    /// while active, and cleanly unborrows both when finished.
    pub fn set_speech(&mut self, state: Option<SpeechState>) -> Vec<ModeEffect> {
        self.set_speech_inner(state, false)
    }

    fn set_speech_inner(
        &mut self,
        state: Option<SpeechState>,
        from_remote: bool,
    ) -> Vec<ModeEffect> {
        if state.map(|s| s.entity) == Some(Entity::Controller) && !self.carplay_connected {
            return Vec::new();
        }
        let prev = self.speech;
        if prev == state {
            return Vec::new();
        }
        self.speech = state;
        let mut effects = Vec::new();
        if let Some(prev_st) = prev
            && state.map(|s| s.entity) != Some(prev_st.entity)
        {
            effects.extend(self.unborrow_resource_inner(
                ResourceKind::Screen,
                prev_st.entity,
                BorrowReason::Speech,
                from_remote,
            ));
            effects.extend(self.unborrow_resource_inner(
                ResourceKind::MainAudio,
                prev_st.entity,
                BorrowReason::Speech,
                from_remote,
            ));
        }
        if let Some(st) = state {
            effects.extend(self.borrow_resource_inner(
                ResourceKind::Screen,
                st.entity,
                BorrowReason::Speech,
                from_remote,
            ));
            effects.extend(self.borrow_resource_inner(
                ResourceKind::MainAudio,
                st.entity,
                BorrowReason::Speech,
                from_remote,
            ));
        }
        effects
    }

    /// Applies an incoming `/command changeModes` request received from `greenlight-carplay-rx`.
    /// Never echoes `SendModeChange` back to the remote peer and never allows cancelling/borrowing
    /// hardware `ReverseCamera`.
    pub fn apply_remote_mode_change(&mut self, req: &ModeChangeRequest) -> Vec<ModeEffect> {
        let mut effects = Vec::new();

        if let Some(tbt) = req.turn_by_turn {
            effects.extend(self.set_turn_by_turn_inner(tbt, true));
        }
        if let Some(call) = req.phone_call {
            effects.extend(self.set_phone_call_inner(call, true));
        }
        if let Some(speech) = req.speech {
            effects.extend(self.set_speech_inner(speech, true));
        }
        if let Some(scr) = req.screen {
            effects.extend(self.apply_resource_transfer_remote(ResourceKind::Screen, scr));
        }
        if let Some(aud) = req.main_audio {
            effects.extend(self.apply_resource_transfer_remote(ResourceKind::MainAudio, aud));
        }

        effects
    }

    /// Reconcile `mainAudio` ownership & borrow state from an authoritative remote
    /// [`ModeStateSnapshot`] (`ContinuityEvent::ModesChanged`) without echoing `SendModeChange`.
    pub fn sync_main_audio_snapshot(
        &mut self,
        permanent_owner: Entity,
        effective_owner: Entity,
        borrowed: bool,
    ) {
        if !self.carplay_connected
            && (permanent_owner == Entity::Controller || effective_owner == Entity::Controller)
        {
            return;
        }
        self.main_audio.permanent_owner = permanent_owner;
        if !borrowed {
            self.main_audio
                .remove_borrow(Entity::Controller, BorrowReason::TransientUi);
            self.main_audio
                .remove_borrow(Entity::Accessory, BorrowReason::TransientUi);
            if self.main_audio.effective_owner() != effective_owner {
                self.main_audio.borrows.clear();
            }
            return;
        }
        let other = match effective_owner {
            Entity::Controller => Entity::Accessory,
            Entity::Accessory => Entity::Controller,
        };
        self.main_audio
            .remove_borrow(other, BorrowReason::TransientUi);
        if self.main_audio.effective_owner() != effective_owner {
            self.main_audio.remove_entity_borrows(other);
        }
        if self.main_audio.effective_owner() != effective_owner
            || !self.is_borrowed(ResourceKind::MainAudio)
        {
            let seq = self.alloc_seq();
            self.main_audio.upsert_borrow(BorrowEntry {
                entity: effective_owner,
                reason: BorrowReason::TransientUi,
                seq,
            });
        }
    }

    fn apply_resource_transfer_remote(
        &mut self,
        resource: ResourceKind,
        tr: ResourceTransfer,
    ) -> Vec<ModeEffect> {
        match tr.transfer {
            ModeTransferType::Take => self.take_resource_inner(resource, tr.entity, true),
            ModeTransferType::Borrow => self.borrow_resource_inner(
                resource,
                tr.entity,
                tr.reason.unwrap_or(BorrowReason::TransientUi),
                true,
            ),
            ModeTransferType::Unborrow => self.unborrow_resource_inner(
                resource,
                tr.entity,
                tr.reason.unwrap_or(BorrowReason::TransientUi),
                true,
            ),
        }
    }
}

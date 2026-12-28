// SPDX-License-Identifier: GPL-3.0-or-later
//! Apple CarPlay Modes & Resource Arbitration Engine + Smart Physical Button Router.
//!
//! Implements full CarPlay resource ownership (`screen`, `mainAudio`, `turnByTurn`,
//! `phoneCall`, `speech`) with **Take vs. Borrow/Unborrow** semantics per Issue #2,
//! unconditional FMVSS 111 Reverse camera priority, and deterministic short/long press
//! routing for Mazda Commander hardware buttons.

mod arbitrator;
mod button_router;
mod types;

pub use arbitrator::ModeArbitrator;
pub use button_router::{
    ButtonRouter, ButtonRouterConfig, CarPlayHidAction, CarPlayUiUrl, CommanderHomeMapping,
    FavoritesMapping, NativeDestination, RouteAction,
};
pub use types::{
    AppStateKind, BorrowEntry, BorrowReason, DEFAULT_LONG_PRESS_MS, Entity, HID_CONSUMER_PAGE,
    HID_TELEPHONY_PAGE, HID_USAGE_AC_BACK, HID_USAGE_AC_HOME, HID_USAGE_DROP_CALL,
    HID_USAGE_HOOK_SWITCH, HID_USAGE_PLAY_PAUSE, HID_USAGE_SCAN_NEXT_TRACK,
    HID_USAGE_SCAN_PREV_TRACK, HID_USAGE_VOICE_COMMAND, ModeChangeRequest, ModeEffect,
    ModeStateSnapshot, ModeTransferType, ResourceConstraint, ResourceKind, ResourceTransfer,
    SpeechMode, SpeechState,
};

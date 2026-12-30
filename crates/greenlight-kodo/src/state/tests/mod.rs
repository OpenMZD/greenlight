//! Exhaustive unit test suite for the Kodo Obsidian v1.3 pure-Rust physics, 3D pose math,
//! 48-point morphing glyph, Commander/HardKey/HAL state machine, and iOS touch parity engine.

use super::*;

mod core_and_physics;
mod dev_options;
mod devices_and_carplay;
mod lifecycle_and_modals;
mod nav_and_reverse_matrix;
mod reverse_and_boot;
mod settings_oem;
mod touch_and_controls;
mod vehicle_3d;
mod vehicle_app;
mod volume_and_maps;
mod warnings;

pub(super) fn step_frames(eng: &mut KodoEngine, frames: usize, dt: f32, start_t: f64) -> f64 {
    let mut t = start_t;
    for _ in 0..frames {
        t += dt as f64;
        eng.step(dt, t);
    }
    t
}

pub(super) fn wake_engine() -> KodoEngine {
    let mut eng = KodoEngine::new();
    // Settle ~1.2s ignition wake breath so engine is fully awake (wake ~ 1.0)
    step_frames(&mut eng, 75, 1.0 / 60.0, 0.0);
    eng
}

pub(super) fn tap_at(eng: &mut KodoEngine, x: f32, y: f32, down_t: f64, up_t: f64) {
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x,
            y,
        },
        down_t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x,
            y,
        },
        up_t,
    );
}

pub(super) fn swipe_at(
    eng: &mut KodoEngine,
    from: (f32, f32),
    to: (f32, f32),
    t_down: f64,
    t_move: f64,
    t_up: f64,
) {
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: from.0,
            y: from.1,
        },
        t_down,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: to.0,
            y: to.1,
        },
        t_move,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: to.0,
            y: to.1,
        },
        t_up,
    );
}

// ============================================================================
// 1. DATA & HELPERS
// ============================================================================

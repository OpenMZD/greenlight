use super::*;

#[test]
fn settings_1_row_lookahead_scroll_window() {
    let mut eng = wake_engine();
    // Navigate to Settings -> Display (CAT_DISPLAY = 1, 7 rows, 4 visible, max_top = 3)
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.0);
    eng.handle_input(KodoInput::CommanderRotate(1), 2.01); // Audio -> Display
    assert_eq!(eng.frame().set_cat_idx, CAT_DISPLAY);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.02); // Rail -> Pane (row 0)
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(eng.frame().set_row_idx, 0);
    assert_eq!(eng.springs.set_scroll_y.target, 0.0);

    // Row 1 & 2 keep top = 0 (at least 1 row visible ahead)
    eng.handle_input(KodoInput::CommanderRotate(1), 2.04);
    assert_eq!(eng.frame().set_row_idx, 1);
    assert_eq!(eng.springs.set_scroll_y.target, 0.0);

    eng.handle_input(KodoInput::CommanderRotate(1), 2.06);
    assert_eq!(eng.frame().set_row_idx, 2);
    assert_eq!(eng.springs.set_scroll_y.target, 0.0);

    // Row 3 triggers 1-row lookahead: top advances to 1 (y = 68) so row 4 peeks ahead!
    eng.handle_input(KodoInput::CommanderRotate(1), 2.08);
    assert_eq!(eng.frame().set_row_idx, 3);
    assert_eq!(eng.springs.set_scroll_y.target, SET_ROW_PITCH);

    // Row 4 -> top = 2; Row 5 -> top = 3; Row 6 -> clamped at top = 3
    eng.handle_input(KodoInput::CommanderRotate(1), 2.10);
    assert_eq!(eng.springs.set_scroll_y.target, 2.0 * SET_ROW_PITCH);
    eng.handle_input(KodoInput::CommanderRotate(1), 2.12);
    assert_eq!(eng.springs.set_scroll_y.target, 3.0 * SET_ROW_PITCH);
    eng.handle_input(KodoInput::CommanderRotate(1), 2.14);
    assert_eq!(eng.frame().set_row_idx, 6);
    assert_eq!(eng.springs.set_scroll_y.target, 3.0 * SET_ROW_PITCH);

    // Elastic end-stop nudge past last row
    let prev_vel = eng.springs.set_scroll_y.vel;
    eng.handle_input(KodoInput::CommanderRotate(1), 2.16);
    assert_eq!(eng.frame().set_row_idx, 6);
    assert!(eng.springs.set_scroll_y.vel > prev_vel + 100.0);

    // Scrolling back up: rows 5, 4 stay at top = 3; row 3 pulls top back to 2 (1-row lookahead behind!)
    eng.handle_input(KodoInput::CommanderRotate(-1), 2.18); // row 5
    eng.handle_input(KodoInput::CommanderRotate(-1), 2.20); // row 4
    assert_eq!(eng.springs.set_scroll_y.target, 3.0 * SET_ROW_PITCH);
    eng.handle_input(KodoInput::CommanderRotate(-1), 2.22); // row 3 -> top = 2
    assert_eq!(eng.springs.set_scroll_y.target, 2.0 * SET_ROW_PITCH);
}

#[test]
fn hard_keys_nav_home_back_music_and_clock_temp_omission() {
    let mut eng = wake_engine();

    // ClockSync with None omits outside_temp_f cleanly (never flashes 0 deg!)
    eng.handle_input(
        KodoInput::ClockSync {
            hour_24: 17,
            minute: 8,
            date_label: StackStr::from_str_trunc("MON · JUN 1"),
            clock_valid: true,
            outside_temp_f: None,
        },
        2.0,
    );
    assert_eq!(eng.frame().clock.hour_24, 17);
    assert_eq!(eng.frame().clock.min, 8);
    assert!(eng.frame().clock.valid);
    assert_eq!(eng.frame().clock.date_label, "MON · JUN 1");
    assert_eq!(eng.frame().clock.outside_temp_f, None);

    // Back from Home steps to CarPlay (Z=1 -> Z=0)
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.05);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::FocusCarPlay {
            deep_link_maps: false
        }));

    // Home from CarPlay returns to Greenlight Home Stop 0; pressing short Home on Home Stop 0
    // while CarPlay is live returns straight to CarPlay (Settings Stop 3 or offline glides to Stop 0).
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.10);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::ReturnFromCarPlay)
    );

    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.15);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        eng.drain_actions().any(|a| a
            == KodoAction::FocusCarPlay {
                deep_link_maps: false
            }),
        "short Home on Home Stop 0 with live CarPlay must enter CarPlay cleanly"
    );

    // Return to Home and jump to Settings stop (Stop 4): short Home glides to Stop 0 (no CarPlay!).
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.16);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CommanderRotate(4), 2.17);
    assert_eq!(eng.frame().home_idx, HOME_STOP_SETTINGS);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.18);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert!(
        eng.drain_actions().next().is_none(),
        "short Home on Settings Stop 4 must calmly glide to Stop 0 without entering CarPlay"
    );

    // Music jumps to active audio (FM/USB)
    eng.handle_input(KodoInput::KeyPress(HardKey::Music), 2.20);
    assert_eq!(eng.frame().screen, Screen::Fm);
    let _ = eng.drain_actions().count();

    // Nav jumps to CarPlay with deep_link_maps: true
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), 2.25);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::FocusCarPlay {
            deep_link_maps: true
        }));
}

#[test]
fn ios_rubber_band_curve_and_home_live_swipe_inertial_flick() {
    // Verify Apple UIScrollView formula (0.55 * |over| * dim) / (dim + 0.55 * |over|)
    let rb = rubber_band(-1.0, 0.72);
    let expected = -((0.55 * 1.0 * 0.72) / (0.72 + 0.55 * 1.0));
    assert!((rb - expected).abs() < 1e-6);
    assert!(rb.abs() < 0.72);

    // 1:1 live drag + rubber-band overscroll past Stop 0 (dragging right from x=400 -> x=660)
    let mut eng = wake_engine();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 220.0,
        },
        2.0,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 660.0,
            y: 220.0,
        },
        2.05,
    );
    // raw = 0 - 260/260 = -1.0 -> rubber-banded to `expected`!
    assert!((eng.frame().home_scroll - expected).abs() < 1e-4);

    // Release bounces smoothly back to Stop 0
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 660.0,
            y: 220.0,
        },
        2.06,
    );
    let t = step_frames(&mut eng, 45, 1.0 / 60.0, 2.06);
    assert_eq!(eng.frame().home_idx, 0);
    assert!(eng.frame().home_scroll.abs() < 0.02);

    // Fast leftward inertial flick from Stop 0 -> projects past Stop 1 straight to Stop 2!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 600.0,
            y: 220.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 520.0,
            y: 220.0,
        },
        t + 0.016,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 220.0,
        },
        t + 0.032,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 220.0,
        },
        t + 0.035,
    );
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    assert!(eng.springs.home_scroll.vel > 3.0);

    // Mid-glide touch catch zeros velocity immediately!
    let t2 = step_frames(&mut eng, 2, 1.0 / 60.0, t + 0.035);
    assert!(eng.springs.home_scroll.vel.abs() > 0.5);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 220.0,
        },
        t2,
    );
    assert_eq!(eng.springs.home_scroll.vel, 0.0);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Cancel,
            x: 400.0,
            y: 220.0,
        },
        t2 + 0.01,
    );
}

#[test]
fn touch_parity_1tap_cycle_back_chevron_carplay_jump_beads_sliders_and_fm() {
    let mut eng = wake_engine();

    // 5-bead mercury tap to Stop 4 (Settings): bead 4 is at x = 328 + 4*36 = 472, y = 430
    tap_at(&mut eng, 472.0, 430.0, 2.0, 2.05);
    assert_eq!(eng.frame().home_idx, HOME_STOP_SETTINGS);

    // Tap center of Home to enter Settings
    tap_at(&mut eng, 400.0, 220.0, 2.1, 2.15);
    assert_eq!(eng.frame().screen, Screen::Settings);

    // Tap Display category on Horizon Ridge (N=4: Display = cat 1 -> x = 310, y = 95)
    tap_at(&mut eng, 310.0, 95.0, 2.2, 2.25);
    assert_eq!(eng.frame().set_cat_idx, CAT_DISPLAY);

    // 1-tap Cycle row (Display -> Illumination at row 0, y = 184): cycles Auto(0) -> Night(1) -> Day(2)
    tap_at(&mut eng, 500.0, 184.0, 2.3, 2.35);
    tap_at(&mut eng, 500.0, 184.0, 2.4, 2.45);
    assert!(eng.frame().effective_day_mode);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::SetDayMode(true))
    );

    // Direct horizontal drag on Night Trim slider (row 1, y = 252) without tapping first!
    swipe_at(&mut eng, (461.0, 252.0), (626.0, 252.0), 2.5, 2.55, 2.58);
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::SetNightTrim(2))
    );

    // First top-left '<' back chevron tap (36, 34) exits Adjust -> Pane
    // identically to HardKey::Back; second tap exits Settings -> Home!
    for ts in [2.60, 2.66] {
        tap_at(&mut eng, 36.0, 34.0, ts, ts + 0.02);
        if ts < 2.65 {
            assert_eq!(eng.frame().screen, Screen::Settings);
            assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
        }
    }
    assert_eq!(eng.frame().screen, Screen::Home);

    // Enter FM, drag along silk wave to fine-tune, then tap top-right CarPlay dot (675, 34)
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 2.7);
    swipe_at(&mut eng, (200.0, 266.0), (420.0, 266.0), 2.75, 2.80, 2.85);
    assert_eq!(eng.frame().audio.fm_mode, FmMode::FineTune);
    assert!(eng.frame().audio.tuned_freq > 96.0);

    // Tap top-right CarPlay indicator -> jumps straight to CarPlay
    tap_at(&mut eng, 675.0, 34.0, 2.9, 2.95);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
}

#[test]
fn settings_vertical_touch_drag_rubber_band_and_inertial_flick() {
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.0);
    // Select Display category (cat 1, 7 rows -> max_top = 3, max_px = 204)
    eng.handle_input(KodoInput::CommanderRotate(1), 2.02);
    assert_eq!(eng.frame().set_cat_idx, CAT_DISPLAY);

    // Drag downward past top -> rubber-band overscroll (< 0, bounded by -220)
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 200.0,
            y: 220.0,
        },
        2.10,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 200.0,
            y: 340.0,
        },
        2.14,
    );
    let expected_rb = rubber_band(-120.0, 220.0);
    assert!((eng.frame().set_scroll_y - expected_rb).abs() < 1e-3);
    // Wave 14 Item #10: touch-scrolling while on Horizon Ridge leaves `set_zone == Rail` untouched!
    assert_eq!(eng.frame().set_zone, SettingsZone::Rail);

    // Cancel touch bounces smoothly back to y = 0 without firing a tap
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Cancel,
            x: 200.0,
            y: 340.0,
        },
        2.15,
    );
    let t = step_frames(&mut eng, 50, 1.0 / 60.0, 2.15);
    assert!(eng.frame().set_scroll_y.abs() < 1.0);

    // Fast upward inertial flick launches true iOS exponential coast (`exp(-6.5 * dt)`, capped
    // at 1,200 px/s) across multiple rows while leaving `set_row_idx` untouched!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 200.0,
            y: 380.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 200.0,
            y: 320.0,
        },
        t + 0.016,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 200.0,
            y: 230.0,
        },
        t + 0.032,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 200.0,
            y: 230.0,
        },
        t + 0.035,
    );
    assert!(eng.set_scroll_inertia_vy > 300.0);
    assert!(eng.set_scroll_inertia_vy <= 1_200.0);
    assert_eq!(eng.frame().set_row_idx, 0);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t + 0.035);
    assert!(eng.frame().set_scroll_y >= 2.0 * SET_ROW_PITCH);
    assert_eq!(eng.frame().set_row_idx, 0);
}

#[test]
fn volume_touch_drag_usb_scrub_wrap_and_tone_presets() {
    let mut eng = wake_engine();

    // Open Volume overlay via VolumeUiSync so vol_alpha rises above 0.35
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 29,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        2.0,
    );
    let t = step_frames(&mut eng, 25, 1.0 / 60.0, 2.0);
    assert!(eng.frame().volume.alpha > 0.35);

    // Touch drag along Macro Right Crescent (x >= 680, y=436 bottom -> y=44 top) adjusts
    // latched Nav stream with inverse perceptual taper across 0..=40 (Layer 1 owns floor policy)
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 760.0,
            y: 436.0,
        },
        t,
    );
    assert_eq!(eng.frame().volume.stream, AudioStream::Nav);
    assert_eq!(eng.frame().volume.level, 0);
    // Mid-drag at 36% visual height (~y=295) must invert v^0.68 back to ~22% linear (~9/40)!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 760.0,
            y: 436.0 - 0.36 * (436.0 - 44.0),
        },
        t + 0.01,
    );
    assert!(
        (8..=10).contains(&eng.frame().volume.level),
        "36% visual crescent drag must invert perceptual taper back to ~22% linear (9/40), got {}",
        eng.frame().volume.level
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 760.0,
            y: 44.0,
        },
        t + 0.02,
    );
    assert_eq!(eng.frame().volume.level, 40);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 760.0,
            y: 44.0,
        },
        t + 0.03,
    );

    // Let Concept #7 right-crescent Volume HUD retract cleanly before testing far-right x=764 USB scrub
    let t = step_frames(&mut eng, 160, 1.0 / 60.0, t + 0.03);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);

    // Switch to FM -> tap USB header tab (x=140, y=34) -> scrub wave near end -> auto-advances track
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), t + 0.05);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 140.0,
            y: 34.0,
        },
        t + 0.06,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 140.0,
            y: 34.0,
        },
        t + 0.08,
    );
    assert_eq!(eng.frame().audio.source, AudioSource::Usb);

    // Scrub near track end (x = 764 -> pos = dur_s - 1.0) then step > 1.0s to wrap to track 1
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 764.0,
            y: 266.0,
        },
        t + 0.10,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 764.0,
            y: 266.0,
        },
        t + 0.12,
    );
    let _ = eng.drain_actions().count();
    step_frames(&mut eng, 70, 1.0 / 60.0, t + 0.12);
    assert_eq!(eng.frame().audio.usb_idx, 1);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::UsbSelectTrack(1))
    );

    // TonePreset::Takumi converges col_a toward Takumi crimson
    eng.handle_input(KodoInput::SetTone(TonePreset::Takumi), t + 2.0);
    step_frames(&mut eng, 120, 1.0 / 60.0, t + 2.0);
    assert!((eng.frame().col_a[0] - TONE_TAKUMI.col_a[0]).abs() < 0.02);
    assert!((eng.frame().col_a[1] - TONE_TAKUMI.col_a[1]).abs() < 0.02);
    assert!((eng.frame().col_a[2] - TONE_TAKUMI.col_a[2]).abs() < 0.02);
}

#[test]
fn hard_key_music_fm_usb_toggle_and_home_z2_stop_mapping() {
    let mut eng = wake_engine();

    // Music from Home enters FM; pressing Music again on FM toggles FM <-> USB
    eng.handle_input(KodoInput::KeyPress(HardKey::Music), 2.0);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().audio.source, AudioSource::Fm);
    let _ = eng.drain_actions().count();

    eng.handle_input(KodoInput::KeyPress(HardKey::Music), 2.05);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().audio.source, AudioSource::Usb);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::SetAudioSource(AudioSource::Usb))
    );

    eng.handle_input(KodoInput::KeyPress(HardKey::Music), 2.10);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().audio.source, AudioSource::Fm);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::SetAudioSource(AudioSource::Fm))
    );

    // Home from Fm (Z=2) keeps matching Home stop (home_idx = 1)
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.15);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, 1);

    // Short Home on Home Stop 1 (Audio) while carplay_live jumps straight to CarPlay!
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.20);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Home from CarPlay always lands on home_idx = 0 for blurred rack-focus
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.25);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, 0);

    // Home from Maps (Z=2) keeps matching Home stop (HOME_STOP_MAPS = 2)
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), 2.27);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.28);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);

    // Home from Settings (Z=2) keeps matching Home stop (HOME_STOP_SETTINGS = 3);
    // pressing short Home again on Stop 3 calmly glides to Stop 0 without entering CarPlay.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.30);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.35);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_SETTINGS);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), 2.36);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);

    // Back from any Home stop (stop 2) -> CarPlay when carplay_live
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.40);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Music on FM when usb_tracks is empty still toggles cleanly to honest USB empty screen (#29)
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 2.45);
    eng.set_usb_tracks(UsbDriveState::Unplugged, &[]);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::Music), 2.50);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert_eq!(eng.frame().audio.source, AudioSource::Usb);
    assert_eq!(eng.frame().audio.usb_drive_state, UsbDriveState::Unplugged);
    // Pushing play on empty USB never emits fake UsbSetPlaying(true)
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.55);
    assert!(!eng.frame().audio.usb_playing);
    assert!(eng.drain_actions().next().is_none());
}

fn assert_multi_detent_rotary_clamps(eng: &mut KodoEngine, t: f64) {
    // 1. Multi-detent spins on Home clamp cleanly to [0, 4] instead of dropping overshoot!
    eng.handle_input(KodoInput::CommanderRotate(5), t);
    assert_eq!(eng.frame().home_idx, 4, "+5 from 0 must clamp to stop 4");
    // Already at boundary -> tactile bounce only, stays on 4
    eng.handle_input(KodoInput::CommanderRotate(2), t + 0.02);
    assert_eq!(eng.frame().home_idx, 4);
    assert!(eng.springs.home_scroll.vel > 0.0);
    eng.handle_input(KodoInput::CommanderRotate(-6), t + 0.04);
    assert_eq!(eng.frame().home_idx, 0, "-6 from 4 must clamp to stop 0");
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.06);
    assert_eq!(eng.frame().home_idx, 1);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.08);
    assert_eq!(eng.frame().home_idx, 4, "+4 from 1 must clamp to stop 4");
    eng.handle_input(KodoInput::CommanderRotate(-3), t + 0.10);
    assert_eq!(eng.frame().home_idx, 1);
    eng.handle_input(KodoInput::CommanderRotate(-4), t + 0.12);
    assert_eq!(eng.frame().home_idx, 0);

    // 2. Device Horizon multi-detent clamp (2 phones + "Pair Phone" => max_idx = 2)
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.14);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    eng.handle_input(KodoInput::CommanderRotate(5), t + 0.16);
    assert_eq!(eng.frame().pairing.dev_idx, 2);
    eng.handle_input(KodoInput::CommanderRotate(-5), t + 0.18);
    assert_eq!(eng.frame().pairing.dev_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t + 0.20);
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());

    // 3. CarPlayStandby DeviceList multi-detent clamp (2 phones + "Pair New iPhone" => max_idx = 2)
    eng.bt.standby_mode = StandbyMode::DeviceList;
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t + 0.21);
    assert_eq!(eng.frame().screen, Screen::CarPlayStandby);
    eng.handle_input(KodoInput::CommanderRotate(5), t + 0.22);
    assert_eq!(eng.frame().pairing.standby_row_idx, 2);
    eng.handle_input(KodoInput::CommanderRotate(-5), t + 0.24);
    assert_eq!(eng.frame().pairing.standby_row_idx, 0);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.26);

    // 4. Settings Rail & Pane multi-detent clamp
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.28);
    let last_cat = eng.settings.len() - 1;
    eng.handle_input(KodoInput::CommanderRotate(8), t + 0.30);
    assert_eq!(eng.frame().set_cat_idx, last_cat);
    eng.handle_input(KodoInput::CommanderRotate(-8), t + 0.32);
    assert_eq!(eng.frame().set_cat_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.34);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    let last_row = eng.settings[0].rows.len() - 1;
    eng.handle_input(KodoInput::CommanderRotate(10), t + 0.36);
    assert_eq!(eng.frame().set_row_idx, last_row);
    eng.handle_input(KodoInput::CommanderRotate(-10), t + 0.38);
    assert_eq!(eng.frame().set_row_idx, 0);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.40);
}

fn assert_post_usb_dismiss_home_scroll(eng: &mut KodoEngine, mut t: f64) {
    // 5. Post-UsbOsBundlePrompt dismissal via Cancel Push, Back, Home, and Touch (including
    //    async popup opening mid-Home finger drag!) -> immediate single- & multi-tick Home scroll!
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    let dismiss_modes: [(&str, u8); 4] = [
        ("push-cancel", 0),
        ("back", 1),
        ("home", 2),
        ("touch-cancel", 3),
    ];
    for (tag, mode) in dismiss_modes {
        let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", tag, true);
        // Simulate an active Home drag interrupted by USB insertion on the first pass.
        if mode == 0 {
            eng.handle_input(
                KodoInput::Touch {
                    kind: TouchEventKind::Down,
                    x: 400.0,
                    y: 260.0,
                },
                t,
            );
            eng.handle_input(
                KodoInput::Touch {
                    kind: TouchEventKind::Move,
                    x: 340.0,
                    y: 260.0,
                },
                t + 0.016,
            );
            assert!(eng.home_drag.is_horizontal());
        }
        eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t + 0.02);
        assert_eq!(
            eng.frame().confirm.active,
            Some(ConfirmKind::UsbOsBundlePrompt { bundle })
        );
        assert!(
            !eng.home_drag.is_horizontal(),
            "open_confirm must clear any in-flight Home finger drag"
        );
        t = step_frames(eng, 10, 1.0 / 60.0, t + 0.03);
        match mode {
            0 => eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t),
            1 => eng.handle_input(KodoInput::KeyPress(HardKey::Back), t),
            2 => eng.handle_input(KodoInput::KeyPress(HardKey::Home), t),
            _ => tap_at(eng, 560.0, 162.0, t, t + 0.02),
        }
        assert!(
            eng.frame().confirm.active.is_none(),
            "mode={tag} must dismiss UsbOsBundlePrompt"
        );
        // Immediately rotate across all 5 stops with single- and multi-detent deltas!
        for (dt_s, delta, exp) in [
            (0.03, 1, 1),
            (0.05, 1, 2),
            (0.07, 1, 3),
            (0.08, 1, 4),
            (0.09, -5, 0),
            (0.11, 6, 4),
            (0.13, -4, 0),
        ] {
            eng.handle_input(KodoInput::CommanderRotate(delta), t + dt_s);
            assert_eq!(eng.frame().home_idx, exp, "mode={tag} delta={delta}");
        }
        t = step_frames(eng, 40, 1.0 / 60.0, t + 0.15);
        assert!((eng.frame().home_scroll - 0.0).abs() < 0.05);
        eng.handle_input(KodoInput::UsbOsBundleChanged(None), t);
    }
}

#[test]
fn walkup_bug2_multi_detent_rotary_clamps_and_post_usb_dismiss_scrolls_all_stops() {
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone A", false, false),
        PairedDeviceUi::new("Phone B", false, false),
    ]);
    let t = step_frames(&mut eng, 25, 1.0 / 60.0, 0.0);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, 0);

    assert_multi_detent_rotary_clamps(&mut eng, t);
    assert_post_usb_dismiss_home_scroll(&mut eng, t);
}

#[test]
fn wave12_device_dive_vertical_touch_swipe_down_up_overscroll_and_guards() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 1.0;

    // 1. With < 2 paired phones, vertical swipe-up on Home Stop 0 MUST NOT open Device Horizon.
    eng.set_paired_devices(&[PairedDeviceUi::new("Only iPhone", false, false)]);
    swipe_at(
        &mut eng,
        (400.0, 340.0),
        (402.0, 230.0),
        t,
        t + 0.05,
        t + 0.08,
    );
    t = step_frames(&mut eng, 10, dt, t + 0.1);
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
    assert_eq!(eng.frame().pairing.dive_s, 0.0);

    // 2. With 2+ paired phones: downward swipe must not open; upward swipe tracks 1:1 and commits.
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Work iPhone", false, false),
    ]);
    swipe_at(
        &mut eng,
        (400.0, 140.0),
        (402.0, 260.0),
        t,
        t + 0.05,
        t + 0.08,
    );
    assert!(
        !eng.frame().pairing.horizon.is_device_horizon_open() && eng.frame().pairing.dive_s == 0.0,
        "downward swipe on Home Stop 0 must NOT open Device Horizon (natural direction is swipe UP)"
    );

    t += 0.10;
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 340.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 402.0,
            y: 260.0,
        },
        t + 0.05,
    ); // -80 px -> 0.50
    t = step_frames(&mut eng, 3, dt, t + 0.05);
    assert!(
        (eng.frame().pairing.dive_s - 0.50).abs() < 0.02,
        "80 px upward swipe must stay 1:1 pinned at dive_s ~ 0.50 across 60 Hz step(), got {}",
        eng.frame().pairing.dive_s
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 402.0,
            y: 100.0,
        },
        t + 0.05,
    );
    t = step_frames(&mut eng, 2, dt, t + 0.05);
    assert!(
        eng.frame().pairing.dive_s > 1.00 && eng.frame().pairing.dive_s <= 1.08,
        "overscroll up must rubber-band into (1.0, 1.08] across 60 Hz step(), got {}",
        eng.frame().pairing.dive_s
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 402.0,
            y: 100.0,
        },
        t + 0.02,
    );
    assert!(
        eng.frame().pairing.horizon.is_device_horizon_open(),
        "releasing upward swipe after 60 Hz step() must commit Device Horizon open"
    );
    t = step_frames(&mut eng, 30, dt, t + 0.05);
    assert!((eng.frame().pairing.dive_s - 1.0).abs() < 0.02);

    assert_device_dive_close_and_guards(&mut eng, dt, t);
}

fn assert_device_dive_close_and_guards(eng: &mut KodoEngine, dt: f32, mut t: f64) {
    // 3. Natural swipe-DOWN inside Device Horizon cancels if small and commits closed past <= 0.65.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 140.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 170.0,
        },
        t + 0.25,
    ); // slow +30 px -> 0.81
    t = step_frames(eng, 2, dt, t + 0.25);
    assert!(eng.frame().pairing.dive_s > 0.75 && eng.frame().pairing.dive_s < 0.90);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 170.0,
        },
        t + 0.10,
    );
    assert!(
        eng.frame().pairing.horizon.is_device_horizon_open(),
        "small slow downward drag must cancel back open"
    );
    t = step_frames(eng, 25, dt, t + 0.15);

    // Full downward swipe across 60 Hz step() closes Device Horizon cleanly
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 120.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 340.0,
        },
        t + 0.12,
    ); // +220 px -> rubber-band < 0
    t = step_frames(eng, 2, dt, t + 0.12);
    assert!(
        eng.frame().pairing.dive_s < 0.0 && eng.frame().pairing.dive_s >= -0.08,
        "overscroll down must rubber-band into [-0.08, 0.0) across 60 Hz step(), got {}",
        eng.frame().pairing.dive_s
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 340.0,
        },
        t + 0.02,
    );
    assert!(
        !eng.frame().pairing.horizon.is_device_horizon_open(),
        "releasing swipe-down after 60 Hz step() must close Device Horizon"
    );
    t = step_frames(eng, 30, dt, t + 0.05);
    assert!(eng.frame().pairing.dive_s.abs() < 0.02);

    // 4. Tapping bottom Home 4-bead indicator onto Stop 1..3 clears `pending_carplay_foreground`!
    eng.arm_pending_carplay_foreground();
    assert!(eng.is_pending_carplay_foreground());
    tap_at(eng, 472.0, 430.0, t, t + 0.03);
    assert_eq!(eng.frame().home_idx, HOME_STOP_SETTINGS);
    assert!(!eng.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), t + 0.05);
    t = step_frames(eng, 30, dt, t + 0.06);

    // 5. Reverse engagement during an active DeviceDive drag cleanly clears `dive_dragging`!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 340.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 260.0,
        },
        t + 0.05,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.06);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.10);
    let _ = step_frames(eng, 30, dt, t + 0.12);
    assert!(eng.frame().pairing.dive_s.abs() < 0.02);
}

#[test]
fn wave12_settings_left_right_always_switches_tabs_clamped_and_exits_adjust_and_phone_expand() {
    let mut eng = wake_engine();
    let t = 1.0;

    eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone A", false, false),
        PairedDeviceUi::new("Phone B", false, false),
    ]);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    let cat_count = eng.settings_cats().len();
    assert!(cat_count >= 4);

    // 1. In Rail zone: Right/Left switches tabs clamped (no wrap!) and stays in Rail.
    assert_eq!(eng.frame().set_zone, SettingsZone::Rail);
    assert_eq!(eng.frame().set_cat_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::Left), t + 0.01);
    assert_eq!(
        eng.frame().set_cat_idx,
        0,
        "Left at tab 0 must clamp (no wrap)"
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.02);
    assert_eq!(eng.frame().set_cat_idx, 1);
    assert_eq!(eng.frame().set_zone, SettingsZone::Rail);

    // 2. Deep in Pane zone (scrolled down to row 3): Right switches tab to cat 2, resets row=0, keeps Pane!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.03);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    eng.handle_input(KodoInput::CommanderRotate(3), t + 0.04);
    assert!(eng.frame().set_row_idx >= 2);
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.05);
    assert_eq!(eng.frame().set_cat_idx, 2);
    assert_eq!(eng.frame().set_row_idx, 0);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    // 3. Inside Adjust slider mode (Display -> Brightness): Right exits Adjust -> Pane & switches tab!
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        t + 0.06,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.07); // Rail -> Pane (row 0 = Brightness slider)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08); // Pane -> Adjust
    assert_eq!(eng.frame().set_zone, SettingsZone::Adjust);
    let disp_cat = eng.frame().set_cat_idx;
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.09);
    assert_eq!(eng.frame().set_cat_idx, disp_cat + 1);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);

    // 4. Inside Phones inline expanded row: Right/Left collapses expanded phone row & switches tab!
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        t + 0.10,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.11); // Rail -> Pane (row 0 = Pair New)
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.115); // row 1 = Phone A
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12); // Expand Phone A
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    let cp_cat = eng.frame().set_cat_idx;
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.13);
    assert_eq!(eng.frame().expanded_phone_idx, None);
    assert_eq!(eng.frame().set_cat_idx, cp_cat + 1);

    // 5. Right at final tab clamps without wrapping!
    for _ in 0..cat_count {
        eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.20);
    }
    assert_eq!(eng.frame().set_cat_idx, cat_count - 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.21);
    assert_eq!(
        eng.frame().set_cat_idx,
        cat_count - 1,
        "Right at last tab must clamp (no wrap)"
    );
}

#[test]
fn wave14_settings_touch_scroll_exponential_momentum_preserves_highlight_and_offscreen_push_scrolls_back()
 {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 2.0;

    // Enter Settings -> Display (7 rows, max_top = 3, max_px = 204), focus row 0 in Pane!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.02); // Display
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04); // Rail -> Pane row 0
    t = step_frames(&mut eng, 20, dt, t + 0.06);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(eng.frame().set_row_idx, 0);
    let initial_illum = match eng.settings_cats()[CAT_DISPLAY].rows[0].kind {
        SettingKind::Cycle { idx, .. } => idx,
        _ => panic!("expected Cycle row 0"),
    };

    // 1. 100 Hz upward touch-fling with a 3 ms lift-jitter micro-sample at the end:
    //    must ignore lift jitter, launch smooth exponential coast (`<= 1200 px/s`), and NEVER
    //    mutate `set_row_idx`!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 320.0,
            y: 380.0,
        },
        t,
    );
    for step in 1..=6 {
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Move,
                x: 320.0,
                y: 380.0 - (step as f32) * 14.0,
            },
            t + (step as f64) * 0.010,
        );
    }
    // 3 ms capacitive lift-jitter micro-sample (0 px displacement) right before Up!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 320.0,
            y: 380.0 - 84.0,
        },
        t + 0.063,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 320.0,
            y: 380.0 - 84.0,
        },
        t + 0.066,
    );
    assert!(
        eng.set_scroll_inertia_vy > 1_000.0 && eng.set_scroll_inertia_vy <= 1_200.0,
        "expected ~1200 px/s capped Settings coast ignoring 3 ms lift jitter, got {}",
        eng.set_scroll_inertia_vy
    );
    assert_eq!(eng.frame().set_row_idx, 0);

    // Coast to rest -> scrolled cleanly to bottom while highlight stayed on row 0 (now off-screen!).
    t = step_frames(&mut eng, 75, dt, t + 0.08);
    assert_eq!(eng.frame().set_row_idx, 0);
    assert!(
        eng.frame().set_scroll_y > 140.0,
        "exponential coast must travel past > 2 rows, got {}",
        eng.frame().set_scroll_y
    );
    assert!(eng.frame().row_screen_y < 100.0);

    // 2. Pressing Commander Push while row 0 is scrolled off-screen MUST scroll row 0 back into
    //    view instead of blindly entering Adjust / mutating an invisible setting!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(eng.springs.set_scroll_y.target, 0.0);
    assert_eq!(
        match eng.settings_cats()[CAT_DISPLAY].rows[0].kind {
            SettingKind::Cycle { idx, .. } => idx,
            _ => unreachable!(),
        },
        initial_illum
    );
    t = step_frames(&mut eng, 45, dt, t + 0.02);
    assert!(eng.frame().set_scroll_y < 2.0);

    // 3. Pre-lift 80 ms idle pause (> 65 ms cutoff) MUST yield strictly zero coast inertia!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 320.0,
            y: 360.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 320.0,
            y: 300.0,
        },
        t + 0.030,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 320.0,
            y: 300.0,
        },
        t + 0.110, // 80 ms idle pause before lifting!
    );
    assert_eq!(
        eng.set_scroll_inertia_vy, 0.0,
        "pausing > 65 ms before lifting must zero coast velocity"
    );
}

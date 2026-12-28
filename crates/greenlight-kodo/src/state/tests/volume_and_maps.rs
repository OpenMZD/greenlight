use super::*;

#[test]
fn volume_ui_sync_renders_normalized_stream_latch_and_music_muted_badge() {
    let mut eng = wake_engine();

    // 1. Silent sync (`show_overlay: false`) updates cache without waking HUD
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 16,
            music_muted: false,
            show_overlay: false,
            is_user_mute: false,
        },
        2.0,
    );
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);

    // 2. User-initiated Nav EvtVolumeUi wakes HUD on Nav
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 26,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        2.05,
    );
    let t = step_frames(&mut eng, 25, 1.0 / 60.0, 2.05);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Shown);
    assert_eq!(eng.frame().volume.stream, AudioStream::Nav);
    assert_eq!(eng.frame().volume.level, 26);
    assert!(!eng.frame().volume.music_muted);

    // 3. Music-only UserMute while latched on Nav keeps slider locked on Nav & shows muted badge
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Nav,
            level: 16,
            music_muted: true,
            show_overlay: true,
            is_user_mute: true,
        },
        t,
    );
    assert_eq!(eng.frame().volume.stream, AudioStream::Nav);
    assert!(!eng.frame().volume.muted);
    assert!(eng.frame().volume.music_muted);
    assert_eq!(eng.frame().volume.level, 26);
}

// ============================================================================
// 7. iOS DIRECT-MANIPULATION TOUCH PARITY (RUBBER-BAND, FLICK, CATCH, TAPS)
// ============================================================================

#[test]
fn p0_4_p2_2_p2_5_silent_goscreen_nav_ducking_default_live_call_tap_and_reverse_vol_drag() {
    let mut eng = KodoEngine::new_live();
    let _ = step_frames(&mut eng, 120, 1.0 / 60.0, 0.0);
    let _ = eng.drain_actions().count();

    // P2-2: Nav Ducking default is Balanced (idx=1, -12 dB matching AudioDspRouter::DEFAULT_NAV_DUCK_DB)
    match eng.settings_cats()[CAT_AUDIO].rows[AUDIO_ROW_NAV_DUCKING].kind {
        SettingKind::Cycle { options, idx } => {
            assert_eq!(idx, 1);
            assert_eq!(options[idx], "Balanced");
        }
        other => panic!("expected Cycle for Nav Ducking, got {other:?}"),
    }

    // P0-4: Programmatic KodoInput::GoScreen does NOT emit FocusCarPlay / ReturnFromCarPlay actions!
    eng.handle_input(KodoInput::CarPlayConnected(true), 2.1);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::GoScreen(Screen::Home), 2.2);
    assert!(eng.drain_actions().next().is_none());
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 2.3);
    assert!(eng.drain_actions().next().is_none());

    // P2-5(a): Live CallTimerSync(Some(42)) (with call_elapsed_s == None) enables top-center tap to CarPlay!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.4);
    eng.handle_input(KodoInput::CallTimerSync(Some(42)), 2.45);
    assert_eq!(eng.frame().volume.active_call_secs, Some(42));
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 34.0,
        },
        2.5,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 34.0,
        },
        2.52,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // P2-5(b): Volume drag during hardware Reverse works even when an SSP confirm overlay is hidden behind Reverse!
    eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("iPhone"),
            passkey: 482_910,
        },
        2.6,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 2.65);
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 26,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        2.68,
    );
    let _ = step_frames(&mut eng, 20, 1.0 / 60.0, 2.70);
    let before_vol = eng.frame().volume.level;
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 760.0,
            y: 120.0,
        },
        3.1,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 760.0,
            y: 120.0,
        },
        3.12,
    );
    assert_ne!(
        eng.frame().volume.level,
        before_vol,
        "Concept #7 right-crescent volume drag during Reverse must still work when SSP confirm is hidden behind Reverse"
    );
}

fn assert_maps_pan_zoom_and_reverse(eng: &mut KodoEngine, mut t: f64) {
    // 4. Commander Rotate zooms smoothly; 4-way Nudge pans & detaches; Push recenters; 2nd Push toggles North-Up!
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    t = step_frames(eng, 40, 1.0 / 60.0, t);
    assert!((eng.frame().map.camera_zoom_f32 - 16.0).abs() < 0.15);

    let lat_before_pan = eng.frame().map.camera_lat;
    let lon_before_pan = eng.frame().map.camera_lon;
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t);
    assert!(eng.frame().map.panned);
    assert!(
        (eng.frame().map.camera_lat - lat_before_pan).abs() > 1e-5
            || (eng.frame().map.camera_lon - lon_before_pan).abs() > 1e-5
    );
    // Back while panned Recenters first (does NOT leave Maps!)
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.02);
    assert_eq!(eng.frame().screen, Screen::Maps);
    assert!(!eng.frame().map.panned);

    // Push while centered toggles Heading-Up <-> North-Up
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert_eq!(eng.frame().map.orientation, MapOrientation::NorthUp);
    // Touch tap Compass (758, 446) toggles back to Heading-Up
    tap_at(eng, 758.0, 446.0, t + 0.06, t + 0.08);
    assert_eq!(eng.frame().map.orientation, MapOrientation::HeadingUp);

    // Touch tap "+" (758, 212) zooms in to 17.0
    tap_at(eng, 758.0, 212.0, t + 0.10, t + 0.12);
    t = step_frames(eng, 40, 1.0 / 60.0, t + 0.12);
    assert!((eng.frame().map.camera_zoom_f32 - 17.0).abs() < 0.15);

    // 5. 1-finger touch drag pans 1:1 and tap bottom-center "Recenter" (400, 446) snaps back
    swipe_at(eng, (400.0, 240.0), (460.0, 290.0), t, t + 0.02, t + 0.04);
    assert!(eng.frame().map.panned);
    tap_at(eng, 400.0, 446.0, t + 0.06, t + 0.08);
    assert!(!eng.frame().map.panned);

    // 6. FMVSS 111: Hardware Reverse unconditionally preempts Maps in 0 ms and restores Maps on exit!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.10);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.12);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.14);
    assert_eq!(eng.frame().screen, Screen::Maps);
    assert_eq!(eng.frame().reverse.w, 0.0);

    // 7. Distance & geodesic scale bar helpers
    assert_eq!(format_map_distance_imperial(150).as_str(), "500 ft");
    assert_eq!(format_map_distance_imperial(480).as_str(), "0.3 mi");
    let (scale_px, scale_lbl) = compute_map_scale_bar(43.0747, 15.0);
    assert!((48.0..=160.0).contains(&scale_px));
    assert!(!scale_lbl.is_empty());
}

#[test]
fn issue_24_maps_honest_empty_no_gps_ergonomics_and_0ms_reverse_preemption() {
    // 1. Fresh live engine starts 100% honest: no pack loaded, no GPS lock, zero fake cities!
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 90, 1.0 / 60.0, 0.0);
    assert!(!eng.frame().map.pack_loaded);
    assert!(!eng.frame().map.gps_valid);
    assert!(!eng.frame().map.show_vehicle_cursor);
    assert!(eng.map_viewport_camera().is_none());

    // Pressing Nav when CarPlay is disconnected enters Native Offline Maps directly!
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), t);
    assert_eq!(eng.frame().screen, Screen::Maps);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);
    assert!(eng.frame().maps_w > 0.95);

    // 2. Load a real .glmap pack WITHOUT GPS lock -> centers on real pack center at overview z=12, cursor hidden!
    eng.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc("Great Lakes"),
            center_lat: 43.0747,
            center_lon: -89.3841,
        },
        t,
    );
    assert!(eng.frame().map.pack_loaded);
    assert!(!eng.frame().map.gps_valid);
    assert!(!eng.frame().map.show_vehicle_cursor);
    assert!((eng.frame().map.camera_lat - 43.0747).abs() < 1e-4);
    assert!((eng.frame().map.camera_zoom_f32 - MAP_ZOOM_DEFAULT_OVERVIEW).abs() < 0.05);
    let (cam_no_gps, _) = eng.map_viewport_camera().expect("pack loaded -> camera");
    assert_eq!(cam_no_gps.zoom, 12);

    // 3. Receive valid GNSS fix -> glides to driving zoom (z=15), shows vehicle cursor at lower-third y=68%!
    eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0700,
            lon_deg: -89.3800,
            heading_deg: 45.0,
            speed_mps: 12.5,
        },
        t,
    );
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(eng.frame().map.gps_valid);
    assert!(eng.frame().map.show_vehicle_cursor);
    assert_eq!(eng.frame().map.orientation, MapOrientation::HeadingUp);
    assert!((eng.frame().map.anchor_y_frac - 0.68).abs() < 1e-3);
    assert!((eng.frame().map.camera_zoom_f32 - MAP_ZOOM_DEFAULT_DRIVING).abs() < 0.15);

    assert_maps_pan_zoom_and_reverse(&mut eng, t);
}

#[test]
fn issue_24_nav_key_routing_respects_active_native_tbt_vs_carplay() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 90, 1.0 / 60.0, 0.0);

    // 1. CarPlay connected + Native Maps idle -> Nav deep-links CarPlay Maps
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.02);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), t + 0.04);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        eng.drain_actions().any(|a| a
            == KodoAction::FocusCarPlay {
                deep_link_maps: true
            }),
        "Nav key with CarPlay live & idle native maps must emit FocusCarPlay(deep_link_maps: true)"
    );

    // 2. Native Maps active TBT (Navigating) while CarPlay is connected -> Nav returns to Screen::Maps!
    eng.handle_input(
        KodoInput::MapGuidanceUpdated {
            state: MapGuidanceUiState::Navigating,
            maneuver: HudManeuver::Left,
            distance_to_maneuver_m: 150,
            remaining_distance_m: 1_900,
            eta_seconds: 240,
            road_name: StackStr::from_str_trunc("E Washington Ave"),
            destination_name: StackStr::from_str_trunc("Capitol Square"),
        },
        t + 0.06,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), t + 0.08);
    assert_eq!(eng.frame().screen, Screen::Maps);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);

    // 3. CarPlay takes TBT (YieldedToCarPlay) -> Nav returns to CarPlay Maps!
    eng.handle_input(
        KodoInput::MapGuidanceUpdated {
            state: MapGuidanceUiState::YieldedToCarPlay,
            maneuver: HudManeuver::Straight,
            distance_to_maneuver_m: 0,
            remaining_distance_m: 0,
            eta_seconds: 0,
            road_name: StackStr::new(),
            destination_name: StackStr::new(),
        },
        t + 0.10,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Nav), t + 0.12);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::FocusCarPlay {
            deep_link_maps: true
        }));

    // 4. Home -> Stop 2 (Maps) ALWAYS opens Screen::Maps even while CarPlay is connected!
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.14);
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), t + 0.16);
    assert_eq!(eng.frame().screen, Screen::Maps);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);
}

#[test]
fn issue_24_audit_regressions_confirm_lr_reverse_drag_cleanup_call_tap_and_anchor_continuity() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 90, 1.0 / 60.0, 0.0);

    // Load pack + Heading-Up GPS fix at heading 45 deg
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), t);
    eng.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc("Great Lakes"),
            center_lat: 43.0747,
            center_lon: -89.3841,
        },
        t,
    );
    eng.handle_input(
        KodoInput::MapGpsFix {
            lat_deg: 43.0700,
            lon_deg: -89.3800,
            heading_deg: 45.0,
            speed_mps: 12.0,
        },
        t,
    );
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().map.orientation, MapOrientation::HeadingUp);
    assert!((eng.frame().map.vehicle_screen_x - 400.0).abs() < 0.5);
    assert!((eng.frame().map.vehicle_screen_y - 326.4).abs() < 0.5);

    // P2-2: Starting a touch pan from HeadingUp compensates the 0.68 -> 0.50 (86.4 px) anchor
    // shift so the vehicle/ground moves 1:1 with the drag delta (ZERO 86.4 px upward jump)!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 420.0,
            y: 250.0,
        },
        t + 0.016,
    );
    t = step_frames(&mut eng, 1, 1.0 / 60.0, t + 0.016);
    assert!(eng.frame().map.panned);
    assert!(
        (eng.frame().map.vehicle_screen_x - 420.0).abs() < 2.5
            && (eng.frame().map.vehicle_screen_y - 336.4).abs() < 2.5,
        "P2-2: expected vehicle at ~(420.0, 336.4) after (+20,+10) pan from (400,326.4), got ({:.1}, {:.1})",
        eng.frame().map.vehicle_screen_x,
        eng.frame().map.vehicle_screen_y
    );

    // P1-4(b): Engaging hardware Reverse mid-drag clears map_dragging AND zeros inertial pan
    // velocity so stepping inside Reverse never drifts camera coordinates!
    let cam_lat_at_rev = eng.frame().map.camera_lat;
    let cam_lon_at_rev = eng.frame().map.camera_lon;
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.01);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t + 0.01);
    assert!(
        (eng.frame().map.camera_lat - cam_lat_at_rev).abs() < 1e-7
            && (eng.frame().map.camera_lon - cam_lon_at_rev).abs() < 1e-7,
        "P1-4(b): map camera must not drift while in Reverse"
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    assert_eq!(eng.frame().screen, Screen::Maps);
    // Also verify inertial flick velocity is killed cleanly when Reverse engages mid-glide
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 520.0,
            y: 240.0,
        },
        t + 0.016,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 520.0,
            y: 240.0,
        },
        t + 0.032,
    );
    let cam_lat_before_rev2 = eng.frame().map.camera_lat;
    let cam_lon_before_rev2 = eng.frame().map.camera_lon;
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.033);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t + 0.033);
    assert!(
        (eng.frame().map.camera_lat - cam_lat_before_rev2).abs() < 1e-7
            && (eng.frame().map.camera_lon - cam_lon_before_rev2).abs() < 1e-7,
        "P1-4(b): inertial pan velocity must be cleared immediately on Reverse entry"
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    eng.handle_input(KodoInput::MapRecenter, t);
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);

    // P1-4(a): SSP Confirm prompt over Screen::Maps captures HardKey::Left/Right without panning!
    eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("iPhone"),
            passkey: 482_913,
        },
        t,
    );
    let lat_before_confirm = eng.frame().map.camera_lat;
    let lon_before_confirm = eng.frame().map.camera_lon;
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.02);
    assert!(eng.frame().confirm.focus_right);
    assert!(!eng.frame().map.panned);
    assert!((eng.frame().map.camera_lat - lat_before_confirm).abs() < 1e-7);
    assert!((eng.frame().map.camera_lon - lon_before_confirm).abs() < 1e-7);
    eng.handle_input(KodoInput::KeyPress(HardKey::Left), t + 0.04);
    assert!(!eng.frame().confirm.focus_right);
    assert!(!eng.frame().map.panned);
    // Cancel SSP prompt cleanly
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.06);

    // P2-1: Mid-call top-center timer tap (400, 34) on Screen::Maps jumps straight to CarPlay!
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.08);
    eng.handle_input(KodoInput::GoScreen(Screen::Maps), t + 0.10);
    eng.handle_input(KodoInput::CallTimerSync(Some(42)), t + 0.12);
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t + 0.12);
    assert_eq!(eng.frame().screen, Screen::Maps);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 34.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 34.0,
        },
        t + 0.02,
    );
    assert_eq!(
        eng.frame().screen,
        Screen::CarPlay,
        "P2-1: tapping top-center call timer on Screen::Maps must jump straight to CarPlay"
    );
}

fn assert_concept7_taper_and_mute_retract(eng: &mut KodoEngine, dt: f32, mut t: f64) {
    // Strictly monotonic perceptual audio taper (0->0, 1->1, cruising 0.22 -> ~0.357, exact inverse!)
    assert_eq!(perceptual_volume_taper(0.0), 0.0);
    assert_eq!(perceptual_volume_taper(1.0), 1.0);
    assert_eq!(inverse_perceptual_volume_taper(0.0), 0.0);
    assert_eq!(inverse_perceptual_volume_taper(1.0), 1.0);
    let cruise_vis = perceptual_volume_taper(0.22);
    assert!(
        (cruise_vis - 0.357).abs() < 0.01,
        "cruising 22% linear volume must taper to ~36% visually, got {cruise_vis}"
    );
    let mut prev_taper = -1.0f32;
    for step in 0..=63 {
        let lin = step as f32 / 63.0;
        let vis = perceptual_volume_taper(lin);
        assert!(
            vis > prev_taper,
            "perceptual taper must be strictly monotonic"
        );
        assert!(
            (inverse_perceptual_volume_taper(vis) - lin).abs() < 1e-4,
            "inverse perceptual taper must round-trip cleanly"
        );
        prev_taper = vis;
    }

    // Volume DOWN drives negative directional wave breath (reverses cleanly within ~150 ms)
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 18,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t,
    );
    t = step_frames(eng, 10, dt, t);
    assert!(
        eng.frame().volume.wave_pulse < -0.10,
        "volume DOWN must contract directional acoustic waves (-pulse), got {}",
        eng.frame().volume.wave_pulse
    );

    // Wait 1.8 s hold -> mid-Exiting (~50%), then verify seamless mid-retract reversal!
    t = step_frames(eng, 108, dt, t);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Exiting);
    let mid_exit_t = eng.frame().volume.anim_t;
    assert!(mid_exit_t > 0.10 && mid_exit_t < 0.90);
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 19,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t,
    );
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Entering);
    assert!(
        (eng.frame().volume.anim_t - (1.0 - mid_exit_t)).abs() < 0.02,
        "mid-retract reversal must resume seamlessly at 1.0 - exit_t"
    );

    // 4. Mute preserves remembered level (vol_remembered_norm) while cross-morphing mute_s -> 1.0
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 19,
            music_muted: true,
            show_overlay: true,
            is_user_mute: true,
        },
        t,
    );
    t = step_frames(eng, 25, dt, t);
    assert!(eng.frame().volume.muted);
    assert_eq!(eng.frame().volume.level, 0);
    assert!(eng.frame().volume.remembered_norm > 0.40);
    assert!(eng.frame().volume.mute_s > 0.90);

    // Full Eclipse Retract after 2.0 s muted hold -> Hidden
    let _ = step_frames(eng, 150, dt, t);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);
    assert_eq!(eng.frame().volume.alpha, 0.0);
}

#[test]
fn drive8_concept7_crescent_ignition_retract_pearl_hysteresis_and_wave_pulse() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 2.0;

    // 1. Silent boot TAU volume sync (`show_overlay: false`) MUST keep HUD hidden (zero boot popup!)
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 16,
            music_muted: false,
            show_overlay: false,
            is_user_mute: false,
        },
        t,
    );
    t = step_frames(&mut eng, 3, dt, t);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);
    assert_eq!(eng.frame().volume.alpha, 0.0);
    assert!((eng.frame().volume.norm - 0.40).abs() < 0.005);

    // 2. Auto Daylight Pearl <-> Night Smoked hysteresis on CarPlay vs native dark Kodo Home
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    eng.handle_input(KodoInput::RightEdgeLuma(Some(180)), t);
    t = step_frames(&mut eng, 2, dt, t);
    assert!(
        eng.frame().volume.pearl_w > 0.99,
        "hidden HUD on bright CarPlay (>=168) snaps immediately to Pearl so Ignition never flashes dark"
    );
    eng.handle_input(KodoInput::RightEdgeLuma(Some(150)), t);
    t = step_frames(&mut eng, 2, dt, t);
    assert!(eng.frame().volume.pearl_w > 0.99);
    eng.handle_input(KodoInput::RightEdgeLuma(Some(120)), t);
    t = step_frames(&mut eng, 2, dt, t);
    assert!(eng.frame().volume.pearl_w < 0.01);
    eng.handle_input(KodoInput::RightEdgeLuma(Some(240)), t);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    t = step_frames(&mut eng, 2, dt, t);
    assert!(eng.frame().volume.pearl_w < 0.01);

    // 3. Kodo Crescent Ignition (280 ms) + directional wave breath
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 22,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t,
    );
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Entering);
    t = step_frames(&mut eng, 5, dt, t);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Entering);
    assert!(eng.frame().volume.anim_t > 0.20 && eng.frame().volume.anim_t < 0.40);
    assert!(
        eng.frame().volume.wave_pulse > 0.15,
        "volume UP must expand directional acoustic waves (+pulse), got {}",
        eng.frame().volume.wave_pulse
    );
    t = step_frames(&mut eng, 16, dt, t);
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Shown);

    assert_concept7_taper_and_mute_retract(&mut eng, dt, t);
}

#[test]
fn fork_c_volume_ui_sync_preserves_nav_latch_on_music_mute_and_suppresses_boot_flash() {
    let mut eng = KodoEngine::new_live();

    // 1. Silent boot-muted sync (show_overlay = false): zero HUD flash, music_muted = true.
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 16,
            music_muted: true,
            show_overlay: false,
            is_user_mute: false,
        },
        0.1,
    );
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);
    assert!(eng.frame().volume.music_muted);

    // 2. Driver turns volume knob during spoken Nav prompt -> Nav HUD opens, music stays muted!
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 24,
            music_muted: true,
            show_overlay: true,
            is_user_mute: false,
        },
        1.0,
    );
    assert_ne!(eng.frame().volume.phase, VolHudPhase::Hidden);
    assert_eq!(eng.frame().volume.stream, AudioStream::Nav);
    assert_eq!(eng.latched_vol_stream(), Some(AudioStream::Nav));
    assert_eq!(eng.frame().volume.level, 24);
    assert!(!eng.frame().volume.muted);
    assert!(eng.frame().volume.music_muted);

    // 3. While Nav HUD is open, driver toggles SwcMute (display=Music, latched=Nav, is_user_mute=true):
    //    Slider MUST stay locked on Nav while `music_muted` flips cleanly to false!
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Nav,
            level: 16,
            music_muted: false,
            show_overlay: true,
            is_user_mute: true,
        },
        1.5,
    );
    assert_eq!(eng.frame().volume.stream, AudioStream::Nav);
    assert_eq!(eng.latched_vol_stream(), Some(AudioStream::Nav));
    assert_eq!(eng.frame().volume.level, 24);
    assert!(!eng.frame().volume.music_muted);
}

#[test]
fn wave19c_double_mute_while_hud_shows_music_during_nav_latch_unmutes_cleanly() {
    let mut eng = KodoEngine::new_live();

    // Seed baseline Music volume silently (HUD hidden) while Nav is latched.
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Nav,
            level: 16,
            music_muted: false,
            show_overlay: false,
            is_user_mute: false,
        },
        0.1,
    );
    assert_eq!(eng.frame().volume.phase, VolHudPhase::Hidden);

    // Press #1 Mute while HUD is hidden & Nav latched -> HUD opens showing Music muted!
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Nav,
            level: 16,
            music_muted: true,
            show_overlay: true,
            is_user_mute: true,
        },
        1.0,
    );
    assert_ne!(eng.frame().volume.phase, VolHudPhase::Hidden);
    assert_eq!(eng.frame().volume.stream, AudioStream::Music);
    assert_eq!(eng.latched_vol_stream(), Some(AudioStream::Nav));
    assert!(eng.frame().volume.muted);
    assert!(eng.frame().volume.music_muted);
    assert_eq!(eng.frame().volume.level, 0);

    // Press #2 Mute while HUD is STILL open displaying Music -> MUST unmute Music cleanly
    // instead of flipping the open HUD into a broken muted Nav slider at level 0!
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Nav,
            level: 16,
            music_muted: false,
            show_overlay: true,
            is_user_mute: true,
        },
        1.4,
    );
    assert_eq!(eng.frame().volume.stream, AudioStream::Music);
    assert_eq!(eng.latched_vol_stream(), Some(AudioStream::Nav));
    assert!(!eng.frame().volume.muted);
    assert!(!eng.frame().volume.music_muted);
    assert_eq!(eng.frame().volume.level, 16);
}

#[test]
fn wave19c_touch_drag_pins_latched_vol_stream_against_background_sync() {
    let mut eng = KodoEngine::new_live();
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 20,
            music_muted: false,
            show_overlay: false,
            is_user_mute: false,
        },
        0.1,
    );
    // Open HUD first and step until vol_alpha > 0.35 so right-edge crescent hit-test is active.
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 20,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        0.5,
    );
    for i in 1..=12 {
        eng.step(1.0 / 60.0, 0.5 + (i as f64) / 60.0);
    }
    assert!(eng.frame().volume.alpha > 0.35);
    // Clear latched_vol_stream to simulate an unpinned drag start where active_audio_stream == Nav.
    eng.vol.latched_stream = None;
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 760.0,
            y: 220.0,
        },
        0.75,
    );
    assert_eq!(eng.latched_vol_stream(), Some(AudioStream::Nav));

    // Silent background VolumeUiSync changing active_audio_stream mid-drag must NOT hijack stream!
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 12,
            music_muted: false,
            show_overlay: false,
            is_user_mute: false,
        },
        0.80,
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 760.0,
            y: 160.0,
        },
        0.85,
    );
    let actions: Vec<_> = eng.drain_actions().collect();
    assert!(
        actions.iter().any(|a| matches!(
            a,
            KodoAction::SetVolume {
                stream: AudioStream::Nav,
                ..
            }
        )),
        "ongoing touch drag must remain pinned to Nav: {actions:?}"
    );
}

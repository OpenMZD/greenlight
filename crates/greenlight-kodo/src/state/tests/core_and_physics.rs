use super::*;

fn assert_home_and_tone_tables(eng: &KodoEngine) {
    // 5 honest Home destinations (CarPlay, FM Radio, Maps, Vehicle, Settings)
    assert_eq!(eng.home_items().len(), 5);
    assert_eq!(eng.home_items()[HOME_STOP_CARPLAY].id, "carplay");
    assert_eq!(eng.home_items()[HOME_STOP_FM].id, "fm");
    assert_eq!(eng.home_items()[HOME_STOP_MAPS].id, "maps");
    assert_eq!(eng.home_items()[HOME_STOP_VEHICLE].id, "vehicle");
    assert_eq!(eng.home_items()[HOME_STOP_SETTINGS].id, "settings");

    // 3 tones
    assert_eq!(TONES.len(), 3);
    assert!(tone_palette(TonePreset::Adaptive).is_none());
    assert_eq!(
        tone_palette(TonePreset::Obsidian).unwrap().col_a,
        [0.44, 0.50, 0.58]
    );
    assert_eq!(
        tone_palette(TonePreset::Takumi).unwrap().col_a,
        [0.56, 0.18, 0.24]
    );
}

fn assert_audio_and_settings_tables(eng: &KodoEngine) {
    // 6 FM presets & exact X coords matching GLSL shader lines 1254-1255
    assert_eq!(eng.fm_presets().len(), 6);
    let expected_nx = [70.7, 119.2, 174.7, 230.1, 313.3, 562.9];
    for (p, exp_x) in eng.fm_presets().iter().zip(expected_nx.iter()) {
        assert!(
            (freq_to_x(p.freq) - exp_x).abs() < 0.08,
            "freq {} -> {} (expected ~{})",
            p.freq,
            freq_to_x(p.freq),
            exp_x
        );
    }
    assert!((preset_center_x(0) - 68.0).abs() < 1e-4);
    assert!((preset_center_x(2) - 333.6).abs() < 1e-4);

    // 4 USB sample tracks in desktop sim (new_live() boots with 0)
    assert_eq!(eng.usb_tracks().len(), 4);
    assert_eq!(eng.usb_tracks()[0].title, "Awake");
    assert_eq!(eng.usb_tracks()[3].title, "Instant Crush");

    // Honest v1.0 4 Settings categories with exact row counts (#29)
    assert_eq!(eng.settings_cats().len(), 4);
    assert_eq!(eng.settings_cats()[CAT_AUDIO].name, "Audio");
    assert_eq!(eng.settings_cats()[CAT_AUDIO].rows.len(), 2);
    assert_eq!(eng.settings_cats()[CAT_DISPLAY].name, "Display");
    assert_eq!(eng.settings_cats()[CAT_DISPLAY].rows.len(), 7);
    assert_eq!(eng.settings_cats()[CAT_CARPLAY].name, "Phones");
    assert_eq!(eng.settings_cats()[CAT_CARPLAY].rows.len(), 5); // Pair New Phone + 1 default paired + Commander Home + Status + Clear Pairings
    assert_eq!(eng.settings_cats()[CAT_SYSTEM].name, "System");
    assert_eq!(eng.settings_cats()[CAT_SYSTEM].rows.len(), 5);
}

fn assert_formatters_and_vol_colors() {
    // Dynamic N-category Horizon Ridge spacing (#29: N=4 -> 130,310,490,670; N=5 -> 88,244,400,556,712)
    assert!((settings_cat_x(0, 4) - 130.0).abs() < 1e-4);
    assert!((settings_cat_x(1, 4) - 310.0).abs() < 1e-4);
    assert!((settings_cat_x(2, 4) - 490.0).abs() < 1e-4);
    assert!((settings_cat_x(3, 4) - 670.0).abs() < 1e-4);
    assert!((settings_cat_x(0, 5) - 88.0).abs() < 1e-4);
    assert!((settings_cat_x(2, 5) - 400.0).abs() < 1e-4);
    assert_eq!(format_ssp_passkey(482_910), "482  910");
    assert_eq!(format_ssp_passkey(7_042), "007  042");

    // Zero-alloc formatters
    assert_eq!(format_slider_val(2, " dB", true), "+2 dB");
    assert_eq!(format_slider_val(0, " dB", true), "0 dB");
    assert_eq!(format_slider_val(-4, " dB", true), "-4 dB");
    assert_eq!(format_slider_val(80, "%", false), "80%");
    assert_eq!(format_mm_ss(134.0), "2:14");
    assert_eq!(format_mm_ss(65.0), "1:05");

    // Volume stream RGB colors
    assert_eq!(get_vol_stream_colors(AudioStream::Music), [0.96, 0.98, 1.0]);
    assert_eq!(get_vol_stream_colors(AudioStream::Nav), [0.36, 0.72, 0.98]);
    assert_eq!(
        get_vol_stream_colors(AudioStream::Phone),
        [0.34, 0.86, 0.58]
    );
}

#[test]
fn data_tables_and_helpers_match_spec() {
    let eng = KodoEngine::new();
    assert_home_and_tone_tables(&eng);
    assert_audio_and_settings_tables(&eng);
    assert_formatters_and_vol_colors();
}

// ============================================================================
// 2. CRITICALLY-DAMPED SPRINGS, WAKE/SLEEP BREATH, AUDIO RMS & CP SHIMMER
// ============================================================================

#[test]
fn springs_critically_damped_and_fast_settle() {
    // Verify exact step_spring formula on a single step
    let mut s = Spring::new(0.0, 155.0, 24.2);
    s.target = 1.0;
    let dt = 1.0_f32 / 60.0;
    let expected_vel = (155.0_f32 * dt) * (-24.2_f32 * dt).exp();
    let expected_v = expected_vel * dt;
    step_spring(&mut s, dt);
    assert!((s.vel - expected_vel).abs() < 1e-6);
    assert!((s.v - expected_v).abs() < 1e-6);

    // Verify monotonic critically-damped settle (zero bounce)
    let mut max_v = s.v;
    for _ in 0..30 {
        step_spring(&mut s, dt);
        max_v = max_v.max(s.v);
    }
    assert!(
        s.v > 0.95,
        "screen spring should reach >95% by 500ms: v={}",
        s.v
    );
    for _ in 0..15 {
        step_spring(&mut s, dt);
        max_v = max_v.max(s.v);
    }
    assert!(
        s.v > 0.99,
        "screen spring should reach >99% by 750ms: v={}",
        s.v
    );
    assert!(
        max_v < 1.01,
        "critically-damped spring should not bounce: max_v={}",
        max_v
    );

    // smoothstep boundaries
    assert_eq!(smoothstep(0.0, 1.0, -0.5), 0.0);
    assert_eq!(smoothstep(0.0, 1.0, 0.5), 0.5);
    assert_eq!(smoothstep(0.0, 1.0, 1.5), 1.0);
}

#[test]
fn wake_sleep_breath_and_deep_sleep_action() {
    let mut eng = KodoEngine::new();
    // Boots at wake = 0.0 targeting 1.0
    assert!(eng.frame().wake < 0.01);
    assert_eq!(eng.frame().wake_text, 0.0);

    // After ~1.0s at 60Hz, ignition wake completes smoothly
    let t = step_frames(&mut eng, 65, 1.0 / 60.0, 0.0);
    assert!(eng.frame().wake > 0.95);
    assert!(eng.frame().wake_text > 0.95);

    // ACC OFF -> exhales smoothly back to 0 and emits RequestDeepSleep once settled
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t);
    assert!(!eng.frame().awake);
    let t = step_frames(&mut eng, 120, 1.0 / 60.0, t);
    assert!(eng.frame().wake < 0.015);
    assert_eq!(eng.frame().wake_text, 0.0);
    let actions: Vec<_> = eng.drain_actions().collect();
    assert_eq!(
        actions
            .iter()
            .filter(|a| matches!(a, KodoAction::RequestDeepSleep))
            .count(),
        1
    );

    // Additional sleep frames do NOT re-emit RequestDeepSleep
    step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert!(eng.drain_actions().next().is_none());
}

#[test]
fn audio_rms_external_and_synthetic_fallback() {
    let mut eng = wake_engine();

    // Synthetic fallback when ExternalAudioRms is None
    eng.step(1.0 / 60.0, 2.5);
    assert!(eng.frame().audio.audio_rms > 0.0 && eng.frame().audio.audio_rms <= 1.0);

    // Real TLV320AIC310x external RMS feed overrides synthetic envelope
    eng.handle_input(KodoInput::ExternalAudioRms(Some(0.42)), 2.52);
    eng.step(1.0 / 60.0, 2.54);
    assert!((eng.frame().audio.audio_rms - 0.42).abs() < 1e-6);

    // Music muted silences audio_rms even with external feed
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 24,
            music_muted: true,
            show_overlay: true,
            is_user_mute: true,
        },
        2.55,
    );
    eng.step(1.0 / 60.0, 2.57);
    assert_eq!(eng.frame().audio.audio_rms, 0.0);

    // Unmute restores external RMS
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 24,
            music_muted: false,
            show_overlay: true,
            is_user_mute: true,
        },
        2.58,
    );
    eng.step(1.0 / 60.0, 2.60);
    assert!((eng.frame().audio.audio_rms - 0.42).abs() < 1e-6);
}

// ============================================================================
// 3. EXACT 3D PROJECTIVE HINGE POSES & MAT4 VS GLSL projPlane3D (< 1e-3 px!)
// ============================================================================

#[test]
fn pose3d_mat4_agrees_with_proj_plane_3d_under_1e_3_px() {
    let sample_points: &[[f32; 2]] = &[
        // 4 screen corners
        [0.0, 0.0],
        [800.0, 0.0],
        [0.0, 480.0],
        [800.0, 480.0],
        // Pivot center
        [400.0, 240.0],
        // Home / FM hinge line y = 266
        [0.0, 266.0],
        [200.0, 266.0],
        [400.0, 266.0],
        [600.0, 266.0],
        [800.0, 266.0],
        // Settings Horizon Ridge hinge line y = 126
        [0.0, 126.0],
        [200.0, 126.0],
        [400.0, 126.0],
        [600.0, 126.0],
        [800.0, 126.0],
    ];

    // Collect diverse real transition poses + general 3-axis rotations
    let mut poses = vec![
        Pose3D::default(),
        hinge_pose_x(266.0, 0.0, -10.0, 110.0, -0.26, 0.06, 0.0),
        hinge_pose_x(266.0, 0.0, 10.0, -130.0, 0.14, -0.05, 0.0),
        hinge_pose_x(126.0, 0.0, -24.0, -298.0, 0.47, 0.0, 0.0),
        hinge_pose_x(126.0, 0.0, -8.0, -336.0, 0.49, -0.045, 0.0),
        Pose3D {
            pos: [0.0, 0.0, 140.0],
            rot: [0.0, 0.0, 0.0],
        },
        Pose3D {
            pos: [25.0, -18.0, -180.0],
            rot: [0.31, -0.22, 0.17],
        },
    ];

    // Also include live computed engine poses mid-transition
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::CommanderRotate(1), 2.0);
    eng.handle_input(KodoInput::CommanderRotate(1), 2.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.04); // enter Settings
    step_frames(&mut eng, 5, 1.0 / 60.0, 2.04);
    let f = eng.frame().clone();
    poses.extend_from_slice(&[
        f.pose_cp,
        f.pose_home,
        f.pose_set_rail,
        f.pose_set_pane,
        f.pose_fm,
    ]);

    for pose in &poses {
        let m = pose.to_mvp_800x480();
        for &[u, v] in sample_points {
            // Explicit column-major OpenGL vertex transform: gl_Position = uMVP * vec4(u, v, 0.0, 1.0)
            let x_c = m[0] * u + m[4] * v + m[12];
            let y_c = m[1] * u + m[5] * v + m[13];
            let z_c = m[2] * u + m[6] * v + m[14];
            let w_c = m[3] * u + m[7] * v + m[15];

            assert!(w_c > 0.05, "w_c must be in front of camera: w_c={w_c}");
            assert!(
                z_c >= -w_c && z_c <= w_c,
                "vertex ({u},{v}) clipped by depth frustum: z_c={z_c}, w_c={w_c}"
            );

            let ndc_x = x_c / w_c;
            let ndc_y = y_c / w_c;
            let screen_p = [(ndc_x + 1.0) * 400.0, (1.0 - ndc_y) * 240.0];

            // Round-trip back through exact GLSL projPlane3D
            let recovered = proj_plane_3d(screen_p, pose.pos, pose.rot)
                .expect("proj_plane_3d must intersect valid projected point");

            let err_x = (recovered[0] - u).abs();
            let err_y = (recovered[1] - v).abs();
            assert!(
                err_x < 1e-3 && err_y < 1e-3,
                "mat4 vs projPlane3D mismatch > 1e-3 px for pose {:?} at ({u},{v}): err=({err_x}, {err_y})",
                pose
            );
        }
    }
}

#[test]
fn hinge_lines_y266_and_y126_remain_pinned_under_pitch() {
    for &(hinge_y, rx) in &[
        (266.0_f32, -0.26_f32),
        (266.0, 0.31),
        (126.0, 0.47),
        (126.0, -0.18),
    ] {
        let pose = hinge_pose_x(hinge_y, 0.0, 0.0, 0.0, rx, 0.0, 0.0);
        for &x in &[0.0_f32, 200.0, 400.0, 600.0, 800.0] {
            let p = pose
                .project_point_800x480(x, hinge_y)
                .expect("hinge point visible");
            assert!(
                (p[0] - x).abs() < 1e-3 && (p[1] - hinge_y).abs() < 1e-3,
                "hinge y={hinge_y} rx={rx} drifted at x={x}: got {:?}",
                p
            );
        }
    }
}

// ============================================================================
// 4. 48-POINT TWIN-CONTOUR MORPHING FOCAL GLYPH
// ============================================================================

#[test]
fn morphing_glyph_48_points_endpoints_and_smoothstep_midpoint() {
    let shapes = sample_all_glyphs();
    assert_eq!(shapes[0].a.len(), MORPH_N + 1);
    assert_eq!(shapes[0].b.len(), MORPH_N + 1);

    // The CarPlay ring leaves a 72° gap, centered on the positive X axis.
    let end_angle = std::f32::consts::PI / 5.0;
    let [x, y] = shapes[0].a[0];
    assert!((x - 14.6 * end_angle.cos()).abs() < 1e-4);
    assert!((y - 14.6 * end_angle.sin()).abs() < 1e-4);
    assert!((shapes[0].a[MORPH_N][0] - x).abs() < 1e-4);
    assert!((shapes[0].a[MORPH_N][1] + y).abs() < 1e-4);

    // The USB wave spans x = -19..+19 and zeroes at both ends.
    assert!((shapes[1].a[0][0] - (-19.0)).abs() < 1e-4);
    assert!(shapes[1].a[0][1].abs() < 1e-4);
    assert!((shapes[1].a[MORPH_N][0] - 19.0).abs() < 1e-4);
    assert!(shapes[1].a[MORPH_N][1].abs() < 1e-4);

    // Midpoint scroll_pos = 0.5 has smoothstep(0.5) = 0.5 (exact average of stop 0 and stop 1)
    let mut out_a = [[0.0f32; 2]; MORPH_N + 1];
    let mut out_b = [[0.0f32; 2]; MORPH_N + 1];
    morph_glyph_into(&shapes, 0.5, &mut out_a, &mut out_b);
    for k in 0..=MORPH_N {
        assert!((out_a[k][0] - 0.5 * (shapes[0].a[k][0] + shapes[1].a[k][0])).abs() < 1e-5);
        assert!((out_b[k][1] - 0.5 * (shapes[0].b[k][1] + shapes[1].b[k][1])).abs() < 1e-5);
    }

    // Smoothstep at 0.25 -> f = 0.25^2 * (3 - 0.5) = 0.15625
    morph_glyph_into(&shapes, 1.25, &mut out_a, &mut out_b);
    let f_q = 0.25_f32 * 0.25 * (3.0 - 0.5);
    assert!(
        (out_a[12][0] - (shapes[1].a[12][0] + (shapes[2].a[12][0] - shapes[1].a[12][0]) * f_q))
            .abs()
            < 1e-5
    );
}

// ============================================================================
// 5. COMMANDER, HARD KEYS, NON-HIJACKING AUTO-LAUNCH, 0ms REVERSE, CLOCK/TEMP
// ============================================================================

#[test]
fn zero_reallocation_in_step_and_handle_input_hot_loop() {
    let mut eng = KodoEngine::new();
    let act_cap = eng.actions.capacity();
    let act_ptr = eng.actions.as_ptr();
    let set_ptr = eng.settings.as_ptr();
    let usb_ptr = eng.usb_tracks.as_ptr();

    // Hammer handle_input + step across every mode for 600 frames (10 simulated seconds)
    let mut t = 0.0;
    for i in 0..600 {
        t += 1.0 / 60.0;
        match i % 10 {
            0 => eng.handle_input(KodoInput::CommanderRotate(1), t),
            1 => eng.handle_input(
                KodoInput::VolumeUiSync {
                    display_stream: AudioStream::Music,
                    latched_stream: AudioStream::Music,
                    level: ((i / 10) % 40) as u8,
                    music_muted: false,
                    show_overlay: true,
                    is_user_mute: false,
                },
                t,
            ),
            2 => eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t),
            3 => eng.handle_input(KodoInput::KeyPress(HardKey::Back), t),
            4 => eng.handle_input(
                KodoInput::Touch {
                    kind: TouchEventKind::Down,
                    x: 400.0,
                    y: 240.0,
                },
                t,
            ),
            5 => eng.handle_input(
                KodoInput::Touch {
                    kind: TouchEventKind::Move,
                    x: 340.0,
                    y: 240.0,
                },
                t,
            ),
            6 => eng.handle_input(
                KodoInput::Touch {
                    kind: TouchEventKind::Up,
                    x: 340.0,
                    y: 240.0,
                },
                t,
            ),
            7 => eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t),
            8 => eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t),
            _ => eng.handle_input(
                KodoInput::VolumeUiSync {
                    display_stream: AudioStream::Music,
                    latched_stream: AudioStream::Music,
                    level: 20,
                    music_muted: (i / 10) % 2 == 0,
                    show_overlay: true,
                    is_user_mute: true,
                },
                t,
            ),
        }
        eng.step(1.0 / 60.0, t);
        if i % 40 == 0 {
            let _ = eng.drain_actions().count();
        }
    }

    assert_eq!(eng.actions.capacity(), act_cap);
    assert_eq!(eng.actions.as_ptr(), act_ptr);
    assert_eq!(eng.settings.as_ptr(), set_ptr);
    assert_eq!(eng.usb_tracks.as_ptr(), usb_ptr);
}

#[test]
fn typed_boot_veil_state_enforces_one_shot_and_touch_swallow() {
    use super::boot_veil::BootVeilState;

    let mut bv = BootVeilState::default();
    assert_eq!(bv, BootVeilState::Unarmed);
    assert_eq!(bv.phase(), BootVeilPhase::Inactive);
    assert!(!bv.is_consumed());

    // Pre-wake arm & disarm before consumption.
    bv.arm_for_wake();
    assert_eq!(bv, BootVeilState::ArmedForWake);
    assert!(bv.is_armed_for_wake());
    assert!(!bv.is_consumed());
    bv.disarm_wake_wait();
    assert_eq!(bv, BootVeilState::Unarmed);
    bv.arm_for_wake();

    // Activate once; re-activating or re-arming is permanently blocked.
    assert!(bv.activate());
    assert_eq!(bv.phase(), BootVeilPhase::Active);
    assert!(bv.is_consumed());
    assert!(!bv.activate());
    bv.arm_for_wake();
    assert!(bv.is_active());

    // Dismissing to Home with touch swallow retains swallow_touch even after 140 ms fade completes.
    assert!(bv.begin_exit_to_home(true));
    assert_eq!(bv.phase(), BootVeilPhase::ExitingToHome);
    assert!(bv.should_swallow_touch());
    bv.step(0.20, true, true, false);
    assert_eq!(
        bv,
        BootVeilState::Consumed {
            swallow_touch: true
        }
    );
    assert!(bv.should_swallow_touch());
    bv.clear_swallow_touch();
    assert_eq!(
        bv,
        BootVeilState::Consumed {
            swallow_touch: false
        }
    );
    assert!(!bv.should_swallow_touch());
    assert!(!bv.activate());
}

#[test]
fn typed_boot_veil_state_enforces_reverse_pause_carplay_exit_and_timeout() {
    use super::boot_veil::BootVeilState;

    // Transient Reverse preserves Active while keeping elapsed timer intact.
    let mut bv = BootVeilState::Unarmed;
    assert!(bv.activate());
    assert!(!bv.step(1.25, true, true, false));
    bv.on_enter_reverse();
    assert_eq!(bv, BootVeilState::Active { elapsed_s: 1.25 });
    assert!(bv.should_keep_on_reverse_exit(true, false));
    assert!(!bv.should_keep_on_reverse_exit(false, false));

    // Active -> ExitingToCarPlay completes into Consumed; Reverse during Exiting consumes cleanly.
    let mut bv_cp = BootVeilState::Unarmed;
    assert!(bv_cp.activate());
    assert!(bv_cp.begin_exit_to_carplay());
    assert!(bv_cp.is_exiting_to_carplay());
    bv_cp.on_enter_reverse();
    assert_eq!(
        bv_cp,
        BootVeilState::Consumed {
            swallow_touch: false
        }
    );

    // Timeout after 8.0 s (phone absent) transitions Active -> ExitingToHome and signals caller.
    let mut bv_to = BootVeilState::Unarmed;
    assert!(bv_to.activate());
    assert!(!bv_to.step(4.0, false, true, false));
    assert_eq!(bv_to.elapsed_s(), 0.0);
    assert!(bv_to.step(8.1, true, true, false));
    assert_eq!(bv_to.phase(), BootVeilPhase::ExitingToHome);
}

#[test]
fn typed_modal_stack_enforces_scope_precedence_and_ssp_single_slot_invariants() {
    use super::modal_stack::{ModalOpenOutcome, ModalScope, ModalStack, modal_scope};

    let crit = ConfirmKind::CriticalWarning {
        id: WarningId::OilPressure,
    };
    let ssp_a = ConfirmKind::SspPasskey {
        passkey: 111_222,
        device_name: StackStr::from_str_trunc("Phone A"),
    };
    let ssp_b = ConfirmKind::SspPasskey {
        passkey: 333_444,
        device_name: StackStr::from_str_trunc("Phone B"),
    };
    let usb_prompt = ConfirmKind::UsbKeyPrompt {
        kind: UsbKeyKind::Update,
        version: StackStr::from_str_trunc("2.0.0"),
    };
    let clear = ConfirmKind::ClearPairings;

    assert_eq!(modal_scope(crit), ModalScope::CriticalAlert);
    assert_eq!(modal_scope(ssp_a), ModalScope::BluetoothHandshake);
    assert_eq!(modal_scope(usb_prompt), ModalScope::GlobalPrompt);
    assert_eq!(modal_scope(clear), ModalScope::ScreenScoped);

    // Critical preempts SSP into paused without declining it.
    let mut stack = ModalStack::new();
    assert_eq!(
        stack.open(ssp_a),
        ModalOpenOutcome::Opened {
            default_focus_idx: ssp_a.default_focus_idx(),
            decline_superseded_ssp: false,
        }
    );
    assert_eq!(
        stack.open(crit),
        ModalOpenOutcome::Opened {
            default_focus_idx: crit.default_focus_idx(),
            decline_superseded_ssp: false,
        }
    );
    assert_eq!(stack.active(), Some(crit));
    assert_eq!(stack.paused(), Some(ssp_a));

    // A non-SSP modal arriving behind Critical supersedes paused SSP and MUST signal decline.
    assert_eq!(
        stack.open(usb_prompt),
        ModalOpenOutcome::ParkedBehindCritical {
            decline_superseded_ssp: true,
        }
    );
    assert_eq!(stack.paused(), Some(usb_prompt));

    // Reverse clears active Critical and paused GlobalPrompt, while preserving BluetoothHandshake.
    stack.dismiss_on_reverse();
    assert_eq!(stack.active(), None);
    assert_eq!(stack.paused(), None);
    assert_eq!(stack.visual(), None);

    // New SspPasskey(B) while earlier SspPasskey(A) was paused must NOT emit spurious decline.
    stack.open(ssp_a);
    stack.open(crit);
    stack.dismiss_on_reverse(); // leaves paused = Some(ssp_a)
    assert_eq!(stack.paused(), Some(ssp_a));
    assert_eq!(
        stack.open(ssp_b),
        ModalOpenOutcome::Opened {
            default_focus_idx: ssp_b.default_focus_idx(),
            decline_superseded_ssp: false,
        }
    );
    assert_eq!(stack.active(), Some(ssp_b));
    assert_eq!(stack.paused(), None);

    // Entering CarPlay without preserve_paused declines paused SSP; with preserve_paused keeps it.
    stack.open(crit);
    assert_eq!(stack.paused(), Some(ssp_b));
    assert!(!stack.dismiss_non_critical_on_carplay(true));
    assert_eq!(stack.paused(), Some(ssp_b));
    assert!(stack.dismiss_non_critical_on_carplay(false));
    assert_eq!(stack.paused(), None);
    assert_eq!(stack.active(), Some(crit));

    // Sleep dismisses GlobalPrompt only, never CriticalAlert.
    stack.open(usb_prompt); // parked behind Critical
    stack.dismiss_on_sleep();
    assert_eq!(stack.paused(), None);
    assert_eq!(stack.active(), Some(crit));
}

#[test]
fn typed_horizon_state_enforces_valid_transitions() {
    use super::horizon::{HorizonState, PairingExitTarget, PairingOrigin};

    let mut hz = HorizonState::default();
    assert_eq!(hz, HorizonState::Closed);
    assert!(!hz.is_device_horizon_open());
    assert!(!hz.is_pairing_open());

    hz.open_devices();
    assert_eq!(hz, HorizonState::Devices);
    assert!(hz.is_device_horizon_open());
    assert!(!hz.is_pairing_open());

    // Pairing opened from DeviceHorizon returns to Devices when phones exist, or Home when empty.
    hz.open_pairing(PairingOrigin::DeviceHorizon);
    assert!(hz.is_device_horizon_open());
    assert!(hz.is_pairing_open());
    assert_eq!(hz.exit_pairing(true), PairingExitTarget::DeviceHorizon);
    assert_eq!(hz, HorizonState::Devices);

    hz.open_pairing(PairingOrigin::DeviceHorizon);
    assert_eq!(hz.exit_pairing(false), PairingExitTarget::Home);
    assert_eq!(hz, HorizonState::Closed);

    // Pairing opened from Settings returns to Settings and closes horizon.
    hz.open_pairing(PairingOrigin::Settings);
    assert_eq!(hz.exit_pairing(true), PairingExitTarget::Settings);
    assert_eq!(hz, HorizonState::Closed);
}

#[test]
fn typed_bt_pairing_session_enforces_exclusive_countdown_states() {
    use super::horizon::BtPairingSession;

    // BtPairingSession: Idle -> Active -> Expired (impossible to be both active and expired).
    let mut sess = BtPairingSession::default();
    assert_eq!(sess, BtPairingSession::Idle);
    assert!(!sess.is_active());
    assert!(!sess.is_expired());
    assert!(!sess.stop_if_active());

    sess.start();
    assert!(sess.is_active());
    assert!(!sess.is_expired());
    assert!(!sess.tick(60.0));
    assert!((sess.remaining_s() - 60.0).abs() < 0.01);
    assert!(sess.tick(60.5));
    assert_eq!(sess, BtPairingSession::Expired);
    assert!(sess.is_expired());
    assert!(!sess.is_active());
    assert_eq!(sess.remaining_s(), 0.0);

    sess.sync_external(true, 45.0, true);
    assert!(sess.is_active());
    assert!(!sess.is_expired());
    assert!(sess.stop_if_active());
    assert_eq!(sess, BtPairingSession::Idle);
}

#[test]
fn typed_carplay_transition_enforces_entry_and_exit_exclusivity() {
    use super::transitions::CarPlayTransition;

    // CarPlayTransition: Entering -> SettledCarPlay -> Exiting -> Idle (mutually exclusive).
    let mut cp = CarPlayTransition::default();
    assert_eq!(cp, CarPlayTransition::Idle);
    assert_eq!(cp.begin_enter(Screen::Home, false, 0.8, false, 0.0), 0.0);
    assert_eq!(cp.enter_from(), Some(Screen::Home));
    assert_eq!(cp.exit_to(), None);

    // Holding for IDR stays in Entering until video arrives or 4.0 s timeout returns fallback.
    assert_eq!(cp.step_entry(2.0, false, false), None);
    assert!(matches!(cp, CarPlayTransition::Entering { .. }));
    assert_eq!(cp.step_entry(2.1, false, false), Some(Screen::Home));

    // When video arrives, unblur sweeps 320 ms and settles into SettledCarPlay.
    cp.begin_enter(Screen::Home, false, 0.8, true, 0.0);
    assert_eq!(cp.step_entry(0.40, false, true), None);
    cp.finish_entry_if_done(true);
    assert_eq!(cp, CarPlayTransition::SettledCarPlay);

    // Mid-flight exit reversal preserves continuity cleanly.
    assert!(!cp.begin_exit(Screen::Home, 1.0));
    assert_eq!(cp.exit_to(), Some(Screen::Home));
    assert_eq!(cp.enter_from(), None);
    let mid_p = cp.step_exit(0.16, true).expect("active exit progress");
    assert!(mid_p > 0.5 && mid_p < 1.0);
    assert!(!cp.finish_exit_if_done());
    assert_eq!(cp.step_exit(0.20, true), Some(1.0));
    assert!(cp.finish_exit_if_done());
    assert_eq!(cp, CarPlayTransition::Idle);
}

#[test]
fn typed_sleep_lifecycle_enforces_single_deep_sleep_request_and_reverse_deferral() {
    use super::transitions::SleepLifecycle;

    // SleepLifecycle: ColdBootRevealArmed -> Awake -> ExhalingToSleep -> DeepSleep (single emit).
    let mut sl = SleepLifecycle::default();
    sl.snap_settled_awake();
    assert!(sl.is_awake());
    sl.arm_cold_boot_reveal();
    assert!(sl.is_cold_boot_reveal_armed());
    assert!(sl.is_awake());
    assert_eq!(sl.wake_target(), 0.0);
    sl.begin_cold_boot_reveal(false, 0.0);
    assert!(sl.is_awake());
    assert_eq!(sl.wake_target(), 1.0);
    assert_eq!(sl.step_max_dt(0.0), 1.0 / 60.0);

    // Reverse-deferred sleep latches and consumes once.
    sl.defer_sleep_until_reverse_exit();
    assert!(sl.pending_sleep_after_reverse());
    assert!(sl.take_pending_sleep_after_reverse());
    assert!(!sl.take_pending_sleep_after_reverse());

    // ACC-OFF exhale emits RequestDeepSleep strictly once, never while hw_reverse_engaged.
    assert!(sl.begin_sleep(1.0));
    assert!(matches!(sl, SleepLifecycle::ExhalingToSleep { .. }));
    assert!(!sl.take_deep_sleep_request(true, 0.0));
    assert!(sl.take_deep_sleep_request(false, 0.01));
    assert_eq!(sl, SleepLifecycle::DeepSleep);
    assert!(!sl.take_deep_sleep_request(false, 0.0));

    // Cold stealth pre-wake starts directly in DeepSleep and never emits spurious RequestDeepSleep.
    sl.enter_cold_stealth_sleep();
    assert_eq!(sl, SleepLifecycle::DeepSleep);
    assert!(!sl.begin_sleep(0.0));
    assert!(!sl.take_deep_sleep_request(false, 0.0));
}

use super::*;

fn assert_warning_catalog_glyphs_and_pixel_budgets() {
    let atlas = crate::msdf::MsdfAtlas::builtin();
    let text_meas = crate::msdf::TextBatcher::new(atlas, 0);
    assert_eq!(WARNING_CATALOG.len(), WARNING_CATALOG_LEN);
    assert_eq!(WARNING_CATALOG_LEN, 40);
    const {
        assert!(MAX_ACTIVE_WARNINGS >= WARNING_CATALOG_LEN);
    }
    let mut prev_sev = WarningSeverity::Critical;
    let wrapped_line_count =
        |text: &str, max_w: f32, weight: crate::msdf::FontWeight, size_px: f32| -> usize {
            let space_w = text_meas.measure_width(" ", weight, size_px);
            let mut lines = 0usize;
            let mut line_w = 0.0f32;
            for word in text.split_whitespace() {
                let ww = text_meas.measure_width(word, weight, size_px);
                assert!(
                    ww <= max_w,
                    "single word '{word}' ({ww:.1} px) exceeds wrap width {max_w:.1} px"
                );
                if lines == 0 {
                    lines = 1;
                    line_w = ww;
                } else if line_w + space_w + ww <= max_w {
                    line_w += space_w + ww;
                } else {
                    lines += 1;
                    line_w = ww;
                }
            }
            lines
        };
    for (idx, spec) in WARNING_CATALOG.iter().enumerate() {
        assert_eq!(spec.id.index(), idx, "catalog index mismatch at {idx}");
        assert!(
            spec.severity >= prev_sev,
            "catalog must be sorted Critical < Caution < Info at {idx}"
        );
        prev_sev = spec.severity;
        for (field, text) in [
            ("title", spec.title),
            ("action", spec.action),
            ("guidance", spec.guidance),
            ("subsystem", spec.subsystem),
            ("eyebrow", spec.eyebrow),
        ] {
            assert!(!text.is_empty(), "empty {field} at {idx}");
            for ch in text.chars().filter(|&c| c != ' ') {
                assert!(
                    atlas
                        .lookup_exact(crate::msdf::FontWeight::Regular, ch)
                        .is_some()
                        && atlas
                            .lookup_exact(crate::msdf::FontWeight::Semibold, ch)
                            .is_some(),
                    "warning {idx} ({}) field {field} contains missing MSDF glyph '{ch}' (U+{:04X})",
                    spec.title,
                    ch as u32
                );
            }
        }
        for (kind, text, weight, px, max_w) in [
            (
                "list title",
                spec.title,
                crate::msdf::FontWeight::Semibold,
                25.0,
                504.0,
            ),
            (
                "list action",
                spec.action,
                crate::msdf::FontWeight::Regular,
                19.5,
                512.0,
            ),
            (
                "detail title",
                spec.title,
                crate::msdf::FontWeight::Semibold,
                28.0,
                620.0,
            ),
            (
                "detail action",
                spec.action,
                crate::msdf::FontWeight::Semibold,
                24.0,
                672.0,
            ),
            (
                "detail subsystem",
                spec.subsystem,
                crate::msdf::FontWeight::Regular,
                18.0,
                440.0,
            ),
        ] {
            let w = text_meas.measure_width(text, weight, px);
            assert!(
                w <= max_w,
                "warning {idx} ({}) {kind} width {w:.1} > {max_w:.1} px",
                spec.title
            );
        }
        let guidance_lines =
            wrapped_line_count(spec.guidance, 668.0, crate::msdf::FontWeight::Regular, 22.0);
        assert!(
            guidance_lines <= 4,
            "warning {idx} ({}) guidance wraps to {guidance_lines} lines (> 4)",
            spec.title
        );
    }
    for ch in "Saved in Maintenance › Warnings"
        .chars()
        .filter(|&c| c != ' ')
    {
        assert!(
            atlas
                .lookup_exact(crate::msdf::FontWeight::Regular, ch)
                .is_some(),
            "modal footer contains missing MSDF glyph '{ch}' (U+{:04X})",
            ch as u32
        );
    }
}

fn assert_warning_0x0022_gating() {
    use mzd_protocol::{
        BodyLightingWipersEvent, SafetyAdasEvent, VehicleWarningsEvent, WARN_ACTIVE_BONNET,
        WARN_AFTER_RUN_COOL, WARN_AWD_4X4, WARN_BATTERY_CHARGING, WARN_BMS, WARN_BRAKE_SW_FAIL,
        WARN_COOLANT_TEMP_HIGH, WARN_DPF, WARN_EPB_MALFUNCTION, WARN_EPB_RED, WARN_ETC,
        WARN_EVP_MALFUNCTION, WARN_FREEZE_ICE, WARN_FUEL_CAP_OFF, WARN_FUEL_FILTER,
        WARN_GLOBAL_CONFIG, WARN_GLOWPLUG, WARN_LOW_FUEL, WARN_MIL, WARN_OIL_DETERIORATE,
        WARN_OIL_LEVEL, WARN_OIL_LEVEL_PT, WARN_OIL_PRESSURE, WARN_OIL_PSOL, WARN_OVER_REV,
        WARN_REGEN_BRK_FAIL, WARN_RUNFLAT, WARN_SEDIMENT, WARN_SRC_0102, WARN_SRC_0106,
        WARN_SRC_0143, WARN_SRC_0157, WARN_SRC_0158, WARN_TPMS,
    };

    let warn_0x0022_cases: &[(u32, u64, WarningId)] = &[
        (WARN_SRC_0157, WARN_OIL_PRESSURE, WarningId::OilPressure),
        (
            WARN_SRC_0157,
            WARN_BATTERY_CHARGING,
            WarningId::BatteryCharging,
        ),
        (WARN_SRC_0157, WARN_MIL, WarningId::CheckEngine),
        (WARN_SRC_0157, WARN_ETC, WarningId::ElectronicThrottle),
        (WARN_SRC_0157, WARN_OIL_LEVEL, WarningId::OilLevel),
        (
            WARN_SRC_0157,
            WARN_OIL_DETERIORATE,
            WarningId::OilDeteriorate,
        ),
        (WARN_SRC_0157, WARN_DPF, WarningId::ParticulateFilter),
        (WARN_SRC_0157, WARN_FUEL_FILTER, WarningId::FuelFilter),
        (WARN_SRC_0157, WARN_SEDIMENT, WarningId::FuelSediment),
        (WARN_SRC_0157, WARN_FUEL_CAP_OFF, WarningId::FuelCapOff),
        (WARN_SRC_0157, WARN_GLOWPLUG, WarningId::GlowPlug),
        (
            WARN_SRC_0157,
            WARN_AFTER_RUN_COOL,
            WarningId::AfterRunCooling,
        ),
        (WARN_SRC_0106, WARN_GLOBAL_CONFIG, WarningId::GlobalConfig),
        (WARN_SRC_0106, WARN_OIL_PSOL, WarningId::OilPressureSolenoid),
        (
            WARN_SRC_0106,
            WARN_BRAKE_SW_FAIL,
            WarningId::BrakeSwitchFail,
        ),
        (WARN_SRC_0106, WARN_BMS, WarningId::BatteryManagement),
        (
            WARN_SRC_0106,
            WARN_REGEN_BRK_FAIL,
            WarningId::RegenBrakeFail,
        ),
        (
            WARN_SRC_0143,
            WARN_COOLANT_TEMP_HIGH,
            WarningId::CoolantTempHigh,
        ),
        (WARN_SRC_0143, WARN_FREEZE_ICE, WarningId::FreezeIce),
        (WARN_SRC_0143, WARN_LOW_FUEL, WarningId::LowFuel),
        (WARN_SRC_0143, WARN_TPMS, WarningId::Tpms),
        (WARN_SRC_0143, WARN_AWD_4X4, WarningId::AwdSystem),
        (WARN_SRC_0102, WARN_EPB_RED, WarningId::EpbRed),
        (
            WARN_SRC_0102,
            WARN_EPB_MALFUNCTION,
            WarningId::EpbMalfunction,
        ),
        (WARN_SRC_0102, WARN_ACTIVE_BONNET, WarningId::ActiveBonnet),
        (
            WARN_SRC_0102,
            WARN_EVP_MALFUNCTION,
            WarningId::BrakeBoosterVacuum,
        ),
        (WARN_SRC_0102, WARN_RUNFLAT, WarningId::RunFlatTire),
        (
            WARN_SRC_0158,
            WARN_OIL_LEVEL_PT,
            WarningId::OilLevelPowertrain,
        ),
        (WARN_SRC_0158, WARN_OVER_REV, WarningId::EngineOverRev),
    ];
    assert_eq!(warn_0x0022_cases.len(), 29);

    let all_src = WARN_SRC_0157 | WARN_SRC_0106 | WARN_SRC_0143 | WARN_SRC_0102 | WARN_SRC_0158;
    for &(src, bit, expected_id) in warn_0x0022_cases {
        let wrong_src = VehicleWarningsEvent {
            valid_mask: all_src & !src,
            warning_bits_lo: bit,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(
                &wrong_src,
                &SafetyAdasEvent::default(),
                &BodyLightingWipersEvent::default(),
            ),
            0,
            "{expected_id:?} must stay masked when its WARN_SRC bit is clear"
        );
        let valid_ev = VehicleWarningsEvent {
            valid_mask: src,
            warning_bits_lo: bit,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(
                &valid_ev,
                &SafetyAdasEvent::default(),
                &BodyLightingWipersEvent::default(),
            ),
            expected_id.bit(),
            "{expected_id:?} must map cleanly when its WARN_SRC bit is set"
        );
    }
}

fn assert_warning_adas_body_and_sorting() {
    use mzd_protocol::{
        ADAS_FAULT_ACC_FAIL, ADAS_FAULT_CAM_OVERTEMP, ADAS_FAULT_DRSS_FAIL, ADAS_FAULT_PCS_FAIL,
        ADAS_FAULT_RADAR_BLOCKED, ADAS_FAULT_SCBS_BLOCKED, ADAS_FAULT_SCBS_UNAVAIL,
        BODY_VALID_FBCM, BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent,
        EXT_LAMP_HEADLIGHT_FAULT, SAFETY_VALID_CCM, SAFETY_VALID_SCBS, SAFETY_VALID_SMARTBRAKE,
        SafetyAdasEvent, VehicleWarningsEvent,
    };

    // 3. All 7 `0x001B` ADAS_FAULT_* bits strictly gated per owning group valid bit.
    let adas_cases: &[(u32, u8, WarningId)] = &[
        (
            SAFETY_VALID_SCBS,
            ADAS_FAULT_SCBS_UNAVAIL,
            WarningId::AdasScbsUnavailable,
        ),
        (
            SAFETY_VALID_SCBS,
            ADAS_FAULT_SCBS_BLOCKED,
            WarningId::AdasScbsBlocked,
        ),
        (
            SAFETY_VALID_SCBS,
            ADAS_FAULT_CAM_OVERTEMP,
            WarningId::AdasCameraOvertemp,
        ),
        (
            SAFETY_VALID_SMARTBRAKE,
            ADAS_FAULT_PCS_FAIL,
            WarningId::AdasPreCollisionFault,
        ),
        (
            SAFETY_VALID_SMARTBRAKE,
            ADAS_FAULT_ACC_FAIL,
            WarningId::AdasCruiseFault,
        ),
        (
            SAFETY_VALID_CCM,
            ADAS_FAULT_RADAR_BLOCKED,
            WarningId::AdasRadarBlocked,
        ),
        (
            SAFETY_VALID_CCM,
            ADAS_FAULT_DRSS_FAIL,
            WarningId::AdasDistanceFault,
        ),
    ];
    assert_eq!(adas_cases.len(), 7);
    let all_adas_valid = SAFETY_VALID_SCBS | SAFETY_VALID_SMARTBRAKE | SAFETY_VALID_CCM;
    for &(grp, fault_bit, expected_id) in adas_cases {
        let wrong_grp = SafetyAdasEvent {
            valid_mask: all_adas_valid & !grp,
            adas_fault_flags: fault_bit,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(
                &VehicleWarningsEvent::default(),
                &wrong_grp,
                &BodyLightingWipersEvent::default(),
            ),
            0,
            "{expected_id:?} must stay masked when its SAFETY_VALID group is clear"
        );
        let right_grp = SafetyAdasEvent {
            valid_mask: grp,
            adas_fault_flags: fault_bit,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(
                &VehicleWarningsEvent::default(),
                &right_grp,
                &BodyLightingWipersEvent::default(),
            ),
            expected_id.bit(),
            "{expected_id:?} must activate when its SAFETY_VALID group is set"
        );
    }

    // 4. All 3 non-overlapping `0x001A` body/fluid faults + strict fail-closed
    for raw_fail_closed in [0u8, 2u8, 3u8, 4u8] {
        let ev = BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS | BODY_VALID_FBCM,
            brake_fluid_level: raw_fail_closed,
            washer_fluid_level: raw_fail_closed,
            oil_pressure_warn: 1,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(
                &VehicleWarningsEvent::default(),
                &SafetyAdasEvent::default(),
                &ev,
            ),
            0,
            "brake/washer fluid raw={raw_fail_closed} & 0x001A oil_pressure_warn must remain inactive"
        );
    }
    let active_body = BodyLightingWipersEvent {
        valid_mask: BODY_VALID_LIGHTS_WIPERS | BODY_VALID_FBCM,
        brake_fluid_level: 1,
        washer_fluid_level: 1,
        exterior_lamp_mask: EXT_LAMP_HEADLIGHT_FAULT,
        ..Default::default()
    };
    assert_eq!(
        compute_active_warning_mask(
            &VehicleWarningsEvent::default(),
            &SafetyAdasEvent::default(),
            &active_body,
        ),
        WarningId::BrakeFluidLow.bit()
            | WarningId::HeadlightFault.bit()
            | WarningId::WasherFluidLow.bit()
    );
    let unvalid_body = BodyLightingWipersEvent {
        valid_mask: 0,
        brake_fluid_level: 1,
        washer_fluid_level: 1,
        exterior_lamp_mask: EXT_LAMP_HEADLIGHT_FAULT,
        ..Default::default()
    };
    assert_eq!(
        compute_active_warning_mask(
            &VehicleWarningsEvent::default(),
            &SafetyAdasEvent::default(),
            &unvalid_body,
        ),
        0
    );

    // 5. Priority sorting check
    let snap = build_active_warnings_snapshot(
        WarningId::WasherFluidLow.bit() | WarningId::Tpms.bit() | WarningId::OilPressure.bit(),
        0,
        0,
        None,
    );
    assert_eq!(
        snap.as_slice(),
        &[
            WarningId::OilPressure,
            WarningId::Tpms,
            WarningId::WasherFluidLow,
        ]
    );
    assert_eq!(snap.highest_severity, Some(WarningSeverity::Critical));
}

#[test]
fn warnings_catalog_covers_all_29_0x0022_7_adas_3_body_valid_mask_sna_and_sorting() {
    assert_warning_catalog_glyphs_and_pixel_budgets();
    assert_warning_0x0022_gating();
    assert_warning_adas_body_and_sorting();
}

fn assert_tpms_0120_non_hev_rules() {
    use mzd_protocol::{
        BodyLightingWipersEvent, SAFETY_VALID_CCM, SAFETY_VALID_SCBS, SAFETY_VALID_SMARTBRAKE,
        SAFETY_VALID_TPMS, SafetyAdasEvent, VehicleWarningsEvent,
    };

    let empty_veh = VehicleWarningsEvent::default();
    let empty_body = BodyLightingWipersEvent::default();

    let unvalid_tpms = SafetyAdasEvent {
        valid_mask: SAFETY_VALID_SCBS | SAFETY_VALID_SMARTBRAKE | SAFETY_VALID_CCM,
        tpms_display: 1,
        tpms_lamp: 2,
        tpms_buzzer: 1,
        ..Default::default()
    };
    assert_eq!(
        compute_active_warning_mask(&empty_veh, &unvalid_tpms, &empty_body),
        0
    );

    for (lamp, buzzer) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
        let ev = SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 1,
            tpms_lamp: lamp,
            tpms_buzzer: buzzer,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&empty_veh, &ev, &empty_body),
            WarningId::Tpms.bit()
        );
    }

    for (lamp, buzzer) in [(0, 0), (1, 1), (2, 0), (2, 1)] {
        let ev = SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 2,
            tpms_lamp: lamp,
            tpms_buzzer: buzzer,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&empty_veh, &ev, &empty_body),
            WarningId::TpmsMalfunction.bit()
        );
    }

    for buzzer in [0u8, 1u8] {
        let ev_blink = SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 0,
            tpms_lamp: 2,
            tpms_buzzer: buzzer,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&empty_veh, &ev_blink, &empty_body),
            WarningId::TpmsMalfunction.bit()
        );
        let ev_solid = SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 0,
            tpms_lamp: 1,
            tpms_buzzer: buzzer,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&empty_veh, &ev_solid, &empty_body),
            WarningId::Tpms.bit()
        );
    }
    let ev_buzzer_only = SafetyAdasEvent {
        valid_mask: SAFETY_VALID_TPMS,
        tpms_display: 0,
        tpms_lamp: 0,
        tpms_buzzer: 1,
        ..Default::default()
    };
    assert_eq!(
        compute_active_warning_mask(&empty_veh, &ev_buzzer_only, &empty_body),
        WarningId::Tpms.bit()
    );

    for (disp, lamp, buzzer) in [
        (0, 0, 0),
        (0, 3, 0),
        (0, 4, 1),
        (0, 0xFF, 0),
        (0, 0, 2),
        (0, 0, 3),
        (0, 0, 0xFF),
        (3, 0, 0),
        (3, 1, 1),
        (0xFF, 2, 1),
    ] {
        let ev = SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: disp,
            tpms_lamp: lamp,
            tpms_buzzer: buzzer,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&empty_veh, &ev, &empty_body),
            0,
            "calm/SNA (disp={disp}, lamp={lamp}, buzzer={buzzer}) must fail closed"
        );
    }
}

fn assert_tpms_0143_hev_and_engine_e2e() {
    use mzd_protocol::{
        ADAS_FAULT_SCBS_UNAVAIL, BodyLightingWipersEvent, SAFETY_VALID_SCBS, SAFETY_VALID_TPMS,
        SafetyAdasEvent, VehicleWarningsEvent, WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    let empty_body = BodyLightingWipersEvent::default();
    let empty_safety = SafetyAdasEvent::default();

    for raw in [0u8, 1u8] {
        let ev = VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: WARN_TPMS,
            tpms_state_raw: raw,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&ev, &empty_safety, &empty_body),
            WarningId::Tpms.bit()
        );
    }
    for raw in 2u8..=5u8 {
        let ev = VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: WARN_TPMS,
            tpms_state_raw: raw,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&ev, &empty_safety, &empty_body),
            WarningId::TpmsMalfunction.bit()
        );
        let ev_bit_clear = VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: 0,
            tpms_state_raw: raw,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&ev_bit_clear, &empty_safety, &empty_body),
            0
        );
        let ev_src_clear = VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_TPMS,
            tpms_state_raw: raw,
            ..Default::default()
        };
        assert_eq!(
            compute_active_warning_mask(&ev_src_clear, &empty_safety, &empty_body),
            0
        );
    }

    assert!(!WarningId::Tpms.is_critical());
    assert!(!WarningId::TpmsMalfunction.is_critical());
    assert_eq!(
        WarningId::TpmsMalfunction.severity(),
        WarningSeverity::Caution
    );
    assert_eq!(
        WarningId::TpmsMalfunction.spec().icon,
        WarningIconKind::Tpms
    );

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::CarPlayConnected(true), 1.0);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    eng.handle_input(
        KodoInput::SafetyAdasUpdated(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 1,
            tpms_lamp: 1,
            ..Default::default()
        }),
        1.1,
    );
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().warnings.as_slice(), &[WarningId::Tpms]);
    assert_eq!(
        eng.frame().warnings.highest_severity,
        Some(WarningSeverity::Caution)
    );

    eng.handle_input(
        KodoInput::SafetyAdasUpdated(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_SCBS,
            adas_fault_flags: ADAS_FAULT_SCBS_UNAVAIL,
            ..Default::default()
        }),
        1.2,
    );
    assert_eq!(
        eng.frame().warnings.as_slice(),
        &[WarningId::Tpms, WarningId::AdasScbsUnavailable]
    );
    assert_eq!(eng.frame().confirm.active, None);

    eng.handle_input(
        KodoInput::SafetyAdasUpdated(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 2,
            tpms_lamp: 2,
            ..Default::default()
        }),
        1.3,
    );
    assert_eq!(
        eng.frame().warnings.as_slice(),
        &[WarningId::TpmsMalfunction, WarningId::AdasScbsUnavailable]
    );
    assert_eq!(eng.frame().confirm.active, None);

    eng.handle_input(
        KodoInput::SafetyAdasUpdated(SafetyAdasEvent {
            valid_mask: SAFETY_VALID_TPMS,
            tpms_display: 0,
            tpms_lamp: 0,
            tpms_buzzer: 0,
            ..Default::default()
        }),
        1.4,
    );
    assert_eq!(
        eng.frame().warnings.as_slice(),
        &[WarningId::AdasScbsUnavailable]
    );

    eng.handle_input(KodoInput::ClearVehicleWarnings, 1.5);
    assert!(eng.frame().warnings.is_empty());

    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: WARN_TPMS,
            tpms_state_raw: 3,
            ..Default::default()
        }),
        1.6,
    );
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(
        eng.frame().warnings.as_slice(),
        &[WarningId::TpmsMalfunction]
    );
}

#[test]
fn warnings_tpms_0120_non_hev_and_0143_hev_distinction_sna_and_no_critical_modal() {
    assert_tpms_0120_non_hev_rules();
    assert_tpms_0143_hev_and_engine_e2e();
}

fn assert_critical_modal_details_and_ignition(eng: &mut KodoEngine) {
    use mzd_protocol::{
        BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, IgnitionState, VehicleWarningsEvent,
        WARN_COOLANT_TEMP_HIGH, WARN_OIL_PRESSURE, WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    // 6. Non-destructive paused_confirm stash & restore on OK!
    eng.open_confirm(ConfirmKind::ClearPairings);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        6.0,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 6.1);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    eng.cancel_confirm();
    assert_eq!(eng.frame().confirm.active, None);

    // 7. Ignition shutdown (`Run -> Off`) vs next `IgnitionState::Run`
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 6.2);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Off), 6.3);
    assert_eq!(
        eng.frame().confirm.active,
        None,
        "Run -> Off while awake must NOT spuriously re-pop an acknowledged Critical warning"
    );
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 6.35);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );

    // 8. `Details` action over live CarPlay with 2 active criticals + paused SSP
    eng.open_confirm(ConfirmKind::SspPasskey {
        passkey: 123_456,
        device_name: StackStr::from_str_trunc("Test iPhone"),
    });
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            brake_fluid_level: 1,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        6.45,
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CommanderRotate(1), 6.5);
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 6.55);
    let acts: Vec<_> = eng.drain_actions().collect();
    assert!(
        acts.iter()
            .any(|a| matches!(a, KodoAction::RespondSspConfirm { accepted: false })),
        "Details must decline any paused SSP passkey cleanly: {acts:?}"
    );
    assert!(
        acts.iter()
            .any(|a| matches!(a, KodoAction::ReturnFromCarPlay)),
        "Details from CarPlay must emit ReturnFromCarPlay: {acts:?}"
    );
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    assert_eq!(eng.nav_stack().depth(), 4);
    assert_eq!(eng.frame().confirm.active, None);

    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        6.8,
    );
    assert_eq!(eng.frame().confirm.active, None);

    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_COOLANT_TEMP_HIGH | WARN_TPMS,
            ..Default::default()
        }),
        7.0,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::CoolantTempHigh
        })
    );

    // 9. WakeSleep(false) clears active warnings & modal & ack latches cleanly.
    eng.handle_input(KodoInput::WakeSleep { awake: false }, 7.5);
    assert_eq!(eng.frame().warnings.count(), 0);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);
}

#[test]
fn warnings_critical_modal_dedup_queue_can_clear_reverse_preemption_and_paused_confirm() {
    use mzd_protocol::{
        BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, VehicleWarningsEvent, WARN_OIL_PRESSURE,
        WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::CarPlayConnected(true), 1.0);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
    let _ = eng.drain_actions().count();
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // 1. Caution + Info warnings MUST NEVER open a modal takeover over CarPlay!
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0143,
            warning_bits_lo: WARN_TPMS,
            ..Default::default()
        }),
        2.0,
    );
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        2.02,
    );
    assert_eq!(eng.frame().warnings.count(), 2);
    assert_eq!(
        eng.frame().warnings.highest_severity,
        Some(WarningSeverity::Caution)
    );
    assert_eq!(eng.frame().confirm.active, None);

    // 2. Rising-edge Critical (OilPressure) opens CriticalWarning modal over CarPlay
    let oil_and_tpms = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
        warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
        ..Default::default()
    };
    let tpms_only = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
        warning_bits_lo: WARN_TPMS,
        ..Default::default()
    };
    eng.handle_input(KodoInput::VehicleWarningsUpdated(oil_and_tpms), 3.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);

    // 3. 1-push OK dismisses modal cleanly with 0 CarPlay drop & dedups identical repeat CAN frames.
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 3.1);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        eng.drain_actions()
            .all(|a| !matches!(a, KodoAction::ReturnFromCarPlay)),
        "OK dismissal must keep CarPlay foreground active"
    );
    eng.handle_input(KodoInput::VehicleWarningsUpdated(oil_and_tpms), 3.5);
    assert_eq!(eng.frame().confirm.active, None);

    // 4. CAN clear resets the ack latch -> subsequent rising edge re-triggers!
    eng.handle_input(KodoInput::VehicleWarningsUpdated(tpms_only), 4.0);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(oil_and_tpms), 4.5);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );

    // 5. Multi-critical queue + CAN-clear auto-advance + 0 ms FMVSS 111 Reverse preemption!
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            brake_fluid_level: 1,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        4.6,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 4.7);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 5.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    eng.handle_input(KodoInput::VehicleWarningsUpdated(tpms_only), 5.2);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::BrakeFluidLow
        })
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 5.3);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            brake_fluid_level: 0,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        5.4,
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 5.5);
    assert_eq!(eng.frame().confirm.active, None);

    assert_critical_modal_details_and_ignition(&mut eng);
}

#[test]
fn warnings_list_detail_scroll_windowing_live_mutations_and_zero_speed_lockout() {
    use crate::layout::{
        HIT_WARNING_DETAIL_NEXT, HIT_WARNING_DETAIL_PREV, VEHICLE_MAINT_WARNINGS_ROW,
        vehicle_maint_action_rect, vehicle_warnings_list_row_rect,
    };
    use mzd_protocol::{
        VehicleGear, VehicleWarningsEvent, WARN_AWD_4X4, WARN_BMS, WARN_DPF, WARN_EPB_MALFUNCTION,
        WARN_ETC, WARN_EVP_MALFUNCTION, WARN_FUEL_CAP_OFF, WARN_FUEL_FILTER, WARN_GLOWPLUG,
        WARN_LOW_FUEL, WARN_MIL, WARN_OIL_DETERIORATE, WARN_OIL_LEVEL, WARN_OIL_PRESSURE,
        WARN_RUNFLAT, WARN_SEDIMENT, WARN_SRC_0102, WARN_SRC_0106, WARN_SRC_0143, WARN_SRC_0157,
        WARN_TPMS,
    };

    let mut eng = wake_engine();
    // Simulate highway driving (`100 km/h`, Drive) — Warnings List & Detail MUST have ZERO lockout!
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 1000,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_TPMS | WARN_MIL | WARN_LOW_FUEL,
            ..Default::default()
        }),
        1.1,
    );

    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.2);
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    assert_eq!(VehicleTab::Maintenance.action_count(), 4);
    let (wx, wy) = vehicle_maint_action_rect(VEHICLE_MAINT_WARNINGS_ROW).center();
    tap_at(&mut eng, wx, wy, 1.3, 1.32);
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);
    assert_eq!(eng.frame().warnings.count(), 3);

    let (rx, ry) = vehicle_warnings_list_row_rect(0, 3).center();
    tap_at(&mut eng, rx, ry, 1.4, 1.42);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::Tpms)
    );

    // Live higher-priority warning (`OilPressure`) arrives while viewing `Tpms` Detail
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS | WARN_MIL | WARN_LOW_FUEL,
            ..Default::default()
        }),
        1.5,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.55);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::Tpms)
    );
    assert_eq!(eng.frame().warnings.list_idx, 1);

    // Scrub Prev/Next via Commander rotary AND touch Prev/Next buttons!
    eng.handle_input(KodoInput::CommanderRotate(1), 1.6);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::CheckEngine)
    );
    let (px, py) = HIT_WARNING_DETAIL_PREV.center();
    tap_at(&mut eng, px, py, 1.7, 1.72);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::Tpms)
    );
    let (nx, ny) = HIT_WARNING_DETAIL_NEXT.center();
    tap_at(&mut eng, nx, ny, 1.8, 1.82);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::CheckEngine)
    );

    // Live clear of currently viewed warning (`CheckEngine`) -> pops cleanly back to `WarningsList`!
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS | WARN_LOW_FUEL,
            ..Default::default()
        }),
        1.9,
    );
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);

    // Scroll windowing test with 16 simultaneous active Caution/Info warnings (> 4 visible rows!).
    let many_bits = WARN_TPMS
        | WARN_MIL
        | WARN_ETC
        | WARN_EPB_MALFUNCTION
        | WARN_EVP_MALFUNCTION
        | WARN_OIL_LEVEL
        | WARN_OIL_DETERIORATE
        | WARN_LOW_FUEL
        | WARN_BMS
        | WARN_AWD_4X4
        | WARN_RUNFLAT
        | WARN_DPF
        | WARN_FUEL_FILTER
        | WARN_SEDIMENT
        | WARN_FUEL_CAP_OFF
        | WARN_GLOWPLUG;
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0106 | WARN_SRC_0143 | WARN_SRC_0102,
            warning_bits_lo: many_bits,
            ..Default::default()
        }),
        2.0,
    );
    assert_eq!(eng.frame().warnings.count(), 16);
    assert_eq!(eng.frame().warnings.list_scroll_top, 0);
    let start_idx = eng.frame().warnings.list_idx;

    for step in 0..7 {
        eng.handle_input(KodoInput::CommanderRotate(1), 2.1 + f64::from(step) * 0.02);
    }
    let expected_idx = (start_idx + 7).min(15);
    assert_eq!(eng.frame().warnings.list_idx, expected_idx);
    let scroll_before_drag = eng.frame().warnings.list_scroll_top;
    assert_eq!(scroll_before_drag, expected_idx + 1 - 4);

    swipe_at(&mut eng, (400.0, 160.0), (400.0, 340.0), 2.5, 2.55, 2.58);
    assert!(
        eng.frame().warnings.list_scroll_top < scroll_before_drag,
        "downward drag should scroll Warnings List back toward top"
    );

    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 2.7);
    assert_eq!(eng.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    assert_eq!(
        eng.frame().vehicle.maint_focus_row,
        VEHICLE_MAINT_WARNINGS_ROW
    );
}

fn assert_warnings_paused_ssp_and_ignition_cycles(
    ssp: ConfirmKind,
    crit_oil: mzd_protocol::VehicleWarningsEvent,
    clear_oil: mzd_protocol::VehicleWarningsEvent,
) {
    use mzd_protocol::IgnitionState;

    // 1a. Paused SspPasskey across Reverse preemption when Critical clears during Reverse
    for carplay_drops_in_reverse in [false, true] {
        let mut eng = wake_engine();
        eng.handle_input(KodoInput::CarPlayConnected(true), 1.0);
        eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
        eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
        eng.open_confirm(ssp);
        eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
        assert_eq!(
            eng.frame().confirm.active,
            Some(ConfirmKind::CriticalWarning {
                id: WarningId::OilPressure
            })
        );
        eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 1.2);
        assert_eq!(eng.frame().confirm.active, None);
        if carplay_drops_in_reverse {
            eng.handle_input(KodoInput::CarPlayConnected(false), 1.25);
        }
        eng.handle_input(KodoInput::VehicleWarningsUpdated(clear_oil), 1.3);
        eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 1.4);
        assert_eq!(
            eng.frame().confirm.active,
            Some(ssp),
            "paused SspPasskey must restore on Reverse exit (cp_drop={carplay_drops_in_reverse})"
        );
    }

    // 1b. Paused SspPasskey across LifecycleOpState::InProgress -> Idle preemption.
    let mut eng = wake_engine();
    eng.open_confirm(ssp);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    let mut op_ui = eng.frame().lifecycle;
    op_ui.op_state = LifecycleOpState::InProgress {
        op: LifecycleOpKind::UsbUpdate,
        progress_pct: Some(50),
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(op_ui), 1.2);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(clear_oil), 1.3);
    op_ui.op_state = LifecycleOpState::Idle;
    eng.handle_input(KodoInput::SystemLifecycleUpdated(op_ui), 1.4);
    assert_eq!(eng.frame().confirm.active, Some(ssp));

    // 1c. Paused SspPasskey across WakeSleep(false) -> WakeSleep(true).
    let mut eng = wake_engine();
    eng.open_confirm(ssp);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng.handle_input(KodoInput::WakeSleep { awake: false }, 1.2);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::WakeSleep { awake: true }, 1.5);
    assert_eq!(eng.frame().confirm.active, Some(ssp));

    // 2. Ignition cycles (Acc -> Run, Run -> Off -> Run, Run -> Acc -> Off -> Run, Run -> Acc -> Run)
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), 1.0);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.3);
    assert_eq!(eng.frame().confirm.active, None);

    for (seq_idx, shutdown_states) in [
        &[IgnitionState::Off][..],
        &[IgnitionState::Acc, IgnitionState::Off][..],
        &[IgnitionState::Acc][..],
    ]
    .iter()
    .enumerate()
    {
        let base_t = 1.4 + seq_idx as f64 * 0.4;
        for (i, &st) in shutdown_states.iter().enumerate() {
            eng.handle_input(KodoInput::IgnitionStateChanged(st), base_t + i as f64 * 0.1);
            assert_eq!(eng.frame().confirm.active, None);
        }
        eng.handle_input(
            KodoInput::IgnitionStateChanged(IgnitionState::Run),
            base_t + 0.25,
        );
        assert_eq!(
            eng.frame().confirm.active,
            Some(ConfirmKind::CriticalWarning {
                id: WarningId::OilPressure
            })
        );
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), base_t + 0.30);
        assert_eq!(eng.frame().confirm.active, None);
    }
}

fn assert_warnings_hardkeys_and_detail_touch(crit_oil: mzd_protocol::VehicleWarningsEvent) {
    use crate::layout::{HIT_WARNING_DETAIL_NEXT, HIT_WARNING_DETAIL_PREV};
    use mzd_protocol::{
        BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, VehicleWarningsEvent, WARN_OIL_PRESSURE,
        WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    // 3. HardKey::Nav & HardKey::Music with 1 and 2 queued Critical warnings over live CarPlay
    for key in [HardKey::Nav, HardKey::Music] {
        let mut eng = wake_engine();
        eng.handle_input(KodoInput::CarPlayConnected(true), 1.0);
        eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
        eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
        eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
        let _ = eng.drain_actions().count();
        eng.handle_input(KodoInput::KeyPress(key), 1.2);
        let acts: Vec<_> = eng.drain_actions().collect();
        assert_eq!(eng.frame().confirm.active, None);
        assert_eq!(eng.frame().screen, Screen::CarPlay);
        assert!(acts.iter().all(|a| !matches!(
            a,
            KodoAction::ReturnFromCarPlay | KodoAction::FocusCarPlay { .. }
        )));

        let mut eng2 = wake_engine();
        eng2.handle_input(KodoInput::CarPlayConnected(true), 1.0);
        eng2.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
        eng2.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
        eng2.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
        eng2.handle_input(
            KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
                valid_mask: BODY_VALID_LIGHTS_WIPERS,
                brake_fluid_level: 1,
                ..Default::default()
            }),
            1.15,
        );
        let _ = eng2.drain_actions().count();
        eng2.handle_input(KodoInput::KeyPress(key), 1.2);
        let acts2: Vec<_> = eng2.drain_actions().collect();
        assert_eq!(
            eng2.frame().confirm.active,
            Some(ConfirmKind::CriticalWarning {
                id: WarningId::BrakeFluidLow
            })
        );
        assert_eq!(eng2.frame().screen, Screen::CarPlay);
        assert!(acts2.iter().all(|a| !matches!(
            a,
            KodoAction::ReturnFromCarPlay | KodoAction::FocusCarPlay { .. }
        )));
    }

    // 4. Warning Detail Prev/Next touch geometry and Down==Up guard
    let mut eng = wake_engine();
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        1.0,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.05);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.1);
    eng.open_vehicle_warning_detail(WarningId::OilPressure);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );

    let (px, py) = HIT_WARNING_DETAIL_PREV.center();
    let (nx, ny) = HIT_WARNING_DETAIL_NEXT.center();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: px,
            y: py,
        },
        1.2,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: nx,
            y: ny,
        },
        1.22,
    );
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );

    tap_at(&mut eng, 654.0, 438.0, 1.3, 1.32);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::Tpms)
    );
    tap_at(&mut eng, 672.0, 438.0, 1.4, 1.42);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
}

fn assert_warnings_paused_supersede_crank_and_row_guards(
    ssp: ConfirmKind,
    crit_oil: mzd_protocol::VehicleWarningsEvent,
    clear_oil: mzd_protocol::VehicleWarningsEvent,
) {
    use crate::layout::vehicle_warnings_list_row_rect;
    use mzd_protocol::{
        IgnitionState, VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0143, WARN_SRC_0157,
        WARN_TPMS,
    };

    // 5. Paused non-SSP confirm cleared by LifecycleOpState::InProgress & SspPasskey(B) supersedes (A)
    let mut eng = wake_engine();
    eng.open_confirm(ConfirmKind::ClearPairings);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    let mut op_ui = eng.frame().lifecycle;
    op_ui.op_state = LifecycleOpState::InProgress {
        op: LifecycleOpKind::UsbUpdate,
        progress_pct: Some(25),
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(op_ui), 1.2);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(clear_oil), 1.3);
    op_ui.op_state = LifecycleOpState::Idle;
    eng.handle_input(KodoInput::SystemLifecycleUpdated(op_ui), 1.4);
    assert_eq!(eng.frame().confirm.active, None);

    let ssp_a = ConfirmKind::SspPasskey {
        passkey: 111_111,
        device_name: StackStr::from_str_trunc("Phone A"),
    };
    let ssp_b = ConfirmKind::SspPasskey {
        passkey: 222_222,
        device_name: StackStr::from_str_trunc("Phone B"),
    };
    let mut eng2 = wake_engine();
    eng2.open_confirm(ssp_a);
    eng2.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng2.handle_input(KodoInput::ReverseChanged { engaged: true }, 1.2);
    eng2.handle_input(KodoInput::VehicleWarningsUpdated(clear_oil), 1.25);
    let _ = eng2.drain_actions().count();
    eng2.open_confirm(ssp_b);
    let acts: Vec<_> = eng2.drain_actions().collect();
    assert!(
        acts.iter()
            .all(|a| !matches!(a, KodoAction::RespondSspConfirm { accepted: false }))
    );
    assert_eq!(eng2.frame().confirm.active, None);
    eng2.handle_input(KodoInput::ReverseChanged { engaged: false }, 1.3);
    assert_eq!(eng2.frame().confirm.active, Some(ssp_b));
    eng2.cancel_confirm();
    assert_eq!(eng2.frame().confirm.active, None);

    let mut eng3 = wake_engine();
    eng3.open_confirm(ssp_a);
    eng3.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng3.handle_input(KodoInput::WakeSleep { awake: false }, 1.2);
    let _ = eng3.drain_actions().count();
    eng3.open_confirm(ConfirmKind::ClearPairings);
    let acts3: Vec<_> = eng3.drain_actions().collect();
    assert!(
        acts3
            .iter()
            .any(|a| matches!(a, KodoAction::RespondSspConfirm { accepted: false }))
    );
    eng3.cancel_confirm();
    assert_eq!(eng3.frame().confirm.active, None);

    // 6. IgnitionState::Start cranking (`Run -> Start -> Run`) vs aborted re-crank + cold ACC ack
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Start), 1.3);
    assert_eq!(eng.frame().confirm.active, None);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.4);
    assert_eq!(eng.frame().confirm.active, None);

    for abort_state in [IgnitionState::Acc, IgnitionState::Off] {
        eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Start), 1.5);
        assert_eq!(eng.frame().confirm.active, None);
        eng.handle_input(KodoInput::IgnitionStateChanged(abort_state), 1.6);
        assert_eq!(eng.frame().confirm.active, None);
        eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.7);
        assert_eq!(
            eng.frame().confirm.active,
            Some(ConfirmKind::CriticalWarning {
                id: WarningId::OilPressure
            })
        );
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.8);
        assert_eq!(eng.frame().confirm.active, None);
    }

    let mut eng_acc = wake_engine();
    eng_acc.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.0);
    eng_acc.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.1);
    eng_acc.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), 1.2);
    eng_acc.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.3);
    assert_eq!(eng_acc.frame().confirm.active, None);

    // 7. Warnings List row tap requires down_row == up_row
    let mut eng = wake_engine();
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        1.0,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.05);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.1);
    eng.open_vehicle_warnings_list();
    let r0 = vehicle_warnings_list_row_rect(0, 2);
    let r1 = vehicle_warnings_list_row_rect(1, 2);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: r0.center().0,
            y: r0.y1 - 6.0,
        },
        1.2,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: r1.center().0,
            y: r1.y0 + 6.0,
        },
        1.22,
    );
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);

    // 8 & 9. Pairing completion / CarPlayConnected / CarPlay screen clears stale paused confirms
    let mut eng = wake_engine();
    eng.open_confirm(ssp);
    eng.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng.on_new_bt_device_paired_named(Some("Driver iPhone"));
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.2);
    assert_eq!(eng.frame().confirm.active, None);

    let mut eng2 = wake_engine();
    eng2.open_confirm(ssp);
    eng2.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng2.handle_input(KodoInput::CarPlayConnected(true), 1.2);
    eng2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.3);
    assert_eq!(eng2.frame().confirm.active, None);

    let mut eng3 = wake_engine();
    eng3.handle_input(KodoInput::CarPlayConnected(true), 1.0);
    eng3.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    eng3.handle_input(KodoInput::GoScreen(Screen::Settings), 1.0);
    eng3.open_confirm(ConfirmKind::ClearPairings);
    eng3.handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
    eng3.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.2);
    eng3.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.3);
    assert_eq!(eng3.frame().confirm.active, None);
}

#[test]
fn warnings_audit_regressions_paused_confirm_ignition_cycles_hardkeys_and_detail_touch() {
    use mzd_protocol::{VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0157};

    let ssp = ConfirmKind::SspPasskey {
        passkey: 482_910,
        device_name: StackStr::from_str_trunc("Driver iPhone"),
    };
    let crit_oil = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157,
        warning_bits_lo: WARN_OIL_PRESSURE,
        ..Default::default()
    };
    let clear_oil = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157,
        warning_bits_lo: 0,
        ..Default::default()
    };

    assert_warnings_paused_ssp_and_ignition_cycles(ssp, crit_oil, clear_oil);
    assert_warnings_hardkeys_and_detail_touch(crit_oil);
    assert_warnings_paused_supersede_crank_and_row_guards(ssp, crit_oil, clear_oil);
}

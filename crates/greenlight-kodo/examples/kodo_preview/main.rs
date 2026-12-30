//! Headless Real-GPU Offscreen Preview & Visual Verification Harness for Kodo Obsidian v1.3.
//!
//! Creates a real macOS Apple Silicon CGL OpenGL 2.1 offscreen context (zero external crates!),
//! compiles every Kodo GLSL ES 1.00 shader, renders the full canonical v1.3 screen & transition
//! suites at native 800x480 into PNG files, and reports per-frame draw calls, vertex counts, and GPU ms.
//!
//! Usage:
//!   cargo run --release -p greenlight-kodo --features preview --example kodo_preview -- /path/to/out_dir

#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod scenes_boot_and_overlays;
#[cfg(target_os = "macos")]
mod scenes_core;
#[cfg(target_os = "macos")]
mod scenes_drive7_drive8;
#[cfg(target_os = "macos")]
mod scenes_grouped_settings;
#[cfg(target_os = "macos")]
mod scenes_maps_and_oem;
#[cfg(target_os = "macos")]
mod scenes_settings_subpages;
#[cfg(target_os = "macos")]
mod scenes_vehicle3d;
#[cfg(target_os = "macos")]
mod scenes_vehicle_and_settings;
#[cfg(target_os = "macos")]
mod scenes_vehicle_v3;
#[cfg(target_os = "macos")]
mod scenes_volume;
#[cfg(target_os = "macos")]
mod scenes_warnings;

#[cfg(target_os = "macos")]
mod macos_entry {
    use std::path::PathBuf;
    use std::time::Instant;

    use greenlight_kodo::state::{KodoEngine, KodoInput, PairedDeviceUi, StackStr};

    use super::host::{PreviewHarness, make_day_maps_rgba, step_settled};
    use super::scenes_boot_and_overlays::{
        run_b3_overlay_scenes, run_boot_veil_scenes, run_lifecycle_scenes,
    };
    use super::scenes_core::{run_core_v13_scenes, run_live_standby_scenes};
    use super::scenes_drive7_drive8::{
        run_drive7_polish_scenes, run_drive8_transition_scenes, run_phones_inline_scenes,
        run_spatial_horizon_scenes,
    };
    use super::scenes_grouped_settings::{run_grouped_settings_suite, run_maint_single_back_suite};
    use super::scenes_maps_and_oem::{
        run_cold_boot_scenes, run_maps_scenes, run_oem_settings_scenes,
    };
    use super::scenes_settings_subpages::run_settings_subpages_suite;
    use super::scenes_vehicle_and_settings::run_vehicle_parity_suite;
    use super::scenes_vehicle_v3::run_vehicle_v3_suite;
    use super::scenes_vehicle3d::run_vehicle3d_suite;
    use super::scenes_volume::{run_cruising_volume_scenes, run_volume_hud_scenes};
    use super::scenes_warnings::run_warnings_suite;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PreviewMode {
        Default,
        VehicleParity,
        VehicleV3,
        Vehicle3d,
        MaintSingleBack,
        GroupedSettings,
        SettingsSubpages,
        Warnings,
    }

    fn parse_cli() -> Result<(PreviewMode, Option<PathBuf>, PathBuf), String> {
        let args: Vec<String> = std::env::args().collect();
        let mut mode = PreviewMode::Default;
        let mut default_dir = "/tmp/kodo-preview";
        let mut car_path: Option<PathBuf> = None;
        let mut out_dir: Option<PathBuf> = None;

        let mut i = 1usize;
        while i < args.len() {
            match args[i].as_str() {
                "--car" => {
                    let Some(p) = args.get(i + 1) else {
                        return Err("--car requires a path to a .glcar vehicle pack".into());
                    };
                    car_path = Some(PathBuf::from(p));
                    i += 2;
                }
                "--wave29" => {
                    mode = PreviewMode::VehicleParity;
                    default_dir = "/tmp/kodo-preview-wave29";
                    i += 1;
                }
                "--wave30" => {
                    mode = PreviewMode::VehicleV3;
                    default_dir = "/tmp/kodo-preview-wave30";
                    i += 1;
                }
                "--vehicle3d" => {
                    mode = PreviewMode::Vehicle3d;
                    default_dir = "/tmp/kodo-preview-vehicle3d";
                    i += 1;
                }
                "--wave32" => {
                    mode = PreviewMode::MaintSingleBack;
                    default_dir = "/tmp/kodo-preview-wave32";
                    i += 1;
                }
                "--wave32b" => {
                    mode = PreviewMode::GroupedSettings;
                    default_dir = "/tmp/kodo-preview-wave32b";
                    i += 1;
                }
                "--settings-subpages" => {
                    mode = PreviewMode::SettingsSubpages;
                    default_dir = "/tmp/kodo-preview-settings-subpages";
                    i += 1;
                }
                "--warnings" => {
                    mode = PreviewMode::Warnings;
                    default_dir = "/tmp/warnings-ui-gpu-snaps";
                    i += 1;
                }
                other => {
                    out_dir = Some(PathBuf::from(other));
                    i += 1;
                }
            }
        }
        Ok((
            mode,
            car_path,
            out_dir.unwrap_or_else(|| PathBuf::from(default_dir)),
        ))
    }

    pub fn run() -> Result<(), String> {
        let (mode, car_path, out_dir) = parse_cli()?;
        let mut h = PreviewHarness::new(out_dir)?;
        if let Some(path) = car_path {
            let hdr = h
                .renderer
                .load_car_pack_from_file(&path)
                .map_err(|e| format!("failed to load --car {}: {e}", path.display()))?;
            println!(
                "Custom .glcar pack: id={} name=\"{}\" verts={} tris={} scale_fit={:.3}",
                hdr.id,
                hdr.display_name,
                hdr.vertex_count,
                hdr.tri_count(),
                hdr.scale_fit
            );
        }

        match mode {
            PreviewMode::VehicleParity => return run_vehicle_parity_suite(&mut h, false),
            PreviewMode::VehicleV3 => return run_vehicle_v3_suite(&mut h),
            PreviewMode::Vehicle3d => return run_vehicle3d_suite(&mut h),
            PreviewMode::MaintSingleBack => return run_maint_single_back_suite(&mut h),
            PreviewMode::GroupedSettings => return run_grouped_settings_suite(&mut h),
            PreviewMode::SettingsSubpages => return run_settings_subpages_suite(&mut h),
            PreviewMode::Warnings => return run_warnings_suite(&mut h),
            PreviewMode::Default => {}
        }

        let mut engine = KodoEngine::new();
        engine.handle_input(
            KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alex's iPhone")),
            0.0,
        );
        engine.set_paired_devices(&[
            PairedDeviceUi::new("Alex's iPhone", true, false),
            PairedDeviceUi::new("Sarah's iPhone", false, false),
        ]);
        engine.set_system_telemetry(
            "GL_DATA · Persistent",
            "v1.0.0 · i.MX6Q",
            "Online · 0x00e0",
            "Connected · 60 FPS",
        );
        engine.set_live_rds(
            91_500,
            Some("WERN-FM"),
            Some("PUBLIC"),
            Some("Morning Edition · Wisconsin Public Radio"),
            true,
        );
        let mut t = 0.0f64;
        // Warm up wake breath to full awake
        step_settled(&mut engine, 90, &mut t);

        run_core_v13_scenes(&mut h, &mut engine, &mut t)?;
        run_live_standby_scenes(&mut h)?;
        run_maps_scenes(&mut h)?;
        run_oem_settings_scenes(&mut h)?;
        run_cold_boot_scenes(&mut h)?;
        run_lifecycle_scenes(&mut h)?;
        run_spatial_horizon_scenes(&mut h)?;
        run_drive7_polish_scenes(&mut h)?;
        run_drive8_transition_scenes(&mut h)?;

        let day_maps_rgba = make_day_maps_rgba();
        run_volume_hud_scenes(&mut h, &day_maps_rgba)?;
        run_phones_inline_scenes(&mut h)?;
        run_cruising_volume_scenes(&mut h, &day_maps_rgba)?;
        run_b3_overlay_scenes(&mut h, &day_maps_rgba)?;
        run_boot_veil_scenes(&mut h, &day_maps_rgba)?;
        run_vehicle_parity_suite(&mut h, true)?;

        // Benchmark 120 frames of Home + Kawase + Ribbons + MSDF for frame-time report
        let b0 = Instant::now();
        for _ in 0..120 {
            t += 1.0 / 60.0;
            engine.step(1.0 / 60.0, t);
            h.render(&engine);
        }
        unsafe { (h.renderer.gl().finish)() };
        let avg_ms = (b0.elapsed().as_secs_f64() * 1000.0) / 120.0;
        println!(
            "120-frame average (macOS real GPU): {avg_ms:.3} ms/frame ({:.1} FPS equiv)",
            1000.0 / avg_ms.max(0.001)
        );
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), String> {
    macos_entry::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!(
        "kodo_preview currently uses macOS CGL offscreen host; use DRM/GBM/EGL on Linux ARMv7."
    );
}

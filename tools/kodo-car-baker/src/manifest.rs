// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict `manifest.toml` parser for Greenlight `.glcar` vehicle packs using `serde` + `toml`.

use serde::Deserialize;

/// Optional explicit lamp bloom anchor overrides from `[lamp_bloom_anchors]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestLampAnchors {
    pub front_l: Option<[f32; 3]>,
    pub front_r: Option<[f32; 3]>,
    pub rear_l: Option<[f32; 3]>,
    pub rear_r: Option<[f32; 3]>,
    pub fog_l: Option<[f32; 3]>,
    pub fog_r: Option<[f32; 3]>,
    pub chmsl: Option<[f32; 3]>,
}

const fn default_scale_fit() -> f32 {
    1.0
}

const fn default_extract_creases() -> bool {
    true
}

const fn default_crease_angle_deg() -> f32 {
    32.0
}

const fn default_feature_line_width_m() -> f32 {
    0.0180
}

/// Vehicle pack metadata parsed from `manifest.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleManifest {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default = "default_scale_fit")]
    pub scale_fit: f32,
    pub wheel_centers: Option<[[f32; 3]; 4]>,
    pub engine_bay_anchor: Option<[f32; 3]>,
    #[serde(default)]
    pub lamp_bloom_anchors: ManifestLampAnchors,
    #[serde(default)]
    pub ieloop_overlay_fit: [f32; 2],
    #[serde(default = "default_extract_creases")]
    pub extract_creases: bool,
    #[serde(default = "default_crease_angle_deg")]
    pub crease_angle_deg: f32,
    #[serde(default = "default_feature_line_width_m")]
    pub feature_line_width_m: f32,
}

impl Default for VehicleManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            scale_fit: default_scale_fit(),
            wheel_centers: None,
            engine_bay_anchor: None,
            lamp_bloom_anchors: ManifestLampAnchors::default(),
            ieloop_overlay_fit: [0.0, 0.0],
            extract_creases: default_extract_creases(),
            crease_angle_deg: default_crease_angle_deg(),
            feature_line_width_m: default_feature_line_width_m(),
        }
    }
}

pub fn parse_manifest(src: &str) -> Result<VehicleManifest, String> {
    let m: VehicleManifest =
        toml::from_str(src).map_err(|e| format!("invalid manifest.toml: {e}"))?;
    validate_manifest(&m)?;
    Ok(m)
}

fn check_finite_vec(v: &[f32], field: &str) -> Result<(), String> {
    if v.iter().all(|f| f.is_finite()) {
        Ok(())
    } else {
        Err(format!("manifest '{field}' contains non-finite float"))
    }
}

fn validate_manifest(m: &VehicleManifest) -> Result<(), String> {
    if m.id.is_empty() || m.id.len() > 32 {
        return Err("manifest 'id' must be 1..=32 bytes".to_owned());
    }
    if !m
        .id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err("manifest 'id' must contain only [a-z0-9_-]".to_owned());
    }
    if m.display_name.is_empty()
        || m.display_name.len() > 64
        || m.display_name.chars().any(char::is_control)
    {
        return Err(
            "manifest 'display_name' must be 1..=64 bytes with no control characters".to_owned(),
        );
    }
    if !(0.05..=10.0).contains(&m.scale_fit) || !m.scale_fit.is_finite() {
        return Err("manifest 'scale_fit' must be finite and within 0.05..=10.0".to_owned());
    }
    if !(5.0..=175.0).contains(&m.crease_angle_deg) || !m.crease_angle_deg.is_finite() {
        return Err("manifest 'crease_angle_deg' must be within 5.0..=175.0".to_owned());
    }
    if !(0.001..=0.05).contains(&m.feature_line_width_m) || !m.feature_line_width_m.is_finite() {
        return Err("manifest 'feature_line_width_m' must be within 0.001..=0.05".to_owned());
    }
    check_finite_vec(&m.ieloop_overlay_fit, "ieloop_overlay_fit")?;
    if let Some(wheels) = &m.wheel_centers {
        for w in wheels {
            check_finite_vec(w, "wheel_centers")?;
        }
    }
    if let Some(bay) = &m.engine_bay_anchor {
        check_finite_vec(bay, "engine_bay_anchor")?;
    }
    for (name, anchor) in [
        ("front_l", m.lamp_bloom_anchors.front_l),
        ("front_r", m.lamp_bloom_anchors.front_r),
        ("rear_l", m.lamp_bloom_anchors.rear_l),
        ("rear_r", m.lamp_bloom_anchors.rear_r),
        ("fog_l", m.lamp_bloom_anchors.fog_l),
        ("fog_r", m.lamp_bloom_anchors.fog_r),
        ("chmsl", m.lamp_bloom_anchors.chmsl),
    ] {
        if let Some(v) = anchor {
            check_finite_vec(&v, name)?;
        }
    }
    Ok(())
}

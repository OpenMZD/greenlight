// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal, strict `manifest.toml` parser for Greenlight `.glcar` vehicle packs.

/// Optional explicit lamp bloom anchor overrides from `[lamp_bloom_anchors]`.
#[derive(Debug, Clone, Default)]
pub struct ManifestLampAnchors {
    pub front_l: Option<[f32; 3]>,
    pub front_r: Option<[f32; 3]>,
    pub rear_l: Option<[f32; 3]>,
    pub rear_r: Option<[f32; 3]>,
    pub fog_l: Option<[f32; 3]>,
    pub fog_r: Option<[f32; 3]>,
    pub chmsl: Option<[f32; 3]>,
}

/// Vehicle pack metadata parsed from `manifest.toml`.
#[derive(Debug, Clone)]
pub struct VehicleManifest {
    pub id: String,
    pub display_name: String,
    pub scale_fit: f32,
    pub wheel_centers: Option<[[f32; 3]; 4]>,
    pub engine_bay_anchor: Option<[f32; 3]>,
    pub lamp_bloom_anchors: ManifestLampAnchors,
    pub ieloop_overlay_fit: [f32; 2],
    pub extract_creases: bool,
    pub crease_angle_deg: f32,
    pub feature_line_width_m: f32,
}

impl Default for VehicleManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            scale_fit: 1.0,
            wheel_centers: None,
            engine_bay_anchor: None,
            lamp_bloom_anchors: ManifestLampAnchors::default(),
            ieloop_overlay_fit: [0.0, 0.0],
            extract_creases: true,
            crease_angle_deg: 32.0,
            feature_line_width_m: 0.0180,
        }
    }
}

pub fn parse_manifest(src: &str) -> Result<VehicleManifest, String> {
    let mut m = VehicleManifest::default();
    let mut section = String::new();
    let logical_lines = join_multiline_arrays(src)?;

    for (line_no, raw_line) in logical_lines {
        let line = strip_comment(&raw_line).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            continue;
        }
        let Some((k_raw, v_raw)) = line.split_once('=') else {
            return Err(format!("manifest line {line_no}: expected key = value"));
        };
        let key = k_raw.trim();
        let val = v_raw.trim();
        apply_kv(&mut m, &section, key, val, line_no)?;
    }

    validate_manifest(&m)?;
    Ok(m)
}

fn join_multiline_arrays(src: &str) -> Result<Vec<(usize, String)>, String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut start_line = 0usize;
    let mut bracket_depth: i32 = 0;

    for (idx, line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let clean = strip_comment(line);
        if bracket_depth == 0 {
            start_line = line_no;
            buf.clear();
        } else {
            buf.push(' ');
        }
        buf.push_str(clean.trim());
        bracket_depth += bracket_delta(clean);
        if bracket_depth < 0 {
            return Err(format!("manifest line {line_no}: unmatched ']'"));
        }
        if bracket_depth == 0 {
            out.push((start_line, buf.clone()));
        }
    }
    if bracket_depth != 0 {
        return Err(format!(
            "manifest line {start_line}: unterminated '[' array"
        ));
    }
    Ok(out)
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else if ch == '"' {
            in_quote = true;
        } else if ch == '#' {
            return &line[..i];
        }
    }
    line
}

fn bracket_delta(s: &str) -> i32 {
    let mut in_quote = false;
    let mut escaped = false;
    let mut delta = 0i32;
    for ch in s.chars() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else {
            match ch {
                '"' => in_quote = true,
                '[' => delta += 1,
                ']' => delta -= 1,
                _ => {}
            }
        }
    }
    delta
}

fn apply_kv(
    m: &mut VehicleManifest,
    section: &str,
    key: &str,
    val: &str,
    line_no: usize,
) -> Result<(), String> {
    match (section, key) {
        ("", "id") => m.id = parse_quoted_string(val, line_no)?,
        ("", "display_name") => m.display_name = parse_quoted_string(val, line_no)?,
        ("", "scale_fit") => m.scale_fit = parse_f32(val, line_no)?,
        ("", "wheel_centers") => m.wheel_centers = Some(parse_vec3_array4(val, line_no)?),
        ("", "engine_bay_anchor") => m.engine_bay_anchor = Some(parse_vec3(val, line_no)?),
        ("", "ieloop_overlay_fit") => m.ieloop_overlay_fit = parse_vec2(val, line_no)?,
        ("", "extract_creases") => m.extract_creases = parse_bool(val, line_no)?,
        ("", "crease_angle_deg") => m.crease_angle_deg = parse_f32(val, line_no)?,
        ("", "feature_line_width_m") => m.feature_line_width_m = parse_f32(val, line_no)?,
        ("lamp_bloom_anchors", "front_l") => {
            m.lamp_bloom_anchors.front_l = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "front_r") => {
            m.lamp_bloom_anchors.front_r = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "rear_l") => {
            m.lamp_bloom_anchors.rear_l = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "rear_r") => {
            m.lamp_bloom_anchors.rear_r = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "fog_l") => {
            m.lamp_bloom_anchors.fog_l = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "fog_r") => {
            m.lamp_bloom_anchors.fog_r = Some(parse_vec3(val, line_no)?);
        }
        ("lamp_bloom_anchors", "chmsl") => {
            m.lamp_bloom_anchors.chmsl = Some(parse_vec3(val, line_no)?);
        }
        _ => {
            return Err(format!(
                "manifest line {line_no}: unknown key '{key}' in section '[{section}]'"
            ));
        }
    }
    Ok(())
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
    Ok(())
}

fn parse_quoted_string(val: &str, line_no: usize) -> Result<String, String> {
    if val.len() < 2 || !val.starts_with('"') || !val.ends_with('"') {
        return Err(format!("manifest line {line_no}: expected quoted string"));
    }
    let inner = &val[1..val.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                _ => {
                    return Err(format!(
                        "manifest line {line_no}: unsupported string escape"
                    ));
                }
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

fn parse_bool(val: &str, line_no: usize) -> Result<bool, String> {
    match val {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("manifest line {line_no}: expected true or false")),
    }
}

fn parse_f32(val: &str, line_no: usize) -> Result<f32, String> {
    let n: f32 = val
        .trim()
        .parse()
        .map_err(|_| format!("manifest line {line_no}: invalid float '{val}'"))?;
    if !n.is_finite() {
        return Err(format!("manifest line {line_no}: non-finite float"));
    }
    Ok(n)
}

fn split_strict_csv(inner: &str, line_no: usize) -> Result<Vec<&str>, String> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let body = trimmed.strip_suffix(',').unwrap_or(trimmed);
    let mut parts = Vec::new();
    for raw in body.split(',') {
        let item = raw.trim();
        if item.is_empty() {
            return Err(format!("manifest line {line_no}: empty array element"));
        }
        parts.push(item);
    }
    Ok(parts)
}

fn parse_vec2(val: &str, line_no: usize) -> Result<[f32; 2], String> {
    let inner = strip_brackets(val, line_no)?;
    let parts = split_strict_csv(inner, line_no)?;
    if parts.len() != 2 {
        return Err(format!("manifest line {line_no}: expected [f32, f32]"));
    }
    Ok([parse_f32(parts[0], line_no)?, parse_f32(parts[1], line_no)?])
}

fn parse_vec3(val: &str, line_no: usize) -> Result<[f32; 3], String> {
    let inner = strip_brackets(val, line_no)?;
    let parts = split_strict_csv(inner, line_no)?;
    if parts.len() != 3 {
        return Err(format!("manifest line {line_no}: expected [f32, f32, f32]"));
    }
    Ok([
        parse_f32(parts[0], line_no)?,
        parse_f32(parts[1], line_no)?,
        parse_f32(parts[2], line_no)?,
    ])
}

fn parse_vec3_array4(val: &str, line_no: usize) -> Result<[[f32; 3]; 4], String> {
    let mut rest = strip_brackets(val, line_no)?.trim();
    let mut items = Vec::new();
    while !rest.is_empty() {
        if !rest.starts_with('[') {
            return Err(format!(
                "manifest line {line_no}: expected '[' in wheel_centers array"
            ));
        }
        let Some(end) = rest.find(']') else {
            return Err(format!(
                "manifest line {line_no}: unterminated nested '[' in wheel_centers"
            ));
        };
        items.push(parse_vec3(&rest[..=end], line_no)?);
        rest = rest[end + 1..].trim();
        if !rest.is_empty() {
            let Some(after_comma) = rest.strip_prefix(',') else {
                return Err(format!(
                    "manifest line {line_no}: expected ',' between wheel_centers entries"
                ));
            };
            rest = after_comma.trim();
        }
    }
    if items.len() != 4 {
        return Err(format!(
            "manifest line {line_no}: wheel_centers must contain exactly 4 [x, y, z] entries"
        ));
    }
    Ok([items[0], items[1], items[2], items[3]])
}

fn strip_brackets(val: &str, line_no: usize) -> Result<&str, String> {
    if !val.starts_with('[') || !val.ends_with(']') {
        return Err(format!("manifest line {line_no}: expected [...] array"));
    }
    Ok(&val[1..val.len() - 1])
}

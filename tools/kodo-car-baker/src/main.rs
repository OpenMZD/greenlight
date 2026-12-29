// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline glTF 2.0 (`.glb`) + `manifest.toml` baker for Greenlight Kodo `.glcar` vehicle packs.

mod creases;
mod glb_read;
mod glb_write;
mod glcar_write;
mod json;
mod manifest;
mod math;
mod mazda3_details;
mod mazda3_glass;
mod mazda3_mesh;
mod mazda3_wheels;
mod mesh_builder;

#[cfg(test)]
mod tests;

use creases::{append_auto_feature_lines, weld_mesh};
use glb_read::load_glb_bytes;
use glb_write::write_glb_bytes;
use glcar_write::{
    BakeSummary, GLCAR_HEADER_BYTES, GLCAR_MAGIC, GLCAR_VERSION, MATERIAL_NAMES, crc32_ieee,
    pack_glcar,
};
use manifest::parse_manifest;
use mazda3_details::build_default_mazda3;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

fn main() {
    if let Err(err) = run(env::args().skip(1).collect()) {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        return Err("missing subcommand".to_owned());
    };
    match cmd {
        "bake" => cmd_bake(&args[1..]),
        "emit-default-mazda3" => cmd_emit_default_mazda3(&args[1..]),
        "inspect" => cmd_inspect(&args[1..]),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => Err(format!("unknown subcommand '{other}' (run --help)")),
    }
}

fn print_usage() {
    eprintln!(
        "kodo-car-baker: offline glTF 2.0 (.glb) -> .glcar vehicle pack baker\n\
         \n\
         USAGE:\n\
           kodo-car-baker bake --glb <model.glb> --manifest <manifest.toml> --out <pack.glcar>\n\
           kodo-car-baker emit-default-mazda3 --out-dir <assets/vehicles/mazda3-bm-hatch> [--bake-out <pack.glcar>]\n\
           kodo-car-baker inspect <pack.glcar>"
    );
}

pub fn bake_glb_to_glcar(glb_bytes: &[u8], manifest_src: &str) -> Result<BakeSummary, String> {
    let manifest = parse_manifest(manifest_src)?;
    let mut loaded = load_glb_bytes(glb_bytes)?;
    let mut warnings = loaded.warnings;

    if manifest.extract_creases {
        let added = append_auto_feature_lines(
            &mut loaded.mesh,
            manifest.crease_angle_deg,
            manifest.feature_line_width_m,
            &mut warnings,
        );
        if added == 0 {
            warnings.push("extract_creases enabled but 0 feature-line edges matched".to_owned());
        }
    }

    let welded = weld_mesh(&loaded.mesh);
    let mut summary = pack_glcar(&welded, &manifest)?;
    warnings.extend(summary.warnings);
    summary.warnings = warnings;
    Ok(summary)
}

fn cmd_bake(args: &[String]) -> Result<(), String> {
    let glb_path = required_flag(args, "--glb")?;
    let manifest_path = required_flag(args, "--manifest")?;
    let out_path = required_flag(args, "--out")?;

    let glb_bytes =
        fs::read(&glb_path).map_err(|e| format!("failed reading '{}': {e}", glb_path.display()))?;
    let manifest_src = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed reading '{}': {e}", manifest_path.display()))?;

    let summary = bake_glb_to_glcar(&glb_bytes, &manifest_src)?;
    write_parent_and_file(&out_path, &summary.bytes)?;

    for w in &summary.warnings {
        eprintln!("warning: {w}");
    }
    println!(
        "baked '{}' ({} bytes, {} verts, {} tris, lamp_mask=0x{:02x})",
        out_path.display(),
        summary.bytes.len(),
        summary.vertex_count,
        summary.tri_count,
        summary.lamp_bloom_valid_mask
    );
    Ok(())
}

fn cmd_emit_default_mazda3(args: &[String]) -> Result<(), String> {
    let out_dir = required_flag(args, "--out-dir")?;
    let bake_out = optional_flag(args, "--bake-out")?;

    let generated = build_default_mazda3();
    let glb_bytes = write_glb_bytes(&generated.mesh)?;
    let glb_path = out_dir.join("model.glb");
    let manifest_path = out_dir.join("manifest.toml");
    write_parent_and_file(&glb_path, &glb_bytes)?;
    write_parent_and_file(&manifest_path, generated.manifest_toml.as_bytes())?;
    println!(
        "emitted '{}' ({} bytes) and '{}'",
        glb_path.display(),
        glb_bytes.len(),
        manifest_path.display()
    );

    if let Some(out_glcar) = bake_out {
        let summary = bake_glb_to_glcar(&glb_bytes, &generated.manifest_toml)?;
        write_parent_and_file(&out_glcar, &summary.bytes)?;
        for w in &summary.warnings {
            eprintln!("warning: {w}");
        }
        println!(
            "baked '{}' ({} bytes, {} verts, {} tris, lamp_mask=0x{:02x})",
            out_glcar.display(),
            summary.bytes.len(),
            summary.vertex_count,
            summary.tri_count,
            summary.lamp_bloom_valid_mask
        );
    }
    Ok(())
}

fn cmd_inspect(args: &[String]) -> Result<(), String> {
    let Some(path_str) = args.first() else {
        return Err("inspect requires <pack.glcar>".to_owned());
    };
    let bytes = fs::read(path_str).map_err(|e| format!("failed reading '{path_str}': {e}"))?;
    if bytes.len() < GLCAR_HEADER_BYTES {
        return Err("file smaller than 304-byte GLCAR1 header".to_owned());
    }
    if bytes[0..8] != GLCAR_MAGIC {
        return Err("invalid GLCAR1 magic".to_owned());
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != GLCAR_VERSION {
        return Err(format!("unsupported version {version}"));
    }
    let stored_crc = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let calc_crc = crc32_ieee(&bytes[16..]);
    if stored_crc != calc_crc {
        return Err(format!(
            "CRC32 mismatch: header 0x{stored_crc:08x} != computed 0x{calc_crc:08x}"
        ));
    }
    let id = read_cstr(&bytes[16..48])?;
    let name = read_cstr(&bytes[48..112])?;
    let scale = f32::from_le_bytes([bytes[112], bytes[113], bytes[114], bytes[115]]);
    let bmin = read_vec3_le(&bytes[116..128]);
    let bmax = read_vec3_le(&bytes[128..140]);
    let engine = read_vec3_le(&bytes[188..200]);
    let lamp_mask = u32::from_le_bytes([bytes[284], bytes[285], bytes[286], bytes[287]]);
    let v_count = u32::from_le_bytes([bytes[296], bytes[297], bytes[298], bytes[299]]) as usize;
    let i_count = u32::from_le_bytes([bytes[300], bytes[301], bytes[302], bytes[303]]) as usize;
    let expected_len = GLCAR_HEADER_BYTES + v_count * 16 + i_count * 2;
    if bytes.len() != expected_len {
        return Err(format!(
            "size mismatch: file {} bytes != expected {expected_len}",
            bytes.len()
        ));
    }

    let mut mat_counts = [0usize; 13];
    let mut wheel_counts = [0usize; 5];
    for vi in 0..v_count {
        let base = GLCAR_HEADER_BYTES + vi * 16;
        let m = usize::from(bytes[base + 12]);
        let w = usize::from(bytes[base + 13]);
        if m < mat_counts.len() {
            mat_counts[m] += 1;
        }
        if w < wheel_counts.len() {
            wheel_counts[w] += 1;
        }
    }

    println!("id:           {id}");
    println!("display_name: {name}");
    println!(
        "bytes:        {} ({:.1} KiB)",
        bytes.len(),
        bytes.len() as f64 / 1024.0
    );
    println!("crc32:        0x{stored_crc:08x} (OK)");
    println!("scale_fit:    {scale:.3}");
    println!(
        "bbox_min:     [{:.4}, {:.4}, {:.4}]",
        bmin[0], bmin[1], bmin[2]
    );
    println!(
        "bbox_max:     [{:.4}, {:.4}, {:.4}]",
        bmax[0], bmax[1], bmax[2]
    );
    println!(
        "engine_bay:   [{:.4}, {:.4}, {:.4}]",
        engine[0], engine[1], engine[2]
    );
    println!("vertices:     {v_count}");
    println!("triangles:    {}", i_count / 3);
    println!("lamp_mask:    0x{lamp_mask:02x}");
    println!(
        "wheels:       body={} fl={} fr={} rl={} rr={}",
        wheel_counts[0], wheel_counts[1], wheel_counts[2], wheel_counts[3], wheel_counts[4]
    );
    println!("materials:");
    for (idx, (&cnt, &label)) in mat_counts.iter().zip(MATERIAL_NAMES.iter()).enumerate() {
        println!("  [{idx:2}] {label:<18} {cnt} verts");
    }
    Ok(())
}

fn read_vec3_le(slice: &[u8]) -> [f32; 3] {
    [
        f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
        f32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]),
        f32::from_le_bytes([slice[8], slice[9], slice[10], slice[11]]),
    ]
}

fn read_cstr(slice: &[u8]) -> Result<&str, String> {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..end]).map_err(|_| "invalid UTF-8 in header string".to_owned())
}

fn required_flag(args: &[String], flag: &str) -> Result<PathBuf, String> {
    optional_flag(args, flag)?.ok_or_else(|| format!("missing required flag {flag}"))
}

fn optional_flag(args: &[String], flag: &str) -> Result<Option<PathBuf>, String> {
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == flag {
            let val = args
                .get(i + 1)
                .ok_or_else(|| format!("flag {flag} requires a value"))?;
            return Ok(Some(PathBuf::from(val)));
        }
        i += 1;
    }
    Ok(None)
}

fn write_parent_and_file(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating dir '{}': {e}", parent.display()))?;
    }
    fs::write(path, data).map_err(|e| format!("failed writing '{}': {e}", path.display()))
}

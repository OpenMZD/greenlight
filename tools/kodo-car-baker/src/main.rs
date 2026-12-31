// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline glTF 2.0 (`.glb`) + `manifest.toml` baker for Greenlight Kodo `.glcar` vehicle packs.

mod creases;
mod glb_read;
mod glb_write;
mod glcar_inspect;
mod glcar_write;
mod manifest;
mod math;
mod mazda3_details;
mod mazda3_glass;
mod mazda3_mesh;
mod mazda3_wheels;
mod mesh_builder;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_hardening;

use clap::{Parser, Subcommand};
use creases::{append_auto_feature_lines, weld_mesh};
use glb_read::load_glb_bytes;
use glb_write::write_glb_bytes;
use glcar_inspect::validate_and_inspect_glcar;
use glcar_write::{BakeSummary, MATERIAL_NAMES, pack_glcar};
use manifest::parse_manifest;
use mazda3_details::build_default_mazda3;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

#[derive(Parser)]
#[command(
    name = "kodo-car-baker",
    about = "Offline glTF 2.0 (.glb) -> .glcar vehicle pack baker"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Bake a glTF 2.0 .glb and manifest.toml into a .glcar pack.
    Bake {
        #[arg(long)]
        glb: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Emit the clean-room Mazda3 BM hatchback .glb + manifest.toml (and optional .glcar).
    EmitDefaultMazda3 {
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long)]
        bake_out: Option<PathBuf>,
    },
    /// Validate and inspect an existing .glcar vehicle pack.
    Inspect { path: PathBuf },
}

fn main() {
    let cli = Cli::parse();
    let res = match cli.command {
        Cmd::Bake { glb, manifest, out } => cmd_bake(&glb, &manifest, &out),
        Cmd::EmitDefaultMazda3 { out_dir, bake_out } => {
            cmd_emit_default_mazda3(&out_dir, bake_out.as_deref())
        }
        Cmd::Inspect { path } => cmd_inspect(&path),
    };
    if let Err(err) = res {
        eprintln!("error: {err}");
        process::exit(1);
    }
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

fn cmd_bake(glb_path: &Path, manifest_path: &Path, out_path: &Path) -> Result<(), String> {
    let glb_bytes =
        fs::read(glb_path).map_err(|e| format!("failed reading '{}': {e}", glb_path.display()))?;
    let manifest_src = fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed reading '{}': {e}", manifest_path.display()))?;

    let summary = bake_glb_to_glcar(&glb_bytes, &manifest_src)?;
    write_parent_and_file(out_path, &summary.bytes)?;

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

fn cmd_emit_default_mazda3(out_dir: &Path, bake_out: Option<&Path>) -> Result<(), String> {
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
        write_parent_and_file(out_glcar, &summary.bytes)?;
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

fn cmd_inspect(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
    let info = validate_and_inspect_glcar(&bytes)?;

    println!("id:           {}", info.id);
    println!("display_name: {}", info.display_name);
    println!(
        "bytes:        {} ({:.1} KiB)",
        info.byte_len,
        info.byte_len as f64 / 1024.0
    );
    println!("crc32:        0x{:08x} (OK)", info.crc32);
    println!("scale_fit:    {:.3}", info.scale_fit);
    println!(
        "bbox_min:     [{:.4}, {:.4}, {:.4}]",
        info.bbox_min[0], info.bbox_min[1], info.bbox_min[2]
    );
    println!(
        "bbox_max:     [{:.4}, {:.4}, {:.4}]",
        info.bbox_max[0], info.bbox_max[1], info.bbox_max[2]
    );
    println!(
        "engine_bay:   [{:.4}, {:.4}, {:.4}]",
        info.engine_bay_anchor[0], info.engine_bay_anchor[1], info.engine_bay_anchor[2]
    );
    println!("vertices:     {}", info.vertex_count);
    println!("triangles:    {}", info.index_count / 3);
    println!("lamp_mask:    0x{:02x}", info.lamp_bloom_valid_mask);
    println!(
        "wheels:       body={} fl={} fr={} rl={} rr={}",
        info.wheel_counts[0],
        info.wheel_counts[1],
        info.wheel_counts[2],
        info.wheel_counts[3],
        info.wheel_counts[4]
    );
    println!("materials:");
    for (idx, (&cnt, &label)) in info
        .mat_counts
        .iter()
        .zip(MATERIAL_NAMES.iter())
        .enumerate()
    {
        println!("  [{idx:2}] {label:<18} {cnt} verts");
    }
    Ok(())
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

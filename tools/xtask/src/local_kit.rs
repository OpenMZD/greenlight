// SPDX-License-Identifier: GPL-3.0-or-later
//! `--local-mzd-kit` helpers: validate local `mzd-kit` checkout, compile local
//! `mzd-check`/`mzd-pack`/`mzd-bootstrap`, and patch `mzd-*` crates.io dependencies via
//! `--config patch.crates-io` without touching host files.

use crate::{DynResult, reject_macos_tmp, run_ok};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Workspace crates.io `mzd-*` dependencies patched via `--config patch.crates-io`.
pub(crate) const LOCAL_MZD_KIT_CRATES: &[(&str, &str)] = &[
    ("mzd-protocol", "sdk/crates/mzd-protocol"),
    ("mzd-dmabuf-egl", "sdk/crates/mzd-dmabuf-egl"),
    ("mzd-display", "sdk/crates/mzd-display"),
];

pub(crate) struct MzdTools {
    pub check_bin: PathBuf,
    pub pack_bin: PathBuf,
    pub bootstrap_bin: PathBuf,
    pub local_kit_version: Option<String>,
}

/// Canonicalize and validate a `--local-mzd-kit` host checkout before mounting into Docker.
pub(crate) fn canon_local_mzd_kit(path: &Path) -> DynResult<PathBuf> {
    let c = fs::canonicalize(path)
        .map_err(|e| format!("--local-mzd-kit path not found ({}): {e}", path.display()))?;
    reject_macos_tmp(&c, "--local-mzd-kit")?;
    if !c.is_dir() {
        return Err(format!("--local-mzd-kit is not a directory: {}", c.display()).into());
    }
    let mut required = vec![
        "Cargo.toml".to_owned(),
        "sdk/crates/mzd-check/Cargo.toml".to_owned(),
        "sdk/crates/mzd-pack/Cargo.toml".to_owned(),
        "boot/crates/mzd-bootstrap/Cargo.toml".to_owned(),
    ];
    for (_, rel) in LOCAL_MZD_KIT_CRATES {
        required.push(format!("{rel}/Cargo.toml"));
    }
    for rel in &required {
        if !c.join(rel).is_file() {
            return Err(format!(
                "--local-mzd-kit checkout missing required manifest {rel} (in {})",
                c.display()
            )
            .into());
        }
    }
    Ok(c)
}

/// Build Cargo `--config patch.crates-io.<crate>.path="..."` arguments for a local `mzd-kit` checkout.
pub(crate) fn cargo_patch_args(local_mzd_kit: Option<&Path>) -> Vec<String> {
    let Some(root) = local_mzd_kit else {
        return Vec::new();
    };
    let mut args = Vec::with_capacity(LOCAL_MZD_KIT_CRATES.len() * 2);
    for (crate_name, rel_path) in LOCAL_MZD_KIT_CRATES {
        let full = root.join(rel_path);
        let quoted = toml::Value::String(full.to_string_lossy().into_owned()).to_string();
        args.push("--config".to_owned());
        args.push(format!("patch.crates-io.{crate_name}.path={quoted}"));
    }
    args
}

/// Build `cargo update` arguments targeting the local `mzd-*` path patches.
pub(crate) fn cargo_update_args(kit_dir: &Path, offline: bool) -> Vec<String> {
    let mut args = vec!["update".to_owned()];
    if offline {
        args.push("--offline".to_owned());
    }
    args.extend(cargo_patch_args(Some(kit_dir)));
    for (crate_name, _) in LOCAL_MZD_KIT_CRATES {
        args.push("-p".to_owned());
        args.push((*crate_name).to_owned());
    }
    args
}

/// Rewrite `[workspace.dependencies]` versions for all `LOCAL_MZD_KIT_CRATES` in an ephemeral `Cargo.toml`.
pub(crate) fn rewrite_ephemeral_mzd_versions(cargo_toml: &str, ver: &str) -> DynResult<String> {
    let mut doc: toml::Table = toml::from_str(cargo_toml)?;
    let deps = doc
        .get_mut("workspace")
        .and_then(toml::Value::as_table_mut)
        .and_then(|w| w.get_mut("dependencies"))
        .and_then(toml::Value::as_table_mut)
        .ok_or("Cargo.toml missing [workspace.dependencies]")?;
    for (crate_name, _) in LOCAL_MZD_KIT_CRATES {
        let entry = deps
            .get_mut(*crate_name)
            .ok_or_else(|| format!("Cargo.toml missing [workspace.dependencies].{crate_name}"))?;
        match entry {
            toml::Value::String(s) => *s = ver.to_owned(),
            toml::Value::Table(t) if t.contains_key("version") => {
                t.insert("version".to_owned(), toml::Value::String(ver.to_owned()));
            }
            _ => {
                return Err(format!(
                    "Cargo.toml [workspace.dependencies].{crate_name} has no version field"
                )
                .into());
            }
        }
    }
    Ok(toml::to_string(&doc)?)
}

/// Verify that an ephemeral Cargo.lock resolved every local `mzd-*` crate via path patch (zero registry fallback).
pub(crate) fn verify_lockfile_uses_local_mzd_kit(lock_content: &str) -> DynResult<()> {
    let doc: toml::Table = toml::from_str(lock_content)?;
    let pkgs = doc
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or("Cargo.lock missing [[package]] entries")?;
    for (crate_name, _) in LOCAL_MZD_KIT_CRATES {
        let matches: Vec<&toml::Table> = pkgs
            .iter()
            .filter_map(toml::Value::as_table)
            .filter(|p| p.get("name").and_then(toml::Value::as_str) == Some(*crate_name))
            .collect();
        if matches.is_empty() {
            return Err(format!("ephemeral Cargo.lock missing '{crate_name}'").into());
        }
        if matches.iter().any(|p| p.contains_key("source")) {
            return Err(format!(
                "local --local-mzd-kit patch for '{crate_name}' was not applied (still resolved from registry)"
            )
            .into());
        }
    }
    Ok(())
}

/// Build `mzd-check` (plus `mzd-pack` and `mzd-bootstrap` when `!elf_only`) from `/mzd-kit`,
/// or use preinstalled tools from `/opt/mzd-tools/bin`.
pub(crate) fn resolve_mzd_tools(
    local_mzd_kit: Option<&Path>,
    elf_only: bool,
) -> DynResult<MzdTools> {
    let Some(kit_dir) = local_mzd_kit else {
        return Ok(MzdTools {
            check_bin: PathBuf::from("mzd-check"),
            pack_bin: PathBuf::from("mzd-pack"),
            bootstrap_bin: PathBuf::from("mzd-bootstrap"),
            local_kit_version: None,
        });
    };
    let manifest = kit_dir.join("Cargo.toml");
    let table: toml::Table = toml::from_str(&fs::read_to_string(&manifest)?)?;
    let kit_ver = table
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or("missing [workspace.package].version in --local-mzd-kit Cargo.toml")?
        .to_owned();

    let tools_tgt = Path::new("/cache/target/mzd-kit-tools");
    let mk_cmd = |offline: bool| {
        let mut cmd = Command::new("cargo");
        cmd.args(["build", "--locked", "--release"]);
        if offline {
            cmd.arg("--offline");
        }
        cmd.arg("--manifest-path")
            .arg(&manifest)
            .arg("--target-dir")
            .arg(tools_tgt)
            .args(["-p", "mzd-check"]);
        if !elf_only {
            cmd.args(["-p", "mzd-pack", "-p", "mzd-bootstrap"]);
        }
        cmd
    };
    println!(
        "=== Building local mzd-kit tools ({kit_ver}) from {} ===",
        kit_dir.display()
    );
    if !mk_cmd(true).status()?.success() {
        eprintln!("note: offline local mzd-kit tool build failed; retrying online");
        run_ok(&mut mk_cmd(false), "cargo build local mzd-kit tools")?;
    }
    Ok(MzdTools {
        check_bin: tools_tgt.join("release/mzd-check"),
        pack_bin: tools_tgt.join("release/mzd-pack"),
        bootstrap_bin: tools_tgt.join("release/mzd-bootstrap"),
        local_kit_version: Some(kit_ver),
    })
}

/// Stage writable `/tmp/local-mzd-kit-src` when `--local-mzd-kit` is set so `/src` stays read-only,
/// run offline-first `cargo update` with `--config patch.crates-io`, and fail closed on registry fallback.
pub(crate) fn prepare_build_src(
    src: &Path,
    local_mzd_kit: Option<&Path>,
    local_kit_ver: Option<&str>,
    copy_fn: fn(&Path, &Path) -> DynResult<()>,
) -> DynResult<PathBuf> {
    let Some(kit_dir) = local_mzd_kit else {
        return Ok(src.to_path_buf());
    };
    let dst = PathBuf::from("/tmp/local-mzd-kit-src");
    let _ = fs::remove_dir_all(&dst);
    copy_fn(src, &dst)?;

    if let Some(ver) = local_kit_ver {
        let cargo_toml = dst.join("Cargo.toml");
        let updated = rewrite_ephemeral_mzd_versions(&fs::read_to_string(&cargo_toml)?, ver)?;
        fs::write(&cargo_toml, updated)?;
    }

    let offline_ok = Command::new("cargo")
        .current_dir(&dst)
        .args(cargo_update_args(kit_dir, true))
        .status()?
        .success();
    if !offline_ok {
        eprintln!("note: offline cargo update failed; retrying online");
        run_ok(
            Command::new("cargo")
                .current_dir(&dst)
                .args(cargo_update_args(kit_dir, false)),
            "cargo update local mzd-kit patches",
        )?;
    }
    verify_lockfile_uses_local_mzd_kit(&fs::read_to_string(dst.join("Cargo.lock"))?)?;
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_patch_and_update_args_cover_all_sdk_crates_and_offline_mode() {
        assert!(cargo_patch_args(None).is_empty());
        let kit = Path::new("/mzd-kit");
        assert_eq!(
            cargo_patch_args(Some(kit)),
            vec![
                "--config",
                "patch.crates-io.mzd-protocol.path=\"/mzd-kit/sdk/crates/mzd-protocol\"",
                "--config",
                "patch.crates-io.mzd-dmabuf-egl.path=\"/mzd-kit/sdk/crates/mzd-dmabuf-egl\"",
                "--config",
                "patch.crates-io.mzd-display.path=\"/mzd-kit/sdk/crates/mzd-display\"",
            ]
        );
        let offline = cargo_update_args(kit, true);
        assert_eq!(&offline[..2], ["update", "--offline"]);
        assert!(offline.ends_with(&[
            "-p".to_owned(),
            "mzd-protocol".to_owned(),
            "-p".to_owned(),
            "mzd-dmabuf-egl".to_owned(),
            "-p".to_owned(),
            "mzd-display".to_owned(),
        ]));
        let online = cargo_update_args(kit, false);
        assert_eq!(online[0], "update");
        assert!(!online.iter().any(|a| a == "--offline"));
    }

    #[test]
    fn rewrite_ephemeral_mzd_versions_and_lockfile_verification_fail_closed() {
        let manifest = "\
[workspace.dependencies]
mzd-protocol = \"0.4.8\"
mzd-dmabuf-egl = \"0.4.8\"
mzd-display = { version = \"0.4.8\", default-features = false }
serde = \"1\"
";
        let out = rewrite_ephemeral_mzd_versions(manifest, "0.4.9").expect("rewrite");
        let parsed: toml::Table = toml::from_str(&out).expect("parse rewritten");
        let deps = parsed["workspace"]["dependencies"]
            .as_table()
            .expect("deps");
        assert_eq!(deps["mzd-protocol"].as_str(), Some("0.4.9"));
        assert_eq!(deps["mzd-dmabuf-egl"].as_str(), Some("0.4.9"));
        assert_eq!(deps["mzd-display"]["version"].as_str(), Some("0.4.9"));
        assert_eq!(deps["serde"].as_str(), Some("1"));

        let incomplete = "[workspace.dependencies]\nmzd-protocol = \"0.4.8\"\n";
        assert!(rewrite_ephemeral_mzd_versions(incomplete, "0.4.9").is_err());

        let patched_lock = "\
[[package]]
name = \"mzd-protocol\"
version = \"0.4.9\"
[[package]]
name = \"mzd-dmabuf-egl\"
version = \"0.4.9\"
[[package]]
name = \"mzd-display\"
version = \"0.4.9\"
";
        assert!(verify_lockfile_uses_local_mzd_kit(patched_lock).is_ok());

        let reg_lock = "\
[[package]]
name = \"mzd-protocol\"
version = \"0.4.8\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
[[package]]
name = \"mzd-dmabuf-egl\"
version = \"0.4.9\"
[[package]]
name = \"mzd-display\"
version = \"0.4.9\"
";
        assert!(verify_lockfile_uses_local_mzd_kit(reg_lock).is_err());
    }
}

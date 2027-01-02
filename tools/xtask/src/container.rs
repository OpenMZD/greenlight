// SPDX-License-Identifier: GPL-3.0-or-later
//! In-container ARMv7 cross-build, `mzd-check` 4/4, single-file `.mzd` packing (`mzd-pack`),
//! universal FAT32 `-usb.zip` staging (`mzd-bootstrap stage-usb`), and `--repro` runner.

use crate::local_kit::{MzdTools, cargo_patch_args, prepare_build_src, resolve_mzd_tools};
use crate::{
    BuildUsbArgs, DEFAULT_MAX_BINARY_BYTES, DynResult, KitLayer, KitLock, SHA256SUMS_FILE,
    find_cprxd_layer, load_lock, run_capture, run_ok, sha256_bytes, sha256_file,
};
use std::env;
use std::fs::{self, Permissions};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tar::{Archive, EntryType};

const ARM_TARGET: &str = "armv7-unknown-linux-gnueabihf";
const CPRXD_SERVICE_MANIFEST_REL: &str = "etc/mzd/services.d/cprxd.toml";
const BOOTSTRAP_TAR_REL: &str = "bootstrap/mzd-bootstrap";
const MAX_BOOTSTRAP_BIN_BYTES: usize = 8 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: usize = 64 * 1024;

struct PassCtx<'a> {
    args: &'a BuildUsbArgs,
    ver: &'a str,
    max_bytes: u64,
    base: &'a Path,
    cprxd: &'a Path,
    lock: &'a Path,
    tools: &'a MzdTools,
    offline: bool,
}

pub fn run_in_container(args: &BuildUsbArgs) -> DynResult<()> {
    let src = Path::new("/src");
    let out = Path::new("/out");
    let ver = args.version.as_deref().ok_or("missing --version")?;
    let max_bytes = env::var("MAX_BINARY_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_MAX_BINARY_BYTES);

    let local_mzd_kit = args.local.local_mzd_kit.as_deref();
    let tools = resolve_mzd_tools(local_mzd_kit, args.mode.elf_only)?;
    let build_src = prepare_build_src(
        src,
        local_mzd_kit,
        tools.local_kit_version.as_deref(),
        copy_tree,
    )?;

    if args.mode.elf_only {
        return run_elf_only(&build_src, out, args, ver, max_bytes, &tools);
    }

    let lock = load_lock(&src.join("mzd-kit.lock"))?;
    let cprxd = find_cprxd_layer(&lock)?;
    let (base, layer, lock_path) = resolve_inputs(src, &lock, cprxd, &tools)?;
    let mut ctx = PassCtx {
        args,
        ver,
        max_bytes,
        base: &base,
        cprxd: &layer,
        lock: &lock_path,
        tools: &tools,
        offline: args.mode.repro,
    };

    let final_dist = if args.mode.repro {
        run_ok(
            Command::new("cargo")
                .current_dir(src)
                .args(["fetch", "--locked"]),
            "cargo fetch --locked",
        )?;
        let (a_src, b_src) = (
            Path::new("/tmp/repro-a/greenlight"),
            Path::new("/tmp/repro-b/greenlight"),
        );
        let (d1, d2) = (Path::new("/tmp/repro-d1"), Path::new("/tmp/repro-d2"));
        for p in [
            a_src,
            b_src,
            Path::new("/tmp/repro-ta"),
            Path::new("/tmp/repro-tb"),
            d1,
            d2,
        ] {
            let _ = fs::remove_dir_all(p);
        }
        copy_tree(src, a_src)?;
        copy_tree(src, b_src)?;
        pack_pass(&ctx, a_src, Path::new("/tmp/repro-ta"), d1)?;
        pack_pass(&ctx, b_src, Path::new("/tmp/repro-tb"), d2)?;
        for name in repro_check_names(ver) {
            if fs::read(d1.join(&name))? != fs::read(d2.join(&name))? {
                return Err(format!("reproducibility mismatch on {name}").into());
            }
        }
        println!("REPRODUCIBILITY GATE: PASS (byte-for-byte identical)");
        d1.to_path_buf()
    } else {
        ctx.offline = false;
        let d = PathBuf::from("/tmp/warm-dist");
        pack_pass(&ctx, &build_src, Path::new("/cache/target"), &d)?;
        d
    };

    let names = release_artifact_names(ver);
    for name in &names {
        let dst = out.join(name);
        fs::copy(final_dist.join(name), &dst)?;
        set_mode(&dst, 0o644)?;
    }
    write_sums(out, &names, args)
}

fn run_elf_only(
    src: &Path,
    out: &Path,
    args: &BuildUsbArgs,
    ver: &str,
    max_bytes: u64,
    tools: &MzdTools,
) -> DynResult<()> {
    let tgt = Path::new("/cache/target");
    let local_mzd_kit = args.local.local_mzd_kit.as_deref();
    let mut clippy = Command::new("cargo");
    clippy
        .current_dir(src)
        .env("CARGO_TARGET_DIR", tgt)
        .env("CARGO_INCREMENTAL", "0")
        .env(
            "CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS",
            arm_rustflags(src, tgt, local_mzd_kit),
        )
        .arg("clippy");
    if local_mzd_kit.is_none() {
        clippy.arg("--locked");
    }
    clippy.args(cargo_patch_args(local_mzd_kit)).args([
        "--target",
        ARM_TARGET,
        "--workspace",
        "--exclude",
        "xtask",
        "--all-features",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]);
    run_ok(&mut clippy, "ARMv7 cargo clippy")?;
    build_arm_bin(src, tgt, ver, false, local_mzd_kit)?;
    let out_bin = out.join("greenlightd-armhf");
    fs::copy(tgt.join(ARM_TARGET).join("release/greenlightd"), &out_bin)?;
    set_mode(&out_bin, 0o755)?;
    let guest = src.join("mzd-guest.toml");
    check_arm_gates(
        src,
        &guest,
        &src.join("mzd-kit.lock"),
        &out_bin,
        max_bytes,
        tools,
        local_mzd_kit.is_some(),
    )?;
    write_sums(out, &["greenlightd-armhf".to_owned()], args)
}

fn pack_pass(ctx: &PassCtx<'_>, src: &Path, tgt: &Path, dist: &Path) -> DynResult<()> {
    let _ = fs::remove_dir_all(dist);
    fs::create_dir_all(dist)?;
    fs::create_dir_all(tgt)?;
    let local_mzd_kit = ctx.args.local.local_mzd_kit.as_deref();
    build_arm_bin(src, tgt, ctx.ver, ctx.offline, local_mzd_kit)?;

    let bin = dist.join("greenlightd-armhf");
    fs::copy(tgt.join(ARM_TARGET).join("release/greenlightd"), &bin)?;
    set_mode(&bin, 0o755)?;

    let guest = src.join("mzd-guest.toml");
    check_arm_gates(
        src,
        &guest,
        ctx.lock,
        &bin,
        ctx.max_bytes,
        ctx.tools,
        local_mzd_kit.is_some(),
    )?;

    verify_cprxd_service_manifest_staged(src)?;

    let [usb_zip_name, mzd_pkg_name] = release_artifact_names(ctx.ver);
    let mzd_path = dist.join(&mzd_pkg_name);
    let clean_ver = ctx.ver.strip_prefix('v').unwrap_or(ctx.ver);
    let mut pack_cmd = Command::new(&ctx.tools.pack_bin);
    pack_cmd
        .args(["pack", "--guest"])
        .arg(&guest)
        .arg("--lock")
        .arg(ctx.lock)
        .arg("--base")
        .arg(ctx.base)
        .arg("--layer")
        .arg(format!("cprxd={}", ctx.cprxd.display()))
        .arg("--binary")
        .arg(&bin)
        .args(["--version", clean_ver])
        .arg("--out")
        .arg(&mzd_path);
    let pack = run_capture(&mut pack_cmd, "mzd-pack pack")?;
    print!("{pack}");
    if local_mzd_kit.is_none() && pack.contains("MZD_COMPAT_WARN") {
        return Err("unexpected MZD_COMPAT_WARN from mzd-pack pack".into());
    }

    let mut verify = Command::new(&ctx.tools.pack_bin);
    verify
        .args(["verify", "--bundle"])
        .arg(&mzd_path)
        .args(["--require-initramfs-file", CPRXD_SERVICE_MANIFEST_REL]);
    if use_strict_consumer_verify(Path::new("/local-base/base.tar.zst").is_file()) {
        verify.arg("--strict-consumer");
    }
    run_ok(&mut verify, "mzd-pack verify")?;

    let bootstrap_arm_path = dist.join("mzd-bootstrap-armhf");
    resolve_bootstrap_arm_bin(
        ctx.base,
        local_mzd_kit,
        ctx.args.mode.ci,
        &bootstrap_arm_path,
    )?;

    let usb_zip_path = dist.join(&usb_zip_name);
    let mut stage_cmd = Command::new(&ctx.tools.bootstrap_bin);
    stage_cmd
        .args(["stage-usb", "--bin"])
        .arg(&bootstrap_arm_path)
        .arg("--bundle")
        .arg(&mzd_path)
        .arg("--out")
        .arg(&usb_zip_path);
    if ctx.args.pack.diag {
        stage_cmd.arg("--diag");
    }
    run_ok(&mut stage_cmd, "mzd-bootstrap stage-usb")?;
    let _ = fs::remove_file(&bootstrap_arm_path);
    Ok(())
}

fn resolve_inputs(
    src: &Path,
    lock: &KitLock,
    cprxd: &KitLayer,
    tools: &MzdTools,
) -> DynResult<(PathBuf, PathBuf, PathBuf)> {
    let local_base = Path::new("/local-base/base.tar.zst").is_file();
    let local_cprxd = Path::new("/local-cprxd-layer/cprxd.tar.zst").is_file();
    let base = if local_base {
        PathBuf::from("/local-base/base.tar.zst")
    } else {
        PathBuf::from("/bundle-cache").join(&lock.base_bundle)
    };
    let layer = if local_cprxd {
        PathBuf::from("/local-cprxd-layer/cprxd.tar.zst")
    } else {
        PathBuf::from("/bundle-cache").join(&cprxd.bundle)
    };
    let kit_ver = if local_base {
        tools
            .local_kit_version
            .as_deref()
            .unwrap_or(&lock.kit_version)
    } else {
        lock.kit_version.as_str()
    };
    let lock_path = if local_base || local_cprxd {
        let out_lock = PathBuf::from("/tmp/local-mzd-kit.lock");
        run_ok(
            Command::new(&tools.pack_bin)
                .args(["lock", "--base"])
                .arg(&base)
                .args(["--kit-version", kit_ver, "--profile", &lock.profile])
                .arg("--layer")
                .arg(format!("cprxd={}", layer.display()))
                .arg("--out")
                .arg(&out_lock),
            "mzd-pack lock",
        )?;
        out_lock
    } else {
        src.join("mzd-kit.lock")
    };
    Ok((base, layer, lock_path))
}

fn resolve_bootstrap_arm_bin(
    base_tar_zst: &Path,
    local_mzd_kit: Option<&Path>,
    ci: bool,
    out_path: &Path,
) -> DynResult<PathBuf> {
    if let Some(extracted) = extract_bootstrap_bin_from_base(base_tar_zst, out_path)? {
        return Ok(extracted);
    }
    if !ci
        && let Some(kit_dir) = local_mzd_kit
        && let Some(local_bin) = copy_local_bootstrap_bin(kit_dir, out_path)?
    {
        return Ok(local_bin);
    }
    Err(format!(
        "base bundle {} does not contain `{BOOTSTRAP_TAR_REL}` (requires mzd-kit >= 0.6.0 base tarball, or built `build/out/mzd-bootstrap` under --local-mzd-kit)",
        base_tar_zst.display()
    )
    .into())
}

fn copy_local_bootstrap_bin(kit_dir: &Path, out_path: &Path) -> DynResult<Option<PathBuf>> {
    let cand = kit_dir.join("build/out/mzd-bootstrap");
    let Ok(meta) = fs::symlink_metadata(&cand) else {
        return Ok(None);
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing symlink or non-regular local mzd-bootstrap: {}",
            cand.display()
        )
        .into());
    }
    let bytes = fs::read(&cand)?;
    validate_bootstrap_elf_bytes(&bytes, &cand.display().to_string())?;
    fs::write(out_path, &bytes)?;
    set_mode(out_path, 0o755)?;
    Ok(Some(out_path.to_path_buf()))
}

fn extract_bootstrap_bin_from_base(
    base_tar_zst: &Path,
    out_path: &Path,
) -> DynResult<Option<PathBuf>> {
    let mut child = Command::new("zstd")
        .args(["-dc", "--"])
        .arg(base_tar_zst)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or("failed capturing zstd stdout for base bundle")?;
    let extract_res = extract_bootstrap_bin_from_tar(stdout, out_path);
    if extract_res.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return extract_res;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "zstd -dc {} failed ({}): {}",
            base_tar_zst.display(),
            output.status,
            stderr.trim()
        )
        .into());
    }
    extract_res
}

/// Extract `bootstrap/mzd-bootstrap` from an `mzd-kit-base` tar stream, refusing symlinks/non-ELF
/// payloads, duplicate entries, and `SHA256SUMS` mismatches.
pub(crate) fn extract_bootstrap_bin_from_tar<R: Read>(
    reader: R,
    out_path: &Path,
) -> DynResult<Option<PathBuf>> {
    let mut archive = Archive::new(reader);
    let mut bootstrap_bytes: Option<Vec<u8>> = None;
    let mut sha256sums_text: Option<String> = None;

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let raw_path = entry.path()?.to_string_lossy().replace('\\', "/");
        let norm = normalize_base_tar_entry(&raw_path);
        match norm.as_deref() {
            Some(BOOTSTRAP_TAR_REL) => {
                if bootstrap_bytes.is_some() {
                    return Err(
                        format!("duplicate `{BOOTSTRAP_TAR_REL}` entry in base bundle").into(),
                    );
                }
                if entry.header().entry_type() != EntryType::Regular {
                    return Err(format!(
                        "refusing non-regular tar entry `{raw_path}` for {BOOTSTRAP_TAR_REL}"
                    )
                    .into());
                }
                let mut buf = Vec::new();
                entry
                    .by_ref()
                    .take((MAX_BOOTSTRAP_BIN_BYTES + 1) as u64)
                    .read_to_end(&mut buf)?;
                validate_bootstrap_elf_bytes(&buf, &raw_path)?;
                bootstrap_bytes = Some(buf);
            }
            Some("SHA256SUMS") => {
                if sha256sums_text.is_some() {
                    return Err("duplicate `SHA256SUMS` entry in base bundle".into());
                }
                if entry.header().entry_type() != EntryType::Regular {
                    return Err("refusing non-regular SHA256SUMS entry in base bundle".into());
                }
                let mut buf = Vec::new();
                entry
                    .by_ref()
                    .take((MAX_SHA256SUMS_BYTES + 1) as u64)
                    .read_to_end(&mut buf)?;
                if buf.len() > MAX_SHA256SUMS_BYTES {
                    return Err("base bundle SHA256SUMS exceeds 64 KiB cap".into());
                }
                sha256sums_text = Some(String::from_utf8(buf)?);
            }
            _ => {}
        }
    }

    let Some(bytes) = bootstrap_bytes else {
        return Ok(None);
    };
    let sums = sha256sums_text
        .as_deref()
        .ok_or("base bundle missing SHA256SUMS")?;
    let expected = parse_sha256sum_for(sums, BOOTSTRAP_TAR_REL)?;
    let actual = sha256_bytes(&bytes);
    if actual != expected {
        return Err(format!(
            "base bundle `{BOOTSTRAP_TAR_REL}` SHA-256 mismatch: expected {expected}, got {actual}"
        )
        .into());
    }
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_path, &bytes)?;
    set_mode(out_path, 0o755)?;
    Ok(Some(out_path.to_path_buf()))
}

fn normalize_base_tar_entry(raw: &str) -> Option<String> {
    let trimmed = raw.strip_prefix("./").unwrap_or(raw);
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    if trimmed == BOOTSTRAP_TAR_REL || trimmed == "SHA256SUMS" {
        return Some(trimmed.to_owned());
    }
    match trimmed.split_once('/') {
        Some((_root, rest)) if !rest.is_empty() => Some(rest.to_owned()),
        _ => Some(trimmed.to_owned()),
    }
}

fn parse_sha256sum_for<'a>(sums: &'a str, target_rel: &str) -> DynResult<&'a str> {
    for raw in sums.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (hex, rel) = line
            .split_once("  ")
            .ok_or_else(|| format!("malformed base bundle SHA256SUMS line `{line}`"))?;
        if rel == target_rel {
            return Ok(hex);
        }
    }
    Err(format!("base bundle SHA256SUMS missing `{target_rel}` entry").into())
}

fn validate_bootstrap_elf_bytes(bytes: &[u8], label: &str) -> DynResult<()> {
    if bytes.is_empty() || bytes.len() > MAX_BOOTSTRAP_BIN_BYTES {
        return Err(format!(
            "{label} size {} outside 1..={MAX_BOOTSTRAP_BIN_BYTES} bytes",
            bytes.len()
        )
        .into());
    }
    if !bytes.starts_with(b"\x7fELF") {
        return Err(format!("{label} is not an ELF binary").into());
    }
    Ok(())
}

fn build_arm_bin(
    src: &Path,
    tgt: &Path,
    ver: &str,
    offline: bool,
    local_mzd_kit: Option<&Path>,
) -> DynResult<()> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(src)
        .env("CARGO_TARGET_DIR", tgt)
        .env("CARGO_INCREMENTAL", "0")
        .env(
            "CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS",
            arm_rustflags(src, tgt, local_mzd_kit),
        )
        .env(
            "GREENLIGHT_RELEASE_VERSION",
            ver.strip_prefix('v').unwrap_or(ver),
        )
        .arg("build");
    if local_mzd_kit.is_none() {
        cmd.arg("--locked");
    }
    cmd.args(cargo_patch_args(local_mzd_kit)).args([
        "--release",
        "--target",
        ARM_TARGET,
        "-p",
        "greenlight-daemon",
        "--bin",
        "greenlightd",
    ]);
    if offline {
        cmd.arg("--offline");
    }
    run_ok(&mut cmd, "ARMv7 cargo build greenlightd")
}

fn arm_rustflags(src: &Path, tgt: &Path, local_mzd_kit: Option<&Path>) -> String {
    let ch = env::var("CARGO_HOME").unwrap_or_else(|_| "/usr/local/cargo".to_owned());
    let rh = env::var("RUSTUP_HOME").unwrap_or_else(|_| "/usr/local/rustup".to_owned());
    let mut flags = format!(
        "-C target-cpu=cortex-a9 -C debuginfo=0 \
         --remap-path-prefix={}=/greenlight --remap-path-prefix={}=/target \
         --remap-path-prefix={ch}=/cargo --remap-path-prefix={rh}=/rustup \
         --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup",
        src.display(),
        tgt.display()
    );
    if let Some(kit) = local_mzd_kit {
        flags.push_str(&format!(" --remap-path-prefix={}=/mzd-kit", kit.display()));
    }
    flags
}

fn check_arm_gates(
    src: &Path,
    guest: &Path,
    lock: &Path,
    bin: &Path,
    max_bytes: u64,
    tools: &MzdTools,
    allow_compat_warn: bool,
) -> DynResult<()> {
    run_ok(
        Command::new(&tools.check_bin)
            .arg("elf")
            .arg(bin)
            .args(["--max-glibc", "2.34"]),
        "mzd-check elf",
    )?;
    run_ok(
        Command::new(&tools.check_bin)
            .arg("glsl")
            .arg(src.join("crates/greenlight-kodo/src/renderer/shaders.rs"))
            .arg(src.join("crates/greenlight-kodo/src/renderer/vehicle_3d/shaders.rs")),
        "mzd-check glsl",
    )?;
    run_ok(
        Command::new(&tools.check_bin).arg("manifest").arg(guest),
        "mzd-check manifest",
    )?;
    let pkg = run_capture(
        Command::new(&tools.check_bin)
            .arg("package")
            .arg(guest)
            .arg("--lock")
            .arg(lock)
            .arg("--binary")
            .arg(bin)
            .args(["--max-glibc", "2.34"]),
        "mzd-check package",
    )?;
    print!("{pkg}");
    if !allow_compat_warn && pkg.contains("MZD_COMPAT_WARN") {
        return Err("unexpected MZD_COMPAT_WARN from mzd-check package".into());
    }
    let size = fs::metadata(bin)?.len();
    if size == 0 || size > max_bytes {
        return Err(format!("greenlightd-armhf ({size} B) exceeds {max_bytes} B cap").into());
    }
    Ok(())
}

pub(crate) fn use_strict_consumer_verify(local_base: bool) -> bool {
    !local_base
}

pub(crate) fn verify_cprxd_service_manifest_staged(guest_root: &Path) -> DynResult<()> {
    let path = guest_root.join("rootfs").join(CPRXD_SERVICE_MANIFEST_REL);
    let meta = fs::symlink_metadata(&path).map_err(|e| {
        format!(
            "missing required staged sidecar manifest '{}': {e}",
            path.display()
        )
    })?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(format!(
            "staged sidecar manifest '{}' must be a non-empty regular file",
            path.display()
        )
        .into());
    }
    Ok(())
}

pub(crate) fn release_artifact_names(ver: &str) -> [String; 2] {
    [
        format!("greenlight-{ver}-usb.zip"),
        format!("greenlight-{ver}.mzd"),
    ]
}

pub(crate) fn repro_check_names(ver: &str) -> [String; 3] {
    let [usb_zip, mzd_pkg] = release_artifact_names(ver);
    ["greenlightd-armhf".to_owned(), usb_zip, mzd_pkg]
}

fn write_sums(out: &Path, names: &[String], args: &BuildUsbArgs) -> DynResult<()> {
    let mut body = String::new();
    for n in names {
        body.push_str(&format!("{}  {n}\n", sha256_file(&out.join(n))?));
        chown_opt(&out.join(n), args.local.host_uid, args.local.host_gid);
    }
    let sums = out.join(SHA256SUMS_FILE);
    fs::write(&sums, body)?;
    set_mode(&sums, 0o644)?;
    chown_opt(&sums, args.local.host_uid, args.local.host_gid);
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> DynResult<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".git" | "target" | "dist" | "release-assets")
        ) {
            continue;
        }
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> DynResult<()> {
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    Ok(())
}

fn chown_opt(path: &Path, uid: Option<u32>, gid: Option<u32>) {
    if uid.is_some() || gid.is_some() {
        let _ = std::os::unix::fs::chown(path, uid, gid);
    }
}

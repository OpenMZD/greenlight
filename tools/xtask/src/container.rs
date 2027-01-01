// SPDX-License-Identifier: GPL-3.0-or-later
//! In-container ARMv7 cross-build, mzd-check 4/4, unified mzd-pack Live-USB, and --repro runner.

use crate::local_kit::{MzdTools, cargo_patch_args, prepare_build_src, resolve_mzd_tools};
use crate::{
    BuildUsbArgs, DEFAULT_MAX_BINARY_BYTES, DynResult, KitLayer, KitLock, MIN_EPOCH,
    SHA256SUMS_FILE, find_cprxd_layer, load_lock, run_capture, run_ok, sha256_file,
};
use std::env;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use time::{OffsetDateTime, PrimitiveDateTime};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const ARM_TARGET: &str = "armv7-unknown-linux-gnueabihf";

struct PassCtx<'a> {
    args: &'a BuildUsbArgs,
    ver: &'a str,
    epoch: u64,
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
    let epoch = args.local.source_date_epoch.unwrap_or(MIN_EPOCH);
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
        epoch,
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
    let stage = Path::new("/tmp/elf-stage");
    let guest = stage_guest_toml(src, stage, ver)?;
    check_arm_gates(
        src,
        &guest,
        &src.join("mzd-kit.lock"),
        &out_bin,
        max_bytes,
        tools,
        local_mzd_kit.is_some(),
    )?;
    let _ = fs::remove_dir_all(stage);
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

    let stage = dist.join("guest-stage");
    let guest = stage_guest_toml(src, &stage, ctx.ver)?;
    check_arm_gates(
        src,
        &guest,
        ctx.lock,
        &bin,
        ctx.max_bytes,
        ctx.tools,
        local_mzd_kit.is_some(),
    )?;

    let usb_dir = dist.join("live-usb");
    let guest_root = guest.parent().unwrap_or(src);
    verify_cprxd_service_manifest_staged(guest_root)?;
    let mut pack_cmd = Command::new(&ctx.tools.pack_bin);
    pack_cmd
        .args(["pack", "--format", "live-usb", "--guest"])
        .arg(&guest)
        .arg("--lock")
        .arg(ctx.lock)
        .arg("--base")
        .arg(ctx.base)
        .arg("--layer")
        .arg(format!("cprxd={}", ctx.cprxd.display()))
        .arg("--binary")
        .arg(&bin)
        .arg("--out")
        .arg(&usb_dir);
    if ctx.args.pack.diag {
        pack_cmd.arg("--diag");
    }
    let pack = run_capture(&mut pack_cmd, "mzd-pack pack")?;
    let _ = fs::remove_dir_all(&stage);
    print!("{pack}");
    if local_mzd_kit.is_none() && pack.contains("MZD_COMPAT_WARN") {
        return Err("unexpected MZD_COMPAT_WARN from mzd-pack pack".into());
    }
    let mut verify = Command::new(&ctx.tools.pack_bin);
    verify.args(["verify", "--dir"]).arg(&usb_dir);
    if use_strict_consumer_verify(
        ctx.args.pack.diag,
        Path::new("/local-base/base.tar.zst").is_file(),
    ) {
        verify.arg("--strict-consumer");
    }
    run_ok(&mut verify, "mzd-pack verify")?;

    let [usb_zip_name, mzd_pkg_name] = release_artifact_names(ctx.ver);
    let usb_zip_path = dist.join(&usb_zip_name);
    write_zip(&usb_dir, &usb_zip_path, ctx.epoch)?;
    fs::copy(&usb_zip_path, dist.join(&mzd_pkg_name))?;
    let _ = fs::remove_dir_all(&usb_dir);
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

fn stage_guest_toml(src: &Path, stage: &Path, ver: &str) -> DynResult<PathBuf> {
    let _ = fs::remove_dir_all(stage);
    if ver.is_empty() || ver.ends_with("-local") {
        return Ok(src.join("mzd-guest.toml"));
    }
    fs::create_dir_all(stage)?;
    for dir in ["assets", "rootfs"] {
        if src.join(dir).is_dir() {
            copy_tree(&src.join(dir), &stage.join(dir))?;
        }
    }
    for f in ["Cargo.toml", "Cargo.lock"] {
        fs::copy(src.join(f), stage.join(f))?;
    }
    let mut table: toml::Table = toml::from_str(&fs::read_to_string(src.join("mzd-guest.toml"))?)?;
    let guest = table
        .get_mut("guest")
        .and_then(toml::Value::as_table_mut)
        .ok_or("mzd-guest.toml missing [guest] table")?;
    guest.insert(
        "version".to_owned(),
        toml::Value::String(ver.strip_prefix('v').unwrap_or(ver).to_owned()),
    );
    let dst = stage.join("mzd-guest.toml");
    fs::write(&dst, toml::to_string_pretty(&table)?)?;
    Ok(dst)
}

pub(crate) fn zip_compression_for(name: &str) -> CompressionMethod {
    let lower = name.to_ascii_lowercase();
    if [".zst", ".gz", ".lz4", ".xz", ".zip"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    }
}

pub(crate) fn write_zip(dir: &Path, out: &Path, epoch: u64) -> DynResult<()> {
    let odt = OffsetDateTime::from_unix_timestamp(epoch as i64)?;
    let dt = DateTime::try_from(PrimitiveDateTime::new(odt.date(), odt.time()))?;
    let mut zw = ZipWriter::new(File::create(out)?);
    for (name, path, mode) in sorted_files(dir)? {
        let opts = SimpleFileOptions::default()
            .compression_method(zip_compression_for(&name))
            .last_modified_time(dt)
            .unix_permissions(mode);
        zw.start_file(&name, opts)?;
        let mut file = File::open(&path)?;
        io::copy(&mut file, &mut zw)?;
    }
    zw.finish()?;
    Ok(())
}

fn sorted_files(root: &Path) -> DynResult<Vec<(String, PathBuf, u32)>> {
    fn walk(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf, u32)>) -> DynResult<()> {
        for entry in fs::read_dir(cur)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink in bundle: {}", path.display()).into());
            }
            if meta.is_dir() {
                walk(root, &path, out)?;
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let mode = if (meta.permissions().mode() & 0o111) != 0 {
                    0o755
                } else {
                    0o644
                };
                out.push((rel, path, mode));
            } else {
                return Err(
                    format!("unsupported special file in bundle: {}", path.display()).into(),
                );
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub(crate) fn use_strict_consumer_verify(diag: bool, local_base: bool) -> bool {
    !diag && !local_base
}

pub(crate) fn verify_cprxd_service_manifest_staged(guest_root: &Path) -> DynResult<()> {
    let path = guest_root.join("rootfs/etc/mzd/services.d/cprxd.toml");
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

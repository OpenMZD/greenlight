// SPDX-License-Identifier: GPL-3.0-or-later
//! In-container ARMv7 cross-build, mzd-check 4/4, unified mzd-pack Live-USB, and --repro runner.

use crate::local_kit::{MzdTools, cargo_patch_args, prepare_build_src, resolve_mzd_tools};
use crate::{
    BuildUsbArgs, DEFAULT_MAX_BINARY_BYTES, DynResult, KitLayer, KitLock, MIN_EPOCH,
    find_cprxd_layer, load_lock, run_capture, run_ok, sha256_file,
};
use std::env;
use std::fs::{self, File, Permissions};
use std::io::{self, Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use time::{OffsetDateTime, PrimitiveDateTime};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const ARM_TARGET: &str = "armv7-unknown-linux-gnueabihf";
const MAX_INITRAMFS_BYTES: u64 = 64 * 1024 * 1024;
const CPRXD_BIN_REL: &str = "usr/bin/cprxd";
const CPRXD_MANIFEST_REL: &str = "etc/mzd/services.d/cprxd.toml";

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
        for name in artifact_names(ver, args.pack.zip) {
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

    let names = artifact_names(ver, args.pack.zip);
    for name in &names {
        let dst = out.join(name);
        fs::copy(final_dist.join(name), &dst)?;
        set_mode(
            &dst,
            if name == "greenlightd-armhf" {
                0o755
            } else {
                0o644
            },
        )?;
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
    let pack = run_capture(
        Command::new(&ctx.tools.pack_bin)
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
            .arg(&usb_dir),
        "mzd-pack pack",
    )?;
    let _ = fs::remove_dir_all(&stage);
    print!("{pack}");
    if local_mzd_kit.is_none() && pack.contains("MZD_COMPAT_WARN") {
        return Err("unexpected MZD_COMPAT_WARN from mzd-pack pack".into());
    }
    if ctx.args.pack.diag {
        let diag = usb_dir.join("MZD_DRIVE_DIAG");
        fs::write(&diag, b"")?;
        set_mode(&diag, 0o644)?;
    }
    let mut verify = Command::new(&ctx.tools.pack_bin);
    verify.args(["verify", "--dir"]).arg(&usb_dir);
    if !Path::new("/local-base/base.tar.zst").is_file() {
        verify.arg("--strict-consumer");
    }
    run_ok(&mut verify, "mzd-pack verify")?;
    verify_live_usb_cprxd_manifest(&usb_dir)?;

    let fast = ctx.args.pack.fast && !ctx.args.mode.ci && !ctx.args.mode.repro;
    write_tar_zst(
        &usb_dir,
        &dist.join(format!("greenlight-{}-live-usb.tar.zst", ctx.ver)),
        ctx.epoch,
        fast,
    )?;
    if ctx.args.pack.zip {
        write_zip(
            &usb_dir,
            &dist.join(format!("greenlight-{}-live-usb.zip", ctx.ver)),
            ctx.epoch,
        )?;
    }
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

#[derive(Default)]
struct CprxdPresence {
    has_bin: bool,
    has_manifest: bool,
}

fn verify_live_usb_cprxd_manifest(usb_dir: &Path) -> DynResult<()> {
    let boot: toml::Table = toml::from_str(&fs::read_to_string(usb_dir.join("cmu-boot.toml"))?)?;
    let rel = boot
        .get("initramfs")
        .and_then(toml::Value::as_str)
        .ok_or("cmu-boot.toml missing initramfs entry")?;
    let ir_path = usb_dir.join(rel);
    if !verify_initramfs_cprxd_manifest(&ir_path)? {
        return Err(format!(
            "guest initramfs {rel} missing both {CPRXD_BIN_REL} and {CPRXD_MANIFEST_REL}"
        )
        .into());
    }
    Ok(())
}

/// Inspect a single- or multi-frame guest initramfs (`.cpio.zst` or raw SVR4 `newc`/`crc` CPIO)
/// and fail closed if `usr/bin/cprxd` and `etc/mzd/services.d/cprxd.toml` are not paired.
/// Returns `Ok(true)` when both regular files are present, `Ok(false)` when neither is present.
pub(crate) fn verify_initramfs_cprxd_manifest(path: &Path) -> DynResult<bool> {
    let meta = fs::metadata(path)?;
    if meta.len() == 0 || meta.len() > MAX_INITRAMFS_BYTES {
        return Err(format!(
            "initramfs {} size {} B outside 1..={MAX_INITRAMFS_BYTES}",
            path.display(),
            meta.len()
        )
        .into());
    }
    let raw = fs::read(path)?;
    let mut state = CprxdPresence::default();
    let mut pos = 0usize;
    let mut frames = 0usize;
    while pos < raw.len() {
        while pos < raw.len() && raw[pos] == 0 {
            pos += 1;
        }
        if pos >= raw.len() {
            break;
        }
        let rem = &raw[pos..];
        if rem.starts_with(b"070701") || rem.starts_with(b"070702") {
            let mut cur = Cursor::new(rem);
            let mut first = [0u8; 1];
            cur.read_exact(&mut first)?;
            scan_one_cpio_archive(&mut cur, first[0], &mut state)?;
            pos += cur.position() as usize;
        } else if rem.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            let mut dec =
                zstd::stream::read::Decoder::with_buffer(Cursor::new(rem))?.single_frame();
            scan_cpio_stream(&mut dec, &mut state)?;
            let consumed = dec.finish().position() as usize;
            if consumed == 0 {
                return Err("zero-length zstd frame in guest initramfs".into());
            }
            pos += consumed;
        } else {
            return Err(format!(
                "unrecognized initramfs frame in {} at offset {pos}",
                path.display()
            )
            .into());
        }
        frames += 1;
    }
    if frames == 0 {
        return Err(format!("empty initramfs stream: {}", path.display()).into());
    }
    match (state.has_bin, state.has_manifest) {
        (true, true) => Ok(true),
        (false, false) => Ok(false),
        (true, false) => Err(format!(
            "guest initramfs {} contains {CPRXD_BIN_REL} without {CPRXD_MANIFEST_REL}",
            path.display()
        )
        .into()),
        (false, true) => Err(format!(
            "guest initramfs {} contains {CPRXD_MANIFEST_REL} without {CPRXD_BIN_REL}",
            path.display()
        )
        .into()),
    }
}

fn scan_cpio_stream(r: &mut impl Read, state: &mut CprxdPresence) -> DynResult<()> {
    let mut b = [0u8; 1];
    let mut archives = 0usize;
    loop {
        match r.read(&mut b)? {
            0 => break,
            _ if b[0] == 0 => continue,
            _ => {
                scan_one_cpio_archive(r, b[0], state)?;
                archives += 1;
            }
        }
    }
    if archives == 0 {
        return Err("zstd frame contained no CPIO archive".into());
    }
    Ok(())
}

fn scan_one_cpio_archive(
    r: &mut impl Read,
    first_byte: u8,
    state: &mut CprxdPresence,
) -> DynResult<()> {
    let mut hdr = [0u8; 110];
    let mut pending_first = Some(first_byte);
    loop {
        if let Some(b0) = pending_first.take() {
            hdr[0] = b0;
            r.read_exact(&mut hdr[1..])?;
        } else {
            r.read_exact(&mut hdr)?;
        }
        if &hdr[..6] != b"070701" && &hdr[..6] != b"070702" {
            return Err("invalid SVR4 newc/crc CPIO magic".into());
        }
        let mode = parse_cpio_hex(&hdr[14..22])?;
        let filesize = u64::from(parse_cpio_hex(&hdr[54..62])?);
        let namesize = parse_cpio_hex(&hdr[94..102])? as usize;
        if namesize == 0 || namesize > 4096 {
            return Err(format!("invalid CPIO namesize {namesize}").into());
        }
        let mut name_buf = vec![0u8; namesize];
        r.read_exact(&mut name_buf)?;
        let name_pad = align4_pad(110 + namesize);
        skip_exact(r, name_pad as u64)?;
        let trimmed = name_buf.strip_suffix(&[0]).unwrap_or(&name_buf);
        let name = std::str::from_utf8(trimmed)?;
        let data_skip = filesize + align4_pad_u64(filesize);
        if name == "TRAILER!!!" {
            skip_exact(r, data_skip)?;
            return Ok(());
        }
        let norm = norm_cpio_path(name);
        let is_reg = (mode & 0o170_000) == 0o100_000;
        if norm == CPRXD_BIN_REL {
            state.has_bin = is_reg;
        } else if norm == CPRXD_MANIFEST_REL {
            state.has_manifest = is_reg;
        }
        skip_exact(r, data_skip)?;
    }
}

fn parse_cpio_hex(field: &[u8]) -> DynResult<u32> {
    let s = std::str::from_utf8(field)?;
    Ok(u32::from_str_radix(s, 16)?)
}

fn align4_pad(n: usize) -> usize {
    (4 - (n % 4)) % 4
}

fn align4_pad_u64(n: u64) -> u64 {
    (4 - (n % 4)) % 4
}

fn skip_exact(r: &mut impl Read, len: u64) -> DynResult<()> {
    if len == 0 {
        return Ok(());
    }
    let copied = io::copy(&mut r.take(len), &mut io::sink())?;
    if copied != len {
        return Err("truncated CPIO payload".into());
    }
    Ok(())
}

fn norm_cpio_path(raw: &str) -> String {
    let mut parts = Vec::new();
    for seg in raw.trim_start_matches('/').split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

pub(crate) fn write_tar_zst(dir: &Path, out: &Path, epoch: u64, fast: bool) -> DynResult<()> {
    let mut enc = zstd::Encoder::new(File::create(out)?, if fast { 3 } else { 19 })?;
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    if fast && workers > 1 {
        enc.multithread(workers)?;
    }
    let mut tb = tar::Builder::new(enc);
    tb.mode(tar::HeaderMode::Deterministic);
    for (name, path, mode, size) in sorted_files(dir)? {
        let mut h = tar::Header::new_ustar();
        h.set_size(size);
        h.set_mode(mode);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(epoch);
        h.set_entry_type(tar::EntryType::Regular);
        let mut file = File::open(&path)?;
        tb.append_data(&mut h, name, &mut file)?;
    }
    tb.into_inner()?.finish()?;
    Ok(())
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
    for (name, path, mode, _) in sorted_files(dir)? {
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

fn sorted_files(root: &Path) -> DynResult<Vec<(String, PathBuf, u32, u64)>> {
    fn walk(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf, u32, u64)>) -> DynResult<()> {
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
                out.push((rel, path, mode, meta.len()));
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

fn artifact_names(ver: &str, zip: bool) -> Vec<String> {
    let mut v = vec![
        "greenlightd-armhf".to_owned(),
        format!("greenlight-{ver}-live-usb.tar.zst"),
    ];
    if zip {
        v.push(format!("greenlight-{ver}-live-usb.zip"));
    }
    v
}

fn write_sums(out: &Path, names: &[String], args: &BuildUsbArgs) -> DynResult<()> {
    let mut body = String::new();
    for n in names {
        body.push_str(&format!("{}  {n}\n", sha256_file(&out.join(n))?));
        chown_opt(&out.join(n), args.local.host_uid, args.local.host_gid);
    }
    let sums = out.join("greenlight-SHA256SUMS.txt");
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("gl-xtask-container-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("mkdir tmp");
        d
    }

    fn build_newc(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (idx, (name, mode, data)) in entries
            .iter()
            .copied()
            .chain(std::iter::once(("TRAILER!!!", 0u32, &[][..])))
            .enumerate()
        {
            let namesize = name.len() + 1;
            let hdr = format!(
                "070701{:08x}{:08x}00000000000000000000000100000000{:08x}00000000000000000000000000000000{:08x}00000000",
                idx + 1,
                mode,
                data.len(),
                namesize
            );
            out.extend_from_slice(hdr.as_bytes());
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.resize(out.len() + align4_pad(out.len()), 0);
            out.extend_from_slice(data);
            out.resize(out.len() + align4_pad(out.len()), 0);
        }
        out
    }

    fn zstd_frame(payload: &[u8]) -> Vec<u8> {
        let mut enc = zstd::Encoder::new(Vec::new(), 1).expect("zstd enc");
        enc.write_all(payload).expect("write");
        enc.finish().expect("finish")
    }

    #[test]
    fn stage_guest_toml_copies_rootfs_and_assets_for_release_versions() {
        let root = tmp_dir("stage");
        let src = root.join("src");
        let stage = root.join("stage");
        fs::create_dir_all(src.join("assets/carplay-oem")).expect("mkdir assets");
        fs::create_dir_all(src.join("rootfs/etc/mzd/services.d")).expect("mkdir rootfs");
        fs::write(src.join("assets/carplay-oem/icon.png"), b"png").expect("icon");
        fs::write(
            src.join("rootfs/etc/mzd/services.d/cprxd.toml"),
            b"[service]\nname = \"cprxd\"\n",
        )
        .expect("cprxd.toml");
        fs::write(src.join("Cargo.toml"), b"[workspace]\n").expect("Cargo.toml");
        fs::write(src.join("Cargo.lock"), b"version = 4\n").expect("Cargo.lock");
        fs::write(
            src.join("mzd-guest.toml"),
            b"[guest]\nid = \"greenlight\"\nversion = \"2.0.0\"\nrootfs = \"rootfs\"\n",
        )
        .expect("mzd-guest.toml");

        let local = stage_guest_toml(&src, &stage, "2.0.0-local").expect("local");
        assert_eq!(local, src.join("mzd-guest.toml"));
        assert!(!stage.exists());

        let rel = stage_guest_toml(&src, &stage, "2.0.0-rc10").expect("release");
        assert_eq!(rel, stage.join("mzd-guest.toml"));
        assert!(stage.join("rootfs/etc/mzd/services.d/cprxd.toml").is_file());
        assert!(stage.join("assets/carplay-oem/icon.png").is_file());
        let parsed: toml::Table =
            toml::from_str(&fs::read_to_string(&rel).expect("read staged")).expect("parse");
        assert_eq!(parsed["guest"]["version"].as_str(), Some("2.0.0-rc10"));
        assert_eq!(parsed["guest"]["rootfs"].as_str(), Some("rootfs"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_initramfs_cprxd_manifest_enforces_pairing_across_multiframe_zstd() {
        let dir = tmp_dir("cprxd-check");

        let f_base = zstd_frame(&build_newc(&[("init", 0o100_755, b"init")]));
        let f_bin_only = zstd_frame(&build_newc(&[(CPRXD_BIN_REL, 0o100_755, b"elf")]));
        let f_manifest_only = zstd_frame(&build_newc(&[(
            CPRXD_MANIFEST_REL,
            0o100_644,
            b"[service]\n",
        )]));
        let f_sym_manifest = zstd_frame(&build_newc(&[(CPRXD_MANIFEST_REL, 0o120_777, b"/tmp/x")]));

        let both = dir.join("both.cpio.zst");
        fs::write(
            &both,
            [&f_base[..], &f_bin_only[..], &f_manifest_only[..]].concat(),
        )
        .expect("write both");
        assert!(verify_initramfs_cprxd_manifest(&both).expect("both ok"));

        let neither = dir.join("neither.cpio.zst");
        fs::write(&neither, &f_base).expect("write neither");
        assert!(!verify_initramfs_cprxd_manifest(&neither).expect("neither ok"));

        let missing_manifest = dir.join("bin-only.cpio.zst");
        fs::write(&missing_manifest, [&f_base[..], &f_bin_only[..]].concat())
            .expect("write bin-only");
        assert!(verify_initramfs_cprxd_manifest(&missing_manifest).is_err());

        let missing_bin = dir.join("manifest-only.cpio.zst");
        fs::write(&missing_bin, [&f_base[..], &f_manifest_only[..]].concat())
            .expect("write manifest-only");
        assert!(verify_initramfs_cprxd_manifest(&missing_bin).is_err());

        let symlink_manifest = dir.join("sym-manifest.cpio.zst");
        fs::write(
            &symlink_manifest,
            [&f_base[..], &f_bin_only[..], &f_sym_manifest[..]].concat(),
        )
        .expect("write sym-manifest");
        assert!(verify_initramfs_cprxd_manifest(&symlink_manifest).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}

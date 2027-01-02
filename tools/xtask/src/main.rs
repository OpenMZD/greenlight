// SPDX-License-Identifier: GPL-3.0-or-later
//! Lean single-command workspace automation (`cargo xtask build-usb`) for Greenlight OS.

#![forbid(unsafe_code)]

mod container;
mod local_kit;
mod lock;

pub use lock::{KitLayer, KitLock, find_cprxd_layer, load_lock};
use lock::{armhf_image_sha12, cprxd_version, format_lock_env, validate_semver};

use clap::{Args, Parser, Subcommand};
use sha2::{Digest, Sha256};
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

pub type DynResult<T> = Result<T, Box<dyn Error>>;

pub const DEFAULT_MAX_BINARY_BYTES: u64 = 6_291_456; // 6 MiB soft cap
pub const SHA256SUMS_FILE: &str = "SHA256SUMS";

#[derive(Parser)]
#[command(
    name = "xtask",
    about = "Greenlight OS ARMv7 cross-build and .mzd / USB packager"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cross-compile ARMv7 greenlightd, run mzd-check 4/4, and pack .mzd + universal -usb.zip via Docker.
    BuildUsb(BuildUsbArgs),
    /// Print KEY=VALUE tool/layer pins derived from mzd-kit.lock (for CI and release workflows).
    LockEnv,
}

#[derive(Args, Default)]
pub struct ModeFlags {
    /// Fail-closed CI/Release mode (forbids --diag and --local-* overrides).
    #[arg(long)]
    pub ci: bool,
    /// Build ARMv7 greenlightd ELF + ARMv7 Clippy + mzd-check 4/4 only.
    #[arg(long)]
    pub elf_only: bool,
    /// Two independent clean offline passes verified byte-for-byte identical.
    #[arg(long)]
    pub repro: bool,
}

#[derive(Args, Default)]
pub struct PackFlags {
    /// Plant an empty MZD_DRIVE_DIAG sentinel at the -usb.zip root.
    #[arg(long)]
    pub diag: bool,
}

#[derive(Args, Default)]
pub struct LocalFlags {
    /// Clean the warm Cargo target cache before building.
    #[arg(long)]
    pub clean: bool,
    /// Use a local mzd-kit checkout via Cargo patch.crates-io + local mzd-check/mzd-pack/mzd-bootstrap tools.
    #[arg(long)]
    pub local_mzd_kit: Option<PathBuf>,
    /// Use a prebuilt local mzd-kit-base-*.tar.zst instead of downloading.
    #[arg(long)]
    pub local_base: Option<PathBuf>,
    /// Use a prebuilt local cprxd-layer-*.tar.zst instead of downloading.
    #[arg(long)]
    pub local_cprxd_layer: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub in_container: bool,
    #[arg(long, hide = true)]
    pub host_uid: Option<u32>,
    #[arg(long, hide = true)]
    pub host_gid: Option<u32>,
}

#[derive(Args, Default)]
pub struct BuildUsbArgs {
    #[command(flatten)]
    pub mode: ModeFlags,
    #[command(flatten)]
    pub pack: PackFlags,
    /// Release or bundle version (X.Y.Z[-prerelease]).
    #[arg(long)]
    pub version: Option<String>,
    /// Output directory (default: <repo>/dist; never /tmp on macOS).
    #[arg(long)]
    pub out_dir: Option<PathBuf>,
    /// Optional KEY=VALUE metadata output file (KIT_VERSION, CPRXD_VERSION).
    #[arg(long)]
    pub meta_out: Option<PathBuf>,
    #[command(flatten)]
    pub local: LocalFlags,
}

pub(crate) fn repo_root() -> DynResult<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "failed to resolve repo root".into())
}

fn main() -> ExitCode {
    let res = match Cli::parse().command {
        Cmd::BuildUsb(args) if args.local.in_container => container::run_in_container(&args),
        Cmd::BuildUsb(args) => run_on_host(&args),
        Cmd::LockEnv => repo_root()
            .and_then(|root| format_lock_env(&root))
            .map(|out| print!("{out}")),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_on_host(args: &BuildUsbArgs) -> DynResult<()> {
    validate_flags(args)?;

    let root = repo_root()?;
    let version = resolve_version(&root, args)?;
    let out_dir = prepare_host_dir(
        args.out_dir.as_deref().unwrap_or(&root.join("dist")),
        "--out-dir",
    )?;
    let lock = load_lock(&root.join("mzd-kit.lock"))?;
    let cprxd = find_cprxd_layer(&lock)?;
    let cprxd_ver = cprxd_version(cprxd)?;

    if let Some(meta_out) = &args.meta_out {
        if let Some(p) = meta_out.parent()
            && !p.as_os_str().is_empty()
        {
            fs::create_dir_all(p)?;
        }
        fs::write(
            meta_out,
            format!(
                "KIT_VERSION={}\nCPRXD_VERSION={cprxd_ver}\nBASE_BUNDLE={}\nCPRXD_BUNDLE={}\nVERSION={version}\n",
                lock.kit_version, lock.base_bundle, cprxd.bundle
            ),
        )?;
    }

    let local_kit = args
        .local
        .local_mzd_kit
        .as_deref()
        .map(local_kit::canon_local_mzd_kit)
        .transpose()?;

    let image = ensure_docker_image(&root, &lock.kit_version)?;
    let (reg, git_vol, tgt) = prepare_cargo_mounts(args.local.clean)?;
    let mut cmd = Command::new("docker");
    cmd.args(["run", "--rm"])
        .args(["-v", &format!("{}:/src:ro", root.display())])
        .args(["-v", &format!("{}:/out:rw", out_dir.display())])
        .args(["-v", &format!("{reg}:/usr/local/cargo/registry")])
        .args(["-v", &format!("{git_vol}:/usr/local/cargo/git")])
        .args(["-v", &format!("{tgt}:/cache/target")]);

    if let Some(kit) = &local_kit {
        cmd.args(["-v", &format!("{}:/mzd-kit:ro", kit.display())]);
    }
    if !args.mode.elf_only {
        mount_bundles(&mut cmd, args, &lock, cprxd, cprxd_ver)?;
    }

    let max_bin = env::var("MAX_BINARY_BYTES")
        .ok()
        .unwrap_or_else(|| DEFAULT_MAX_BINARY_BYTES.to_string());
    cmd.args(["-e", &format!("MAX_BINARY_BYTES={max_bin}")])
        .arg(&image)
        .args([
            "cargo",
            "run",
            "--locked",
            "--manifest-path",
            "/src/Cargo.toml",
            "--target-dir",
            "/cache/target",
            "-p",
            "xtask",
            "--",
            "build-usb",
            "--in-container",
            "--version",
            &version,
        ]);
    if local_kit.is_some() {
        cmd.args(["--local-mzd-kit", "/mzd-kit"]);
    }
    if let Some((u, g)) = current_uid_gid() {
        cmd.args(["--host-uid", &u.to_string(), "--host-gid", &g.to_string()]);
    }
    for (enabled, flag) in [
        (args.mode.ci, "--ci"),
        (args.mode.elf_only, "--elf-only"),
        (args.mode.repro, "--repro"),
        (args.pack.diag, "--diag"),
    ] {
        if enabled {
            cmd.arg(flag);
        }
    }

    let t0 = Instant::now();
    run_ok(&mut cmd, "docker run greenlight-armhf xtask build-usb")?;
    println!(
        "=== Build Complete ({}s) -> {} ===",
        t0.elapsed().as_secs(),
        out_dir.display()
    );
    if let Ok(sums) = fs::read_to_string(out_dir.join(SHA256SUMS_FILE)) {
        print!("{sums}");
    }
    Ok(())
}

fn mount_bundles(
    cmd: &mut Command,
    args: &BuildUsbArgs,
    lock: &KitLock,
    cprxd: &KitLayer,
    cprxd_ver: &str,
) -> DynResult<()> {
    let cache = prepare_host_dir(&bundle_cache_dir()?, "MZD_BUNDLE_CACHE_DIR")?;
    if let Some(p) = &args.local.local_base {
        let c = canon_file(p, "--local-base")?;
        cmd.args([
            "-v",
            &format!("{}:/local-base/base.tar.zst:ro", c.display()),
        ]);
    } else {
        fetch_verified(
            &cache.join(&lock.base_bundle),
            &format!(
                "https://github.com/OpenMZD/mzd-kit/releases/download/v{}/{}",
                lock.kit_version, lock.base_bundle
            ),
            &lock.base_sha256,
        )?;
    }
    if let Some(p) = &args.local.local_cprxd_layer {
        let c = canon_file(p, "--local-cprxd-layer")?;
        cmd.args([
            "-v",
            &format!("{}:/local-cprxd-layer/cprxd.tar.zst:ro", c.display()),
        ]);
    } else {
        fetch_verified(
            &cache.join(&cprxd.bundle),
            &format!(
                "https://github.com/OpenMZD/cprxd/releases/download/v{cprxd_ver}/{}",
                cprxd.bundle
            ),
            &cprxd.sha256,
        )?;
    }
    cmd.args(["-v", &format!("{}:/bundle-cache:ro", cache.display())]);
    Ok(())
}

fn validate_flags(args: &BuildUsbArgs) -> DynResult<()> {
    let has_local_bundle =
        args.local.local_base.is_some() || args.local.local_cprxd_layer.is_some();
    let has_local_any = has_local_bundle || args.local.local_mzd_kit.is_some();
    if args.mode.ci && (has_local_any || args.pack.diag) {
        return Err("--ci forbids --local-* overrides and --diag".into());
    }
    if args.mode.repro && args.local.local_mzd_kit.is_some() {
        return Err(
            "--repro forbids --local-mzd-kit (reproducible builds require locked crates.io deps)"
                .into(),
        );
    }
    if args.mode.elf_only && (args.mode.repro || args.pack.diag || has_local_bundle) {
        return Err(
            "--elf-only forbids --repro, --diag, --local-base, and --local-cprxd-layer".into(),
        );
    }
    Ok(())
}

fn resolve_version(root: &Path, args: &BuildUsbArgs) -> DynResult<String> {
    let ver = match &args.version {
        Some(v) => v.clone(),
        None => {
            let t: toml::Table = toml::from_str(&fs::read_to_string(root.join("Cargo.toml"))?)?;
            let base = t
                .get("workspace")
                .and_then(|w| w.get("package"))
                .and_then(|p| p.get("version"))
                .and_then(toml::Value::as_str)
                .ok_or("missing [workspace.package].version in Cargo.toml")?;
            if args.mode.ci {
                base.to_owned()
            } else {
                format!("{base}-local")
            }
        }
    };
    validate_semver(&ver, "--version")?;
    Ok(ver)
}

fn ensure_docker_image(root: &Path, kit_version: &str) -> DynResult<String> {
    let df = root.join("scripts/Dockerfile.armhf");
    let sha12 = armhf_image_sha12(root, kit_version)?;
    let img = env::var("GREENLIGHT_ARMHF_IMAGE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("greenlight-armhf:{sha12}"));
    let ok = Command::new("docker")
        .args(["image", "inspect", &img])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if !ok {
        run_ok(
            Command::new("docker")
                .args(["build", "--build-arg"])
                .arg(format!("MZD_TOOLS_VERSION={kit_version}"))
                .arg("-f")
                .arg(&df)
                .args(["-t", &img])
                .arg(root.join("scripts")),
            "docker build scripts/Dockerfile.armhf",
        )?;
    }
    Ok(img)
}

fn prepare_cargo_mounts(clean: bool) -> DynResult<(String, String, String)> {
    if let Ok(raw) = env::var("GREENLIGHT_CARGO_CACHE_DIR")
        && !raw.trim().is_empty()
    {
        let base = prepare_host_dir(Path::new(&raw), "GREENLIGHT_CARGO_CACHE_DIR")?;
        for sub in ["registry", "git", "target"] {
            fs::create_dir_all(base.join(sub))?;
        }
        if clean {
            let _ = fs::remove_dir_all(base.join("target"));
            fs::create_dir_all(base.join("target"))?;
        }
        return Ok((
            base.join("registry").to_string_lossy().into_owned(),
            base.join("git").to_string_lossy().into_owned(),
            base.join("target").to_string_lossy().into_owned(),
        ));
    }
    if clean {
        let _ = Command::new("docker")
            .args(["volume", "rm", "-f", "greenlight-cargo-target-armhf"])
            .status();
    }
    for v in [
        "mzd-cargo-registry",
        "mzd-cargo-git",
        "greenlight-cargo-target-armhf",
    ] {
        run_capture(Command::new("docker").args(["volume", "create", v]), v)?;
    }
    Ok((
        "mzd-cargo-registry".into(),
        "mzd-cargo-git".into(),
        "greenlight-cargo-target-armhf".into(),
    ))
}

fn fetch_verified(dst: &Path, url: &str, expected: &str) -> DynResult<()> {
    if dst.is_file() && sha256_file(dst)? == expected {
        println!("[CACHE HIT] {}", dst.display());
        return Ok(());
    }
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    let res = run_ok(
        Command::new("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--retry",
                "3",
                "--retry-delay",
                "2",
                "-o",
            ])
            .arg(&tmp)
            .arg(url),
        "curl download bundle",
    );
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let got = sha256_file(&tmp)?;
    if got != expected {
        let _ = fs::remove_file(&tmp);
        return Err(format!("SHA-256 mismatch for {url}: expected {expected}, got {got}").into());
    }
    fs::rename(&tmp, dst)?;
    Ok(())
}

fn prepare_host_dir(path: &Path, label: &str) -> DynResult<PathBuf> {
    reject_macos_tmp(path, label)?;
    fs::create_dir_all(path)?;
    let c = fs::canonicalize(path)?;
    reject_macos_tmp(&c, label)?;
    Ok(c)
}

fn canon_file(path: &Path, label: &str) -> DynResult<PathBuf> {
    let c = fs::canonicalize(path)?;
    reject_macos_tmp(&c, label)?;
    if !c.is_file() {
        return Err(format!("{label} is not a regular file: {}", c.display()).into());
    }
    Ok(c)
}

pub(crate) fn reject_macos_tmp(path: &Path, label: &str) -> DynResult<()> {
    let s = path.to_string_lossy();
    if cfg!(target_os = "macos")
        && (s == "/tmp"
            || s.starts_with("/tmp/")
            || s == "/private/tmp"
            || s.starts_with("/private/tmp/"))
    {
        return Err(format!("refusing Docker mount {label} under /tmp on macOS: {s}").into());
    }
    Ok(())
}

fn bundle_cache_dir() -> DynResult<PathBuf> {
    if let Ok(d) = env::var("MZD_BUNDLE_CACHE_DIR")
        && !d.trim().is_empty()
    {
        return Ok(PathBuf::from(d));
    }
    Ok(PathBuf::from(env::var("HOME")?).join(".cache/mzd-build"))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sha256_file(path: &Path) -> DynResult<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn current_uid_gid() -> Option<(u32, u32)> {
    let parse = |flag| {
        Command::new("id")
            .arg(flag)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u32>().ok())
    };
    Some((parse("-u")?, parse("-g")?))
}

pub fn run_ok(cmd: &mut Command, label: &str) -> DynResult<()> {
    let st = cmd.status()?;
    if !st.success() {
        return Err(format!("{label} failed ({st})").into());
    }
    Ok(())
}

pub fn run_capture(cmd: &mut Command, label: &str) -> DynResult<String> {
    let out = cmd.output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(format!("{label} failed ({}):\n{text}", out.status).into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::{
        extract_bootstrap_bin_from_tar, release_artifact_names, repro_check_names,
        use_strict_consumer_verify, verify_cprxd_service_manifest_staged,
    };
    use std::io::Cursor;
    use tar::{Builder, EntryType, Header};

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("gl-xtask-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("mkdir tmp");
        d
    }

    fn build_tar_bytes(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let mut tar_buf = Vec::new();
        {
            let mut tb = Builder::new(&mut tar_buf);
            for (path, kind, data) in entries {
                let mut hdr = Header::new_gnu();
                hdr.set_entry_type(*kind);
                hdr.set_mode(if *kind == EntryType::Symlink {
                    0o777
                } else {
                    0o755
                });
                hdr.set_size(if *kind == EntryType::Regular {
                    data.len() as u64
                } else {
                    0
                });
                hdr.set_cksum();
                if *kind == EntryType::Symlink {
                    tb.append_link(&mut hdr, *path, "/etc/passwd")
                        .expect("append symlink");
                } else {
                    tb.append_data(&mut hdr, *path, *data).expect("append data");
                }
            }
            tb.finish().expect("finish tar");
        }
        tar_buf
    }

    #[test]
    fn validate_flags_enforces_ci_and_elf_only_invariants() {
        let mut a = BuildUsbArgs::default();
        a.mode.ci = true;
        a.pack.diag = true;
        assert!(validate_flags(&a).is_err());

        let mut c = BuildUsbArgs::default();
        c.mode.ci = true;
        c.local.local_base = Some(PathBuf::from("base.tar.zst"));
        assert!(validate_flags(&c).is_err());

        let mut d = BuildUsbArgs::default();
        d.mode.elf_only = true;
        d.mode.repro = true;
        assert!(validate_flags(&d).is_err());

        let mut ci_kit = BuildUsbArgs::default();
        ci_kit.mode.ci = true;
        ci_kit.local.local_mzd_kit = Some(PathBuf::from("/mzd-kit"));
        assert!(validate_flags(&ci_kit).is_err());

        let mut repro_kit = BuildUsbArgs::default();
        repro_kit.mode.repro = true;
        repro_kit.local.local_mzd_kit = Some(PathBuf::from("/mzd-kit"));
        assert!(validate_flags(&repro_kit).is_err());

        let mut elf_kit = BuildUsbArgs::default();
        elf_kit.mode.elf_only = true;
        elf_kit.local.local_mzd_kit = Some(PathBuf::from("/mzd-kit"));
        assert!(validate_flags(&elf_kit).is_ok());

        let mut ci_repro = BuildUsbArgs::default();
        ci_repro.mode.ci = true;
        ci_repro.mode.repro = true;
        assert!(validate_flags(&ci_repro).is_ok());
    }

    #[test]
    fn release_artifacts_are_trimmed_to_usb_zip_and_mzd_while_repro_checks_elf() {
        assert_eq!(
            release_artifact_names("2.0.0-rc12"),
            ["greenlight-2.0.0-rc12-usb.zip", "greenlight-2.0.0-rc12.mzd"]
        );
        assert_eq!(
            repro_check_names("2.0.0-rc12"),
            [
                "greenlightd-armhf",
                "greenlight-2.0.0-rc12-usb.zip",
                "greenlight-2.0.0-rc12.mzd",
            ]
        );
        assert_eq!(SHA256SUMS_FILE, "SHA256SUMS");
        assert!(use_strict_consumer_verify(false));
        assert!(!use_strict_consumer_verify(true));
        let root = repo_root().expect("repo root");
        verify_cprxd_service_manifest_staged(&root).expect("repo rootfs cprxd.toml");
        let empty = tmp_dir("missing-cprxd-toml");
        assert!(verify_cprxd_service_manifest_staged(&empty).is_err());
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn resolve_version_validates_semver_and_defaults_from_cargo_toml() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repo root");
        let local_ver = resolve_version(root, &BuildUsbArgs::default()).expect("default local");
        assert!(local_ver.ends_with("-local"));

        let mut ci = BuildUsbArgs::default();
        ci.mode.ci = true;
        let ci_ver = resolve_version(root, &ci).expect("default ci");
        assert!(!ci_ver.ends_with("-local"));

        let ok = BuildUsbArgs {
            version: Some("2.0.0-rc9".to_owned()),
            ..Default::default()
        };
        assert_eq!(resolve_version(root, &ok).expect("rc9"), "2.0.0-rc9");

        for bad in ["2.0", "v2.0.0", "2.0.0-", "2.0.0-bad/ver", "foo.bar.baz"] {
            let arg = BuildUsbArgs {
                version: Some(bad.to_owned()),
                ..Default::default()
            };
            assert!(
                resolve_version(root, &arg).is_err(),
                "expected err for {bad}"
            );
        }
    }

    #[test]
    fn extract_bootstrap_bin_from_tar_verifies_sha256_elf_and_rejects_symlinks() {
        let dir = tmp_dir("bootstrap-tar");
        let out_bin = dir.join("mzd-bootstrap-armhf");
        let elf = b"\x7fELFfake-armhf-musl-mzd-bootstrap";
        let sha = sha256_bytes(elf);
        let sums = format!("{sha}  bootstrap/mzd-bootstrap\n");

        // 1. Valid base tarball with SHA256SUMS extracts cleanly.
        let ok_tar = build_tar_bytes(&[
            (
                "mzd-kit-base-0.6.0/SHA256SUMS",
                EntryType::Regular,
                sums.as_bytes(),
            ),
            (
                "mzd-kit-base-0.6.0/bootstrap/mzd-bootstrap",
                EntryType::Regular,
                elf,
            ),
        ]);
        let extracted = extract_bootstrap_bin_from_tar(Cursor::new(ok_tar), &out_bin)
            .expect("valid tar")
            .expect("present");
        assert_eq!(extracted, out_bin);
        assert_eq!(fs::read(&out_bin).expect("read extracted"), elf);

        // 2. SHA-256 mismatch fails closed.
        let bad_sums = format!("{}  bootstrap/mzd-bootstrap\n", "0".repeat(64));
        let bad_sha_tar = build_tar_bytes(&[
            (
                "mzd-kit-base-0.6.0/SHA256SUMS",
                EntryType::Regular,
                bad_sums.as_bytes(),
            ),
            (
                "mzd-kit-base-0.6.0/bootstrap/mzd-bootstrap",
                EntryType::Regular,
                elf,
            ),
        ]);
        assert!(extract_bootstrap_bin_from_tar(Cursor::new(bad_sha_tar), &out_bin).is_err());

        // 3. Symlink entry fails closed.
        let sym_tar = build_tar_bytes(&[(
            "mzd-kit-base-0.6.0/bootstrap/mzd-bootstrap",
            EntryType::Symlink,
            b"",
        )]);
        assert!(extract_bootstrap_bin_from_tar(Cursor::new(sym_tar), &out_bin).is_err());

        // 4. Non-ELF payload fails closed.
        let bad_elf_tar = build_tar_bytes(&[(
            "mzd-kit-base-0.6.0/bootstrap/mzd-bootstrap",
            EntryType::Regular,
            b"NOT_AN_ELF",
        )]);
        assert!(extract_bootstrap_bin_from_tar(Cursor::new(bad_elf_tar), &out_bin).is_err());

        // 5. Missing SHA256SUMS when bootstrap/mzd-bootstrap is present fails closed.
        let no_sums_tar = build_tar_bytes(&[(
            "mzd-kit-base-0.6.0/bootstrap/mzd-bootstrap",
            EntryType::Regular,
            elf,
        )]);
        assert!(extract_bootstrap_bin_from_tar(Cursor::new(no_sums_tar), &out_bin).is_err());

        // 6. Missing bootstrap/mzd-bootstrap returns Ok(None).
        let empty_tar = build_tar_bytes(&[("mzd-kit-base-0.5.2/zImage", EntryType::Regular, b"z")]);
        assert_eq!(
            extract_bootstrap_bin_from_tar(Cursor::new(empty_tar), &out_bin).expect("no entry"),
            None
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

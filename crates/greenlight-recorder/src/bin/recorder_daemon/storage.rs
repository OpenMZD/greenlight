//! Zero-brick removable USB/SD storage discovery, session lifecycle, and quota pruning.

use super::run_cmd_bounded;
use greenlight_recorder::GlrecWriter;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const SESSIONS_QUOTA_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB rolling drive sessions
pub(super) const INCIDENTS_QUOTA_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB pinned incidents
pub(super) const RAM_RECORDER_ROOT: &str = "/tmp/greenlight-recorder";
const RESERVED_SYSTEM_LABELS: &[&str] = &["CMUBOOT", "GL_SYS_A", "GL_SYS_B", "GL_DATA"];

pub(super) struct ActiveSession {
    pub(super) root_dir: PathBuf,
    pub(super) incidents_dir: PathBuf,
    pub(super) session_dir: PathBuf,
    pub(super) boot_id: String,
    pub(super) writer: GlrecWriter<File>,
    pub(super) on_removable: bool,
}

pub(super) fn is_forbidden_block_name(dev_name: &str) -> bool {
    // Zero-Brick Invariant (#1): NEVER touch internal eMMC (`mmcblk*`), raw flash (`mtd*`/`ubi*`),
    // virtual devices (`loop*`/`ram*`/`zram*`/`dm-*`), or anything other than USB mass storage (`sd*`).
    if dev_name.starts_with("mmcblk")
        || dev_name.starts_with("mtd")
        || dev_name.starts_with("ubi")
        || dev_name.starts_with("loop")
        || dev_name.starts_with("ram")
        || dev_name.starts_with("zram")
        || dev_name.starts_with("dm-")
    {
        return true;
    }
    !dev_name.starts_with("sd")
}

fn is_removable_block(dev_name: &str) -> bool {
    if is_forbidden_block_name(dev_name) {
        return false;
    }
    let base = dev_name.trim_end_matches(|c: char| c.is_ascii_digit());
    let sys_rem = format!("/sys/block/{base}/removable");
    if let Ok(s) = fs::read_to_string(&sys_rem)
        && s.trim() == "1"
    {
        return true;
    }
    // USB mass storage drives on i.MX6 may report removable=0 on some hubs; check sysfs usb path
    if let Ok(link) = fs::read_link(format!("/sys/block/{base}")) {
        let p = link.to_string_lossy();
        if p.contains("/usb") {
            return true;
        }
    }
    false
}

pub(super) fn is_reserved_system_label(label: &str) -> bool {
    let trimmed = label.trim().trim_end_matches('\0');
    RESERVED_SYSTEM_LABELS
        .iter()
        .any(|reserved| trimmed.eq_ignore_ascii_case(reserved))
}

/// Inspect the first 2 KiB of a block device header to extract a FAT16/FAT32 or ext2/3/4 label
/// without invoking external tools (guards `CMUBOOT`, `GL_SYS_A`, `GL_SYS_B`, `GL_DATA`).
pub(super) fn parse_fs_label_from_header(hdr: &[u8]) -> Option<String> {
    // ext2/3/4 superblock sits at byte offset 1024: magic 0xEF53 at +0x38, volume name at +0x78 (16B)
    if hdr.len() >= 1024 + 0x88 && hdr[1024 + 0x38] == 0x53 && hdr[1024 + 0x39] == 0xEF {
        let raw = &hdr[1024 + 0x78..1024 + 0x88];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let lbl = String::from_utf8_lossy(&raw[..end]).trim().to_string();
        if !lbl.is_empty() {
            return Some(lbl);
        }
    }
    // FAT32 BPB signature 0x28/0x29 at offset 0x42, 11-byte ASCII volume label at 0x47
    if hdr.len() >= 512 && hdr[510] == 0x55 && hdr[511] == 0xAA {
        if matches!(hdr[0x42], 0x28 | 0x29) && &hdr[0x52..0x57] == b"FAT32" {
            let lbl = String::from_utf8_lossy(&hdr[0x47..0x52]).trim().to_string();
            if !lbl.is_empty() && lbl != "NO NAME" {
                return Some(lbl);
            }
        }
        // FAT12/FAT16 BPB signature 0x28/0x29 at offset 0x26, 11-byte ASCII volume label at 0x2B
        if matches!(hdr[0x26], 0x28 | 0x29) && &hdr[0x36..0x39] == b"FAT" {
            let lbl = String::from_utf8_lossy(&hdr[0x2B..0x36]).trim().to_string();
            if !lbl.is_empty() && lbl != "NO NAME" {
                return Some(lbl);
            }
        }
    }
    None
}

fn device_has_reserved_label(dev_path: &str) -> bool {
    let Ok(mut f) = File::open(dev_path) else {
        return false;
    };
    let mut buf = [0u8; 2048];
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match f.read(&mut buf[read_total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => read_total += n,
        }
    }
    parse_fs_label_from_header(&buf[..read_total]).is_some_and(|lbl| is_reserved_system_label(&lbl))
}

pub(super) fn device_is_mounted(dev_path: &str, mounts: &str) -> bool {
    mounts
        .lines()
        .any(|line| line.split_whitespace().next() == Some(dev_path))
}

pub(super) fn mountpoint_backing_is_safe(mp: &str, mounts: &str) -> bool {
    for line in mounts.lines() {
        let mut cols = line.split_whitespace();
        let Some(src) = cols.next() else { continue };
        let Some(target) = cols.next() else { continue };
        if target == mp {
            let dev_name = src.strip_prefix("/dev/").unwrap_or(src);
            return !dev_name.starts_with("mmcblk")
                && !dev_name.starts_with("mtd")
                && !dev_name.starts_with("ubi");
        }
    }
    false
}

fn try_writable_root(mount_point: &Path) -> Option<PathBuf> {
    let root = mount_point.join("greenlight-recorder");
    fs::create_dir_all(&root).ok()?;
    let probe = root.join(".write_probe");
    File::create(&probe).ok()?;
    let _ = fs::remove_file(&probe);
    Some(root)
}

/// Safely use or mount the first writable removable USB flash drive (excluding internal eMMC/MTD
/// and Greenlight OS boot/system/data partitions `CMUBOOT`/`GL_SYS_A`/`GL_SYS_B`/`GL_DATA`).
/// Falls back cleanly to RAM-only `/tmp/greenlight-recorder` (never panics or touches boot SD!).
pub(super) fn mount_recorder_root() -> (PathBuf, bool) {
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    for mp in ["/mnt/recorder", "/mnt/usb"] {
        if mountpoint_backing_is_safe(mp, &mounts)
            && let Some(root) = try_writable_root(Path::new(mp))
        {
            eprintln!("GLREC_STORAGE_EXISTING: {}", root.display());
            return (root, true);
        }
    }

    let mnt = Path::new("/mnt/recorder");
    let _ = fs::create_dir_all(mnt);
    let candidates = ["sdb1", "sdb", "sdc1", "sdc", "sda1", "sda"];
    for dev in candidates {
        let dev_path = format!("/dev/{dev}");
        if !Path::new(&dev_path).exists()
            || !is_removable_block(dev)
            || device_is_mounted(&dev_path, &mounts)
            || device_has_reserved_label(&dev_path)
        {
            continue;
        }
        for fstype in ["vfat", "ext4"] {
            let opts = if fstype == "vfat" {
                "rw,noatime,shortname=mixed,utf8"
            } else {
                "rw,noatime"
            };
            let ok = run_cmd_bounded(
                "/bin/mount",
                &["-t", fstype, "-o", opts, &dev_path, "/mnt/recorder"],
                Duration::from_secs(3),
            )
            .map(|r| r.success)
            .unwrap_or(false);
            if ok {
                if let Some(root) = try_writable_root(mnt) {
                    eprintln!(
                        "GLREC_STORAGE_MOUNTED: {dev_path} ({fstype}) -> {}",
                        root.display()
                    );
                    return (root, true);
                }
                let _ = run_cmd_bounded("/bin/umount", &["/mnt/recorder"], Duration::from_secs(3));
            }
        }
    }

    let fallback = PathBuf::from(RAM_RECORDER_ROOT);
    let _ = fs::create_dir_all(&fallback);
    eprintln!("GLREC_STORAGE_RAM_ONLY: {}", fallback.display());
    (fallback, false)
}

pub(super) fn open_session_at_root(
    root_dir: &Path,
    on_removable: bool,
) -> io::Result<ActiveSession> {
    let sessions_dir = root_dir.join("sessions");
    let incidents_dir = root_dir.join("incidents");
    fs::create_dir_all(&sessions_dir)?;
    fs::create_dir_all(&incidents_dir)?;

    let boot_id = next_boot_id(&sessions_dir);
    let session_dir = sessions_dir.join(&boot_id);
    fs::create_dir_all(&session_dir)?;
    prune_oldest_dirs(&sessions_dir, SESSIONS_QUOTA_BYTES, Some(&boot_id));
    prune_oldest_dirs(&incidents_dir, INCIDENTS_QUOTA_BYTES, None);

    let ev_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(session_dir.join("events.glrec"))?;

    Ok(ActiveSession {
        root_dir: root_dir.to_path_buf(),
        incidents_dir,
        session_dir,
        boot_id,
        writer: GlrecWriter::new(ev_file),
        on_removable,
    })
}

/// Open the active `.glrec` session on `preferred_root`, automatically falling back to
/// `ram_fallback_root` if removable storage disappears or turns read-only (zero crash-loops!).
pub(super) fn open_session_with_fallback(
    preferred_root: &Path,
    on_removable: bool,
    ram_fallback_root: &Path,
) -> io::Result<ActiveSession> {
    match open_session_at_root(preferred_root, on_removable) {
        Ok(sess) => Ok(sess),
        Err(primary_err) if on_removable && preferred_root != ram_fallback_root => {
            eprintln!(
                "GLREC_STORAGE_FALLBACK_RAM: primary={} err={primary_err}",
                preferred_root.display()
            );
            open_session_at_root(ram_fallback_root, false)
        }
        Err(err) => Err(err),
    }
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(path) {
        for ent in rd.flatten() {
            let p = ent.path();
            if let Ok(md) = ent.metadata() {
                if md.is_dir() {
                    total = total.saturating_add(dir_size_bytes(&p));
                } else {
                    total = total.saturating_add(md.len());
                }
            }
        }
    }
    total
}

pub(super) fn prune_oldest_dirs(parent: &Path, quota_bytes: u64, keep_name: Option<&str>) {
    let mut entries: Vec<(String, PathBuf, u64)> = Vec::new();
    let Ok(rd) = fs::read_dir(parent) else { return };
    let mut total = 0u64;
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            let name = ent.file_name().to_string_lossy().into_owned();
            let sz = dir_size_bytes(&p);
            total = total.saturating_add(sz);
            entries.push((name, p, sz));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, p, sz) in entries {
        if total <= quota_bytes {
            break;
        }
        if keep_name == Some(name.as_str()) {
            continue;
        }
        if fs::remove_dir_all(&p).is_ok() {
            total = total.saturating_sub(sz);
            eprintln!("GLREC_PRUNED: {} ({} KB)", p.display(), sz / 1024);
        }
    }
}

fn next_boot_id(sessions_dir: &Path) -> String {
    let mut max_seq = 0u32;
    if let Ok(rd) = fs::read_dir(sessions_dir) {
        for ent in rd.flatten() {
            let n = ent.file_name().to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix("boot-")
                && let Some(num_str) = rest.split('-').next()
                && let Ok(v) = num_str.parse::<u32>()
            {
                max_seq = max_seq.max(v);
            }
        }
    }
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("boot-{:05}-{}", max_seq + 1, epoch)
}

#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Fail-closed verifier for Greenlight OS multi-stream initramfs and Two-Stage rootfs.tar."""

from __future__ import annotations

import hashlib
import io
import json
import pathlib
import re
import subprocess
import sys
import tarfile

from cpio_rootfs import iter_cpio_entries, normalize_rel_path, sha256_bytes

DRI_HARDLINK_PAIR = (
    "usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so",
    "usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so",
)


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def scan_cpio_targets(
    cpio_bytes: bytes,
    start_idx: int,
    targets: set[str],
    results: dict[str, list[tuple[int, str, int, str]]],
) -> int:
    max_idx = start_idx
    for stream_idx, _ino, mode, _nlink, _dmaj, _dmin, raw_name, data in iter_cpio_entries(
        cpio_bytes, start_idx
    ):
        if stream_idx >= max_idx:
            max_idx = stream_idx + 1
        norm = normalize_rel_path(raw_name)
        if norm in targets:
            results[norm].append((stream_idx, oct(mode), len(data), sha256_bytes(data)))
    return max_idx


def verify_bundle(
    base_tar: str,
    cprxd_tar: str,
    guest_bin: str,
    live_usb_dir: str,
    receipt_json: str,
    expect_diag: bool = False,
) -> int:
    usb = pathlib.Path(live_usb_dir)
    final_ir = usb / "guest-initramfs-hw11-fastboot.cpio.zst"
    rootfs_tar = usb / "rootfs.tar"
    boot_toml = usb / "cmu-boot.toml"
    sums_file = usb / "SHA256SUMS"

    # 1. Expected base initramfs zstd length & exact SHA-256 of bin/mzdd, usr/bin/mzdctl, drive-diag.sh
    base_raw = subprocess.check_output(["zstd", "-dc", base_tar])
    base_ir_zst: bytes | None = None
    with tarfile.open(fileobj=io.BytesIO(base_raw), mode="r:") as tf:
        for member in tf.getmembers():
            if member.isfile() and normalize_rel_path(member.name).endswith(
                "initramfs/initramfs-hw11-fastboot.cpio.zst"
            ):
                fobj = tf.extractfile(member)
                if fobj is not None:
                    base_ir_zst = fobj.read()
                break
    if base_ir_zst is None:
        raise RuntimeError(f"initramfs-hw11-fastboot.cpio.zst missing from {base_tar}")

    base_targets = {"bin/mzdd", "usr/bin/mzdctl", "etc/mzd/init/drive-diag.sh"}
    base_found: dict[str, list[tuple[int, str, int, str]]] = {t: [] for t in base_targets}
    base_cpio = subprocess.check_output(["zstd", "-dc"], input=base_ir_zst)
    scan_cpio_targets(base_cpio, 0, base_targets, base_found)
    expected: dict[str, str] = {}
    for target in sorted(base_targets):
        if len(base_found[target]) != 1:
            raise RuntimeError(f"Expected exactly 1 {target} in base initramfs, got {base_found[target]}")
        expected[target] = base_found[target][0][3]

    # 2. Expected usr/bin/cprxd & etc/mzd/services.d/cprxd.sh SHA-256 from cprxd layer tarball
    cprxd_raw = subprocess.check_output(["zstd", "-dc", cprxd_tar])
    cprxd_sha: str | None = None
    cprxd_svc_sha: str | None = None
    with tarfile.open(fileobj=io.BytesIO(cprxd_raw), mode="r:") as tf:
        for member in tf.getmembers():
            if not member.isfile():
                continue
            norm = normalize_rel_path(member.name)
            if norm == "usr/bin/cprxd":
                fobj = tf.extractfile(member)
                if fobj is not None:
                    cprxd_sha = sha256_bytes(fobj.read())
            elif norm == "etc/mzd/services.d/cprxd.sh":
                fobj = tf.extractfile(member)
                if fobj is not None:
                    svc_bytes = fobj.read()
                    if not svc_bytes:
                        raise RuntimeError(f"etc/mzd/services.d/cprxd.sh is empty in {cprxd_tar}")
                    cprxd_svc_sha = sha256_bytes(svc_bytes)
    if cprxd_sha is None:
        raise RuntimeError(f"usr/bin/cprxd missing from {cprxd_tar}")
    if cprxd_svc_sha is None:
        raise RuntimeError(f"etc/mzd/services.d/cprxd.sh missing from {cprxd_tar}")
    expected["usr/bin/cprxd"] = cprxd_sha
    expected["etc/mzd/services.d/cprxd.sh"] = cprxd_svc_sha

    # 3. Expected bin/mzd-guest SHA-256 = built greenlightd-armhf
    expected["bin/mzd-guest"] = sha256_bytes(pathlib.Path(guest_bin).read_bytes())

    # 4. Scan ALL concatenated streams in final guest-initramfs-hw11-fastboot.cpio.zst
    blob = final_ir.read_bytes()
    all_targets = set(expected.keys())
    found: dict[str, list[tuple[int, str, int, str]]] = {t: [] for t in all_targets}
    lead_cpio = subprocess.check_output(["zstd", "-dc"], input=blob[: len(base_ir_zst)])
    next_idx = scan_cpio_targets(lead_cpio, 0, all_targets, found)
    ov_start = (len(base_ir_zst) + 3) & ~3
    if ov_start < len(blob):
        scan_cpio_targets(blob[ov_start:], next_idx, all_targets, found)

    print(f"=== Multi-Stream Initramfs Verification ({len(expected)}/{len(expected)}, 0 Duplicates) ===")
    verified: dict[str, str] = {}
    for key in sorted(expected.keys()):
        hits = found[key]
        if len(hits) != 1:
            raise RuntimeError(f"Expected EXACTLY 1 occurrence of {key} across all CPIO streams, got {hits}")
        s_idx, mode_oct, sz, got_sha = hits[0]
        if got_sha != expected[key]:
            raise RuntimeError(f"SHA mismatch for {key} in initramfs: got {got_sha}, expected {expected[key]}")
        verified[key] = got_sha
        print(f"  [PASS] initramfs {key:28s} stream={s_idx} mode={mode_oct} bytes={sz:>9d} sha256={got_sha}")

    # 5. Verify rootfs.tar presence, cmu-boot.toml [sha256].rootfs_tar, SHA256SUMS, hardlinks, and all 6 targets
    if not rootfs_tar.is_file() or rootfs_tar.stat().st_size == 0:
        raise RuntimeError(f"rootfs.tar missing or empty in {live_usb_dir}")
    rf_sha = sha256_file(rootfs_tar)

    toml_text = boot_toml.read_text(encoding="utf-8")
    m_toml = re.search(r'^rootfs_tar\s*=\s*"([0-9a-f]{64})"\s*$', toml_text, re.M)
    if not m_toml or m_toml.group(1) != rf_sha:
        got = m_toml.group(1) if m_toml else None
        raise RuntimeError(f"cmu-boot.toml [sha256].rootfs_tar mismatch (got {got!r}, actual {rf_sha})")

    sums_text = sums_file.read_text(encoding="utf-8")
    if f"{rf_sha}  rootfs.tar" not in sums_text.splitlines():
        raise RuntimeError(f"rootfs.tar ({rf_sha}) missing from SHA256SUMS")

    rf_found: dict[str, list[tuple[str, int, str]]] = {t: [] for t in all_targets}
    seen_reg: dict[str, tuple[int, str]] = {}
    dri_kinds: dict[str, str] = {}
    sh_ok = False
    hardlink_count = 0

    with tarfile.open(rootfs_tar, mode="r:") as tf:
        for member in tf.getmembers():
            norm = normalize_rel_path(member.name)
            if not norm:
                continue
            if norm == "bin/sh" and (member.issym() or (member.isfile() and member.size > 0)):
                sh_ok = True
            if member.isfile():
                fobj = tf.extractfile(member)
                if fobj is None:
                    raise RuntimeError(f"Failed to read regular entry {norm!r} in rootfs.tar")
                data = fobj.read()
                d_sha = sha256_bytes(data)
                seen_reg[norm] = (len(data), d_sha)
                if norm in DRI_HARDLINK_PAIR:
                    dri_kinds[norm] = "reg"
                if norm in rf_found:
                    rf_found[norm].append((oct(member.mode), len(data), d_sha))
            elif member.islnk():
                hardlink_count += 1
                if member.size != 0:
                    raise RuntimeError(f"rootfs.tar hardlink {norm!r} has non-zero size {member.size}")
                tgt = normalize_rel_path(member.linkname)
                if tgt not in seen_reg:
                    raise RuntimeError(
                        f"rootfs.tar hardlink {norm!r} -> {tgt!r} references unseen/non-regular target"
                    )
                if norm in DRI_HARDLINK_PAIR:
                    dri_kinds[norm] = f"lnk->{tgt}"
                if norm in rf_found:
                    sz, d_sha = seen_reg[tgt]
                    rf_found[norm].append((oct(member.mode), sz, d_sha))

    if not sh_ok:
        raise RuntimeError("rootfs.tar sanity failed: bin/sh missing or empty")

    # Verify Mesa DRI pair stays hardlinked (prevents +7.08 MiB duplicate copy regression)
    if all(p in dri_kinds for p in DRI_HARDLINK_PAIR):
        if dri_kinds[DRI_HARDLINK_PAIR[0]] == "reg" and dri_kinds[DRI_HARDLINK_PAIR[1]] == "reg":
            raise RuntimeError(
                f"Mesa DRI hardlink broken in rootfs.tar (both emitted as full regular files): {dri_kinds}"
            )

    print(
        f"=== Two-Stage rootfs.tar Verification ({len(expected)}/{len(expected)}, "
        f"0 Duplicates, hardlinks={hardlink_count}, bytes={rootfs_tar.stat().st_size}, sha256={rf_sha}) ==="
    )
    for key in sorted(expected.keys()):
        hits = rf_found[key]
        if len(hits) != 1:
            raise RuntimeError(f"Expected EXACTLY 1 occurrence of {key} in rootfs.tar, got {hits}")
        mode_oct, sz, got_sha = hits[0]
        if got_sha != expected[key]:
            raise RuntimeError(f"SHA mismatch for {key} in rootfs.tar: got {got_sha}, expected {expected[key]}")
        print(f"  [PASS] rootfs.tar {key:27s} mode={mode_oct} bytes={sz:>9d} sha256={got_sha}")
    if all(p in dri_kinds for p in DRI_HARDLINK_PAIR):
        print(
            f"  [PASS] rootfs.tar DRI hardlink preserved: "
            f"{DRI_HARDLINK_PAIR[0]} ({dri_kinds[DRI_HARDLINK_PAIR[0]]}), "
            f"{DRI_HARDLINK_PAIR[1]} ({dri_kinds[DRI_HARDLINK_PAIR[1]]})"
        )

    verified["rootfs.tar"] = rf_sha

    diag_sentinel = usb / "MZD_DRIVE_DIAG"
    if expect_diag:
        if diag_sentinel.is_symlink() or not diag_sentinel.is_file():
            raise RuntimeError(f"Expected regular file MZD_DRIVE_DIAG in {live_usb_dir}")
        if diag_sentinel.stat().st_size != 0:
            raise RuntimeError(
                f"Expected empty (0-byte) MZD_DRIVE_DIAG in {live_usb_dir}, got {diag_sentinel.stat().st_size} bytes"
            )
        diag_sha = sha256_file(diag_sentinel)
        verified["MZD_DRIVE_DIAG"] = diag_sha
        print(f"  [PASS] Live-USB diag sentinel armed: MZD_DRIVE_DIAG bytes=0 sha256={diag_sha}")
    elif diag_sentinel.exists() or diag_sentinel.is_symlink():
        raise RuntimeError(
            f"Unexpected MZD_DRIVE_DIAG present in non-diag Live-USB directory {live_usb_dir}"
        )

    if receipt_json:
        pathlib.Path(receipt_json).write_text(json.dumps(verified, indent=2, sort_keys=True) + "\n")
    return 0


def main(argv: list[str]) -> int:
    expect_diag = False
    pos: list[str] = []
    for arg in argv[1:]:
        if arg == "--expect-diag":
            expect_diag = True
        else:
            pos.append(arg)
    if len(pos) != 5:
        raise SystemExit(
            "Usage: verify_bundle.py <base_tar> <cprxd_tar> <guest_bin> <live_usb_dir> <receipt_json> [--expect-diag]"
        )
    return verify_bundle(*pos, expect_diag=expect_diag)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

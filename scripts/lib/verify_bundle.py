#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Fail-closed verifier for Greenlight OS unified multi-frame initramfs and legacy rootfs.tar."""

from __future__ import annotations

import hashlib
import io
import json
import pathlib
import re
import stat
import subprocess
import sys
import tarfile

from cpio_rootfs import (
    decompress_initramfs_streams,
    iter_cpio_entries,
    load_base_initramfs,
    normalize_rel_path,
    sha256_bytes,
)

DRI_HARDLINK_PAIR = (
    "usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so",
    "usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so",
)


def parse_sha256_section(toml_text: str) -> dict[str, str]:
    """Parse key = \"...\" entries strictly inside the [sha256] TOML table."""
    in_sha256 = False
    entries: dict[str, str] = {}
    for raw_line in toml_text.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("[") and line.endswith("]"):
            in_sha256 = line == "[sha256]"
            continue
        if in_sha256:
            match = re.match(r'^([A-Za-z0-9_]+)\s*=\s*"([^"]*)"$', line)
            if match:
                entries[match.group(1)] = match.group(2)
    return entries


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
    dri_entries: dict[str, list[tuple[int, int, int, int, int, int, int]]] | None = None,
    sh_state: list[bool] | None = None,
    inode_payload_sizes: dict[tuple[int, int, int, int], list[int]] | None = None,
) -> int:
    max_idx = start_idx
    for stream_idx, ino, mode, nlink, dmaj, dmin, raw_name, data in iter_cpio_entries(
        cpio_bytes, start_idx
    ):
        if stream_idx >= max_idx:
            max_idx = stream_idx + 1
        norm = normalize_rel_path(raw_name)
        ftype = stat.S_IFMT(mode)
        if sh_state is not None and norm == "bin/sh":
            if ftype == stat.S_IFLNK or (ftype == stat.S_IFREG and len(data) > 0):
                sh_state[0] = True
        if inode_payload_sizes is not None and ftype == stat.S_IFREG and nlink >= 2:
            inode_payload_sizes.setdefault((stream_idx, dmaj, dmin, ino), []).append(len(data))
        if dri_entries is not None and norm in DRI_HARDLINK_PAIR:
            dri_entries[norm].append((stream_idx, ftype, dmaj, dmin, ino, nlink, len(data)))
        if norm in targets:
            results[norm].append((stream_idx, oct(mode), len(data), sha256_bytes(data)))
    return max_idx


def verify_cpio_dri_hardlink(
    dri_entries: dict[str, list[tuple[int, int, int, int, int, int, int]]],
    inode_payload_sizes: dict[tuple[int, int, int, int], list[int]] | None = None,
) -> str | None:
    """Verify Mesa DRI pair is deduplicated (1-inode CPIO hardlink or symlink) inside initramfs."""
    if not all(dri_entries.get(p) for p in DRI_HARDLINK_PAIR):
        return None
    p0, p1 = DRI_HARDLINK_PAIR
    e0 = dri_entries[p0][-1]
    e1 = dri_entries[p1][-1]
    s0, ft0, maj0, min0, ino0, nlink0, sz0 = e0
    s1, ft1, maj1, min1, ino1, nlink1, sz1 = e1
    if ft0 == stat.S_IFREG and ft1 == stat.S_IFREG:
        hkey = (s0, maj0, min0, ino0)
        if hkey != (s1, maj1, min1, ino1) or nlink0 < 2 or nlink1 < 2:
            raise RuntimeError(
                f"Mesa DRI hardlink broken in initramfs (distinct inodes/nlink): {p0}={e0}, {p1}={e1}"
            )
        group_sizes = (
            inode_payload_sizes.get(hkey, [sz0, sz1])
            if inode_payload_sizes is not None
            else [sz0, sz1]
        )
        non_empty = sum(1 for sz in group_sizes if sz > 0)
        if non_empty != 1:
            raise RuntimeError(
                f"Mesa DRI hardlink payload invalid in initramfs (expected 1 non-empty copy across "
                f"{len(group_sizes)} hardlink member(s)): group_sizes={group_sizes}, {p0}={sz0}B, {p1}={sz1}B"
            )
        payload_sz = max(group_sizes)
        return (
            f"1-inode hardlink stream={s0} ino={ino0} nlink={nlink0} "
            f"members={len(group_sizes)} payload={payload_sz}B ({p0}={sz0}B, {p1}={sz1}B)"
        )
    if {ft0, ft1} == {stat.S_IFREG, stat.S_IFLNK}:
        reg_sz = sz0 if ft0 == stat.S_IFREG else sz1
        if reg_sz <= 0:
            raise RuntimeError(f"Mesa DRI symlink pair has empty regular target: {p0}={e0}, {p1}={e1}")
        return f"symlink-dedup ({p0}={sz0}B, {p1}={sz1}B)"
    raise RuntimeError(f"Unexpected Mesa DRI entry types in initramfs: {p0}={e0}, {p1}={e1}")


def verify_bundle(
    base_tar: str,
    cprxd_tar: str,
    guest_bin: str,
    live_usb_dir: str,
    receipt_json: str,
    expect_diag: bool = False,
    expect_mode: str = "auto",
) -> int:
    if expect_mode not in ("auto", "unified", "legacy"):
        raise RuntimeError(f"Invalid --expect-mode {expect_mode!r} (expected auto|unified|legacy)")
    usb = pathlib.Path(live_usb_dir)
    rootfs_tar = usb / "rootfs.tar"
    boot_rootfs_tar = usb / "boot" / "rootfs.tar"
    boot_toml = usb / "cmu-boot.toml"
    sums_file = usb / "SHA256SUMS"

    # 1. Expected base initramfs bytes & exact SHA-256 of bin/mzdd, usr/bin/mzdctl, drive-diag.sh
    base_ir_rel, base_ir_zst = load_base_initramfs(base_tar)
    final_ir = usb / f"guest-{pathlib.PurePosixPath(base_ir_rel).name}"

    base_targets = {"bin/mzdd", "usr/bin/mzdctl", "etc/mzd/init/drive-diag.sh"}
    base_found: dict[str, list[tuple[int, str, int, str]]] = {t: [] for t in base_targets}
    _base_layout, base_cpio_chunks = decompress_initramfs_streams(base_ir_zst, base_ir_zst)
    base_idx = 0
    for chunk in base_cpio_chunks:
        base_idx = scan_cpio_targets(chunk, base_idx, base_targets, base_found)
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

    # 4. Scan ALL concatenated streams in final guest initramfs
    if final_ir.is_symlink() or not final_ir.is_file() or final_ir.stat().st_size == 0:
        raise RuntimeError(f"{final_ir.name} missing or empty in {live_usb_dir}")
    ir_sha = sha256_file(final_ir)
    toml_text = boot_toml.read_text(encoding="utf-8")
    sha256_table = parse_sha256_section(toml_text)
    sums_text = sums_file.read_text(encoding="utf-8")
    sums_lines = sums_text.splitlines()

    toml_ir_sha = sha256_table.get("initramfs")
    if toml_ir_sha != ir_sha:
        raise RuntimeError(
            f"cmu-boot.toml [sha256].initramfs mismatch (got {toml_ir_sha!r}, actual {ir_sha})"
        )
    if f"{ir_sha}  {final_ir.name}" not in sums_lines:
        raise RuntimeError(f"{final_ir.name} ({ir_sha}) missing from SHA256SUMS")

    blob = final_ir.read_bytes()
    all_targets = set(expected.keys())
    found: dict[str, list[tuple[int, str, int, str]]] = {t: [] for t in all_targets}
    ir_dri: dict[str, list[tuple[int, int, int, int, int, int, int]]] = {
        p: [] for p in DRI_HARDLINK_PAIR
    }
    ir_inodes: dict[tuple[int, int, int, int], list[int]] = {}
    ir_sh_state = [False]
    ir_layout, cpio_chunks = decompress_initramfs_streams(blob, base_ir_zst)
    next_idx = 0
    for chunk in cpio_chunks:
        next_idx = scan_cpio_targets(
            chunk, next_idx, all_targets, found, ir_dri, ir_sh_state, ir_inodes
        )

    if not ir_sh_state[0]:
        raise RuntimeError("Initramfs sanity failed: bin/sh missing or empty")
    ir_dri_desc = verify_cpio_dri_hardlink(ir_dri, ir_inodes)

    print(
        f"=== Multi-Stream Initramfs Verification ({len(expected)}/{len(expected)}, "
        f"0 Duplicates, layout={ir_layout}, bytes={len(blob)}, sha256={ir_sha}) ==="
    )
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
    if ir_dri_desc is not None:
        print(f"  [PASS] initramfs DRI hardlink preserved: {ir_dri_desc}")
    verified[final_ir.name] = ir_sha

    # 5. Mode-aware Two-Stage rootfs verification (unified multi-frame cpio.zst vs legacy rootfs.tar)
    has_rootfs_tar = rootfs_tar.exists() or rootfs_tar.is_symlink()
    has_boot_rootfs_tar = boot_rootfs_tar.exists() or boot_rootfs_tar.is_symlink()
    eff_mode = (
        ("legacy" if (has_rootfs_tar or has_boot_rootfs_tar) else "unified")
        if expect_mode == "auto"
        else expect_mode
    )

    if eff_mode == "unified":
        if has_rootfs_tar or has_boot_rootfs_tar:
            raise RuntimeError(
                f"Unified bundle must not contain legacy rootfs.tar or boot/rootfs.tar in {live_usb_dir}"
            )
        if "rootfs_tar" in sha256_table:
            raise RuntimeError("Unified bundle cmu-boot.toml must not declare [sha256].rootfs_tar")
        if any(
            line.split()[-1] in ("rootfs.tar", "boot/rootfs.tar")
            for line in sums_lines
            if line.strip()
        ):
            raise RuntimeError("Unified bundle SHA256SUMS must not reference rootfs.tar")
        if ir_layout not in ("zstd-multiframe", "raw-cpio"):
            raise RuntimeError(
                f"Unified bundle requires zero-gap multi-frame Zstd or raw CPIO initramfs, got {ir_layout!r}"
            )
        print(
            f"=== Unified Two-Stage Bundle Verification (no rootfs.tar, layout={ir_layout}, "
            f"initramfs={len(blob)}B) ==="
        )
    else:
        if rootfs_tar.is_symlink() or not rootfs_tar.is_file() or rootfs_tar.stat().st_size == 0:
            raise RuntimeError(f"rootfs.tar missing or empty in {live_usb_dir}")
        rf_sha = sha256_file(rootfs_tar)

        toml_rf_sha = sha256_table.get("rootfs_tar")
        if toml_rf_sha != rf_sha:
            raise RuntimeError(
                f"cmu-boot.toml [sha256].rootfs_tar mismatch (got {toml_rf_sha!r}, actual {rf_sha})"
            )

        if f"{rf_sha}  rootfs.tar" not in sums_lines:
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
    expect_mode = "auto"
    pos: list[str] = []
    i = 1
    while i < len(argv):
        arg = argv[i]
        if arg == "--expect-diag":
            expect_diag = True
            i += 1
        elif arg == "--expect-mode":
            if i + 1 >= len(argv):
                raise SystemExit("--expect-mode requires a value (auto|unified|legacy)")
            expect_mode = argv[i + 1]
            i += 2
        else:
            pos.append(arg)
            i += 1
    if len(pos) != 5:
        raise SystemExit(
            "Usage: verify_bundle.py <base_tar> <cprxd_tar> <guest_bin> <live_usb_dir> "
            "<receipt_json> [--expect-mode auto|unified|legacy] [--expect-diag]"
        )
    return verify_bundle(*pos, expect_diag=expect_diag, expect_mode=expect_mode)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic SVR4 newc CPIO patcher and hardlink-preserving rootfs.tar builder."""

from __future__ import annotations

import hashlib
import io
import json
import os
import pathlib
import re
import stat
import subprocess
import sys
import tarfile
from typing import Iterator

CPIO_MAGICS = (b"070701", b"070702")
SPECIAL_FTYPES = (stat.S_IFCHR, stat.S_IFBLK, stat.S_IFIFO, stat.S_IFSOCK)
USTAR_MAX_MTIME = 0o77777777777  # Max 11-octal-digit POSIX USTAR mtime
_EPOCH_RE = re.compile(r"-?[0-9]+")


def resolve_source_date_epoch(raw_epoch: str | None = None) -> int:
    """Return deterministic non-negative USTAR-safe mtime from SOURCE_DATE_EPOCH."""
    value = os.environ.get("SOURCE_DATE_EPOCH") if raw_epoch is None else raw_epoch
    if value is None:
        return 0
    stripped = value.strip()
    if not _EPOCH_RE.fullmatch(stripped):
        return 0
    return max(0, min(USTAR_MAX_MTIME, int(stripped)))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def normalize_rel_path(raw_name: str) -> str:
    norm = raw_name
    while norm.startswith("./"):
        norm = norm[2:]
    while norm.startswith("/"):
        norm = norm[1:]
    if not norm or norm == ".":
        return ""
    if "\x00" in norm or "\\" in norm:
        raise RuntimeError(f"Unsafe archive path containing NUL or backslash: {raw_name!r}")
    parts = pathlib.PurePosixPath(norm).parts
    if not parts or any(p in ("", ".", "..", "/") for p in parts):
        raise RuntimeError(f"Unsafe archive path traversal segment: {raw_name!r}")
    return "/".join(parts)


def iter_cpio_entries(
    cpio_bytes: bytes,
    start_stream_idx: int = 0,
) -> Iterator[tuple[int, int, int, int, int, int, str, bytes]]:
    """Yield (stream_idx, ino, mode, nlink, devmaj, devmin, name, data) for all concatenated newc streams."""
    pos, total = 0, len(cpio_bytes)
    stream_idx = start_stream_idx
    while pos < total:
        while pos < total and cpio_bytes[pos] == 0:
            pos += 1
        if pos >= total:
            break
        stream_base = pos
        if pos + 110 > total:
            raise RuntimeError(
                f"Truncated CPIO header at offset {pos} ({total - pos} bytes remaining)"
            )
        if cpio_bytes[pos : pos + 6] not in CPIO_MAGICS:
            raise RuntimeError(
                f"Unexpected CPIO magic at offset {pos}: {cpio_bytes[pos : pos + 6]!r}"
            )
        saw_trailer = False
        while pos < total:
            if pos + 110 > total:
                raise RuntimeError(
                    f"Truncated CPIO entry header at offset {pos} ({total - pos} bytes remaining)"
                )
            hdr = cpio_bytes[pos : pos + 110]
            if hdr[0:6] not in CPIO_MAGICS:
                raise RuntimeError(f"Bad CPIO entry magic at offset {pos}: {hdr[0:6]!r}")
            ino = int(hdr[6:14], 16)
            mode = int(hdr[14:22], 16)
            nlink = int(hdr[38:46], 16)
            filesize = int(hdr[54:62], 16)
            devmaj = int(hdr[62:70], 16)
            devmin = int(hdr[70:78], 16)
            namesize = int(hdr[94:102], 16)
            name_start = pos + 110
            if namesize < 1 or name_start + namesize > total:
                raise RuntimeError(
                    f"Invalid or truncated CPIO namesize={namesize} at offset {pos}"
                )
            if cpio_bytes[name_start + namesize - 1] != 0:
                raise RuntimeError(f"Unterminated CPIO entry name at offset {pos}")
            name = cpio_bytes[name_start : name_start + namesize - 1].decode(
                "utf-8", "surrogateescape"
            )
            data_start = stream_base + (((name_start - stream_base) + namesize + 3) & ~3)
            data_end = data_start + filesize
            next_pos = stream_base + (((data_end - stream_base) + 3) & ~3)
            if data_start > total or data_end > total or next_pos > total:
                raise RuntimeError(f"Truncated CPIO entry {name!r} at offset {pos}")
            pos = next_pos
            if name == "TRAILER!!!":
                saw_trailer = True
                stream_idx += 1
                break
            yield (
                stream_idx,
                ino,
                mode,
                nlink,
                devmaj,
                devmin,
                name,
                cpio_bytes[data_start:data_end],
            )
        if not saw_trailer:
            raise RuntimeError(
                f"Truncated CPIO stream starting at offset {stream_base}: missing TRAILER!!!"
            )


def patch_newc_cpio(raw: bytes, replacements: dict[str, bytes]) -> bytes:
    """Replace exact file entries in an SVR4 newc CPIO stream byte-for-byte elsewhere."""
    out = bytearray()
    pos, total = 0, len(raw)
    seen = {k: 0 for k in replacements}
    while pos < total:
        pad_start = pos
        while pos < total and raw[pos] == 0:
            pos += 1
        if pos >= total:
            out.extend(raw[pad_start:total])
            break
        if pos > pad_start:
            out.extend(raw[pad_start:pos])
        stream_base = pos
        if pos + 110 > total:
            raise RuntimeError(
                f"Truncated CPIO header at offset {pos} ({total - pos} bytes remaining)"
            )
        if raw[pos : pos + 6] not in CPIO_MAGICS:
            raise RuntimeError(f"Unexpected CPIO magic {raw[pos : pos + 6]!r} at offset {pos}")
        saw_trailer = False
        while pos < total:
            if pos + 110 > total:
                raise RuntimeError(
                    f"Truncated CPIO entry header at offset {pos} ({total - pos} bytes remaining)"
                )
            hdr = raw[pos : pos + 110]
            if hdr[0:6] not in CPIO_MAGICS:
                raise RuntimeError(f"Bad CPIO entry magic {hdr[0:6]!r} at offset {pos}")
            filesize = int(hdr[54:62], 16)
            namesize = int(hdr[94:102], 16)
            name_start = pos + 110
            if namesize < 1 or name_start + namesize > total:
                raise RuntimeError(
                    f"Invalid or truncated CPIO namesize={namesize} at offset {pos}"
                )
            name_raw = raw[name_start : name_start + namesize]
            if name_raw[-1] != 0:
                raise RuntimeError(f"Unterminated CPIO entry name at offset {pos}")
            name = name_raw[:-1].decode("utf-8", "surrogateescape")
            data_start = stream_base + (((name_start - stream_base) + namesize + 3) & ~3)
            data_end = data_start + filesize
            next_pos = stream_base + (((data_end - stream_base) + 3) & ~3)
            if data_start > total or data_end > total or next_pos > total:
                raise RuntimeError(f"Truncated CPIO entry {name!r} at offset {pos}")
            norm = normalize_rel_path(name) if name != "TRAILER!!!" else ""
            if norm in replacements:
                seen[norm] += 1
                new_data = replacements[norm]
                new_hdr = bytearray(hdr)
                new_hdr[0:6] = b"070701"
                new_hdr[54:62] = f"{len(new_data):08x}".encode("ascii")
                new_hdr[102:110] = b"00000000"
                out.extend(new_hdr)
                out.extend(name_raw)
                npad = (-(110 + namesize)) & 3
                if npad:
                    out.extend(b"\x00" * npad)
                out.extend(new_data)
                dpad = (-len(new_data)) & 3
                if dpad:
                    out.extend(b"\x00" * dpad)
            else:
                out.extend(raw[pos:next_pos])
            pos = next_pos
            if name == "TRAILER!!!":
                saw_trailer = True
                break
        if not saw_trailer:
            raise RuntimeError(
                f"Truncated CPIO stream starting at offset {stream_base}: missing TRAILER!!!"
            )
    for key, count in seen.items():
        if count != 1:
            raise RuntimeError(f"Expected exactly 1 CPIO match for {key!r}, got {count}")
    return bytes(out)


def cmd_patch_base(argv: list[str]) -> int:
    if len(argv) not in (4, 5):
        raise SystemExit(
            "Usage: cpio_rootfs.py patch-base <orig_base> <out_base> <mzdd> <mzdctl> [drive_diag]"
        )
    orig_base, out_base, mzdd_p, mzdctl_p = argv[:4]
    diag_p = argv[4] if len(argv) == 5 else ""

    repl = {
        "bin/mzdd": pathlib.Path(mzdd_p).read_bytes(),
        "usr/bin/mzdctl": pathlib.Path(mzdctl_p).read_bytes(),
    }
    if diag_p:
        repl["etc/mzd/init/drive-diag.sh"] = pathlib.Path(diag_p).read_bytes()

    raw_tar = subprocess.check_output(["zstd", "-dc", orig_base])
    files: dict[str, tuple[int, bytes]] = {}
    prefix: str | None = None
    with tarfile.open(fileobj=io.BytesIO(raw_tar), mode="r:") as tf:
        for member in tf.getmembers():
            if not member.isfile():
                continue
            parts = normalize_rel_path(member.name).split("/", 1)
            if len(parts) != 2:
                raise RuntimeError(f"Unexpected tar member {member.name!r}")
            prefix = parts[0] if prefix is None else prefix
            if prefix != parts[0]:
                raise RuntimeError(f"Mixed prefixes in base tarball: {prefix!r} vs {parts[0]!r}")
            fobj = tf.extractfile(member)
            if fobj is None:
                raise RuntimeError(f"Failed to read {member.name!r}")
            files[parts[1]] = (member.mode, fobj.read())

    if prefix is None:
        raise RuntimeError(f"Base tarball {orig_base} contained no regular files")

    ir_key = "initramfs/initramfs-hw11-fastboot.cpio.zst"
    orig_ir_cpio = subprocess.check_output(["zstd", "-dc"], input=files[ir_key][1])
    patched_ir_cpio = patch_newc_cpio(orig_ir_cpio, repl)
    patched_ir_zst = subprocess.check_output(
        ["zstd", "-19", "-T1", "-q", "-c"],
        input=patched_ir_cpio,
    )
    files[ir_key] = (0o644, patched_ir_zst)

    manifest = json.loads(files["manifest.json"][1].decode("utf-8"))
    manifest["components"]["initramfs"]["bytes"] = len(patched_ir_zst)
    manifest["components"]["initramfs"]["sha256"] = sha256_bytes(patched_ir_zst)
    files["manifest.json"] = (
        0o644,
        (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8"),
    )
    files["SHA256SUMS"] = (
        0o644,
        "".join(
            f"{sha256_bytes(files[k][1])}  {k}\n" for k in sorted(files) if k != "SHA256SUMS"
        ).encode("utf-8"),
    )

    tar_mtime = resolve_source_date_epoch()
    tar_buf = io.BytesIO()
    with tarfile.open(fileobj=tar_buf, mode="w:", format=tarfile.USTAR_FORMAT) as tf:
        dirs = {prefix}
        for rel in files:
            cur = (pathlib.PurePosixPath(prefix) / rel).parent
            while str(cur) not in (".", "/"):
                dirs.add(str(cur))
                cur = cur.parent
        for d in sorted(dirs):
            ti = tarfile.TarInfo(name=d)
            ti.type = tarfile.DIRTYPE
            ti.mode = 0o755
            ti.uid = ti.gid = 0
            ti.uname = ti.gname = "root"
            ti.mtime = tar_mtime
            tf.addfile(ti)
        for rel in sorted(files):
            mode, data = files[rel]
            ti = tarfile.TarInfo(name=f"{prefix}/{rel}")
            ti.type = tarfile.REGTYPE
            ti.mode = mode
            ti.size = len(data)
            ti.uid = ti.gid = 0
            ti.uname = ti.gname = "root"
            ti.mtime = tar_mtime
            tf.addfile(ti, io.BytesIO(data))

    subprocess.run(
        ["zstd", "-19", "-T1", "-f", "-q", "-o", out_base],
        input=tar_buf.getvalue(),
        check=True,
    )
    print(f"[PATCHED BASE] {out_base} sha256={sha256_bytes(pathlib.Path(out_base).read_bytes())}")
    return 0


def _fits_ustar(name: str, linkname: str) -> bool:
    try:
        name_b = name.encode("ascii")
        link_b = linkname.encode("ascii")
    except UnicodeEncodeError:
        return False
    if len(link_b) > 100:
        return False
    if len(name_b) <= 100:
        return True
    if len(name_b) > 255:
        return False
    slash = name.rfind("/", 0, 156)
    return slash > 0 and len(name[slash + 1 :].encode("ascii")) <= 100


def cmd_build_rootfs_tar(argv: list[str]) -> int:
    """Build deterministic OS rootfs.tar from merged CPIO streams, preserving TAR LNKTYPE hardlinks."""
    if len(argv) != 3:
        raise SystemExit("Usage: cpio_rootfs.py build-rootfs-tar <base_tar> <final_ir> <out_rootfs_tar>")
    base_tar, final_ir, out_rootfs_tar = argv

    # Resolve exact leading zstd stream byte length from base tarball
    base_raw = subprocess.check_output(["zstd", "-dc", base_tar])
    base_ir_zst_len: int | None = None
    with tarfile.open(fileobj=io.BytesIO(base_raw), mode="r:") as tf:
        for member in tf.getmembers():
            if member.isfile() and normalize_rel_path(member.name).endswith(
                "initramfs/initramfs-hw11-fastboot.cpio.zst"
            ):
                base_ir_zst_len = member.size
                break
    if base_ir_zst_len is None:
        raise RuntimeError(f"initramfs-hw11-fastboot.cpio.zst missing from {base_tar}")

    entries: dict[str, dict[str, object]] = {}
    group_data: dict[int, bytes] = {}
    next_gid = 1

    def ensure_parents(path: str) -> None:
        parts = path.split("/")
        for depth in range(1, len(parts)):
            parent = "/".join(parts[:depth])
            if parent not in entries:
                entries[parent] = {"kind": "dir", "mode": 0o755}

    def prune_descendants(path: str) -> None:
        prefix = f"{path}/"
        for existing in [k for k in entries if k.startswith(prefix)]:
            entries.pop(existing, None)

    def replay_streams(cpio_bytes: bytes, start_stream_idx: int) -> int:
        nonlocal next_gid
        stream_hardlink_gids: dict[tuple[int, int, int, int], int] = {}
        max_stream_idx = start_stream_idx
        for stream_idx, ino, mode, nlink, devmaj, devmin, raw_name, data in iter_cpio_entries(
            cpio_bytes, start_stream_idx
        ):
            if stream_idx >= max_stream_idx:
                max_stream_idx = stream_idx + 1
            norm = normalize_rel_path(raw_name)
            if not norm:
                continue
            ftype = stat.S_IFMT(mode)
            perm = stat.S_IMODE(mode)
            if ftype in SPECIAL_FTYPES:
                # Skip special device/FIFO/socket nodes (TarTreePolicy::OsRootfs; devtmpfs populates /dev)
                continue
            ensure_parents(norm)
            if ftype == stat.S_IFDIR:
                prev = entries.get(norm)
                if prev is not None and prev["kind"] != "dir":
                    entries.pop(norm, None)
                entries[norm] = {"kind": "dir", "mode": perm}
            elif ftype == stat.S_IFLNK:
                prune_descendants(norm)
                target = data.decode("utf-8", "surrogateescape")
                entries[norm] = {"kind": "sym", "mode": 0o777, "target": target}
            elif ftype == stat.S_IFREG:
                prune_descendants(norm)
                if nlink > 1:
                    hkey = (stream_idx, devmaj, devmin, ino)
                    gid = stream_hardlink_gids.get(hkey)
                    if gid is None:
                        gid = next_gid
                        next_gid += 1
                        stream_hardlink_gids[hkey] = gid
                        group_data[gid] = b""
                    if len(data) > 0:
                        group_data[gid] = data
                else:
                    gid = next_gid
                    next_gid += 1
                    group_data[gid] = data
                entries[norm] = {"kind": "reg", "mode": perm, "group": gid}
            else:
                raise RuntimeError(f"Unsupported CPIO entry file type {oct(ftype)} for {norm!r}")
        return max_stream_idx

    blob = pathlib.Path(final_ir).read_bytes()
    lead_cpio = subprocess.check_output(["zstd", "-dc"], input=blob[:base_ir_zst_len])
    next_stream = replay_streams(lead_cpio, 0)
    ov_start = (base_ir_zst_len + 3) & ~3
    if ov_start < len(blob):
        replay_streams(blob[ov_start:], next_stream)

    sorted_paths = sorted(entries.keys())
    if not any(entries[p]["kind"] == "reg" for p in sorted_paths):
        raise RuntimeError("Merged CPIO streams produced zero regular files for rootfs.tar")

    # Select pure POSIX USTAR when all paths & links fit; fall back to PAX only if needed
    use_ustar = True
    primary_preview: dict[int, str] = {}
    for path in sorted_paths:
        ent = entries[path]
        link_str = ""
        if ent["kind"] == "sym":
            link_str = str(ent["target"])
        elif ent["kind"] == "reg":
            gid = int(ent["group"])  # type: ignore[arg-type]
            if gid in primary_preview:
                link_str = primary_preview[gid]
            else:
                primary_preview[gid] = path
        if not _fits_ustar(path, link_str):
            use_ustar = False
            break

    tar_fmt = tarfile.USTAR_FORMAT if use_ustar else tarfile.PAX_FORMAT
    out_path = pathlib.Path(out_rootfs_tar)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = out_path.with_suffix(out_path.suffix + ".tmp")

    tar_mtime = resolve_source_date_epoch()
    emitted_primary: dict[int, str] = {}
    n_dirs = n_regs = n_links = n_syms = 0
    with tarfile.open(tmp_path, mode="w:", format=tar_fmt) as tf:
        for path in sorted_paths:
            ent = entries[path]
            kind = ent["kind"]
            ti = tarfile.TarInfo(name=path)
            ti.uid = 0
            ti.gid = 0
            ti.uname = "root"
            ti.gname = "root"
            ti.mtime = tar_mtime
            if kind == "dir":
                ti.type = tarfile.DIRTYPE
                ti.mode = int(ent["mode"]) & 0o7777  # type: ignore[arg-type]
                ti.size = 0
                tf.addfile(ti)
                n_dirs += 1
            elif kind == "sym":
                ti.type = tarfile.SYMTYPE
                ti.mode = 0o777
                ti.size = 0
                ti.linkname = str(ent["target"])
                tf.addfile(ti)
                n_syms += 1
            elif kind == "reg":
                gid = int(ent["group"])  # type: ignore[arg-type]
                if gid in emitted_primary:
                    ti.type = tarfile.LNKTYPE
                    ti.mode = int(ent["mode"]) & 0o7777  # type: ignore[arg-type]
                    ti.size = 0
                    ti.linkname = emitted_primary[gid]
                    tf.addfile(ti)
                    n_links += 1
                else:
                    payload = group_data[gid]
                    emitted_primary[gid] = path
                    ti.type = tarfile.REGTYPE
                    ti.mode = int(ent["mode"]) & 0o7777  # type: ignore[arg-type]
                    ti.size = len(payload)
                    tf.addfile(ti, io.BytesIO(payload))
                    n_regs += 1

    os.chmod(tmp_path, 0o644)
    tmp_path.replace(out_path)
    sz = out_path.stat().st_size
    rf_sha = hashlib.sha256(out_path.read_bytes()).hexdigest()
    fmt_name = "ustar" if use_ustar else "pax"
    print(
        f"[ROOTFS TAR] {out_path} format={fmt_name} dirs={n_dirs} files={n_regs} "
        f"hardlinks={n_links} symlinks={n_syms} bytes={sz} sha256={rf_sha}"
    )
    return 0


def cmd_extract_cprxd_svc(argv: list[str]) -> int:
    """Extract etc/mzd/services.d/cprxd.sh from a verified cprxd layer tarball."""
    if len(argv) != 2:
        raise SystemExit("Usage: cpio_rootfs.py extract-cprxd-svc <cprxd_layer_tar_zst> <out_path>")
    cprxd_tar, out_path_str = argv
    raw = subprocess.check_output(["zstd", "-dc", cprxd_tar])
    found_bytes: bytes | None = None
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as tf:
        for member in tf.getmembers():
            if member.isfile() and normalize_rel_path(member.name) == "etc/mzd/services.d/cprxd.sh":
                fobj = tf.extractfile(member)
                if fobj is not None:
                    found_bytes = fobj.read()
                break
    if not found_bytes:
        raise RuntimeError(f"etc/mzd/services.d/cprxd.sh missing or empty in {cprxd_tar}")
    out_p = pathlib.Path(out_path_str)
    out_p.parent.mkdir(parents=True, exist_ok=True)
    out_p.write_bytes(found_bytes)
    os.chmod(out_p, 0o755)
    print(f"[CPRXD SVC] extracted {out_p} bytes={len(found_bytes)} sha256={sha256_bytes(found_bytes)}")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        raise SystemExit(
            "Usage: cpio_rootfs.py <patch-base|build-rootfs-tar|extract-cprxd-svc> ..."
        )
    sub = argv[1]
    if sub == "patch-base":
        return cmd_patch_base(argv[2:])
    if sub == "build-rootfs-tar":
        return cmd_build_rootfs_tar(argv[2:])
    if sub == "extract-cprxd-svc":
        return cmd_extract_cprxd_svc(argv[2:])
    raise SystemExit(f"Unknown subcommand: {sub}")


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

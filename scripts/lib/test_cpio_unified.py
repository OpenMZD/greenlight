#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic unit tests for unified multi-frame Zstd initramfs and legacy rootfs.tar flows."""

from __future__ import annotations

import gzip
import io
import json
import os
import pathlib
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

LIB_DIR = pathlib.Path(__file__).resolve().parent
if str(LIB_DIR) not in sys.path:
    sys.path.insert(0, str(LIB_DIR))

import cpio_rootfs  # noqa: E402
import publish_bundle  # noqa: E402
import verify_bundle  # noqa: E402


def _build_newc(entries: list[tuple[str, int, int, int, bytes]]) -> bytes:
    """Build deterministic SVR4 newc CPIO archive from (name, mode, ino, nlink, data) tuples."""
    out = bytearray()
    for name, mode, ino, nlink, data in [*entries, ("TRAILER!!!", 0, 0, 1, b"")]:
        name_b = name.encode("utf-8") + b"\x00"
        hdr = (
            f"070701{ino:08x}{mode:08x}0000000000000000{nlink:08x}00000000"
            f"{len(data):08x}00000000000000000000000000000000{len(name_b):08x}00000000"
        ).encode("ascii")
        assert len(hdr) == 110
        out.extend(hdr)
        out.extend(name_b)
        npad = (-(110 + len(name_b))) & 3
        if npad:
            out.extend(b"\x00" * npad)
        out.extend(data)
        dpad = (-len(data)) & 3
        if dpad:
            out.extend(b"\x00" * dpad)
    return bytes(out)


def _zstd_compress(data: bytes, wlog21: bool = True) -> bytes:
    cmd = ["zstd", "-19", "-T1", "-q", "-c"]
    if wlog21:
        cmd.insert(3, "--zstd=wlog=21")
    return subprocess.check_output(cmd, input=data)


def _write_tar_zst(path: pathlib.Path, members: dict[str, bytes]) -> None:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:", format=tarfile.PAX_FORMAT) as tf:
        for name in sorted(members):
            data = members[name]
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            ti.mode = 0o644
            ti.mtime = 0
            tf.addfile(ti, io.BytesIO(data))
    path.write_bytes(_zstd_compress(buf.getvalue(), wlog21=False))


def _make_base_bundle(
    out_path: pathlib.Path,
    kit_version: str = "0.4.6",
    schema_version: int = 1,
    stage2_payload: bytes | None = b"fake mzd-boot with zstd initramfs frame and unified initramfs archive",
    base_ir_override: bytes | None = None,
    dri_mode: str = "pair",
    ir_rel: str = "initramfs/initramfs-hw11-fastboot.cpio.zst",
    compress_ir: bool = True,
    extra_manifest: dict[str, object] | None = None,
) -> tuple[bytes, dict[str, bytes]]:
    mzdd = b"\x7fELF-mzdd-payload-v1"
    mzdctl = b"\x7fELF-mzdctl-payload-v1"
    diag = b"#!/bin/sh\necho diag\n"
    dri_blob = b"\x7fELF-mesa-dri-shared-object" * 64

    entries: list[tuple[str, int, int, int, bytes]] = [
        ("bin/sh", stat.S_IFLNK | 0o777, 10, 1, b"busybox"),
        ("bin/mzdd", stat.S_IFREG | 0o755, 11, 1, mzdd),
        ("usr/bin/mzdctl", stat.S_IFREG | 0o755, 12, 1, mzdctl),
        ("etc/mzd/init/drive-diag.sh", stat.S_IFREG | 0o755, 13, 1, diag),
    ]
    if dri_mode == "broken":
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so", stat.S_IFREG | 0o755, 20, 1, dri_blob))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so", stat.S_IFREG | 0o755, 21, 1, dri_blob))
    elif dri_mode == "triple":
        # Mesa 25.0 lean staging: 3-way hardlink sorted by LC_ALL=C (payload on last member libdril_dri.so).
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so", stat.S_IFREG | 0o755, 20, 3, b""))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so", stat.S_IFREG | 0o755, 20, 3, b""))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/libdril_dri.so", stat.S_IFREG | 0o755, 20, 3, dri_blob))
    elif dri_mode == "triple-empty":
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so", stat.S_IFREG | 0o755, 20, 3, b""))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so", stat.S_IFREG | 0o755, 20, 3, b""))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/libdril_dri.so", stat.S_IFREG | 0o755, 20, 3, b""))
    else:
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/etnaviv_dri.so", stat.S_IFREG | 0o755, 20, 2, b""))
        entries.append(("usr/lib/arm-linux-gnueabihf/dri/imx-drm_dri.so", stat.S_IFREG | 0o755, 20, 2, dri_blob))

    raw_cpio = _build_newc(entries)
    if base_ir_override is not None:
        base_ir = base_ir_override
    else:
        base_ir = _zstd_compress(raw_cpio) if compress_ir else raw_cpio
    prefix = f"mzd-kit-base-{kit_version}"
    manifest: dict[str, object] = {
        "schema_version": schema_version,
        "kit_version": kit_version,
        "board": "mazda-gen1",
        "components": {
            "initramfs": {
                "path": ir_rel,
                "bytes": len(base_ir),
                "sha256": cpio_rootfs.sha256_bytes(base_ir),
            }
        },
    }
    if extra_manifest:
        manifest.update(extra_manifest)

    members: dict[str, bytes] = {
        f"{prefix}/{ir_rel}": base_ir,
        f"{prefix}/manifest.json": (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8"),
    }
    if stage2_payload is not None:
        s2_cpio = _build_newc([("mzd-boot", stat.S_IFREG | 0o755, 1, 1, stage2_payload)])
        members[f"{prefix}/stage2/stage2-overlay.cpio.gz"] = gzip.compress(s2_cpio, mtime=0)

    _write_tar_zst(out_path, members)
    return base_ir, {
        "bin/mzdd": mzdd,
        "usr/bin/mzdctl": mzdctl,
        "etc/mzd/init/drive-diag.sh": diag,
    }


def _make_cprxd_layer(out_path: pathlib.Path) -> dict[str, bytes]:
    cprxd_bin = b"\x7fELF-cprxd-payload"
    cprxd_svc = b"#!/bin/sh\necho cprxd\n"
    _write_tar_zst(
        out_path,
        {
            "usr/bin/cprxd": cprxd_bin,
            "etc/mzd/services.d/cprxd.sh": cprxd_svc,
        },
    )
    return {
        "usr/bin/cprxd": cprxd_bin,
        "etc/mzd/services.d/cprxd.sh": cprxd_svc,
    }


def _make_overlay_cpio(cprxd_files: dict[str, bytes], guest_bin: bytes) -> bytes:
    layer_cpio = _build_newc(
        [
            ("usr/bin/cprxd", stat.S_IFREG | 0o755, 100, 1, cprxd_files["usr/bin/cprxd"]),
            ("etc/mzd/services.d/cprxd.sh", stat.S_IFREG | 0o755, 101, 1, cprxd_files["etc/mzd/services.d/cprxd.sh"]),
        ]
    )
    guest_cpio = _build_newc([("bin/mzd-guest", stat.S_IFREG | 0o755, 200, 1, guest_bin)])
    pad = (-len(layer_cpio)) & 3
    return layer_cpio + (b"\x00" * pad) + guest_cpio


class UnifiedMultiFrameInitramfsTests(unittest.TestCase):
    def test_probe_base_distinguishes_unified_and_legacy_bases(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)

            legacy_tar = root / "base-0.4.5-legacy.tar.zst"
            _make_base_bundle(
                legacy_tar,
                kit_version="0.4.5",
                stage2_payload=b"legacy option-a2-ffx00 requires rootfs.tar or rootfs/ directory",
            )
            info_legacy = cpio_rootfs.inspect_base_bundle(str(legacy_tar))
            self.assertFalse(info_legacy["unified_capable"])

            dev_tar = root / "base-0.4.5-dev.tar.zst"
            _make_base_bundle(
                dev_tar,
                kit_version="0.4.5",
                stage2_payload=b"option-a2-ffx00 zstd initramfs frame / unified initramfs archive",
            )
            info_dev = cpio_rootfs.inspect_base_bundle(str(dev_tar))
            self.assertTrue(info_dev["unified_capable"])
            self.assertEqual(info_dev["reason"], "stage2-cpio-zst-probe")

            v046_tar = root / "base-0.4.6.tar.zst"
            _make_base_bundle(
                v046_tar,
                kit_version="0.4.6",
                stage2_payload=b"future reworded stage2 binary",
            )
            info_046 = cpio_rootfs.inspect_base_bundle(str(v046_tar))
            self.assertTrue(info_046["unified_capable"])
            self.assertEqual(info_046["reason"], "kit-version-0.4.6")

            gz_tar = root / "base-0.4.6-gzip.tar.zst"
            _make_base_bundle(
                gz_tar,
                kit_version="0.4.6",
                base_ir_override=gzip.compress(_build_newc([("bin/sh", stat.S_IFLNK | 0o777, 1, 1, b"busybox")])),
            )
            info_gz = cpio_rootfs.inspect_base_bundle(str(gz_tar))
            self.assertFalse(info_gz["unified_capable"])
            self.assertEqual(info_gz["reason"], "non-extractable-initramfs")

            no_s2_tar = root / "base-0.4.6-nos2.tar.zst"
            _make_base_bundle(no_s2_tar, kit_version="0.4.6", stage2_payload=None)
            info_nos2 = cpio_rootfs.inspect_base_bundle(str(no_s2_tar))
            self.assertFalse(info_nos2["unified_capable"])
            self.assertEqual(info_nos2["reason"], "no-stage2-overlay")

            opt_out_tar = root / "base-0.4.6-optout.tar.zst"
            _make_base_bundle(
                opt_out_tar,
                kit_version="0.4.6",
                extra_manifest={"unified_initramfs_rootfs": False},
            )
            info_optout = cpio_rootfs.inspect_base_bundle(str(opt_out_tar))
            self.assertFalse(info_optout["unified_capable"])
            self.assertEqual(info_optout["reason"], "manifest-unified-disabled")

    def test_decompress_initramfs_streams_zero_gap_and_legacy_and_rejects_bad_framing(self) -> None:
        base_cpio = _build_newc([("bin/sh", stat.S_IFLNK | 0o777, 1, 1, b"busybox")])
        # Pick payload so compressed base_zst has non-4-byte-aligned length (exercises zero-gap!).
        base_zst = _zstd_compress(base_cpio)
        extra_i = 0
        while len(base_zst) % 4 == 0:
            extra_i += 1
            base_cpio = _build_newc(
                [
                    ("bin/sh", stat.S_IFLNK | 0o777, 1, 1, b"busybox"),
                    ("etc/pad", stat.S_IFREG | 0o644, 2, 1, f"salt-{extra_i}".encode("ascii")),
                ]
            )
            base_zst = _zstd_compress(base_cpio)
        self.assertNotEqual(len(base_zst) % 4, 0)

        ov_cpio = _build_newc([("bin/mzd-guest", stat.S_IFREG | 0o755, 9, 1, b"\x7fELF-guest")])
        ov_zst = _zstd_compress(ov_cpio)

        # 1. Zero-gap RFC 8878 2-frame Zstd
        layout, chunks = cpio_rootfs.decompress_initramfs_streams(base_zst + ov_zst, base_zst)
        self.assertEqual(layout, "zstd-multiframe")
        self.assertEqual(chunks, [base_cpio, ov_cpio])

        # 2. Legacy 4-byte padded Zstd + raw newc CPIO
        pad = (-len(base_zst)) & 3
        self.assertGreater(pad, 0)
        layout_leg, chunks_leg = cpio_rootfs.decompress_initramfs_streams(
            base_zst + (b"\x00" * pad) + ov_cpio, base_zst
        )
        self.assertEqual(layout_leg, "zstd-plus-raw-cpio")
        self.assertEqual(chunks_leg, [base_cpio, ov_cpio])

        # 3. Illegal NUL padding before second Zstd frame must fail closed
        with self.assertRaisesRegex(RuntimeError, "Invalid zero-byte padding before secondary Zstd frame"):
            cpio_rootfs.decompress_initramfs_streams(base_zst + (b"\x00" * pad) + ov_zst, base_zst)

        # 4. Non-zero garbage in alignment gap must fail closed
        with self.assertRaisesRegex(RuntimeError, "Non-zero bytes in alignment gap"):
            cpio_rootfs.decompress_initramfs_streams(base_zst + (b"\x55" * pad) + ov_cpio, base_zst)

        # 5. Prefix mismatch must fail closed
        with self.assertRaisesRegex(RuntimeError, "does not begin with exact base initramfs bytes"):
            cpio_rootfs.decompress_initramfs_streams(b"\x00" * len(base_zst) + ov_zst, base_zst)

    def test_verify_bundle_unified_and_legacy_and_fail_closed_negatives(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            base_tar = root / "mzd-kit-base-0.4.6.tar.zst"
            cprxd_tar = root / "cprxd-layer-0.4.6.tar.zst"
            guest_bin_path = root / "greenlightd-armhf"
            guest_bytes = b"\x7fELF-greenlightd-unified"
            guest_bin_path.write_bytes(guest_bytes)

            base_ir, _ = _make_base_bundle(base_tar, kit_version="0.4.6")
            cprxd_files = _make_cprxd_layer(cprxd_tar)
            ov_cpio = _make_overlay_cpio(cprxd_files, guest_bytes)
            ov_zst = _zstd_compress(ov_cpio)
            unified_ir = base_ir + ov_zst

            # --- Unified bundle (no rootfs.tar) ---
            usb_u = root / "usb-unified"
            usb_u.mkdir()
            ir_name = "guest-initramfs-hw11-fastboot.cpio.zst"
            (usb_u / ir_name).write_bytes(unified_ir)
            ir_sha = cpio_rootfs.sha256_bytes(unified_ir)
            (usb_u / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                f'[sha256]\ninitramfs = "{ir_sha}"\n',
                encoding="utf-8",
            )
            (usb_u / "SHA256SUMS").write_text(f"{ir_sha}  {ir_name}\n", encoding="utf-8")
            receipt_u = root / "receipt-unified.json"

            self.assertEqual(
                verify_bundle.verify_bundle(
                    str(base_tar),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_u),
                    str(receipt_u),
                    expect_mode="unified",
                ),
                0,
            )
            rec_data = json.loads(receipt_u.read_text(encoding="utf-8"))
            self.assertEqual(rec_data[ir_name], ir_sha)
            self.assertNotIn("rootfs.tar", rec_data)
            self.assertEqual(rec_data["bin/mzd-guest"], cpio_rootfs.sha256_bytes(guest_bytes))

            # Render HTML preview index for unified receipt
            serve_u = root / "serve-unified"
            serve_u.mkdir()
            (serve_u / "g.zip").write_bytes(b"zip")
            (serve_u / "g.tar.zst").write_bytes(b"zst")
            self.assertEqual(
                publish_bundle.cmd_render_index(
                    [str(serve_u), "2.0.0-rc8", "g.tar.zst", "g.zip", "a" * 64, "b" * 64, str(receipt_u)]
                ),
                0,
            )
            idx_html = (serve_u / "index.html").read_text(encoding="utf-8")
            self.assertIn("unified multi-frame initramfs", idx_html)
            self.assertNotIn("initramfs + rootfs.tar", idx_html)

            # Negative 1: stray rootfs.tar AND boot/rootfs.tar (file or symlink) rejected in unified mode
            (usb_u / "rootfs.tar").write_bytes(b"stray")
            with self.assertRaisesRegex(RuntimeError, "must not contain legacy rootfs.tar"):
                verify_bundle.verify_bundle(
                    str(base_tar),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_u),
                    "",
                    expect_mode="unified",
                )
            (usb_u / "rootfs.tar").unlink()

            (usb_u / "boot").mkdir()
            (usb_u / "boot" / "rootfs.tar").write_bytes(b"stray-boot")
            with self.assertRaisesRegex(RuntimeError, "must not contain legacy rootfs.tar"):
                verify_bundle.verify_bundle(
                    str(base_tar),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_u),
                    "",
                    expect_mode="unified",
                )
            (usb_u / "boot" / "rootfs.tar").unlink()
            (usb_u / "boot" / "rootfs.tar").symlink_to("../nonexistent-rootfs.tar")
            with self.assertRaisesRegex(RuntimeError, "must not contain legacy rootfs.tar"):
                verify_bundle.verify_bundle(
                    str(base_tar),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_u),
                    "",
                    expect_mode="unified",
                )
            (usb_u / "boot" / "rootfs.tar").unlink()
            (usb_u / "boot").rmdir()

            # Negative 2: padded raw-CPIO overlay rejected in unified mode
            pad = (-len(base_ir)) & 3
            padded_ir = base_ir + (b"\x00" * pad) + ov_cpio
            padded_sha = cpio_rootfs.sha256_bytes(padded_ir)
            usb_pad = root / "usb-padded-rejected"
            usb_pad.mkdir()
            (usb_pad / ir_name).write_bytes(padded_ir)
            (usb_pad / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                f'[sha256]\ninitramfs = "{padded_sha}"\n',
                encoding="utf-8",
            )
            (usb_pad / "SHA256SUMS").write_text(f"{padded_sha}  {ir_name}\n", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "requires zero-gap multi-frame Zstd or raw CPIO"):
                verify_bundle.verify_bundle(
                    str(base_tar),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_pad),
                    "",
                    expect_mode="unified",
                )

            # Negative 3: broken Mesa DRI hardlink inside unified initramfs rejected
            bad_dri_base = root / "mzd-kit-base-bad-dri.tar.zst"
            bad_ir, _ = _make_base_bundle(bad_dri_base, kit_version="0.4.6", dri_mode="broken")
            bad_final = bad_ir + ov_zst
            bad_sha = cpio_rootfs.sha256_bytes(bad_final)
            usb_dri = root / "usb-bad-dri"
            usb_dri.mkdir()
            (usb_dri / ir_name).write_bytes(bad_final)
            (usb_dri / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                f'[sha256]\ninitramfs = "{bad_sha}"\n',
                encoding="utf-8",
            )
            (usb_dri / "SHA256SUMS").write_text(f"{bad_sha}  {ir_name}\n", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "Mesa DRI hardlink broken in initramfs"):
                verify_bundle.verify_bundle(
                    str(bad_dri_base),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_dri),
                    "",
                    expect_mode="unified",
                )

            # --- Legacy mode: build-rootfs-tar + verify_bundle on BOTH padded-raw AND 2-frame Zstd ---
            for label, ir_blob in (("legacy-padded", padded_ir), ("hybrid-multiframe", unified_ir)):
                usb_l = root / f"usb-{label}"
                usb_l.mkdir()
                ir_path = usb_l / ir_name
                ir_path.write_bytes(ir_blob)
                rf_path = usb_l / "rootfs.tar"
                self.assertEqual(
                    cpio_rootfs.cmd_build_rootfs_tar([str(base_tar), str(ir_path), str(rf_path)]),
                    0,
                )
                l_ir_sha = cpio_rootfs.sha256_bytes(ir_blob)
                l_rf_sha = cpio_rootfs.sha256_bytes(rf_path.read_bytes())
                (usb_l / "cmu-boot.toml").write_text(
                    f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                    f'[sha256]\ninitramfs = "{l_ir_sha}"\nrootfs_tar = "{l_rf_sha}"\n',
                    encoding="utf-8",
                )
                (usb_l / "SHA256SUMS").write_text(
                    f"{l_ir_sha}  {ir_name}\n{l_rf_sha}  rootfs.tar\n",
                    encoding="utf-8",
                )
                receipt_l = root / f"receipt-{label}.json"
                self.assertEqual(
                    verify_bundle.verify_bundle(
                        str(base_tar),
                        str(cprxd_tar),
                        str(guest_bin_path),
                        str(usb_l),
                        str(receipt_l),
                        expect_mode="legacy",
                    ),
                    0,
                )
                rec_l = json.loads(receipt_l.read_text(encoding="utf-8"))
                self.assertEqual(rec_l["rootfs.tar"], l_rf_sha)
                self.assertEqual(rec_l[ir_name], l_ir_sha)

            # Verify CLI entrypoints (cpio_rootfs probe-base, patch-base wlog=21, verify_bundle --expect-mode)
            probe_out = subprocess.check_output(
                [sys.executable, "-B", str(LIB_DIR / "cpio_rootfs.py"), "probe-base", str(base_tar)],
                text=True,
            ).strip()
            self.assertIn("unified_capable=1", probe_out)
            self.assertIn("kit_version=0.4.6", probe_out)

            patched_base = root / "patched-base.tar.zst"
            new_mzdd = root / "mzdd.new"
            new_mzdctl = root / "mzdctl.new"
            new_mzdd.write_bytes(b"\x7fELF-mzdd-patched")
            new_mzdctl.write_bytes(b"\x7fELF-mzdctl-patched")
            self.assertEqual(
                cpio_rootfs.cmd_patch_base([str(base_tar), str(patched_base), str(new_mzdd), str(new_mzdctl)]),
                0,
            )
            self.assertTrue(cpio_rootfs.inspect_base_bundle(str(patched_base))["unified_capable"])

            self.assertEqual(
                verify_bundle.main(
                    [
                        "verify_bundle.py",
                        str(base_tar),
                        str(cprxd_tar),
                        str(guest_bin_path),
                        str(usb_u),
                        str(receipt_u),
                        "--expect-mode",
                        "unified",
                    ]
                ),
                0,
            )

    def test_verify_bundle_3way_mesa25_dri_hardlink_and_raw_cpio_base(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            cprxd_tar = root / "cprxd-layer-0.4.6.tar.zst"
            guest_bin_path = root / "greenlightd-armhf"
            guest_bytes = b"\x7fELF-greenlightd-mesa25"
            guest_bin_path.write_bytes(guest_bytes)
            cprxd_files = _make_cprxd_layer(cprxd_tar)
            ov_cpio = _make_overlay_cpio(cprxd_files, guest_bytes)
            ov_zst = _zstd_compress(ov_cpio)

            # 1. Valid 3-way Mesa 25.0 DRI hardlink (etnaviv=0B, imx-drm=0B, libdril=payload) -> PASS
            triple_base = root / "mzd-kit-base-mesa25.tar.zst"
            triple_ir, _ = _make_base_bundle(triple_base, kit_version="0.4.6", dri_mode="triple")
            triple_final = triple_ir + ov_zst
            triple_sha = cpio_rootfs.sha256_bytes(triple_final)
            usb_3 = root / "usb-triple"
            usb_3.mkdir()
            ir_name = "guest-initramfs-hw11-fastboot.cpio.zst"
            (usb_3 / ir_name).write_bytes(triple_final)
            (usb_3 / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                f'[sha256]\ninitramfs = "{triple_sha}"\n',
                encoding="utf-8",
            )
            (usb_3 / "SHA256SUMS").write_text(f"{triple_sha}  {ir_name}\n", encoding="utf-8")
            self.assertEqual(
                verify_bundle.verify_bundle(
                    str(triple_base),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_3),
                    "",
                    expect_mode="unified",
                ),
                0,
            )

            # 2. All-empty 3-way DRI hardlink group must still fail closed
            empty3_base = root / "mzd-kit-base-mesa25-empty.tar.zst"
            empty3_ir, _ = _make_base_bundle(empty3_base, kit_version="0.4.6", dri_mode="triple-empty")
            empty3_final = empty3_ir + ov_zst
            empty3_sha = cpio_rootfs.sha256_bytes(empty3_final)
            usb_e3 = root / "usb-triple-empty"
            usb_e3.mkdir()
            (usb_e3 / ir_name).write_bytes(empty3_final)
            (usb_e3 / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{ir_name}"\n\n'
                f'[sha256]\ninitramfs = "{empty3_sha}"\n',
                encoding="utf-8",
            )
            (usb_e3 / "SHA256SUMS").write_text(f"{empty3_sha}  {ir_name}\n", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "Mesa DRI hardlink payload invalid in initramfs"):
                verify_bundle.verify_bundle(
                    str(empty3_base),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_e3),
                    "",
                    expect_mode="unified",
                )

            # 3. Uncompressed raw SVR4 newc CPIO base + raw CPIO overlay in unified mode -> PASS
            raw_base = root / "mzd-kit-base-raw.tar.zst"
            raw_ir_rel = "initramfs/initramfs-hw11-fastboot.cpio"
            raw_base_ir, _ = _make_base_bundle(
                raw_base,
                kit_version="0.4.6",
                dri_mode="triple",
                ir_rel=raw_ir_rel,
                compress_ir=False,
            )
            raw_pad = (-len(raw_base_ir)) & 3
            raw_final = raw_base_ir + (b"\x00" * raw_pad) + ov_cpio
            raw_sha = cpio_rootfs.sha256_bytes(raw_final)
            raw_guest_name = "guest-initramfs-hw11-fastboot.cpio"
            usb_raw = root / "usb-raw-cpio"
            usb_raw.mkdir()
            (usb_raw / raw_guest_name).write_bytes(raw_final)
            (usb_raw / "cmu-boot.toml").write_text(
                f'schema = 1\nid = "greenlight"\ninitramfs = "{raw_guest_name}"\n\n'
                f'[sha256]\ninitramfs = "{raw_sha}"\n',
                encoding="utf-8",
            )
            (usb_raw / "SHA256SUMS").write_text(f"{raw_sha}  {raw_guest_name}\n", encoding="utf-8")
            self.assertEqual(
                verify_bundle.verify_bundle(
                    str(raw_base),
                    str(cprxd_tar),
                    str(guest_bin_path),
                    str(usb_raw),
                    "",
                    expect_mode="unified",
                ),
                0,
            )

    def test_zstd_mode_selection_and_fast_patch_base_fail_closed_in_ci_repro(self) -> None:
        clean_env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("CI_MODE", "REPRO_MODE", "GITHUB_ACTIONS", "GREENLIGHT_FAST_ZSTD")
        }
        with mock.patch.dict(os.environ, clean_env, clear=True):
            # Default without env or explicit flag stays strict reproducible -19 -T1
            self.assertEqual(cpio_rootfs.resolve_zstd_compress_args(), ["zstd", "-19", "-T1"])
            self.assertEqual(
                cpio_rootfs.resolve_zstd_compress_args(wlog21=True),
                ["zstd", "-19", "-T1", "--zstd=wlog=21"],
            )
            # Explicit fast=True uses -3 -T0 while preserving wlog=21 when requested
            self.assertEqual(cpio_rootfs.resolve_zstd_compress_args(True), ["zstd", "-3", "-T0"])
            self.assertEqual(
                cpio_rootfs.resolve_zstd_compress_args(True, wlog21=True),
                ["zstd", "-3", "-T0", "--zstd=wlog=21"],
            )

        with mock.patch.dict(os.environ, {**clean_env, "GREENLIGHT_FAST_ZSTD": "1"}, clear=True):
            self.assertEqual(cpio_rootfs.resolve_zstd_compress_args(), ["zstd", "-3", "-T0"])
            self.assertEqual(cpio_rootfs.resolve_zstd_compress_args(False), ["zstd", "-19", "-T1"])

        # CI_MODE=1, REPRO_MODE=1, and GITHUB_ACTIONS=true always force strict -19 -T1
        for strict_key, strict_val in (
            ("CI_MODE", "1"),
            ("REPRO_MODE", "1"),
            ("GITHUB_ACTIONS", "true"),
        ):
            with mock.patch.dict(
                os.environ,
                {**clean_env, "GREENLIGHT_FAST_ZSTD": "1", strict_key: strict_val},
                clear=True,
            ):
                self.assertEqual(
                    cpio_rootfs.resolve_zstd_compress_args(True, wlog21=True),
                    ["zstd", "-19", "-T1", "--zstd=wlog=21"],
                    msg=f"{strict_key}={strict_val} must force strict zstd -19 -T1",
                )

        # Round-trip cmd_patch_base --fast produces valid unified-capable base tarball
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            base_tar = root / "mzd-kit-base-0.4.6.tar.zst"
            patched_fast = root / "patched-fast.tar.zst"
            _make_base_bundle(base_tar, kit_version="0.4.6")
            new_mzdd = root / "mzdd.new"
            new_mzdctl = root / "mzdctl.new"
            new_mzdd.write_bytes(b"\x7fELF-mzdd-fast")
            new_mzdctl.write_bytes(b"\x7fELF-mzdctl-fast")
            with mock.patch.dict(os.environ, clean_env, clear=True):
                self.assertEqual(
                    cpio_rootfs.cmd_patch_base(
                        ["--fast", str(base_tar), str(patched_fast), str(new_mzdd), str(new_mzdctl)]
                    ),
                    0,
                )
            info = cpio_rootfs.inspect_base_bundle(str(patched_fast))
            self.assertTrue(info["unified_capable"])

    def test_build_live_usb_flag_guards_and_bench_push_ssh_validation(self) -> None:
        scripts_dir = LIB_DIR.parent
        build_sh = scripts_dir / "build-live-usb.sh"
        push_sh = scripts_dir / "bench-push-ssh.sh"

        # build-live-usb.sh must reject --fast combined with --ci, --repro, GITHUB_ACTIONS, or SOURCE_DATE_EPOCH
        for extra_args, extra_env in (
            (["--ci", "--fast"], {}),
            (["--repro", "--fast"], {}),
            (["--fast", "--strict-zstd"], {}),
            (["--elf-only", "--fast"], {}),
            (["--fast"], {"GITHUB_ACTIONS": "true"}),
            (["--fast"], {"SOURCE_DATE_EPOCH": "1700000000"}),
        ):
            env = {
                k: v
                for k, v in os.environ.items()
                if k not in ("GITHUB_ACTIONS", "SOURCE_DATE_EPOCH")
            }
            env.update(extra_env)
            res = subprocess.run(
                ["bash", str(build_sh), *extra_args],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                res.returncode,
                2,
                msg=f"expected exit 2 for {extra_args} env={extra_env}, got {res.returncode}: {res.stderr}",
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            # Minimal valid 32-bit LE ARM ET_DYN ELF header (52 bytes)
            arm_elf = bytearray(52)
            arm_elf[0:6] = b"\x7fELF\x01\x01"
            struct.pack_into("<HH", arm_elf, 16, 3, 40)
            arm_path = root / "greenlightd-armhf"
            arm_path.write_bytes(bytes(arm_elf))

            # Non-ARM (x86_64) ELF header must be rejected fail-closed
            x64_elf = bytearray(64)
            x64_elf[0:6] = b"\x7fELF\x02\x01"
            struct.pack_into("<HH", x64_elf, 16, 3, 62)
            x64_path = root / "greenlightd-x64"
            x64_path.write_bytes(bytes(x64_elf))

            ok = subprocess.run(
                [
                    "bash",
                    str(push_sh),
                    "--host",
                    "192.0.2.50",
                    "--binary",
                    str(arm_path),
                    "--dry-run",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(ok.returncode, 0, msg=ok.stderr)
            self.assertIn("bench-push-ssh.sh DRY RUN", ok.stdout)
            self.assertIn("root@192.0.2.50:22", ok.stdout)
            self.assertIn("remote_bin:   /bin/mzd-guest", ok.stdout)

            # Reject x86_64 binary
            bad_arch = subprocess.run(
                [
                    "bash",
                    str(push_sh),
                    "--host",
                    "192.0.2.50",
                    "--binary",
                    str(x64_path),
                    "--dry-run",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(bad_arch.returncode, 0)
            self.assertIn("32-bit little-endian ARM ELF", bad_arch.stderr)

            # Reject option-injecting host, path-traversal / non-canonical remote-bin, and invalid port
            for bad_args in (
                ["--host", "-oProxyCommand=evil", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--port", "99999", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--remote-bin", "/usr/bin/../bin/sh", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--remote-bin", "/bin//mzd-guest", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--remote-bin", "/bin/./mzd-guest", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--remote-bin", "/bin/.", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--remote-bin", "/bin/mzd-guest/", "--binary", str(arm_path), "--dry-run"],
                ["--host", "192.0.2.50", "--build", "--binary", str(arm_path), "--dry-run"],
            ):
                bad = subprocess.run(
                    ["bash", str(push_sh), *bad_args],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(bad.returncode, 2, msg=f"expected exit 2 for {bad_args}, got {bad.returncode}")

            # Extract embedded REMOTE_SCRIPT and validate BusyBox POSIX sh -n syntax + key invariants
            src = push_sh.read_text(encoding="utf-8")
            start = src.index("read -r -d '' REMOTE_SCRIPT <<'REMOTE_EOF' || true\n")
            body = src[start:].split("\n", 1)[1].split("\nREMOTE_EOF\n", 1)[0]
            self.assertIn('BIN_NAME="$(basename "$REMOTE_BIN")"', body)
            self.assertNotIn("pidof greenlightd", body)
            self.assertLess(
                body.index('kill -STOP "$SUP_PID"'),
                body.index('OLD_PID="$(read_pid_file'),
                msg="SUP_PID must be paused before sampling OLD_PID",
            )
            remote_sh = root / "remote.sh"
            remote_sh.write_text(body + "\n", encoding="utf-8")
            sh_chk = subprocess.run(["sh", "-n", str(remote_sh)], capture_output=True, text=True, check=False)
            self.assertEqual(sh_chk.returncode, 0, msg=sh_chk.stderr)


if __name__ == "__main__":
    unittest.main()

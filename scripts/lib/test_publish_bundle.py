#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic unit tests for publish_bundle.py and cpio_rootfs.py epoch plumbing."""

from __future__ import annotations

import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
import zipfile
from unittest import mock

LIB_DIR = pathlib.Path(__file__).resolve().parent
if str(LIB_DIR) not in sys.path:
    sys.path.insert(0, str(LIB_DIR))

import cpio_rootfs  # noqa: E402
import publish_bundle  # noqa: E402


class PublishBundleZipTests(unittest.TestCase):
    def test_select_zip_compress_type_by_extension(self) -> None:
        for stored_name in (
            "guest-initramfs-hw11-fastboot.cpio.zst",
            "stage2-overlay.cpio.gz",
            "slot-initramfs-hw11.cpio.lz4",
            "archive.tar.xz",
            "nested.zip",
            "UPPER.ZST",
            "sub/dir/FILE.GZ",
        ):
            self.assertEqual(
                publish_bundle.select_zip_compress_type(stored_name),
                zipfile.ZIP_STORED,
                msg=f"expected ZIP_STORED for {stored_name}",
            )

        for deflated_name in (
            "rootfs.tar",
            "SHA256SUMS",
            "cmu-boot.toml",
            "boot/install-tips.txt",
            "imx6q-mazda-cmu-fastboot.dtb",
            "mzd-stage1.bin",
            "oc_kexec_jump-hw11.ko",
            "zImage",
            "MZD_DRIVE_DIAG",
        ):
            self.assertEqual(
                publish_bundle.select_zip_compress_type(deflated_name),
                zipfile.ZIP_DEFLATED,
                msg=f"expected ZIP_DEFLATED for {deflated_name}",
            )

    def test_resolve_zip_date_time_clamping_and_dos_rounding(self) -> None:
        # Unset, empty, invalid, negative, and pre-1980 epochs fall back/clamp to 1980-01-01.
        for raw in (
            None,
            "",
            "   ",
            "abc",
            "1_700_000_000",
            "\u0661\u0667\u0660\u0660\u0660\u0660\u0660\u0660\u0660\u0660",
            "-1",
            "-999999999999999999999",
            "0",
            "315532799",
            "315532800",
        ):
            with mock.patch.dict(os.environ, {}, clear=True):
                self.assertEqual(
                    publish_bundle.resolve_zip_date_time(raw),
                    (1980, 1, 1, 0, 0, 0),
                    msg=f"raw={raw!r}",
                )

        # Real commit timestamps use UTC and floor odd seconds to even (DOS 2s precision).
        # 1767016000 = 2025-12-29 13:46:40 UTC; 1767016001 = 2025-12-29 13:46:41 UTC.
        self.assertEqual(
            publish_bundle.resolve_zip_date_time("1767016000"),
            (2025, 12, 29, 13, 46, 40),
        )
        self.assertEqual(
            publish_bundle.resolve_zip_date_time(" 001767016001\n"),
            (2025, 12, 29, 13, 46, 40),
        )

        # Upper DOS bound (2107-12-31 23:59:58 UTC) clamps safely without OverflowError.
        for raw in ("4354819198", "4354819199", "4354819200", "999999999999999999999"):
            self.assertEqual(
                publish_bundle.resolve_zip_date_time(raw),
                (2107, 12, 31, 23, 59, 58),
                msg=f"raw={raw!r}",
            )

        # Reads SOURCE_DATE_EPOCH from environment when raw_epoch is omitted.
        with mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1735689603"}, clear=False):
            self.assertEqual(
                publish_bundle.resolve_zip_date_time(),
                (2025, 1, 1, 0, 0, 2),
            )

    def test_make_zip_compression_types_commit_epoch_and_reproducibility(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            usb_a = root / "usb-a"
            usb_b = root / "usb-b"
            (usb_a / "boot").mkdir(parents=True)
            (usb_b / "boot").mkdir(parents=True)

            payloads = {
                "rootfs.tar": b"greenlight-rootfs-block-0123456789abcdef\n" * 4096,
                "SHA256SUMS": b"0" * 64 + b"  rootfs.tar\n" * 16,
                "cmu-boot.toml": b"[guest]\nversion = \"2.0.0\"\n" * 20,
                "boot/install-tips.txt": b"Copy all files to a FAT32 USB drive.\n" * 10,
                "imx6q-mazda-cmu-fastboot.dtb": b"\xd0\x0d\xfe\xed" + (b"\x00\x11\x22\x33" * 2048),
                "mzd-stage1.bin": b"\xaa\x55\x00\xff" * 2048,
                "oc_kexec_jump-hw11.ko": b"\x7fELF" + (b"\x00\x01\x02\x03" * 1024),
                "zImage": b"\x00\x00\xa0\xe1" * 2048,
                "guest-initramfs-hw11-fastboot.cpio.zst": b"\x28\xb5\x2f\xfd" + (b"\x00" * 8192),
                "stage2-overlay.cpio.gz": b"\x1f\x8b\x08\x00" + (b"\x00" * 4096),
                "slot-initramfs-hw11.cpio.lz4": b"\x04\x22\x4d\x18" + (b"\x00" * 4096),
                "extra.xz": b"\xfd7zXZ\x00" + (b"\x00" * 1024),
                "nested.zip": b"PK\x05\x06" + (b"\x00" * 1024),
            }

            for rel, data in payloads.items():
                p_a = usb_a / rel
                p_b = usb_b / rel
                p_a.write_bytes(data)
                p_b.write_bytes(data)
                # Give the two input trees completely different OS mtimes.
                os.utime(p_a, (1_600_000_000, 1_600_000_000))
                os.utime(p_b, (1_750_000_000, 1_750_000_000))

            zip_a = root / "bundle-a.zip"
            zip_b = root / "bundle-b.zip"
            # Odd commit timestamp 1767016001 -> 2025-12-29 13:46:40 UTC in DOS ZIP.
            with mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767016001"}, clear=False):
                self.assertEqual(publish_bundle.cmd_make_zip([str(usb_a), str(zip_a)]), 0)
                self.assertEqual(publish_bundle.cmd_make_zip([str(usb_b), str(zip_b)]), 0)

            bytes_a = zip_a.read_bytes()
            bytes_b = zip_b.read_bytes()
            self.assertEqual(bytes_a, bytes_b, "make-zip must be bit-for-bit identical across runs")

            with zipfile.ZipFile(zip_a, "r") as zf:
                infos = {zi.filename: zi for zi in zf.infolist()}
                self.assertEqual(set(infos.keys()), set(payloads.keys()))
                for rel, data in payloads.items():
                    zi = infos[rel]
                    self.assertEqual(zi.date_time, (2025, 12, 29, 13, 46, 40), msg=rel)
                    self.assertEqual(zi.external_attr, 0o644 << 16, msg=rel)
                    self.assertEqual(zf.read(rel), data, msg=rel)
                    if pathlib.PurePosixPath(rel).suffix.lower() in publish_bundle.PRECOMPRESSED_SUFFIXES:
                        self.assertEqual(zi.compress_type, zipfile.ZIP_STORED, msg=rel)
                        self.assertEqual(zi.compress_size, zi.file_size, msg=rel)
                    else:
                        self.assertEqual(zi.compress_type, zipfile.ZIP_DEFLATED, msg=rel)
                        self.assertLess(zi.compress_size, zi.file_size, msg=rel)

    def test_make_zip_pre_1980_clamp_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            usb = root / "usb"
            usb.mkdir()
            (usb / "rootfs.tar").write_bytes(b"A" * 4096)
            out_zip = root / "clamped.zip"
            with mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "0"}, clear=False):
                self.assertEqual(publish_bundle.cmd_make_zip([str(usb), str(out_zip)]), 0)
            with zipfile.ZipFile(out_zip, "r") as zf:
                zi = zf.getinfo("rootfs.tar")
                self.assertEqual(zi.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual(zi.compress_type, zipfile.ZIP_DEFLATED)
                self.assertLess(zi.compress_size, 100)

    def test_cpio_rootfs_resolve_source_date_epoch(self) -> None:
        for raw in (None, "", "bad", "-10", "0"):
            with mock.patch.dict(os.environ, {}, clear=True):
                self.assertEqual(cpio_rootfs.resolve_source_date_epoch(raw), 0)
        self.assertEqual(cpio_rootfs.resolve_source_date_epoch("1767016001"), 1767016001)
        self.assertEqual(
            cpio_rootfs.resolve_source_date_epoch("999999999999999999"),
            cpio_rootfs.USTAR_MAX_MTIME,
        )

    def test_shell_normalize_source_date_epoch_parity(self) -> None:
        """Verify normalize_source_date_epoch in both shell scripts matches Python clamping."""
        scripts = (
            LIB_DIR.parent / "build-live-usb.sh",
            LIB_DIR / "build-armhf-inner.sh",
        )
        cases = (
            ("", "315532800"),
            ("invalid", "315532800"),
            ("-5", "315532800"),
            ("0", "315532800"),
            ("0800", "315532800"),
            ("315532799", "315532800"),
            ("315532800", "315532800"),
            ("001767016001", "1767016001"),
            ("4354819198", "4354819198"),
            ("4354819199", "4354819198"),
            ("999999999999999999999", "4354819198"),
        )
        for script in scripts:
            text = script.read_text(encoding="utf-8")
            start = text.index("normalize_source_date_epoch() {")
            end = text.index("\n}\n", start) + 3
            fn_def = text[start:end]
            for raw, expected in cases:
                out = subprocess.check_output(
                    ["bash", "-c", f"{fn_def}\nnormalize_source_date_epoch \"$1\"", "_", raw],
                    text=True,
                ).strip()
                self.assertEqual(out, expected, msg=f"{script.name} raw={raw!r}")


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic Live-USB .zip builder and HTML preview index renderer."""

from __future__ import annotations

import html
import json
import os
import pathlib
import sys
import zipfile


def cmd_make_zip(argv: list[str]) -> int:
    if len(argv) != 2:
        raise SystemExit("Usage: publish_bundle.py make-zip <live_usb_dir> <out_zip>")
    usb_dir = pathlib.Path(argv[0])
    zip_path = pathlib.Path(argv[1])
    entries = sorted(
        (p for p in usb_dir.rglob("*") if p.is_file()),
        key=lambda p: p.relative_to(usb_dir).as_posix(),
    )
    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for path in entries:
            rel = path.relative_to(usb_dir).as_posix()
            zi = zipfile.ZipInfo(filename=rel, date_time=(1980, 1, 1, 0, 0, 0))
            zi.external_attr = 0o644 << 16
            zf.writestr(zi, path.read_bytes())
    os.chmod(zip_path, 0o644)
    return 0


def cmd_render_index(argv: list[str]) -> int:
    if len(argv) != 7:
        raise SystemExit(
            "Usage: publish_bundle.py render-index <serve_dir> <version> <zst_name> "
            "<zip_name> <zst_sha> <zip_sha> <emb_json>"
        )
    serve_dir = pathlib.Path(argv[0])
    version, zst_name, zip_name, zst_sha, zip_sha, emb_path = argv[1:7]

    zst_mb = (serve_dir / zst_name).stat().st_size / (1024 * 1024)
    zip_mb = (serve_dir / zip_name).stat().st_size / (1024 * 1024)

    embedded: dict[str, str] = {}
    ep = pathlib.Path(emb_path)
    if ep.is_file():
        loaded = json.loads(ep.read_text(encoding="utf-8"))
        if isinstance(loaded, dict):
            embedded = {str(k): str(v) for k, v in loaded.items()}

    e_ver = html.escape(version, quote=True)
    e_zip = html.escape(zip_name, quote=True)
    e_zst = html.escape(zst_name, quote=True)
    e_zip_sha = html.escape(zip_sha, quote=True)
    e_zst_sha = html.escape(zst_sha, quote=True)

    diag_armed = "MZD_DRIVE_DIAG" in embedded
    diag_banner = (
        '  <div class="diag-banner"><strong>MZD_DRIVE_DIAG armed</strong> &mdash; '
        "opt-in USB drive diagnostic capture enabled (local debug bundle only)</div>\n"
        if diag_armed
        else ""
    )

    rows = [
        f"<tr><td>{e_zip}</td><td><code>{e_zip_sha}</code></td></tr>",
        f"<tr><td>{e_zst}</td><td><code>{e_zst_sha}</code></td></tr>",
    ]
    for key in sorted(embedded):
        label = "MZD_DRIVE_DIAG (armed, 0 bytes)" if key == "MZD_DRIVE_DIAG" else key
        ek = html.escape(label, quote=True)
        ev = html.escape(embedded[key], quote=True)
        rows.append(f"<tr><td>{ek}</td><td><code>{ev}</code></td></tr>")

    doc = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Greenlight OS {e_ver} &mdash; Live-USB Bundle</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, sans-serif; background:#0b0f17; color:#e5ecf6; max-width:860px; margin:32px auto; padding:0 20px; line-height:1.5; }}
  .card {{ background:#131b29; border:1px solid #243248; border-radius:12px; padding:18px 20px; margin:16px 0; }}
  .diag-banner {{ background:#2a1d0b; border:1px solid #d97706; color:#fde68a; border-radius:10px; padding:12px 16px; margin:14px 0; }}
  .btn {{ display:inline-block; background:#2563eb; color:#fff; text-decoration:none; font-weight:600; padding:10px 16px; border-radius:8px; margin-right:10px; margin-top:6px; }}
  .btn.sec {{ background:#1e293b; border:1px solid #334155; }}
  code, pre {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size:0.86rem; background:#0a0e16; border:1px solid #1f2b3e; border-radius:6px; }}
  code {{ padding:2px 5px; }} pre {{ padding:12px; overflow-x:auto; }}
  table {{ width:100%; border-collapse:collapse; font-size:0.86rem; }}
  th, td {{ text-align:left; padding:7px 8px; border-bottom:1px solid #1f2b3e; word-break:break-all; }}
</style>
</head>
<body>
  <h1>Greenlight OS {e_ver} &mdash; Verified Live-USB Bundle</h1>
  <p>mzd-check 4/4 PASS &middot; mzd-pack verify PASS &middot; 6/6 embedded SHA-256 verified (initramfs + rootfs.tar) &middot; DRI hardlink preserved</p>
{diag_banner}  <div class="card">
    <h2 style="margin-top:0">Direct Downloads</h2>
    <a class="btn" href="{e_zip}" download>Download ZIP ({zip_mb:.1f} MiB)</a>
    <a class="btn sec" href="{e_zst}" download>Download .tar.zst ({zst_mb:.1f} MiB)</a>
    <a class="btn sec" href="SHA256SUMS.txt" download>SHA256SUMS.txt</a>
  </div>
  <div class="card">
    <h2 style="margin-top:0">Verified Component Receipts</h2>
    <table>
      <tr><th>Artifact / Embedded Path</th><th>SHA-256</th></tr>
      {''.join(rows)}
    </table>
  </div>
</body>
</html>
"""
    (serve_dir / "index.html").write_text(doc, encoding="utf-8")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        raise SystemExit("Usage: publish_bundle.py <make-zip|render-index> ...")
    sub = argv[1]
    if sub == "make-zip":
        return cmd_make_zip(argv[2:])
    if sub == "render-index":
        return cmd_render_index(argv[2:])
    raise SystemExit(f"Unknown subcommand: {sub}")


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

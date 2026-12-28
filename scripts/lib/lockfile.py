#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Fail-closed parser for mzd-kit.lock emitting shell-escaped variables."""

from __future__ import annotations

import re
import shlex
import sys


def parse_lockfile(path: str) -> dict[str, str]:
    top: dict[str, str] = {}
    layers: list[dict[str, str]] = []
    cur: dict[str, str] | None = None

    with open(path, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.split("#", 1)[0].strip()
            if not line:
                continue
            if line == "[[layers]]":
                cur = {}
                layers.append(cur)
                continue
            m = re.match(r"^([A-Za-z0-9_]+)\s*=\s*(.+)$", line)
            if not m:
                raise SystemExit(f"mzd-kit.lock:{lineno}: malformed entry: {line}")
            key, val_raw = m.group(1), m.group(2).strip()
            if val_raw.startswith('"') and val_raw.endswith('"') and len(val_raw) >= 2:
                val = val_raw[1:-1]
            else:
                val = val_raw
            (cur if cur is not None else top)[key] = val

    if top.get("schema") != "1":
        raise SystemExit(f"unsupported mzd-kit.lock schema: {top.get('schema')!r}")

    kit_ver = top.get("kit_version", "")
    profile = top.get("profile", "")
    base_bundle = top.get("base_bundle", "")
    base_sha = top.get("base_sha256", "")

    if not re.match(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$", kit_ver):
        raise SystemExit(f"invalid kit_version: {kit_ver!r}")
    if base_bundle != f"mzd-kit-base-{kit_ver}.tar.zst":
        raise SystemExit(f"unexpected base_bundle {base_bundle!r} for kit_version {kit_ver!r}")
    if not re.match(r"^[0-9a-f]{64}$", base_sha):
        raise SystemExit(f"invalid base_sha256: {base_sha!r}")

    cprxd = [layer for layer in layers if layer.get("id") == "cprxd"]
    if len(cprxd) != 1:
        raise SystemExit(f"expected exactly 1 cprxd layer in mzd-kit.lock, found {len(cprxd)}")

    cprxd_bundle = cprxd[0].get("bundle", "")
    cprxd_sha = cprxd[0].get("sha256", "")
    cm = re.match(
        r"^cprxd-layer-([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)\.tar\.zst$",
        cprxd_bundle,
    )
    if not cm:
        raise SystemExit(f"unexpected cprxd layer bundle name: {cprxd_bundle!r}")
    cprxd_ver = cm.group(1)
    if not re.match(r"^[0-9a-f]{64}$", cprxd_sha):
        raise SystemExit(f"invalid cprxd sha256: {cprxd_sha!r}")

    return {
        "KIT_VERSION": kit_ver,
        "LOCK_PROFILE": profile,
        "BASE_BUNDLE": base_bundle,
        "BASE_SHA256": base_sha,
        "CPRXD_VERSION": cprxd_ver,
        "CPRXD_BUNDLE": cprxd_bundle,
        "CPRXD_SHA256": cprxd_sha,
    }


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        raise SystemExit("Usage: lockfile.py <path/to/mzd-kit.lock>")
    parsed = parse_lockfile(argv[1])
    for name, value in parsed.items():
        print(f"{name}={shlex.quote(value)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

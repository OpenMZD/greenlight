#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Greenlight OS — Structural Maintainability, Clippy Allow Ratchet & .hypot() Guard
#
# Enforces non-regressing modular structure across `crates/` locally and in CI (< 1 second):
#   [1/4] Production Rust file LOC ceiling (<= 600 prod LOC for new files; strict ratchet for legacy monoliths)
#   [2/4] Inline #[cfg(test)] LOC ceiling (<= 150 LOC for new files; large tests belong in sibling tests/)
#   [3/4] Clippy structural #[allow(clippy::...)] suppression ratchet (strictly non-increasing; 0 blanket allows)
#   [4/4] Zero `.hypot(` calls in production Rust sources (prevents hypotf@GLIBC_2.35 regressions)
#
# Usage:
#   ./scripts/check-structure.sh [--root <repo_dir>] [--ratchet <json_path>] [--print-current]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
RATCHET_PATH=""
PRINT_CURRENT=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      ROOT_DIR="$2"
      shift 2
      ;;
    --ratchet)
      RATCHET_PATH="$2"
      shift 2
      ;;
    --print-current)
      PRINT_CURRENT=1
      shift
      ;;
    -h|--help)
      sed -n '2,14p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

ROOT_DIR="$(cd "${ROOT_DIR}" && pwd -P)"
RATCHET_PATH="${RATCHET_PATH:-${ROOT_DIR}/scripts/structure-ratchet.json}"

python3 - "$ROOT_DIR" "$RATCHET_PATH" "$PRINT_CURRENT" <<'PYEOF'
from __future__ import annotations

import json
import pathlib
import re
import sys
from collections import Counter

root = pathlib.Path(sys.argv[1])
ratchet_path = pathlib.Path(sys.argv[2])
print_current = sys.argv[3] == "1"

crates_dir = root / "crates"
if not crates_dir.is_dir():
    raise SystemExit(f"ERROR: crates directory not found under {root}")

TRACKED_LINTS = (
    "clippy::too_many_arguments",
    "clippy::too_many_lines",
    "clippy::struct_excessive_bools",
    "clippy::fn_params_excessive_bools",
    "clippy::cognitive_complexity",
    "clippy::match_same_arms",
    "clippy::redundant_else",
)

BLANKET_ALLOW_RE = re.compile(
    r"#!?\s*\[\s*allow\s*\([^]]*\b(?:warnings|clippy::all|clippy::pedantic|clippy::complexity)\b"
)
ALLOW_ATTR_RE = re.compile(r"#!?\s*\[\s*allow\s*\(([^]]*)\)\s*\]", re.DOTALL)
HYPOT_RE = re.compile(r"\.hypot\s*\(")


def strip_comments_and_strings(src: str) -> str:
    """Strip Rust // line comments, /* */ block comments (nested), and string literals while keeping newlines."""
    out = []
    i = 0
    n = len(src)
    block_depth = 0
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                i += 1
            continue
        if ch == "/" and nxt == "/":
            while i < n and src[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
            continue
        # Raw string r#"..."#
        if ch == "r" and (nxt == "#" or nxt == '"'):
            j = i + 1
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                j += 1
                end_tok = '"' + ("#" * hashes)
                end_pos = src.find(end_tok, j)
                if end_pos == -1:
                    out.append("\n" * src[i:].count("\n"))
                    break
                seg = src[i : end_pos + len(end_tok)]
                out.append('""' + ("\n" * seg.count("\n")))
                i = end_pos + len(end_tok)
                continue
        if ch == '"':
            j = i + 1
            newlines = 0
            while j < n:
                if src[j] == "\\":
                    if j + 1 < n and src[j + 1] == "\n":
                        newlines += 1
                    j += 2
                    continue
                if src[j] == "\n":
                    newlines += 1
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            out.append('""' + ("\n" * newlines))
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def find_inline_cfg_test_line(lines: list[str]) -> int | None:
    for idx, line in enumerate(lines):
        if re.match(r"^\s*#\[cfg\(test\)\]", line):
            window = "\n".join(lines[idx : idx + 5])
            if re.search(r"\bmod\s+\w+\s*\{", window):
                return idx
    return None


prod_locs: dict[str, int] = {}
inline_test_locs: dict[str, int] = {}
clippy_allows: Counter[str] = Counter()
blanket_hits: list[tuple[str, int, str]] = []
hypot_hits: list[tuple[str, int, str]] = []

rs_files = sorted(crates_dir.rglob("*.rs"))
for path in rs_files:
    rel = path.relative_to(root).as_posix()
    raw = path.read_text(encoding="utf-8", errors="replace")
    lines = raw.splitlines()
    total = len(lines)
    is_test_file = "/tests/" in rel or rel.endswith("/tests.rs") or rel.endswith("_tests.rs")

    cleaned = strip_comments_and_strings(raw)
    cleaned_lines = cleaned.splitlines()

    if is_test_file:
        prod_loc = 0
        inline_test_loc = 0
        prod_clean_lines: list[str] = []
    else:
        cfg_line = find_inline_cfg_test_line(lines)
        if cfg_line is not None:
            prod_loc = cfg_line
            inline_test_loc = total - cfg_line
            prod_clean_lines = cleaned_lines[:cfg_line]
        else:
            prod_loc = total
            inline_test_loc = 0
            prod_clean_lines = cleaned_lines
        prod_locs[rel] = prod_loc
        if inline_test_loc > 0:
            inline_test_locs[rel] = inline_test_loc

    # Count tracked clippy allow suppressions across all crate Rust sources
    for m in ALLOW_ATTR_RE.finditer(cleaned):
        inner = m.group(1)
        for lint in TRACKED_LINTS:
            if re.search(rf"\b{re.escape(lint)}\b", inner):
                clippy_allows[lint] += 1

    # Detect blanket allows
    for m in BLANKET_ALLOW_RE.finditer(cleaned):
        lineno = cleaned[: m.start()].count("\n") + 1
        blanket_hits.append((rel, lineno, lines[lineno - 1].strip() if lineno <= len(lines) else ""))

    # Detect .hypot( in production Rust code
    for idx, cl in enumerate(prod_clean_lines, 1):
        if HYPOT_RE.search(cl):
            hypot_hits.append((rel, idx, lines[idx - 1].strip() if idx <= len(lines) else cl.strip()))

if print_current:
    exemptions = [
        "crates/greenlight-kodo/src/msdf/atlas_data.rs",
        "crates/greenlight-kodo/src/renderer/shaders.rs",
        "crates/greenlight-kodo/src/state/data.rs",
    ]
    exempt_set = set(exemptions)
    out = {
        "schema": 1,
        "max_prod_loc": 600,
        "max_inline_test_loc": 150,
        "data_table_exemptions": exemptions,
        "legacy_prod_file_caps": {
            k: v for k, v in sorted(prod_locs.items()) if v > 600 and k not in exempt_set
        },
        "legacy_inline_test_caps": {
            k: v for k, v in sorted(inline_test_locs.items()) if v > 150
        },
        "max_clippy_allows": {k: clippy_allows.get(k, 0) for k in TRACKED_LINTS},
    }
    print(json.dumps(out, indent=2) + "\n")
    sys.exit(0)

if not ratchet_path.is_file():
    raise SystemExit(f"ERROR: structure ratchet file missing: {ratchet_path}")

ratchet = json.loads(ratchet_path.read_text(encoding="utf-8"))
if ratchet.get("schema") != 1:
    raise SystemExit(f"ERROR: unsupported structure-ratchet.json schema: {ratchet.get('schema')!r}")

max_prod_loc = int(ratchet["max_prod_loc"])
max_inline_test_loc = int(ratchet["max_inline_test_loc"])
exemptions = set(ratchet.get("data_table_exemptions", []))
legacy_prod_caps: dict[str, int] = {k: int(v) for k, v in ratchet.get("legacy_prod_file_caps", {}).items()}
legacy_test_caps: dict[str, int] = {k: int(v) for k, v in ratchet.get("legacy_inline_test_caps", {}).items()}
allow_caps: dict[str, int] = {k: int(v) for k, v in ratchet.get("max_clippy_allows", {}).items()}

failures = 0


def pass_msg(msg: str) -> None:
    print(f"  [PASS] {msg}")


def fail_msg(msg: str) -> None:
    global failures
    failures += 1
    print(f"  [FAIL] {msg}", file=sys.stderr)


print(f"=== Greenlight OS Structural Maintainability & Lint Ratchet (root: {root}) ===")

# [1/4] Production file LOC ceiling & legacy ratchet
print(f"[1/4] Production Rust file LOC ceiling (<= {max_prod_loc} LOC; strict ratchet on legacy monoliths)")
prod_violations = 0
for rel, loc in sorted(prod_locs.items()):
    if rel in exemptions:
        continue
    cap = legacy_prod_caps.get(rel, max_prod_loc)
    if loc > cap:
        prod_violations += 1
        fail_msg(
            f"{rel}: {loc} prod LOC exceeds cap {cap} — decompose into focused domain modules "
            "(never code-golf; split responsibilities cleanly)"
        )
for rel in sorted(legacy_prod_caps):
    if rel not in prod_locs:
        prod_violations += 1
        fail_msg(f"stale entry in legacy_prod_file_caps (remove from ratchet): {rel}")
if prod_violations == 0:
    pass_msg(
        f"All {len(prod_locs)} production files within ceiling/ratchet "
        f"({len(legacy_prod_caps)} ratcheted legacy files, {len(exemptions)} data-table exemptions)"
    )

# [2/4] Inline #[cfg(test)] LOC ceiling & legacy ratchet
print(f"[2/4] Inline #[cfg(test)] LOC ceiling (<= {max_inline_test_loc} LOC; large tests belong in sibling tests/)")
test_violations = 0
for rel, loc in sorted(inline_test_locs.items()):
    cap = legacy_test_caps.get(rel, max_inline_test_loc)
    if loc > cap:
        test_violations += 1
        fail_msg(
            f"{rel}: {loc} inline test LOC exceeds cap {cap} — move test suites into a dedicated sibling tests/ module"
        )
for rel in sorted(legacy_test_caps):
    if rel not in inline_test_locs:
        test_violations += 1
        fail_msg(f"stale entry in legacy_inline_test_caps (remove from ratchet): {rel}")
if test_violations == 0:
    pass_msg(
        f"All {len(inline_test_locs)} files with inline tests within ceiling/ratchet "
        f"({len(legacy_test_caps)} ratcheted legacy files)"
    )

# [3/4] Clippy structural allow-suppression ratchet & blanket-allow ban
print("[3/4] Clippy structural #[allow(clippy::...)] suppression ratchet (strictly non-increasing)")
allow_violations = 0
for rel, lineno, text in blanket_hits:
    allow_violations += 1
    fail_msg(f"{rel}:{lineno}: forbidden blanket #[allow(...)] attribute: {text}")
for lint in TRACKED_LINTS:
    actual = clippy_allows.get(lint, 0)
    cap = allow_caps.get(lint, 0)
    if actual > cap:
        allow_violations += 1
        fail_msg(
            f"{lint}: found {actual} #[allow] suppressions > ratchet cap {cap} "
            "(refactor cleanly instead of adding new suppressions)"
        )
if allow_violations == 0:
    summary = ", ".join(f"{k.split('::', 1)[1]}={clippy_allows.get(k, 0)}/{allow_caps.get(k, 0)}" for k in TRACKED_LINTS)
    pass_msg(f"Zero blanket allows; all tracked suppressions within ratchet ({summary})")

# [4/4] Zero .hypot() calls in production Rust code
print("[4/4] Production .hypot() ban (prevents hypotf@GLIBC_2.35 regressions)")
if hypot_hits:
    for rel, lineno, text in hypot_hits:
        fail_msg(f"{rel}:{lineno}: forbidden .hypot() call in production code (use (dx*dx + dy*dy).sqrt()): {text}")
else:
    pass_msg(f"Zero .hypot() calls across {len(prod_locs)} production source file(s)")

print("-------------------------------------------------------------------")
if failures > 0:
    print(f"STRUCTURE GATE FAILED: {failures} failure(s).", file=sys.stderr)
    sys.exit(1)
print("STRUCTURE GATE PASSED: 0 failures.")
PYEOF

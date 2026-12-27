#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Greenlight OS structural maintainability, Clippy allow/expect ratchet & .hypot() guard."""

from __future__ import annotations

import json
import pathlib
import re
import sys
from collections import Counter

TRACKED_LINTS = (
    "clippy::too_many_arguments",
    "clippy::too_many_lines",
    "clippy::struct_excessive_bools",
    "clippy::fn_params_excessive_bools",
    "clippy::cognitive_complexity",
    "clippy::match_same_arms",
    "clippy::redundant_else",
)

BLANKET_LINT_RE = re.compile(
    r"\b(?:warnings|clippy::all|clippy::pedantic|clippy::complexity|clippy::restriction|clippy::nursery)\b"
)
ATTR_OPEN_RE = re.compile(r"#!?\s*\[")
LINT_DIRECTIVE_RE = re.compile(r"(?:^|[\s,(])(?:allow|expect)\s*\(")
CHAR_ESC_RE = re.compile(r"'\\(?:[nrt0'\\\"]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]{1,6}\})'")
HYPOT_RE = re.compile(r"\.hypot\s*\(")


def _is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def strip_comments_and_strings(src: str) -> str:
    """Strip Rust comments, string/byte/C/raw literals, and char/byte-char literals while keeping newlines."""
    out: list[str] = []
    i = 0
    n = len(src)
    block_depth = 0
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        prev = src[i - 1] if i > 0 else ""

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

        # Raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_prefix_len = 0
        if not _is_ident_char(prev):
            if ch == "r":
                raw_prefix_len = 1
            elif ch in ("b", "c") and nxt == "r":
                raw_prefix_len = 2
        if raw_prefix_len > 0:
            j = i + raw_prefix_len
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

        # Byte / C / normal string literals: b"...", c"...", "..."
        str_start = -1
        if ch == '"':
            str_start = i + 1
        elif not _is_ident_char(prev) and ch in ("b", "c") and nxt == '"':
            str_start = i + 2
        if str_start != -1:
            j = str_start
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

        # Byte-char literal: b'x', b'"', b'\'', b'\x22'
        if not _is_ident_char(prev) and ch == "b" and nxt == "'":
            j = i + 2
            if j < n and src[j] == "\\":
                j += 2
                while j < n and src[j] not in ("'", "\n", "\r"):
                    j += 1
                if j < n and src[j] == "'":
                    out.append("0")
                    i = j + 1
                    continue
            elif j + 1 < n and src[j] not in ("'", "\n", "\r") and src[j + 1] == "'":
                out.append("0")
                i = j + 2
                continue

        # Char literal: 'x', '"', '\'', '\x7f', '\u{...}' (never swallows lifetimes like 'a / 'static)
        if ch == "'":
            if nxt == "\\":
                esc_m = CHAR_ESC_RE.match(src, i)
                if esc_m is not None:
                    out.append("0")
                    i = esc_m.end()
                    continue
            elif i + 2 < n and src[i + 1] not in ("'", "\\", "\n", "\r") and src[i + 2] == "'":
                out.append("0")
                i += 3
                continue

        out.append(ch)
        i += 1
    return "".join(out)


def iter_lint_directive_bodies(cleaned: str) -> list[tuple[int, str]]:
    """Extract (offset, inner_body) for every allow(...) / expect(...) inside #[...] / #![...], incl. cfg_attr."""
    results: list[tuple[int, str]] = []
    pos = 0
    n = len(cleaned)
    while pos < n:
        m = ATTR_OPEN_RE.search(cleaned, pos)
        if m is None:
            break
        j = m.end()
        depth = 1
        while j < n and depth > 0:
            if cleaned[j] == "[":
                depth += 1
            elif cleaned[j] == "]":
                depth -= 1
            j += 1
        if depth != 0:
            break
        attr_body = cleaned[m.end() : j - 1]
        for dm in LINT_DIRECTIVE_RE.finditer(attr_body):
            p = dm.end()
            pdepth = 1
            while p < len(attr_body) and pdepth > 0:
                if attr_body[p] == "(":
                    pdepth += 1
                elif attr_body[p] == ")":
                    pdepth -= 1
                p += 1
            if pdepth == 0:
                results.append((m.end() + dm.start(), attr_body[dm.end() : p - 1]))
        pos = j
    return results


def find_inline_cfg_test_line(lines: list[str]) -> int | None:
    for idx, line in enumerate(lines):
        if re.match(r"^\s*#\[cfg\(test\)\]", line):
            window = "\n".join(lines[idx : idx + 5])
            if re.search(r"\bmod\s+\w+\s*\{", window):
                return idx
    return None


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        raise SystemExit("Usage: check_structure.py <root_dir> <ratchet_json> <print_current:0|1>")

    root = pathlib.Path(argv[1])
    ratchet_path = pathlib.Path(argv[2])
    print_current = argv[3] == "1"

    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        raise SystemExit(f"ERROR: crates directory not found under {root}")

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
            cfg_line = find_inline_cfg_test_line(cleaned_lines)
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

        for attr_offset, inner in iter_lint_directive_bodies(cleaned):
            for lint in TRACKED_LINTS:
                cnt = len(re.findall(rf"\b{re.escape(lint)}\b", inner))
                if cnt:
                    clippy_allows[lint] += cnt
            if BLANKET_LINT_RE.search(inner):
                lineno = cleaned[:attr_offset].count("\n") + 1
                blanket_hits.append(
                    (rel, lineno, lines[lineno - 1].strip() if lineno <= len(lines) else "")
                )

        for idx, cl in enumerate(prod_clean_lines, 1):
            if HYPOT_RE.search(cl):
                hypot_hits.append(
                    (rel, idx, lines[idx - 1].strip() if idx <= len(lines) else cl.strip())
                )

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
        return 0

    if not ratchet_path.is_file():
        raise SystemExit(f"ERROR: structure ratchet file missing: {ratchet_path}")

    ratchet = json.loads(ratchet_path.read_text(encoding="utf-8"))
    if ratchet.get("schema") != 1:
        raise SystemExit(f"ERROR: unsupported structure-ratchet.json schema: {ratchet.get('schema')!r}")

    max_prod_loc = int(ratchet["max_prod_loc"])
    max_inline_test_loc = int(ratchet["max_inline_test_loc"])
    exemptions = set(ratchet.get("data_table_exemptions", []))
    legacy_prod_caps: dict[str, int] = {
        k: int(v) for k, v in ratchet.get("legacy_prod_file_caps", {}).items()
    }
    legacy_test_caps: dict[str, int] = {
        k: int(v) for k, v in ratchet.get("legacy_inline_test_caps", {}).items()
    }
    allow_caps: dict[str, int] = {
        k: int(v) for k, v in ratchet.get("max_clippy_allows", {}).items()
    }

    failures = 0

    def pass_msg(msg: str) -> None:
        print(f"  [PASS] {msg}")

    def fail_msg(msg: str) -> None:
        nonlocal failures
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

    # [3/4] Clippy structural allow/expect suppression ratchet & blanket-suppression ban
    print("[3/4] Clippy structural #[allow/expect(clippy::...)] suppression ratchet (strictly non-increasing)")
    allow_violations = 0
    for rel, lineno, text in blanket_hits:
        allow_violations += 1
        fail_msg(f"{rel}:{lineno}: forbidden blanket #[allow/expect(...)] attribute: {text}")
    for lint in TRACKED_LINTS:
        actual = clippy_allows.get(lint, 0)
        cap = allow_caps.get(lint, 0)
        if actual > cap:
            allow_violations += 1
            fail_msg(
                f"{lint}: found {actual} #[allow/expect] suppressions > ratchet cap {cap} "
                "(refactor cleanly instead of adding new suppressions)"
            )
    if allow_violations == 0:
        summary = ", ".join(
            f"{k.split('::', 1)[1]}={clippy_allows.get(k, 0)}/{allow_caps.get(k, 0)}"
            for k in TRACKED_LINTS
        )
        pass_msg(f"Zero blanket suppressions; all tracked suppressions within ratchet ({summary})")

    # [4/4] Zero .hypot() calls in production Rust code
    print("[4/4] Production .hypot() ban (prevents hypotf@GLIBC_2.35 regressions)")
    if hypot_hits:
        for rel, lineno, text in hypot_hits:
            fail_msg(
                f"{rel}:{lineno}: forbidden .hypot() call in production code (use (dx*dx + dy*dy).sqrt()): {text}"
            )
    else:
        pass_msg(f"Zero .hypot() calls across {len(prod_locs)} production source file(s)")

    print("-------------------------------------------------------------------")
    if failures > 0:
        print(f"STRUCTURE GATE FAILED: {failures} failure(s).", file=sys.stderr)
        return 1
    print("STRUCTURE GATE PASSED: 0 failures.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Greenlight OS — Structural Maintainability, Clippy Allow/Expect Ratchet & .hypot() Guard
#
# Enforces non-regressing modular structure across `crates/` locally and in CI (< 1 second):
#   [1/4] Production Rust file LOC ceiling (<= 600 prod LOC for new files; strict ratchet for legacy monoliths)
#   [2/4] Inline #[cfg(test)] LOC ceiling (<= 150 LOC for new files; large tests belong in sibling tests/)
#   [3/4] Clippy structural #[allow/expect(clippy::...)] suppression ratchet (strictly non-increasing; 0 blanket)
#   [4/4] Zero `.hypot(` calls in production Rust sources (prevents hypotf@GLIBC_2.35 regressions)
#
# Usage:
#   ./scripts/check-structure.sh [--root <repo_dir>] [--ratchet <json_path>] [--print-current]

set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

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
      awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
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

exec python3 -B "${SCRIPT_DIR}/lib/check_structure.py" "$ROOT_DIR" "$RATCHET_PATH" "$PRINT_CURRENT"

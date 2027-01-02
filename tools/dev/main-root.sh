#!/usr/bin/env bash
# main-root.sh -- print the main checkout, whose `.cache` holds the shared
# prerequisites and Host-wide locks. Every git worktree prints the same path.
# `$RAYDO_MAIN_ROOT` overrides it; outside git it is this tree.
set -euo pipefail
if [ -n "${RAYDO_MAIN_ROOT:-}" ]; then
    printf '%s\n' "$RAYDO_MAIN_ROOT"
    exit 0
fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
common="$(git -C "$root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
if [ "$(basename "$common")" = .git ]; then
    root="$(dirname "$common")"
fi
printf '%s\n' "$root"

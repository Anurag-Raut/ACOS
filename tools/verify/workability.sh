#!/usr/bin/env bash
set -uo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT" || exit 2

TIER=0
BYPASS=0
prev=""
for arg in "$@"; do
    if [ "$prev" = "--tier" ]; then
        TIER="$arg"
        prev=""
        continue
    fi
    case "$arg" in
        --tier=*) TIER="${arg#*=}" ;;
        --tier) prev="--tier" ;;
        --list|-h|--help|--diff-only|--diff-only=*) BYPASS=1 ;;
    esac
done

PY=(python3 "$ROOT/tools/verify/workability.py" "$@")
if [ "$BYPASS" -eq 1 ]; then
    exec "${PY[@]}"
fi

RAYDO_ENV_QUIET=1 . "$ROOT/tools/dev/agent-env.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/.cache/target}"

export RAYDO_GUARDED=1
case "$TIER" in
    0)
        export RAYDO_WORKABILITY_BUDGET_S="${RAYDO_WORKABILITY_BUDGET_S:-570}"
        exec bash "$ROOT/tools/guard/guarded.sh" --mem 6G --time 600 -- "${PY[@]}"
        ;;
    1)
        export RAYDO_WORKABILITY_BUDGET_S="${RAYDO_WORKABILITY_BUDGET_S:-870}"
        exec bash "$ROOT/tools/guard/guarded.sh" --mem 8G --time 900 -- "${PY[@]}"
        ;;
    2)
        export RAYDO_WORKABILITY_BUDGET_S="${RAYDO_WORKABILITY_BUDGET_S:-3570}"
        exec bash "$ROOT/tools/guard/guarded.sh" --mem 16G --time 3600 -- "${PY[@]}"
        ;;
    *)
        echo "workability: --tier must be 0, 1, or 2 (got $TIER)" >&2
        exit 2
        ;;
esac

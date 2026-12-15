#!/usr/bin/env bash
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
wrap=()
if [ "${ACOS_ART_LOCK_SLOT:-}" != "all" ]; then
    wrap=(tools/art-runtime/run-exclusive.sh --task METRICS --exclusive --)
fi
if [ -z "${ACOS_WALL_MAX_SECS:-}" ]; then
    mem="${ACOS_METRICS_MEM:-16G}"
    secs="${ACOS_METRICS_TIME:-1500}"
    wrap+=("tools/guard/guarded.sh" --mem "$mem" --time "$secs" --)
fi
if [ "${#wrap[@]}" -gt 0 ]; then
    exec "${wrap[@]}" python3 "$ROOT/tools/bench/run-metrics.py" "$@"
fi
exec python3 "$ROOT/tools/bench/run-metrics.py" "$@"

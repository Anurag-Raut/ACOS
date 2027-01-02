#!/usr/bin/env bash
# The release gate's explicit run of the S8 live hostile test (HYG4).
#
#   tools/art-runtime/test-s8-live.sh <TASK>
#
# `hostile_live_run_is_gated_and_recorded_separately` (raydo-cli, sandbox_s8) runs the
# real APK under real ART. It is opt-in by RAYDO_S8_LIVE_HOSTILE=1 and listed in
# tools/verify/test-prereq-optouts.txt, so the default gate excludes it. This script runs it
# with the env set, under the ART lock and the guard, and fails on any skip line.
set -uo pipefail
task=${1:?usage: $0 <TASK>}
wt=$PWD
export RAYDO_S8_LIVE_HOSTILE=1
export RAYDO_RUNTIME_DIR=${RAYDO_RUNTIME_DIR:-$wt/.cache/rt-$task}
export RAYDO_SESSION_SOCKET=${RAYDO_SESSION_SOCKET:-$RAYDO_RUNTIME_DIR/session.sock}
mkdir -p -m 700 "$RAYDO_RUNTIME_DIR"
log=${RAYDO_TEST_LOG:-$wt/.cache/test-logs/$task-$(date -u +%Y%m%dT%H%M%SZ).log}
mkdir -p "$(dirname "$log")"

tools/art-runtime/run-exclusive.sh --task "$task" -- \
  tools/guard/guarded.sh --mem "${RAYDO_TEST_MEM:-12G}" --time "${RAYDO_TEST_TIME:-1200}" -- \
  bash -c 'cargo build --offline -q -p raydo-cli --bin raydo || exit 1;
           cargo build --offline -q -p raydo-art --bin raydo-art || exit 1;
           export RAYDO_ART_BIN="${CARGO_TARGET_DIR:-target}/debug/raydo-art";
           exec cargo test --offline -p raydo-cli --test sandbox_s8 -- --exact --nocapture hostile_live_run_is_gated_and_recorded_separately' 2>&1 | tee "$log"
rc=${PIPESTATUS[0]}
skips=$(grep -c '^SKIP\|skipping live hostile' "$log" 2>/dev/null || true)
echo "S8 LIVE: skip_lines=${skips:-0} rc=$rc (log: $log)"
[ "$rc" -eq 0 ] && [ "${skips:-0}" -eq 0 ] || exit 1

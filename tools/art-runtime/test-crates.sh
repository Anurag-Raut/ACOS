#!/usr/bin/env bash
# The documented way to run the crate tests that need ART (HYG2; BACKSETTLE
# README §6 is the false-green this replaces).
#
#   tools/art-runtime/test-crates.sh <TASK> [-p <crate>]... [cargo test args]
#
# Two rules, both of which the plain command got wrong:
#
# 1. **Warm data inside the lock.** `run-exclusive.sh` gives every invocation a
#    fresh, empty `RAYDO_ART_DATA` (correct: it is scratch), so the ART-booting
#    cases had no cached guest dex and *skipped*. `RAYDO_ART_WARM_DATA` is the
#    warm cache and is exported here (the lock also exports it, so a plain
#    `run-exclusive.sh -- cargo test` gets it too).
# 2. **A skipped test is not a pass.** The exit status of `cargo test` alone
#    cannot tell 6 skipped ART cases from 6 that ran, so this wrapper counts the
#    `SKIP` lines and fails when there is one, printing `SKIP COUNT: 0` when the
#    run is clean. `RAYDO_ALLOW_ART_SKIP=1` (a counted skip) is honoured for the
#    individual test helper but still fails here: this script is the acceptance
#    command, so it is the place that must show zero.
#
# Environment: RAYDO_TEST_MEM (default 26G), RAYDO_TEST_TIME (default 2400),
# RAYDO_TEST_LOG (default .cache/test-logs/<TASK>-<utc>.log).
set -uo pipefail
task=${1:?usage: $0 <TASK> [-p <crate>]... [cargo test args]}
shift
wt=$PWD
log=${RAYDO_TEST_LOG:-$wt/.cache/test-logs/$task-$(date -u +%Y%m%dT%H%M%SZ).log}
mkdir -p "$(dirname "$log")"
mem=${RAYDO_TEST_MEM:-26G}
time_limit=${RAYDO_TEST_TIME:-2400}

# Unset the opt-out: this command's contract is "no skips".
unset RAYDO_ALLOW_ART_SKIP RAYDO_ALLOW_TEST_SKIP

# The acceptance gate runs the full real corpus even in a debug build: the
# raydo-vm snapshot tests are release-only by default (guard_heavy_real), and a
# gate with them skipped is not a pass (HYG4). Costs ~25 s in debug.
export RAYDO_SNAPSHOT_FULL_REAL=${RAYDO_SNAPSHOT_FULL_REAL:-1}

# A private runtime dir and session socket for every run (the agent test rules,
# HYG4): the daemon tests must never reach the owner's ~/.local daemon or the
# shared /tmp/raydo-<uid> fallback. The socket path must fit SUN_LEN (107 bytes).
rt_dir="$wt/.cache/rt-$task"
mkdir -p -m 700 "$rt_dir"
export RAYDO_RUNTIME_DIR="$rt_dir"
export RAYDO_SESSION_SOCKET="$rt_dir/session.sock"
if [ "${#RAYDO_SESSION_SOCKET}" -gt 107 ]; then
  echo "FAIL: RAYDO_SESSION_SOCKET is ${#RAYDO_SESSION_SOCKET} bytes (SUN_LEN is 107); use a shorter task name" >&2
  exit 2
fi

# The documented opt-out list (HYG3): tests whose prerequisite cannot exist on
# this host. Each one FAILS loudly when run directly (require_prereq); the gate
# excludes it with libtest `--skip` and prints the list, so it is never a silent
# green. Format of tools/verify/test-prereq-optouts.txt: `<test-name> <rest of line =
# prerequisite and why it cannot exist here>`; `#` lines are comments.
skip_tail=""
if [ -f tools/verify/test-prereq-optouts.txt ]; then
  while read -r name _; do
    case "$name" in ''|'#'*) continue ;; esac
    skip_tail="$skip_tail --skip $name"
  done < tools/verify/test-prereq-optouts.txt
  if [ -n "$skip_tail" ]; then
    echo "OPT-OUTS (excluded from this gate, see tools/verify/test-prereq-optouts.txt):$skip_tail"
    skip_tail="-- $skip_tail"
  fi
fi
export RAYDO_HYG3_SKIP_TAIL="$skip_tail"

# The CLI suites (raydo-mcp, raydo-cli, ...) call the built `raydo` binary, which
# is not a dependency of the crate under test. Build it here, inside the lock.
tools/art-runtime/run-exclusive.sh --task "$task" -- \
  tools/guard/guarded.sh --mem "$mem" --time "$time_limit" -- \
  bash -c 'export RAYDO_ART_WARM_DATA="${RAYDO_ART_WARM_DATA:-$PWD/.cache/art/data}"; \
           echo "RAYDO_ART_WARM_DATA=$RAYDO_ART_WARM_DATA"; \
           cargo build --offline -q -p raydo-cli --bin raydo || exit 1; \
           exec cargo test --offline "$@" $RAYDO_HYG3_SKIP_TAIL' test "$@" 2>&1 | tee "$log"
rc=${PIPESTATUS[0]}
skips=$(grep -c '^SKIP ' "$log" 2>/dev/null || true)
summaries=$(grep -c '^SKIP SUMMARY: ' "$log" 2>/dev/null || true)
echo "SKIP COUNT: ${skips:-0} (SKIP SUMMARY lines: ${summaries:-0}; log: $log)"
if [ "${skips:-0}" -ne 0 ]; then
  echo "FAIL: ${skips} test(s) skipped — a skipped test is not a pass (HYG2)." >&2
  grep '^SKIP ' "$log" >&2 || true
  exit 1
fi
exit "$rc"

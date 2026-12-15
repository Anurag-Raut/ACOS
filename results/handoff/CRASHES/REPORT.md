# CRASHES — v0.8.0 PR4 (B5)

## Summary

| Item | Result |
|---|---|
| B5 crash classification | `APP_CRASHED` (class `app_crash`, status `crash`) from authoritative crash facts (`guest_crash_detail`, `native_crash`, crash `guest_signal` incl. SIGTRAP); clean/unexplained exits stay `GUEST_EXITED`; SIGSYS stays `SECCOMP_UNAVAILABLE` |
| Crash detail inline | `error.message` uses the mapped code and includes exception class, message and top stack lines; raw art code stays in `details.art_code`; `error.details.crash` carries structured crash details |
| Per-process attribution | Launch outcomes are keyed by `(process tag, process instance)`; readers from an old instance are ignored; secondary reap waits (bounded 500 ms) for its own instance reader/record; primary terminal replies use only tag 0 instance 0 |
| Observation window | `fatal_log` only accepts expected tags (`AndroidRuntime` FATAL EXCEPTION with a matching `Process:` package among the session's primary/secondary packages, `System.out`/`System.err` structured ACOSLAUNCH crash records, ART abort tags); arbitrary priority-7/low-priority `Check failed` text does not count. Crashes are tracked by absolute log sequence, reported once, require `seq > window start`, and `wait_for` polls logs on every refresh |
| Dead-guest `acos_logs` | Serves persisted `logs/logcat.txt` + validated final dump with `live:false`, `crash`, shared filters; timing covers the whole call; confined opens allow a symlinked immediate parent only inside the session root, do not reject group-writable dirs, use `O_NONBLOCK` and verify regular files. Missing/unreadable/invalid logcat or corrupt dump returns structured `ARTIFACTS_INVALID` (`logcat_missing` / `logcat_unreadable` / `logcat_invalid` / `dump_invalid` etc.) |
| Startup/reset log isolation | Startup clears stale `session-exit.json`, `logd-final.jsonl` and `logs/logcat.txt`; NotFound is ignored, real cleanup errors refuse the session with `ARTIFACTS_INVALID` (`stale_cleanup_failed`); `log_offset`/sequence numbers preserved |
| Scenario `wait_for` | Fails fast as `APP_CRASHED` with structured crash details for authoritative evidence; no false positive on healthy app logs |
| Fixture + scenarios | `crash-button` fixture; `scenarios/crash-button.yaml` waits for intentionally absent target; distinct negative twin `scenarios/negative/crash-button-wrong-text.yaml` (`ASSERTION_FAILED`); focused test `crates/acos-cli/tests/crash_button.rs` asserts wait_for step 3, `IllegalStateException: ACOS_TEST_CRASH_BOOM`, structured stack and bounded duration |
| Existing crash scenarios | `w15-broken-crash`, `w15-broken-missing-symbol`, `w25/w26/w28-refapp-debug-launch` pin `APP_CRASHED` (only `expect_error` changed; comments untouched) |
| Split-focus exit | Split-focus handoff death routes through the same terminal reply and preserves `split_focus_pending` |
| Confined-open comments | No clippy lint in this repo requires `// SAFETY:` comments (`undocumented_unsafe_blocks` is not configured); the six comments were removed. |
| Docs | `docs/ERROR_CODES.md`, `docs/AGENT_GUIDE.md`, MCP `acos_logs` description |

## Review fixes folded in

- Secondary crash attribution: per-instance reader records/eof, instance guard in `ProbeState`, bounded reap wait, old-instance records ignored.
- Fatal-log attribution/window: package matching against all session packages, strict tag allowlist, Process line required, no arbitrary prio-7, sequence-tracked one-shot observation crash, logs fetched each `wait_for` poll.
- Persisted-log evidence: validated final dump JSON (no silent skip), no header created before validation, missing logcat + corrupt dump is `ARTIFACTS_INVALID`; startup cleanup refuses on real errors.
- Confined opens hardened; dead-log timing starts before processing.
- Earlier review items (terminal stdout sync, reply fallback facts, SIGTRAP, split-focus, mapped message code, scenario/twin focused timing test) retained.

## Test table

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 355 passed |
| `cargo test -p acos-cli --test crash_button` | 1 passed |
| `cargo test -p acos-cli --test w55_dead_guest` | 5 passed |
| `cargo test -p acos-cli --test w46_error_taxonomy` | 7 passed |
| `cargo test -p acos-art --lib` | 274 passed, 1 ignored |
| `cargo test -p acos-verify --lib` | 226 passed |
| `cargo test -p acos-protocol` | passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | passed |
| `cargo test -p acos-services --test modules_doc` | passed |
| `tools/verify/check-layout.sh` | ok |
| `scenarios/crash-button.yaml` | crash / `APP_CRASHED` at wait_for, fast |
| `scenarios/negative/crash-button-wrong-text.yaml` | `ASSERTION_FAILED`, expectation matched |
| `scenarios/w15-broken-crash.yaml` / `w15-broken-missing-symbol.yaml` | `APP_CRASHED`, matched |
| `scenarios/w25/w26/w28-refapp-debug-launch.yaml` | `APP_CRASHED`, matched |
| `scenarios/counter.yaml` | pass |
| `scenarios/form-validation.yaml` | pass |
| `scenarios/mproc3-two-process.yaml` | pass |
| Secondary-crash runtime check (temp `proc-a-exit` + crashing `proc-b` extra APK) | PASS: primary stays `live:true` after secondary `SECONDARY_CRASH_BOOM`; later primary exit status 7 with no primary crash record classifies `GUEST_EXITED`, `session_exit.code=GUEST_EXIT_AFTER_RESUME`, `guest_crash=null` |
| MCP stdio crash check | PASS: observe `APP_CRASHED`; `acos_logs` `live:false` + `crash` + logs; status `live:false` |

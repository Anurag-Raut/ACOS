# CRASHES — v0.8.0 PR4 (B5)

## Summary

| Item | Result |
|---|---|
| B5 crash classification | `APP_CRASHED` (class `app_crash`, status `crash`) from `guest_crash_detail` (`LOOPER_THREW`/`ART_CRASH`/`GUEST_ERROR`), `native_crash`, and crash `guest_signal`; clean/unexplained exits remain `GUEST_EXITED`; SIGSYS remains `SECCOMP_UNAVAILABLE` |
| Crash detail inline | `error.message` includes exception class, message and top stack lines; `error.details.crash` carries `exception`/`message`/`stack`/`root_cause`/`causes`; `details.session_exit` is always present for the exit hint |
| Dead-guest `acos_logs` | Serves persisted `logs/logcat.txt` (+ `logd-final.jsonl` merge) with `live:false`, `crash` record from `session-exit.json`, and the same filters/fields as live logs; `acos_status` still returns `live:false` |
| Scenario `wait_for` | Fails fast as `APP_CRASHED` with the exception/stack (no 15 s `TIMEOUT`), both from structured acos-art `GUEST_EXITED` replies (carrying crash facts) and observation crash records |
| Fixture + scenarios | New `crash-button` fixture (delayed main-looper throw on tap), `scenarios/crash-button.yaml`, and `scenarios/negative/crash-button-never-passes.yaml` pinned to `expect_error: {code: APP_CRASHED}` |
| Existing crash scenarios | `w15-broken-crash`, `w15-broken-missing-symbol`, `w25/w26/w28-refapp-debug-launch` now pin `APP_CRASHED` (they are true app crashes / uncaught exceptions) |
| Docs | `docs/ERROR_CODES.md`, `docs/AGENT_GUIDE.md`, MCP `acos_logs` description updated |

## Root cause

`acos-art` reported interactive guest death as raw `GUEST_EXITED` and wrote `session-exit.json` after sending that reply. `acos-cli` mapped `GUEST_EXIT_AFTER_RESUME`/`GUEST_KILLED_BY_SIGNAL` directly to `GuestExited` and never inspected `guest_crash_detail`/`native_crash`/`guest_signal`; `guest_exit_envelope` hardcoded `GUEST_EXITED`; and `acos_logs` hit the dead-guest early return before reading persisted logs.

## Fix

- `crates/acos-art/src/launch.rs`: every interactive `GUEST_EXITED` reply carries `guest_exit`, `guest_signal`, `guest_crash`, `guest_crash_detail`.
- `crates/acos-cli/src/failure.rs`: crash/signal facts are classified before the raw code; `art_error_with_reply` uses reply facts when `session-exit.json` is not yet on disk; helpers build inline summary + structured `crash` record; hints/panic hook expose `details.session_exit`.
- `crates/acos-cli/src/engine/art.rs`: lost-session message includes the crash summary and `details.crash`.
- `crates/acos-cli/src/engine/serve.rs`: dead-guest envelope message matches the classified code (`APP_CRASHED:` vs `GUEST_EXITED:`), `dead_logs` serves persisted logcat + crash record; `acos_status` path unchanged.
- `crates/acos-verify/src/executor.rs`: `wait_for` fails fast on a crashed observation.
- `crates/acos-protocol/src/error.rs`: `APP_CRASHED`/`GUEST_EXITED`/`HOST_PANIC` hints match fields that exist.
- Fixture/build: `fixtures/apps/crash-button` wired into `tools/build/build-apps.sh`.

## Test table

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` (349 tests incl. 4 new classification tests) | PASS |
| `cargo test -p acos-cli --test w55_dead_guest` (incl. dead `acos_logs` live:false) | 5/5 PASS |
| `cargo test -p acos-cli --test w46_error_taxonomy` | 7/7 PASS |
| `cargo test -p acos-verify --lib` | 224/224 PASS |
| `cargo test -p acos-art --lib` | 271/271 PASS (1 ignored) |
| `cargo test -p acos-protocol` | PASS |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | PASS |
| `cargo test -p acos-services --test modules_doc` | PASS |
| `tools/verify/check-layout.sh` | ok |
| `scenarios/crash-button.yaml` | crash / `APP_CRASHED` (`app_crash`), step 3 389 ms; negative control matched |
| `scenarios/negative/crash-button-never-passes.yaml` | crash / `APP_CRASHED`, negative control matched |
| `scenarios/counter.yaml` | pass, 24 steps |
| `scenarios/form-validation.yaml` | pass, 28 steps |
| `scenarios/multi-activity.yaml` | pass, 22 steps |
| `scenarios/w15-broken-crash.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w15-broken-missing-symbol.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w25-refapp-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w26-refapp-debug-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w28-refapp-debug-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| MCP stdio check (`acos-mcp`): launch → observe → tap Crash → observe after 2 s → `acos_logs` → `acos_status` | PASS: observe 4 ms `APP_CRASHED` `IllegalStateException: ACOS_TEST_CRASH_BOOM`; logs 4 ms `ok:true live:false crash.exception=IllegalStateException count=9`; status `live:false` |

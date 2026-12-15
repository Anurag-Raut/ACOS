# CRASHES — v0.8.0 PR4 (B5)

## Summary

| Item | Result |
|---|---|
| B5 crash classification | `APP_CRASHED` (class `app_crash`, status `crash`) from authoritative crash facts (`guest_crash_detail`, `native_crash`, crash `guest_signal` incl. SIGTRAP); clean/unexplained exits stay `GUEST_EXITED`; SIGSYS stays `SECCOMP_UNAVAILABLE` |
| Crash detail inline | `error.message` uses the mapped code and includes exception class, message and top stack lines; raw art code stays in `details.art_code`; `error.details.crash` carries `exception`/`message`/`stack`/`root_cause`/`causes` |
| Interactive terminal replies | Per-process `ACOSLAUNCH` records; primary exit uses only tag 0; secondary exits report their own crash record; terminal reply waits (bounded 500 ms) for the primary stdout reader to drain before classifying |
| Dead-guest `acos_logs` | Serves persisted `logs/logcat.txt` (+ final dump merge) with `live:false`, `crash` and shared live/dead filters; missing/unreadable/invalid logcat returns structured `ARTIFACTS_INVALID` diagnostic; confined no-follow opens; reset clears stale persisted log dump/logcat while keeping `log_offset` |
| Scenario `wait_for` | Fails fast as `APP_CRASHED` with structured crash details only for authoritative fatal evidence for the relevant process and within the observation window; healthy apps logging ordinary `Check failed` text do not fail |
| Fixture + scenarios | `crash-button` fixture; `scenarios/crash-button.yaml` waits for an intentionally absent target; distinct negative twin `scenarios/negative/crash-button-wrong-text.yaml` (`ASSERTION_FAILED`); focused test `crates/acos-cli/tests/crash_button.rs` asserts wait_for step 3, `IllegalStateException: ACOS_TEST_CRASH_BOOM`, structured stack and bounded duration |
| Existing crash scenarios | `w15-broken-crash`, `w15-broken-missing-symbol`, `w25/w26/w28-refapp-debug-launch` pin `APP_CRASHED` (only `expect_error` changed; comments untouched) |
| Split-focus exit | Split-focus handoff death routes through the same terminal reply and preserves `split_focus_pending` |
| Docs | `docs/ERROR_CODES.md`, `docs/AGENT_GUIDE.md`, MCP `acos_logs` description |

## Review fixes folded in

- Bounded sync with the stdout reader before terminal replies; `split_exit_status` reused.
- Per-process launch outcomes (`tag 0` primary; secondary reap reports its own `guest_crash`/`guest_crash_detail`).
- `fatal_log` parses `AndroidRuntime FATAL EXCEPTION` (process-filtered), `LOOPER_THREW`/`ART_CRASH`/`GUEST_ERROR` records, and ART fatal entries only; no low-priority `Check failed` text match. Observation crash is one-shot and only consumes new entries since the log cursor; structured crash details accompany the error.
- Reply fallback builds `session_exit` facts only from terminal replies with real process evidence; unknown outcome stays null; non-terminal replies get `session_exit: null`.
- Reset/start clears `logd-final.jsonl` and `logs/logcat.txt` so replacement guests cannot merge stale logs.
- No-follow confined reads/writes for logcat, final dump and session-exit; parent directory must be private and owned by this uid.
- SIGTRAP added to crash signals; SIGSYS remains `SECCOMP_UNAVAILABLE`.
- Scenario/twin/timing fixes above.

## Test table

| Check | Result |
|---|---|
| `cargo test -p acos-cli --bin acos` | 350 passed |
| `cargo test -p acos-cli --test crash_button` (real ART, focused regression) | 1 passed |
| `cargo test -p acos-cli --test w55_dead_guest` | 5 passed |
| `cargo test -p acos-cli --test w46_error_taxonomy` | 7 passed |
| `cargo test -p acos-art --lib` | 272 passed, 1 ignored |
| `cargo test -p acos-verify --lib` | 224 passed |
| `cargo test -p acos-protocol` | passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | passed |
| `cargo test -p acos-services --test modules_doc` | passed |
| `tools/verify/check-layout.sh` | ok |
| `scenarios/crash-button.yaml` | crash / `APP_CRASHED` at wait_for, fast |
| `scenarios/negative/crash-button-wrong-text.yaml` | `ASSERTION_FAILED`, expectation matched |
| `scenarios/w15-broken-crash.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w15-broken-missing-symbol.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w25-refapp-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w26-refapp-debug-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/w28-refapp-debug-launch.yaml` | crash / `APP_CRASHED`, expectation matched |
| `scenarios/counter.yaml` | pass, 24 steps |
| `scenarios/form-validation.yaml` | pass, 28 steps |
| `scenarios/multi-activity.yaml` | pass, 22 steps |
| `scenarios/mproc3-two-process.yaml` | pass, 17 steps |
| MCP stdio check (launch → observe → tap Crash → observe → `acos_logs` → `acos_status`) | PASS: `APP_CRASHED` with exception; logs `live:false` + `crash` + filtered lines; status `live:false` |

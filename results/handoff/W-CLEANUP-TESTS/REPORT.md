# W-CLEANUP-TESTS: cleanup tests and teardown repair

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/cleanup-tests`, base `9324d05de` |
| Files | `SessionMain.java`, `session.rs`, `cleanup.rs`, `w_jdwp.rs`, this report |
| Cleanup tests | 9 passed, 0 failed; 3 consecutive runs |
| Full `acos-art` suite | 454 passed, 0 failed, 1 ignored; 22 test binaries |
| `w_jdwp` test | 1 passed, 0 failed |
| Checks | `git diff --check`, `check-private: ok`, `check-layout: ok` |

## Findings and fixes

- **Cleanup seed:** copied warm data could contain stale `data/runs` entries. `seed_data` now clears and recreates the scratch `runs` directory, so assertions measure only this test's runs.
- **Scan ownership:** `scan_procs` filtered `bwrap` by a repo-root substring, hiding worktrees with external sysroot/data. The filter is removed; `Scope` ownership still rejects foreign processes.
- **Product path:** SIGKILL and guest-crash tests now use `acos-art launch --interactive`. The crash test waits for launcher cleanup instead of sending a manual socket `close`. `log_spam` stays on `acos-art session` because the session guest now reaches ready. No teardown assertion was weakened.
- **Janitor TTL contract:** per-run dirs under `<data>/runs` use `ACOS_ART_RUN_TTL_SECS` (default 1800 s); live owners (pid plus start time) are kept, dead or missing owners are removed only at or after the TTL, and TTL 0 reaps dead owners immediately. Session data dirs reap dead owners immediately; missing owners need 60 s age. `ensure_data` runs both sweeps at startup.
- **Session root cause:** the framework-created `View$AttachInfo` had null temporary `Rect` fields. `View.setFrame` dereferenced `mTmpInvalRect` and raised `NullPointerException` before ready.
- **Session attach fix:** `installAttachInfo` now builds an initialized `View$AttachInfo` through its real constructor using a fake `IWindow` proxy, existing `ViewRootImpl`, main-looper `Handler`, and session `Context`. Ripple and `StateListAnimator` downgrades run before attach. `session.rs` also forwards `gwp_asan_guest_env`.
- **Session diagnostics:** a dead or missing startup skips socket accept and reports `STARTUP_FAILED` plus dead-guest diagnostics immediately. An invalid activity now fails in about 1.5 s instead of waiting for timeout.
- **`w_jdwp` leak:** `Serve::drop` sent SIGKILL directly, bypassing graceful daemon shutdown and leaving guests behind. It now sends SIGTERM, waits up to 15 s, then falls back to SIGKILL.

## Verification

- Cleanup: `cargo test -j 6 -p acos-art --test cleanup -- --test-threads=4` passed 9 of 9 in three consecutive runs.
- Full `acos-art`: `cargo test -j 6 --no-fail-fast -p acos-art` passed 454 tests with `ACOS_WEBVIEW_BROKER_SOCKET` unset.
- `w_jdwp`: `cargo test -j 6 -p acos-cli --test w_jdwp -- --nocapture` passed 1 of 1 with debug `acos-art` (`ACOS_ART_BIN`) and a freshly built debug `acos-netd`.

## COMMON-4

- Branch: `v0110/cleanup-tests`
- Head SHA: report commit on top of base `9324d05de` (see `git rev-parse HEAD`)
- Live results: cleanup 9/9 x3; full `acos-art` 454 passed, 1 ignored; `w_jdwp` 1/1
- Test counts: 9 cleanup, 454 `acos-art`, 1 `w_jdwp`
- Not run: full workspace suite, release build, remaining `acos-cli` tests, device/emulator runs
- Remains: no known task work; changes are committed locally and not pushed
- Risks: full `acos-art` needs `ACOS_WEBVIEW_BROKER_SOCKET` unset; `w_jdwp` needs local debug `acos-netd` and `ACOS_ART_BIN`
- Cost: not measured (unused)

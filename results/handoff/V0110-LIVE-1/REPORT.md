# V0110 live verification report

## Summary

| Field | Value |
|---|---|
| Branch | `v0110/integration` |
| Base head | `758885d29` plus merge `d98b796bb` |
| Final head | `3160cf4775e27bc58f5f3ec838d3e1d9f893e13b` |
| Merged branches | `v0110/missing-calls` (`d98b796bb`), `v0110/jdwp` (`3160cf477`) |
| W-CALLS scenarios | 2 of 2 pass (`wcalls-start-activity`, `wcalls-activity-saved-state`) |
| Compat app set | 4 of 5 work; Element Classic crashes |
| Item 9 JDWP test | `w_jdwp` 1 passed |
| ADB acceptance | All commands pass on `v0110/integration` |
| Push state | Not pushed |
| Disk | 84% used at finish |

## Commits added in this slice

| Commit | Change |
|---|---|
| `d98b796bb` | Merge `v0110/missing-calls` into `v0110/integration`; resolved conflicts in `ams.rs`, `pms.rs`, `parcelable.rs`, and `replay.rs`. |
| `d0e4f133d` | Relaunch an idle-killed caller when `deliver_result` finds its process detached. Add a regression test. Move the `assert_log` steps directly after their taps in `scenarios/wcalls-start-activity.yaml`. |
| `3160cf477` | Merge `v0110/jdwp` into `v0110/integration`; no conflicts. |

## Item 8: W-CALLS merge and live checks

| Check | Result | Detail |
|---|---|---|
| Merge `v0110/missing-calls` | Pass | Kept both constant sets in `ams.rs`, both package fields in `pms.rs`, and both tests in `parcelable.rs`. |
| Unit tests after merge | Pass | `parcelable`, `replay`, `wcalls_activity_stopped`, `activity_launch_flags`, `wcalls_pms_calls`, `wcalls_appwidget`, `wcalls_item8`, `wcalls_item9`, `wcalls_item10`, `location_module`, `window_session_api34`, `cw3_absent_queries`, `instant_app_query`, `mproc5c_idle_kill`, and `acos-binder-peer` all pass. |
| `scenarios/wcalls-start-activity.yaml` | Pass | `rc=0`, `ok=true`, `verdict_status=pass`. Fixed by moving each `assert_log` immediately after its triggering `tap`. |
| `scenarios/wcalls-activity-saved-state.yaml` | Pass | `rc=0`, `ok=true`, `verdict_status=pass`; all 16 steps pass. B restores `state=1` after its process is killed and relaunched. |
| Item 2 follow-up fix | Pass | `AtmsState::deliver_result` now relaunches a dead non-primary caller from its remembered launch facts and marks the result delivered. Regression test `result_for_a_dead_caller_relaunches_it_with_saved_state` passes. |
| Compat app set | 4 works, 1 crash | RunnerUp, Nextcloud, AnkiDroid, and KeePassDX work. Element Classic crashes. |

## Compat app set (merged state)

Command used `tools/compat/run-app-set.py --only "RunnerUp,Nextcloud 35.1.1,AnkiDroid,Element Classic,KeePassDX"`.

| App | Result | First failure | Remaining unsupported APIs |
|---|---|---|---|
| RunnerUp 2.11.0.1 | works | none | none |
| Nextcloud 35.1.1 RC1 | works | none | `IStorageManager.mkdirs` code 35 (`SERVICE_ANDROID_EXCEPTION`) |
| AnkiDroid 2.25.3 | works | none | `IAppWidgetService.notifyProviderInheritance` code 24 (`UNSUPPORTED_ANDROID_API`) |
| KeePassDX 4.6.1 | works | none | none |
| Element Classic 1.6.62 | crash | `APP_CRASHED`, `LOOPER_THREW` | 10 entries: `IAudioPolicyService` codes 50, 51, 52, 51, 43, 43, 43, 43; `IAudioService.setMode` code 49; `IActivityClientController.setRequestedOrientation` code 29 (`SERVICE_ILLEGAL_STATE`) |

### Open failure: Element Classic

- Failure: `java.lang.IllegalStateException: illegal state in atms: activity token 0xf7 is not live` in `OnboardingActivity.onCreate` during `setRequestedOrientation`.
- Root cause: `OnboardingActivity` starts `MainActivity` with `FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_CLEAR_TASK` (`0x10008000`). `clear_task_for_reuse` marks the current task's activity record finished immediately. The same activity then calls `setRequestedOrientation` on its own token. `AtmsState::set_requested_orientation` rejects finished records with `IllegalState`.
- Stock AOSP behavior: `ActivityClientController.setRequestedOrientation` ignores a token that is not in a root task. It does not throw.
- Existing contract: `crates/acos-services/tests/requested_orientation.rs` explicitly requires finished and destroyed tokens to fail with `is not live`.
- Status: pre-existing on all inspected commits including `758885d29`, `3a412ca9f`, and `1fab6b7cb`; not caused by the two merges. Left open because changing it changes the documented item-10 contract.

## Item 9: JDWP merge and verification

| Check | Result | Detail |
|---|---|---|
| Merge `v0110/jdwp` | Pass | Clean merge; merge commit `3160cf477`. |
| Release build | Pass | `release_build` completed from a clean tree. |
| `net-echo-server.apk` fixture | Pass | Built with `ACOS_APP_ONLY=net-echo-server tools/build/build-apps.sh`. |
| `cargo test -j 4 -p acos-cli --test w_jdwp` | Pass | 1 test passed in 13.94 s; covers JDWP breakpoint, step, resume, `STOPPED_BY_DEBUGGER`, async `am start`, release negative twin, and TCP forward. |
| ADB acceptance harness | Pass | New run used port 5152 and a private HOME under `.cache/adb-live-item9`. All commands returned expected output. |
| ADB unit tests | Pass | `cargo test -j 4 -p acos-cli --bin acos -- adb::`: 22 passed. |

ADB acceptance results:

- `get-state` returns `device`; SDK is `34`; model is `ACOS ART`.
- `install`, `pm list packages`, `pm path`, `cmd package resolve-activity`, and `am start -W` work.
- `pidof`, `uiautomator dump`, XML `cat`, `wm size`, `wm density`, `settings get/put/get`, and `dumpsys activity/window/package` return expected values.
- `screencap -p` returns a 69,532-byte PNG with the correct magic bytes.
- `push` and `pull` round-trip matches the source APK SHA-256 (`f455f893...`).
- `run-as` lists app data directories; unknown shell commands return exit 127.
- Test APKs install; `am instrument` reports `OK (3 tests)`.
- `force-stop`, missing-APK install error, `root`, `remount`, and `forward tcp:12345 tcp:12345` match the contract.

## Contract and hygiene checks

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | 1, 14, and 4 passed |
| `cargo test -j 4 -p acos-services --test modules_doc` | 2 passed |
| `cargo test -j 4 -p acos-protocol --test schemas --test invariants --test roundtrip` | 2, 7, and 9 passed |
| `tools/verify/check-layout.sh` | `check-private: ok`, `check-layout: ok` |
| `git diff --check` | Clean |

## Not run

- No full workspace test suite and no full 50-app compat sweep.
- No Android Studio GUI, method tracing, native debugging, or `--suspend` JDWP run.
- No cross-check against a stock emulator for Element Classic orientation behavior.
- No benchmark or metrics refresh; this slice changed only behavior and tests.

## Risks and remaining work

- Element Classic remains `crash` because ACOS rejects `setRequestedOrientation` on a task-cleared record while AOSP ignores it. Decide whether to relax the item-10 stale-token contract for records cleared during a live lifecycle.
- Nextcloud logs one `IStorageManager.mkdirs` `SERVICE_ANDROID_EXCEPTION`.
- AnkiDroid logs one `IAppWidgetService.notifyProviderInheritance` unsupported call.
- `scenarios/wifi-first-use.yaml` still fails `cargo test -p acos-protocol --test scenarios` according to the W-JDWP report; this slice did not change it.
- Branch `v0110/integration` is local only; no commit was pushed.

# V091-W3 — deferred v0.9.0 review items

## Summary

| Item | Result |
|---|---|
| Branch | `v091/w3-deferred`, based on `origin/release/0.9.1` at `9228e7070` |
| 1. `remove_task` | Removes task/activities first, clears result links, clears `tops`, marks records finished, queues top-down `DestroyActivity{finished:true}`, then one `ResumeActivity` for the new top even in the same process. Unit tests and guest positive/negative scenarios pass. |
| 2. Battery off extras | Six stock zero extras added to the no-battery and missing-battery intents; battery tests updated. Kept `plugged=0` because AOSP has no battery-less AC-online default (evidence below). |
| 3. WebView zoom controls | Both `setBuiltInZoomControls` and `setDisplayZoomControls` refuse only the effective state `builtInZoomControls && displayZoomControls`; provider Java, generator, host settings path and scenarios updated. |
| 4. Pinch viewport clamp | Pinch reads `meta[name=viewport]` via `Runtime.evaluate` on pinch start and clamps to `minimum-scale`/`maximum-scale`, with `user-scalable=no`/`0` disabling pinch. Positive and negative scenarios pass. |
| 5. Real framework.jar overlay test | Added to `tools/build/test_framework_overlay.py`; runs against the stock jar when present and skips loudly when absent. 5/5 tests pass. |
| Unit tests | `acos-services`: 1155 passed, 0 failed, 2 ignored. `acos-cli` (`ACOS_ALLOW_ART_SKIP=1`): 574 passed, 0 failed, 30 ignored. `acos-webview --lib`: 39 passed. MCP docs/guide/documentation_args: 19 passed. `modules_doc`: 2 passed. |
| Scenarios | All changed/new positives pass; all negative twins fail with the expected code (`ASSERTION_FAILED` or `APP_CRASHED`). Required regressions `counter`, `gaten-home`, `webview-settings*`, `webview-zoom*`, pinch, and all compat-calls scenarios pass. |
| Layout check | `tools/verify/check-layout.sh`: ok. |

## Item details

### 1. `remove_task` (`crates/acos-services/src/atms.rs`)
- Removes the task from `ams.tasks` and its activities from `ams.activities` before tearing down the task.
- Clears `AtmsState.activities` `result_to` links that point into removed tokens and removes `tops` entries for removed tokens.
- Marks live records finished and queues `DestroyActivity{finished:true}` top-down (reverse order of the task stack).
- Resolves the next top task (falling back to `previous_top` if needed), and queues exactly one `ResumeActivity` for it even when it shares the removed task's process tag; withdraws pending pause/stop for that activity and updates `tops`/published top.
- Added three unit tests in `crates/acos-services/tests/app_tasks.rs`: same-process lower-task resume, multi-process task destroy/resume ordering, and no result delivery to a destroyed activity.
- Support added for `FLAG_ACTIVITY_MULTIPLE_TASK` (`0x08000000`) in `crates/acos-services/src/ams.rs` so the compat-calls fixture can open a second task alongside `FLAG_ACTIVITY_NEW_TASK` (forces a fresh task instead of bringing an existing matching task to front).
- Guest scenario `scenarios/w3-remove-task-second-task.yaml` launches compat-calls with `second_task: true`, opens `SecondActivity` with `NEW_TASK|MULTIPLE_TASK`, calls `finishAndRemoveTask`, and asserts the lower `MainActivity` is resumed and drawn (`main resumed=2`, `main drawn=N`). Negative twin `scenarios/negative/w3-remove-task-second-task-lower.yaml` expects `ASSERTION_FAILED` on `main resumed=1`.

### 2. Battery off extras (`crates/acos-services/src/modules/battery.rs`)
- Added `invalid_charger`, `max_charging_current`, `max_charging_voltage`, `charge_counter`, `android.os.extra.CYCLE_COUNT`, and `android.os.extra.CHARGING_STATUS`, all `Int(0)`, to both the no-battery sticky intent and the missing-battery behavior.
- `crates/acos-services/tests/battery_module.rs` asserts all six extras are present with value 0.
- Plugged stayed `0`: checked upstream AOSP `platform/system/core` `android14-release` (and android13/main) `healthd/BatteryMonitor.cpp`; there is no automatic `chargerAcOnline = true` when no battery is present (the nearby comment only describes typical battery-less hardware). The local `.cache/aosp` checkout lacks `hardware/interfaces`, so the upstream health HAL path was used as the evidence.

### 3. WebView zoom controls
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/WebSettingsChromium.java`: both `setBuiltInZoomControls(true)` and `setDisplayZoomControls(true)` throw `UnsupportedOperationException` only when the resulting state has both switches on. Turning one off is accepted, and `setDisplayZoomControls(true)` with built-in controls off is accepted.
- `tools/build/gen-webview-provider.py` emits/checks the same behavior (`--check` passes).
- Host `crates/acos-webview/src/view.rs` settings path now records the effective state and rejects only the both-on case.
- Updated `scenarios/webview-zoom.yaml`, `scenarios/negative/webview-zoom-controls-reject.yaml` fixture sequence, `fixtures/apps/webview-settings-probe/.../MainActivity.java`, and added `scenarios/negative/webview-zoom-builtin-reject.yaml`.

### 4. Pinch viewport clamp
- `crates/acos-webview/src/view.rs`: added `PageScaleLimits`/`parse_viewport_scale_limits` and `read_page_scale_limits` (one `Runtime.evaluate` per pinch start reading the viewport meta content). Defaults are 0.25..=5.0; `user-scalable=no`/`0` disables pinch; explicit minimum/maximum clamp the page scale.
- Added unit test `viewport_meta_limits_clamp_pinch_scale` and updated the existing pinch test.
- Added `fixtures/apps/webview-probe` pinch arm and scenarios `scenarios/webview-pinch-clamp.yaml` (`maximum-scale=2`, far pinch stays <= 2) and `scenarios/negative/webview-pinch-clamp-over.yaml` (expects `ASSERTION_FAILED` on `clamped=false`).

### 5. Framework overlay real-jar test
- `tools/build/test_framework_overlay.py` now includes a real-stock-jar test using `$ACOS_STOCK_FRAMEWORK_JAR` or `/home/Qui/Projects/acos/.cache/v090/framework.jar.pre-w6-backup`; it skips loudly when absent and only writes under repo `.cache/`. It never touches `.cache/art/sysroot`.
- Asserts `patched:bitmap` and `patched:viewroot` output, entries that were stored stay stored, zipalign passes, a second run reports already applied, and the inserted `setHwFeaturesInSwModeEnabled` call follows `setDensity` (dexlib2 dump verification).
- `tools/build/build-framework-overlay.sh` prints the applied-kinds line used by the assertions.
- Run result: `Ran 5 tests ... OK` (7.85s).

## Verification

### Cargo / Python / layout
| Command | Result |
|---|---|
| `cargo test -p acos-services` | 102 targets: **1155 passed, 0 failed, 2 ignored** |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` | 38 targets: **574 passed, 0 failed, 30 ignored** |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **19 passed, 0 failed** (docs 1, guide 14, documentation_args 4) |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `cargo test -p acos-webview --lib` | **39 passed, 0 failed** |
| `python3 tools/build/test_framework_overlay.py` | **5 tests OK** |
| `python3 tools/build/gen-webview-provider.py --check` | exit 0 |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

### Scenarios (ART, `--engine art`)
| Scenario | Result |
|---|---|
| `scenarios/w3-remove-task-second-task.yaml` | pass |
| `scenarios/negative/w3-remove-task-second-task-lower.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/webview-zoom.yaml` | pass |
| `scenarios/negative/webview-zoom-controls-reject.yaml` | fail as expected (`APP_CRASHED`, `setDisplayZoomControls(true)`) |
| `scenarios/negative/webview-zoom-builtin-reject.yaml` | fail as expected (`APP_CRASHED`, `setBuiltInZoomControls(true)`) |
| `scenarios/webview-pinch-clamp.yaml` | pass |
| `scenarios/negative/webview-pinch-clamp-over.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/webview-settings.yaml` | pass |
| `scenarios/negative/webview-settings-reject.yaml` | fail as expected (`APP_CRASHED`, `setMixedContentMode(0)`) |
| `scenarios/counter.yaml` | pass |
| `scenarios/gaten-home.yaml` | pass |
| `scenarios/w2-provider-string-authority.yaml` | pass |
| `scenarios/w2-compat-probe.yaml` | pass |
| `scenarios/w2-task-description-icon.yaml` | pass |
| `scenarios/w2-get-window-insets.yaml` | pass |
| `scenarios/w2-get-app-tasks.yaml` | pass |
| `scenarios/w2-get-profile-type.yaml` | pass |
| `scenarios/negative/w2-get-app-tasks-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/w2-task-description-icon-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/w2-get-window-insets-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/w2-provider-string-authority-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/w2-get-profile-type-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |

## Notes

- Docs updated: `docs/AGENT_GUIDE.md` and `docs/internals/decisions.md`. The guide overview wording was also trimmed by 31 bytes so the existing `acos_help` skeleton stays under its 3 KiB budget (base skeleton was 3096 bytes).
- WebView ART runs initially hit a stale shared broker (`BUILD_MISMATCH`) and a one-time engine download; after building `acos-webview` and letting the broker start, all WebView scenarios were rerun and passed as listed.
- Missing locally built fixtures `service-provider.apk` and `dialogs-menus.apk` were built with `tools/build/build-dogfood-apps.sh` (gitignored build outputs) so the full service test suite could run without skips.
- No binaries or run output committed; only source, scenarios, docs, and this report.

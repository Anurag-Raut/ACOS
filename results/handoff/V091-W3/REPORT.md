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

## Review fix A

Branch `v091/fix-a` (from `origin/release/0.9.1` `b4577c649`).

| Item | Result |
|---|---|
| Opus B1 compact tree subtree drop | Fixed: absorbed label rows are suppressed but their children are still walked; regression tree with card > group `Card` > clickable `Delete` + `Body text` returns all three rows. |
| Opus S1 + Neon S2 compact tree | Fixed: label host is only `clickable`/`long_clickable` (scrollable containers never take descendant labels and keep list headers); nested descendant labels require bounds containment. |
| Opus S3 + Neon S1 + NIT `remove_task` | Fixed to stock order: non-resumed activities destroyed bottom-up, resumed foreground top pauses, next surviving task's live top resumes, then top is destroyed; background removal queues no resume; finished top entries skipped; `previous_top` cleared when removed. Ordering unit test corrected and new unit tests added. |
| Neon B3 + Opus S6 compat `BLANK_WEBVIEW` | Fixed: final post-tap observe checks `has_placeholder_frame` and never falls back to stale nodes on empty tree; per-app/run unique screenshot path unlinked before capture; WebView needs >=3 distinct colours and >=1% non-dominant pixels (text rects need >=2 distinct colours and >=1% non-dominant pixels); occluded/offscreen nodes skipped with display-clipped bounds; Chromium error-page text detected via tree text (`CHROMIUM_ERROR_PAGE`). |
| Neon NIT 1 `d2_warm.py` | Fixed `Path`-vs-`str` comparison (`str(cg) not in set(self.extras)`). |
| Neon NIT 6 `test_framework_overlay.py` | Replaced hard-coded `/home/Qui` default with repo-relative `.cache/v090/framework.jar.pre-w6-backup`. |

### Units / python / docs / layout

| Command | Result |
|---|---|
| `cargo test -p acos-protocol` | 8 targets: **175 passed, 0 failed, 0 ignored** (after copying the local `camerax-probe.apk` fixture) |
| `cargo test -p acos-services` | 102 targets: **1157 passed, 0 failed, 2 ignored** |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` | 38 targets: **574 passed, 0 failed, 30 ignored** |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **19 passed, 0 failed** (docs 1, documentation_args 4, guide 14) |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `python3 tools/compat/test_run_app_set.py` | **22 tests OK** |
| `python3 tools/build/test_framework_overlay.py` | **5 tests OK (1 skipped: repo-local pre-w6 backup absent)** |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

### Scenarios (ART, `--engine art`)

| Scenario | Result |
|---|---|
| `scenarios/compact-tree-interactive.yaml` | pass |
| `scenarios/negative/compact-tree-interactive-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/tap-duplicate-bounds.yaml` | pass |
| `scenarios/gaten-home.yaml` | pass |
| `scenarios/counter.yaml` | pass |
| `scenarios/w3-remove-task-second-task.yaml` | pass |
| `scenarios/negative/w3-remove-task-second-task-lower.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/w2-compat-probe.yaml` | pass |

### Compact tree size (same full tree, old vs new compact)

Measured with a temporary protocol example calling the base and fixed `compact_nodes` on the same scenario full trees; bytes are compact nodes JSON and `--text` bytes.

| Tree | Nodes old -> new | Nodes JSON old -> new | Text old -> new |
|---|---|---|---|
| `gaten-home/tree/10.json` | 36 -> 36 | 10085 -> 10085 (0) | 944 -> 944 (0) |
| `tap-duplicate-bounds/tree/4.json` | 8 -> 9 | 2868 -> 3238 (+370, +12.9%) | 606 -> 676 (+70) |
| `counter/tree/2.json` | 4 -> 4 | 1336 -> 1336 (0) | 249 -> 249 (0) |
| `compact-tree-interactive/tree/2.json` | 8 -> 9 | 2870 -> 3240 (+370, +12.9%) | 607 -> 677 (+70) |

### Full compat set

Command: `python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks` (under `tools/art-runtime/run-exclusive.sh --task fix-a-compat-full2 -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`). First run caught a false `BLANK_WEBVIEW` on a 2-colour Gaten text rect; thresholds were split (WebView needs 3 distinct colours, text rects 2) and the full set rerun:

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

### Notes

- `remove_task` `///` doc states the stock `Task.removeActivities` / `finishIfPossible` order; no non-doc comments were added.
- Chromium error pages are recognized from tree `text`/`content_desc` markers and `ERR_*`/`DNS_PROBE_*` codes; if a Chromium error page carries no recognizable tree text, only the pixel-content checks apply (documented limitation).
- The shared `.cache/art/sysroot` was not touched; local fixtures copied from the main checkout are build output only and uncommitted.

## Review fix round 2 (D)

| Item | Result |
|---|---|
| Neon S-NEW-3 compat pixel check | Fixed: WebViews use their own content area with distinct colours >= 3 and either >= 1% non-dominant or >= 400 ink pixels; text nodes use >= 2 distinct colours and either >= 1% non-dominant or >= 32 ink pixels; `checked` now tracks unoccluded WebViews and fails when a WebView is present with 0 checked regions; `chromium_error_page` only scans WebView nodes/subtrees. Added positive and negative unit tests in `tools/compat/test_run_app_set.py`. |
| Neon NIT 3 `remove_task` pause | Fixed: foreground-top `PauseActivity` now carries `finished: true` (AOSP `ActivityRecord.makeActiveIfNeeded` uses `finishing` after `finishIfPossible`), and the existing ordering tests were updated. |
| Opus NIT 12 cross-task `RESULT_CANCELED` | Fixed: `remove_task` resets `result_code`/`result_data` on live removed-task activities whose `result_to` is outside the removed task and delivers the result via `deliver_result`; new test `remove_task_cancels_a_cross_task_result` asserts code 0 and delivery. AOSP `Task.removeActivities` / `ActivityRecord.finishIfPossible` / `finishActivityResults` read in `.cache/aosp` (`Task.java:1617-1655`, `ActivityRecord.java:3572-3625, 3667-3730, 6302`). |

### Verification

| Command | Result |
|---|---|
| `python3 tools/compat/test_run_app_set.py` | **28 tests OK** |
| `cargo test -p acos-services --no-fail-fast` | 102 targets: **1158 passed, 0 failed, 2 ignored** (local fixture APKs `service-provider.apk` and `dialogs-menus.apk` copied from the main checkout's build output first; they are uncommitted) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **19 passed, 0 failed** (docs 1, documentation_args 4, guide 14) |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

Scenarios (ART, `--engine art`):
| Scenario | Result |
|---|---|
| `scenarios/w3-remove-task-second-task.yaml` | pass, 5 steps |
| `scenarios/negative/w3-remove-task-second-task-lower.yaml` | fail as expected, `ASSERTION_FAILED` (expected `main resumed=1`, got `main resumed=2`), 4 steps |
| `scenarios/w2-compat-probe.yaml` | pass, 13 steps |

Full compat set (`python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`, under `tools/art-runtime/run-exclusive.sh --task fix2d-compat-full -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`):
| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

## Review fix round 3

| Item | Result |
|---|---|
| Opus N1 compat spinner false pass | Fixed in `tools/compat/run-app-set.py`: `uniform_regions` now subtracts visible, non-occluded non-WebView nodes (descendants, later siblings, overlays) that appear after the WebView in flattened preorder; `pixel_region_stats` subtracts row intervals, `None` stats are skipped, and masked-out regions contribute no sample. New tests cover spinner negative (`BLANK_WEBVIEW`), masking positive and negative. Threshold distinct colours: WebView >= 3, text >= 2. |
| Opus N2 / Neon SF-1 `remove_task` cross-task `RESULT_CANCELED` | Fixed in `crates/acos-services/src/atms.rs`: cross-task caller links are filtered to live (`!finished`, lifecycle != Destroyed); the canceled result is folded into `deliver_result` only when `next == caller` and the caller's process is attached, otherwise dropped with `result_to` cleared; `tops` is never touched for background callers and destroyed callers are never resumed. Unit tests in `app_tasks.rs` cover background removal not touching tops/resumes and foreground removal giving exactly one resume with result before `onResume`. |
| Neon SF-2 / Opus N3 popup pump stall + fixed `about:blank` delay | Fixed in `crates/acos-webview/src/view.rs`, `broker.rs`, `server.rs`: `PopupCorrelator` pairs `__acos_popup__` (from `Page.windowOpen`) and pending popup intent via non-blocking `VecDeque`s with a 500 ms deadline in `pump_once`, preserving user-gesture; resolved `opened_url` is passed to broker adoption. `view.create` adoption first does non-blocking `wait_for(is_document_pause, ZERO)` and only waits up to 1000 ms when the popup URL is not blank/empty; `about:blank` popups adopt without the fixed wait. Heavy tests: `about_blank_popup_adopts_without_the_fixed_wait` (< 500 ms) and adopted-popup navigation. |
| Neon SF-3 zoom setters | Fixed in `view.rs` (server `apply_settings` collects a tentative zoom pair and validates the final combined state via `resolve_zoom_settings`) and `WebViewChromiumCore.java` (`applyZoomSettings()` sends both keys in one `applySettings(JSONObject)` call). Scenario `webview-zoom.yaml` now asserts the reverse setter order; heavy test `zoom_pair_is_validated_by_final_state_regardless_of_key_order`; unit tests in `view.rs`. |
| Neon SF-4 / Opus N4 adopted popup settings | Fixed in `WebViewChromiumCore.java` and `server.rs`: provider sends `pendingSettings()` JSON only when `mAdoptTargetId != null`; `sCores.put` moved before `view.create` (rolled back with `sCores.remove` on failure); server `apply_create_settings` runs before `finish_deferred_init`, pump and navigation. POST body and `Referer` loss on adoption are documented as a limitation in `docs/AGENT_GUIDE.md`. Heavy test `adopted_popup_applies_child_settings_before_first_navigation`. |

### Threshold choice (N1)

The sparse full-screen WebView note case has 600 non-dominant pixels in a 120000 px viewport (0.5%). The 1% WebView threshold conflicts with keeping that case non-blank, so the thresholds are:

- **Large WebView** (both width and height >= 200): non-dominant fraction >= 0.005 (0.5%) is required (no ink floor); a single-colour WebView with a thin border stays blank.
- **Small WebView** (either side < 200): non-dominant fraction >= 0.01 or >= 400 ink pixels.
- **Text nodes**: non-dominant fraction >= 0.01 or >= 32 ink pixels.
- Masked/occluded/WebView-overlapping regions are excluded from stats; a WebView with no measurable masked region is skipped, and `checked` counts only unoccluded measured WebViews.

### Verification

| Command | Result |
|---|---|
| `python3 tools/compat/test_run_app_set.py` | **32 tests OK** |
| `cargo test -p acos-services --no-fail-fast` | **1159 passed, 1 failed, 2 ignored**; only failure is the known `apk_facts_cache` `cache_matches_fresh_reads_and_invalidates_on_change` (missing local file); `app_tasks` 11 tests pass |
| `ACOS_WEBVIEW_TEST=1 cargo test -p acos-webview` (isolated broker, all targets) | **99 passed, 0 failed** across targets (`broker` build filtered line included in totals) |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` | **574 passed, 0 failed, 30 ignored** across 38 targets |
| `python3 tools/build/gen-webview-provider.py --check` | exit 0 |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **19 passed, 0 failed** (docs 1, documentation_args 4, guide 14) |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

ART scenarios (under `tools/art-runtime/run-exclusive.sh --task fix3-webview-scenarios -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`, isolated sockets):

| Set | Result |
|---|---|
| `scenarios/webview*.yaml` (17) | all pass (`rc=0`, `verify: pass`) |
| `scenarios/negative/webview*.yaml` (16) | all fail as expected (`rc=1`): `settings-reject`, `zoom-builtin-reject`, `zoom-controls-reject` = `verify: crash` (`APP_CRASHED`), remaining 13 = `verify: fail` |
| `scenarios/w3-remove-task-second-task.yaml` | pass, 5 steps |
| `scenarios/negative/w3-remove-task-second-task-lower.yaml` | fail as expected, `ASSERTION_FAILED` |
| `scenarios/w2-compat-probe.yaml` | pass, 13 steps |

Joplin lead repro under ART (`.cache/joplin-lead-fix3/`, isolated broker):

- Visually inspected `b.png`: rendered note body ("Welcome to Joplin" / "Joplin is a free, open source note taking ...") is present.
- PNG 1080x2400, `frame_seq` 62; body rect `y=390..2400` has **740,821 non-white pixels** (any channel != 255) and **596,815 ink pixels** (min channel < 245); accessibility tree contains body text.

Full 10-app compat set (command below, under `tools/art-runtime/run-exclusive.sh --task fix3-compat-full3 -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`; no `--only`):

`python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

An earlier full run (`fix3-compat-full`) transiently reported Joplin `crash` with `PLACEHOLDER_CONTENT`; isolated `--only Joplin` and subsequent full runs (`fix3-compat-full2`, `fix3-compat-full3`) all returned `works`, matching the Joplin pixel/tree evidence above.

## Review fix round 4 (F)

Branch `v091/fix4-f` from `origin/release/0.9.1` (`ddb42d88e`).

| Item | Result |
|---|---|
| B1 later overlapping WebView masking | Fixed in `tools/compat/run-app-set.py`: later non-descendant siblings, including WebView siblings, mask an earlier WebView; each WebView is measured on its exposed interior. New test `test_later_overlapping_webview_masks_earlier_blank_webview`. |
| B2 shaded-frame inset | Fixed: WebView measurements use the interior after a size-bounded `min(8px, ceil(5%))` inset per side. New multi-shade 1-px border test expects `BLANK_WEBVIEW`. |
| S1 / Opus R4-1 ancestry + page text | Fixed: `collect_nodes` records WebView ancestor indices; descendants are never masks; validated page-text nodes count as content evidence for sparse pages. Tests: sparse note with page-text child at width 300 and 301 works; no-child sparse note width 300 and 301 stable; painted 2-colour text-only page with page-text children works; all existing verdicts (including native spinner `BLANK_WEBVIEW`) unchanged. Opus R4-3 (overlay listed before WebView by elevation) not fixed: tree has no z-order/elevation field to distinguish it from an underlying sibling. |
| B8 protocol area overflow | Fixed: `Bounds::width_i64`/`height_i64` widen edges before subtracting; `compact_area` is i128. Unit tests cover edges `-1` and `i32::MAX` (4,611,686,018,427,387,904), full `i32` range (18,446,744,065,119,617,425), and compacting a clickable leaf with `[-1,0][2147483647,10]`. |
| B4 `webview-files` symlink setup | Fixed in `fixtures/apps/webview-settings-probe/.../MainActivity.java`, `scenarios/webview-files.yaml`, new `scenarios/negative/webview-files-symlink-missing.yaml`: fixture writes a readable non-sensitive target `/data/app-data/wv-files-target.txt` outside the app-private dir, creates the symlink, and verifies `Files.isSymbolicLink` plus control reads of both target and link outside WebView. Logs `files setup symlink=present target-read=ok` or `files setup FAILED` and refuses to load the page. A second probe WebView navigates to the symlink and logs the normalized refusal reason `symlink error=net::ERR_ACCESS_DENIED`, distinct from missing-file `ERR_FILE_NOT_FOUND`. |

### Verification

| Command | Result |
|---|---|
| `python3 tools/compat/test_run_app_set.py` | **37 tests OK** |
| `cargo test -p acos-protocol` | lib **142 passed**; other targets **3 + 7 + 9 passed**; `scenarios` **9 passed, 1 failed** only the known `camerax-probe.apk` missing prereq. With `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol --test scenarios`: **10 passed** |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | **19 passed, 0 failed** (docs 1, documentation_args 4, guide 14) |
| `cargo test -p acos-services --test modules_doc` | **2 passed, 0 failed** |
| `tools/verify/check-layout.sh` | `check-layout: ok` |

ART scenarios (`--engine art`, isolated sockets under `run-exclusive.sh` + `guarded.sh --mem 12G --time 580`):

| Scenario | Result |
|---|---|
| `scenarios/compact-tree-interactive.yaml` | pass (5 steps) |
| `scenarios/negative/compact-tree-interactive-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/tap-duplicate-bounds.yaml` | pass |
| `scenarios/negative/tap-duplicate-bounds-wrong.yaml` | fail as expected (`INPUT_NOT_HANDLED`) |
| `scenarios/gaten-home.yaml` | pass |
| `scenarios/negative/gaten-home-wrong.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/webview-files.yaml` | pass (14 steps) |
| `scenarios/webview-files-deny.yaml` | pass |
| `scenarios/webview-files-disabled.yaml` | pass |
| `scenarios/negative/webview-files-disabled-served.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/webview-files-fromurls-served.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/webview-files-outside-served.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/webview-files-symlink-served.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/webview-files-traversal-served.yaml` | fail as expected (`ASSERTION_FAILED`) |
| `scenarios/negative/webview-files-symlink-missing.yaml` | fail as expected (`ASSERTION_FAILED`) |

Full 10-app compat set (`python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`, under `tools/art-runtime/run-exclusive.sh --task fix4f-compat-full -- tools/guard/guarded.sh --mem 12G --time 580 -- ...`, isolated sockets):

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

## Review fix round 5 (H)

Branch `v091/fix5-h` from `origin/release/0.9.1` (`238784281`). Findings addressed: REVIEW5_ASTRA F1, F2, F4 and REVIEW5_OPUS N5-1. File set: `tools/compat/run-app-set.py`, `tools/compat/test_run_app_set.py` only.

### What changed
- **Candidates (F2):** node ancestry (`_parent`, `_has_children`) is recorded while flattening the tree. Only innermost visible WebView candidates (class contains `WebView`, no visible WebView descendant) are checked; a wrapper never suppresses the inner WebView check.
- **Masks (F4):** for each innermost candidate, every visible leaf node that is neither an ancestor nor a descendant masks its rect in any tree order. Visible descendants without text are masked too (ProgressBar spinner, native children); text descendants are treated as page text. Non-leaf unrelated containers are not masks.
- **Measure:** only exposed pixels (inset interior minus masks) are measured; pass requires ≥1% non-dominant pixels and ≥3 colours. The old small/large split and 400-ink exception are gone.
- **Exposed area (rule 5):** under 25% of the inset area exposed returns `degraded / WEBVIEW_UNVERIFIED`.
- **Page text (F1 / N5-1):** a page-text node is judged only when its box lies inside the candidate's inset interior and at least half of the box is exposed (after masks). It counts as evidence only when that box itself is non-uniform on exposed pixels; a uniform exposed box is a failure. A wholly or mostly masked box gives neither evidence nor failure. Native text outside any checked WebView keeps the earlier check.

### Unit tests
Command: `python3 -I tools/compat/test_run_app_set.py` -> **Ran 48 tests, OK (0 failures)**.

Regression probes added (all fail on the old script except the third Opus case which was already `BLANK_WEBVIEW` there):
- REVIEW5_ASTRA F1: shaded perimeter + masked page text; Opus N5-1: page text under spinner, page text under FAB, page text under spinner with blank title elsewhere; masked and mostly masked page text on a painted page.
- REVIEW5_ASTRA F2: wrapper with white inner WebView + ProgressBar sibling; spinner child inside WebView; wrapper with painted text in inner WebView (positive).
- REVIEW5_ASTRA F4: overlay listed first; exposed interior under 25% -> `WEBVIEW_UNVERIFIED`.
- Fail-closed `WEBVIEW_UNVERIFIED` for a fully masked interior; bare sparse 3-band paint below 1% now `BLANK_WEBVIEW`.

Old-script check: `git show HEAD:tools/compat/run-app-set.py` run with the new tests -> **Ran 48 tests, FAILED (failures=11, errors=1)** (the 12th new probe `test_page_text_under_spinner_with_blank_title_elsewhere_is_blank` was already `BLANK_WEBVIEW` before).

Changed old positive cases (fail-closed, reported per brief):
- `test_sparse_note_width_300_and_301_verdict_is_stable`: previously `works` for a bare WebView with a 30×20 three-band paint and no page text (0.55% ink, <1%); now `degraded / BLANK_WEBVIEW` at both widths. The sparse note **with page text** (`test_sparse_webview_with_page_text_child_passes_at_300_and_301`) still passes.
- `test_sparse_fullscreen_webview_with_short_note_passes` renamed `..._is_blank`: same bare case now `degraded / BLANK_WEBVIEW`.
- `test_fully_masked_webview_is_degraded`: previously `BLANK_WEBVIEW` ("no unoccluded"); now `degraded / WEBVIEW_UNVERIFIED` ("only 0.0% ... exposed").
- No previously positive case changed to `WEBVIEW_UNVERIFIED`; all listed positive cases (sparse note with page text, text-only page, normal painted page) still pass.

### Real apps (full 10-app set)
Command (with isolated sockets `fix5h-session.sock` / `fix5h.sock`, `ACOS_FONT_DIR`, `ACOS_WEBVIEW_BIN`, `ACOS_WEBVIEW_PROVIDER_APK`, `ACOS_ART_BIN`, `ACOS_HOME`):
`tools/art-runtime/run-exclusive.sh --task fix5h-compat-full -- tools/guard/guarded.sh --mem 12G --time 580 -- python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

No app became `WEBVIEW_UNVERIFIED`; broker PID 454369 killed by PID after the run.

### Checks
- `bash tools/verify/check-layout.sh` -> `check-layout: ok`.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1 passed, documentation_args 4 passed, guide 14 passed.
- `cargo test -p acos-services --test modules_doc` -> 2 passed.

## Review fix round 6 (J)

Branch `v091/fix6-j` from `origin/release/0.9.1` (`950dd7741afd84913bc8b76a04c297dce4dd3a03`). Findings addressed: REVIEW6_ASTRA H1/H2 and REVIEW6_OPUS N6-1/N6-2/N6-3. File set: `tools/compat/run-app-set.py`, `tools/compat/test_run_app_set.py` only.

### What changed
- **Candidates (H2):** `is_webview_node` uses the simple class name (after the last `.` or `$`) and requires it to end with `WebView`. `com.example.webview.LoadingIndicator`, `com.app.WebViewProgressBar` and `RNCWebViewWrapper` are not candidates; `android.webkit.WebView`, `RNCWebView`, `AcosWebView` and `Outer$SettingsWebView` are. Innermost visible candidates containing no visible candidate descendant are checked.
- **Masks (H1/N6-1):** every node overlapping a checked candidate, containers and leaves alike and including invisible/occluded nodes, masks its raw bounds unless it is an ancestor or a page-text descendant of the candidate. The `_has_children` exemption is gone. Non-text and native-text descendants are masked; page-text descendants are the only unmasked descendants.
- **Page-text evidence (rule 4 / N6-2):** requires `exposed * 4 >= box_area * 3` (≥75% exposed) and is computed with each owner mask dilated by `WEBVIEW_INSET_MAX_PX` (8 px) in every direction.
- **Native vs page text (N6-3):** tree page-text nodes are recognized only by an explicit `virtual: true` flag or a non-`android` class name. Descendants whose class is `android.widget.*` or `android.view.*` are native views: masked and never evidence. Unknown classes or other `android.*` subclasses give `degraded / WEBVIEW_UNVERIFIED` for that candidate when the WebView otherwise fails.
- **Fixtures:** the three existing positive page-text tests now mark page text (sparse note and wrapper with `virtual: true`/`android.widget.TextView`; text-only page with non-widget `org.chromium.ui.WebText`), and the page-text-under-overlay tests use `virtual: true`. This keeps all 48 existing test verdicts; current `LaunchMain.appendVirtualNodeJson` still emits `android.widget.TextView` with no `virtual` flag, so a real sparse-text page with only widget-class text children fails closed until that marker is emitted.

### Unit tests
Command: `python3 -I tools/compat/test_run_app_set.py` -> **Ran 61 tests, OK (0 failures)**.

Regression tests added (each fails against `950dd7741` `run-app-set.py`; old script run against the same 61 tests: **Ran 61 tests, FAILED (failures=12, errors=1)**):
- H1/N6-1: FrameLayout with ImageView child; FrameLayout with invisible child; second WebView with painted text; snackbar container; card container; app-bar container. All over blank WebViews and all `degraded / BLANK_WEBVIEW` (or `WEBVIEW_UNVERIFIED`).
- H2: native child classes with package substrings (`com.example.webview.LoadingIndicator`, `com.app.WebViewProgressBar`); RNC wrapper with native loading child; simple-class candidate classification.
- N6-2: FAB shadow halo beside page text; 50×50 masked overlay with 12 px halo where exposed remains 79% without dilation but drops below 75% with 8 px dilation. Both `degraded`.
- N6-3: native `android.widget.TextView("Loading")` child of a blank WebView -> `degraded / BLANK_WEBVIEW`; unclassified (`class=""`) text child -> `degraded / WEBVIEW_UNVERIFIED`.

### Real apps (full 10-app set)
Command (isolated sockets `fix6j-session.sock` / `fix6j.sock`, `ACOS_FONT_DIR`, `ACOS_WEBVIEW_BIN`, `ACOS_WEBVIEW_PROVIDER_APK`, `ACOS_ART_BIN`, `ACOS_HOME`):
`tools/art-runtime/run-exclusive.sh --task fix6j-compat-full -- tools/guard/guarded.sh --mem 12G --time 580 -- python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --keep-scratch`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 31 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

No app became `WEBVIEW_UNVERIFIED`; Joplin remains `works` (tree 31 nodes, no WebView check triggered). Broker PID 22506 killed by PID after the run; scratch removed.

### Checks
- `bash tools/verify/check-layout.sh` -> `check-layout: ok`.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> docs 1 passed, documentation_args 4 passed, guide 14 passed.
- `cargo test -p acos-services --test modules_doc` -> 2 passed.
- `git diff --check` clean; `.cache/target` deleted.

## Review fix round 6 (J2)

Branch `v091/fix6-j2`, from `origin/v091/fix6-j` (`e72db9821`).

| Item | Result |
|---|---|
| Guest marker | `LaunchMain.appendVirtualNodeJson` emits `"virtual":true` on every WebView page node; normal View nodes keep omitting the field. |
| Protocol + schema | `UiNode` has optional `virtual` (default false, `skip_serializing_if = "is_false"`); `crates/acos-protocol/schema/ui-tree.json` regenerated with `UPDATE_SCHEMA=1 cargo test -p acos-protocol --test schemas`. Parsed in `ui_node_from_json`, emitted by `tree_json_full` only when true, and kept by the compact tree alongside `selected`/`checked`. |
| Docs | `docs/AGENT_GUIDE.md` and `docs/AGENT_API.md` tree field lists now describe `virtual: true` as a WebView page node (`AccessibilityNodeProvider` virtual node), not an Android View. |
| `_text_node_kind` | `virtual: true` -> `page` (evidence, never masked). With a virtual marker in the tree, any non-virtual node under a WebView -> `native` (masked, not evidence). With no virtual marker anywhere (old build), Android-class or empty-class text under a WebView -> `ambiguous` (`WEBVIEW_UNVERIFIED` when otherwise blank); other non-virtual under-WebView text is native. |
| Compat tests | `python3 -I tools/compat/test_run_app_set.py`: **65 tests OK** (4 new cases: virtual page text on blank background is evidence; native `com.example.MyTextView` child of a blank WebView is not `works`; virtual page text covered by a native overlay is masked; old tree Android-class page text is `WEBVIEW_UNVERIFIED`). The existing painted text-only page fixture now marks its page nodes `virtual: true`. |
| Protocol / CLI / docs / layout | `cargo test -p acos-protocol`: **176 passed, 0 failed, 0 ignored**. `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: **578 passed, 0 failed, 31 ignored**. MCP docs/guide/documentation_args: **19 passed** (docs 1, documentation_args 4, guide 14). `modules_doc`: **2 passed**. `tools/verify/check-layout.sh`: `check-layout: ok`. |
| Fixture check | `cargo test -p acos-cli --test webview_virtual_tree -- --ignored --nocapture` under `run-exclusive.sh` + `guarded.sh`: **1 passed, 0 failed in 6.62 s**. It runs `scenarios/webview-probe.yaml`, reads the saved full `tree/*.json` artifacts, asserts the `"acos asset page"` node carries `virtual: true` and the native `"WebView created:"` node omits `virtual`. |
| WebView scenarios | All **19/19** top-level `scenarios/webview*.yaml` pass (table below). |
| 10-app compat set | All **10/10** `works` (table below). Joplin full saved tree `tree/51.json` in the kept scratch session: visible `RNCWebView` `[0,386][1080,2337]`; **270** nodes under the WebView, **270** with `virtual: true`, **0** non-virtual text descendants, **0** virtual nodes outside a WebView. Example page nodes: `android.widget.TextView` `"Welcome to Joplin!"` `[42,420][1037,536]` visible, `virtual: true`; `"Joplin is divided into three parts"` `[42,2192][1037,2279]` visible, `virtual: true`. Native React Native nodes omit the field. |
| Brokers | Own brokers (`j2.sock` PID 416895, `j2-compat.sock` PID 979862) killed by PID; no other processes touched. |

### WebView scenarios (`acos verify --engine art <scenario> --json`)

| Scenario | Result |
|---|---|
| `webview-assets` | pass |
| `webview-closed-popup` | pass |
| `webview-cookies` | pass |
| `webview-download` | pass |
| `webview-early-load` | pass |
| `webview-fair` | pass |
| `webview-files-deny` | pass |
| `webview-files-disabled` | pass |
| `webview-file-swap` | pass |
| `webview-files` | pass |
| `webview-history` | pass |
| `webview-late-load` | pass |
| `webview-pinch-clamp` | pass |
| `webview-probe` | pass |
| `webview-settings` | pass |
| `webview-statics` | pass |
| `webview-windows-off` | pass |
| `webview-windows` | pass |
| `webview-zoom` | pass |

### 10-app set (`python3 -I tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --keep-scratch`)

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 15 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

## Review fix round 8 (M)

Branch `v091/fix8-m`, from `origin/release/0.9.1` (`8ab3508ad`).

| Item | Result |
|---|---|
| Producer | `LaunchMain.appendViewJson` emits `"webview":true` for every View where `v instanceof android.webkit.WebView` (subclasses and anonymous classes included, empty pages included). |
| Protocol + schema | `UiNode` has optional `webview` (default false, `skip_serializing_if = "is_false"`); `crates/acos-protocol/schema/ui-tree.json` regenerated with `UPDATE_SCHEMA=1 ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol`. Parsed in `ui_node_from_json`, emitted only when true in `tree_json_full` (`serve.rs`), kept in the compact tree beside `virtual` (`reply.rs`). |
| Docs | `docs/AGENT_GUIDE.md` and `docs/AGENT_API.md` document `webview: true` beside `virtual`. |
| Candidates (A7-1) | `is_webview_node` is now only `webview: true`; class-name suffix logic removed. Old trees with no `webview` marker but any class containing `webview` (case-insensitive) return `WEBVIEW_UNVERIFIED`. `chromium_error_page` uses the same marker candidate set. |
| Verdict per candidate | `works` requires (a) a visible `virtual:true` descendant with non-empty text, (b) exposed inset area >= 25% after every non-ancestor/non-own-virtual-page overlapping node is dilated by 8 px, and (c) exposed whole-page pixels non-uniform (>=3 colours, >=1% non-dominant). Failure of (b) or (a) is `WEBVIEW_UNVERIFIED`; uniform exposed pixels are `BLANK_WEBVIEW`. The old page-text pixel evidence path and ambiguous-text path were removed (whole-page masks are now dilated by 8 px too, A7-2). |
| Compat tests | `python3 -I tools/compat/test_run_app_set.py`: **71 tests OK** (67 prior tests kept or strengthened; 4 added: one `A7-1` test covering three subclass/anonymous class names with marker and old-tree blank+error cases, one `A7-2` shadow ring test, one `A7-2` shifted FAB-box test, one painted-page-with-virtual-text positive control). No prior probe became `works` over a blank page. |
| Protocol / CLI / docs / layout | `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol`: **176 passed, 0 failed, 0 ignored**. `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli`: **579 passed, 0 failed, 31 ignored**. MCP docs/guide/documentation_args: **19 passed** (docs 1, documentation_args 4, guide 14). `modules_doc`: **2 passed**. `tools/verify/check-layout.sh`: `check-layout: ok`. |
| Fixture check | `cargo test -p acos-cli --test webview_virtual_tree -- --ignored --nocapture` under `run-exclusive.sh` + `guarded.sh`: **1 passed, 0 failed in 10.60 s**. Extended to assert `ProbeWebView` host nodes carry `webview: true`, and page/native/non-WebView provider nodes omit `webview`. |
| WebView scenarios | All **19/19** top-level `scenarios/webview*.yaml` pass under isolated `fix8m` sockets. |
| 10-app set | All **10/10** `works`; no app became `UNVERIFIED`. Joplin stayed `works` (tree 15 nodes, 2 taps OK; page text present). |
| Brokers / cleanup | Own broker `/run/user/1000/acos-wv/fix8m.sock` killed by PID; `.cache/target` deleted. No other processes touched. |

### Review fix round 8 (M) verification commands

- `python3 -I tools/compat/test_run_app_set.py` -> 71 tests OK.
- `UPDATE_SCHEMA=1 ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol` -> schema refreshed.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol` -> 176 passed, 0 failed, 0 ignored.
- `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-cli` -> 579 passed, 0 failed, 31 ignored.
- `tools/art-runtime/run-exclusive.sh --task fix8-m -- tools/guard/guarded.sh --mem 12G --time 580 -- cargo test -p acos-cli --test webview_virtual_tree -- --ignored --nocapture` -> 1 passed, 0 failed.
- `python3 -I tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --keep-scratch` (under `run-exclusive.sh` + `guarded.sh`) -> 10/10 works (same rows as the round 6 table above, including Joplin works).
- `acos verify --engine art scenarios/webview*.yaml --json` (19 scenarios, under `run-exclusive.sh` + `guarded.sh`) -> 19/19 pass.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> 1/14/4 passed.
- `cargo test -p acos-services --test modules_doc` -> 2 passed.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.

## Review fix round 9 (P)

Branch `v091/fix9-p`, from `origin/release/0.9.1` (`712bdcf01`). File set: `tools/compat/**`.

| Item | Result |
|---|---|
| A8-1 text-box ink | Every visible `webview:true` host now needs at least one owned visible `virtual:true` text node whose box, clipped to the host's visible bounds and screen and minus the host's 8 px dilated masks, is >=50% exposed and has >=2 colours and >=1% non-dominant pixels. Whole-page gates stay. Paint elsewhere, including a 12 px sibling-button ramp or an ancestor FrameLayout foreground, cannot satisfy the text-box requirement. |
| A8-2 host ownership | Every visible marked host is checked, not only innermost hosts. Virtual nodes belong only to their nearest marked ancestor; on an outer host nested marked hosts and their whole subtrees are ordinary masks. Any host `BLANK_WEBVIEW` -> `BLANK_WEBVIEW`; otherwise any host `WEBVIEW_UNVERIFIED` -> `WEBVIEW_UNVERIFIED`; only all hosts `works` -> `works`. |
| A8-3 clipped error | `chromium_error_page` now checks each visible marked host's own error text and owned visible virtual nodes whose box intersects that host's visible bounds (ownership plus intersection, not full containment). Evidence uses the same ownership and clipping. |
| Ambiguity | Missing bounds, zero-size visible area, or an owned text box less than 50% exposed (mask covers most) yields `WEBVIEW_UNVERIFIED`, never `works`. |
| Tests | Added Astra's probes: A8-1 sibling button 12 px ramp (with and without full-size virtual ImageView), A8-1 ancestor-foreground variant, A8-2 nested `com.app.Browser` and `com.app.CustomWebview`, A8-3 clipped Chromium error (clip at 10 and 0). Added positive control: two genuinely painted nested WebViews stays `works`. Existing tests strengthened: masked/mostly-masked page text on a painted page now `WEBVIEW_UNVERIFIED`; offscreen WebView with no visible area now `WEBVIEW_UNVERIFIED`; Chromium error subtree test updated to a properly owned virtual child (still `CHROMIUM_ERROR_PAGE`). |

### Verification

- `python3 -I tools/compat/test_run_app_set.py` -> **76 tests OK** (71 prior + 5 added).
- 10-app set under `run-exclusive.sh --task fix9-p` + `guarded.sh --mem 12G --time 580` with isolated `fix9-p` session/broker sockets:

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 15 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

No app changed verdict; Joplin stayed `works`.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> **19 passed** (docs 1, documentation_args 4, guide 14).
- `cargo test -p acos-services --test modules_doc` -> **2 passed**.
- Skipped: `cargo test -p acos-protocol` (no `acos-protocol` or docs changes in this brief).
- Cleanup: own WebView broker PID 53094 killed by PID; `.cache/target` deleted.

## Review fix round 10 (R)

Branch `v091/fix10-r`, from `origin/release/0.9.1` (`cc765e0b2`). File set: `tools/compat/**`. Findings: A9-1 (`REVIEW9_ASTRA.md`), plus lead-added N9-2/N9-4/N9-5 (`REVIEW9_OPUS.md`).

| Item | Result |
|---|---|
| A9-1 masks | Mask rect is `other ± 24 px` (`WEBVIEW_INSET_MAX_PX = 24`); a non-ancestor, non-owned node masks the host when its dilated rect intersects the host's clipped rect. Exposure gates stay 25% whole-host and 50% per text box. |
| A9-1 edge ink | `pixel_region_stats` counts exposed pixels having an exposed 4-neighbour (left/right/up/down) whose luminance differs by >= 48, with luminance `(299*R + 587*G + 114*B) // 1000` (0-255). `_box_has_ink` requires >= 8 edge pixels and >= 0.5% of exposed pixels; text-box colour-count rule was deleted. Whole-page gate keeps >= 3 colours and >= 1% non-dominant plus the same sharp-edge helper. |
| A9-1 probes | Added exact moved-Link 12 px ramp (`[20,110][90,138]` and clipped x=85) and 1080x744 touching-AppBarLayout 20-row gradient (plus 12-row and no-gradient checks). All return `BLANK_WEBVIEW`; base `cc765e0b2` returned `works` for the full probes. |
| N9-2 probes | Added X1 (Link 5 px left of FAB), X1b (text line 40% under FAB), X11 (1080x2400 toolbar+WebView+FAB with full-width paragraph boxes; tails 20/24, 24/24, 20/32, 14/16). All are degraded, none `works`; base returned `works` for X1, X1b and X11 (24/24). No extra 4 px mask-edge rule was needed. |
| N9-4 fixes | Owned virtual text nodes with missing/zero-area bounds, boxes with no intersection with the host visible rect, off-screen boxes, and boxes < 50% exposed are skipped (not `ambiguous`); host still needs one qualifying inked box or returns `WEBVIEW_UNVERIFIED`. Added X8 (empty/missing bounds), X9 (box under FAB), X10 (text above clipped host visible rect), all now `works`; base returned `WEBVIEW_UNVERIFIED`. |
| N9-5 fix | `chromium_error_page` checks all owned virtual nodes of a visible host regardless of their own `visible`/`occluded` flags. Added X4 (invisible and occluded error node); returns `CHROMIUM_ERROR_PAGE`. |
| Existing verdict change | A8-1 sibling-button ramp test now expects `BLANK_WEBVIEW` instead of `WEBVIEW_UNVERIFIED`: 24 px mask covers the whole 12 px shadow/button, leaving uniform white exposed interior; still degraded, not `works`. No positive fixture needed updating (existing fixtures use sharp band edges, not smooth gradients). Added dark-on-light and light-on-dark antialiased glyph positive controls; both `works`, and existing two-painted-nested-WebViews control stays `works`. |
| Tests | `python3 -I tools/compat/test_run_app_set.py` -> **86 tests OK** (76 prior + 10 added). New probes fail on base and pass after fix. |

### Ten-app set

Run under `run-exclusive.sh --task fix10-r` + `guarded.sh --mem 12G --time 580` with isolated `fix10-r` sockets and `.cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks --keep-scratch`:

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 29 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | works | - | launched, tree 15 nodes, 2 tap(s) OK |
| Breezy Weather 6.2.2 | Jetpack Compose | works | - | launched, tree 20 nodes, 2 tap(s) OK |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 7 nodes, 2 tap(s) OK |

No app changed verdict; Joplin stayed `works`.
- `python3 -I tools/compat/test_run_app_set.py` -> **86 tests OK**.
- `tools/verify/check-layout.sh` -> `check-layout: ok`.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` -> **19 passed** (docs 1, documentation_args 4, guide 14).
- `cargo test -p acos-services --test modules_doc` -> **2 passed**.
- Skipped: none.
- Cleanup: own WebView broker PID 192062 killed by PID; `.cache/target` deleted.

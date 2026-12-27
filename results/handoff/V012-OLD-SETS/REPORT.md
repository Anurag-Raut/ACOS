# V012-OLD-SETS report

## Summary

This report covers `v0120/regress` at `14748c1d8`. Fixtures (`tools/build/build-apps.sh`, `tools/build/build-dogfood-apps.sh`) and all five release programs were rebuilt before the final runs.

| Item | App | At `ef1ecf92c` | Root cause | Fix | Commit | Final 5-run result |
|---|---|---|---|---|---|---|
| 1 | ruNNNpe bridge 0.1.6 | degraded `APP_CRASHED`; enable request throws `AndroidRuntimeException: Activity could not be started for REQUEST_ENABLE` | `LaunchMain.java` returned `START_CANCELED` for a declined enable request before the host answer counted | Keep host `START_SUCCESS` / queued `RESULT_CANCELED` for the declined enable request | `bc6937f6d` | **5/5 works**, unsupported 0 |
| 2 | Bluetooth QR & Barcode to PC 2.3.3 | degraded `APP_CRASHED` | `IBluetoothManager` code 10 (`bindBluetoothProfileService`) unsupported after the new permission flow attached `hw.bluetooth` | Answer the manager group (codes 2, 4, 6, 9, 10, 11, 14, 18, 19, 20, 21) as a phone with Bluetooth off | `400e58b88` | **5/5 works**, unsupported 0 |
| 2 | Better Internet Tiles 3.1.2-fdroid | failed on telephony data-enablement calls | `ITelephony` code 113 (`isDataEnabledForReason`) and its neighbours unsupported | Answer `ITelephony` codes 107-114 as a phone with no SIM/data connection | `400e58b88` | **5/5 works**, unsupported 0 |
| 3 | Open Camera 1.57 | degraded `OBSERVATION_UNSETTLED` (`queue`) | The preview is an endless `SurfaceView` subclass (`MySurfaceView`); the settle proof matched only exact `SurfaceView`/`TextureView` class names | Recognise `SurfaceView`/`TextureView` subclasses as endless-animation nodes, still requiring visible content and rejecting layout/React surface views | `a1fca8b17` | **5/5 works**, unsupported 0 |
| 4 | MainTask 4.7.4 | degraded `BLANK_WEBVIEW`, text `Days` in an 8 px rect with 0 ink pixels | Compose reports scroll-clipped text bounds as a strip shorter than one line with no glyph pixels; the checker treated the clipped strip as unverified text | Ignore a short text strip clipped by a scroll viewport edge when that viewport contains another labelled node with ink | `7f2769a3b` | **5/5 works**, unsupported 0 |
| 5 | NouTube 0.7.12 | degraded `INTERNAL`; no guest probe sample in 750 ms | WebView `view.setVisibility` updates ran synchronously on the main thread; then an earlier painted sibling masks the WebView in the tightened WebView check | Send visibility updates off the main thread and guard unchanged updates (`641b192d6`); skip earlier sibling masks only for empty unpainted leaves (`ff9107cbf`, tightened `95d863b70`) | `641b192d6`, `ff9107cbf`, `95d863b70` | **FAIL: 0/5 works; 5/5 degraded `WEBVIEW_UNVERIFIED`** — `WebView rect [0,247][1080,2337] has only 0.0% of its inset area exposed` |
| 6 | ssrDroid 5.3.7-nightly | long-use task 27 failed `fill text "Pending edit"` 4/4 | Android keeps `config.db` in the device-protected directory because `moveDatabaseFrom` moves only a file already present in credential storage; profile id 1 keeps `Pending edit`, and manual Settings copy appends ` - copy` | Update the long-use step to fill the copied profile name Android shows; no product code change | `35ebabf5d` | **5/5 long-use pass** |
| 7 | NerdCalci 4.9.8 | long-use task 10 failed about half the runs | A `bwrap --clearenv` guest group had no session token and its launcher was reaped; teardown signalled only provable PIDs and missed the recorded guest group | Derive live groups from all `owned_pids()`; clear group IDs after teardown proves the session empty; add cleared-env regression test | `4d4fedefb` | **5/5 long-use pass** |
| 8 | Fast Draw 2.2.1 | unsupported `IWindowSession` code 18 (`setWallpaperPosition`) | Screen-session drag/wallpaper calls 12-24 were unattached | Answer drag and wallpaper codes 12-24 as no drag session / no wallpaper window; unit tests added | `cb20ddd5f` | **0/5 works; 5/5 degraded `OBSERVATION_UNSETTLED` (traversal)**, unsupported 0 (endless redraw stays as required) |

`14748c1d8` updates an existing `window_session_api34` test to pick code 28 (`startMovingTask`), because code 20 is now an answered wallpaper call.

## Corrections to earlier V012-OLD-SETS table

The earlier report claimed `works` for five apps. That test used an old `permissioncontroller.apk`, so the apps skipped the permission flow. With rebuilt fixtures, the five rows are corrected as follows:

| App | Earlier row | Actual at `ef1ecf92c` | Final result at HEAD |
|---|---|---|---|
| Bluetooth QR & Barcode to PC 2.3.3 | works (`6157c1565`) | Failed in `IBluetoothManager` code 10 after permission attach | **5/5 works** after `400e58b88` |
| ruNNNpe bridge 0.1.6 | works (`6157c1565`) | Failed `REQUEST_ENABLE` result handling in `LaunchMain.java` | **5/5 works** after `bc6937f6d` |
| Open Camera 1.57 | works (`ea38b8080`) | Degraded `OBSERVATION_UNSETTLED` (`queue`) on endless `MySurfaceView` | **5/5 works** after `a1fca8b17` |
| MainTask 4.7.4 | works (`e9e767e41`, `62b45c9ac`) | Degraded `BLANK_WEBVIEW` on clipped `Days` strip | **5/5 works** after `7f2769a3b` |
| NouTube 0.7.12 | works | Degraded `INTERNAL`; no guest probe sample in 750 ms | **FAIL: 5/5 degraded `WEBVIEW_UNVERIFIED`** after the tightened WebView rule |

Other earlier V012-OLD-SETS rows (NewPipe, Organic Maps, CO3, Resticopia, Photo Light Meter, Fluffy, PaperCraft, Open Surge, Kreate) are not changed by this task; their earlier results and commits remain in history.

## Item details

### 1. ruNNNpe (`bc6937f6d`)

The host already answered an implicit `ACTION_REQUEST_ENABLE` as the user declining. The guest hook near `start-activity-unresolved` returned `START_CANCELED` before the host answer counted. The fix keeps the host `START_SUCCESS` and queued `RESULT_CANCELED`, so the app receives `RESULT_CANCELED` and starts normally.

### 2. Bluetooth QR, Better Internet Tiles (`400e58b88`)

The new permission flow made Bluetooth QR reach `IBluetoothManager` code 10 (`bindBluetoothProfileService`). The manager group (unregister, enable-without-auto-connect, GATT, profile bind/unbind, factory reset, BLE app presence, hearing-aid support, HCI snoop log mode) now answers as a phone with Bluetooth off: no profile is bound, no GATT binder exists, and state-changing calls report honest disabled results.

Better Internet Tiles reached `ITelephony` code 113 (`isDataEnabledForReason`) and its neighbours. Codes 107-114 (allowed network types, data enabled, user data enabled, manual network selection) now answer as a phone with no SIM and no data connection. Unit tests are in `crates/acos-services/tests/tail_modules.rs` and `crates/acos-services/tests/telephony_module.rs`.

### 3. Open Camera (`a1fca8b17`)

After the camera permission flow reached the real app state, Open Camera kept the settle queue busy with its endless preview `MySurfaceView`. The endless-animation proof only recognised exact `SurfaceView` and `TextureView` class names. The rule now recognises subclasses of `SurfaceView`/`TextureView`, and still requires visible labelled content. `ReactSurfaceView` and large surfaces without visible content stay rejected. Tests are in `tools/compat/test_run_app_set.py`.

### 4. MainTask (`7f2769a3b`)

Compose reported the text `Days` at the bottom edge of a scroll viewport with clipped bounds of 8 px height and zero ink pixels. The checker treated that clipped strip as unverified text and returned `BLANK_WEBVIEW`. The fix ignores a short text strip clipped by a scrolling viewport edge when the viewport contains another labelled node with ink pixels. Tests cover both the painted-content case and the blank case.

### 5. NouTube (`641b192d6`, `ff9107cbf`, `95d863b70`)

The first fault was the WebView provider sending `view.setVisibility` updates synchronously on the main thread. The fix sends those updates on a background call and skips unchanged states. That removed the no-probe-sample `INTERNAL` failure.

The final result remains a failure under the WebView mask rules: `WebView rect [0,247][1080,2337] has only 0.0% of its inset area exposed`. The tightened rule (`95d863b70`) skips an earlier sibling only when it is an empty leaf view with no text, hint, description, click, children, or image/button/progress/surface/texture class. A painted earlier sibling stays a mask. The rule was not widened for NouTube.

### 6. ssrDroid (`35ebabf5d`)

`App.onCreate` calls `moveDatabaseFrom` for `config.db`. Android's `ContextImpl` moves only files that already exist in the credential directory. Since `a888429d5` keeps device-protected and credential data separate, `config.db` stays in the device-protected directory and profile id 1 keeps the name `Pending edit`. Manual Settings copy appends ` - copy` in `onMenuItemClick`. The long-use step now fills `Pending edit - copy`, which is what Android shows. Five of five runs pass with this test correction.

### 7. NerdCalci (`4d4fedefb`)

A guest whose environment was cleared (`bwrap --clearenv`) carries no session token, and its launcher is reaped during shutdown. Only proof-1 group membership named the live guest, so teardown reported `PROCESS_TREE_DIRTY` and never signalled the recorded guest group. `owned_live_groups` now derives groups from all `owned_pids()`, and a proven-empty session still clears its group IDs. A cleared-env regression test is in `crates/acos-cli/src/engine/art_tests.rs`.

### 8. Fast Draw (`cb20ddd5f`)

`IWindowSession` code 18 (`setWallpaperPosition`) was unsupported. The fix answers the drag group (codes 12-17) and wallpaper group (codes 18-24) as no drag session and no wallpaper window. Unit tests are in `crates/acos-services/src/window_session.rs`. Fast Draw now reports `unsupported_api_count: 0`; it remains degraded `OBSERVATION_UNSETTLED (traversal)` because the app redraws endlessly, which is the required behaviour.

## Checking-rule changes and affected results

Only `tools/compat/run-app-set.py` checking rules changed on this branch. The complete diff is `git diff ef1ecf92c..HEAD -- tools/compat/run-app-set.py`.

| Rule change | Commit | What changed | Apps whose result changes because of the rule |
|---|---|---|---|
| Clipped text strip by scroll viewport | `7f2769a3b` | Ignore a text strip shorter than one line clipped by a scroll viewport edge when the viewport contains another labelled node with ink | MainTask: `BLANK_WEBVIEW` → works |
| Endless `SurfaceView`/`TextureView` subclasses | `a1fca8b17` | Recognise subclasses as endless animation nodes when visible content exists; keep rejecting layout and React surface views | Open Camera: `OBSERVATION_UNSETTLED` (`queue`) → works |
| Earlier sibling WebView masks | `ff9107cbf`, tightened `95d863b70` | Skip an earlier sibling as a mask only when it is an empty, unpainted leaf view; a painted earlier sibling stays a mask | NouTube: works at `ff9107cbf` → degraded `WEBVIEW_UNVERIFIED` at `95d863b70` (final failure); Joplin can report `WEBVIEW_UNVERIFIED` when its full-screen React Native modal is present (`WebView rect [0,386][1080,2337]`, 0.0% exposed), while a single-sweep sample without the modal reports works |

WebView rule tests: the selected Python compat test run in `.cache/webview-rule-tests.log` passed (87 tests, including the new earlier-sibling and viewport tests).

## Final app runs

Each listed app was run alone five times at HEAD `14748c1d8` with the final release build and rebuilt fixtures.

| App | Set | 5-run result | Unsupported APIs | Notes |
|---|---|---|---|---|
| ruNNNpe bridge 0.1.6 | new 100 | 5/5 works | 0 | declined enable request path |
| Bluetooth QR & Barcode to PC 2.3.3 | new 100 | 5/5 works | 0 | Bluetooth manager group |
| Better Internet Tiles 3.1.2-fdroid | set 2 | 5/5 works | 0 | telephony data group |
| Open Camera 1.57 | old 50 | 5/5 works | 0 | endless `MySurfaceView` proved |
| MainTask 4.7.4 | new 100 | 5/5 works | 0 | clipped text strip rule |
| NouTube 0.7.12 | ARM 30 | **0/5 works; 5/5 degraded** | 0 | `WEBVIEW_UNVERIFIED`, 0.0% WebView exposed |
| Fast Draw 2.2.1 | set 2 | **0/5 works; 5/5 degraded** | 0 | `OBSERVATION_UNSETTLED` (traversal), endless redraw |
| ssrDroid 5.3.7-nightly | long-use | 5/5 long-use pass | 0 | task 27, updated Android copy name |
| NerdCalci 4.9.8 | long-use | 5/5 long-use pass | 0 | task 10, cleared-env teardown |

## Full long-use list

The full 30-task long-use list ran once with `--no-retry`: **28/30 pass**, first-run time 273.5 s.

Failures (reported as failures):

| Task | App | Error | Baseline status |
|---:|---|---|---|
| 8 | Poop Log 1.2.0 | `step-05-swipe_540_1900_540_700: UNSUPPORTED_BACKEND: acos-art: UNSUPPORTED_BACKEND: the real InputChannel accepted no gesture: input channel peer is closed` | Also failed in baseline `acos-long-use/results.json` and `long-use-rerun/results.json` |
| 24 | Track Work Time 1.1.27 | `final_text 'PM' not visible` | Also failed in baseline `acos-long-use/results.json` and `long-use-rerun/results.json` |

## 20-app worked sample

A single sweep of four worked apps from each set gave **20/20 works**:

| Set | Apps |
|---|---|
| Old 50 | Jerboa 0.0.88, Joplin 3.7.14, Breezy Weather 6.2.2, Material Files 1.7.5 |
| New 100 | Memo Game (Privacy Friendly) 1.1.3-google, MoLe 0.21.9, Lector 0.6.6, Binary Puzzle 1.0.2 |
| ARM 30 | Somn 0.2.3, Play Maker 1.15.2, Conversations 2.21.5+free, Horus 1.2.2 |
| ARM 30 set 2 | Maid Native 1.15.0, Remote Video Camera 42.10, SOS Ring 2.25.2, Every Door 6.0.0 |
| Set 2 | GymLoga 1.2, ToLoShare 1.0.38, Tirailleur 1.2.1, SoundTree Recorder 0.10.28 |

Recheck evidence, not counted as passes: a later separate per-app rerun got 17/20 with three transient `GUEST_EXITED` SIGKILL results (Joplin, Play Maker, SOS Ring); each passed an individual recheck. Later Joplin probes (3 runs) got degraded `WEBVIEW_UNVERIFIED` from the full-screen React Native modal window mask described above; the rule was not widened.

## Tests

Command:

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
unset ACOS_ART_SYSROOT ACOS_RUNTIME_DIR ACOS_HOME
export ACOS_ALLOW_ART_SKIP=1
tools/guard/guarded.sh --mem 10G --time 1500 -- timeout 1500 \
  cargo test --offline -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp
```

Result: **3347 passed, 0 failed, 39 ignored**, 255 `test result:` lines, and 8 `SKIP SUMMARY` lines totaling 20 environment-gated tests. `ACOS_ART_SYSROOT` must be unset for `root::tests::the_sysroot_is_the_one_the_launcher_resolves`.

## Open points

1. **NouTube fails the tightened WebView mask rule:** 5/5 degraded `WEBVIEW_UNVERIFIED`, 0.0% of the inset WebView area exposed. A painted earlier sibling covers the WebView. The rule must stay strict; do not widen it to pass NouTube.
2. **Joplin modal mask:** single-sweep sample works, but later probes with its full-screen React Native modal report degraded `WEBVIEW_UNVERIFIED` (0.0% exposed). Treat as an honest failure/intermittent state, not a pass.
3. **Fast Draw remains degraded `OBSERVATION_UNSETTLED` (traversal):** the wallpaper API calls are answered and unsupported count is 0; the app's endless redraw is unchanged as required.
4. **Poop Log 1.2.0 and Track Work Time 1.1.27 fail the long-use list:** both are pre-existing baseline failures, not regressions from this task.
5. **Sample rechecks:** three transient `GUEST_EXITED` SIGKILL results (Joplin, Play Maker, SOS Ring) passed individual reruns; investigate if required.
6. **ssrDroid has no product fix:** the test expectation was corrected to the profile name Android shows (`Pending edit - copy`), matching the earlier fixed behaviour.

## Commits

| Commit | Subject |
|---|---|
| `bc6937f6d` | fix(art): keep host start result for declined enable request |
| `400e58b88` | fix(bluetooth,telephony): answer manager group and data enablement calls |
| `cb20ddd5f` | fix(wms): answer IWindowSession drag and wallpaper group |
| `a1fca8b17` | fix(compat): prove endless animation for SurfaceView subclasses |
| `7f2769a3b` | fix(compat): ignore text strips clipped by a scroll viewport |
| `641b192d6` | fix(webview): send visibility updates off the main thread |
| `ff9107cbf` | fix(compat): ignore earlier sibling views as WebView masks |
| `35ebabf5d` | test(compat): expect the copied profile name that Android shows |
| `4d4fedefb` | fix(art): kill the recorded guest group after launcher exit |
| `95d863b70` | fix(compat): keep painted earlier siblings as WebView masks |
| `14748c1d8` | test(services): pick an unimplemented IWindowSession method |

Nothing pushed.

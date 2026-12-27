# V012-OLD-SETS report

## Summary

This report covers the V012 app fixes and the review fixes on branch `v0120/regress`. The fixtures and all five release programs were rebuilt at 12:11 on 2026-12-27 after all Rust and Java edits. Only the Python WebView mask rule and its test changed later. The final app runs used the rebuilt binaries and the final Python rule.

Final five-app counts: **ruNNNpe 5/5 works**, **NouTube 5/5 works**, **Joplin 5/5 works**, **ssrDroid 5/5 long-use pass**, and **NerdCalci 5/5 long-use pass**. NerdCalci also passed **10/10 alone** and **10/10 paired runs** with a second simultaneous active run. Joplin also passed a dedicated modal-window probe (1/1).

| Original item | App | Result | Root cause | Fix and commit |
|---:|---|---|---|---|
| 1 | ruNNNpe bridge 0.1.6 | **5/5 works**, unsupported 0 | Guest hook refused before the host declined-start answer counted; the first fix was too wide for every unresolved host start | Keep the host answer for the declined `ACTION_REQUEST_ENABLE` (`bc6937f6d`), narrowed to a marker with a queued result (`57a995c1d`) |
| 2 | Bluetooth QR & Barcode to PC 2.3.3 | **5/5 works**, unsupported 0 | Permission flow reached the attached `hw.bluetooth` manager group | Answer the manager group as a Bluetooth-off phone (`400e58b88`) |
| 2 | Better Internet Tiles 3.1.2-fdroid | **5/5 works**, unsupported 0 | `ITelephony` data-enablement calls were not answered | Answer `ITelephony` 107-114 as no SIM and no data (`400e58b88`) |
| 3 | Open Camera 1.57 | **5/5 works**, unsupported 0 | Endless preview `SurfaceView` subclass was not an endless-animation node | Accept `SurfaceView` and `TextureView` subclasses with visible content (`a1fca8b17`) |
| 4 | MainTask 4.7.4 | **5/5 works**, unsupported 0 | Compose reported a viewport-clipped `Days` strip with no ink | Ignore a viewport-clipped text strip when the viewport has another labelled inked node (`7f2769a3b`) |
| 5 | NouTube 0.7.12 | **5/5 works**, unsupported 0 | Main-thread visibility call failed the probe; later the old rule kept an earlier sibling as a mask | Send visibility updates on an ordered worker (`c52e43b04`) and use true drawing order for masks (`a40b086ae`) |
| 5 | Joplin 3.7.14 | **5/5 works**, unsupported 0; modal probe 1/1 works | The old mask rule treated an empty `ReactModalHostView` host and a higher dialog window as covering the whole page | Judge coverage from real drawing order and higher-window painted content (`a40b086ae`) |
| 6 | ssrDroid 5.3.7-nightly | **5/5 long-use pass** (`Test profile`) | Android keeps `config.db` in device-protected storage, and Settings copies the profile with ` - copy` | Keep the test text that matches Android (`35ebabf5d`) |
| 7 | NerdCalci 4.9.8 | **10/10 alone and 10/10 paired runs pass**; final 5/5 long-use pass (`Calc notes`) | The old script killed the shared network helper; the cleared-env group change removed the F4 ownership protection | Revert `4d4fedefb` with its test (`8a9ba9fe5`) |
| 8 | Fast Draw 2.2.1 | degraded `OBSERVATION_UNSETTLED` (traversal), unsupported 0 | Drag and wallpaper calls were unsupported; the endless redraw stays as required | Answer drag/wallpaper calls (`cb20ddd5f`); report `performDrag` as a soft unsupported API (`80c550507`) |

The unit-test update `14748c1d8` picks unimplemented `IWindowSession` code 28 `startMovingTask`, because code 20 is now an answered wallpaper call.

## SIGKILL and shared network helper

The old `serve_pids` in `tools/compat/run-app-set.py` and `tools/compat/run-long-use.py` stopped every process with `serve` in its arguments that had the run's `ACOS_RUNTIME_DIR`. The shared `acos-netd serve` process inherits that variable from the Host. The end of one run therefore killed the network helper and the apps of every other active run. This produced `GUEST_EXITED` with exit 137. The reviewer reproduced the failure with and without `4d4fedefb`, and the failure disappeared with the fix. Commit `09d272af7` now stops only processes whose program name is `acos` and whose arguments contain `serve`.

Every result taken while two runs were active before `09d272af7` was suspect. All final evidence was rerun after the fix: NerdCalci alone and in pairs, the five-app runs, the focused long-use runs, and the two simultaneous 20-app sweeps. The final logs contain no SIGKILL result.

## Review fixes and evidence

### 1. Revert `4d4fedefb` (NerdCalci)

`8a9ba9fe5` reverts `4d4fedefb` and removes its cleared-env regression test. `owned_live_groups` again signals only groups that hold a pid from `provable_pids`. The recorded group id alone is not proof of ownership.

With the fixed scripts, NerdCalci long use passed **10/10 alone** and **10/10 paired runs**. Each pair had two simultaneous active runs, so 20 paired runs passed in total. Every run ended at `Calc notes`. The final focused long-use run also passed **5/5**. There was no `PROCESS_TREE_DIRTY` failure. The change therefore stays reverted with its test.

Local evidence: `.cache/nc-alone10.log`, `.cache/nc-par10.log`, `.cache/nc-par-1-a.log` through `.cache/nc-par-10-b.log`, `.cache/revfinal-longuse.log`.

### 2. Keep `35ebabf5d` (ssrDroid emulator evidence)

The steps ran on our own API 34 AVD at port 5702. The shared AVD used by another agent was not touched. After Save and relaunch, the UI hierarchy in `.cache/avd-run/step2.xml` contains the profile name **`Pending edit - copy`**. The final hierarchy `.cache/avd-run/step-final.xml` and screenshot `.cache/avd-run/ssr-final.png` show the copied profile and the final `Test profile`. The emulator therefore shows `Pending edit - copy`, not `Pending edit`. Keep `35ebabf5d`.

Cause: `App.onCreate` calls `moveDatabaseFrom` for `config.db`, and Android `ContextImpl` moves only files in credential storage. Because `a888429d5` keeps device-protected and credential data separate, `config.db` stays in device-protected storage and profile 1 keeps `Pending edit`. The Settings copy action appends ` - copy`. Final ssrDroid long use passed **5/5** with final text `Test profile`.

### 3. Ordered WebView visibility (`c52e43b04`)

`VisibilityDispatcher` uses one daemon worker per WebView for `view.setVisibility` updates. It skips unchanged `(visible, windowVisible)` states, sends changed states in call order, and does not wait behind page or frame work. It resets the tracked state on cancelled adoption and closes on destroy. `WebViewChromiumCore` now builds the parameters in one shared `visibilityParams` method. The duplicate visibility state code is removed.

The new test in `crates/acos-webview/tests/wv_fix_b.rs` compiles and runs a Java driver against the real dispatcher. The driver sends an initial state, 100 rapid toggles with a 1 ms sink delay, and a final hidden state. It checks all 101 deliveries in order, the last engine state `false,true`, deduplication, queue reset, and closed-dispatcher rejection.

### 4. Narrow the declined-start marker (`57a995c1d`)

`AmsState` now returns `START_DECLINED_WITH_RESULT = 0x2000_0000` only for an implicit `ACTION_REQUEST_ENABLE` start with `result_to != 0` and `request_code >= 0`. It queues one `RESULT_CANCELED` result. A request without a requester or with a negative request code returns `IllegalState` and queues no result.

`LaunchMain` maps the declined marker to `START_SUCCESS` for the app, so the app receives the queued result. Every other unresolved host start returns `START_CANCELED`, or null for a void method. Tests in `crates/acos-services/src/ams_tests.rs` and `crates/acos-art/src/service_control_hot_attach_tests.rs` cover the declined request, the no-requester refusal, and the unresolved-start refusal. Final ruNNNpe runs passed **5/5 works** with unsupported count 0.

### 5. True drawing order and actual coverage (`a40b086ae`)

`LaunchMain.appendViewJson` now serializes children in `childDrawingOrder` order. It falls back to `identityOrder` when no custom order is available. Tree order therefore matches the real drawing order for Z, translationZ, and custom sibling order. Public selectors do not change.

`tools/compat/run-app-set.py` now skips every view that is not drawn after the WebView, whatever its type. It keeps every view drawn after the WebView. The earlier empty-leaf exception is removed. `_is_layout_container` treats an empty unlabelled, non-clickable, non-virtual host without a hint or painting leaf class as a layout container. A layout container in a higher window does not mask the full WebView bounds when that higher window has painted content. A bare higher-window container still masks. The existing `Controls`, `Image`, `CardLayout`, and higher-window tests still pass. The new test `test_empty_host_and_higher_dialog_content_do_not_hide_visible_page` covers the empty host and higher dialog case.

**NouTube:** final **5/5 works** with unsupported count 0. The screenshot at `.cache/compat-run/90232/runtime/observe-90232-NouTube_0.7.12-1798354018077496080.png` was reviewed. It shows the rendered search bar, `Try searching to get started`, and the Home, Shorts, and Library navigation. The page is really visible.

**Joplin:** final **5/5 works** with unsupported count 0. A `--keep-scratch` probe at `.cache/compat-run/143168` kept a tree with both `webview: true` and `ModalHostView`; it returned works with tree 20 nodes and 2 taps. Its screenshot shows the Joplin import page with the `Save geolocation?` modal dialog on top, and page text is visible around the dialog. The earlier degraded tree and screenshot at `.cache/compat-run/92841` were checked against the final rule: `uniform_regions` returns none, 77.65% of the WebView inset is exposed, 20 page text nodes have ink, and `text_ok` is true. No class-name-only exception is used.

## WebView and checking-rule changes since `ef1ecf92c`

Every change to `tools/compat/run-app-set.py` checking rules since `ef1ecf92c`:

| Commit | Rule change | Affected apps |
|---|---|---|
| `a1fca8b17` | `SurfaceView` and `TextureView` subclasses count as endless-animation nodes when visible content exists. React/layout surface views and large surfaces without visible content stay rejected. | Open Camera changes from `OBSERVATION_UNSETTLED (queue)` to works. No product code changed. |
| `7f2769a3b` | `clipped_text_by_viewport` ignores a short text strip clipped at a scrolling viewport edge only when the viewport holds another visible labelled node with ink. A blank viewport still fails. | MainTask changes from `BLANK_WEBVIEW` to works. No product code changed. |
| `ff9107cbf`, tightened by `95d863b70`, superseded by `a40b086ae` | `ff9107cbf` skipped earlier siblings by pre-order tree order (`_painted_after`). `95d863b70` kept painted earlier siblings as masks and added an empty-unpainted-leaf exception. `a40b086ae` uses true drawing order from `LaunchMain`, skips every view drawn before the WebView, keeps every view drawn after it, removes the empty-leaf exception, and judges higher windows by their painted content. | NouTube changes from degraded `WEBVIEW_UNVERIFIED` to works 5/5. Joplin changes from degraded `WEBVIEW_UNVERIFIED` to works 5/5 and works in the modal probe. |

The WebView provider change `641b192d6` is not a Python checking rule. It removed NouTube's `INTERNAL` probe failure. The script lifecycle fix `09d272af7` is described in the SIGKILL section.

## Corrections to earlier rows

The earlier report's five `works` rows used an old `permissioncontroller.apk`, so the apps skipped the permission flow. Corrected results after the fixture rebuild and fixes:

| Earlier row | Earlier claim | Correct result |
|---|---|---|
| Bluetooth QR | works | **5/5 works** only after `400e58b88`; at `ef1ecf92c` it failed in `IBluetoothManager` code 10 |
| ruNNNpe | works | **5/5 works** only after `bc6937f6d` and the narrowed marker `57a995c1d`; at `ef1ecf92c` it failed `REQUEST_ENABLE` |
| Open Camera | works | **5/5 works** only after `a1fca8b17`; at `ef1ecf92c` it failed `OBSERVATION_UNSETTLED (queue)` |
| MainTask | works | **5/5 works** only after `7f2769a3b`; at `ef1ecf92c` it failed `BLANK_WEBVIEW` on the clipped `Days` strip |
| NouTube | works | **5/5 works** with the current binaries and final rule; the screenshot shows a rendered page. Earlier failures were real and are not hidden. |

## Original app causes

### Bluetooth QR and Better Internet Tiles (`400e58b88`)

Bluetooth QR reached `IBluetoothManager` code 10 `bindBluetoothProfileService` after the `hw.bluetooth` attach. The manager group answers as Bluetooth off across codes 2, 4, 6, 9, 10, 11, 14, 18, 19, 20, and 21. Better Internet Tiles reached `ITelephony` codes 107-114 and now receives no-SIM and no-data answers. Tests are in `crates/acos-services/tests/tail_modules.rs` and `crates/acos-services/tests/telephony_module.rs`. Both apps passed 5/5.

### Open Camera (`a1fca8b17`)

The app keeps `net.sourceforge.opencamera.preview.camerasurface.MySurfaceView` moving. The endless-animation proof accepts subclasses with visible content and rejects `ReactSurfaceView` and large surfaces without visible content. The final log records endless animation for `MySurfaceView [0,128][1080,2337]`. It passed 5/5.

### MainTask (`7f2769a3b`)

Compose reported the clipped `Days` text strip at the scroll viewport edge as 8 px high with zero ink pixels. The viewport has other labelled content with ink. `clipped_text_by_viewport` ignores only that clipped strip when a scrolling viewport has another visible labelled inked node. It passed 5/5.

### Fast Draw and point 8 gap (`cb20ddd5f`, `80c550507`)

`IWindowSession` code 18 `setWallpaperPosition` was unsupported. Codes 12-24 now answer as no drag session and no wallpaper window. `performDrag` returns a null token and queues a soft `UNSUPPORTED_ANDROID_API` note. `ServiceHost` carries the note and the binder peer writes it to `unsupported.jsonl`. Window-session and peer tests assert the note and log record.

Earlier Fast Draw runs were 5/5 degraded `OBSERVATION_UNSETTLED` (traversal) with unsupported count 0. The final current-binary `--keep-scratch` recheck also returned degraded `OBSERVATION_UNSETTLED`, cause `the last observation is not settled (traversal)`, with unsupported count 0. Both session `unsupported.jsonl` files are empty because this launch reached the wallpaper group calls, not `performDrag`. The `performDrag` soft-note path is proven by the unit and peer tests only. This is an evidence gap, not a pass claim.

## Full long-use list

The full 30-task `tools/compat/run-long-use.py` list ran once earlier in this task with `--no-retry`: **28/30 pass**, first-run time 273.5 s. After the review fixes, focused final long-use runs repeated ssrDroid and NerdCalci 5/5 each. The full 30-task list was not rerun after the review fixes.

Failures (reported as failures):

| Task | App | Failure | Baseline evidence |
|---:|---|---|---|
| 8 | Poop Log 1.2.0 | `step-05-swipe_540_1900_540_700: UNSUPPORTED_BACKEND: acos-art: UNSUPPORTED_BACKEND: the real InputChannel accepted no gesture: input channel peer is closed` | Also failed in baseline `acos-long-use/results.json` and `long-use-rerun/results.json`; passed `set2-long-use/results.json` |
| 24 | Track Work Time 1.1.27 | `final_text 'PM' not visible in live tree`; final tree had `3:58 AM` | Also failed earlier `acos-long-use/results.json` and `long-use-rerun/results.json`; passed `set2-long-use/results.json` |

## 20-app worked sample with two simultaneous sweeps

Two full sweeps A and B ran at the same time after the final fixes. Each sweep got **20/20 works on the first attempt**. All ten group runs exited with `rc=0`. No retries, app hangs, boot-image timeouts, or skipped apps occurred.

| Set | Apps |
|---|---|
| Old 50 | Jerboa 0.0.88, Joplin 3.7.14, Breezy Weather 6.2.2, Material Files 1.7.5 |
| New 100 | Memo Game (Privacy Friendly) 1.1.3-google, MoLe 0.21.9, Lector 0.6.6, Binary Puzzle 1.0.2 |
| ARM 30 | Somn 0.2.3, Play Maker 1.15.2, Conversations 2.21.5+free, Horus 1.2.2 |
| ARM 30 set 2 | Maid Native 1.15.0, Remote Video Camera 42.10, SOS Ring 2.25.2, Every Door 6.0.0 |
| Set 2 | GymLoga 1.2, ToLoShare 1.0.38, Tirailleur 1.2.1, SoundTree Recorder 0.10.28 |

Local evidence: `.cache/revsample20-two.log`.

## Tests

Command:

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
unset ACOS_ART_SYSROOT ACOS_RUNTIME_DIR ACOS_HOME
export ACOS_ALLOW_ART_SKIP=1
tools/guard/guarded.sh --mem 14G --time 3600 -- timeout 3600 \
  cargo test --offline -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp -p acos-webview -p acos-binder-peer
```

Result: **3695 passed, 0 failed, 39 ignored**, 286 test-result lines. `ACOS_ART_SYSROOT` must be unset for `root::tests::the_sysroot_is_the_one_the_launcher_resolves`.

`python3 tools/compat/test_run_app_set.py`: **204 tests passed, OK** in 42.644 s. The suite includes the earlier-sibling, higher-window dialog, empty host, clipped viewport text, and SurfaceView subclass tests.

## Open points

1. **Fast Draw remains degraded `OBSERVATION_UNSETTLED` (traversal):** its drag/wallpaper calls are answered and its endless redraw stays unchanged. The `performDrag` soft-note log has unit and peer test evidence only; the current Fast Draw run did not call it and kept an empty `unsupported.jsonl`.
2. **Poop Log 1.2.0 and Track Work Time 1.1.27 fail the earlier full long-use run:** both are pre-existing intermittent failures, not regressions from these commits. The full 30-task list was not rerun after the review fixes.
3. **Earlier open points remain unchanged:** Photo Light Meter SwiftShader FPCR trap, CO3 intermittent headless foreground crash, Resticopia Android `@Readable` rule, Fluffy permission kill, and PaperCraft/Open Surge emulator matches.

## Commits

Task commits:

| Commit | Subject |
|---|---|
| `bc6937f6d` | fix(art): keep host start result for declined enable request |
| `400e58b88` | fix(bluetooth,telephony): answer manager group and data enablement calls |
| `cb20ddd5f` | fix(wms): answer IWindowSession drag and wallpaper group |
| `a1fca8b17` | fix(compat): prove endless animation for SurfaceView subclasses |
| `7f2769a3b` | fix(compat): ignore text strips clipped by a scroll viewport |
| `641b192d6` | fix(webview): send visibility updates off the main thread |
| `35ebabf5d` | test(compat): expect the copied profile name that Android shows |
| `ff9107cbf` | fix(compat): ignore earlier sibling views as WebView masks |
| `4d4fedefb` | fix(art): kill the recorded guest group after launcher exit (reverted by `8a9ba9fe5`) |
| `14748c1d8` | test(services): pick an unimplemented IWindowSession method |
| `95d863b70` | fix(compat): keep painted earlier siblings as WebView masks |
| `e0cc4a4a6` | docs: update V012 old-sets regression report |
| `09d272af7` | fix(compat): keep the shared network helper when a run ends |
| `8a9ba9fe5` | revert(art): restore recorded group ownership proof |
| `57a995c1d` | fix(art,services): narrow declined-start success marker |
| `c52e43b04` | fix(webview): order visibility updates on one worker |
| `a40b086ae` | fix(compat): use drawing order and window content for WebView masks |
| `80c550507` | fix(wms): log performDrag as a soft unsupported API |

Earlier V012-OLD-SETS fixes not changed here: `5c91f527a` NewPipe, `877010bda` Organic Maps, `ea38b8080` Open Camera camera-less connect, `6157c1565` Bluetooth QR attach and ruNNNpe decline, `36fac0a86` CO3 parked data, `866aa3f2a` NativeActivity, `d7e57c7ff` Kreate receiver filter, `e9e767e41` BLAST flag, `62b45c9ac` RGBX buffers, `0cd981513` rotation bits, `0cdd21b72` BLAST dialog placement.

Nothing pushed.

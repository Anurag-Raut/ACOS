# V012-ROUND2 report

## Summary

| Item | Before | After |
|---|---|---|
| New 100, both / emulator | **78 / 84 (92.9 %)** | **81 / 84 (96.4 %)** |
| Old 50, both / emulator | **48 / 49 (98.0 %)** | **49 / 49 (100 %)** |
| All 150, both / emulator | **126 / 133 (94.7 %)** | **130 / 133 (97.7 %)** |
| New 100, ACOS works | 87 / 100 | 90 / 100 |
| Old 50, ACOS works | 49 / 50 | 50 / 50 |
| Previous reported score (new 100) | 55 / 82 | |

Closed by this work: RiPlay, MinLauncher, Key Mapper (new 100) and Unitto (old 50).
Still open: Matrix Rain, Valencia Transit, Assistral (emulator works, ACOS fails).
Both-side failures: 7 new-100 apps (old 50 has none). Exact causes are below.
No check or settle rule was relaxed. No guest app, daemon, process or cross-component protocol was added.

## Part 1: before measurement

All five programs (`acos`, `acos-art`, `acos-mcp`, `acos-netd`, `acos-webview`) came from clean commit `2be7f1c2e` (release build). `tools/build/build-apps.sh` built all fixtures. `run-app-set.py --retries 1` ran the new 100 and old 50 on ACOS. No emulator was started.

Stored emulator evidence from the new 100 and old 50 was re-scored with the current paint checks. Six new-100 apps have `FLAG_SECURE` screenshot failures, one has a tree failure (`Sudoku`), and two exited before a frame (`AELF`, `Neo Backup`); their recorded outcome is kept. One old-50 app (`Ente Auth`) has the same `FLAG_SECURE` screenshot failure. Stored `uiautomator` trees have no window markers or WebView virtual nodes, so window-scoped and WebView-text paint rules cannot be applied exactly to the emulator side. The recorded emulator outcome is kept for those apps.

### Before score by framework

New 100:

| Framework | Both / emulator |
|---|---|
| WebView | 22 / 23 |
| Views | 7 / 8 |
| Jetpack Compose | 29 / 33 |
| Flutter | 19 / 19 |
| React Native | 1 / 1 |
| **Total** | **78 / 84** |

Old 50 (grouped by actual app framework; this corrects the grouping in the first draft):

| Framework group | Both / emulator |
|---|---|
| Jetpack Compose (all variants, including Kotlin Multiplatform Compose) | 8 / 9 |
| Classic XML/Kotlin (all variants) | 23 / 23 |
| Material (Kotlin) | 2 / 2 |
| Flutter | 2 / 2 |
| React Native (all variants) | 5 / 5 |
| Other (Camera, Maps, Media, WebView) | 8 / 8 |
| **Total** | **48 / 49** |

### Before failures: emulator works, ACOS fails (7)

| App | Set | ACOS result | Cause |
|---|---|---|---|
| Matrix Rain Live Wallpaper 1.0.3 | new 100 | degraded APP_CRASHED | No activity handles `CHANGE_LIVE_WALLPAPER` |
| RiPlay 0.8.10 | new 100 | degraded OBSERVATION_UNSETTLED | Last observation not settled (`queue`) |
| MinLauncher 0.1.2 | new 100 | crash APP_CRASHED | No activity handles `MANAGE_DEFAULT_APPS_SETTINGS` |
| Valencia Transit Reloaded 0.1.1 | new 100 | crash APP_CRASHED | `UnknownHostException` for `www.fgv.es` |
| Assistral 3.2.8 | new 100 | degraded BLANK_WEBVIEW | Uniform white WebView; site returns HTTP 403 |
| Key Mapper 4.7.3-foss | new 100 | degraded APP_CRASHED | Null `ITelephonyRegistry.listenWithEventList` |
| Unitto Titanium yellow | old 50 | degraded TEXT_UNVERIFIED | Covered text `No history` not checked |

### Before failures: both sides fail

New 100: Track & Graph 10.5.1 (`launched`), Kreate 2.3.0-fdroid (`crash`), Kwik DEM (eur.rus) 1.11 (`launched`), Classical Music Tagger 1.11 (`degraded`), Stack Tower 3D 1.0.0 (`degraded`, second observation), Neo Backup 8.4.0 (`crash`), Clean Your TV 0.4.8 (`degraded`).

### Counter fixture baseline

Five `acos launch fixtures/build/apps/counter.apk --json` runs on clean `2be7f1c2e`, with a private runtime and the shared boot image:

| Run | CLI wall ms | Guest wall ms | Peak RSS MiB | Loaded classes |
|---|---|---|---|---|
| 1 | 2017.2 | 1643 | 692.1 | 2549 |
| 2 | 1535.2 | 1170 | 640.2 | 2549 |
| 3 | 1534.9 | 1167 | 640.4 | 2549 |
| 4 | 1506.6 | 1139 | 640.0 | 2549 |
| 5 | 1533.2 | 1158 | 640.6 | 2549 |

Median CLI wall: 1534.9 ms. Guest wall: 1139 - 1643 ms (median 1167 ms). Peak RSS: 640.0 - 692.1 MiB. Loaded classes: 2549 on every run.

## Part 2: corrections

| Brief item | Result | Change |
|---|---|---|
| a) `IActivityManager.getServices`, `getProcessesInErrorState` | Done | `getServices` returns only the caller's own running services from the activity manager state, with the unprivileged permission rule. `getProcessesInErrorState` returns the real running error state. `compat-calls-probe` starts its own service and reports its own and a foreign service query. |
| b) ignored uniform labels | Done | `run-app-set.py` records ignored minority uniform labels in evidence as `native_uniform_ignored` with text names and bounds. No app in either 150-app run produced this record (0 new, 0 old), so no emulator picture comparison was applicable. |
| c) Key Mapper telephony | Done | `telephony.registry` is published on first lookup and auto-attaches with an honest no-SIM state. `listenWithEventList` and removal answer true no-SIM state. Key Mapper works. |
| d) MinLauncher default apps settings | Done | The settings fixture declares and renders `MANAGE_DEFAULT_APPS_SETTINGS` with a Default apps page. `system.settings` auto-attaches when the DEX names a handled `android.settings.*` action, like permissions and webview auto-attach. MinLauncher works. |
| e) Matrix Rain live wallpaper chooser | Open | No guest activity handles `CHANGE_LIVE_WALLPAPER`. No new guest app was added, as the brief requires. |
| f) requested apps | Done except open items | Exact root causes are in the next table. |
| g) other emulator-works apps | Done except open items | RiPlay rule fixed. Valencia and Assistral are open. |

### f) exact root causes for the requested apps

| App | Root cause | Outcome |
|---|---|---|
| Stack Tower 3D 1.0.0 | The second strict observation timed out with reason `newer-store`: the newest frame sample had an older generation than the requested store generation. This app is not settled on the second observation. The emulator also fails (`launched`, 4 unclickable views). | Both fail; no rule relaxed. |
| Valencia Transit Reloaded 0.1.1 | The app resolves `www.fgv.es` and does not catch `UnknownHostException`. `network` is off by default (ADR-0030), so DNS fails. With explicit `network: real`, launch and observation pass. | Emulator works; open policy item. |
| Pocket Casts (split APKs) | `IMediaRouterService.getSystemRoutes` returned `UNSUPPORTED_ANDROID_API`; later MediaRouter2 system-session calls and `android.os.Debug` natives were missing; `RoutingSessionInfo` parcel had 3 transfer fields that the API 34 framework dex does not write. | Fixed: MediaRouter2 system session, API 34 14-field `RoutingSessionInfo` parcel, Debug native registration. Split APK works (tree 4 nodes, 2 taps). |
| Joplin 3.7.14, Jellyfin 2.7.3, Tuta Calendar 375.261202.1, AnkiDroid 2.25.3, Twire 2.12.3 | No fault on the combined v0.12.0 code. Each launches with a tree and 2 taps OK in Part 1 and Part 3. | Works before and after. |
| Unitto Titanium yellow | The covered text strip `No history` was under a later-painted opaque view. The checker skipped covered strips and reported `TEXT_UNVERIFIED`. | Fixed rule `covered_text_by_later_painted_view`: a later painted view with enough distinct colours and non-dominant area may cover the strip only if the same text node and bounds exist earlier in that window. Unit test keeps a truly blank page failing. Works. |
| RiPlay 0.8.10 | The app redraws one full-screen endless animation window. The checker required every tree node in the three endless-animation samples to be identical, including ineligible nodes and bounds. | Fixed rule: compare only eligible endless-animation nodes; prove changed pixels are confined to the eligible node. A truly blank page still fails. Works. |

### Other root causes corrected

- `RoutingSessionInfo` now matches the API 34 framework dex: 14 fields, ending at `mIsSystemSession`. A unit test asserts the field count and values.
- `android.os.Debug` is registered in the ART guest native-method list for framework Android native calls.
- Default-apps settings auto-attach is recorded in `docs/internals/decisions.md`; the module catalog in `docs/MODULES.md` is regenerated.
- The strategy for Valencia keeps the ADR-0030 default-off network policy. Options: (1) keep default off and let the runner opt in for network apps; (2) auto-attach `network: real` when the app declares `INTERNET`; (3) change the default. All need an owner policy decision. No option adds a new daemon or protocol.

## Part 3: after measurement

The final release binaries were built from commit `27dee311d`. `run-app-set.py --retries 1` ran all 100 new apps and all 50 old apps. New 100: first attempt 90 / 100 and after retries 90 / 100. Old 50: 50 / 50. No app hangs and no boot image timeouts.

### After score by framework

New 100:

| Framework | Both / emulator |
|---|---|
| WebView | 22 / 23 |
| Views | 7 / 8 |
| Jetpack Compose | 32 / 33 |
| Flutter | 19 / 19 |
| React Native | 1 / 1 |
| **Total** | **81 / 84** |

Old 50:

| Framework group | Both / emulator |
|---|---|
| Jetpack Compose (all variants, including Kotlin Multiplatform Compose) | 9 / 9 |
| Classic XML/Kotlin (all variants) | 23 / 23 |
| Material (Kotlin) | 2 / 2 |
| Flutter | 2 / 2 |
| React Native (all variants) | 5 / 5 |
| Other (Camera, Maps, Media, WebView) | 8 / 8 |
| **Total** | **49 / 49** |

### Remaining failures (10 new 100, 0 old 50)

| App | Emulator | ACOS | Exact root cause | Status |
|---|---|---|---|---|
| Matrix Rain Live Wallpaper 1.0.3 | works | degraded APP_CRASHED | `ActivityNotFoundException` for `CHANGE_LIVE_WALLPAPER`; ACOS has no live wallpaper chooser. | Open; no new guest app per brief. |
| Valencia Transit Reloaded 0.1.1 | works | crash APP_CRASHED | `UnknownHostException` for `www.fgv.es`; `network` is off by default (ADR-0030). | Open policy decision; explicit `network: real` works. |
| Assistral 3.2.8 | works | degraded BLANK_WEBVIEW | Cloudflare challenge/Turnstile returns HTTP 403 to headless Chromium; WebView stays uniform white. | Open; site anti-bot check, outside ACOS. |
| Track & Graph 10.5.1 | launched, no tappable targets | launched, no tappable targets | App first screen exposes no tappable target. | Both fail. |
| Kreate 2.3.0-fdroid | launched, no tappable targets | crash APP_CRASHED | `PlayerServiceModern` creation throws Ktor `ContentConvertException`; `registerReceiverWithFeature` returns a `SecurityException` for a missing exported flag (reported as code 19). | Both fail. |
| Kwik DEM (eur.rus) 1.11 | launched, no tappable targets | launched, no tappable targets | App first screen exposes no tappable target. | Both fail. |
| Classical Music Tagger 1.11 | launched, no tappable targets | degraded WEBVIEW_UNVERIFIED | Only 0.9 % of the WebView inset area is exposed; the paint rule cannot verify the page. | Both fail. |
| Clean Your TV 0.4.8 | degraded SCREENSHOT_FAILED | degraded OBSERVATION_UNSETTLED | Emulator blocks screenshots with `FLAG_SECURE`; ACOS last observation stays in the app `queue` and does not settle. | Both fail. |
| Stack Tower 3D 1.0.0 | launched, no tappable targets | degraded PLACEHOLDER_CONTENT | Second observation strict settle timeout with `newer-store`: newest sample generation is older than the requested store generation. | Both fail. |
| Neo Backup 8.4.0 | degraded APP_EXITED | crash GUEST_EXITED | App checks root, fails `su`, then calls `System.exit(0)` before its first frame. | Both fail. |

Emulator-only failures are not counted on the emulator side: 9 new-100 apps (6 `FLAG_SECURE` screenshots, `Sudoku` tree failure, `AELF` and `Neo Backup` exits) and old-50 `Ente Auth` (`FLAG_SECURE`). All of these work on ACOS except Neo Backup.

## Open list

1. Matrix Rain: live wallpaper chooser. Needs an owner decision on adding a guest chooser activity; the brief forbids a new guest app.
2. Valencia Transit: default network policy. Needs an owner decision among the three options above.
3. Assistral: Cloudflare HTTP 403 for headless Chromium. Not an ACOS fault.
4. Both-side failures (7 apps) are matches with the emulator, except Kreate shows an additional ACOS `registerReceiverWithFeature` security path. No emulator-works app was skipped.

## Tests and validation

| Check | Result |
|---|---|
| `python3 -I tools/compat/test_run_app_set.py` | 194 tests OK; includes blank-page negative tests for endless animation, covered text and ignored uniform labels. |
| `cargo test -p acos-services` | 1837 passed, 0 failed, 3 ignored across 155 test binaries; includes running-services, no-SIM telephony, MediaRouter, parcel and module tests. |
| `cargo test -p acos-art --lib` | 379 passed, 0 failed, 1 ignored; includes `android.os.Debug` registration. |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | Passed (AGENTS.md rule 5 documentation tests). |
| `cargo test -p acos-services --test modules_doc` | 2 passed. |
| `scenarios/sdk-gap-queries.yaml` | Positive scenario passed: own running service visible, foreign service absent, no-SIM telephony listener works. |
| `scenarios/negative/sdk-gap-queries-wrong.yaml` | Negative scenario failed with expected `ASSERTION_FAILED`. |
| Workability tier 0 release | **PASS 8 / 8**, 0 failed. |
| Workability tier 1 release | **PASS**, 29 PASS, 18 expected `FAIL(pinned)` negative scenarios, 0 failed (47 / 47 items). |
| `tools/verify/check-layout.sh` | **check-private: ok; check-layout: ok**. |

The first tier-1 run found two old scenarios (`tail-off-tombstones`, `negative/net-telephony-off-wrong`) that assumed `net.telephony` stays off by default. The new first-use attach policy makes the default path no-SIM stub; the off-tombstone check now requests `net.telephony: off` explicitly (commit `00c2b83a0`). The default first-use no-SIM path is checked by `scenarios/sdk-gap-queries.yaml` and the crate test. `mcp:full` first failed only because the local ignored `fixtures/build/dexprogs` and `testlab` APKs were missing; after copying those build prerequisites it passed with no code change.

### After counter fixture

Five `acos launch fixtures/build/apps/counter.apk --json` runs on commit `27dee311d`, with a private runtime and the shared boot image:

| Run | CLI wall ms | Guest wall ms | Peak RSS MiB | Loaded classes |
|---|---|---|---|---|
| 1 | 1984.0 | 1941 | 644.0 | 2549 |
| 2 | 1194.9 | 1153 | 638.4 | 2549 |
| 3 | 1207.0 | 1167 | 638.4 | 2549 |
| 4 | 1198.2 | 1158 | 639.4 | 2549 |
| 5 | 1232.5 | 1190 | 638.3 | 2549 |

Median CLI wall: 1207.0 ms (before 1534.9 ms). Guest wall: 1153 - 1941 ms (median 1167 ms; before 1139 - 1643 ms, median 1167 ms). Peak RSS: 638.3 - 644.0 MiB (before 640.0 - 692.1 MiB). Loaded classes: 2549 on every run.

## Commits

```
f4b59cced docs: record V012 round 2 before measurement
a463a941a fix: report running services and no-SIM telephony at first lookup
9e0205b23 fix: judge endless animation windows and covered text strips by painted state
8c3ca22f5 fix: answer MediaRouter2 system session and register android.os.Debug natives
3dfb537fe fix: answer default apps settings and auto-attach settings on handled actions
27dee311d fix: match RoutingSessionInfo parcel to the API 34 framework dex
f6dea4749 docs: record V012 round 2 fixes and after measurement
00c2b83a0 test: request net.telephony off explicitly in tombstone scenarios
```

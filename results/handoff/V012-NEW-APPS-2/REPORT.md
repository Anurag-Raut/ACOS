# V012 new apps set 2: emulator result and 30 long-use tasks

| Measure | Result |
|---|---|
| Apps in frozen manifest (`tools/compat/apps-new-100-set2.tsv`) | 100 |
| APK downloads with matching sha256 | 100 / 100 |
| Emulator `works` (first run and retry) | 94 / 100 |
| False positives after screenshot review | 15 |
| Real emulator works after screenshot review | 79 / 100 |
| Emulator failures | 6 / 100 |
| Retry changed a verdict | 0 apps |
| Frameworks in manifest | Jetpack Compose 36, Views 24, WebView 22, Flutter 16, React Native 2, game engine 0 |
| Frameworks after false positives | Jetpack Compose 29, Views 16, WebView 17, Flutter 15, React Native 2 |
| Long-use tasks | 30 (`tools/compat/long-use-30.yaml`) |
| Long-use task frameworks | Views 6, Jetpack Compose 10, Flutter 6, WebView 6, React Native 2 |
| Long-use tasks passed on fresh install (emulator) | 30 / 30 |
| ACOS long-use first run | 15 / 30 pass (214.8 s) |
| ACOS long-use retry run | 0 / 15 pass (83.9 s) |
| ACOS long-use final (baseline run 4) | 15 / 30 pass |
| ACOS long-use final (after set 2 fixes) | 27 / 30 pass |
| Run 4 failed apps after set 2 fixes | 10 / 21 works |
| Sample of 15 run 4 working apps after set 2 fixes | 15 / 15 works |
| ACOS code changes | 12 root-cause fixes and long-use target fixes (see Set 2 fix pass) |
| Emulator stopped and AVD deleted | yes (PID 3631469, `.cache/set2-avd`) |

## Set 2 fix pass (`v0120/set2-fixes`)

The 12 root-cause items and the long-use target corrections ran on the committed release binaries. Evidence: `.cache/wn-rerun-failed.json`, `.cache/wn-rerun-sample15.json`, and `.cache/long-use-rerun/results.json`.

| Measure | Before | After |
|---|---:|---:|
| Run 4 failed apps (21) | 0 / 21 works | 10 / 21 works |
| Sample of run 4 working apps (15) | 15 / 15 works | 15 / 15 works |
| ACOS long-use first run | 15 / 30 | 27 / 30 (261.5 s) |
| ACOS long-use retry / final | retry 0 / 15, final 15 / 30 | retry 0 / 3, final 27 / 30 |
| Remaining long-use failures | 15 | 3 (Fcitx5, Poop Log, Track Work Time) |

| # | Cause | Fix (commit) | Apps before -> after |
|---:|---|---|---|
| 1 | `IRoleManager` codes 2 and 19 missing | Off-node stub answers the role query group (`799dfd1e3`) | Fokus Launcher crash -> works; Messages crash -> crash (next gap: permissioncontroller fixture has no `REQUEST_ROLE` activity); Fast Draw crash -> `GUEST_EXITED` exit 0 before first frame |
| 2 | `IDevicePolicyManager` codes 64 and 65; `isAdminActive` with `system.dpm` unattached | Off-node stub answers no-admin/no-owner queries (`fe5624c3a`) | Screen Off Timer crash -> works; Komi Store crash -> crash (next gap: `String.split` NPE) |
| 3 | `IStatusBarService` code 60 and neighbour noop codes missing | Tile listening state and neighbour answers (`8c40b5f95`) | Better Internet Tiles crash -> works |
| 4 | `ILocationManager` code 38 and neighbour queries on the location-off node | Location-off provider answers (`4a9016095`) | SmsLoc crash -> works |
| 5 | `IActivityClientController` code 12 and navigation query group | `shouldUpRecreateTask` and navigation answers (`a5f1e0ced`) | GPN 2026 Schedule crash -> works |
| 6 | Settings had no activity for `INPUT_METHOD_SETTINGS` | Settings fixture handles the input-method screen (`c89767be1`) | Fcitx5 long-use fail -> fail (next gap: native SIGSEGV in `libFcitx5Core.so`, `fcitx::AddonInstance::findCall`, after `Couldn't find keyboard-us`) |
| 7 | `IBatteryStats` code 7 `noteResetVideo`; MediaPlayer client notify was synchronous | Battery no-battery/accounting group and asynchronous client notify (`52417632d`, `0b16ac0ca`) | Whisper Noise app fail -> works; long-use fail -> pass |
| 8 | Permission dialog used old texts and buttons | API 34 PermissionController texts and button rules (`b31471add`) | SoundTree, aFreeRDP, Bote, Transportr, Closet-Archive long-use fail -> pass; Track Work Time app fail -> works (long-use still blocked by folder picker) |
| 9 | Node of a dialog in a covered lower activity stayed visible | Guest marks lower-window dialog nodes; host applies cross-window occlusion by policy z (`84136d9f1`, `9af1518d1`) | Fcitx5 lower dialog node is `occluded=true`; no new pass (native crash remains) |
| 10 | `Canvas.drawRenderNode` throws on the AOSP software canvas | Cause and options recorded; no rendering redesign (`1fb434785`) | Poop Log long-use fail -> fail (documented rendering limitation) |
| 11 | `ISurfaceComposer` code 12 and display/capability queries missing | Display info and capability answers (`031ccd40f`) | Kinetic Kids crash -> works |
| 12 | Frame/settle/no-JSON causes | Drain startup spawn requests (`983163ef7`); RGB_565 conversion (`c06206ef8`); hyphen-leading selector values (`c7d9e65f9`) | Zabb fail -> works; Mobapp Game degraded -> launched (still no tappable targets); Rtl-sdr `NO_JSON` -> works; Chess Clock still `OBSERVATION_UNSETTLED`; Track Work Time long-use still folder picker |
| Extra | Late resume of a lower activity added its window above the top activity after permission reset | Track top activity in WMS and ignore stale lower resumes (`3fce091ae`) | aFreeRDP long-use fail -> pass (with the reset wait step below) |
| Extra | Long-use fixed coordinates missed the 128 px cutout layout; form label mismatch | Cross-device relative targets (`f16ab7f59`); permission/button text and Closet form target (`2b3e2250c`) | Quits, Sopa de Letras, Freies Radio, Rune, Whisper Noise, ssrDroid, Closet-Archive fail -> pass; Bote and Transportr permission steps fixed; aFreeRDP reset waits 2 s |

Open points after the fix pass:

- Long-use failures (3): Fcitx5 native SIGSEGV; Poop Log software-canvas `drawRenderNode`; Track Work Time `ACTION_OPEN_DOCUMENT_TREE` folder picker (excluded by task rule).
- Failed apps still failing (11): Messages (`REQUEST_ROLE` activity absent), Fast Draw (exit 0 before first frame; `IActivityManager.getMimeTypeFilterAsync` code 111), Komi Store (`String.split` NPE), Fcitx5 (native SIGSEGV), Chess Clock (`OBSERVATION_UNSETTLED`), Mobapp Game (no tappable targets), Quest Log (`LocaleManager.getApplicationLocales()` NPE), Komelia (`GUEST_EXITED` exit 0), TextTL (excluded folder picker), 2048 Open Fun Game (`GLThread 13` SIGSEGV), OssWallet (`BLANK_WEBVIEW`).
- Full test suite: `acos-services` 1869 passed, 3 ignored; `acos-wm` 129 passed; `acos-art` 472 passed, 1 ignored; `acos-cli` 648 passed, 33 ignored; `acos-mcp` 204 passed, 2 ignored. All had 0 failures. `cccb9aded`, `ca03fd66c`, and `42cf3a354` are test-only fixes for existing expectations exposed by the full suite.

## Set 2 last pass (`v0120/set2-last`)

The last 9 set-2 items ran on the committed release binaries. Run output was kept in local scratch during the pass and deleted after the pass.

| Measure | Before | After |
|---|---:|---:|
| Set 2 last 9 apps | 0 / 9 works | 5 / 9 works; 1 crash correctly classified; 3 degraded or launched with proven causes |
| Long-use task 4 (Fcitx5) | fail | pass (5.3 s) |
| Long-use task 24 (Track Work Time) | fail | pass (8.0 s) |
| Sample of 15 previously working apps | 15 / 15 works | 15 / 15 works |
| Required test suite | - | 3337 passed, 39 ignored, 0 failed (251 test binaries + 4 doc-test suites) |
| Doc and contract tests | - | `docs` 1, `documentation_args` 4, `guide` 14, `modules_doc` 2 passed |

| # | App | Cause | Fix (commit) | Before -> after |
|---:|---|---|---|---|
| 1 | Fast Draw 2.2.1 | `IActivityManager` code 111 `getMimeTypeFilterAsync` had no answer; `RemoteCallback` had no Parcelable codec | `RemoteCallback` codec and empty-result answer (`c06a29998`) | `SERVICE_BAD_REQUEST`, guest exit 0 before frame -> launches and renders UI (tree 3 nodes, 2 taps OK, first frame 262 ms); degraded `OBSERVATION_UNSETTLED (traversal)` because `ShadowDrawable.draw` calls `setTint`/`setTintList` on every draw, which calls `invalidateSelf()` and schedules a traversal every frame; changing region `[238,170][841,233]` is the two tab icons; C1 pixels are identical. Proven app behavior; settle rules unchanged. `IWindowSession.setWallpaperPosition` code 18 remains structured `UNSUPPORTED_ANDROID_API` |
| 2 | Komi Store 1.9.2 | Guest environment had no Android `PATH`; `String.split` received null | Add `_PATH_DEFPATH` from `bionic/libc/include/paths.h` to the guest sandbox environment (`fef5ddf73`) | `String.split` NPE -> works (tree 20 nodes, 2 taps OK) |
| 3 | Chess Clock 1.2.2 | Tap starts the app's `CountDownTimer`; periodic main-Looper messages and clock text tick each second | Proven cause; no product fix; settle rules unchanged | `OBSERVATION_UNSETTLED (queue)` -> same degraded result; long-use task 5 passes; emulator tree also shows ticking `9:49`/`9:43` |
| 4 | Mobapp Game v0.9.8 | Canvas-only `SurfaceView` (`RootContainerView`) has no tappable nodes; emulator's only tappable node was the system immersive cling `Got it`; final emulator tree has 4 non-clickable nodes | Proven cause; no product fix | `launched`, no tappable targets -> same; no product gap |
| 5 | Fcitx5 0.1.3-0-g048f581c | `LaunchMain` set `deviceProtectedDataDir` to the credential data directory; the app unpacked assets into the device-protected path then deleted legacy copies from the same path (`Couldn't find keyboard-us`, native SIGSEGV). IME subtype setter codes 14/15 had no answer. ACOS launches with launcher `MAIN` action, so `SetupActivity` appears; the emulator harness started `MainActivity` with a null intent action | Separate device-protected path `/data/app-data/.device-protected/<pkg>` (`a888429d5`); `InputMethodSubtype` codec and void subtype setter answers (`c2ab3b5a2`); long-use task taps `SKIP` in setup and after relaunch (`4117865cf`) | Native SIGSEGV and long-use fail -> works (tree 4 nodes, 2 taps OK); long-use task 4 passes in 5.3 s |
| 6 | Track Work Time 1.1.27 | Long-use task used the emulator DocumentsUI folder picker; ACOS has no DocumentsUI | Add `pick_tree` runner step that calls `service_ctl intents pick_tree` for `Documents`; task setup is `tap text "OK"` then `pick_tree "Documents"` (`984b8b4cf`) | Long-use fail -> works (tree 14 nodes, 2 taps OK); long-use task 24 passes in 8.0 s |
| 7 | Quest Log 0.3.0 | `ILocaleManager` was not published; `getApplicationLocales()` threw NPE | Publish raw `LocaleService` for `android.app.ILocaleManager` codes 1..5 with empty app `LocaleList`, `en-US` system locales, and null override config (`7ae82ba53`); regenerate `docs/MODULES.md` (`ac244f082`) | `getApplicationLocales()` NPE -> works (tree 9 nodes, 2 taps OK) |
| 8 | Messages 1.0.10 | `REQUEST_ROLE` had no activity | Add `com.android.permissioncontroller.role.ui.RequestRoleActivity` and manifest filter; return `RESULT_CANCELED` and finish (`285f5b9d7`) | Crash/no activity -> works (tree 5 nodes, 2 taps OK) |
| 9 | XScreenSaver 6.09 | App crashes with `LOOPER_THREW` / `ActivityNotFoundException: LIVE_WALLPAPER_CHOOSER`; ACOS reported `NO_FRESH_FRAME` with `infra_timeout` because a settled tap with no C1 buffer returned before checking the guest crash record | Tap `Ok(None)` branch polls child/crash record up to 150 ms, then calls `guest_exit_reply` and ends the session if the guest ended or crashed; CLI maps to `APP_CRASHED`/`app_crash` with `guest_crash_detail`; compat runner tap failure uses `classify` (`7ae96eac6`) | `degraded/NO_FRESH_FRAME` (`infra_timeout`) -> `crash/APP_CRASHED`, failure class `android.content.ActivityNotFoundException`, outer `java.lang.RuntimeException`; missing chooser is out of scope |
| Extra | BabakPlayer 15 | Locale setter returned unsupported, so `setApplicationLocales` threw `UnsupportedOperationException` during ViewModel creation | `LocaleService` now stores application locales and override locale config (`42808c5e3`) | Crash `Cannot create an instance of class b7.c` -> works (tree 9 nodes, 2 taps OK) |

Emulator differences:

- Fcitx5: the emulator harness started `MainActivity` with a null intent action, so `processIntent` skipped `SetupActivity`. ACOS sends the launcher `MAIN` action, so `SetupActivity` appears. The task now taps `SKIP` in setup and after the later relaunch.
- Track Work Time: the emulator task uses DocumentsUI (`Documents`, `USE THIS FOLDER`, `ALLOW`, `NO`). ACOS has no DocumentsUI; the runner `pick_tree` step answers the captured `ACTION_OPEN_DOCUMENT_TREE` for `/storage/emulated/0/Documents` through `intents pick_tree`. No check is skipped.
- Fast Draw: the emulator runner does not require strict settle; the app continuously invalidates the tab icons on both devices. ACOS strict settle correctly reports `traversal`.
- Chess Clock: the emulator tree also shows the ticking clock; ACOS strict settle correctly reports `queue`.
- Mobapp Game: the emulator's only tappable node was the system immersive cling `Got it`; the final emulator tree has 4 non-clickable nodes. ACOS has the same canvas-only content with no tappable nodes.

Open points after the last pass:

- Fast Draw remains degraded `OBSERVATION_UNSETTLED (traversal)` because the app invalidates its tab icons on every draw; the launch blocker is fixed and settle rules are unchanged.
- Chess Clock remains degraded `OBSERVATION_UNSETTLED (queue)` because the app ticks every second; long-use task 5 passes.
- Mobapp Game remains `launched` with no tappable targets because the app is canvas-only; no product fix.
- XScreenSaver is now reported as `crash/APP_CRASHED`; the missing `LIVE_WALLPAPER_CHOOSER` activity is out of scope.
- Poop Log, Komelia, OssWallet, and 2048 Open Fun Game are left out per the task brief.

## Picker and manifest

- Seed: `20261228`.
- Index packages: 5169.
- Excluded old-manifest packages: 209 (49 + 100 + 30 + 30 from `apps.tsv`, `apps-new-100.tsv`, `apps-arm-30.tsv`, `apps-arm-30-set2.tsv`). No app overlaps; 100 unique apps remain.
- Base filter result: 3651. ARM-only dropped: 373 (share 0.1022). Eligible ABI: 3278.
- Filter reasons: old 1256, size 50, old_manifest 206, min_sdk 6.
- Inspected candidates: 106. Replacements: 6, all for no launcher activity.

| Replacement package | App | Version | Reason |
|---|---|---|---|
| `de.jeanlucmakiola.calendula` | Calendula: Calendar | 2.27.0 | no launcher activity |
| `com.daniebeler.pfpixelix` | Pixelix | 5.2.2 | no launcher activity |
| `org.projectmaxs.module.fileread` | MAXS Module FileRead | 0.5.19 | no launcher activity |
| `de.spiritcroc.riotx` | SchildiChat Legacy | 1.6.66.sc93 | no launcher activity |
| `com.seca.contacts` | Seca Contacts | 0.1.0-beta15 | no launcher activity |
| `com.devwithzachary.completelinuxinstaller` | Complete Linux Installer | 1.11.0 | no launcher activity |

All 100 APKs downloaded into `.cache/set2-apks` (1.5 GB) and every sha256 matches the frozen manifest. No download was impossible, so no frozen entry was removed later.

## Emulator run

- Own AVD `acos-set2-34` under `.cache/set2-avd`, with `ANDROID_AVD_HOME` in `.cache`.
- API 34 `google_apis` x86_64 image, 1080x2400, headless, 3072 MB RAM, 4 cores.
- Console port 5600, adb port 5601, own adb server port 5166. Other emulators and default adb port 5037 were not used.
- All 100 apps ran in four batches of 25 through `tools/guard/guarded.sh --mem 10G --time 1500 --`.
- Non-`works` apps were retried once. No retry changed a verdict.
- Verdict and screenshot per app are in `.cache/set2-emulator` (results, phone screenshots, 7 inspected contact sheets, raw runs).
- The emulator was stopped by explicit PID 3631469 after the runs, and the AVD and temporary emulator home directories were deleted.

### Emulator failures (6 apps)

| # | App | Framework | Result | Reason and evidence |
|---:|---|---|---|---|
| 7 | Truvark 2.1.0 | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree had 25 nodes and two taps OK. |
| 27 | Komelia 0.20.0 | Jetpack Compose | `degraded/APP_EXITED` | Both attempts showed the app crash screen and the process died. Crash text: `UnsatisfiedLinkError: dlopen failed: library "libsqlitejdbc.so" not found`; stack starts at `org.sqlite.core.NativeDB.<clinit>`. |
| 53 | Belarusian for AnySoftKeyboard 5.1.6158 | Views | `launched` | No tappable targets. Tree had 16 nodes. |
| 54 | Gurgle 1.36 | WebView | `crash/APP_CRASHED` | `RuntimeException: Unable to start activity ComponentInfo{org.billthefarmer.gurgle/org.billthefarmer.gurgle.Gurgle}` caused by `NullPointerException: Attempt to invoke interface method 'int java.lang.CharSequence.length()' on a null object reference`. |
| 57 | OssWallet 1.0.5 | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree had 20 nodes and two taps OK. |
| 94 | 2048 Open Fun Game 1.16.4 | Views | `launched` | No tappable targets. Tree had 5 nodes. |

### False positives (15 apps marked `works` but not a working app screen)

All 94 `works` screenshots were inspected on the 7 contact sheets. Fifteen show a system screen or an app error instead of the app UI:

| # | App | Framework | What the screenshot shows |
|---:|---|---|---|
| 4 | SubRead Anki 0.1.0 | Views | GMS sign-in screen |
| 8 | TextTL 1.0 | Jetpack Compose | DocumentsUI file picker |
| 9 | SmsReply 1.4 | Views | permission controller dialog |
| 21 | SauceNAO 1.26 | Jetpack Compose | photo picker |
| 22 | VolumeLockr 1.10.0 | WebView | Settings Do Not Disturb access screen |
| 23 | Simple Audio Converter 1.0.5 | Flutter | app error dialog: `Error showing file picker selectDocumentForRead failed` |
| 24 | Com-Phone Story Maker 1.8.2 | Views | permission controller dialog |
| 32 | hEARtest 2.3 | Views | GMS sign-in screen |
| 47 | Osmosis 1.6.0 | WebView | permission controller dialog |
| 48 | SSHBorg 1.23.0 | Compose | Chrome first-run sign-in screen |
| 49 | YacGuide 0.9.7 | Views | app error dialog: `Aktualisierung fehlgeschlagen für Länder und Gebiete`, `FileNotFoundException` |
| 68 | Messages 1.0.10 | WebView | default SMS role dialog |
| 70 | XScreenSaver 6.09 | WebView | live wallpaper picker |
| 71 | Quest Log 0.3.0 | Jetpack Compose | DocumentsUI file picker |
| 97 | Mirror 26.12.07 | Views | Settings All files access screen |

After these 15 false positives, 79 apps have a real app screen and app UI. Borderline screens kept as works: AmSprung (header and tabs, empty list), gc (single PIN GC button), Fast Draw (own launcher UI), Fokus Launcher (own onboarding prompt), OSM Dashboard for OpenTracks (the app's own settings screen).

## Frameworks

| Framework | Manifest | Emulator `works` | Real works | Long-use tasks |
|---|---:|---:|---:|---:|
| Jetpack Compose | 36 | 33 | 29 | 10 |
| Views | 24 | 22 | 16 | 6 |
| WebView | 22 | 21 | 17 | 6 |
| Flutter | 16 | 16 | 15 | 6 |
| React Native | 2 | 2 | 2 | 2 |
| Game engine | 0 | 0 | 0 | 0 |
| Total | 100 | 94 | 79 | 30 |

Game titles exist under other frameworks: Mobapp Game (Views, canvas-only), Sopa de Letras (Compose), Colorgram (Flutter), Flutter McSweepy (Flutter), Oubliettes (Compose). No app in this set uses a game engine, so the 30 tasks contain no game-engine task.

## Long-use tasks

`tools/compat/long-use-30.yaml` documents its simple format at the top. Each task has an app, framework, optional first-run `setup` for onboarding or permission choices, 5 to 8 task steps, and `final_text` that must be visible after the last step. Every task ran on a fresh install of its app on the API 34 emulator.

- Final full pass: 29 / 30 tasks passed; the 29 runs took 722.3 s.
- Transportr missed a permission-dialog step in that pass because the decode screen needed one more second; a `wait 1` step was added to its `setup`, and a fresh-install rerun passed in 47.7 s. All 30 runs together took 770.0 s.
- All 30 tasks pass on a fresh install: 6/6 Views, 10/10 Compose, 6/6 Flutter, 6/6 WebView, 2/2 React Native.
- Task steps are 5 to 8 for all 30 tasks. First-run `setup` steps cover onboarding and permission choices.
- Evidence: `.cache/set2-long-use/results.json` and one final screenshot per task.

| # | App | Framework | Steps | Final visible text | Emulator |
|---:|---|---|---:|---|---|
| 1 | OpenCalc 3.2.0 | Views | 8 | `12×3` | pass |
| 2 | Counter 36 | Views | 8 | `Reading count` | pass |
| 3 | DriveSoberly 1.2.5 | Views | 8 | `85` | pass |
| 4 | Fcitx5 0.1.3-0-g048f581c | Views | 7 | `Program` | pass |
| 5 | Chess Clock 1.2.2 | Views | 5 | `3 min` | pass |
| 6 | Yeeemp 1.009 | Views | 8 | `sample event` | pass |
| 7 | GymLoga 1.2 | Jetpack Compose | 8 | `1 SESSION` | pass |
| 8 | Poop Log 1.2.0 | Jetpack Compose | 8 | `Type 4` | pass |
| 9 | Quits 0.16.0 | Jetpack Compose | 7 | `Trip to Berlin` | pass |
| 10 | NerdCalci 4.9.8 | Jetpack Compose | 8 | `Calc notes` | pass |
| 11 | OSM Dashboard for OpenTracks 6.11.0 | Jetpack Compose | 6 | `Night` | pass |
| 12 | Urn 1.7.1 | Jetpack Compose | 8 | `Best fruit` | pass |
| 13 | Screen Off Timer 1.3.9 | Jetpack Compose | 5 | `10:00` | pass |
| 14 | Jargon 1.2.0 | Jetpack Compose | 7 | `404` | pass |
| 15 | L5RCM Companion 0.3.0 | Jetpack Compose | 6 | `book_of_air` | pass |
| 16 | Sopa de Letras 1.0.5 | Jetpack Compose | 8 | `CAMPANHA · 1 DE 300 NÍVEIS` | pass |
| 17 | Pappus Travel Planner 1.19.0 | Flutter | 7 | `Berlin Weekend` | pass |
| 18 | Openreads 2.13.0 | Flutter | 7 | `Dune` | pass |
| 19 | Freies Radio 1.0.4 | Flutter | 8 | `ALEX Radio` | pass |
| 20 | Rune 0.5.8 | Flutter | 7 | `Shopping list` | pass |
| 21 | Tirailleur 1.2.1 | Flutter | 5 | `100` | pass |
| 22 | Whisper Noise 3.1.0 | Flutter | 8 | `Rainy night` | pass |
| 23 | SoundTree Recorder 0.10.28 | WebView | 7 | `Recording –` | pass |
| 24 | Track Work Time 1.1.27 | WebView | 5 | `PM` | pass |
| 25 | aFreeRDP 3.34.1 | WebView | 6 | `Office desktop` | pass |
| 26 | Bote 3.0 | WebView | 6 | `Trip to Hamburg` | pass |
| 27 | ssrDroid 5.3.7-nightly | WebView | 8 | `Test profile` | pass |
| 28 | Transportr - Public Transit 2.2.7 | WebView | 8 | `Dark` | pass (rerun) |
| 29 | Closet-Archive 1.2.0 | React Native | 5 | `Welcome back, Alex` | pass |
| 30 | TEA Kids 1.1.17 | React Native | 5 | `Hi! 👋` | pass |

## ACOS long-use

The 30 tasks in `tools/compat/long-use-30.yaml` also ran on ACOS with `tools/compat/run-long-use.py`. The release binaries were built at commit `81350dcf8` (merged `release/0.12.0` network session-name fix) with a private art copy at `.cache/art-apps`. The run used `tools/guard/guarded.sh --mem 10G --time 2400 --`. One new ACOS session ran per app. `launch` used `session reset --scope task` (app data kept). The runner saved the tree and screenshot after each step in `.cache/acos-long-use/<run>/<task>/`. A task passed only when `final_text` appeared in the live visible tree after the last step. Failed tasks ran once more.

| Measure | Result |
|---|---:|
| Tasks | 30 |
| First run | 15 / 30 pass (214.8 s) |
| Retry run | 0 / 15 pass (83.9 s) |
| Final | 15 / 30 pass |
| Failed tasks | 15 |
| ACOS faults | 3 |
| ACOS unsupported API (honest refusal) | 1 |
| System-app fixture UI text difference | 5 |
| Task layout/coordinate difference | 6 |
| Runner faults | 0 (after selector resolution fix) |

| Framework | Tasks | First pass | Final pass |
|---|---:|---:|---:|
| Views | 6 | 5 | 5 |
| Jetpack Compose | 10 | 6 | 6 |
| Flutter | 6 | 3 | 3 |
| WebView | 6 | 0 | 0 |
| React Native | 2 | 1 | 1 |
| Total | 30 | 15 | 15 |

All 30 launches succeeded on the merged build. The retry run passed 0 tasks and repeated the same failures. Evidence: `.cache/acos-long-use/results.json`, `.cache/acos-long-use/run.log`, and per-step PNG/tree files in `.cache/acos-long-use/run-1` and `run-2`.

| # | App | Framework | First | Retry | Final | Final text | First time (s) |
|---:|---|---|---|---|---|---|---:|
| 1 | OpenCalc 3.2.0 | Views | pass | - | pass | `12×3` | 9.1 |
| 2 | Counter 36 | Views | pass | - | pass | `Reading count` | 8.6 |
| 3 | DriveSoberly 1.2.5 | Views | pass | - | pass | `85` | 8.8 |
| 4 | Fcitx5 0.1.3-0-g048f581c | Views | fail | fail | fail | `Program` | 2.1 |
| 5 | Chess Clock 1.2.2 | Views | pass | - | pass | `3 min` | 6.8 |
| 6 | Yeeemp 1.009 | Views | pass | - | pass | `sample event` | 8.9 |
| 7 | GymLoga 1.2 | Jetpack Compose | pass | - | pass | `1 SESSION` | 9.3 |
| 8 | Poop Log 1.2.0 | Jetpack Compose | fail | fail | fail | `Type 4` | 4.0 |
| 9 | Quits 0.16.0 | Jetpack Compose | fail | fail | fail | `Trip to Berlin` | 6.2 |
| 10 | NerdCalci 4.9.8 | Jetpack Compose | pass | - | pass | `Calc notes` | 7.3 |
| 11 | OSM Dashboard for OpenTracks 6.11.0 | Jetpack Compose | pass | - | pass | `Night` | 7.5 |
| 12 | Urn 1.7.1 | Jetpack Compose | pass | - | pass | `Best fruit` | 9.3 |
| 13 | Screen Off Timer 1.3.9 | Jetpack Compose | fail | fail | fail | `10:00` | 0.4 |
| 14 | Jargon 1.2.0 | Jetpack Compose | pass | - | pass | `404` | 6.1 |
| 15 | L5RCM Companion 0.3.0 | Jetpack Compose | pass | - | pass | `book_of_air` | 10.3 |
| 16 | Sopa de Letras 1.0.5 | Jetpack Compose | fail | fail | fail | `CAMPANHA · 1 DE 300 NÍVEIS` | 9.5 |
| 17 | Pappus Travel Planner 1.19.0 | Flutter | pass | - | pass | `Berlin Weekend` | 12.8 |
| 18 | Openreads 2.13.0 | Flutter | pass | - | pass | `Dune` | 16.4 |
| 19 | Freies Radio 1.0.4 | Flutter | fail | fail | fail | `ALEX Radio` | 5.9 |
| 20 | Rune 0.5.8 | Flutter | fail | fail | fail | `Shopping list` | 11.5 |
| 21 | Tirailleur 1.2.1 | Flutter | pass | - | pass | `100` | 7.1 |
| 22 | Whisper Noise 3.1.0 | Flutter | fail | fail | fail | `Rainy night` | 25.6 |
| 23 | SoundTree Recorder 0.10.28 | WebView | fail | fail | fail | `Recording –` | 3.6 |
| 24 | Track Work Time 1.1.27 | WebView | fail | fail | fail | `PM` | 2.0 |
| 25 | aFreeRDP 3.34.1 | WebView | fail | fail | fail | `Office desktop` | 1.0 |
| 26 | Bote 3.0 | WebView | fail | fail | fail | `Trip to Hamburg` | 0.9 |
| 27 | ssrDroid 5.3.7-nightly | WebView | fail | fail | fail | `Test profile` | 4.0 |
| 28 | Transportr - Public Transit 2.2.7 | WebView | fail | fail | fail | `Dark` | 4.2 |
| 29 | Closet-Archive 1.2.0 | React Native | fail | fail | fail | `Welcome back, Alex` | 1.2 |
| 30 | TEA Kids 1.1.17 | React Native | pass | - | pass | `Hi! 👋` | 4.4 |

### Failure root causes

| # | App | Failed step | Root cause | Class | Fix or finding |
|---:|---|---|---|---|---|
| 4 | Fcitx5 | `step-02 tap text "I DON'T NEED IT"` | The tap matched alert-dialog node `I DON'T NEED IT` `[242,1339][570,1481]` in lower window `window-2#0` (z=1, `occluded=null`, `visible=true`) behind resumed SetupActivity `main` (z=2, shown in `step-01-launch.png`). Tap center `406,1410` hit SetupActivity button `ENABLE INPUT METHOD` `[303,1324][778,1450]`. Its `startActivity` for `android.settings.INPUT_METHOD_SETTINGS` threw `ActivityNotFoundException` and crashed the guest. ACOS omits the action in `SETTINGS_ACTIONS` (`crates/acos-services/src/capability_prompts.rs:248-259`), has no handler in `fixtures/apps/settings/AndroidManifest.xml`, and marks occlusion only inside one window (`crates/acos-art/guest/java/dev/acos/art/LaunchMain.java:6308-6480`). AOSP API 34 Settings handles `android.settings.INPUT_METHOD_SETTINGS` (Language and input). | ACOS fault | Add the action mapping and fixture Settings handler. Mark lower-window nodes occluded by higher windows, or resolve taps to the topmost window only. |
| 8 | Poop Log | `step-05 swipe 540,1900,540,700` | After `ADD DETAILS`, Compose invoked `Canvas.drawRenderNode`. ACOS disables window hardware rendering with `ThreadedRenderer.sRendererEnabled=false` (`crates/acos-art/guest/java/dev/acos/art/LaunchMain.java:569-573`). AOSP software `Canvas.drawRenderNode` intentionally throws `IllegalArgumentException: Software rendering doesn't support drawRenderNode` (`base/graphics/java/android/graphics/Canvas.java:2389-2390`). AOSP accelerated windows record child RenderNodes in `SkiaRecordingCanvas::drawRenderNode` (`base/libs/hwui/pipeline/skia/SkiaRecordingCanvas.cpp:164`). | ACOS fault | Rasterize RenderNode display lists in the software Canvas/compositor path, or supply a RecordingCanvas-equivalent path for Compose layers. |
| 13 | Screen Off Timer | launch | Launch crashed at `DevicePolicyManager.isAdminActive`: `UnsupportedOperationException: "device_policy" is provided by service module "system.dpm", which is not attached`. `system.dpm` exists only as an off/tombstone module (`crates/acos-services/src/modules/tail_stubs.rs:210-217`, `crates/acos-services/src/module.rs:1263-1270`). Auto-attach (`crates/acos-services/src/modules/auto_attach.rs:221-241`) has no DevicePolicyManager rule. AOSP API 34 provides `DevicePolicyManager` service `device_policy` through `SystemServiceRegistry`. | ACOS fault | Auto-attach `system.dpm` (`profile: stub`) when DEX references `android.app.admin.DevicePolicyManager` (or declares a device-admin receiver), or implement the minimal service with honest false answers. |
| 24 | Track Work Time | `setup-02 tap text "Documents"` | After `OK` on the storage dialog, the app showed `No file manager app available which supports opening directories!`. ACOS explicitly rejects `android.intent.action.OPEN_DOCUMENT_TREE`: `crates/acos-services/src/intents.rs:100-101`, `crates/acos-services/src/ams.rs:4189-4206`, `crates/acos-services/src/capability_prompts.rs:819`. AOSP API 34 DocumentsUI handles `ACTION_OPEN_DOCUMENT_TREE` (`base/core/java/android/content/Intent.java:4511`, `DocumentsContract`), which opens the folder picker used by the emulator steps `Documents`, `USE THIS FOLDER`, `ALLOW`, `NO`. | ACOS unsupported API (honest refusal) | Add a DocumentsUI fixture/handler for `ACTION_OPEN_DOCUMENT_TREE` that returns a tree URI and supports folder selection, or keep the explicit refusal as a documented gap. |
| 23, 25, 26, 28, 29 | SoundTree, aFreeRDP, Bote, Transportr, Closet-Archive | `tap text "While using the app"` (23); `tap text "Don’t allow"` (25, 26, 28, 29) | ACOS showed the permission controller fixture dialog with title `Allow <pkg> to access?`, permission row, `Don't ask again`, `Deny`, and `Allow`. The fixture strings are `Allow`, `Deny`, `Don't ask again` (`fixtures/apps/permissioncontroller/res/values/strings.xml:5-7`); buttons are `deny_button`/`allow_button` (`res/layout/permission_dialog.xml:50-62`); title and handlers are in `GrantPermissionsActivity.java:106-127`. AOSP API 34 PermissionController uses the task text (`While using the app`, `Don’t allow`, and one-time choices). | System-app fixture UI text difference | Match AOSP labels/one-time choices in the permission controller fixture UI while keeping the result contract. The runner must not translate task text. |
| 9 | Quits | `step-04 type "Trip to Berlin"` | `step-03 tap xy 670,508` missed the Name field. Its ACOS EditText bounds are `[345,510][996,636]`; y=508 is 2 px above the field. No field gained focus, so `type` returned `INPUT_NOT_HANDLED`. On the emulator the same coordinate is inside the field. | Task layout/coordinate difference | Layout/coordinate finding. No product or task change. |
| 16 | Sopa de Letras | final text check | All 8 steps ran. Final tree showed `CAMPANHA · 0 DE 300 NÍVEIS` instead of `1`. The game board was `[85,590][995,1503]` and moved to `[85,436][995,1349]` after the first vertical swipe (word chips moved from y=1587 to y=1433). `MOON` and `DARK` stayed `por encontrar`; only `VENUS` became `encontrada` on step 7. The task swipes did not trace the expected letters on the ACOS layout. | Task layout/coordinate difference | Layout/gesture difference finding. No product or task change. |
| 19 | Freies Radio | `step-06 tap desc "My favourites"` | `step-05 tap xy 1013,551` opened the ALEX Radio detail page instead of the favourite star. The first list row is `[0,532][1080,700]` and the star button is `[962,566][1064,666]` (center 1013,616); y=551 is 15 px above the star but inside the row. The detail page has no `My favourites` node. | Task layout/coordinate difference | Layout/coordinate finding. No product or task change. |
| 20 | Rune | `step-02 fill xy 540,278 "Shopping list"` | The title EditText bounds are `[53,307][1028,380]`; y=278 is 29 px above the field in the toolbar gap. Focus stayed absent; `type` returned `INPUT_NOT_HANDLED: focused view returned null InputConnection`. | Task layout/coordinate difference | Layout/coordinate finding. No product or task change. |
| 22 | Whisper Noise | final text check | All 8 steps ran and step-04 typed `Rainy night` into the focused field. The soft keyboard raised the bottom sheet: `Presets` title moved y=1697 to y=877 and the save button moved to `[891,1319][1017,1445]`. Steps 05 and 06 tapped `954,2202`, which is the keyboard area after the sheet moved, so the preset was not saved. Reopened Presets showed `No presets saved yet`. | Task layout/coordinate difference | IME layout difference finding. No product or task change. |
| 27 | ssrDroid | `step-03 tap text "Manual Settings"` | `step-02 tap xy 762,136` missed the `Add Profile` action `[699,138][826,264]`; y=136 is 2 px above its top. The screen stayed on Profiles, so `Manual Settings` was absent. | Task layout/coordinate difference | Layout/coordinate finding. No product or task change. |

### Runner fix

The first ACOS runner attempt called `acos session tap --text/--content-desc/--id` with no index. The CLI rejects multiple visible matches with `AMBIGUOUS_SELECTOR`, which failed tasks 10 NerdCalci, 15 L5RCM Companion, and 21 Tirailleur. The runner now resolves selector matches from the saved full tree like the emulator runner: visible nodes only, topmost window first, exact field matching (`text` matches text or hint; `id` matches full id or suffix after `/`), default index 0, and a center tap. After this fix, tasks 10, 15, and 21 pass.

### Documented cause without a rendering redesign: `Canvas.drawRenderNode` (Poop Log, task 8)

- **Cause.** ACOS runs `LaunchMain.disableWindowRenderer()`: it sets `ThreadedRenderer.sRendererEnabled = false`, so `ViewRootImpl` takes the `drawSoftware` path with a software `Canvas` (`ViewRootImpl.java:5358-5365`). AOSP's software `Canvas.drawRenderNode` always throws `IllegalArgumentException: Software rendering doesn't support drawRenderNode` (`base/graphics/java/android/graphics/Canvas.java:2389`); only accelerated windows use `RecordingCanvas.drawRenderNode`, which records the child RenderNode through native hwui (`RecordingCanvas.java:178`; `SkiaRecordingCanvas.cpp:164`). Poop Log's Compose graphics layer calls `Canvas.drawRenderNode` during the `ADD DETAILS` screen, so the main looper throws. AOSP behaves the same on a software canvas, so this is a rendering-mode limitation, not an app fault.
- **Why ACOS disables window acceleration.** With acceleration on, `ThreadedRenderer.create` starts RenderThread, whose `ProcessInitializer` aborts because the host has no SurfaceFlinger physical display (`LaunchMain.java:554-567`).
- **Options, not implemented here because each changes the rendering design.**
  1. Make RenderThread initialize without a physical display and add the RenderNode/RecordingCanvas drawing path and hardware draw recording to the compositor. This needs real display/SurfaceFlinger state and Skia render-node replay in `acos-wm`.
  2. Keep software windows and rasterize `RenderNode` display lists into the software `Canvas` through hwui's software Skia path. This needs a guest-visible display-list snapshot on `RenderNode` and a Skia rasterizer bridge; ACOS currently has no such bridge.
  3. Ignore the RenderNode call and draw nothing for that layer. This loses the layer's content and can produce false passes, so it is not acceptable.

## Limits and notes

- The 100-app emulator run and the 30 long-use emulator tasks did not use ACOS. The ACOS long-use run is recorded above. No ACOS product code or documentation changed other than the picker exclude-list option, the set 2 files, and the long-use runner.
- The emulator is not isolated: system dialogs, GMS, Chrome, DocumentsUI, MediaProvider, Settings and permission controller handled some taps. Those cases are counted as false positives above.
- Task text uses only sample data and `example.com`; no account, login or personal data is used.
- Scratch cleanup: AVD, temporary emulator homes, PID file and temporary `lt-*` scripts and screenshots were deleted after the tasks.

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
| Long-use tasks passed on fresh install | 30 / 30 |
| ACOS runs or ACOS code changes | 0 |
| Emulator stopped and AVD deleted | yes (PID 3631469, `.cache/set2-avd`) |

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

## Limits and notes

- No app ran on ACOS. No ACOS code or documentation changed other than the picker exclude-list option and the set 2 files.
- The emulator is not isolated: system dialogs, GMS, Chrome, DocumentsUI, MediaProvider, Settings and permission controller handled some taps. Those cases are counted as false positives above.
- Task text uses only sample data and `example.com`; no account, login or personal data is used.
- Scratch cleanup: AVD, temporary emulator homes, PID file and temporary `lt-*` scripts and screenshots were deleted after the tasks.

# V012 new apps set 3: result on the API 34 emulator

| Measure | Result |
|---|---|
| Apps in frozen manifest (`tools/compat/apps-new-100-set3.tsv`) | 100 |
| APK downloads with matching sha256 | 100 / 100 |
| Emulator `works` (first run and retry) | 87 / 100 |
| False positives after screenshot review | 24 |
| Real emulator works after screenshot review | 63 / 100 |
| Emulator failures | 13 / 100 |
| Retry changed a verdict | 0 apps |
| Frameworks in manifest | Jetpack Compose 40, WebView 25, Views 21, Flutter 13, React Native 1, game engine 0 |
| Frameworks after false positives | Jetpack Compose 32, WebView 12, Views 11, Flutter 7, React Native 1 |
| ACOS runs of this set | 1 full run + 19 retries (at `9a8f9c439`) |
| ACOS `works` (total) | 81 / 100 (81.0%) |
| ACOS `works` on 63 real emulator-working apps | **55 / 63 (87.3%)** (0 blank/low-color screenshots) |
| ACOS code changes | 0 (strictly unseen final exam) |
| Emulator stopped and AVD deleted | yes (PID 2170199, `.cache/set3-avd`) |

## Picker and manifest

- Seed: `20261229`.
- Index packages: 5184.
- Excluded old-manifest packages: 309 (`apps.tsv`, `apps-new-100.tsv`, `apps-new-100-set2.tsv`, `apps-arm-30.tsv`, `apps-arm-30-set2.tsv`). No app overlaps; 100 unique apps remain.
- Base filter result: 3569. ARM-only dropped: 377 (share 0.1056). Eligible ABI: 3192.
- Filter reasons: old 1251, size 52, old_manifest 306, min_sdk 6.
- Inspected candidates: 111. Replacements: 11, all for no launcher activity.
- Manifest committed before the first run: `c1cc34b72` (`feat(compat): add seeded 100-app set 3 manifest`).
- All 100 APKs downloaded into `.cache/set3-apks` (1.8 GB) and every sha256 matches the frozen manifest. No download was impossible, so no frozen entry was removed later.

| Replacement package | App | Version | Reason |
|---|---|---|---|
| `phone.vishnu.dialogmusicplayer` | DialogMusicPlayer | v2.1.4 | no launcher activity |
| `eu.rafareborn.biometricbypass` | Biometric Bypass | 2.0.2 | no launcher activity |
| `net.pgaskin.remotedesktop.realvnc` | Vento RealVNC backend | 8 | no launcher activity |
| `com.tempestian.mewori` | Mewori | 0.6.1 | no launcher activity |
| `org.epstudios.morbidmeter` | MorbidMeter | 3.2.0 | no launcher activity |
| `com.osfans.trime` | Trime | 3.3.13 | no launcher activity |
| `com.daniebeler.pfpixelix` | Pixelix | 5.2.2 | no launcher activity |
| `com.kaizen.khushu` | Khushu | 0.24.11 | no launcher activity |
| `com.anchor.software` | Anchor | 2.0.0 | no launcher activity |
| `io.github.melastore.shelf` | Shelf | 0.12.0 | no launcher activity |
| `com.anisync.android` | AniSync | 3.5.0 | no launcher activity |

## Emulator run

- Own AVD `acos-set3-34` under `.cache/set3-avd`, with `ANDROID_AVD_HOME` there.
- API 34 `google_apis` x86_64 image, 1080x2400, density 420, headless, 3072 MB RAM, 4 cores.
- Console port 5600, adb device port 5601, own adb server port 5166. Other emulators and default adb port 5037 were not used.
- Internet was reachable from the guest (`ping 8.8.8.8` replies, airplane mode 0).
- All 100 apps ran in four batches of 25 through `tools/guard/guarded.sh --mem 10G --time 1500 --`.
- Batch results: batch 1 works 23, launched 1, degraded 1; batch 2 works 22, launched 2, degraded 1; batch 3 works 20, launched 2, degraded 3; batch 4 works 22, launched 2, degraded 1.
- All 13 non-`works` apps were retried once. No retry changed a verdict.
- Verdict and one final screenshot per app are in `.cache/set3-emulator` (`verdict.json`, `results.json`, `screenshots/`, `raw-batch-*`, `inspect/`, `emulator.log`). No screenshot exists for the four `FLAG_SECURE` failures or the install failure.
- The emulator was stopped by explicit PID 2170199 after the runs, and the AVD and temporary emulator home directories were deleted. Ports 5600, 5601, and 5166 are free.

### Emulator failures (13 apps)

| # | App | Framework | Result | Reason and evidence |
|---:|---|---|---|---|
| 1 | MyHackerspace (New) 2.3.1 | Views | `launched` | No tappable targets. The tree was sampled during loading (10 nodes, `Loading…`); the final tree has 60 nodes with clickable `Choose a hackerspace`, `Refresh`, and `Preferences`, and the screenshot shows the loaded station page. Retry repeated the same result. |
| 5 | Notes Tech 3.8.0 | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree has 40 nodes and shows the notes list; 2 taps hit OK. |
| 42 | AnySoftKeyboard - Hebrew Language Pack 5.1.6158 | Views | `launched` | No tappable targets. Welcome screen (16 nodes) has only text and an image, no clickable node. |
| 43 | Pilagá for AnySoftKeyboard 5.1.6158 | Views | `launched` | No tappable targets. Welcome screen (17 nodes) has only text and an image, no clickable node. |
| 48 | SMS Tech 1.35.0 | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree has 13 nodes and shows permission-controller Allow dialogs for contacts and phone calls; 2 taps hit Allow. |
| 55 | Paper Loop 2 1.0.2 | WebView | `launched` | No tappable targets. Tree has 4 empty canvas nodes; screenshot shows the game menu with `Paper Loop 2`, `AI HARD`, `RESPAWN`, and `tap to begin`. |
| 59 | Valv 2.4.1 | WebView | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree has 24 nodes and shows `Vault locked`, `Enter decryption password`, and `Unlock vault`; 2 taps focus the Password field. |
| 60 | Advanced PassGen 1.1.0 | Views | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Taps hit `Generate passwords` and `Generate`; tree has 99 nodes with generated passwords and strengths. |
| 63 | Boxcars 1.4.9 | Views | `launched` | No tappable targets. Screenshot shows the `bgammon.org` WebView login page (`Connect`, `Register`, `Play Offline`), but the tree has 7 empty nodes with no text or clickable node. |
| 66 | WiFi Walkie Talkie 1.14 | Views | `degraded/INSTALL_FAILED_DEPRECATED_SDK_VERSION` | Android 14 rejects the install: `App package must target at least SDK version 23, but found 16`; APK `targetSdkVersion` is 16. |
| 76 | Electrum Bitcoin Wallet 4.9.0 | Views | `launched` | No tappable targets. Screenshot shows the `Terms of Use` wizard (`Cancel`, `Create Wallet`, `Next`), but the tree has 8 empty nodes with no text or clickable node. |
| 79 | Kurdish for AnySoftKeyboard 5.1.6158 | Views | `launched` | No tappable targets. Welcome screen (16 nodes) has only text and an image, no clickable node. |
| 89 | Privacy Kit Lite 0.4.0 | Jetpack Compose | `degraded/BLANK_WEBVIEW` | After the onboarding taps, the keyboard is open on the `Apps` search screen and covers the bottom navigation label `Apps` rect `[145,2258][216,2295]`, which is uniform (1 colour, 0.00% non-dominant, 0 ink px, 0 edge px). Screenshot shows the `Apps` screen. |

### False positives (24 apps marked `works` but not a working app screen)

All 87 `works` screenshots were inspected on 6 contact sheets. For every false positive, the foreground package is a system package, not the app package:

| # | App | Framework | Foreground package | What the screenshot shows |
|---:|---|---|---|---|
| 2 | Gendie - Grammatical Gender Trainer 2.0.1 | Jetpack Compose | `com.google.android.gms` | Google sign-in screen |
| 6 | Limpazap 5.5.2 | Flutter | `com.android.settings` | Settings All files access screen |
| 7 | StudiPassau 2.2.2 | Flutter | `com.google.android.gms` | Google sign-in screen |
| 9 | tankste! - Your fuel price app 2.2.2 | Flutter | `com.google.android.permissioncontroller` | location permission dialog |
| 12 | Audio Source 1.5 | WebView | `com.google.android.gms` | Google sign-in screen |
| 25 | AAT Another Activity Tracker v1.30.1 | Views | `com.android.settings` | Settings All files access screen |
| 30 | Momiji 1.1.9 | WebView | `com.android.chrome` | Chrome first-run `Welcome to Chrome` sign-in screen |
| 31 | Key Mapper GUI Keyboard 1.4.6 | WebView | `com.android.settings` | Settings On-screen keyboard screen |
| 32 | LibreCuts Beta 1.0-beta7 | WebView | `com.google.android.gms` | Google sign-in screen |
| 37 | Bematist 1.3.1 | Jetpack Compose | `com.google.android.documentsui` | DocumentsUI folder picker (`USE THIS FOLDER`) |
| 45 | Scratchpad Launcher 2026.12.3 | Views | `com.google.android.permissioncontroller` | system default-home role dialog |
| 46 | Clipeus 1.1.1 | WebView | `com.google.android.gms` | Google sign-in screen |
| 50 | Baby Touch Lock 1.1.0 | WebView | `com.android.settings` | Settings Accessibility screen |
| 54 | DroidOS Launcher 2.1 | WebView | `com.android.settings` | Settings app notifications screen |
| 56 | Voice Notify 1.4.4 | Jetpack Compose | `com.android.settings` | Settings Device & app notifications screen |
| 58 | Mushroom Compass 1.0.2 | Flutter | `com.google.android.permissioncontroller` | location permission dialog |
| 64 | Daily Screen Time 1.0 | WebView | `com.android.settings` | Settings app notifications screen |
| 67 | Puzzle Games 2.0.10 | Flutter | `com.google.android.gms` | Google sign-in screen |
| 75 | Otoscope 0.11.1 | Jetpack Compose | `com.google.android.permissioncontroller` | nearby devices permission dialog |
| 78 | FairEmail 1.2345 | WebView | `com.google.android.gms` | Google sign-in screen |
| 80 | Orgro 2.8.0 | Flutter | `com.google.android.documentsui` | DocumentsUI Recent document picker |
| 83 | Amaze File Manager 3.11.5 | WebView | `com.google.android.gms` | Google sign-in screen |
| 87 | Offi 14.0.12 | WebView | `com.google.android.permissioncontroller` | location permission dialog |
| 100 | Bubble Notice 1.0.9 | Jetpack Compose | `com.android.settings` | Settings Device & app notifications screen |

After these 24 false positives, 63 apps have a real app screen and app UI. Borderline screens kept as works: Slate and µLauncher (own launcher setup screens), Flash Alert (own in-app access request dialog), Energize and NWS Weather Alerts Widget (own privacy policy screens), kardi notes (own `Humans only!` screen), FMD (own Access control screen), Vento VNC/RDP Client (rendered remote desktop content), and XrayFA (own `Not connected` status screen).

## Frameworks

| Framework | Manifest | Emulator `works` | False positives | Real works | Failures |
|---|---:|---:|---:|---:|---:|
| Jetpack Compose | 40 | 37 | 5 | 32 | 3 |
| WebView | 25 | 23 | 11 | 12 | 2 |
| Views | 21 | 13 | 2 | 11 | 8 |
| Flutter | 13 | 13 | 6 | 7 | 0 |
| React Native | 1 | 1 | 0 | 1 | 0 |
| Game engine | 0 | 0 | 0 | 0 | 0 |
| Total | 100 | 87 | 24 | 63 | 13 |

## ACOS v0.12.0 run (unseen final exam)

Ran all 100 apps of `tools/compat/apps-new-100-set3.tsv` on ACOS release binaries at `9a8f9c439` (`release/0.12.0`), with 0 ACOS code changes for Set 3:

- **Total ACOS `works`:** 81 / 100 (81.0%)
- **ACOS `works` on 63 real emulator-working apps:** **55 / 63 (87.3%)**
- **Retries:** 19 failing apps retried alone; 0 recovered (all 19 reproduced identically).
- **Screenshot check:** all 55 ACOS `works` among the 63 emulator-working apps checked; 0 missing, 0 blank/low-color.

### ACOS failures among the 63 emulator-working apps (8)

| App | Framework | Result / Code | Failure class | Exact error message |
|---|---|---|---|---|
| SilentSuite - Secure Data Sync 0.5.27-beta | WebView | `crash` / `APP_CRASHED` | `java.lang.UnsupportedOperationException` | `unsupported Android API: android.os.storage.IStorageManager code 66 (isUserKeyUnlocked)` |
| µLauncher 0.2.13 | Views | `crash` / `APP_CRASHED` | `java.lang.UnsupportedOperationException` | `unsupported Android API: android.os.IUserManager code 61 (isQuietModeEnabled)` |
| Super Productivity 20.4.0 | WebView | `degraded` / `INTERNAL` | `None` | `acos-art: INTERNAL: no guest probe sample newer than the floor 25 and the frame store that was current at request entry arrived within 750 ms` |
| Skysparkle DNS 1.4.1 | Jetpack Compose | `degraded` / `BLANK_WEBVIEW` | `None` | `text 'Get your access key' rect [63,297][744,389] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px)` |
| TrackerControl 2026.11.01-fdroid | Jetpack Compose | `crash` / `APP_CRASHED` | `java.lang.NullPointerException` | `Attempt to invoke interface method 'boolean android.net.IVpnManager.prepareVpn(java.lang.String, java.lang.String, int)' on a null object reference` |
| Supertonic TTS 3.3.8 | Jetpack Compose | `degraded` / `OBSERVATION_UNSETTLED` | `None` | `the last observation is not settled (newer-store)` |
| Ring-R 2.1 | Jetpack Compose | `degraded` / `OBSERVATION_UNSETTLED` | `None` | `the last observation is not settled (queue)` |
| XrayFA 1.7.4 | Jetpack Compose | `crash` / `APP_CRASHED` | `java.lang.InstantiationException` | `java.lang.Class<com.android.xrayfa.MainActivity> has no zero argument constructor` |

## Limits and notes

- The emulator is not isolated: system dialogs, GMS, Chrome, DocumentsUI, Settings and permission controller handled some taps. Those cases are counted as false positives above.
- Four apps failed with `FLAG_SECURE`: Notes Tech, SMS Tech, Valv, and Advanced PassGen. Their UI trees show real app screens, but no screenshot exists.
- Retried failures (13) gave the same verdict twice: 7 `launched`, 4 `degraded/SCREENSHOT_FAILED`, 1 `degraded/INSTALL_FAILED_DEPRECATED_SDK_VERSION`, 1 `degraded/BLANK_WEBVIEW`.
- No long-use task runs.
- Scratch cleanup: temporary emulator home, AVD directory, prefetch helper, and ports 5600/5601/5166 are gone.

# W-SCORE: ACOS v0.10.0 against a stock API 34 x86_64 emulator

Branch: `v0110/emulator-score`. Base: `v0110/integration` newest at start (`8c449f3a0`).

## Summary

| Item | Result |
|---|---|
| Score (strict rules) | **41 / 49 = 83.7 %** |
| Score with Ente Auth counted as emulator working (FLAG_SECURE screenshot limit) | 42 / 50 = 84.0 % |
| Score with Unitto counted as the same on both (see "Unitto") | 42 / 49 = 85.7 % |
| Apps that work on the emulator | 49 / 50 (`works`) |
| Apps that work on ACOS v0.10.0 | 42 / 50 (`works`) |
| Apps that work on both | 41 / 50 |
| Apps that differ | 9 (8 emulator works / ACOS fails, 1 emulator FLAG_SECURE / ACOS works) |
| AVD | `score34`, `system-images;android-34;google_apis;x86_64` (no API 34 `default` image is installed), `pixel_5` 1080x2340 @ 440 dpi, 3072 MiB RAM, 4 cores, headless, no audio, no snapshot |
| Raw evidence | `~/acos-evidence/v0110/SCORE/run1/` and `~/acos-evidence/v0110/SCORE/emulator-v0110.json` (local only, not in git) |
| Runner | `tools/compat/run-emulator-set.py` |

## Setup and method

- Created a new AVD in the worktree `.cache/avd-home`; own adb server on port 5154; emulator console 5556 / adb 5557; `-no-window -no-audio -no-boot-anim -no-snapshot -no-metrics -gpu swiftshader_indirect -port 5556 -memory 3072 -cores 4`. Full boot took about 26 s; `/dev/kvm` was used. The AVD was stopped by its PID and deleted at the end.
- Used the 50 apps and sha256 checksums from `tools/compat/apps.tsv` (the sanitized copy of the sweep manifest); all 49 public APK hashes matched. The local control app was run as "RefApp control" and is not named in git or committed raw data.
- `tools/compat/run-emulator-set.py` imports all classification helpers from `tools/compat/run-app-set.py` (no copied rules). Per app: uninstall leftovers, clear logcat, `adb install -r`, resolve the launcher activity, `am start -S`, wait for the first `Displayed` line, settle until the uiautomator tree is stable twice, take `screencap -p`, dump the uiautomator tree, take up to two taps with the same `clickable_targets` selection and selector matching, check logcat crash/ANR and process exit, read app process `VmHWM`/PSS, uninstall.
- Same result vocabulary as ACOS: `works` = non-empty tree, no blank/placeholder/Chromium/blank-WebView outcome, at least one tap OK; `launched` = tree present, no tappable target; `degraded` = empty tree or paint/screenshot/tree/start failure; `crash`, `hang`, `unsupported`.
- WebView pages: a uiautomator tree has no virtual page nodes, so the ACOS virtual-page-text rule cannot run. Chromium error text is still checked on the WebView host node; blank WebView rectangles and blank native text regions are checked from the screenshot with the same pixel helpers. 5 apps had WebView nodes.
- uiautomator parser: nodes with invalid bounds (zero or inverted area) or non-clickable text shorter than one glyph line (21 px, the same threshold as ACOS `MIN_GLYPH_LINE_PX`) are marked not visible. This drops uiautomator bounds slivers and clipped duplicates.
- The runner sets the three Android animation scales to 0 so `uiautomator dump` reaches idle on animated screens (for example the control app onboarding pulse).
- Every non-`works` app runs a second time after uninstall (`--retries 1`); `attempt_history` keeps the first attempt. Two apps used it: Ente Auth (both attempts `SCREENSHOT_FAILED`) and VLC (attempt 1 crashed, attempt 2 `works`).
- ACOS v0.10.0 results are the supplied sweep JSON in `~/acos-evidence/v0100/LEAD-r6/final/sweep/batch-*.json`; no new ACOS run was made.

## Apps that differ

| App | Emulator | ACOS v0.10.0 | Reason |
|---|---|---|---|
| Unitto Titanium yellow | works | degraded BLANK_WEBVIEW | emulator: -; ACOS: text 'No history' rect [437,296][643,307] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px) |
| Vinyl Music Player 1.11.0 | works | crash APP_CRASHED | emulator: -; ACOS: java.lang.RuntimeException: Unable to create service com.poupa.vi... |
| Tuta Calendar 375.261202.1 | works | crash APP_CRASHED | emulator: -; ACOS: java.lang.RuntimeException: Unable to start activity ComponentInf... |
| Ente Auth 4.4.26 | degraded SCREENSHOT_FAILED | works | emulator: screencap failed: FLAG_SECURE window blocks screenshots; ACOS: - |
| AnkiDroid 2.25.3 | works | degraded GUEST_EXITED | emulator: -; ACOS: guest exit status 10 while binding tree |
| Element Classic 1.6.62 | works | crash APP_CRASHED | emulator: -; ACOS: java.lang.IllegalArgumentException: bad request for android.app.I... |
| WiFiAnalyzer 3.3.1 | works | crash APP_CRASHED | emulator: -; ACOS: java.lang.RuntimeException: Unable to start activity ComponentInf... |
| Twire 2.12.3 | works | launched | emulator: -; ACOS: no tappable targets |
| KDE Connect 1.37.6 | works | crash APP_CRASHED | emulator: -; ACOS: java.lang.RuntimeException: Unable to create service org.kde.kdec... |

VLC 3.7.2 works on both in the final result, but it is flaky on the emulator: attempt 1 crashed with `APP_CRASHED` `android.app.RemoteServiceException$ForegroundServiceDidNotStartInTimeException` for `MediaParsingService` (logcat: `Context.startForegroundService() did not then call Service.startForeground()`), attempt 2 worked. It also crashed on both attempts in an earlier full pass on the same AVD before the data wipe. ACOS did not crash.

## Start time and memory

| Metric | ACOS v0.10.0 (50 apps) | Stock emulator (50 apps) |
|---|---|---|
| Launch wall time (ms) | n=50 median=1012.5 min=231.0 max=5304.0 | n=50 median=883.0 min=565.0 max=1623.0 |
| First frame (ms) | n=45 median=589.0 min=280.0 max=4760.0 | n=50 median=404.0 min=171.0 max=1242.0 |
| App process peak RSS (MiB) | n=50 median=117.0 min=50.0 max=462.0 | n=49 median=167.7 min=124.7 max=513.8 |
| Emulator host process RSS (MiB) | n/a (not isolated) | n=49 median=5070.6 min=4359.0 max=5284.0 |

- Definitions are not equal. ACOS `launch_wall_ms` is the CLI `acos launch` wall time after inspect; emulator `launch_wall_ms` is `am start` plus wait for the first `Displayed` logcat line (install time excluded). ACOS `first_frame_ms` is the first live frame from launch details; emulator `first_frame_ms` is ActivityManager `Displayed ... +Xms` for the first activity of the launch chain, which can be a redirect or a permission dialog. ACOS had no first frame for its 5 crashes.
- ACOS memory is the per-app guest process peak RSS from the session exit record; it excludes Host daemons and shared read-only pages. Emulator memory is the app process `VmHWM` read as root/shell from `/proc/<pid>/status` (fallback PSS), and the emulator host RSS is one QEMU process for the whole VM (guest RAM cap 3072 MiB; RSS includes shared mappings). Ente Auth has no memory value because the run stopped at the screenshot step. The emulator is not isolated: one persistent Android system shares launcher, GMS, Chrome and other system state across apps; ACOS gives each app its own Session.

## Limits of the comparison

- Stock emulator system apps change the tap path. Runtime permission dialogs and external intents are handled by the permission controller, Chrome, GMS, DocumentsUI, MediaProvider, Contacts and Settings; ACOS has none of these. In 20 of 49 emulator `works` runs the final foreground package was another package after the taps; in 12 apps a tap landed on a permission dialog. Both sides use the same tap selection code, but the observed trees and resulting screens differ.
- Ente Auth sets `FLAG_SECURE`; Android 14 `screencap` returns an empty file, so the screenshot/paint check cannot run. Strict rules give `degraded/SCREENSHOT_FAILED`; the app launches, has a non-empty tree (27 nodes, 7 clickable) and two taps OK. The 42/50 score counts it as emulator working; the strict 41/49 score excludes it.
- WebView: ACOS has virtual page nodes and a page-text ink check; uiautomator does not expose them, so the emulator side checks Chromium error text and non-blank WebView pixels only. This rule cannot be equal.
- Screen and tree differences: emulator is 1080x2340 @ 440 dpi; ACOS session default resolution differs. uiautomator omits/changes some nodes (bounds slivers, clipped duplicates, different visibility flags). Animations are disabled on the emulator for uiautomator idle; ACOS ran its default animation path. Runtime permissions are installed with plain stock defaults (not pre-granted), so first-launch dialogs appear on the emulator only.
- Network and Google services exist on the `google_apis` emulator (Chrome/GMS); ACOS has its own network path and no GMS/Chrome apps. Chrome first-run and GMS sign-in screens appeared after taps in some apps.
- AVD image is `google_apis`, not `default`: only `android-34/google_apis/x86_64` is installed (also 35/36 images exist, not used). No image was downloaded.
- Not run: new ACOS v0.10.0 sweep (supplied JSON used), physical device, alternate emulator resolutions/API levels, network-disabled runs, isolated per-app emulator sessions, and a second full 50-app final pass on a fresh AVD. Retries were in-run for Ente Auth and VLC; VLC flakiness was also seen in earlier passes.

## All 50 apps

| App | Emulator | ACOS v0.10.0 | Note |
|---|---|---|---|
| RefApp dev-f52df4f (control) | works | works | works on both |
| Jerboa 0.0.88 | works | works | works on both |
| Joplin 3.7.14 | works | works | works on both |
| Breezy Weather 6.2.2 | works | works | works on both |
| Material Files 1.7.5 | works | works | works on both |
| Tusky 33.1 | works | works | works on both |
| Fossify Gallery 1.14.3 | works | works | works on both |
| NewPipe 0.29.3 | works | works | works on both |
| Aves 1.15.14 | works | works | works on both |
| FluffyChat 2.11.6 | works | works | works on both |
| ReadYou 0.16.2 | works | works | works on both |
| Unitto Titanium yellow | works | degraded BLANK_WEBVIEW | ACOS: text 'No history' rect [437,296][643,307] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px) |
| Feeder 2.25.0 | works | works | works on both |
| Element X 26.12.0 | works | works | works on both |
| NextPlayer 0.21.0 | works | works | works on both |
| Plain 3.3.25 | works | works | works on both |
| FeedFlow 1.22.0 | works | works | works on both |
| F-Droid 2.0.3 | works | works | works on both |
| K-9 Mail 26.0 | works | works | works on both |
| Vinyl Music Player 1.11.0 | works | crash APP_CRASHED | ACOS: java.lang.RuntimeException: Unable to create service com.poupa.vi... |
| Jellyfin 2.7.3 | works | works | works on both |
| Tuta Calendar 375.261202.1 | works | crash APP_CRASHED | ACOS: java.lang.RuntimeException: Unable to start activity ComponentInf... |
| Ente Auth 4.4.26 | degraded SCREENSHOT_FAILED | works | emu: screencap failed: FLAG_SECURE window blocks screenshots |
| Wikipedia r50622-r-2026-12-02 | works | works | works on both |
| AnkiDroid 2.25.3 | works | degraded GUEST_EXITED | ACOS: guest exit status 10 while binding tree |
| VLC 3.7.2 | works | works | works on both; emulator attempt 1 crashed, attempt 2 worked |
| Organic Maps 2026.12.02-5-FDroid | works | works | works on both |
| Mastodon 2.13.8 | works | works | works on both |
| Element Classic 1.6.62 | works | crash APP_CRASHED | ACOS: java.lang.IllegalArgumentException: bad request for android.app.I... |
| Aegis Authenticator 3.4.3 | works | works | works on both |
| KeePassDX 4.6.1 | works | works | works on both |
| Nextcloud 35.1.1 RC1 | works | works | works on both |
| AntennaPod 3.13.0 | works | works | works on both |
| Fossify Music Player 1.8.6 | works | works | works on both |
| Fossify Camera Beta 1.5.0 | works | works | works on both |
| Open Camera 1.57 | works | works | works on both |
| StreetComplete 64.1 | works | works | works on both |
| Kiwix 4.0.1 | works | works | works on both |
| Gotify 2.10.1 | works | works | works on both |
| Nextcloud Notes 35.1.0 RC1 | works | works | works on both |
| Money Manager Ex 5.5.15-release | works | works | works on both |
| WiFiAnalyzer 3.3.1 | works | crash APP_CRASHED | ACOS: java.lang.RuntimeException: Unable to start activity ComponentInf... |
| Twire 2.12.3 | works | launched | ACOS: no tappable targets |
| Jitsi Meet 26.5.0 | works | works | works on both |
| Wire 4.36.0 | works | works | works on both |
| OpenTracks v4.29.0 | works | works | works on both |
| Markor 2026.10.0 | works | works | works on both |
| KDE Connect 1.37.6 | works | crash APP_CRASHED | ACOS: java.lang.RuntimeException: Unable to create service org.kde.kdec... |
| Aurora Store 4.8.5 | works | works | works on both |
| RunnerUp 2.11.0.1 | works | works | works on both |

## Unitto

The app behaves the same on both sides. The "No history" text is cut to a strip on the emulator
(`[433,313][648,323]`, 10 px high) and on ACOS (`[437,296][643,307]`, 11 px high). No side draws a pixel for it.

The two runners score this strip differently. The emulator runner ignores text strips under 21 px, because
`uiautomator` reports the remains of scrolled text (example: Joplin, 2 px high). The ACOS runner reports the
strip as not checked, and never as `works`. This protection against false passes stays. Without the exception
on the emulator side, the saved evidence gives a failure for Unitto and also a wrong failure for Joplin.

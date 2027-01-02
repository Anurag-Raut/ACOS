# V012-COMPAT: service, native and runner fixes for unseen apps

Branch: `v0120/compat`. Base commit: `4934fd496`. Final commit: `01e5e6bc4`. No push and no PR.

## Summary

| Item | Before | After |
|---|---|---:|
| The 35 failing apps from V012-NEW-APPS | 0 / 35 works | **11 / 35 works** |
| Result mix of the 35 apps | 27 crashes, 7 degraded, 1 launched | 11 works, 3 launched, 5 degraded, 16 crashes |
| Old 50 apps (`tools/compat/apps.tsv`) | 44 / 50 works | **44 / 50 works**, same 6 failures |
| Probe positive `sdk-gap-queries` | - | **PASS** |
| Probe negative `sdk-gap-queries-wrong` | - | **FAIL / ASSERTION_FAILED as expected** |
| `cargo test -p acos-services --no-fail-fast` | - | **1829 passed, 0 failed, 3 ignored** |
| `cargo test -p acos-art --no-fail-fast` | - | **456 passed, 0 failed, 1 ignored** |
| AGENTS.md rule 5 doc tests | - | **21 passed, 0 failed** |
| Runner unit tests `test_run_app_set.py` | - | **186 tests OK** |
| Workability tier 0, release | - | **8 / 8 PASS** with status-lag override |
| Workability tier 1, release | - | **29 PASS + 18 expected `FAIL(pinned)` negatives** after environment rerun |
| `tools/verify/check-layout.sh` | - | **check-private: ok; check-layout: ok** |
| Counter launch wall time, 5 runs | 1198.3 - 1356.9 ms (median 1291.3) | **1128.8 - 1141.9 ms (median 1139.3)** |
| Counter launch guest wall time, 5 runs | 1157 - 1317 ms (median 1246) | **1088 - 1101 ms (median 1099)** |
| Counter peak RSS | 636.2 - 638.0 MiB | **636.4 - 639.0 MiB** |
| Counter loaded classes | 2549 | **2549** |

The workability `check:status` check fails without an override because the integrator-owned `STATUS.md` names HEAD `f9306c362`, which is 36 commits behind this branch HEAD. This branch did not edit `STATUS.md`. The tier runs used `ACOS_STATUS_MAX_LAG=999` to run the remaining gates.

## Failing apps: before and after

| App | Before | After | Root cause | Fix | Open item |
|---|---|---|---|---|---|
| Matrix Rain Live Wallpaper | degraded APP_CRASHED | degraded APP_CRASHED | No guest activity handles `CHANGE_LIVE_WALLPAPER` | None (PART 1 j) | Needs a guest wallpaper chooser activity; new guest app/process requires approval |
| MoLe | degraded BLANK_WEBVIEW | **works** | Runner called a minority uniform label blank on a painted window | `5d848c3a0`, `e8b1549a0` | None |
| SeniorPath: System Design | crash APP_CRASHED | **works** | `IUiModeManager.setApplicationNightMode` unsupported | `cadef1453` | None |
| ForgeHeat | crash APP_CRASHED | **works** | `IActivityManager.isBackgroundRestricted` unsupported; widget inheritance call unsupported | `16be99b8f`, `eb99897ed` | None |
| Track & Graph | crash APP_CRASHED | launched | Night-mode call unsupported | `cadef1453` | No tappable targets; the emulator also reports `launched` |
| Oracle of Mary | degraded OBSERVATION_UNSETTLED | **works** | Runner did not accept a finite app queue that settles | `135889685` | None |
| ChordReader 2 | degraded GUEST_EXITED (2048 MiB) | **works** | Video output surface codec pool grew to the memory cap | `7d58019f9`; audio/battery queries `d1b976e55`, `3e76c41ad` | None |
| MidnightBeam | degraded BLANK_WEBVIEW | crash APP_CRASHED | WebView provider method `onResume()` unsupported | None (WebView owner) | WebView provider API |
| NicotinD | crash APP_CRASHED | crash APP_CRASHED | WebSettings geolocation; now WebView `getCookieManager()` unsupported | None (WebView owner) | WebView provider API |
| Kreate | crash APP_CRASHED | launched | `IntentFilter` parcel presence marker missing | `82ef25ab1` | No tappable targets; the emulator also reports `launched` |
| Kwik DEM (eur.rus) | launched | launched | App exposes no tappable targets | None | Same result as the emulator |
| LinkDroid for Linkwarden | crash APP_CRASHED | crash APP_CRASHED | WebSettings geolocation; now `setAllowFileAccess(true)` unsupported | None (WebView owner) | WebView file-URL access |
| RiPlay | crash GUEST_EXITED | crash APP_CRASHED | AudioFlinger effect codes; exit trigger is WebView `setMediaPlaybackRequiresUserGesture(false)` | `9a5da2ebb` | WebView autoplay policy; WebView owner |
| MinLauncher | crash APP_CRASHED | crash APP_CRASHED | `system.launcherapps` not attached; now `MANAGE_DEFAULT_APPS_SETTINGS` activity missing | `aab34a1c6` | Add the default-apps settings activity or leave unsupported |
| Rhythm | degraded OBSERVATION_UNSETTLED | **works** | MediaRouter, audio and widget calls unsupported; endless animation not proven | `4022526cf`, `d1b976e55`, `eb99897ed`, `9c09bffb6` | None |
| DanXi | crash NO_FRESH_FRAME | **works** | Missing `AndroidKeyStoreBCWorkaround` provider; provider prevented first frame | `7086e392a` | None |
| Waistline | crash APP_CRASHED | crash APP_CRASHED | WebSettings file-URL access; now Cordova `getCookieManager()` unsupported | None (WebView owner) | WebView provider API |
| RapidSplit | crash APP_CRASHED | crash APP_CRASHED | WebSettings `setDatabaseEnabled(true)` unsupported | None (WebView owner) | WebView WebSQL storage |
| Valencia Transit Reloaded | crash APP_CRASHED | crash APP_CRASHED | Missing legacy EGL native; now DNS/network `ENETUNREACH` for `www.fgv.es` | `eae472047` | App needs network egress; DNS/network returns unreachable |
| ciphernotes | crash APP_CRASHED | crash APP_CRASHED | WebSettings `setDatabaseEnabled(true)` unsupported | None (WebView owner) | WebView WebSQL storage |
| Classical Music Tagger | crash APP_CRASHED | degraded WEBVIEW_UNVERIFIED | `getPersistedUriPermissions` receiver was null; now only 0.9% of WebView area exposed | `667ca0ec3` | WebView content exposure; WebView owner |
| Bosun | crash APP_CRASHED | crash APP_CRASHED | WebSettings `setGeolocationEnabled(true)` unsupported | None (WebView owner) | WebView geolocation |
| Assistral | crash APP_CRASHED | crash APP_CRASHED | WebSettings Safe Browsing; now `getCookieManager()` unsupported | None (WebView owner) | WebView provider API |
| Open Secret Santa | crash APP_CRASHED | crash APP_CRASHED | WebSettings geolocation; now `getCookieManager()` unsupported | None (WebView owner) | WebView provider API |
| DoliDroid | degraded BLANK_WEBVIEW | degraded BLANK_WEBVIEW | WebView rectangle has ink but 0 edge pixels | None (WebView owner) | WebView paint check |
| pitcher | degraded OBSERVATION_UNSETTLED | **works** | Runner did not prove a periodic app queue | `9c09bffb6` | None |
| GuessThatPokemon | degraded BLANK_WEBVIEW | **works** | Low label under opaque higher-window padding called blank | `e8b1549a0`, `5d848c3a0` | None |
| Stack Tower 3D | crash APP_CRASHED | degraded PLACEHOLDER_CONTENT | Missing legacy EGL native; now second observation unsettled (`newer-store`) | `eae472047` | Second observation settle for `newer-store` |
| Key Mapper | crash APP_CRASHED | degraded APP_CRASHED | Audio playback query unsupported; now null `ITelephonyRegistry` causes NPE | `d1b976e55` | Missing TelephonyRegistry service/binder |
| AELF - Bible and day's reading | crash APP_CRASHED | crash APP_CRASHED | `VirtualDisplayConfig` had no codec; now WebView `clearCache(Z)V` unsupported | `269e895a6` | WebView provider API |
| Ghost - Onion Search | crash APP_CRASHED | crash APP_CRASHED | WebSettings geolocation; now `getCookieManager()` unsupported | None (WebView owner) | WebView provider API |
| Neo Backup | crash GUEST_EXITED | crash GUEST_EXITED | App root check fails (`su` missing), then app calls `System.exit(0)` | None | App chooses to exit; keep honest failure |
| Six Shooter | crash APP_CRASHED | crash APP_CRASHED | WebSettings autoplay; now `setAllowFileAccess(true)` unsupported | None (WebView owner) | WebView file-URL access |
| Ruam Mij | crash APP_CRASHED | **works** | `IPackageManager.getInstalledApplications` unsupported | `1c08717b3` | None |
| HRLY | crash APP_CRASHED | **works** | `deviceidle` service not published | `7da920644` | None |

## PART 1 item status

| Item | Status | Commit or result |
|---|---|---|
| a | Done | `1c08717b3` installed apps, `cadef1453` night mode, `16be99b8f` background restriction, `d1b976e55` audio queries, `eb99897ed` widget inheritance, `3e76c41ad` battery video reset, `4022526cf` MediaRouter routes |
| b | Done | `7da920644` publishes `deviceidle` with an empty power-save whitelist |
| c | Done | `aab34a1c6` attaches `system.launcherapps` on first use |
| d | Done | `667ca0ec3` publishes `uri_grants` with truthful state |
| e | Done | `82ef25ab1` writes IntentFilter list presence markers per AOSP |
| f | Done | `269e895a6` adds `VirtualDisplayConfig` codec and logical displays |
| g | Done | `eae472047` registers legacy EGL/GL natives when GLES is selected |
| h | Partial | `9a5da2ebb` adds control-only Equalizer and names `setParameters`. RiPlay exit trigger is WebView `setMediaPlaybackRequiresUserGesture(false)`, owned by the WebView agent |
| i | Done | `7086e392a` installs the keystore guard provider as `AndroidKeyStoreBCWorkaround`; DanXi works |
| j | Open | Emulator has a system live wallpaper chooser. ACOS has none. Options: add a minimal guest chooser activity (new guest app/activity, needs approval), or keep `ActivityNotFoundException`. No fake success was added |
| k | Done | `9c09bffb6` proves full-screen endless animation and periodic app queues; `135889685` re-observes a finite unsettled queue. Oracle of Mary, Rhythm and pitcher work. Stack Tower second observation remains open |
| l | Done | `7d58019f9` selects the BufferQueue codec pool (`917504`) for video output surfaces; ChordReader 2 works below the memory cap |
| m | Done | `5d848c3a0` and `e8b1549a0` fix runner false alarms for minority labels and opaque higher-window padding. MoLe and GuessThatPokemon work; negative blank cases stay failures |

## PART 2: SDK gaps

The repeatable scanner is `tools/compat/scan-sdk-gaps.py`; `tools/README.md` documents it. It reads the local APK DEX files with `python3 -I` and ranks public API 34 manager methods that reach unsupported or tombstoned ACOS Binder APIs.

The final scan over 149 local APKs finds 21 remaining rows. All stay `UNSUPPORTED_ANDROID_API`.

Implemented truthful answers in this task:

- Package manager: `getInstalledApplications`, `getPackageInfoVersioned`, `hasSigningCertificate`, `hasUidSigningCertificate`, `queryIntentActivityOptions`, `isAutoRevokeWhitelisted`, `canRequestPackageInstalls`.
- Activity manager: `isBackgroundRestricted`, `getProcessMemoryInfo`, `getHistoricalProcessStartReasons`, `getServices`, `getProcessesInErrorState`.
- Audio and media router: active playback configurations, player events, recording state, device queries, system routes, ringer mode, microphone mute.
- Input and IME: `getEnabledInputMethodSubtypeList`, stylus availability; stylus delegation stays unsupported.
- Notifications and shortcuts: `isNotificationPolicyAccessGranted` returns false; `pushDynamicShortcut` stores session shortcut state.
- Content, widget and battery: master sync state, syncable state, widget provider inheritance, permission-checked `noteResetVideo`.

### Remaining unsupported list (all 21 rows)

| # | APK count | Manager method | Binder interface | Status |
|---:|---:|---|---|---|
| 1 | 10 | `InputMethodManager.prepareStylusHandwritingDelegation` | `IInputMethodManager` | Stays unsupported: requires stylus handwriting session delegation |
| 2 | 3 | `ActivityManager.clearApplicationUserData` | `IActivityManager` | Stays unsupported: destructive data clear has no truthful implementation |
| 3 | 2 | `StatusBarManager.requestAddTileService` | `IStatusBarService` | Stays unsupported: no Quick Settings tile UI |
| 4 | 1 | `UserManager.isQuietModeEnabled` | `IUserManager` | Below the 2-APK threshold |
| 5 | 1 | `UserManager.requestQuietModeEnabled` | `IUserManager` | Below the 2-APK threshold |
| 6 | 1 | `StorageManager.getCacheQuotaBytes` | `IStorageManager` | Below the 2-APK threshold |
| 7 | 1 | `WallpaperManager.clear` | `IWallpaperManager` | Below the threshold; wallpaper service is tombstoned |
| 8 | 1 | `StorageManager.getAllocatableBytes` | `IStorageManager` | Below the 2-APK threshold |
| 9 | 1 | `StorageManager.allocateBytes` | `IStorageManager` | Below the 2-APK threshold |
| 10 | 1 | `PackageManager.getSystemSharedLibraryNames` | `IPackageManager` | Below the 2-APK threshold |
| 11 | 1 | `ContentResolver.setSyncAutomatically` | `IContentService` | Below the 2-APK threshold |
| 12 | 1 | `ContentResolver.getSyncAutomatically` | `IContentService` | Below the 2-APK threshold |
| 13 | 1 | `MediaRouter2.setRouteListingPreference` | `IMediaRouterService` | Below the 2-APK threshold |
| 14 | 1 | `WallpaperManager.setStream` | `IWallpaperManager` | Below the threshold; wallpaper service is tombstoned |
| 15 | 1 | `PackageManager.getPackagesHoldingPermissions` | `IPackageManager` | Below the 2-APK threshold |
| 16 | 1 | `StorageManager.openProxyFileDescriptor` | `IStorageManager` | Below the 2-APK threshold |
| 17 | 1 | `UiModeManager.getCustomNightModeStart` | `IUiModeManager` | Below the 2-APK threshold |
| 18 | 1 | `UiModeManager.getCustomNightModeEnd` | `IUiModeManager` | Below the 2-APK threshold |
| 19 | 1 | `WallpaperManager.getDesiredMinimumWidth` | `IWallpaperManager` | Below the threshold; wallpaper service is tombstoned |
| 20 | 1 | `WallpaperManager.getDesiredMinimumHeight` | `IWallpaperManager` | Below the threshold; wallpaper service is tombstoned |
| 21 | 1 | `PackageManager.isPackageSuspended` | `IPackageManager` | Below the 2-APK threshold |

## AOSP field-order sources

Each parcel and Binder layout was copied from the AOSP reference checkout. The source files used are:

| Format or behavior | AOSP source file |
|---|---|
| `IntentFilter.writeToParcel` | `base/core/java/android/content/IntentFilter.java:2927` |
| `VirtualDisplayConfig` parcel | `base/core/java/android/hardware/display/VirtualDisplayConfig.java:197`; `base/core/java/android/view/Surface.java:821` |
| `UriPermission` parcel | `base/core/java/android/content/UriPermission.java:100` |
| `GrantedUriPermission` parcel | `base/core/java/android/app/GrantedUriPermission.java:52` |
| `VersionedPackage` parcel | `base/core/java/android/content/pm/VersionedPackage.java:119` |
| `Debug.MemoryInfo` parcel | `base/core/java/android/os/Debug.java:906` |
| `AudioPlaybackConfiguration` parcel | `base/media/java/android/media/AudioPlaybackConfiguration.java:777` |
| `MediaRoute2Info` parcel | `base/media/java/android/media/MediaRoute2Info.java:988` |
| `AudioAttributes` parcel | `base/media/java/android/media/AudioAttributes.java:1349` |
| `LauncherActivityInfoInternal` parcel | `base/core/java/android/content/pm/LauncherActivityInfoInternal.java:79` |
| `IncrementalStatesInfo` parcel | `base/core/java/android/content/pm/IncrementalStatesInfo.java:62` |
| `ResolveInfo` parcel | `base/core/java/android/content/pm/ResolveInfo.java:478` |
| `queryIntentActivityOptions` ordering | `base/services/core/java/com/android/server/pm/ResolveIntentHelper.java` |
| `ShortcutInfo` parcel | `base/core/java/android/content/pm/ShortcutInfo.java:2415` |
| `ApplicationStartInfo` parcel | `base/core/java/android/app/ApplicationStartInfo.java:616` |
| ActivityManager Binder signatures | `base/core/java/android/app/IActivityManager.aidl` (`registerReceiverWithFeature` line 179, `getProcessMemoryInfo` 371, `isBackgroundRestricted` 634, `getHistoricalProcessStartReasons` 719) |
| PackageManager Binder signatures | `base/core/java/android/content/pm/IPackageManager.aidl` (`getPackageInfoVersioned` 78, `queryIntentActivityOptions` 142, `getInstalledApplications` 186, `hasSigningCertificate` 723, `hasUidSigningCertificate` 725) |
| UiModeManager Binder signature | `base/core/java/android/app/IUiModeManager.aidl:132` |
| URI grants Binder signatures | `base/core/java/android/app/IUriGrantsManager.aidl` |
| Launcher apps Binder signatures | `base/core/java/android/content/pm/ILauncherApps.aidl` |
| Notification Binder signatures | `base/core/java/android/app/INotificationManager.aidl` |
| Media router Binder signatures | `base/media/java/android/media/IMediaRouterService.aidl` |
| Audio Binder signatures | `base/media/java/android/media/IAudioService.aidl` |
| Input Binder signatures | `base/core/java/android/hardware/input/IInputManager.aidl` |

## Validation

- Probe positive: `scenarios/sdk-gap-queries.yaml` passed. The probe checks real process memory, empty start history, stylus unavailable, signing certificate match and mismatch for package and UID.
- Probe negative: `scenarios/negative/sdk-gap-queries-wrong.yaml` failed with `ASSERTION_FAILED` as expected.
- `cargo test -p acos-services --no-fail-fast`: 1829 passed, 0 failed, 3 ignored.
- `cargo test -p acos-art --no-fail-fast`: 456 passed, 0 failed, 1 ignored. The test run used a tmpfs `TMPDIR` for the zygote mount test and the built dexprogs fixture.
- AGENTS.md rule 5: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` and `cargo test -p acos-services --test modules_doc` passed (21 tests).
- `python3 tools/compat/test_run_app_set.py`: 186 tests OK.
- Failing 35 rerun: 11 works. Old 50 rerun: 44 works, identical to the before run. Both old-50 runs fail Joplin, Unitto (`TEXT_UNVERIFIED`), Jellyfin, Tuta Calendar, AnkiDroid and Twire.
- Workability tier 0 release: 8 / 8 PASS with `ACOS_STATUS_MAX_LAG=999`. Without the override only `check:status` fails on the stale integrator-owned `STATUS.md`.
- Workability tier 1 release: 27 PASS and 18 expected `FAIL(pinned)` negative scenarios. The two environment failures (`mcp:full`, `smoke:system-apps`) passed on rerun after building the testlab APKs and using a short private runtime path. Final count: 29 PASS, 18 expected `FAIL(pinned)`, no unexpected failure.
- `tools/verify/check-layout.sh`: `check-private: ok`, `check-layout: ok`.
- Speed and memory, 5 counter fixture launches with release binaries from the same clean commit: CLI wall 1128.8 - 1141.9 ms (median 1139.3), guest wall 1088 - 1101 ms (median 1099), peak RSS 636.4 - 639.0 MiB, loaded classes 2549. Before: CLI wall 1198.3 - 1356.9 ms (median 1291.3), guest wall 1157 - 1317 ms (median 1246), peak RSS 636.2 - 638.0 MiB, loaded classes 2549.

## Commits

```
e833b09b3 feat: add seeded 100-app compatibility manifest
0594ca894 docs: add v0.11.1 100-app compatibility report
82ef25ab1 fix: IntentFilter pattern and authority lists carry no presence marker
269e895a6 fix: add VirtualDisplayConfig codec and logical virtual displays
667ca0ec3 fix: publish uri_grants with truthful URI permission state
7da920644 fix: publish deviceidle service with empty power-save whitelist
aab34a1c6 fix: attach launcher apps service on first use from package state
1c08717b3 fix: return installed applications from package manager
16be99b8f fix: answer background restriction query for the calling package
d1b976e55 fix: answer audio playback, recording and device queries
4022526cf fix: report the built-in speaker route from MediaRouterService
eb99897ed fix: handle app widget provider inheritance notification
3e76c41ad fix: enforce device stats permission for battery video reset
eae472047 fix: register legacy EGL and GL native methods when GLES is selected
9a5da2ebb fix: support control-only Equalizer effect and name AudioFlinger setParameters
7086e392a fix: register keystore guard provider as AndroidKeyStoreBCWorkaround
cadef1453 fix: apply and persist per-app night mode in IUiModeManager.setApplicationNightMode
5d848c3a0 fix: avoid BLANK_WEBVIEW false alarms on minority uniform labels in painted windows
8aeffcdce feat: add SDK gap scanner and truthful answers for top read-only Binder queries
e8337c28c fix: answer INotificationManager.isNotificationPolicyAccessGranted with false
35fdd7626 docs: attach orientation drain doc comment to its function
9c09bffb6 fix(compat): prove full-screen endless animations and periodic app queues
7d58019f9 fix(compat): select BufferQueue codec pool for video output surfaces
67a1a1933 fix(compat): scan service module subdirectories in SDK gap scanner
f282c6d2b feat: answer IPackageManager.getPackageInfoVersioned from installed packages
5dec31f63 feat: answer IPackageManager signing certificate queries from stored signers
089da2675 feat: accept ShortcutManager.pushDynamicShortcut into session shortcut state
019634b82 feat: answer queryIntentActivityOptions with ResolveIntentHelper ordering
384234c56 fix(compat): filter hidden AOSP manager methods in SDK gap scanner
453b90c09 feat: answer process memory, start history and stylus availability queries
98394d922 fix(compat): skip tombstoned SDK methods served by off nodes
6da9d8634 test: probe process memory, start history, stylus and signing queries
e8b1549a0 fix(compat): prove opaque higher-window padding covers lower labels
135889685 fix(compat): wait for a finite app queue to settle before sampling
01e5e6bc4 test: expect both control-only audio effects at session first use
```

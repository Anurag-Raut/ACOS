# V012-NEW-APPS: 100 unseen F-Droid apps on ACOS v0.11.1

Branch: `v0120/apps`. Base commit: `4934fd496`. Manifest and picker commit: `e833b09b3`.

## Summary

| Item | Result |
|---|---|
| Strict score, comparable with the stock emulator | **55 / 82 = 67.1 %** |
| ACOS v0.11.1 strict `works` | 65 / 100 |
| Stock API 34 x86_64 emulator strict `works` | 82 / 100 |
| Both work | 55 / 100 |
| Emulator works / ACOS does not work | 27 |
| ACOS works / emulator does not work | 10 |
| Neither works | 8 |
| ARM-only share before ABI filter | 433 / 3811 = 11.36 % |
| Sample | 100 apps, F-Droid index seed `20261225`, 24-month cutoff `2024-12-25`, APK size limit 150,000,000 bytes |
| Replacements | 7 sampled apps had no launcher activity and were replaced |
| Framework split | Flutter 20, Jetpack Compose 41, React Native 1, Views 10, WebView 28 |
| Raw evidence | `~/acos-evidence/v0120/new-apps/` (local only, not in git) |
| Runners | `tools/compat/run-app-set.py`, `tools/compat/run-emulator-set.py` |

The strict score counts only emulator `works` results. It excludes `FLAG_SECURE`, blank-WebView paint checks, tree failures, and `launched` results on the emulator. Section "Runner limits and sensitivity" lists the effect of the runner limits.

## Setup and method

- Downloaded a fresh F-Droid index with 5169 packages to `.cache/compat-index/index-v2.json`.
- Selected one version for each package. The picker used the highest version code with the preferred signer. It preferred versions without `releaseChannels` when such versions existed.
- Applied base filters: release age over 24 months, APK over 150 MB, minimum SDK over the image level, and old-manifest packages. Picker counts: `after_base_filters=3811`, `arm_only_dropped=433`, `eligible_abi=3378`. Filter reasons: `old=1256`, `size=50`, `min_sdk=6`, `old_manifest=46`. The picker parsed old manifests from 49 F-Droid package URLs.
- Counted ARM-only share over the 3811 candidates after base filters and before the ABI filter. The share is 433 / 3811 = 11.36 %.
- Sampled 100 apps with seed `20261225`. The picker inspected 107 apps. Seven inspected apps had no launcher activity and were replaced: `app.justyo.android.floss`, `net.pgaskin.batterytile`, `org.fossify.notes`, `com.tk.quicksearch`, `com.devwithzachary.completelinuxinstaller`, `com.anchor.software`, and `io.github.bropines.tailscaled`.
- Classified frameworks with a static heuristic from APK ZIP entries, DEX strings, and layout resources. Categories: Flutter, React Native, Game engine, Jetpack Compose, WebView, Views. The sample contains no Game engine apps.
- Ran ACOS v0.11.1 with a private `ACOS_RUNTIME_DIR` in four batches of 25 apps. Each batch wrote JSON. Each side used `--retries 1`. All batch JSONs show boot image cache `hit` after the warm-up attempt.
- Created a new API 34 x86_64 AVD in worktree `.cache/avd-home`. Used an own adb server on port 5154 and emulator console port 5556 / adb port 5557. The emulator ran headless, no audio, no boot animation, no snapshot, and no metrics, with 3072 MiB RAM and 4 cores. Did not touch the owner emulator or adb server.
- Ran the emulator in four batches of 25 apps with `tools/compat/run-emulator-set.py` and `--retries 1`. The same result rules apply on both sides. `works` requires a non-empty tree, no blank or placeholder outcome, and at least one tap OK.
- Stopped the emulator by PID at the end and deleted `.cache/avd-home`. The owner emulator on 5554/5555 and the owner adb server on 5037 stayed unchanged.
- Changes in this task are limited to the picker, the manifest, `tools/README.md`, and this report. No `crates/` files changed. No ACOS fix was made.

## Score by framework

| Framework | Apps | Emulator works | Both work | Strict score |
|---|---:|---:|---:|---:|
| Flutter | 20 | 19 | 18 | 94.7 % |
| Jetpack Compose | 41 | 31 | 20 | 64.5 % |
| React Native | 1 | 1 | 1 | 100.0 % |
| Views | 10 | 8 | 6 | 75.0 % |
| WebView | 28 | 23 | 10 | 43.5 % |
| **Total** | **100** | **82** | **55** | **67.1 %** |

## Root causes: emulator works, ACOS fails (27 apps)

The table is ordered by app count.

| Root cause | Apps | Exact failure |
|---|---:|---|
| WebView `WebSettings` call not supported | 9 | `java.lang.UnsupportedOperationException: ACOS WebView provider: WebSettings.<method> cannot be honoured: ...` |
| Unsupported Android Binder service API | 4 | `java.lang.UnsupportedOperationException: unsupported Android API: <service> code <n> (<method>)` |
| Blank-WebView paint check | 4 | `degraded/BLANK_WEBVIEW`. Exact rect or text check failed. Screenshots show UI or an error page. |
| Observation did not settle | 3 | `degraded/OBSERVATION_UNSETTLED` with reason `queue`, `newer-store`, or `deadline`. No crash logged. Screenshots show UI. |
| Live wallpaper chooser activity missing | 1 | `android.content.ActivityNotFoundException: No Activity found to handle Intent { act=android.service.wallpaper.CHANGE_LIVE_WALLPAPER (has extras) }` |
| Flutter secure storage provider missing and no fresh frame | 1 | `java.security.NoSuchProviderException: No such provider: AndroidKeyStoreBCWorkaround`; runner reports `NO_FRESH_FRAME` |
| Unattached `system.launcherapps` service module | 1 | `java.lang.UnsupportedOperationException: "launcherapps" is provided by service module "system.launcherapps", which is not attached` |
| Missing `deviceidle` system service | 1 | `java.lang.NullPointerException` in `android.os.PowerExemptionManager.<init>` because `DeviceIdleManager.getService()` is null |
| Missing EGL JNI native method | 1 | `java.lang.UnsatisfiedLinkError: No implementation found for void com.google.android.gles_jni.EGLImpl._nativeClassInit()` |
| Exit status 1 after audio and parcel errors | 1 | `GUEST_EXIT_AFTER_RESUME`, exit status 1, `System.exit called, status: 1`. Exact trigger is not known. |
| Memory cap reached, then SIGTERM | 1 | Attempt 1 `OBSERVATION_UNSETTLED (deadline)`, attempt 2 `GUEST_EXITED` `SIGTERM` while binding the tree. Peak cgroup use was 2048 MiB on both attempts, `oom_kills=0`. Exact allocation source is not known. |

### WebView `WebSettings` (9 apps)

Eight apps wrap the cause in this common activity start error:

`java.lang.RuntimeException: Unable to start activity ComponentInfo{<package>/<activity>}: java.lang.UnsupportedOperationException: ACOS WebView provider: WebSettings.<method> cannot be honoured: ...`

Common wrapper frames, first five: `android.app.ActivityThread.performLaunchActivity(ActivityThread.java:3782)`; `android.app.ActivityThread.handleLaunchActivity(ActivityThread.java:3922)`; `android.app.servertransaction.LaunchActivityItem.execute(LaunchActivityItem.java:103)`; `android.app.servertransaction.TransactionExecutor.executeCallbacks(TransactionExecutor.java:139)`; `android.app.servertransaction.TransactionExecutor.execute(TransactionExecutor.java:96)`.

| App | Exact cause message | Top five cause frames |
|---|---|---|
| Assistral | `WebSettings.setSafeBrowsingEnabled(true) cannot be honoured: the pinned engine has no Safe Browsing integration` | `com.android.webview.chromium.WebSettingsChromium.setSafeBrowsingEnabled(WebSettingsChromium.java:435)`; `g.a(r8-map-id-26854c640452f5eed5b5589010ded9d85c491b3080c177848a4a07a5836f16d3:2)`; `org.shano.assistral.MainActivity.onCreate(r8-map-id-26854c640452f5eed5b5589010ded9d85c491b3080c177848a4a07a5836f16d3:203)`; `android.app.Activity.performCreate(Activity.java:8595)`; `android.app.Activity.performCreate(Activity.java:8573)` |
| Bosun | `WebSettings.setGeolocationEnabled(true) cannot be honoured: WebView geolocation is not implemented` | `com.android.webview.chromium.WebSettingsChromium.setGeolocationEnabled(WebSettingsChromium.java:340)`; `com.bosun.app.RustWebView.<init>(Unknown Source:41)`; `android.os.MessageQueue.nativePollOnce(Native Method)`; `android.os.MessageQueue.next(MessageQueue.java:335)`; `android.os.Looper.loopOnce(Looper.java:162)` |
| LinkDroid for Linkwarden | `WebSettings.setGeolocationEnabled(true) cannot be honoured: WebView geolocation is not implemented` | `com.android.webview.chromium.WebSettingsChromium.setGeolocationEnabled(WebSettingsChromium.java:340)`; `com.sbv.linkdroid.MainActivity.onCreate(MainActivity.java:171)`; `android.app.Activity.performCreate(Activity.java:8595)`; `android.app.Activity.performCreate(Activity.java:8573)`; `android.app.Instrumentation.callActivityOnCreate(Instrumentation.java:1456)` |
| NicotinD | `WebSettings.setGeolocationEnabled(true) cannot be honoured: WebView geolocation is not implemented` | `com.android.webview.chromium.WebSettingsChromium.setGeolocationEnabled(WebSettingsChromium.java:340)`; `com.getcapacitor.h.K(r8-map-id-181379b527e6614b9f70fa330e92f7564b159386635b6ebea78119389ef469ed:14)`; `com.getcapacitor.h.<init>(r8-map-id-181379b527e6614b9f70fa330e92f7564b159386635b6ebea78119389ef469ed:25)`; `com.getcapacitor.h.<init>(r8-map-id-181379b527e6614b9f70fa330e92f7564b159386635b6ebea78119389ef469ed:1)`; `com.getcapacitor.h$b.c(r8-map-id-181379b527e6614b9f70fa330e92f7564b159386635b6ebea78119389ef469ed:95)` |
| Open Secret Santa | `WebSettings.setGeolocationEnabled(true) cannot be honoured: WebView geolocation is not implemented` | `com.android.webview.chromium.WebSettingsChromium.setGeolocationEnabled(WebSettingsChromium.java:340)`; `com.getcapacitor.j.J(SourceFile:14)`; `com.getcapacitor.j.<init>(SourceFile:25)`; `com.getcapacitor.j.<init>(SourceFile:1)`; `com.getcapacitor.j$b.c(SourceFile:96)` |
| Six Shooter | `WebSettings.setMediaPlaybackRequiresUserGesture(false) cannot be honoured: the pinned engine has no per-view autoplay policy and always requires a user gesture` | `com.android.webview.chromium.WebSettingsChromium.setMediaPlaybackRequiresUserGesture(WebSettingsChromium.java:46)`; `dk.dustytales.sixshooter.MainActivity.onCreate(MainActivity.java:57)`; `android.app.Activity.performCreate(Activity.java:8595)`; `android.app.Activity.performCreate(Activity.java:8573)`; `android.app.Instrumentation.callActivityOnCreate(Instrumentation.java:1456)` |
| Waistline | `WebSettings.setAllowUniversalAccessFromFileURLs(true) cannot be honoured: file-URL universal access is not served` | `com.android.webview.chromium.WebSettingsChromium.setAllowUniversalAccessFromFileURLs(WebSettingsChromium.java:292)`; `org.apache.cordova.engine.SystemWebViewEngine.initWebViewSettings(SystemWebViewEngine.java:167)`; `org.apache.cordova.engine.SystemWebViewEngine.init(SystemWebViewEngine.java:108)`; `org.apache.cordova.CordovaWebViewImpl.init(CordovaWebViewImpl.java:114)`; `org.apache.cordova.CordovaActivity.init(CordovaActivity.java:170)` |
| ciphernotes | `WebSettings.setDatabaseEnabled(true) cannot be honoured: the pinned engine has no WebSQL database storage` | `com.android.webview.chromium.WebSettingsChromium.setDatabaseEnabled(WebSettingsChromium.java:316)`; `com.ciphernotes.twa.LocalWebViewActivity.R0(SourceFile:12)`; `com.ciphernotes.twa.LocalWebViewActivity.onCreate(SourceFile:47)`; `android.app.Activity.performCreate(Activity.java:8595)`; `android.app.Activity.performCreate(Activity.java:8573)` |
| RapidSplit | `WebSettings.setDatabaseEnabled(true) cannot be honoured: the pinned engine has no WebSQL database storage` | `com.android.webview.chromium.WebSettingsChromium.setDatabaseEnabled(WebSettingsChromium.java:316)`; `app.rapidsplit.MainActivity.onCreate(MainActivity.java:53)`; `android.app.Activity.performCreate(Activity.java:8595)`; `android.app.Activity.performCreate(Activity.java:8573)`; `android.app.Instrumentation.callActivityOnCreate(Instrumentation.java:1456)` |

### Unsupported Android Binder service API (4 apps)

| App | Exact exception | Top five stack frames |
|---|---|---|
| Ruam Mij | `java.lang.UnsupportedOperationException: unsupported Android API: android.content.pm.IPackageManager code 39 (getInstalledApplications)` | `android.os.Parcel.createExceptionOrNull(Parcel.java:3069)`; `android.os.Parcel.createException(Parcel.java:3041)`; `android.os.Parcel.readException(Parcel.java:3024)`; `android.os.Parcel.readException(Parcel.java:2966)`; `android.content.pm.IPackageManager$Stub$Proxy.getInstalledApplications(IPackageManager.java:5139)` |
| SeniorPath: System Design | `java.lang.UnsupportedOperationException: unsupported Android API: android.app.IUiModeManager code 10 (setApplicationNightMode)` | `android.os.Parcel.createExceptionOrNull(Parcel.java:3069)`; `android.os.Parcel.createException(Parcel.java:3041)`; `android.os.Parcel.readException(Parcel.java:3024)`; `android.os.Parcel.readException(Parcel.java:2966)`; `android.app.IUiModeManager$Stub$Proxy.setApplicationNightMode(IUiModeManager.java:792)` |
| ForgeHeat | `java.lang.UnsupportedOperationException: unsupported Android API: android.app.IActivityManager code 203 (isBackgroundRestricted)` | `android.os.Parcel.createExceptionOrNull(Parcel.java:3069)`; `android.os.Parcel.createException(Parcel.java:3041)`; `android.os.Parcel.readException(Parcel.java:3024)`; `android.os.Parcel.readException(Parcel.java:2966)`; `android.app.IActivityManager$Stub$Proxy.isBackgroundRestricted(IActivityManager.java:9066)` |
| Key Mapper | Outer: `java.lang.RuntimeException: Unable to create application io.github.sds100.keymapper.KeyMapperApp`. Cause: `java.lang.UnsupportedOperationException: unsupported Android API: android.media.IAudioService code 118 (getActivePlaybackConfigurations)` | Cause frames: `android.os.Parcel.createExceptionOrNull(Parcel.java:3069)`; `android.os.Parcel.createException(Parcel.java:3041)`; `android.os.Parcel.readException(Parcel.java:3024)`; `android.os.Parcel.readException(Parcel.java:2966)`; `android.media.IAudioService$Stub$Proxy.getActivePlaybackConfigurations(IAudioService.java:6165)` |

ForgeHeat also logged `com.android.internal.appwidget.IAppWidgetService code 24 (notifyProviderInheritance)` with `UNSUPPORTED_ANDROID_API`.

### Other single-app causes (7 apps)

| App | Exact error and top evidence |
|---|---|
| Matrix Rain Live Wallpaper | `android.content.ActivityNotFoundException: No Activity found to handle Intent { act=android.service.wallpaper.CHANGE_LIVE_WALLPAPER (has extras) }`. Top frames: `android.app.Instrumentation.checkStartActivityResult(Instrumentation.java:2239)`; `android.app.Instrumentation.execStartActivity(Instrumentation.java:1878)`; `android.app.Activity.startActivityForResult(Activity.java:5589)`; `android.app.Activity.startActivityForResult(Activity.java:5547)`; `android.app.Activity.startActivity(Activity.java:6045)`. The app failed after the tap. |
| DanXi | Runner: `LIVE_FRAME_UNAVAILABLE: acos-art: NO_FRESH_FRAME: the first traversal skipped its draw`. Attempt 1 had `draw_skip=traversal:view_not_visible`; attempt 2 had `draw_skip=traversal:predraw_android.view.SurfaceView$$ExternalSynthetic...`. Logcat: `E/FlutterSecureStorage: Failed to initialize storage cipher` and `java.security.NoSuchProviderException: No such provider: AndroidKeyStoreBCWorkaround`. Flutter logged `Unhandled Exception: PlatformException(Exception encountered, No such provider: AndroidKeyStoreBCWorkaround, ...)`. Top logcat frames: `javax.crypto.Cipher.getInstance(Cipher.java:672)`; `g6.m(r8-map-id-cc59c22a5fb4ef656cd9aa2db9f46a0fcd1e9fca265c1c7c69ee06dabb1b614a:31)`; `e1.<init>(r8-map-id-cc59c22a5fb4ef656cd9aa2db9f46a0fcd1e9fca265c1c7c69ee06dabb1b614a:231)`; `fd.c(r8-map-id-cc59c22a5fb4ef656cd9aa2db9f46a0fcd1e9fca265c1c7c69ee06dabb1b614a:20)`; `fd.e(r8-map-id-cc59c22a5fb4ef656cd9aa2db9f46a0fcd1e9fca265c1c7c69ee06dabb1b614a:17)`. |
| MinLauncher | `java.lang.RuntimeException: Unable to start activity ComponentInfo{io.github.ouj4k2q5.minlauncher/app.minlauncher.MainActivity}: java.lang.UnsupportedOperationException: "launcherapps" is provided by service module "system.launcherapps", which is not attached — attach it: acos_launch {"services": [{"id": "system.launcherapps", "profile": "real"}]}`. Cause frames: `android.os.Parcel.createExceptionOrNull(Parcel.java:3069)`; `android.os.Parcel.createException(Parcel.java:3041)`; `android.os.Parcel.readException(Parcel.java:3024)`; `android.os.Parcel.readException(Parcel.java:2966)`; `android.content.pm.ILauncherApps$Stub$Proxy.addOnAppsChangedListener(ILauncherApps.java:861)`. |
| HRLY | Outer: `java.lang.RuntimeException: Unable to start activity ComponentInfo{com.ltrademark.hourly/com.ltrademark.hourly.MainActivity}`. Cause: `java.lang.NullPointerException: Attempt to invoke virtual method 'android.os.IDeviceIdleController android.os.DeviceIdleManager.getService()' on a null object reference`. Cause frames: `android.os.PowerExemptionManager.<init>(PowerExemptionManager.java:514)`; `android.app.job.JobSchedulerFrameworkInitializer$$ExternalSyntheticLambda3.createService(Unknown Source:2)`; `android.app.SystemServiceRegistry$140.createService(SystemServiceRegistry.java:1897)`; `android.app.SystemServiceRegistry$CachedServiceFetcher.getService(SystemServiceRegistry.java:1971)`; `android.app.SystemServiceRegistry.getSystemService(SystemServiceRegistry.java:1645)`. Logcat: `W SystemServiceRegistry: No service published for: deviceidle`. |
| Valencia Transit Reloaded | `java.lang.UnsatisfiedLinkError: No implementation found for void com.google.android.gles_jni.EGLImpl._nativeClassInit() (tried Java_com_google_android_gles_1jni_EGLImpl__1nativeClassInit and Java_com_google_android_gles_1jni_EGLImpl__1nativeClassInit__) - is the library loaded, e.g. System.loadLibrary?`. Frames: `com.google.android.gles_jni.EGLImpl._nativeClassInit(Native Method)`; `com.google.android.gles_jni.EGLImpl.<clinit>(EGLImpl.java:168)`; `javax.microedition.khronos.egl.EGLContext.<clinit>(EGLContext.java:23)`; `pf2$a.d(r8-map-id-3b8b79734a75010f6bf788d413a66f61c02d54c3ba6b60f17b4074c36417efca:4)`; `pf2$b.a(r8-map-id-3b8b79734a75010f6bf788d413a66f61c02d54c3ba6b60f17b4074c36417efca:207)`. |
| RiPlay | `GUEST_EXIT_AFTER_RESUME`, exit status 1, `GUEST_EXITED: the guest ended before its first live frame`. Logcat: `E AudioEffect: set(): AudioFlinger could not create effect ... status: -38`, `E AudioEffect-JAVA: Error code -3 when initializing AudioEffect`, and `I : System.exit called, status: 1`. Stderr: `process 0: it.fast4x.riplay needs a process for it.fast4x.riplay/it.fast4x.riplay.extensions.crashreporter.CrashReporterActivity (startActivity)`. Unsupported calls: `IAudioFlingerService code 41 (createEffect)`, `IAudioFlingerService code 21` five times, and `IActivityManager code 19 registerReceiverWithFeature` with parcel underflow. The exact exit trigger is not logged. |
| ChordReader 2 | Attempt 1: `OBSERVATION_UNSETTLED`, reason `deadline`, peak 2048 MiB, guest exit 0. Attempt 2: `GUEST_EXITED: the guest ended while binding the tree (status signal: 15 (SIGTERM))`, peak 2048 MiB, `oom_kills=0`, `activity_resumed=true`. Unsupported calls: `IBatteryStats code 7 noteResetVideo`, `IAudioService code 3 playerEvent`. The exact allocation source is not known. |

### Degraded apps with no crash stack (7 apps)

| App | Exact cause | Evidence |
|---|---|---|
| Oracle of Mary | `the last observation is not settled (queue)` | Both attempts degraded. Screenshot shows drawn UI. Guest exit 0. No crash. |
| Rhythm | `the last observation is not settled (newer-store)` | Both attempts degraded. Screenshot shows drawn UI. Guest exit 0. Logged 16 unsupported calls: `IMediaRouterService code 12 getSystemRoutes`, `IAudioService code 3 playerEvent`, `IAudioService code 140 getDevicesForAttributesUnprotected`, and `IAppWidgetService code 24 notifyProviderInheritance`. |
| pitcher | `the last observation is not settled (queue)` | Both attempts degraded. Screenshot shows drawn UI. Guest exit 0. No crash. |
| MoLe | `text 'Commodity input visible ' rect [42,2206][1038,2332] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px)` | Both attempts degraded. Screenshot shows full UI. |
| MidnightBeam | `WebView rect [0,128][1080,2337] is uniform (256 colours, 2.16% non-dominant, 48238 ink px, 10007 edge px)` | Both attempts degraded. Screenshot shows a WebView error JSON page, not normal app content. |
| DoliDroid | `WebView rect [0,254][1080,2211] is uniform (16 colours, 15.78% non-dominant, 247087 ink px, 0 edge px)` | Both attempts degraded. Screenshot shows full UI. |
| GuessThatPokemon | `text 'Socials' rect [687,669][788,711] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px)` | Both attempts degraded. Screenshot shows UI and dropdown. The run also recorded native text in covered windows: `Guess That Pokemon`, `Start Game`, `Multi Option Game`, `Your Collection`, `Language`. |

## Emulator failures (18 apps)

### ACOS works, emulator does not work (10 apps)

| App | Framework | Emulator result | Evidence |
|---|---|---|---|
| Tryst | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `screencap failed: FLAG_SECURE window blocks screenshots`. Tree had 21 nodes and 2 taps OK. |
| PaperCript | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `FLAG_SECURE`. Tree had 47 nodes and 2 taps OK. |
| Encly: Encrypted Offline Notes | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `FLAG_SECURE`. Tree had 36 nodes and 2 taps OK. |
| Clean Your TV | Jetpack Compose | `degraded/SCREENSHOT_FAILED` | `FLAG_SECURE`. Tree had 20 nodes and 2 taps OK. |
| TrovePass | WebView | `degraded/SCREENSHOT_FAILED` | `FLAG_SECURE`. Tree had 35 nodes and 2 taps OK. |
| Patch Pilot | Jetpack Compose | `degraded/BLANK_WEBVIEW` | `text 'C' rect [948,1597][971,1641] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px)`. |
| Kords | Jetpack Compose | `degraded/BLANK_WEBVIEW` | `text 'Chords' rect [108,2186][237,2231] is uniform (1 colours, 0.00% non-dominant, 0 ink px, 0 edge px)`. |
| Sudoku (Privacy Friendly) | WebView | `degraded/TREE_FAILED` | `ERROR: could not get idle state.` Two taps were sent: `SKIP`, `NEW GAME`. |
| Bulgarian for AnySoftKeyboard | Views | `launched` | No tappable targets. |
| Offenbach App | Flutter | `launched` | No tappable targets. |

### Neither works (8 apps)

| App | Framework | Emulator result | ACOS result and cause |
|---|---|---|---|
| AELF - Bible and day's reading | Jetpack Compose | `degraded/APP_EXITED` | `crash/APP_CRASHED`: `java.lang.IllegalArgumentException: bad request for android.hardware.display.IDisplayManager::createVirtualDisplay: ... no parcelable codec for android.hardware.display.VirtualDisplayConfig`. |
| Ghost — Onion Search | WebView | `degraded/SCREENSHOT_FAILED` (`FLAG_SECURE`) | `crash/APP_CRASHED`: `WebSettings.setGeolocationEnabled(true)` unsupported. |
| Neo Backup | Jetpack Compose | `degraded/APP_EXITED` | `crash/GUEST_EXITED`, exit status 0. Logcat shows repeated failed root checks with `su: inaccessible or not found` and `checkroot failed with code 1`, then `System.exit called, status: 0`. Exact exit trigger is not known. |
| Track & Graph | Jetpack Compose | `launched` (no tappable targets) | `crash/APP_CRASHED`: `IUiModeManager code 10 setApplicationNightMode` unsupported. |
| Kreate | Jetpack Compose | `launched` (no tappable targets) | `crash/APP_CRASHED`: `IActivityManager registerReceiverWithFeature` arg 5 `IntentFilter` parcel underflow: `need 14418116 byte(s) at 456, have 68`. |
| Kwik DEM (eur.rus) | Views | `launched` (no tappable targets) | `launched`: no tappable targets. |
| Classical Music Tagger | WebView | `launched` (no tappable targets) | `crash/APP_CRASHED`: `java.lang.NullPointerException` at `android.content.ContentResolver.getPersistedUriPermissions`; `IUriGrantsManager.getUriPermissions` receiver is null. |
| Stack Tower 3D | WebView | `launched` (no tappable targets) | `crash/APP_CRASHED`: `java.lang.UnsatisfiedLinkError: No implementation found for void com.google.android.gles_jni.EGLImpl._nativeClassInit()`, same missing EGL native method as Valencia Transit Reloaded. |

## Retries

- ACOS: Home Assistant 2026.11.1-minimal failed attempt 1 and passed attempt 2 (`works`). No other app changed result on retry.
- Emulator: no app changed result on retry.
- ACOS first-attempt works by batch: 17, 16, 17, 14. Final works by batch: 17, 17, 17, 14.
- Emulator works by batch: 20, 21, 22, 19.

## Runner limits and sensitivity

- The strict score uses only emulator `works`. Six apps set `FLAG_SECURE`, so Android 14 `screencap` fails and the emulator runner returns `degraded/SCREENSHOT_FAILED`: Tryst, PaperCript, Encly, Clean Your TV, TrovePass, and Ghost. Five of these have ACOS `works`; Ghost has ACOS `crash`.
- If all six `FLAG_SECURE` emulator runs were counted as emulator working, the sensitivity score would be 60 / 88 = 68.2 %. The strict score stays 55 / 82 = 67.1 %.
- Seven ACOS failures have drawn UI in my inspected screenshots but failed a strict runner rule: MoLe, DoliDroid, GuessThatPokemon, Oracle of Mary, Rhythm, pitcher, and MidnightBeam. MidnightBeam shows a WebView error JSON page, not normal content. If all seven were also credited as ACOS working, the sensitivity score would be 62 / 88 = 70.5 % with `FLAG_SECURE` credit, or 62 / 82 = 75.6 % without it. These are sensitivity bounds, not passes.
- Two emulator failures are `BLANK_WEBVIEW` paint checks: Patch Pilot and Kords. The strict rules count them as failures.
- The emulator is not isolated. System apps (permission controller, Chrome, GMS, DocumentsUI, MediaProvider, Contacts, Settings) can handle taps or show dialogs. ACOS has its own minimal system apps and no GMS or Chrome app.
- WebView verification differs. ACOS exposes virtual page nodes and a page-text ink check. `uiautomator` does not expose virtual page nodes, so the emulator side checks Chromium error text and WebView pixels only. This rule cannot be equal.
- Screen size, density, animation settings, runtime permission dialogs, and network paths differ between ACOS and the emulator. Both sides used the same tap selection helper, but the observed trees can diverge.
- The AVD image is `google_apis`, not `default`, because only the API 34 `google_apis` x86_64 image was installed. No image was downloaded.
- Not run: physical device, alternate API levels or resolutions, network-disabled runs, isolated per-app emulator sessions, a second full 100-app final pass, or any ACOS fix.

## All 100 apps

| # | App | Framework | Emulator | ACOS v0.11.1 | Class |
|---:|---|---|---|---|---|
| 1 | Memo Game (Privacy Friendly) 1.1.3-google | WebView | works | works | both |
| 2 | Matrix Rain Live Wallpaper 1.0.3 | Views | works | degraded APP_CRASHED | emulator only |
| 3 | MoLe 0.21.9 | WebView | works | degraded BLANK_WEBVIEW | emulator only |
| 4 | Lector 0.6.6 | Jetpack Compose | works | works | both |
| 5 | Binary Puzzle 1.0.2 | Flutter | works | works | both |
| 6 | Bluetooth QR & Barcode to PC 2.3.3 | Jetpack Compose | works | works | both |
| 7 | SeniorPath: System Design 1.0.11 | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 8 | Relagent 0.1.34 | Flutter | works | works | both |
| 9 | ForgeHeat 1.0.2 | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 10 | Track & Graph 10.5.1 | Jetpack Compose | launched | crash APP_CRASHED | neither |
| 11 | Oracle of Mary 1.3.4 | Jetpack Compose | works | degraded OBSERVATION_UNSETTLED | emulator only |
| 12 | ChordReader 2 2.4.2 | WebView | works | degraded GUEST_EXITED | emulator only |
| 13 | FilmFacts 3.0 | Jetpack Compose | works | works | both |
| 14 | Bulgarian for AnySoftKeyboard 5.1.6158 | Views | launched | works | ACOS only |
| 15 | Patch Pilot 2.1 | Jetpack Compose | degraded BLANK_WEBVIEW | works | ACOS only |
| 16 | Tryst 0.7.9 | Jetpack Compose | degraded SCREENSHOT_FAILED | works | ACOS only |
| 17 | keepIT 1.9.1 | Jetpack Compose | works | works | both |
| 18 | 是语输入法 0.17.2 | Views | works | works | both |
| 19 | Offenbach App 1.1.5 | Flutter | launched | works | ACOS only |
| 20 | Classic PC Theme 5.1.6158 | Views | works | works | both |
| 21 | Alligator Bytes 0.32 | WebView | works | works | both |
| 22 | DBase Downloader 1.0.15 | Flutter | works | works | both |
| 23 | CO3 V0.1.0-RC1 | React Native | works | works | both |
| 24 | MidnightBeam 1.14.1 | WebView | works | degraded BLANK_WEBVIEW | emulator only |
| 25 | Middor 0.2.2 | Jetpack Compose | works | works | both |
| 26 | Bubble Night 0.14.3 | Jetpack Compose | works | works | both |
| 27 | PaperCript 1.5.1 | Jetpack Compose | degraded SCREENSHOT_FAILED | works | ACOS only |
| 28 | Enclavd 2.5.2 | Flutter | works | works | both |
| 29 | Nudge 1.17 | Jetpack Compose | works | works | both |
| 30 | NicotinD 0.8.147 | WebView | works | crash APP_CRASHED | emulator only |
| 31 | Who Goes First? 1.2.1 | Flutter | works | works | both |
| 32 | Kreate 2.3.0-fdroid | Jetpack Compose | launched | crash APP_CRASHED | neither |
| 33 | Kwik DEM (eur.rus) 1.11 | Views | launched | launched | neither |
| 34 | Motion-UI 1.0.1 | WebView | works | works | both |
| 35 | Home Assistant 2026.11.1-minimal | Jetpack Compose | works | works | both |
| 36 | Sudoku (Privacy Friendly) 3.2.6 | WebView | degraded TREE_FAILED | works | ACOS only |
| 37 | USB Debug Guard 0.1.6 | Jetpack Compose | works | works | both |
| 38 | bicyweather 1.0.20 | WebView | works | works | both |
| 39 | LinkDroid for Linkwarden 2.3.0 | WebView | works | crash APP_CRASHED | emulator only |
| 40 | NexNode for Linode Cloud 4.0.0 | Jetpack Compose | works | works | both |
| 41 | RiPlay 0.8.10 | Jetpack Compose | works | crash GUEST_EXITED | emulator only |
| 42 | MinLauncher 0.1.2 | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 43 | Hadith Searcher 3.0.8 | Flutter | works | works | both |
| 44 | Rhythm 5.7.521.1434-fdroid | Jetpack Compose | works | degraded OBSERVATION_UNSETTLED | emulator only |
| 45 | DanXi 1.5.3 | Flutter | works | crash NO_FRESH_FRAME | emulator only |
| 46 | Mergejo 0.2.4 | Jetpack Compose | works | works | both |
| 47 | Paperless Go 1.1.7 | Flutter | works | works | both |
| 48 | OnionDrop 1.0.2 | Views | works | works | both |
| 49 | Display Toggle 0.1.0 | Jetpack Compose | works | works | both |
| 50 | Nonogram 1.0.10 | Flutter | works | works | both |
| 51 | subtracks 3.2.2 | Jetpack Compose | works | works | both |
| 52 | Waistline 3.11.1 | WebView | works | crash APP_CRASHED | emulator only |
| 53 | TaffyQSL 2026-SpringBlossom-b | Jetpack Compose | works | works | both |
| 54 | MultiVNC 2.3.4 | WebView | works | works | both |
| 55 | DigiAgriApp 0.7.0 | Flutter | works | works | both |
| 56 | Custom RR: ROMs & Recovery 1.6.0 | Flutter | works | works | both |
| 57 | Finance Manager (PFA) 2.3.2 | WebView | works | works | both |
| 58 | RapidSplit 4.2.3 | WebView | works | crash APP_CRASHED | emulator only |
| 59 | Valencia Transit Reloaded 0.1.1 | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 60 | Pocket2FA 0.11.0 | Flutter | works | works | both |
| 61 | ciphernotes 3.7 | WebView | works | crash APP_CRASHED | emulator only |
| 62 | Classical Music Tagger 1.11 | WebView | launched | crash APP_CRASHED | neither |
| 63 | Tuner 10.1.0 | Jetpack Compose | works | works | both |
| 64 | Bosun 0.9.0 | WebView | works | crash APP_CRASHED | emulator only |
| 65 | Assistral 3.2.8 | WebView | works | crash APP_CRASHED | emulator only |
| 66 | NotePad 1.7.3 | Views | works | works | both |
| 67 | TTS Util 4.1.1 | Views | works | works | both |
| 68 | FediPhoto-Lineage 8.0 | WebView | works | works | both |
| 69 | QRAlarm 2.11.9 | Jetpack Compose | works | works | both |
| 70 | Kingdomino Score 5.0.2 | Flutter | works | works | both |
| 71 | Siteswap Generator 1.7.0 | WebView | works | works | both |
| 72 | Encly: Encrypted Offline Notes 3.1.0 | Jetpack Compose | degraded SCREENSHOT_FAILED | works | ACOS only |
| 73 | Clean Your TV 0.4.8 | Jetpack Compose | degraded SCREENSHOT_FAILED | works | ACOS only |
| 74 | LibreTrack 1.7.0 | Flutter | works | works | both |
| 75 | Open Secret Santa 0.2.4 | WebView | works | crash APP_CRASHED | emulator only |
| 76 | Handy Reading 1.1.6 | WebView | works | works | both |
| 77 | DoliDroid 3.0.71 | WebView | works | degraded BLANK_WEBVIEW | emulator only |
| 78 | Noteshop 0.1.178 | Jetpack Compose | works | works | both |
| 79 | pitcher 2.6.6 | Jetpack Compose | works | degraded OBSERVATION_UNSETTLED | emulator only |
| 80 | Yet Another LuCI App 2.11.6 | Flutter | works | works | both |
| 81 | GuessThatPokemon 3.0 | Jetpack Compose | works | degraded BLANK_WEBVIEW | emulator only |
| 82 | MakeACopy 4.11.1 | Jetpack Compose | works | works | both |
| 83 | Stack Tower 3D 1.0.0 | WebView | launched | crash APP_CRASHED | neither |
| 84 | Key Mapper 4.7.3-foss | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 85 | ruNNNpe bridge 0.1.6 | WebView | works | works | both |
| 86 | Money Swield 1.0.2 | Flutter | works | works | both |
| 87 | TrovePass 1.0.0 | WebView | degraded SCREENSHOT_FAILED | works | ACOS only |
| 88 | AELF - Bible and day's reading 2.11.3 | Jetpack Compose | degraded APP_EXITED | crash APP_CRASHED | neither |
| 89 | Ghost — Onion Search 4.3.3 | WebView | degraded SCREENSHOT_FAILED | crash APP_CRASHED | neither |
| 90 | Neo Backup 8.4.0 | Jetpack Compose | degraded APP_EXITED | crash GUEST_EXITED | neither |
| 91 | Mars Live Wallpaper 1.2.2 | Flutter | works | works | both |
| 92 | Six Shooter 1.2 | WebView | works | crash APP_CRASHED | emulator only |
| 93 | Peace Break 1.0.0 | Flutter | works | works | both |
| 94 | Ruam Mij 1.3.0 | Jetpack Compose | works | crash APP_CRASHED | emulator only |
| 95 | Foggy Maps 1.7.3 | Jetpack Compose | works | works | both |
| 96 | Graded - Grade tracker 2.8.0 | Flutter | works | works | both |
| 97 | MainTask 4.7.4 | Jetpack Compose | works | works | both |
| 98 | ICS Theme for AnySoftKeyboard 5.1.6158 | Views | works | works | both |
| 99 | Kords 1.5.0 | Jetpack Compose | degraded BLANK_WEBVIEW | works | ACOS only |
| 100 | HRLY 1.81 | Views | works | crash APP_CRASHED | emulator only |

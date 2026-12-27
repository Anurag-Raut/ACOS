# V012 CTS trial: which Android 14 CTS modules run on ACOS

## Summary

CTS 14 R14 (x86_64, `android-cts-14_r14-linux_x86-x86.zip`) test APKs ran through the existing `acos test` instrumentation seam. Emulator baseline is the stock API 34 `google_apis` x86_64 image with the same runner arguments and the 570 s test limit, except the partial widget baseline stopped at 150 s.

| Module | Tests | Pass | Fail | Skip | Not run | Emulator pass | Share of emulator pass |
|---|---:|---:|---:|---:|---:|---:|---:|
| `CtsUtilTestCases` | 353 | 315 | 38 | 0 | 0 | 353 | 315 / 353 (89.2 %) |
| `CtsTextTestCases` | 740 | 730 | 3 | 4 | 3 | 735 | 729 / 735 (99.2 %) |
| `CtsViewTestCases` | 973 | 51 | 12 | 0 | 910 | 322 | 51 / 322 (15.8 %) |
| `CtsPreferenceTestCases` | 143 | 37 | 26 | 0 | 80 | 143 | 37 / 143 (25.9 %) |
| `CtsDatabaseTestCases` | 145 | 15 | 0 | 0 | 130 | 145 | 15 / 145 (10.3 %) |
| `CtsWidgetTestCases` | 3195 | 48 | 10 | 0 | 3137 | 102 | 48 / 102 (47.1 %) |
| `CtsAppTestCases` | 639 | 49 | 102 | 8 | 480 | 72 | 12 / 72 (16.7 %) |
| `CtsContentTestCases` | 785 | 0 | 1 | 0 | 784 | 203 | 0 / 203 (0.0 %) |
| `CtsWebkitTestCases` | 291 | 0 | 1 | 0 | 290 | 283 | 0 / 283 (0.0 %) |
| `CtsGraphicsTestCases` | 3266 | 865 | 2 | 16 | 2383 | 3250 | 865 / 3250 (26.6 %) |
| `CtsOsTestCases` | 888 | 0 | 0 | 0 | 888 | 840 | 0 / 840 (0.0 %) |

`Tests` is the module test count discovered on the API 34 emulator where it ran, otherwise the count announced by the runner. `Skip` is ignored or assumption-failed. `Not run` includes tests that never reported a result, missing tests, and tests the ACOS runner did not discover. `Share` is the intersection of ACOS-passed and emulator-passed tests over emulator-passed tests. For partial emulator baselines (`view`, `widget`, `app`, and `content`), the emulator pass column and the share count only tests that reported a pass; these rows are not full baselines.

Module outcomes on ACOS: `CtsUtilTestCases` and `CtsTextTestCases` ran every test and then crashed in the runner teardown (`APP_CRASHED`, UiAutomation disconnect). `CtsViewTestCases` crashed after 63 reported tests (`IInputManager.setPointerIconType`) out of 973 module tests. `CtsPreferenceTestCases`, `CtsWidgetTestCases`, and `CtsAppTestCases` hit the 570 s limit. `CtsDatabaseTestCases` finished with 15 results (`ASSERTION_FAILED: expected 21 tests, received 15`; `android.test.AndroidTestCase` is missing). `CtsWebkitTestCases` and `CtsContentTestCases` crashed on their first test. `CtsGraphicsTestCases` crashed in native Vulkan code after 883 completed results (884 reported, including 1 `no_result`) of 3266 module tests. `CtsOsTestCases` aborted during native library load before any test.

Emulator baseline notes: these runs completed: `CtsUtilTestCases` (353/353 pass, 4.55 s), `CtsTextTestCases` (735 pass, 1 fail, 4 assumptions, 18.49 s), `CtsPreferenceTestCases` (143/143 pass, 320.93 s), `CtsDatabaseTestCases` (145/145 pass, 2.34 s), `CtsWebkitTestCases` (283 pass, 2 fail, 6 ignored, 416.54 s), `CtsGraphicsTestCases` (3250 pass, 3 fail, 11 assumptions, 2 ignored, 3266 tests, 210.49 s), and `CtsOsTestCases` (840 pass, 16 fail, 29 assumptions, 3 ignored, 888 tests, 365.02 s). `LoginFilterTest#testFilter` failed on the emulator but passed on ACOS. These emulator baselines are partial, not full measurements: `CtsViewTestCases` crashed in `TextureViewCameraTest#testTextureViewActivity` (`Fail to connect to camera service`) after 323 of 973 announced tests (322 pass, 1 fail, 190.72 s); `CtsAppTestCases` hit the 570 s limit after 86 of 639 announced tests (72 pass, 7 fail, 6 ignored, 1 still running, 600.02 s), and the emulator system server restarted after that run; `CtsContentTestCases` hit the 570 s limit after 206 of 785 announced tests (203 pass, 2 fail, 1 still running, 600.06 s); and `CtsWidgetTestCases` stopped at 150 s after 103 of 3195 announced tests (102 pass, 1 still running), because the emulator was needed for another check. A failed install or a test with no result is never a pass.

## Gaps by root cause

The gaps are ordered by likely impact on normal apps and on the number of CTS tests blocked.

### 1. Optional `<uses-library>` JARs are not on the test class path

Every test APK declares optional shared libraries: `android.test.base`, `android.test.mock`, `android.test.runner`, and in `CtsAppTestCases` and `CtsWebkitTestCases` also `org.apache.http.legacy`. The JAR files exist in the ART sysroot at `/system/framework/` (`android.test.base.jar`, `android.test.mock.jar`, `android.test.runner.jar`, `org.apache.http.legacy.jar`).

The manifest model has no `<uses-library>` field (`Manifest` in `crates/acos-apk/src/manifest.rs:336`), `AppInfo::from_manifest` sets `shared_library_files` to an empty vector (`crates/acos-services/src/pms.rs:336`), and `LaunchMain.buildAppInfo()` never sets `ApplicationInfo.sharedLibraryFiles` (`crates/acos-art/guest/java/dev/acos/art/LaunchMain.java:8905`). `LoadedApk` therefore does not add those JARs to the class loader.

Effect on ACOS:

- Class loading fails with `NoClassDefFoundError: Failed resolution of: Landroid/test/AndroidTestCase;` and `Could not load class` in the runner scan. Missing classes per module: text 1 (3 emulator tests), view 2, preference 16 (74 of 143 emulator tests), database 19 (124 of 145 emulator tests), app 41, content 30, os 17 (154 of 888 emulator tests).
- `CtsWebkitTestCases` crashes on its first test, `CookieManagerTest#testSameSiteNoneRequiresSecure`, with `NoClassDefFoundError: Failed resolution of: Lorg/apache/http/impl/DefaultHttpServerConnection;` from `CtsTestServer.createHttpServerConnection`.
- `CtsOsTestCases` loads `libctsos_jni.so`; the JNI `JNI_OnLoad` calls `RegisterNatives` for a test class whose parent (`android.test.*`) cannot load. ART aborts with `JNI DETECTED ERROR IN APPLICATION: java_class == null in call to RegisterNatives from Runtime.nativeLoad`, and the module reports 0 tests instead of 888.
- `CtsDatabaseTestCases` announces 21 tests and reports 15. 124 of the 145 emulator tests are in classes that fail to load. Total not run is 130 (124 missing-class tests and 6 announced tests with no result).

Real-app impact: apps that declare `<uses-library android:name="org.apache.http.legacy">` or other optional shared libraries fail at class load in the same way. Fixing this needs manifest parsing, `ApplicationInfo.sharedLibraryFiles` population, and class-loader support for these JAR paths.

### 2. Instrumentation `UiAutomation` connection is refused

`IUiAutomationConnection` is served by `RefusedUiAutomation` (`crates/acos-services/src/instrumentation.rs:696-731`, registered at `crates/acos-binder-peer/src/peer.rs:571`). `raw_transact` answers `takeScreenshot`/`takeSurfaceControlScreenshot` (codes 7 and 8) with a `false` boolean, and refuses every other transaction, including `connect` (code 1), with `EX_UNSUPPORTED_OPERATION` and the text at `crates/acos-services/src/instrumentation.rs:32`: `UNSUPPORTED_ANDROID_API: ACOS has no UiAutomation connection for instrumented tests. Missing: accessibility tree and events, screenshots, shell commands, input injection, rotation, permission changes.`

Effect on ACOS: 135 failed tests report this refusal: util 8 (`InstallUtilTest`), text 2 (`ClipboardManagerTest`), view 1 (`DisplayRefreshRateTest`), preference 26, widget 4 (`AbsListViewTest`), app 92 (`ActivityManagerTest`, `ActivityManagerProcessStateTest`, `AlertDialog_BuilderTest`), and graphics 2 (`AnimatorLeakTest`). In util and text, tests also fail with `IllegalStateException: UiAutomation not connected` or `IllegalStateException: Cannot call disconnect() while connecting` in `UiAutomation.disconnect` from `Instrumentation.finish`. That teardown exception ends the process with `APP_CRASHED` after all tests report.

Real-app impact: normal UI apps rarely call `UiAutomation`, but instrumentation tests, accessibility tools, and automation clients cannot use the connection. The missing Binder interface is `android.app.IUiAutomationConnection` (`connect`, `disconnect`, `takeScreenshot`, `executeShellCommand`, `injectInputEvent`, accessibility event/tree access, rotation and permission methods).

### 3. `IActivityClientController.dismissKeyguard` (code 59) is unsupported

`android.app.IActivityClientController` code 59 `dismissKeyguard` (`crates/acos-aidl/src/generated/tables.rs:1186`) has no handler in `AtmsService::call_locked` (`crates/acos-services/src/atms.rs:8495-8550`). The default arm falls through to `ams::dispatch_with_caller` and returns `UnsupportedAndroidApi`.

`KeyguardManager.requestDismissKeyguard` calls this method from `StubActivity.onCreate` during `ActivityThread.performLaunchActivity`. The uncaught `UnsupportedOperationException: unsupported Android API: android.app.IActivityClientController code 59 (dismissKeyguard)` stops the process and ends `CtsContentTestCases` on its first test (`AccountAccessSameCertTest#testAccountAccess_sameCertAsAuthenticatorCanSeeAccount`): 0 pass, 1 fail, 116 not run.

Real-app impact: any activity that calls `KeyguardManager.requestDismissKeyguard` during launch crashes. A no-op or unlocked-device result should be enough for ACOS.

### 4. `IInputManager.setPointerIconType` (code 41) is unsupported

`android.hardware.input.IInputManager` code 41 `setPointerIconType` (`crates/acos-aidl/src/generated/tables.rs:17704`) reaches the default arm of `InputService::call` (`crates/acos-services/src/misc.rs:2064-2069`) and returns `UnsupportedAndroidApi`.

`ViewRootImpl.updatePointerIcon` calls it during `HoverTest#testHoverMove`. The uncaught `UnsupportedOperationException: unsupported Android API: android.hardware.input.IInputManager code 41 (setPointerIconType)` crashes `CtsViewTestCases` after 63 reported tests: 51 pass, 12 fail, 910 of 973 emulator-discovered tests not run.

Real-app impact: hover, mouse, and stylus pointer updates can crash an app. A no-op implementation should stop the crash.

### 5. Three modules hit the 570 s limit after an activity reaches `RESUMED`

These modules stop making progress while one test is running. The logs show the test activity reach `RESUMED`, then no further lifecycle or Binder error line:

- `CtsPreferenceTestCases`: 37 pass, 26 fail, 64 of 143 emulator tests reported, 1 `no_result`; hang at `PreferenceParentGroupTest#parentViaCodeTest` after `PreferencesFromXmlNested` resumes.
- `CtsWidgetTestCases`: 48 pass, 10 fail, 59/3195 reported, 1 `no_result`; hang at `AbsSeekBarTest#testAccessKeyProgressIncrement` after `AbsSeekBarCtsActivity` resumes.
- `CtsAppTestCases`: 49 pass, 102 fail, 8 ignored, 160/387 reported, 1 `no_result`; hang at `AppTaskTests#testSetExcludeFromRecents` after `MockActivity` resumes. `AppTaskTests#testMoveToFront` failed earlier with `AssertionError: Timed out waiting for: First activity is top resumed`.

ACOS records no stack trace or unsupported Binder call for these hangs. The root cause is not isolated. It likely needs a framework callback or UI idle state that ACOS does not deliver after resume.

### 6. `CtsGraphicsTestCases` crashes in the pastel Vulkan driver

`BitmapColorSpaceTest#test16bitHardware` causes a native SIGSEGV (signal 11, `SEGV_ACCERR`, code 2) in `/vendor/lib64/vulkan.pastel.so`. The crash report shows `vk::Image::copy`, `vk::CommandBuffer::submit`, and `vk::Queue::submitQueue` calling into libc. The process dies after 883 completed results (884 reported, including 1 `no_result`) out of 3266 emulator tests: 865 pass, 2 fail, 16 assumption failures, 2383 not run. The Binder layer is not involved; the fault is in the graphics driver path for 16-bit hardware bitmap copy.

### 7. `android.util.jar.StrictJarFile` JNI is missing

23 `StrictJarFileTest` cases fail in `CtsUtilTestCases`: 22 raise `UnsatisfiedLinkError: No implementation found for long android.util.jar.StrictJarFile.nativeOpenJarFile(java.lang.String, int)`, and 1 raises the same error where `IOException` was expected. ACOS's framework native library does not register `android.util.jar.StrictJarFile.nativeOpenJarFile`. The class and method are in `android.util.jar.StrictJarFile` (`nativeOpenJarFile`, `nativeClose`). Normal apps rarely use `StrictJarFile`; APK and JAR verification code paths do.

### 8. `android.util.EventLog` native calls fail with `ENOENT`

6 `EventLogTest` cases fail in `CtsUtilTestCases` with `java.io.IOException: No such file or directory` from `android.util.EventLog.readEvents`/`writeEvent` (JNI). `register_android_util_EventLog` is registered in `LaunchMain.java:8585`, but the native event-log read path cannot open its file. Real-app impact is low; framework event tags are affected.

### 9. Remaining view, widget, app, and text behavior gaps

- View: `FocusFinderTest` fails 5 tests (wrong focus result or `ViewRootImpl$CalledFromWrongThreadException`), `ContentPaneFocusTest` fails 2 `AssertionError` tests, and `FrameMetricsListenerTest` fails 3 tests with `unexpected timeout`. These use `android.view.FocusFinder`, `ViewRootImpl`, and `FrameMetrics`.
- Widget: `AbsListViewTest` has 6 non-UiAutomation failures: 4 `NullPointerException` on missing child views (`TextView.getRight`, `TextView.getText`, `View.getParent`, `View.getContext`) and 2 assertions (`expected:<0> but was:<-1>` and `AssertionError`).
- App: `AlertDialog_BuilderTest` has 6 `unexpected timeout` failures and 1 `Wanted but not invoked` failure; `AlertDialog_BuilderCursorTest` has 2 `SQLiteCursor.getString` null-pointer failures and 1 timeout. `AppTaskTests#testMoveToFront` times out waiting for the first activity to be top resumed.
- Text: `EllipsisHyphenationTest#simpleString` expects span `[2, 0]` but gets `[0, 0]`. `MyanmarTest` has 4 assumption failures on ACOS, the same 4 as on the emulator.
- Util: `DisplayMetricsTest#testDisplayMetricsOp` fails `AssertionError` in `DisplayMetrics`.

## Groups left out

These groups need hardware, privileged access, or host orchestration that an app Session cannot provide:

- Kernel, boot, OTA/update, verified boot, SELinux, encryption, and filesystem tests: need kernel interfaces, partitions, SELinux policy, and privileged operations.
- Telephony, radio, SIM, SMS, IMS, and carrier tests: need a modem and telephony stack.
- Camera hardware, sensor hardware, and audio hardware tests: need real HAL devices and physical inputs; fixture inputs do not measure hardware behavior.
- Media codec quality, DRM, Widevine, and vendor media pipeline tests: need vendor codecs and DRM services.
- Bluetooth, NFC, Wi-Fi, and radio scan tests: need radio hardware, firmware, and privileged connectivity services.
- Multi-device, multi-user, automotive, TV, Wear, and cross-device tests: need multiple devices or device profiles; ACOS runs one virtual Session.
- Host-side tests, Tradefed orchestration, VTS/HAL, GSI, and CTS-on-GSI tests: need host tools, vendor images, or a device farm role outside a Session.
- Other app-level CTS modules (animation, notification, location, security, media playback, and similar) were not selected for this 11-module trial. They can use the same runner.

## Repeat the run

The test APKs stay in `.cache/cts/apks/android-cts/testcases/` (about 420 MB). They were fetched with HTTP range requests from the official `android-cts-14_r14-linux_x86-x86.zip`; do not commit them. Each module directory contains `x86_64/<Module>.apk` plus its helper APKs and `.config`.

Build and set up ACOS:

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
cargo build -p acos-cli -p acos-art
export ACOS_ART_SYSROOT=<local-art-sysroot>
export ACOS_RUNTIME_DIR="$PWD/.cache/r12a"
```

Run one module on ACOS (the command writes raw output only under `.cache/cts/`):

```bash
python3 -I tools/compat/run-cts-module.py --mode acos \
  --module util \
  --apk .cache/cts/apks/android-cts/testcases/CtsUtilTestCases/x86_64/CtsUtilTestCases.apk \
  --package android.util.cts \
  --runner android.util.cts/androidx.test.runner.AndroidJUnitRunner \
  --timeout 570 \
  --artifacts .cache/cts/runs/util
```

Module arguments used for the 11-module trial (each module runs with `--timeout 570`; use `--app` on ACOS for the app stub):

| Module | APK under `testcases/` | Package | Extra APKs |
|---|---|---|---|
| `CtsUtilTestCases` | `CtsUtilTestCases/x86_64/CtsUtilTestCases.apk` | `android.util.cts` | none |
| `CtsTextTestCases` | `CtsTextTestCases/x86_64/CtsTextTestCases.apk` | `android.text.cts` | none |
| `CtsViewTestCases` | `CtsViewTestCases/x86_64/CtsViewTestCases.apk` | `android.view.cts` | none |
| `CtsPreferenceTestCases` | `CtsPreferenceTestCases/x86_64/CtsPreferenceTestCases.apk` | `android.preference.cts` | none |
| `CtsDatabaseTestCases` | `CtsDatabaseTestCases/x86_64/CtsDatabaseTestCases.apk` | `android.database.cts` | `CtsDatabaseTestCases/CtsProviderApp.apk` |
| `CtsWidgetTestCases` | `CtsWidgetTestCases/x86_64/CtsWidgetTestCases.apk` | `android.widget.cts` | `CtsWidgetTestCases/CtsWidgetApp.apk`, `TestIme.apk`, `CtsMockInputMethod.apk` |
| `CtsAppTestCases` | `CtsAppTestCases/x86_64/CtsAppTestCases.apk` | `android.app.cts` | `--app CtsAppTestCases/CtsAppTestStubs.apk`; extras: `CtsAppTestStubsApp1.apk`, `CtsAppTestStubsApp2.apk`, `CtsAppTestStubsApp3.apk`, `CtsAppTestStubsApi30.apk`, `CtsActivityManagerApi29.apk`, `CtsSimpleApp.apk`, `CtsCantSaveState1.apk`, `CtsCantSaveState2.apk`, `CtsBadProviderStubs.apk`, `StorageDelegator.apk` |
| `CtsContentTestCases` | `CtsContentTestCases/x86_64/CtsContentTestCases.apk` | `android.content.cts` | none |
| `CtsWebkitTestCases` | `CtsWebkitTestCases/x86_64/CtsWebkitTestCases.apk` | `android.webkit.cts` | none |
| `CtsGraphicsTestCases` | `CtsGraphicsTestCases/x86_64/CtsGraphicsTestCases.apk` | `android.graphics.cts` | none |
| `CtsOsTestCases` | `CtsOsTestCases/x86_64/CtsOsTestCases.apk` | `android.os.cts` | none |

All modules use the runner `<package>/androidx.test.runner.AndroidJUnitRunner`; pass it with `--runner` explicitly (the app module needs `--runner android.app.cts/androidx.test.runner.AndroidJUnitRunner`). The runner calls `tools/guard/guarded.sh` around `acos test`; use a memory limit of 4 GB, keep host RAM below 85%, and run at most two sessions at a time.

Emulator baseline: boot a dedicated API 34 `google_apis` x86_64 AVD outside `~/.android/avd` with its own `ANDROID_AVD_HOME`, `ANDROID_USER_HOME`, and adb server port. For example:

```bash
ANDROID_AVD_HOME="$PWD/.cache/cts-avd" ANDROID_USER_HOME="$PWD/.cache/cts-android-home" \
  emulator -avd acos-cts-34 -no-window -no-audio -no-boot-anim \
  -gpu swiftshader_indirect -no-snapshot -port 5700 -memory 3072 -cores 4
```

Run a module on that emulator with `--mode emulator --adb-port 5167 --serial emulator-5700` and the same module arguments. `run-cts-module.py` installs the APK and extras, runs `adb shell am instrument -w -r -e package <package> <runner>`, force-stops the package, and writes `raw.txt` and `result.json` under `.cache/cts/emulator/<module>/`. The `--timeout` applies to the instrumentation call plus 30 s for adb.

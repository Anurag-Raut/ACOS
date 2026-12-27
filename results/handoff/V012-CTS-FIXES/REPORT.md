# V012 CTS fixes

| Module | Tests | Pass before | Pass after | Emulator pass | Pass-after scope |
|---|---:|---:|---|---:|---|
| `CtsUtilTestCases` | 353 | 315 | 339 | 353 | Full module: 339 pass, 14 fail. Remaining: 8 `InstallUtilTest` UiAutomation refusals, 6 `EventLogTest`. |
| `CtsTextTestCases` | 740 | 730 | 733 | 735 | Full module: 733 pass, 3 fail, 4 assumption. Remaining: 2 `ClipboardManagerTest` UiAutomation, 1 `EllipsisHyphenationTest`. |
| `CtsViewTestCases` | 973 | 51 | 252 | 322 | Partial: 282 reported of 977 listed, crashed at `TextureViewCameraTest`; 252 pass, 30 fail. Full module not rerun. |
| `CtsPreferenceTestCases` | 143 | 37 | 117 | 143 | Full module: 117 pass, 26 fail (all UiAutomation refusals). |
| `CtsDatabaseTestCases` | 145 | 15 | 144 | 145 | Full module: 144 pass, 1 fail (`AbstractCursorTest#testSetNotificationsUris`, remote provider). |
| `CtsWidgetTestCases` | 3195 | 48 | Targeted only | 102 | Full module not rerun. `AbsListViewTest` 42/46 (4 UiAutomation); `AbsSeekBarTest#testAccessKeyProgressIncrement` 1/1. |
| `CtsAppTestCases` | 639 | 49 | Targeted only | 72 | Full module not rerun. `AlertDialog_BuilderTest` 29/32 (3 UiAutomation); `AppTaskTests#testSetExcludeFromRecents` 1/1. |
| `CtsContentTestCases` | 785 | 0 | Partial / targeted | 203 | Partial run: 184 pass, 123 fail, 1 no_result of 308 reported (before later observer/sync fixes). Targeted: `ContentQueryMapTest` 6/6, `BroadcastReceiverTest` 13/16, `ContentResolverSyncTestCase` 6/9. Full module not rerun. |
| `CtsWebkitTestCases` | 291 | 0 | Partial | 283 | Partial: 15 pass, 11 fail, 1 no_result of 27 reported; timed out. Full module not rerun. |
| `CtsGraphicsTestCases` | 3266 | 865 | Targeted only | 3250 | Full module not rerun. Targeted: `BitmapColorSpaceTest` 114/114 + `test16bitHardware` 1/1. |
| `CtsOsTestCases` | 888 | 0 | Not rerun | 840 | Not rerun in this task. |

The before and emulator columns are from the V012 CTS trial report in `results/handoff/V012-CTS/REPORT.md`. Numbers in a targeted or partial row are not module totals. `Tests` is the discovered API 34 emulator count where available, otherwise the announced count.

## Verification

- All five programs rebuilt from the final commit `809165938`: `acos-art`, `acos-cli`, `acos-mcp`, `acos-netd`, `acos-webview`.
- Fixtures rebuilt with `tools/build/build-apps.sh`, including the new `http-legacy` and `http-legacy-missing` apps and scenarios.
- Required Cargo suite passed with `ACOS_ALLOW_ART_SKIP=1` and `--mem 12G`: `3440 passed, 0 failed, 39 ignored, 263 targets`, exit code 0.
  Command: `cargo test --no-fail-fast -p acos-apk -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp`.
- Documentation contract tests passed: `cargo test -p acos-mcp --test docs --test guide --test documentation_args` (1, 4, 14 pass) and `cargo test -p acos-services --test modules_doc` (2 pass).
- Real-app compatibility: 20 apps from `tools/compat/apps.tsv` ran with `tools/compat/run-app-set.py --timeout 120 --retries 1`: 20/20 works on the first attempt, 0 retries, 0 hangs, 0 skipped. Apps: RefApp, Jerboa, Joplin, Breezy Weather, Material Files, Tusky, Fossify Gallery, NewPipe, Aves, FluffyChat, ReadYou, Unitto, Feeder, Element X, NextPlayer, Plain, FeedFlow, F-Droid, K-9 Mail, Vinyl Music Player.
- `hello-jni` start time, 20 fresh alternating starts per binary with the same cwd and environment:
  - Before: median 343.0 ms, mean 342.85 ms (p25 339.5, p75 346.0).
  - After: median 343.5 ms, mean 349.55 ms (p25 340.25, p75 348.0).
  - Change: median +0.15 %, mean +1.95 % (one 440 ms outlier). Both are below the 2 % report threshold.

## Causes and fixes

### 1. `<uses-library>` shared libraries

Commit: `93847f519 feat: support uses-library shared libraries`.

Cause: The manifest model did not read `<uses-library>` or `<uses-native-library>`. `ApplicationInfo.sharedLibraryFiles` and `sharedLibraryInfos` were empty, and the guest class loader never received the sysroot JARs. Package manager queries and install checks did not know the platform library table.

Fix:
- Parse `uses-library` and `uses-native-library` with name and required flag (`crates/acos-apk/src/manifest.rs`).
- Add `crates/acos-services/src/shared_libraries.rs`: scan sysroot permission XML (`android.test.base`, `android.test.mock`, `android.test.runner`, `org.apache.http.legacy` and platform entries, including `on-bootclasspath-before` ordering), resolve required and optional libraries, apply Android backward-compatibility defaults for low target SDK, and return `INSTALL_FAILED_MISSING_SHARED_LIBRARY` for a missing required library.
- Populate `ApplicationInfo.sharedLibraryFiles` and `sharedLibraryInfos` in PMS and parcel them to the guest. Fill the guest class loader and pass the sysroot path through `ACOS_SHARED_LIBRARY_SYSROOT`.
- Make `getSystemSharedLibraryNames` and `getSharedLibraries` agree with the same table.
- Add fixture apps `http-legacy-probe` and `http-legacy-missing` with scenarios `http-legacy.yaml` and `http-legacy-missing.yaml`.

### 2. `IActivityClientController.dismissKeyguard` and neighbour calls

Commit: `7b241e6d2 fix: answer dismissKeyguard and activity client calls`.

Cause: Code 59 `dismissKeyguard` and several neighbour activity client calls fell through to the default unsupported-API arm. A normal launch path that requests keyguard dismissal crashed the process.

Fix: Answer `dismissKeyguard` as an unlocked device and invoke the `IKeyguardDismissCallback` `onDismissSucceeded` result. Handle the neighbour calls used by activity launch and window setup: `convertFromTranslucent`, `convertToTranslucent`, `isImmersive`, `setImmersive`, `setShouldDockBigOverlays`, task lock-task and multi-window calls, show-when-locked setters, remote animation registration, splash screen attach, camera control, locale override, task-fragment query, and `setVrMode`. Add `crates/acos-services/tests/dismiss_keyguard.rs`.

### 3. `IInputManager.setPointerIconType` group

Commit: `4b551aa5a fix: accept input manager pointer icon calls`.

Cause: Code 41 `setPointerIconType` reached the default unsupported-API arm. `ViewRootImpl.updatePointerIcon` calls it on hover, mouse and stylus updates.

Fix: Accept the pointer and input association calls with no crash: `cancelCurrentTouch`, `setPointerIconType`, `setCustomPointerIcon`, `requestPointerCapture`, `pilferPointers`, port and unique-id association methods, `tryPointerSpeed`, and `registerTabletModeChangedListener`.

### 4. Vulkan SIGSEGV on `RGBA_F16` hardware bitmaps

Commit: `3c19ea6fb fix: size RGBA_F16 gralloc buffers at 8 bytes per pixel`.

Cause: The gralloc shim sized a `RGBA_F16` (`HAL_PIXEL_FORMAT_RGBA_FP16`) buffer using the wrong bytes-per-pixel value, so the software Vulkan driver copied past the allocation and raised SIGSEGV.

Fix: Size `RGBA_FP16` allocations at 8 bytes per pixel in `crates/acos-art/shim/gralloc_shim.c`. `BitmapColorSpaceTest#test16bitHardware` and the rest of the targeted `BitmapColorSpaceTest` now pass.

### 5. Hangs after an activity reaches `RESUMED`

Commits:
- `ce3d68de0 fix: answer empty composer transactions with completion callbacks`.
- `12af188d5 fix: deliver enter animation complete when an activity resumes`.

Cause: After `RESUMED`, tests wait for two framework callbacks that ACOS did not deliver. Top-level synchronous SurfaceFlinger transactions with no layer state did not receive `onTransactionCompleted(ListenerStats)` for their callback ids. Activity resume also did not deliver `IApplicationThread.scheduleEnterAnimationComplete`, so instrumentation and UI idle waits stayed blocked.

Fix: Emit the `TransactionListener` `onTransactionCompleted` callback for empty top-level synchronous transactions with `latchTime = -1` and no surface stats. Queue `scheduleEnterAnimationComplete` when an activity resumes and drain it to the app thread. Update the surface client and activity launch flag tests.

Effect: `CtsPreferenceTestCases`, `CtsWidgetTestCases`, and `CtsAppTestCases` no longer hang at the reported points. Preference finishes all 143 tests. The widget `AbsSeekBarTest` and app `AppTaskTests#testSetExcludeFromRecents` targeted checks pass.

### 6. `UiAutomation.disconnect` teardown crash and honest refusal

Commit: `c299a7a13 fix: complete UiAutomation connect and refuse capabilities cleanly`.

Cause: `RefusedUiAutomation` refused `connect` (code 1) with `EX_UNSUPPORTED_OPERATION` and did not provide an accessibility service connection. The framework stayed in a connecting state, and `UiAutomation.disconnect` threw during `Instrumentation.finish`, which killed the test process after all tests had reported (`APP_CRASHED`).

Fix: `connect` now completes the framework handshake with a refusing `IAccessibilityServiceClient` connection id and a connection node. `disconnect` completes cleanly. Every UiAutomation capability still answers `UNSUPPORTED_ANDROID_API` with the missing-feature text, so tests that need UiAutomation fail honestly instead of crashing teardown. Util, text, preference, and database runs now end as `finished`.

### 7. Other report failures

Commits:
- `a5e4b1d2e fix: answer ActivityManager.peekService from bound services` — `IActivityManager.peekService` now looks up bound services and returns the service binder or null. `BroadcastReceiverTest#testPeekService` passes.
- `7f9c860f3 fix: register StrictJarFile natives in the guest launcher` — register `register_android_util_jar_StrictJarFile` in `LaunchMain`; the 23 `StrictJarFileTest` JNI failures are resolved (util changed from 315 to 339 pass together with display metrics).
- `f79f15d5e fix: report display physical dpi in the guest display info` — set physical DPI fields in guest display info; `DisplayMetricsTest#testDisplayMetricsOp` passes.
- `ab8e10ae9 fix: publish the display touch mode to windows` — publish display touch mode through window state and input dispatch; fixes touch-mode dependent list behavior behind `AbsListViewTest` failures.
- `602ee7a48 fix: deliver content change notifications to registered observers` — `notifyChange` now resolves registered `IContentObserver`s and delivers `onChangeEtc` with the changed URI. `ContentQueryMapTest` passes 6/6.
- `51dc03c9e fix: skip broadcasts to disabled manifest receivers` — consult PMS component enabled state before delivering a manifest broadcast receiver; `BroadcastReceiverTest#testDisabledBroadcastReceiver` passes and disabled receivers are skipped.
- `c4ae817e1 fix: support account removal and content sync settings` — add stateful account removal (`removeAccountAsUser`, `removeAccountExplicitly`, `someUserHasAccount`, `accountAuthenticated`), save sync settings (master sync, per-account/authority sync, is-syncable, cancel/drain), parse `SyncAdapter` metadata XML from package services, and answer `getSyncAdapterTypes`. `ContentResolverSyncTestCase` passes 6/9 (settings, validation, start failure, adapter types).
- `7f79c01d4`, `715d95e73`: test struct updates for changed surface client and launch spec fields.
- `809165938 test: serialize network profile mutations in acos-art tests` — share a lock around tests that mutate the global network profile to stop a pre-existing race between `seccomp_bind_tests` and `network_join_tests`.

Effect: `AbsListViewTest` improved to 42/46 (remaining 4 are UiAutomation refusals) and `AlertDialog_BuilderTest` to 29/32 (remaining 3 are UiAutomation refusals). Previously failing timeout and null-child cases in those classes now pass. `AppTaskTests#testSetExcludeFromRecents` passes.

## What a real `IUiAutomationConnection` needs

The connection interface (`android.app.IUiAutomationConnection`) needs:

1. **Connect and disconnect**: `connect(IAccessibilityServiceClient, int, ComponentName, int)` must initialize the client with an `IAccessibilityServiceClient.init(connection, connectionId)` handshake, hold the connection per instrumentation run, and complete `disconnect()` without leaving the framework in a connecting state.
2. **Accessibility tree and events**: expose the active window tree to the test process, support node lookup/actions, and stream accessibility events (`IAccessibilityServiceClient.onAccessibilityEvent`, `onAccessibilityServiceStateChanged`, key events).
3. **Input injection**: deliver key, motion, and pointer events from `injectInputEvent` through the session input path.
4. **Screenshot**: support `takeScreenshot` and `takeSurfaceControlScreenshot`.
5. **Shell command execution**: `executeShellCommand` with a real session-side shell executor and pipe result back as a `ParcelFileDescriptor`.
6. **Rotation and permission methods**: `setRotation`, `setAnimationScale`, `setDisplaySize`, `setDisplayDensity`, `grantRuntimePermission`, `revokeRuntimePermission`, and related accessibility flags.

Parts ACOS already has:
- Accessibility service binding and a node tree (`crates/acos-services/src/a11y_bind.rs`, `a11y_native.rs`).
- Instrumentation input injection and input dispatch (`instrumentation.rs`, `input_dispatch.rs`).
- C1 frame capture and the CLI/MCP observe and screenshot paths (`acos-wm`, `acos-cli`, `acos-mcp`).
- Window manager rotation state.
- Permission manager runtime permission grant.

Missing parts: the full automation connection object and per-run lifecycle, accessibility event delivery to the test process, screenshot bridge into `IUiAutomationConnection`, a shell command executor for `executeShellCommand`, rotation/display override wiring, and permission/flag calls through the connection.

Effort estimate: roughly 2 to 3 weeks. Core connection, tree, input, and screenshot work is about 5 to 10 days; shell execution, rotation, display overrides, and permissions are about 2 to 4 days; integration and CTS validation fill the rest. This is an estimate, not measured work.

## Open points

- **Full `IUiAutomationConnection`**: not built in this task. Tests that call UiAutomation still fail honestly with `UNSUPPORTED_ANDROID_API`. Known counts include 26 `CtsPreferenceTestCases`, 8 `InstallUtilTest`, 2 `ClipboardManagerTest`, 4 `AbsListViewTest`, 3 `AlertDialog_BuilderTest`, and view tests for key event injection/intercept, display refresh rate, and UiAutomation-driven flows.
- **Sync adapter execution**: `ContentResolverSyncTestCase` still fails 3 tests that need a real sync adapter run or account/sync scheduling (`testCallMultipleAccounts`, `testCancelSync`, `testRequestSync` in the targeted split).
- **Remote-process content provider**: `AbstractCursorTest#testSetNotificationsUris` fails with an NPE because the test provider runs in a separate process that ACOS does not host.
- **Broadcast restrictions and missing stock apps**: `BroadcastReceiverTest#testNoManifestReceiver` (expected 1, got 4) and `testReceiverNotExported` still fail. Content intent tests such as `AvailableIntentsTest` fail because stock apps for those intents are not installed. `CtsContentTestCases` partial failures also include unknown `content://` URI handling and assertions.
- **EventLog**: 6 `EventLogTest` failures remain because ACOS has no `/dev/socket/logdr` event log store for the guest JNI.
- **Ellipsis hyphenation**: `EllipsisHyphenationTest#simpleString` expects span value 2 but gets 0.
- **View and input behavior** (partial view module): wrong-thread `FocusFinderTest` and `ScrollCaptureTargetTest` cases, `ContentPaneFocusTest` assertions, `FrameMetricsListenerTest` and `PointerCaptureTest` timeouts, `KeyCharacterMapTest` failing on `IInputManager` `hasKeys` code 7, `SystemGestureExclusionRectsTest#animatingView` wrong destination, and `TextureViewCameraTest` failing around Choreographer/camera.
- **Partial and targeted modules**: full reruns of `CtsWidgetTestCases`, `CtsAppTestCases`, `CtsContentTestCases`, `CtsGraphicsTestCases`, `CtsWebkitTestCases`, and `CtsOsTestCases` were not done. The table marks their scope so no targeted count is presented as a module result.
- **Remaining util failures**: 8 `InstallUtilTest` UiAutomation refusals and 6 `EventLogTest` failures.

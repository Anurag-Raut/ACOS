# v0.12.0 CTS Round 4: Graphics, View, and Widget

## Summary

| Module | Classes (100% pass / total) | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Baseline (measured classes) |
|---|---:|---:|---:|---:|---|
| `CtsGraphicsTestCases` | 93 / 99 | 2,953 | 13 | 27 | 99 classes: 3,250 pass, 3 fail, 13 skip |
| `CtsViewTestCases` | 59 / 82 | 881 | 68 | 3 | 55 classes: 630 pass, 60 fail, 3 skip |
| `CtsWidgetTestCases` | 113 / 129 | 3,004 | 86 | 1 | 16 classes: 222 pass, 69 fail, 0 skip |
| **Total** | **265 / 310** | **6,838** | **167** | **31** | **170 classes: 4,102 pass, 132 fail, 16 skip** |

- **Repaired causes (5 commits on `v0120/cts-fixes4`)**:
  1. `41475ab4b` — Registered stock `jni_common`, `window`, and `view` JNI natives in `LaunchMain.java`. Fixed `SurfaceControl.nativeSetGeometry` `SIGABRT` (`fid == null`) and `WindowInfosListener.nativeGetFinalizer` `UnsatisfiedLinkError`. `SetFrameRateTest` (6/6) and `MatchContentFrameRateTest` (3/3) now pass.
  2. `32c30514d` — Implemented `ISurfaceComposer.addWindowInfosListener` (code 58), `removeWindowInfosListener` (code 59), `IWindowInfosPublisher`, and `IWindowInfosListener.onWindowInfosChanged` delivery with API-34 `WindowInfo` wire layout and binder stability size accounting. `NumberPickerTest` moved from 0/14 to 14/14 pass.
  3. `6350e2420` — Implemented `IInputManager.hasKeys` (code 7), `getKeyCodeForKeyLocation` (code 8), and `WireOp::BooleanArray` in `codec.rs`. `KeyCharacterMapTest` moved from 10/11 to 11/11 pass.
  4. `e44fd0e0a` — Implemented `wm get-ignore-orientation-request`, `wm set-ignore-orientation-request`, and `wm dismiss-keyguard` shell commands. Unblocked `PopupWindowTest` (0/1 to 52/65 pass) and `PixelCopyTest` (0/1 to 19+ pass).
  5. `04f00b3d7` — Supported querying `cmd uimode night` (no args) and top-level `appops` shell command. `RemoteViewsTest` moved from 0/86 to 86/86 pass.
  6. `d6bdc6560` — Implemented `IInputManager.isInputDeviceEnabled` (code 4), `enableInputDevice` (code 5), and `disableInputDevice` (code 6). `InputDeviceEnabledTest` moved from 0/2 to 2/2 pass.

---

## Per-Module Class-Group Results

### 1. `CtsGraphicsTestCases` (99 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 93 passing classes (incl. `SetFrameRateTest` 6/6, `MatchContentFrameRateTest` 3/3, `AnimatorLeakTest` 2/2, `VulkanFeaturesTest` 9/9) | 2,490 | 0 | 26 | 2,539 | 3 | ACOS passes all 93 classes (emulator fails 3 `VulkanFeaturesTest` tests). |
| `BitmapTest` | 422 | 1 | 0 | 423 | 0 | `testDrawingHardwareBitmapNotLeaking`: software rendering rejects hardware bitmaps (`BaseCanvas.throwIfHwBitmapInSwMode`). |
| `FrameRateOverrideTest` | 0 | 7 | 1 | 7 | 0 | C1 software compositor does not override per-app/global display refresh rates or pace buffer swaps to VSYNC (observed 1,738 fps vs 60 fps). |
| `OpenGlEsDeqpLevelTest` | 0 | 1 | 0 | 1 | 0 | ACOS honestly omits `android.software.opengles.deqp.level` (no CTS-certified dEQP GLES driver). |
| `VulkanDeqpLevelTest` | 0 | 1 | 0 | 1 | 0 | ACOS honestly omits `android.software.vulkan.deqp.level` (Vulkan disabled). |
| `TypefaceTest` | 38 | 1 | 0 | 39 | 0 | `testSharedMemoryReadonly`: `Typeface.getSystemFontMapSharedMemory()` is null because ACOS loads system fonts directly without `FontManagerService` shared memory. |
| `SystemPaletteTest` | 3 | 2 (timeout) | 0 | 210 | 0 | ACOS has no SystemUI Monet dynamic color overlay generator (`ThemeOverlayController`). |

### 2. `CtsViewTestCases` (82 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 59 passing classes (incl. `PointerCaptureTest` 6/6, `KeyCharacterMapTest` 11/11, `InputDeviceEnabledTest` 2/2, `TooltipTest` 56/56, `TextureViewStressTest` 4/4) | 405 | 0 | 0 | 206 (27 cls) | 0 | All 59 classes pass 100% on ACOS. |
| `FocusFinderTest` (2), `ScrollCaptureTargetTest` (5) | 14 | 7 | 0 | 21 | 0 | `CalledFromWrongThreadException`: software canvas routes `View.invalidateInternal` through `ViewRootImpl.invalidateChildInParent` (calls `checkThread()`), while hardware canvas uses `onDescendantInvalidated`. |
| `FrameMetricsListenerTest` (3), `ViewTreeObserverTest` (1), `ViewAnimationMatrixTest` (2) | 14 | 6 | 0 | 20 | 0 | Hardware rendering (`ThreadedRenderer` frame metrics, frame commit callback, `RenderNode` animation matrix). |
| `TextureViewCameraTest` (1), `TextureViewSnapshotTest` (1), `TextureViewTest` (11) | 11 | 13 | 0 | 16 | 8 | Hardware GPU `TextureView`/`SurfaceTexture` compositing. `TextureViewCameraTest` also fails on emulator (0/1). |
| `PixelCopyTest` | 19 | 1 (timeout) | 0 | 41 | 0 | Unblocked `@BeforeClass` with `wm get-ignore-orientation-request`; remaining timeout is on hardware `SurfaceView` `PixelCopy`. |
| `DisplayRefreshRateTest` | 0 | 1 | 0 | 1 | 0 | C1 software compositor does not pace VSYNC to display refresh rate. |
| `KeyEventInterceptTest` (5), `KeyEventInjectionTest` (2) | 3 | 7 | 0 | 10 | 0 | Meta+Backspace shortcut interception and long-press key repeat timing. |
| `SystemGestureExclusionRectsTest` | 4 | 1 | 0 | 5 | 0 | `animatingView`: animated destination mismatch (expected 5, actual 35). |
| `ViewGroupTest` (2), `ViewTest` (2) | 378 | 4 | 3 | 273 | 14 | ACOS passes more tests than emulator. Remaining: `testOnDescendantInvalidated` (software canvas), `testTouchscreenBlocksFocus`, `testGetWindowVisibleDisplayFrame` (inset height 2209 vs 2400), `testAccessTouchDelegate`. |
| `InputDevice*Test` (5 `uinput` classes) | 0 | 17 | 0 | 0 | 19 | Require `/dev/uinput` (`uinput` shell tool). Also fail 0/19 on `emulator-5700`. |
| `VerifyInputEventTest` (8), `ViewAttributeTest` (3), `ViewUnbufferedTest` (6 pass, timeout) | 6 | 11 | 0 | 0 | 19 | All 3 classes also fail 100% on `emulator-5700` (0/19). |

### 3. `CtsWidgetTestCases` (129 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 113 passing classes (incl. `NumberPickerTest` 14/14, `RemoteViewsTest` 86/86, `MagnifierTest` 38/38, `PointerIconTest` 5/5, `TextViewPrecomputedTextTest` 1023/1023) | 2,428 | 0 | 0 | 102 (9 cls) | 0 | All 113 classes pass 100% on ACOS. |
| `HorizontalScrollViewTest` (10), `ListViewTest` (10), `ScrollViewTest` (9) | 126 | 29 | 0 | 82 (2 cls) | 21 | `EdgeEffect.draw` (`EdgeEffect.java:606-668`) resets `TYPE_STRETCH` to `STATE_IDLE` on software canvases. Emulator also fails 11/49 (`HorizontalScrollViewTest`) and 10/54 (`ListViewTest`). |
| `PopupWindowTest` (13), `ListPopupWindowTest` (8), `PopupMenuTest` (2) | 85 | 23 | 0 | 13 (1 cls) | 1 | `PopupWindowTest` unblocked from 0/1 to 52/65; remaining failures are popup anchoring offsets, modal outside-touch dismissal, and hover selection. |
| `TabWidgetTest` | 16 | 1 | 0 | 17 | 0 | `testStripDrawables`: same software-canvas `CalledFromWrongThreadException` via `invalidateChildInParent`. |
| `EditTextTest` (1), `SearchView_CursorTest` (1), `TextViewTest` (2, timeout) | 338 | 4 | 1 | — | — | Blinking cursor suspend/resume, IME `displayCompletions`/`invalidateInput`, `IClipboard.setPrimaryClip` (`content` owned by another agent). |
| `ToastTest` | 13 | 16 (timeout) | 0 | 0 | 39 | ACOS passes 13 tests while emulator fails 0/39; remaining ACOS failures are toast duration/callback timing. |
| `TextViewFontScalingTest` (8), `WidgetAttributeTest` (2), `TextClockTest` (2) | 0 | 12 | 0 | 0 (1 cls) | 8 | `TextViewFontScalingTest` also fails 0/8 on emulator; `WidgetAttributeTest` requires `IApplicationThread.setCoreSettings`; `TextClockTest` requires 12/24h time-change broadcast. |
| `ProgressBarTest` (1, timeout), `VideoViewTest` (0, timeout) | 0 | 1 | 0 | 8 (1 cls) | 0 | `ProgressBarTest` main-thread idle timeout due to indeterminate animation; `VideoViewTest` requires `IBatteryStats.noteResetVideo` (`power/battery` owned by another agent) and media playback. |

---

## Drawing Design and Window Model Options (Not Changed)

Two architectural boundaries account for the largest remaining ACOS-vs-emulator gaps:

1. **Software rendering vs hardware `ThreadedRenderer` / `RecordingCanvas`** (affects `BitmapTest#testDrawingHardwareBitmapNotLeaking`, `FrameMetricsListenerTest`, `ViewTreeObserverTest#testFrameCommitListener`, `ViewAnimationMatrixTest`, `TextureView*Test`, `FocusFinderTest`, `ScrollCaptureTargetTest`, `TabWidgetTest`, `ViewGroupTest#testOnDescendantInvalidated`, and 29 `EdgeEffect` stretch tests):
   - **Option A (current)**: Keep CPU software canvases (`ViewRootImpl` without `ThreadedRenderer`). Fast, deterministic, zero GPU driver dependency; tests that require `RecordingCanvas` or `HardwareRenderer` stay documented gaps.
   - **Option B**: Enable `ThreadedRenderer` backed by SwiftShader/ANGLE EGL per window. Would close `RecordingCanvas`/`FrameMetrics`/`EdgeEffect`/`TextureView` gaps, at the cost of higher per-session RAM and CPU overhead.

2. **Software compositor VSYNC pacing and dynamic refresh-rate override** (affects `FrameRateOverrideTest` and `DisplayRefreshRateTest`):
   - **Option A (current)**: Keep unpaced software buffer submission in C1 compositor (maximizes test throughput).
   - **Option B**: Add optional VSYNC-paced buffer release and per-layer frame-rate divisor in `acos-wm` / `compositor_client.rs`.

---

## Regression Checks

- **Crate tests**:
  - `cargo test -p acos-services --lib`: **686 passed, 1 failed** (`systemui_fixture_declares_the_consent_activity`, pre-existing missing `systemui.apk` fixture in worktree).
  - `cargo test -p acos-cli --bin acos`: **486 passed** (with short `TMPDIR`; 3 `zygote_host` tests require a `TMPDIR` path under 32 bytes for `AF_UNIX` `sun_path`).
  - `cargo test -p acos-art --lib`: pre-existing compile error in `window_bind_tests.rs` and `network_join_tests.rs` (`missing field webview_dir` from `v0120/cts-fixes2`; WebView code not touched per brief).
  - Doc contract tests (`modules_doc`, `acos-mcp` `docs`, `guide`, `documentation_args`): **21 / 21 passed**.
- **Scenarios**:
  - `pip-*`: **4 / 4 passed**.
  - `multiwindow-*`: **3 / 3 passed**.
  - `sysui1-*`: **4 / 4 passed**.
  - `ime-*`: **1 / 1 passed**.
  - `w15-*`: **15 / 15 positive passed** (`w15-broken-crash` and `w15-broken-missing-symbol` are negative crash scenarios and exited with expected `APP_CRASHED`).
  - `w7-*`: `w7-insets-carve-negative` exited with expected `ASSERTION_FAILED`; `w7-insets-report` and `w7-nav-bar-scrim` passed all text/insets assertions and hit pre-existing `strict settle timed out (queue)` on the final `capture: fresh: true`.

---

## Open Points

- `IInputManager.verifyInputEvent` (HMAC signing + `VerifiedKeyEvent`/`VerifiedMotionEvent` parcel codec) for `VerifyInputEventTest` (also fails 0/8 on emulator).
- `KeyEventInterceptTest` (Meta+Backspace -> Back shortcut and app-launch key interception) and `KeyEventInjectionTest` (long-press repeat timing).
- `PopupWindowTest` / `ListPopupWindowTest` / `PopupMenuTest` remaining anchoring and outside-touch dismissal edge cases.
- `ToastTest` duration/callback timing and `SystemGestureExclusionRectsTest#animatingView`.
- `Typeface.getSystemFontMapSharedMemory()` (`FontManagerService` shared memory font map).
- `IApplicationThread.setCoreSettings` (`debug_view_attributes`) for `ViewAttributeTest` and `WidgetAttributeTest`.
- `SystemPaletteTest` (Monet dynamic color RRO generation).
- Software-rendering and VSYNC-pacing architectural boundaries listed above.

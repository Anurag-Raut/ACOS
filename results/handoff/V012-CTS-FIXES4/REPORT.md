# v0.12.0 CTS Round 4: Graphics, View, and Widget

## Summary

| Module | ACOS Full-Pass Classes | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Baseline (measured classes) |
|---|---:|---:|---:|---:|---|
| `CtsGraphicsTestCases` | 93 / 99 | 2,953 | 13 | 27 | 99 / 99 classes: 98 full pass, 3,250 pass, 3 fail, 13 skip |
| `CtsViewTestCases` | 64 / 82 | 897 | 52 | 3 | 81 / 82 classes: 70 full pass, 923 pass, 47 fail (all 47 UiAutomation-blocked), 3 skip |
| `CtsWidgetTestCases` | 119 / 129 | 3,055 | 61 | 1 | 117 / 129 classes: 102 full pass, 2,676 pass, 210 fail (208 UiAutomation-blocked, 2 `ExceptionInInitializerError`), 1 skip |
| **Total** | **276 / 310** | **6,905** | **126** | **31** | **297 / 310 classes: 270 full pass, 6,849 pass, 260 fail (255 UiAutomation-blocked), 17 skip** |

- **Part 1 + Part 2 improvement**: ACOS moved from 265 / 310 full-pass classes (167 failures) in Part 1 to **276 / 310 full-pass classes (126 failures)** in Part 2 (+11 full classes, -41 failures).
- **Emulator baseline root cause (C11)**: On `emulator-5700`, `agent-device`'s `SnapshotInstrumentation` (`com.callstack.agentdevice.snapshothelper/.SnapshotInstrumentation`, emulator PID 7122, host PID 400704 under `agent-device/dist/src/internal/daemon.js`) holds Android's single global `UiAutomationService` slot. Every CTS test on `emulator-5700` that calls `Instrumentation.getUiAutomation()` fails with `IllegalStateException: UiAutomationService ... already registered` or `IllegalStateException: Not connected!`. All 270 measured classes that do not depend on `UiAutomation` pass 100% on `emulator-5700`. Twelve widget classes (`TextViewTextBoundsInfoTest`, `ToastPresenterTest`, `ToolbarTest`, `ToolbarWithMarginsTest`, `TwoLineListItemTest`, `VideoViewTest`, `ViewAnimatorTest`, `ViewFlipperTest`, `ViewSwitcherTest`, `ZoomButtonTest`, `ZoomControlsTest`, `InlineContentViewTest`) could not be measured because `emulator-5700` went `device offline` during batch 10/11.

---

## Repaired Causes (Commits on `v0120/cts-fixes4`)

### Part 1
1. `41475ab4b` — Registered stock `jni_common`, `window`, and `view` JNI natives in `LaunchMain.java`. Fixed `SurfaceControl.nativeSetGeometry` `SIGABRT` and `WindowInfosListener.nativeGetFinalizer` `UnsatisfiedLinkError`. `SetFrameRateTest` (6/6) and `MatchContentFrameRateTest` (3/3) pass.
2. `32c30514d` — Implemented `ISurfaceComposer.addWindowInfosListener` (code 58), `removeWindowInfosListener` (code 59), `IWindowInfosPublisher`, and `IWindowInfosListener.onWindowInfosChanged` with API-34 `WindowInfo` wire layout. `NumberPickerTest` moved from 0/14 to 14/14.
3. `6350e2420` — Implemented `IInputManager.hasKeys` (code 7), `getKeyCodeForKeyLocation` (code 8), and `WireOp::BooleanArray`. `KeyCharacterMapTest` moved from 10/11 to 11/11.
4. `e44fd0e0a` — Added `wm get-ignore-orientation-request`, `wm set-ignore-orientation-request`, and `wm dismiss-keyguard` shell commands.
5. `04f00b3d7` — Added `cmd uimode night` query and top-level `appops` shell command. `RemoteViewsTest` moved from 0/86 to 86/86.
6. `d6bdc6560` — Implemented `IInputManager.isInputDeviceEnabled`, `enableInputDevice`, and `disableInputDevice`. `InputDeviceEnabledTest` moved from 0/2 to 2/2.

### Part 2 (A1–A4, B5–B8)
7. `6adbd857b` (**A1**) — Bounded `hasKeys` `out_len <= 1024` (`EX_ILLEGAL_ARGUMENT` above) and checked `len * 4 <= parcel.data_avail()` before allocating `BooleanArray` in `codec.rs`.
8. `5ddf36e3c` (**A2**) — Refused unsupported `wm set-ignore-orientation-request true|1` with an explicit error instead of returning fake success.
9. `6a531d875` (**A3**) — Read the real Session `UiModeState` in `cmd uimode night` via `AtmsService::night_mode()` and refused `auto`.
10. `9ece6c5f4` (**A4**) — Added ack-gated coalescing (`WindowInfosHub` shared with `WindowInfosPublisherService`) matching AOSP `WindowInfosListenerInvoker`, zero-cost fast path without listeners, `process_died(pid)` cleanup, preserved `alpha == 0.0`, and set `inputConfig` flags (`NO_INPUT_CHANNEL`, `NOT_VISIBLE`, `NOT_FOCUSABLE`, `NOT_TOUCHABLE`, `PREVENT_SPLITTING`, `WATCH_OUTSIDE_TOUCH`, `SLIPPERY`). `NumberPickerTest` verified 14/14 pass; 12/12 `compositor_client` unit tests pass.
11. `ffec1c4c7` (**B5**) — Patched `ViewRootImpl.invalidateChildInParent` in framework overlay `v5` to remove `checkThread()` while keeping `requestLayout()`'s `checkThread()`. Updated overlay checks in `acos-art`, `doctor.rs`, `install.sh`, `test_framework_overlay.py`, and `test-install-strip.sh`. Added fixture `fixtures/apps/bg-invalidate` and scenario `scenarios/bg-invalidate.yaml` (`invalidate=ok requestLayout=CalledFromWrongThreadException` on both ACOS and `emulator-5700`). Fixed `FocusFinderTest` (11/11), `ScrollCaptureTargetTest` (10/10), and `TabWidgetTest` (17/17).
12. `5ad029565` (**B6**) — Dispatched `ViewTreeObserver.registerFrameCommitCallback` via `RenderNodeOverlay.onSoftwareFrameCommitted` right after `Surface.unlockCanvasAndPost` succeeds in `ViewRootImpl.drawSoftware`. Fixed `ViewTreeObserverTest` (14/14).
13. `ea3f0c11f` (**B7**) — Used parent `attached_frame` in `WindowLayout.computeFrames` for sub-windows without `FLAG_LAYOUT_IN_SCREEN` (fixed 128px status-bar offset), respected `FLAG_LAYOUT_NO_LIMITS`, routed touch-modal windows (`!FLAG_NOT_FOCUSABLE && !FLAG_NOT_TOUCH_MODAL`), and delivered `MotionEvent.ACTION_OUTSIDE` to `FLAG_WATCH_OUTSIDE_TOUCH` windows on `ACTION_DOWN`. Fixed `PopupWindowTest` (65/65), `ListPopupWindowTest` (29/29), and `PopupMenuTest` (14/14).
14. `eb4372b8d` (**B8**) — Intercepted `Meta+Del`/`Meta+Escape` (Back), `Meta+Enter` (Home), and app-launch keys (`289..=304`) in `Injector::publish`, added `input keyevent --longpress`, and synthesized `repeat_count=1` + `FLAG_LONG_PRESS` on held key presses. Fixed `KeyEventInterceptTest` (6/6) and `KeyEventInjectionTest` (4/4).

---

## Per-Module Class-Group Results

### 1. `CtsGraphicsTestCases` (99 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 93 passing classes (incl. `SetFrameRateTest` 6/6, `MatchContentFrameRateTest` 3/3, `AnimatorLeakTest` 2/2, `VulkanFeaturesTest` 9/9) | 2,490 | 0 | 26 | 2,539 | 3 | ACOS passes all 93 classes. Emulator fails 3 `VulkanFeaturesTest` tests. |
| `BitmapTest` | 422 | 1 | 0 | 423 | 0 | `testDrawingHardwareBitmapNotLeaking`: software rendering rejects hardware bitmaps. |
| `FrameRateOverrideTest` | 0 | 7 | 1 | 7 | 0 | C1 software compositor does not override display refresh rates or pace swaps to VSYNC. |
| `OpenGlEsDeqpLevelTest` | 0 | 1 | 0 | 1 | 0 | ACOS omits `android.software.opengles.deqp.level` (no dEQP-certified GLES driver). |
| `VulkanDeqpLevelTest` | 0 | 1 | 0 | 1 | 0 | ACOS omits `android.software.vulkan.deqp.level` (Vulkan disabled). |
| `TypefaceTest` | 38 | 1 | 0 | 39 | 0 | `testSharedMemoryReadonly`: `Typeface.getSystemFontMapSharedMemory()` is null without `FontManagerService` shared memory. |
| `SystemPaletteTest` (**B9**) | 3 | 2 (timeout) | 0 | 210 | 0 | Default `android.R.color.system_accent1_*` values in `framework-res.apk` match stock Material You blue (`0=#ffffffff`, `100=#ffc1e8ff`, `500=#ff007fac`, `900=#ff001e2c`, `1000=#ff000000`); `emulator-5700` has `theme_customization_overlay_packages=null` and `com.android.systemui:accent`/`dynamic` disabled, so apps get the same default palette on both. Dynamic runtime RRO generation (`ThemeOverlayController`) is not implemented on ACOS. |

### 2. `CtsViewTestCases` (82 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 64 passing classes (incl. `FocusFinderTest` 11/11, `ScrollCaptureTargetTest` 10/10, `ViewTreeObserverTest` 14/14, `KeyEventInterceptTest` 6/6, `KeyEventInjectionTest` 4/4, `KeyCharacterMapTest` 11/11, `InputDeviceEnabledTest` 2/2, `TooltipTest` 56/56) | 450 | 0 | 0 | 450 (63 cls) | 1 (UiA) | All 64 classes pass 100% on ACOS. Emulator fails 1 `View_UsingViewsTest` test due to `UiAutomationService` conflict. |
| `FrameMetricsListenerTest` (3), `ViewAnimationMatrixTest` (2) | 1 | 5 | 0 | 6 | 0 | Hardware rendering (`ThreadedRenderer` frame metrics and `RenderNode` animation matrix). |
| `TextureViewTest` (**B10**), `TextureViewCameraTest` (1), `TextureViewSnapshotTest` (1) | 12 | 12 | 0 | 17 | 7 (UiA) | All 12 lifecycle/callback/size/transform tests in `TextureViewTest` pass on ACOS. The 10 remaining `TextureViewTest` failures are `testFirstFrames` + 9 `testGetBitmap_*` (`FP16`, `P3`, `Linear`, `ExtendedSRGB`, `565`) because `TextureViewOverlay` copies into sRGB `ARGB_8888`. `TextureViewCameraTest` passes 1/1 on emulator. |
| `PixelCopyTest` | 19 | 1 (timeout) | 0 | 41 | 0 | Hardware `SurfaceView` `PixelCopy` timeout. |
| `DisplayRefreshRateTest` | 0 | 1 | 0 | 1 | 0 | C1 software compositor does not pace VSYNC to display refresh rate. |
| `SystemGestureExclusionRectsTest` | 4 | 1 | 0 | 5 | 0 | `animatingView`: animated destination mismatch (`expected:<5> but was:<35>`). |
| `ViewGroupTest` (2), `ViewTest` (2) | 378 | 4 | 3 | 381 | 1 (UiA) | Emulator passes `ViewGroupTest` 136/136 and `ViewTest` 245/246. ACOS remaining: `testOnDescendantInvalidated` (software canvas), `testTouchscreenBlocksFocus`, `testGetWindowVisibleDisplayFrame` (2209 vs 2400), `testAccessTouchDelegate`. |
| `InputDevice*Test` (5 `uinput` classes) | 0 | 17 | 0 | 0 | 19 (UiA) | Require `/dev/uinput` (`uinput` shell tool). Blocked by `UiAutomation` on emulator. |
| `VerifyInputEventTest` (8), `ViewAttributeTest` (3), `ViewUnbufferedTest` (6 pass, timeout) | 6 | 11 | 0 | 0 | 19 (UiA) | `IInputManager.verifyInputEvent` HMAC signing, `IApplicationThread.setCoreSettings`, and unbuffered input. Blocked by `UiAutomation` on emulator. |

### 3. `CtsWidgetTestCases` (129 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Pass | Emulator Fail | Status / Root Cause |
|---|---:|---:|---:|---:|---:|---|
| 119 passing classes (incl. `PopupWindowTest` 65/65, `ListPopupWindowTest` 29/29, `PopupMenuTest` 14/14, `TabWidgetTest` 17/17, `SearchView_CursorTest` 3/3, `ProgressBarTest` 26/26, `NumberPickerTest` 14/14, `RemoteViewsTest` 86/86) | 2,582 | 0 | 0 | 2,519 (107 cls) | 119 (UiA) + 2 | All 119 classes pass 100% on ACOS. On emulator, 12 classes were unmeasured after `device offline`; 119 failures were `UiAutomation` conflicts; 2 were `TextViewMouseInteractionTest` `ExceptionInInitializerError`. |
| `HorizontalScrollViewTest` (10), `ListViewTest` (10), `ScrollViewTest` (9) | 126 | 29 | 0 | 123 | 32 (UiA) | `EdgeEffect.draw` resets `TYPE_STRETCH` to `STATE_IDLE` on software canvases. |
| `EditTextTest` (1), `TextViewTest` (2, timeout) | 335 | 3 | 1 | 49 (1 cls) | 2 (UiA) | `EditTextTest#testSuspendAndResumeBlinkingCursor`; `TextViewTest` requires `IClipboard.setPrimaryClip` (`content` owned by another agent). |
| `ToastTest` | 13 | 16 (timeout) | 0 | 0 | 44 (UiA) | `enqueueToast`/`enqueueTextToast` in `declared.rs` does not schedule `ITransientNotificationCallback.onToastShown`/`onToastHidden`. |
| `TextViewFontScalingTest` (8), `WidgetAttributeTest` (2), `TextClockTest` (2) | 0 | 12 | 0 | 0 | 12 (UiA) | Non-linear font scaling config, `IApplicationThread.setCoreSettings`, and `Settings.System.TIME_12_24` observer (`content` owned by another agent). |
| `VideoViewTest` | 0 | 0 (timeout) | 0 | — | — | Requires `IBatteryStats.noteResetVideo` (`power/battery` owned by another agent) and media playback. |

---

## Regression Checks

- **Unit and contract tests**:
  - `python3 tools/build/test_framework_overlay.py` (with real stock `framework.jar`): **5 / 5 passed** (verifies `invalidateNoCheckThread=true`, `requestLayoutKeepsCheckThread=true`, `frameCommitFollowsPost=true`).
  - `tools/tests/test-install-strip.sh`: **93 / 93 checks passed**.
  - `cargo test -p acos-wm --lib`: **100 / 100 passed**.
  - `cargo test -p acos-cli --bin acos -- install_framework_overlay`: **1 / 1 passed**.
  - `cargo test -p acos-services --lib -- compositor_client`: **12 / 12 passed**.
  - Doc contract tests (`acos-mcp` `docs`, `guide`, `documentation_args`; `acos-services` `modules_doc`): **21 / 21 passed**.
- **Scenarios (all run on framework overlay `v5` sysroot)**:
  - `bg-invalidate`: **1 / 1 passed** (matches `emulator-5700`: `invalidate=ok requestLayout=CalledFromWrongThreadException`).
  - `w7-insets-report`, `w7-nav-bar-scrim`: **2 / 2 passed** (after rebuilding `insets-probe.apk`).
  - `pip-*`: **4 / 4 passed**.
  - `multiwindow-*`: **3 / 3 passed**.
  - `sysui1-*`: **4 / 4 passed**.
  - `ime-visibility-and-dialog`: **1 / 1 passed**.

---

## Open Points

- `ToastTest`: implement `ITransientNotification` / `ITransientNotificationCallback` duration timer in `declared.rs` / `notifications.rs`.
- `SystemGestureExclusionRectsTest#animatingView`: animated view exclusion rect timing.
- `ViewTest#testGetWindowVisibleDisplayFrame`, `ViewTest#testAccessTouchDelegate`, `ViewGroupTest#testTouchscreenBlocksFocus`, `EditTextTest#testSuspendAndResumeBlinkingCursor`.
- `IApplicationThread.setCoreSettings` (`debug_view_attributes`) for `ViewAttributeTest` and `WidgetAttributeTest`.
- `Typeface.getSystemFontMapSharedMemory()` (`FontManagerService` shared memory font map) for `TypefaceTest#testSharedMemoryReadonly`.
- `IInputManager.verifyInputEvent` HMAC signing for `VerifyInputEventTest`.
- `SystemPaletteTest`: Monet dynamic RRO generation (`ThemeOverlayController`) for runtime `theme_customization_overlay_packages` changes.
- Software-rendering and VSYNC-pacing architectural boundaries (`BitmapTest`, `FrameRateOverrideTest`, `DisplayRefreshRateTest`, `FrameMetricsListenerTest`, `ViewAnimationMatrixTest`, `TextureViewTest` FP16/P3 readback, `EdgeEffect` stretch).
- Re-run the 12 unmeasured `CtsWidgetTestCases` classes and the `UiAutomation`-dependent classes on an emulator without `agent-device` `SnapshotInstrumentation` attached.

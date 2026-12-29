# v0.12.0 CTS Round 4: Graphics, View, and Widget

## Summary

| Module | ACOS Full-Pass Classes | ACOS Pass | ACOS Fail | ACOS Skip | Emulator Baseline (inherited, measured classes) |
|---|---:|---:|---:|---:|---|
| `CtsGraphicsTestCases` | 94 / 99 | 2,954 | 12 | 27 | 99 / 99 classes: 98 full pass, 3,250 pass, 3 fail, 13 skip |
| `CtsViewTestCases` | 67 / 82 | 903 | 46 | 3 | 81 / 82 classes: 70 full pass, 923 pass, 47 fail (47 UiAutomation), 3 skip |
| `CtsWidgetTestCases` | 125 / 129 | 3,159 | 29 | 1 | 117 / 129 classes: 102 full pass, 2,676 pass, 210 fail (208 UiAutomation, 2 `ExceptionInInitializerError`), 1 skip |
| **Total** | **286 / 310** | **7,016** | **87** | **31** | **297 / 310 classes: 270 full pass, 6,849 pass, 260 fail (255 UiAutomation), 17 skip** |

- Part 3 moved ACOS from the inherited Part 2 summary (276 / 310 full-pass classes, 6,905 pass, 126 fail, 31 skip) to **286 / 310 full-pass classes, 7,016 pass, 87 fail, 31 skip**.
- Total tests: **7,134** (7,016 pass + 87 fail + 31 skip).
- **Baseline row-correction note**: the inherited Part 2 summary had row-arithmetic drift. The Part 2 view passing row listed 450 pass tests instead of 477; the Part 2 widget rows differed by 72 tests from the measured final class rows. The final counts above come from verified class rows and replace the drifted row totals. Use these final rows for arithmetic.
- **Emulator baseline note**: the emulator baseline is inherited from Part 2. No new baseline run was made after the emulator restart. `emulator-5700` had `agent-device` `SnapshotInstrumentation` holding the global `UiAutomationService` slot, so 255 failures are `UiAutomation`-blocked. 13 classes were unmeasured (12 widget classes after `device offline` and 1 view class).
- **Part 1 + Part 2 context**: Part 1 moved ACOS from 265 / 310 classes (167 failures) to 276 / 310 classes (126 failures) in the Part 2 summary.

---

## Repaired Causes and Commits

### Part 3

1. `d7896a356` — WMS modal hit testing now keeps modal-window touches inside the multi-window task bounds. Verified by `multiwindow-*` scenarios.
2. `f81449583` — Routed `Meta+Enter` to HOME, logged unsupported launch keys, and drove key repeats from the Session Controller timer. `KeyEventInterceptTest` 6 / 6 and `KeyEventInjectionTest` 4 / 4 pass.
3. `3ad664a99` — Added the FIFO toast queue and `ITransientNotification` callbacks on the Session Controller timer.
4. `92ab7f2fe` — Implemented Android 14 toast gating, rate limits, timing, and accessibility events. Together with `3ad664a99`, `ToastTest` first passed 44 / 44.
5. `d57eb12c4` — Published the system font map shared memory at launch. Fixed `TypefaceTest#testSharedMemoryReadonly`; `TypefaceTest` 39 / 39 passes.
6. `af92e7db8` — Notified settings observers and sent the full core settings bundle. Fixed `TextClockTest` 2 / 2 and `IApplicationThread.setCoreSettings`; `ViewAttributeTest` 3 / 3 passes.
7. `6c70e7dea` — Notified `RenderNode` position listeners in software windows through overlay v6. Fixed `SystemGestureExclusionRectsTest` 5 / 5.
8. `5445d799b` — Reported non-decor app bounds in `DisplayInfo` and root configuration. Fixed `ViewTest#testGetWindowVisibleDisplayFrame`; `scenarios/w7-insets-report.yaml` updated and passes.
9. `9b80a90e4` — Kept the live view probe read-only for views without an accessibility delegate. Fixed `ViewTest#testTouchDelegate`; `ViewTest` 246 / 246 passes.
10. `ffa83e3d4` — Published the full reference device configuration at process start. Fixed style-chain caches for `WidgetAttributeTest` 2 / 2.
11. `58f920632` — Grouped multi-layer transaction completion callbacks into one stats delivery. Fixed `TextViewTest#testSmartSelection_dragSelection`.
12. `e8e652f1e` — Decoded `ParcelableSpan` payloads in spanned `CharSequence` parcels. Fixed `TextViewTest#testCutAndPaste_withAndWithoutStyle`; `TextViewTest` 345 / 345 passes.
13. `7c0655728` — Propagated live `Settings.System.FONT_SCALE` to the guest and WMS. Fixed `TextViewFontScalingTest` 8 / 8.
14. `7c5b3d342` — Made the touch-target fixture dialog non-modal in the services test fixture.
15. `6987d7062` — Held toast dependencies weakly so detach releases settings state and file descriptors. Fixed `module_kit` 46 / 46; `a11ynative` 16 / 16, `opaque_extras` 16 / 16, and `parcelable` 28 / 28 pass.
16. `53c2a2b3c` — Aligned span and gesture fixtures with current behavior. Supported span type 5 now decodes text; unsupported span type 13 stays `UnsupportedParcelable`.
17. `1428d9693` — Paused the covered top activity of another process before launching the new activity. Fixed the `ToastTest` custom-toast foreground race; final `ToastTest` 44 / 44 passes.

### Parts 1 and 2 (earlier commits on `v0120/cts-fixes4`)

- **Part 1**: `41475ab4b` registered JNI natives (`SetFrameRateTest` 6 / 6, `MatchContentFrameRateTest` 3 / 3); `32c30514d` added `IWindowInfosPublisher` (`NumberPickerTest` 14 / 14); `6350e2420` added `hasKeys` and `WireOp::BooleanArray` (`KeyCharacterMapTest` 11 / 11); `e44fd0e0a` added `wm` orientation and keyguard commands; `04f00b3d7` added `cmd uimode night` and `appops` (`RemoteViewsTest` 86 / 86); `d6bdc6560` added input-device enablement (`InputDeviceEnabledTest` 2 / 2).
- **Part 2**: `6adbd857b`, `5ddf36e3c`, `6a531d875`, and `9ece6c5f4` fixed input bounds, orientation refusal, real night-mode state, and `WindowInfosHub` coalescing; `ffec1c4c7` patched `invalidateChildInParent` in overlay v5 (`FocusFinderTest` 11 / 11, `ScrollCaptureTargetTest` 10 / 10, `TabWidgetTest` 17 / 17); `5ad029565` dispatched frame-commit callbacks (`ViewTreeObserverTest` 14 / 14); `ea3f0c11f` fixed sub-window frames and modal/outside touches (`PopupWindowTest` 65 / 65, `ListPopupWindowTest` 29 / 29, `PopupMenuTest` 14 / 14); `eb4372b8d` added Meta/launch key interception and long-press injection (`KeyEventInterceptTest` 6 / 6, `KeyEventInjectionTest` 4 / 4).

---

## Per-Module Class-Group Results

Emulator values below are inherited baseline notes only; ACOS rows use the final verified counts.

### 1. `CtsGraphicsTestCases` (99 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Status / Root Cause |
|---|---:|---:|---:|---|
| 94 passing classes (incl. `TypefaceTest` 39 / 39, `SetFrameRateTest` 6 / 6, `MatchContentFrameRateTest` 3 / 3, `AnimatorLeakTest` 2 / 2, `VulkanFeaturesTest` 9 / 9) | 2,529 | 0 | 26 | All 94 classes pass with zero failures. Emulator baseline fails 3 `VulkanFeaturesTest` tests. |
| `BitmapTest` | 422 | 1 | 0 | `testDrawingHardwareBitmapNotLeaking`: software rendering rejects hardware bitmaps. |
| `FrameRateOverrideTest` | 0 | 7 | 1 | C1 software compositor does not override display refresh rates or pace swaps to VSYNC. |
| `OpenGlEsDeqpLevelTest` | 0 | 1 | 0 | ACOS omits `android.software.opengles.deqp.level` (no dEQP-certified GLES driver). |
| `VulkanDeqpLevelTest` | 0 | 1 | 0 | ACOS omits `android.software.vulkan.deqp.level` (Vulkan disabled). |
| `SystemPaletteTest` | 3 | 2 (timeout) | 0 | Static default palette matches stock Material You blue. Runtime dynamic RRO generation (`ThemeOverlayController`) is not implemented. |
| **Total** | **2,954** | **12** | **27** | **94 / 99 full-pass classes; 2,993 tests.** |

### 2. `CtsViewTestCases` (82 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Status / Root Cause |
|---|---:|---:|---:|---|
| 64 passing classes (incl. `FocusFinderTest` 11 / 11, `ScrollCaptureTargetTest` 10 / 10, `ViewTreeObserverTest` 14 / 14, `KeyEventInterceptTest` 6 / 6, `KeyEventInjectionTest` 4 / 4, `KeyCharacterMapTest` 11 / 11, `InputDeviceEnabledTest` 2 / 2, `TooltipTest` 56 / 56) | 477 | 0 | 0 | All 64 classes pass 100%. Row correction: Part 2 listed 450 here, which was the emulator count; the missing 27 tests are restored. |
| `FrameMetricsListenerTest` (3), `ViewAnimationMatrixTest` (2) | 1 | 5 | 0 | Hardware rendering: `ThreadedRenderer` frame metrics and `RenderNode` animation matrix. |
| `TextureViewTest`, `TextureViewCameraTest`, `TextureViewSnapshotTest` | 12 | 12 | 0 | Lifecycle/callback/size/transform tests pass. Remaining failures are `testFirstFrames` and `testGetBitmap_*` (`FP16`, `P3`, `Linear`, `ExtendedSRGB`, `565`) because `TextureViewOverlay` copies to sRGB `ARGB_8888`. |
| `PixelCopyTest` | 19 | 1 (timeout) | 0 | Hardware `SurfaceView` `PixelCopy` timeout. |
| `DisplayRefreshRateTest` | 0 | 1 | 0 | C1 software compositor does not pace VSYNC to display refresh rate. |
| `SystemGestureExclusionRectsTest` | 5 | 0 | 0 | Fixed by `6c70e7dea` and overlay v6. |
| `ViewGroupTest`, `ViewTest` | 380 | 2 | 3 | `ViewTest` 246 / 246 passes; `ViewGroupTest` 134 pass, 2 fail, 3 ignored. Remaining failures: `ViewGroupTest#testOnDescendantInvalidated` (software canvas boundary) and `#testTouchscreenBlocksFocus` (focus ordering). |
| `InputDevice*Test` (5 `uinput` classes) | 0 | 17 | 0 | Require `/dev/uinput` (`uinput` shell tool). Emulator baseline is `UiAutomation`-blocked. |
| `VerifyInputEventTest` (8), `ViewAttributeTest` (3), `ViewUnbufferedTest` | 9 | 8 | 0 | `ViewAttributeTest` 3 / 3 passes after `af92e7db8`. Remaining 8 failures are `IInputManager.verifyInputEvent` HMAC signing. |
| **Total** | **903** | **46** | **3** | **67 / 82 full-pass classes; 952 tests.** |

### 3. `CtsWidgetTestCases` (129 classes)

| Class / Group | ACOS Pass | ACOS Fail | ACOS Skip | Status / Root Cause |
|---|---:|---:|---:|---|
| 124 passing classes (incl. `PopupWindowTest` 65 / 65, `ListPopupWindowTest` 29 / 29, `PopupMenuTest` 14 / 14, `TabWidgetTest` 17 / 17, `SearchView_CursorTest` 3 / 3, `ProgressBarTest` 26 / 26, `NumberPickerTest` 14 / 14, `RemoteViewsTest` 86 / 86, `TextViewTest` 345 / 345, `ToastTest` 44 / 44, `TextViewFontScalingTest` 8 / 8, `WidgetAttributeTest` 2 / 2, `TextClockTest` 2 / 2) | 2,983 | 0 | 0 | All 124 classes pass 100%. |
| `HorizontalScrollViewTest` (10), `ListViewTest` (10), `ScrollViewTest` (9) | 126 | 29 | 0 | `EdgeEffect.draw` resets `TYPE_STRETCH` to `STATE_IDLE` on software canvases. |
| `EditTextTest` | 50 | 0 | 1 | Passes 50 tests; 1 test has `assumption_failed` and is counted as skip. No failure. |
| `VideoViewTest` | 0 | 0 | 0 | Class did not produce tests. Requires `IBatteryStats.noteResetVideo` and media playback. |
| **Total** | **3,159** | **29** | **1** | **125 / 129 full-pass classes; 3,189 tests.** |

### SystemPalette and Dynamic Colour Comparison

- Default `android.R.color.system_accent1_*` values in `framework-res.apk` match stock Material You blue (`0=#ffffffff`, `100=#ffc1e8ff`, `500=#ff007fac`, `900=#ff001e2c`, `1000=#ff000000`).
- `emulator-5700` baseline has `theme_customization_overlay_packages=null` and `com.android.systemui:accent` / `dynamic` disabled. Applications get the same default palette on both ACOS and the emulator.
- Runtime dynamic RRO generation through `ThemeOverlayController` is not implemented on ACOS. The 2 `SystemPaletteTest` timeout failures stay open.

---

## Regression Checks

### Crate tests

- `cargo test -p acos-wm`: **132 passed** across 9 targets, 0 failed, 0 ignored; `--lib` **101 / 101 passed** on final HEAD.
- `cargo test -p acos-binder-peer --lib`: **26 / 26 passed**.
- `cargo test -p acos-cli --bin acos`: **489 / 489 passed**.
- `cargo test -p acos-art --lib`: **not run**; compile fails on pre-existing test errors (missing `webview_dir` field in `window_bind_tests.rs` and `network_join_tests.rs`).
- `cargo test -p acos-services --no-fail-fast --jobs 2`: **163 targets, 1,988 passed, 3 failed, 3 ignored**. The 3 failures are pre-existing: `media_projection::tests::systemui_fixture_declares_the_consent_activity` and 2 `keystore_owner` tests.
- `cargo test -p acos-services --test mproc5_top_of_task`: **10 / 10 passed**, including the new cross-process launch pause test.
- Doc contract tests (`acos-mcp` `docs`, `guide`, `documentation_args`; `acos-services` `modules_doc`): **21 / 21 passed**.
- `python3 tools/build/test_framework_overlay.py` with stock `framework.jar`: **5 / 5 passed**.
- `tools/tests/test-install-strip.sh`: **93 checks ok**.

### Scenarios (overlay v6 sysroot)

40 scenario files ran on final HEAD with `ACOS_ART_SYSROOT` overlay v6. Results: **37 pass**, **1 expected assertion failure**, **2 expected crashes**.

- `a11y-names`: 1 / 1 pass.
- `bg-invalidate`: 1 / 1 pass.
- `back-*`: 2 / 2 pass.
- `drag-*`: 4 / 4 pass.
- `ime-visibility-and-dialog`: 1 / 1 pass.
- `multiwindow-*`: 3 / 3 pass.
- `pip-*`: 4 / 4 pass.
- `sysui1-*`: 4 / 4 pass.
- `w7-*`: 2 pass (`w7-insets-report`, `w7-nav-bar-scrim`) + 1 expected fail (`w7-insets-carve-negative`, `ASSERTION_FAILED` by design).
- `w15-*`: 15 pass + 2 expected crash (`w15-broken-crash`, `w15-broken-missing-symbol`, both `APP_CRASHED`).

### CTS class rechecks on final HEAD

- `ToastTest`: **44 / 44 passed** (final run with `--timeout 360 --animations off`).
- `TypefaceTest` 39 / 39, `WidgetAttributeTest` 2 / 2, `TextClockTest` 2 / 2, `ViewAttributeTest` 3 / 3, `SystemGestureExclusionRectsTest` 5 / 5, `ViewTest` 246 / 246, `EditTextTest` 50 pass / 1 assumption, `TextViewTest` 345 / 345, `TextViewFontScalingTest` 8 / 8, `KeyEventInterceptTest` 6 / 6, `KeyEventInjectionTest` 4 / 4.
- `ViewGroupTest`: 134 pass / 2 fail / 3 ignored.
- `EdgeEffect` group (`HorizontalScrollViewTest`, `ListViewTest`, `ScrollViewTest`): 126 pass / 29 fail.

---

## Open Items

1. `ViewGroupTest#testTouchscreenBlocksFocus` — focus ordering mismatch at `ViewGroupTest.java:1989`.
2. `ViewGroupTest#testOnDescendantInvalidated` — software canvas boundary; hardware invalidation path is not modeled.
3. `SystemPaletteTest` 2 runtime dynamic RRO tests — `ThemeOverlayController` dynamic colour overlays are not implemented. Default palette parity is verified only.
4. Complex `ParcelableSpan` types (13, 17, 19, 22, 23, 24, and others) — supported span type 5 decodes text; unsupported types return structured `UnsupportedParcelable` and are not silent passes.
5. `acos-art --lib` test compile errors — pre-existing missing `webview_dir` field in `crates/acos-art/src/window_bind_tests.rs` and `crates/acos-art/src/network_join_tests.rs`.
6. `acos-services --lib` `media_projection::tests::systemui_fixture_declares_the_consent_activity` — pre-existing missing SystemUI fixture.
7. `keystore_owner` 2 failures — pre-existing from earlier commit `7faba7803`, before Part 3. `execute_cipher` refuses OAEP encryption for a private-key owner. PKCS1 encryption builds type-1 `0x00 0x01` padding while decryption expects type-2 `0x00 0x02`, so decryption returns `RSA decryption failed`.
8. `EdgeEffect` stretch group — 29 failures on the 3 scroll-view classes. Software canvas resets `TYPE_STRETCH` to `STATE_IDLE`.
9. `BitmapTest`, `FrameRateOverrideTest`, `DisplayRefreshRateTest`, `FrameMetricsListenerTest`, `ViewAnimationMatrixTest`, and `TextureView` colour readback — software rendering and VSYNC pacing boundaries.
10. `VideoViewTest` — unmeasured; requires `IBatteryStats.noteResetVideo` and media playback.
11. Emulator baseline remains inherited and incomplete: 13 classes unmeasured, and 255 `UiAutomation` failures come from `agent-device` `SnapshotInstrumentation` holding the global `UiAutomationService` slot. A clean emulator baseline requires a run without that instrumenter.
12. `acos-art` and `keystore_owner` failures above were not repaired in Part 3 and are not counted as fixed.

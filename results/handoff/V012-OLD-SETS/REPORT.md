# V012-OLD-SETS report

## Summary

| Item | App | Before | Cause | Fix | After |
|---|---|---|---|---|---|
| 1 | NewPipe | degraded `APP_CRASHED` | `ITelephony` code 32 (`getNetworkCountryIsoForPhone`) unsupported with telephony off | Answer code 32 and the data-state group (`getDataActivity[ForSubId]`, `getDataState[ForSubId]`, `getActivePhoneType`, `getDataNetworkType[ForSubscriber]`, `getVoiceNetworkTypeForSubscriber`, `hasIccCard`) | works |
| 2 | Organic Maps | degraded `APP_CRASHED` | `ILocationManager` code 59 unsupported on the location-off node | Answer code 59 and the normal disabled-device calls (requests, listeners, GNSS, geocoder, last location, removal) | works |
| 3 | Open Camera | degraded `OBSERVATION_UNSETTLED` (`queue`) | `ICameraService` code 3 (API-1 connect) unsupported; no camera module | Answer API-1 connect like a camera-less device | works |
| 4 | Bluetooth QR | degraded `APP_CRASHED` | `BluetoothService` NPE `getClass()` because no adapter was attached | Attach `hw.bluetooth` stub on first lookup | works |
| 4 | ruNNNpe | degraded `APP_CRASHED` | `ACTION_REQUEST_ENABLE` has no activity | Answer implicit enable request as user decline; keep explicit unresolved component `START_NOT_FOUND` | works |
| 5 | CO3 | crash `APP_CRASHED` | `IStorageManager.mkdirs` then `doInBackground`; parked app data was dropped on session relaunch | Keep parked app data when relaunching a session | works (rerun; see open point) |
| 6 | MainTask | degraded `BLANK_WEBVIEW` | BLAST add result omitted `ADD_FLAG_USE_BLAST`; relayout replaced Surface through non-BLAST path; C1 rejected `RGBX_8888` buffers | Advertise BLAST adapter in add result; accept `RGBX_8888` as opaque RGBA | works |
| 7 | NouTube | degraded `INTERNAL` | Stale `acos-webview` broker (`BUILD_MISMATCH`) after partial rebuild; WebView/frame timing | Build all five release programs together | works |
| 8 | Resticopia | crash `APP_CRASHED` | `Settings.Secure.bluetooth_name` refused for targetSdk 34 | None; AOSP `@Readable(maxTargetSdk=31)` rule applies | crash (Android rule) |
| 9 | Photo Light Meter | crash `APP_CRASHED` | `NativeActivity.loadNativeCode` not registered; after fix, SIGFPE in SwiftShader from guest FPCR trap bits | Register `NativeActivity` and `InputQueue` natives | crash (SwiftShader FP state; see open point) |
| 10 | Fluffy | degraded `GUEST_EXITED` | ACOS permission kill `MANAGE_EXTERNAL_STORAGE changed.` matches emulator kill | None; Android rule | degraded `GUEST_EXITED` (matches emulator) |
| 10 | PaperCraft | launched | No tappable targets; matches emulator | None | launched (matches emulator) |
| 10 | Open Surge | crash `GUEST_EXITED` | Rotation change bits included `smallestScreenSize` and `screenLayout`; manifest `configChanges=0x7a0` lacks `0x800`, forcing relaunch and `System.exit(0)` | Rotate without relaunching on unchanged smallest width | launched (matches emulator) |
| 11 | Kreate | crash `APP_CRASHED` | `registerReceiverWithFeature` rejected empty action filter without exported flag | Accept empty receiver filter without export flag | works |

Additional fixes found during verification:

| Fix | Commit | Effect |
|---|---|---|
| WMS BLAST adapter flag | `e9e767e41` | `WindowManagerService.addWindow` ORs `ADD_FLAG_USE_BLAST` (8) when `mUseBLAST` is true; ACOS now sets it in the add result. |
| C1 `RGBX_8888` buffers | `62b45c9ac` | Accept format 2 as opaque RGBA (alpha forced 255) in composite and single-layer capture; unit test added. |
| Rotation change bits | `0cd981513` | Match AOSP `Configuration.diff`: rotation changes only `CONFIG_ORIENTATION` and `CONFIG_SCREEN_SIZE`. |
| BLAST dialog placement | `0cdd21b72` | Prefix layer transform with WMS placement when BLAST `destinationFrame` is present; unit test added. Fixes Breezy Weather and Material Files. |

## Final app runs

All runs used the final release build of all five programs (`acos`, `acos-art`, `acos-mcp`, `acos-netd`, `acos-webview`) at `0cdd21b72`.

| Set | Apps run | Result |
|---|---|---|
| Old 50 | 3 fixed (NewPipe, Organic Maps, Open Camera) + 5 controls (Jerboa, Joplin, Breezy Weather, Material Files, VLC) | 8 / 8 works |
| New 100 | 5 fixed (Bluetooth QR, CO3, Kreate, ruNNNpe, MainTask) + 5 controls (Memo Game, MoLe, Home Assistant, RiPlay, Tuner) | First run 9 / 10 (CO3 failed); CO3 rerun works. All 5 fixed and 5 controls pass. |
| ARM 30 | 2 fixed (NouTube, Resticopia) + 3 controls (Somn, Horus, flabr) | 4 / 5 works; NouTube works, Resticopia crash (Android rule), 3 controls work |
| ARM 30 set 2 | 4 fixed (Photo Light Meter, Fluffy, PaperCraft, Open Surge) + 2 controls (Every Door, Ciyue) | 2 / 6 works (Every Door, Ciyue); PaperCraft launched, Open Surge launched, Photo Light Meter crash, Fluffy degraded `GUEST_EXITED` |
| Controls total | 15 apps | 15 / 15 works |

## Item details

### 1. NewPipe (`5c91f527a`)

`ITelephony` code 32 (`getNetworkCountryIsoForPhone`) was unsupported. The fix answers code 32 with an empty country string and answers the neighbouring data-state calls a normal app uses. With telephony off, the device reports no SIM and no data connection.

### 2. Organic Maps (`877010bda`)

`ILocationManager` code 59 was unsupported on the location-off node. The fix answers code 59 and the normal disabled-device calls: requests, listeners, GNSS, geocoder, last location, and removal. Location off is a normal phone state and must not crash an app.

### 3. Open Camera (`ea38b8080`)

`ICameraService` code 3 (API-1 connect) was unsupported. Without a camera module, the device has no camera. The fix answers API-1 connect like a camera-less device. Open Camera then passed after the C1 `RGBX_8888` fix.

### 4. Bluetooth QR and ruNNNpe (`6157c1565`)

Bluetooth QR crashed with an NPE in `BluetoothService` because no adapter was attached. The fix attaches the `hw.bluetooth` stub on first lookup. ruNNNpe sent an implicit `ACTION_REQUEST_ENABLE` with no activity. The fix answers it as the user declining. An explicit unresolved component still returns `START_NOT_FOUND`.

### 5. CO3 (`36fac0a86`)

The real exception was missing app data after a session relaunch: `serve` dropped parked app data when the relaunched session had no app data directory. The fix keeps parked data when the session path is absent or equal. CO3 works once and passed on the final rerun. The baseline `new100.json` also shows an intermittent headless foreground crash (`IllegalStateException: Tried to start task LibraryUpdate while in foreground`); see open points.

### 6. MainTask (`e9e767e41`, `62b45c9ac`)

AOSP `WindowManagerService.addWindow` ORs `ADD_FLAG_USE_BLAST` (8) into the result when `mUseBLAST` is true. ACOS answered `IWindowManager.useBLAST` true but omitted the add-result bit, so `ViewRootImpl.mUseBLASTAdapter` was false and every relayout replaced the `Surface` through the non-BLAST path. After the BLAST flag fix, the C1 compositor refused `RGBX_8888` (`HAL_PIXEL_FORMAT_RGBX_8888 = 2`) with `COMPOSITE_UNSUPPORTED_FORMAT`. The fix accepts `RGBX_8888` as opaque RGBA (alpha forced 255) in both composite and single-layer capture paths. Unit test: `rgbx8888_layers_are_opaque_rgba_for_capture_and_composite`.

### 7. NouTube

The first rerun failed with `PLACEHOLDER_CONTENT` because the stale `acos-webview` broker returned `BUILD_MISMATCH`. After building all five release programs together, NouTube passed twice. The old failure was intermittent WebView/frame timing; no product fault reproduced.

### 8. Resticopia

AOSP `Settings.java` enforces `@Readable(maxTargetSdk=31)` for `bluetooth_name`. The app targets SDK 34, so the read is refused. The emulator result is a settings-screen false positive. No product fix.

### 9. Photo Light Meter (`866aa3f2a`)

`NativeActivity.loadNativeCode` had no implementation. The fix registers `NativeActivity` and `InputQueue` natives in `LaunchMain.java`. The app then reaches native rendering and crashes with SIGFPE (`FPE_FLTINV`) at `divps` in SwiftShader `/vendor/lib64/vulkan.pastel.so` `sw::Renderer::draw+2749`. App ARM64 code at `libphotolightmeter_android.so` `0x5ab6c0/0x5ab6e4/0x5ab6f4` sets AArch64 FPCR trap bits `#0x700`. `libndk_translation.so` `Arm64WriteToFpcr` maps them to host MXCSR unmasked bits, trapping unused SIMD lanes. The emulator uses host GPU/separate EGL; ACOS uses in-process SwiftShader. The remaining fix needs a design boundary: reset or isolate host-native renderer FP state (for example save/restore MXCSR around SwiftShader draw, or run the renderer out of process). No product fix made.

### 10. Fluffy, PaperCraft, Open Surge

- **Fluffy:** ACOS `drain_permission_kills` sends SIGKILL with `MANAGE_EXTERNAL_STORAGE changed.`, matching emulator `ActivityManager: Killing ... (adj 700): MANAGE_EXTERNAL_STORAGE changed.`. The emulator runner counts works because Settings stays foreground. Android rule; no fix.
- **PaperCraft:** matches emulator (`launched`, no tappable targets, 7 nodes). Both-sides failure; no fix.
- **Open Surge (`0cd981513`):** manifest `configChanges="0x7a0"` lacks `CONFIG_SMALLEST_SCREEN_SIZE` (0x800). ACOS rotation change bits wrongly included `smallestScreenSize` and `screenLayout`, forcing `ActivityRelaunchItem` and `System.exit(0)`. AOSP `Configuration.diff` changes only `CONFIG_ORIENTATION | CONFIG_SCREEN_SIZE`. The fix removes the extra bits. Open Surge now renders and stays running (`launched`, no tappable targets, matching emulator).

### 11. Kreate (`d7e57c7ff`)

AOSP `ActivityManagerService` accepts an empty `ArraySet` action list for the protected broadcast check. ACOS had a `!filter.actions.is_empty()` guard that rejected the call with `SecurityException`. The fix removes the guard.

### BLAST dialog placement (`0cdd21b72`)

After the BLAST add-result fix, Breezy Weather and Material Files failed `BLANK_WEBVIEW` because the dialog layer composited at `(0, 0)` instead of frame `[28, 820]`. WMS published placement `x = 28 - 32 = -4`, `y = 820 - 32 = 788`, but BLAST adds `destinationFrame = [0, 0, 1088, 888]`. AOSP `RequestedLayerState::getTransform` ignores requested x/y when `destinationFrame` is non-empty. AOSP `WindowState` holds the container layer with WMS `setPosition`; the `WindowSurfaceController` BLAST layer is its child with `destinationFrame`. ACOS binds the BLAST surface directly, so the placement translation must prefix the layer transform. The fix adds `apply_parent_translation` in `capture_composite` when both `placement` and `destination_frame` are present. Unit test: `placement_translates_a_blast_destination_frame_layer`. Both apps now pass (`works`, 20 nodes, 2 taps each).

## Tests

Command:

```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
export ACOS_ALLOW_ART_SKIP=1
tools/guard/guarded.sh --mem 8G --time 1500 -- timeout 1500 \
  cargo test -p acos-services -p acos-wm -p acos-art -p acos-cli
```

Result on `0cdd21b72`: **3135 passed, 0 failed, 37 ignored**, 20 tests skipped by `SKIP SUMMARY` (environment-gated by `ACOS_ALLOW_ART_SKIP` or absent private reference app), 233 test result lines (230 test binaries plus 3 doc-test suites). No full run without `ACOS_ALLOW_ART_SKIP` because the private reference app is absent.

## Open points

1. **Photo Light Meter SwiftShader FPCR trap:** proven cause; needs a design change to isolate or reset host-native renderer FP state. Not fixed.
2. **CO3 intermittent headless foreground crash:** baseline `new100.json` `failed_attempts` has the same `IllegalStateException: Tried to start task LibraryUpdate while in foreground`, followed by `SQLiteCantOpenDatabaseException`. A warmup run also failed with the same foreground crash while the measured run passed. The final rerun passed. Not a regression from these commits; needs a separate fix if required.
3. **Resticopia:** Android `@Readable(maxTargetSdk=31)` rule; emulator works result is a settings-screen false positive.
4. **Fluffy:** permission kill matches emulator; runner counts emulator works because Settings stays foreground.
5. **PaperCraft:** matches emulator (`launched`, no tappable targets).
6. **NouTube:** intermittent WebView/frame timing; stale broker `BUILD_MISMATCH` occurs when only some programs are rebuilt. Build all five release programs together.
7. **Open Surge:** now `launched` (no tappable targets) matching emulator; not `works` per runner, but no crash.

## Commits

| Commit | Subject |
|---|---|
| `5c91f527a` | fix(telephony): answer network country and data state group |
| `877010bda` | fix(location): answer disabled-device ILocationManager calls |
| `ea38b8080` | fix(camera): answer API-1 connect like a camera-less device |
| `6157c1565` | fix(bluetooth): attach adapter on lookup and decline enable request |
| `36fac0a86` | fix(serve): keep parked app data when relaunching a session |
| `866aa3f2a` | fix(art): register NativeActivity and InputQueue natives |
| `d7e57c7ff` | fix(ams): accept empty receiver filter without export flag |
| `e9e767e41` | fix(wms): advertise the BLAST adapter in add result |
| `62b45c9ac` | fix(c1): accept RGBX_8888 layer buffers |
| `0cd981513` | fix(art): rotate without relaunching on unchanged smallest width |
| `0cdd21b72` | fix(c1): compose window placement with BLAST destination frame |

Nothing pushed.

# V012 limits: drag and drop, live wallpaper chooser, screen capture

| Item | Result | Evidence |
|---|---|---|
| 1. In-app drag and drop | Works for Views and RecyclerView | 4 scenarios pass: `drag-views`, `drag-views-negative`, `drag-recyclerview`, `drag-recyclerview-negative` |
| 2. Live wallpaper chooser | Chooser and real `WallpaperService.Engine` preview work; "Set" and "Back" return `RESULT_CANCELED` | Livepicker fixture and real Matrix Rain app run on release programs with the overlay v4 sysroot |
| 3. Screen capture (`MediaProjection`) | Consent dialog, token, Android 14 rules, and Session frame delivery to the app `Surface` work | 7 scenarios pass: `media-projection-{cancel,capture,encoder,no-callback,no-fgs,reuse,single-app}` |
| 3. Video recording encoder | Encoders exist; `MediaRecorder` video input-surface path aborts (no `IOmxStore`/OMX service) | Encoder probe and crash logs recorded below |
| Architecture change | None needed | Capture uses the existing guest camera frame-sink path |
| Required test suite | 3377 passed, 0 failed, 42 ignored across 258 test binaries/doc-test suites, `SKIP COUNT: 0` | `tools/art-runtime/test-crates.sh` on `acos-services`, `acos-wm`, `acos-art`, `acos-cli`, `acos-mcp` |
| Doc and contract tests | `docs` 1, `documentation_args` 4, `guide` 14, `modules_doc` 2 passed | Final run after all doc edits |
| Framework overlay tests | 5 tests pass with the real stock `framework.jar` | `ACOS_STOCK_FRAMEWORK_JAR` pointed at the stock jar |
| Set 2 sample apps | 15 / 15 works | Final release binaries and `art-v0120/sysroot` |
| Module count | 37 attachable modules, 38 total with `core` | `docs/MODULES.md` regenerated; `module_kit` assertion updated |

## 1. Drag and drop inside one app

### Cause
- `IWindowSession.performDrag` answered a null token, so `View.startDragAndDrop` returned false.
- The window manager had no drag state machine and did not send drag events to windows.
- Swipe gestures had no way to hold the pointer before moving, so an app long-press handler could not start a drag from the touch stream.

### Change
- `7732c1d5b`: Implement `performDrag`, `reportDropResult`, `cancelDragAndDrop`, `updateDragShadow`, and the drag token lifecycle (`crates/acos-services/src/wms.rs`, `window_session.rs`, `surface_client.rs`, `acos-wm/src/callbacks.rs`).
- Add the `hold_ms` option to swipe (`acos swipe --hold-ms`, `acos session swipe --hold-ms`, scenario `swipe.hold_ms`). The pointer goes down at `from`, holds for `hold_ms`, then moves to `to`. The held touch stream moves the drag.
- Dispatch `ACTION_DRAG_STARTED`, `LOCATION`, `ENTERED`, `EXITED`, `DROP`, and `ENDED` through `IWindow.dispatchDragEvent` with the local state and clip description. `ClipData` is sent only at `DROP`. `reportDropResult` sets the final result.
- Show the drag shadow surface in frames while the drag is active. `updateDragShadow` updates it.
- `DRAG_FLAG_GLOBAL` stays an honest unsupported acknowledgment with the soft note "DRAG_FLAG_GLOBAL across apps is not implemented; the drag stays in the source window". ACOS has no second app for a cross-app drag.
- Add fixtures `fixtures/apps/drag-views` and `fixtures/apps/drag-recyclerview`, plus the four scenarios under `scenarios/drag-*.yaml`.
- `ab93840fc`: A swipe hold that ends without a drag now reports an input error instead of silently succeeding.
- `81fbb5e22`: A drag that starts and then ends during the swipe hold keeps the held gesture valid. `wms.rs` tracks `drag_generation` and `last_drag_source`; `input_dispatch.rs` checks `drag_started_since`. This fixed `drag-views-negative`, where the fixture calls `cancelDragAndDrop` 350 ms after the drag starts during the hold.

### Evidence
- All 4 release-program scenario runs pass with `ACOS_ART_SYSROOT` set to the shared `art-v0120/sysroot`:
  - `drag-views`: positive Views drag; drop accepted, local state visible, drop result true.
  - `drag-views-negative`: rejected drop result false, blank drop not accepted, and `cancelDragAndDrop` ends the drag without a drop.
  - `drag-recyclerview`: long press starts a real drag on a RecyclerView row; moving the held touch stream drops on the gamma row; ClipData arrives at DROP; rows reorder to beta, gamma, alpha; `reportDropResult` true.
  - `drag-recyclerview-negative`: rejected drops return false; canceled drop ends with canceled result.
- Scenarios assert `AcosDrag` and `AcosRvDrag` logs, on-screen status text, and `assert_no_crash`.

### Open gaps
- `DRAG_FLAG_GLOBAL` between apps is not implemented. The drag remains in the source window with an honest soft note. This matches the brief because ACOS shows no second app.
- No multi-window cross-window drag test exists beyond the single-app cases.

## 2. Live wallpaper chooser

### Cause
- No activity answered `WallpaperManager.ACTION_LIVE_WALLPAPER_CHOOSER`, `ACTION_CHANGE_LIVE_WALLPAPER`, or `ACTION_SET_WALLPAPER`. The call raised `ActivityNotFoundException`.
- ACOS did not stage `com.android.wallpaper.livepicker`, which answers these intents on the API 34 image.

### Change
- `205510ff3`: Add the `system.wallpaper` (`real`) module (`crates/acos-services/src/modules/wallpaper.rs`). It stages the `com.android.wallpaper.livepicker` system app and publishes an honest `IWallpaperManager` node (query answers work; set operations stay `UNSUPPORTED_ANDROID_API`).
- Auto-attach `system.wallpaper` when the APK manifest declares `android.software.live_wallpaper` or the DEX references live wallpaper APIs. Explicit `system.wallpaper:real` also works.
- Add the livepicker fixture (`fixtures/apps/livepicker`) with:
  - `LiveWallpaperActivity`: lists installed live wallpaper services and answers back with `RESULT_CANCELED`.
  - `LiveWallpaperPreview`: binds the real `WallpaperService` from the chosen app, calls `attach` on `IWallpaperService`, handles `attachEngine`, `engineShown`, and engine visibility, and renders the real `SurfaceView` preview.
  - "Set" calls `setWallpaperComponent`. ACOS refuses it honestly; the fixture catches the failure, shows a toast, sets `RESULT_CANCELED`, and does not report a set wallpaper. "Back" returns `RESULT_CANCELED`.
- Add `fixtures/apps/wallpaper-probe` to request the chooser and report its result.
- Framework overlay v4: `tools/build/framework-overlay/PatchFramework.java` patches `Surface.lockHardwareCanvas()` to `Surface.lockCanvas(null)` so the live wallpaper preview can draw to the software window canvas. `tools/build/test_framework_overlay.py` covers the new patch.
- `92d55af35` merges `release/0.12.0` into this branch and preserves both the Surface overlay patch and the release branch's RenderNode replay patch.

### Evidence
- Part 2 fixture and real Matrix Rain run (`chooser-probe3` scenario, release binaries, sysroot with both overlay patches):
  - Chooser opens for `android.service.wallpaper.LIVE_WALLPAPER_CHOOSER` and lists `Matrix Rain` (`count=1 labels=Matrix Rain`).
  - Selecting Matrix Rain opens the preview: binds `app.matrixrain/.MatrixRainWallpaperService`, logs `preview attach requested`, `attachEngine display=0 engine=true`, and `engineShown component=app.matrixrain/.MatrixRainWallpaperService`.
  - Preview frame capture is 1,012,436 bytes and contains the live engine output.
  - Back from preview and chooser returns `result=0` (`RESULT_CANCELED`); the probe logs `chooser-result request=7 result=0`.
- Framework overlay tests: `python3 tools/build/test_framework_overlay.py` with `ACOS_STOCK_FRAMEWORK_JAR` set to the stock `framework.jar` ran 5 tests, all OK.
- `system.wallpaper` module is documented in `docs/AGENT_GUIDE.md`, `docs/MODULES.md`, and the explorer; module count updated to 38.

### Open gaps
- No wallpaper is persisted. "Set" and "Back" both return `RESULT_CANCELED`; `setWallpaperComponent` stays `UNSUPPORTED_ANDROID_API`. This is honest and does not report a set wallpaper that does not exist.
- The shared `art-v0120/sysroot` was built before overlay v4 (`surfacePatched=false`). The Part 2 preview evidence used a private sysroot with the branch's overlay patches. After this branch merges, rebuild the shared sysroot and boot image so `Surface.lockHardwareCanvas()` includes the patch for all sessions.
- The live wallpaper preview was verified with Matrix Rain; other live wallpapers that use different engine APIs were not swept.

## 3. Screen capture (`MediaProjection`)

### Cause
- `MediaProjectionManager.createScreenCaptureIntent()` resolved to `com.android.systemui.media.MediaProjectionPermissionActivity`, which did not exist in ACOS System UI, so it raised `ActivityNotFoundException`.
- ACOS had no `IMediaProjectionManager` service, no projection token, no Android 14 rule enforcement, and no path from Session frames to a `VirtualDisplay` surface.
- `ATMS` converted a null `Intent` activity result to an empty `Parcelable` on finish, so a canceled consent did not return null data.

### Change
- `38c07303a`: Add the `system.media-projection` (`real`) module and the `media_projection` service (`android.media.projection.IMediaProjectionManager`) in `crates/acos-services/src/projection.rs` and `modules/media_projection.rs`.
  - Create a real `IMediaProjection` binder token and return it through the consent activity result.
  - Enforce Android 14 rules: a foreground service of type `mediaProjection` (type 32) is required to start projection; `registerCallback` must run before `createVirtualDisplay`; a token is single-use (a second `createVirtualDisplay` stops the current projection and throws `REUSE_ERROR` `SecurityException`).
  - Auto-attach `system.media-projection` when the manifest declares `android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION` or the DEX references MediaProjection.
- `fa26100ef`: Add `com.android.systemui.media.MediaProjectionPermissionActivity` to the System UI fixture. The dialog uses Android 14 strings and layout: title "Start recording or casting with <app>?", the Android 14 warning text, `Entire screen` / `A single app`, `Start now`, and `Cancel`. `Start now` returns `RESULT_OK` with the token binder; `Cancel` returns `RESULT_CANCELED` with no data. `A single app` is refused honestly with `RESULT_CANCELED` because single-app capture is not implemented.
- `2a2e8a290`: Deliver the Session's composited frames to the `VirtualDisplay` surface through the existing guest camera frame-sink path, scaled to the requested size (`crates/acos-services/src/display.rs`, `projection.rs`). Add unit tests in `crates/acos-services/tests/media_projection_capture.rs`.
- `55bacfd56`: `atms.rs` keeps null activity result data null, so canceled consent returns `RESULT_CANCELED` with `data=null`.
- `88d29d16c`: Add the `fixtures/apps/media-projection-probe` fixture and the 7 `scenarios/media-projection-*.yaml` scenarios.

### Evidence
All 7 scenarios pass with release binaries and `art-v0120/sysroot`:
- `media-projection-capture`: consent dialog text and buttons match Android 14; the app starts a foreground service of type 32 (`service_ctl started_services` shows `service_type: 32`); `Start now` returns a real token; callback is registered before capture; `createVirtualDisplay` succeeds; the app Surface receives an 8x8 frame with pixel `#ff336699`; no crash.
- `media-projection-cancel`: `Cancel` returns `RESULT_CANCELED` with no data and no projection.
- `media-projection-no-fgs`: start without a `mediaProjection` foreground service fails with the Android 14 `SecurityException`.
- `media-projection-no-callback`: `createVirtualDisplay` before `registerCallback` fails with the Android 14 `IllegalStateException`.
- `media-projection-reuse`: a second `createVirtualDisplay` on the same token stops the current projection and throws the Android 14 `REUSE_ERROR` `SecurityException`.
- `media-projection-single-app`: choosing `A single app` returns `RESULT_CANCELED`; no fake capture.
- `media-projection-encoder`: `MediaCodecList` reports 54 codecs and `MediaCodec.createEncoderByType` succeeds for all probed video MIME types.

### Encoder finding for video recording
- Encoders are present. `MediaCodecList` reports 54 codecs. `MediaCodec.createEncoderByType` succeeds for:
  - `video/avc` -> `c2.android.avc.encoder`
  - `video/hevc` -> `c2.android.hevc.encoder`
  - `video/mp4v-es` -> `c2.android.mpeg4.encoder`
  - `video/3gpp` -> `c2.android.h263.encoder`
  - `video/x-vnd.on2.vp8` -> `c2.android.vp8.encoder`
  - `video/x-vnd.on2.vp9` -> `c2.android.vp9.encoder`
- `MediaRecorder` video recording is not supported. The video input-surface path aborts the guest with SIGABRT in `CodecLooper`: `std::__1::__throw_bad_weak_ptr` in `libcodec2_hidl@1.2.so` through `Component::asInputSink` / `connectToInputSurface` / `CCodec::createInputSurface`. Logs include `MediaRecorderService: OMX service is not available` and `OmxInfoBuilder: Cannot find an IOmxStore service.`
- The missing piece is the MediaRecorder/OMX/`IOmxStore` service, not a codec name.
- The `media-projection-encoder` scenario skips the `mediarecorder` probe (`ENCODER mediarecorder skipped`), and the crash is documented in `docs/AGENT_GUIDE.md`.

### Open gaps
- Video recording through `MediaRecorder` stays unsupported until a MediaRecorder/OMX/`IOmxStore` service exists.
- Single-app capture is not implemented. The dialog offers `A single app`, but that choice returns `RESULT_CANCELED` without a fake capture.
- `IVirtualDisplayCallback` proxy `onPaused`, `onResumed`, and `onStopped` are not dispatched by `DisplayService`. The brief does not require them.
- Exact auth strings for `getProjection` and `setUserReviewGrantedConsentResult` were not independently checked against `PermissionEnforcer`; the current strings are `"Requires MANAGE_MEDIA_PROJECTION to get projection"` and `"Requires MANAGE_MEDIA_PROJECTION to set review granted consent result."`
- `requestConsentForInvalidProjection` and `setUserReviewGrantedConsentResult` log and record only; there is no re-consent UI for targetSdk < 34.

## Merge and documentation

- `92d55af35` merges `release/0.12.0` into `v0120/limits-a`. The merge kept both framework overlay patches (RenderNode replay and `Surface.lockHardwareCanvas`).
- `docs/MODULES.md` is regenerated from `ModuleRegistry::standard()`.
- Module counts are updated to 37 attachable modules and 38 total in `AGENTS.md`, `README.md`, `docs/DEV_WORKFLOW.md`, `docs/README.md`, `docs/MODULES.md`, `docs/internals/{overview,decisions,glossary}.md`, and `docs/explorer/{TODO.md,explorer.html}`.
- `docs/explorer/explorer.html` JSON is valid and all 212 `repo_refs` paths exist.

## Verification

- Required suite: `tools/art-runtime/test-crates.sh v012final -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp --no-fail-fast` with `ACOS_ART_SYSROOT`, `ACOS_RUNTIME_DIR`, and `ACOS_HOME` unset: exit 0, **3377 passed, 0 failed, 42 ignored across 258 test binaries/doc-test suites, `SKIP COUNT: 0`**.
- Doc and contract tests:
  - `cargo test -p acos-mcp --test docs --test guide --test documentation_args`
  - `cargo test -p acos-services --test modules_doc`
  - Result: `docs` 1 passed, `documentation_args` 4 passed, `guide` 14 passed, `modules_doc` 2 passed.
- Framework overlay tests: 5 passed with the stock `framework.jar`.
- Release programs: all five release bins (`acos-art`, `acos-cli`, `acos-mcp`, `acos-netd`, `acos-webview`) built together after the final source changes.
- Part 1 scenarios: 4 / 4 pass.
- Part 2 run: chooser + Matrix Rain preview pass with the sysroot that has both overlay patches.
- Part 3 scenarios: 7 / 7 pass.
- Set 2 sample apps: 15 / 15 works, 0 retries, 0 hangs, 0 skips:
  - GymLoga 1.2, Truvark 2.1.0, SoundTree Recorder 0.10.28, JelloDog Chat 1.2.5, Since Us 3.10.2, BabakPlayer 15, NerdCalci 4.9.8, Osmosis 1.6.0, Belarusian for AnySoftKeyboard 5.1.6158, Closet-Archive 1.2.0, aFreeRDP 3.34.1, Grove 0.8.4, Eve Game Tracker 0.1.1, Transportr - Public Transit 2.2.7, TEA Kids 1.1.17.

## Commits since `release/0.12.0`

- `7732c1d5b` feat: implement in-app drag and drop for ART sessions
- `ab93840fc` fix(input): report when swipe hold ends without a move
- `205510ff3` feat: add live wallpaper chooser and engine preview
- `38c07303a` feat(media-projection): add IMediaProjectionManager service and tokens
- `fa26100ef` feat(media-projection): add Android 14 consent activity to System UI
- `2a2e8a290` feat(media-projection): deliver session frames to projection virtual display surfaces
- `55bacfd56` fix(atms): keep null activity result data null
- `88d29d16c` test(media-projection): add probe fixture and ART scenarios
- `92d55af35` Merge branch 'release/0.12.0' into v0120/limits-a
- `81fbb5e22` fix(input): keep a drag that starts during a swipe hold valid
- `da05f76f8` docs: record 38 modules and auto-attach limits
- This report commit: `docs: add V012 limits report`

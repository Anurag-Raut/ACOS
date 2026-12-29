# V012 CTS fixes, round 2

Status at 2026-12-28 11:20 IST: work paused before the full module campaign ended. Background CTS runs for widget, graphics and os were stopped at 11:18 IST. Scratch results remain in `.cache/cts/runs/` for continuation at 15:31 IST.

## Summary

| Item | Status |
|---|---|
| Review finding A.1 `IAccountManager` | Done, committed `6dc9eaf96`. |
| Review finding A.2 silent input/activity answers | Done, committed `d6202a619`. |
| Review finding A.3 enter-animation callback order | Done, committed `407f200e3`; fixture completed in `38b94e1c3`. |
| `CtsWebkitTestCases` full module | 277 pass, 8 fail, 6 ignored of 291 (finished). Two of the 8 failures passed alone when the shared broker was not under parallel load. |
| `CtsGraphicsTestCases` full module | Partial: 2877 pass, 30 fail, 25 assumption_failed, 2 ignored of 2934 reported (3198 listed). Run stopped. |
| `CtsWidgetTestCases` full module | Partial: 821 pass, 50 fail, 1 assumption_failed of 872 reported (3195 listed). Run stopped. |
| `CtsOsTestCases` full module | Partial: 498 pass, 94 fail, 2 assumption_failed of 594 reported (856 listed). Run stopped. |
| `CtsAppTestCases` | Not completed. The package run stalled at `ActivityManagerTest#testGetUidProcessState_checkAccess` after 106 tests. Class-batched runs are still needed. |
| `CtsContentTestCases` | Not completed. The package run stalled at `AccountAccessSameCertTest#testAccountAccess_sameCertAsAuthenticatorCanSeeAccount`. Class-batched runs are still needed. |
| `CtsViewTestCases` | Not rerun in round 2. Round 1 ended in a crash at `TextureViewCameraTest` after 282 of 977 tests. |
| Required Cargo and doc tests | Not run after round 2 changes. |
| Display refresh-rate settings | Source fix and unit test added in `crates/acos-services/src/display.rs`; CTS effect not measured yet. |

## Review findings and fixes

### A.1 `IAccountManager` state and authenticator rules

Commit: `6dc9eaf96 feat: implement IAccountManager state and authenticator flows`.

- Added stateful account storage in `crates/acos-services/src/account.rs` (3937 lines added) with authenticator-type checks from package metadata, duplicate refusal, user-data and auth-token storage, renames, package-scoped queries, features, authenticator callbacks with `KEY_INTENT`, account update listeners, broadcasts, visibility rules, and persistence in the Session.
- Added fixture app `fixtures/apps/account-probe/` with `ProbeAuthenticator` and `ProbeAuthenticatorService`, positive scenario `scenarios/account-probe.yaml`, negative scenario `scenarios/negative/account-probe-wrong.yaml`, and build entries.
- Updated `crates/acos-services/src/host.rs`, `extras.rs`, `codec.rs`, `parcelable.rs`, `registry.rs`, `crates/acos-art/src/launch.rs`, and `crates/acos-binder-peer/src/peer.rs`.

### A.2 Silent input and activity-client answers

Commit: `d6202a619 feat: match input and activity client controller behavior`.

- Implemented Android-visible results for `IActivityClientController` and `IInputManager` calls in `atms.rs`, `misc.rs`, `input_channel.rs`, `input_dispatch.rs`, and `ams.rs`, including callback completion, lock-task state agreement, permission checks, and soft `UNSUPPORTED_ANDROID_API` notes for calls left without effect.
- Added round-2 tests in `crates/acos-services/tests/cts_round2.rs`.

### A.3 Enter-animation callback order

Commit: `407f200e3 fix: gate enter animation complete on resume and first draw`.

- `scheduleEnterAnimationComplete` now waits for resume and the first draw in Android order, including a start that is still drawing.
- Added coverage in `crates/acos-services/tests/cts_round2.rs` and `window_session_api34.rs`.
- Follow-up `38b94e1c3 test: complete activity record fixture for windowing fields` fixed the test fixture.

## WebKit follow-up work

Commits on `v0120/cts-fixes2` above the merge of `release/0.12.0`:

- `6deacaf90 fix(webview): complete provider APIs, zoom, focus, find and download support`.
- `62d3a9c0f fix(webview): order navigation after earlier frame pulls`.
- `15ac5c337 fix(webview): share sessions across processes, isolate data dirs, and unblock workers with cookies off`.

Round-2 WebKit changes:

- Shared one broker Session across multiple provider connections. Data-directory suffixes isolate cookie contexts. Alternate suffixes reject duplicates with `BAD_REQUEST`.
- Service-worker cookie-off handling attaches the worker, enables request/response Fetch interception, strips `Set-Cookie`, clears the store, and restores cookies when enabled.
- Provider APK regenerated from `tools/build/gen-webview-provider.py` (139667 bytes).

WebKit full-module result (`r2-wk-module3`, finished in 171.45 s): 291 tests reported; 277 passed, 8 failed, 6 ignored.

The 8 failures:

- `GeolocationTest`: 5 failures. Tests call `LocationManager.addTestProvider`/`setTestProviderEnabled`; the location module refuses these calls. An earlier experiment that added those calls made `GeolocationTest` hang, and was reverted.
- `WebSettingsTest#testAllowMixedMode`: load completion timeout at `WebSettingsTest.java:1090` (`mLoaded=false, mNewPicture=true, mProgress=0`).
- `ServiceWorkerClientTest#testServiceWorkerClientInterceptCallback`: passed in isolated class run `r2-wk-sw-cookie` (16/16 pass with `CookieManagerTest`), failed during the parallel full run (`JS could not register Service Worker`).
- `WebViewTest#testStopLoading`: passed in `r2-wk-target3`, failed during the parallel full run at `WebViewTest.java:530`.

Open WebKit suspects: parallel-load timing for the last two failures, geolocation test-provider plus WebView bridge completion, and mixed-mode completion after insecure subresources.

## Partial module results

These counts are partial. They are not module totals.

| Module | Listed tests | Reported | Pass | Fail/error | Ignored | Assumption failed | Stop point |
|---|---:|---:|---:|---:|---:|---:|---|
| `CtsWidgetTestCases` | 3195 | 872 | 821 | 50 | 0 | 1 | stopped during `ProgressBarTest` |
| `CtsGraphicsTestCases` | 3198 | 2934 | 2877 | 30 | 2 | 25 | stopped during `SystemPaletteTest` |
| `CtsOsTestCases` | 856 | 594 | 498 | 94 | 0 | 2 | stopped during `RemoteCallbackListTest` |

Frequent failure groups seen in these partial runs:

- Widget: 14 `NumberPickerTest` failures caused by missing native `android.window.WindowInfosListener.nativeGetFinalizer`; 10 `HorizontalScrollViewTest`, 10 `ListViewTest`, 8 `ListPopupWindowTest`, 5 `ProgressBarTest` activity-launch timeout, 2 `PopupMenuTest`, 1 `EditTextTest`.
- Graphics: 16 frame-rate API failures (`FrameRateOverrideTest` 7, `SetFrameRateTest` 6, `MatchContentFrameRateTest` 3) caused by unsupported `IDisplayManager` code 49/51; 11 `SystemPaletteTest`; 1 `AnimatorLeakTest`; 1 `BitmapTest`; 1 `OpenGlEsDeqpLevelTest`.
- OS: 18 `PerformanceHintManagerTest`, 15 `ParcelFileDescriptorProcessTest`, 7 `HwBinderTest`, 7 `MemoryFileTest`, 6 `FileObserverTest`, 5 `CrossProcessExceptionTest`, 5 `EnvironmentTest`, 5 `FileAccessPermissionTest`, 4 `BinderTest`, 4 `PowerManagerTest`, 4 `ProcessTest`, 3 `BuildVersionTest`.

The latest uncommitted fix before this pause adds stateful answers for `IDisplayManager` methods `setShouldAlwaysRespectAppRequestedMode` (code 49), `shouldAlwaysRespectAppRequestedMode` (50), `setRefreshRateSwitchingType` (51), and `getRefreshRateSwitchingType` (52), with a unit test in `crates/acos-services/src/display.rs`. It was tested with `cargo test -p acos-services --lib display_refresh_setting_tests` (1 passed). The CTS class rerun has not been run.

## Still open and next work

1. Rebuild all six programs and restart the shared broker after the `display.rs` change.
2. Run graphics class group `FrameRateOverrideTest`, `SetFrameRateTest`, `MatchContentFrameRateTest` and verify whether the new `IDisplayManager` state removes the 16 failures.
3. Run complete modules by class or small class batches for app (74 classes, 639 tests), content (44 classes, 785 tests), view (82 classes, 977 tests), widget (129 classes, 3195 tests), graphics (99 classes, 3198 tests), and os (76 classes, 856 tests). Exclude or isolate crashing/hanging classes (`TextureViewCameraTest`, `AccountAccessSameCertTest`, `ActivityManagerTest#testGetUidProcessState_checkAccess`, sync-adapter tests).
4. Compare class by class with the emulator results in `.cache/cts/emulator/` of the shared apps worktree, counting only reported results.
5. Fix high-frequency normal-app causes. Current candidates: `WindowInfosListener` native registration (widget `NumberPickerTest` and related tests), `PerformanceHintManagerTest` and file/process failures in os, content resolver failures, view input/scroll failures.
6. Rerun the full WebKit module alone to separate parallel-load flakes from real failures.
7. Run the required Cargo suite and documentation tests:
   - `ACOS_ALLOW_ART_SKIP=1 cargo test --no-fail-fast -p acos-apk -p acos-services -p acos-wm -p acos-art -p acos-cli -p acos-mcp`
   - `cargo test -p acos-mcp --test docs --test guide --test documentation_args`
   - `cargo test -p acos-services --test modules_doc`
8. After the final module runs, delete `.cache/cts/` and `.cache/dexdump-tmp/` scratch, verify `python3 tools/build/gen-webview-provider.py --check`, rewrite this report with final numbers, and commit locally. Do not push.

Known open items carried into the next session:

- `EventLog` reading (`/dev/socket/logdr`) is still absent.
- `FrameMetricsListenerTest`, `PointerCaptureTest`, `KeyCharacterMapTest`, and `SystemGestureExclusionRectsTest` remain unverified in round 2.
- `TextureViewCameraTest` can end the process.
- Sync adapter runs and content providers in another process are not verified; `AccountAccessSameCertTest` stalls and `IContentService.sync` lacks a `SyncRequest` codec.
- `WebSettingsTest#testAllowMixedMode` still times out.
- Geolocation test-provider calls and the WebView geolocation bridge remain open.
- Cargo and documentation tests have not been rerun for round 2 yet.

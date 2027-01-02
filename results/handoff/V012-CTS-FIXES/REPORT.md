# V012 CTS fixes, round 2

Status at 2026-12-29 11:04 IST: class-batched module runs finished for `os`, `graphics`, `webkit`, `widget`, `content` and `app`. Worktree `wt-v012-ime`, branch `v0120/cts-fixes2`, no push.

## Summary

| Module | ACOS result | Emulator baseline | Notes |
|---|---|---|---|
| `CtsOsTestCases` | 791 passed, 22 failed, 40 assumption_failed, 3 ignored (856 tests, 76 classes) | 840 passed, 16 failed, 29 assumption_failed, 3 ignored (888 tests) | Emulator runs 64 VibratorTest cases (2 vibrators); ACOS exposes 1 vibrator (32 tests). Common parity failures listed below. |
| `CtsGraphicsTestCases` | 3031 passed, 18 failed, 12 assumption_failed, 3 no_result, 2 ignored (3066 reported; 99 classes) | 3250 passed, 3 failed, 11 assumption_failed, 2 ignored (3266 tests) | Incomplete: `SystemPaletteTest` timed out (12 of 210 reported), `MatchContentFrameRateTest` crashed (1 of 3), `SetFrameRateTest` crashed (1 of 6). |
| `CtsWidgetTestCases` | 2827 passed, 216 failed, 3 no_result, 1 assumption_failed (3047 tests, 129 classes) | 102 passed, 1 running (103 tests; incomplete baseline) | Emulator baseline was cut off after 9 classes; ACOS covers all 129 classes. Three classes reached the 180 s class timeout. |
| `CtsContentTestCases` | 694 passed, 81 failed, 3 no_result, 1 assumption_failed (779 tests, 44 classes) | 203 passed, 2 failed, 1 running (206 tests; incomplete baseline) | Emulator baseline was cut off in `ContentResolverSyncTestCase`; ACOS covers all 44 classes. |
| `CtsAppTestCases` | 369 passed, 183 failed, 22 ignored, 4 no_result, 2 assumption_failed (580 tests, 74 classes) | 72 passed, 7 failed, 6 ignored, 1 running (86 tests; incomplete baseline) | Emulator baseline was cut off; ACOS covers all 74 classes. |
| `CtsWebkitTestCases` | 279 passed, 6 failed, 6 ignored (291 tests, 28 classes) | 283 passed, 2 failed, 6 ignored (291 tests) | Full module, current provider (`webkit-4`). |
| Accounts | Covered by `content` account tests; no separate `accounts` module or baseline in this environment | — | `AccountAccessSameCertTest` produced `no_result` (timeout) in a single-class run; other account tests were not isolated here. |
| Required Cargo suite | 283 test blocks completed; 10 failing blocks listed below | — | Exact failing tests below. New/updated Binder and AMS tests passed individually. |
| Documentation and generated checks | Passed | — | `acos-mcp` `docs` 1, `documentation_args` 4, `guide` 14; `acos-services` `modules_doc` 2; `gen-webview-provider.py --check` rc 0. |
| WebView API scenario and load test | Scenario pass; 10/10 copies pass with 6 concurrent | — | `webview-api` with updated provider and scenario. |

## Changes committed in this session

Base branch merge: `3e68f9d01 Merge branch 'release/0.12.0' into v0120/cts-fixes2`.

OS and runtime fixes after the merge:

- `ba4dc2c7b fix(os): hide /data/app listing and expose empty /system/app` — guest-visible `/data/app` listing stays hidden and `/system/app` is empty through the virtual filesystem view.
- `8e8695c98 fix(os): report virtual thread priority set by guest` — `artshim` records and reports the guest-set thread priority for virtual threads.
- `3b1cfebbb fix(os): signal guest processes through the session peer` — process signaling routes through the session peer instead of direct host signals.
- `d1d2627bb fix(os): answer dump transactions and relay status replies` — dump transactions receive structured answers and peer status replies are relayed as status replies.
- `48165ebc0 fix(os): only filter unexported activities for package-less intents` — non-exported activity filtering now matches AOSP `filterNonExportedComponents`: explicit `intent.package` skips the filter, and filtered-empty matches reach the structured unresolved-intent path instead of silently resolving.

WebKit follow-up, commit `f6d779716 fix(webview): restore saved documents, keep storage after delete, wait for fresh pictures`:

- `capturePicture()` drains the queued JavaScript executor and waits for a compositor frame newer than the request before drawing `mFrame`; `setFrame` and frame completion notify the frame lock. A 10-copy run with 6 concurrent runs passes 10/10.
- `WebStorage`/`WebStorage.deleteAllData()` snapshots live renderer `localStorage` before the CDP clear and restores it so a direct `localStorage.getItem('k')` answers `"v"` like the emulator. Scenario assertion changed to `storage "v"`.
- `saveState`/`restoreState` store the original `loadDataWithBaseURL` document (base URL, MIME, encoding, payload) with each history entry and restore it through the provider's own data URL with `replaceHistory`; history navigation to a restored saved entry also uses the saved document instead of `shouldInterceptRequest`. Scenario assertions changed to the emulator answers `restored 1 Third 2/3` and `restored 2 Second 1/3`.
- `historyState()` retries a transient/missing engine history answer (and `Page.getNavigationHistory` lag after `navigation.finished`) for up to 1.2 s so `copyBackForwardList()` returns the finished page under parallel load.

## Module failure detail (ACOS)

### OS (`os-2`)

22 failures in 856 tests. Failures that also fail on the emulator baseline (`os`):

- `FileObserverTest` 6, `BinderTest` 3, `RequiredComponentsTest` 2, `FileAccessPermissionTest` 2, `FileObserverLegacyPathTest` 1 (14 tests).

ACOS-only failures:

- `EnvironmentTest#testHidePid2`, `EnvironmentTest#testHidePid2_direct` 2 (proc hidepid policy inside the sandbox).
- `SeccompTest#testIsolatedServicePolicy`, `SeccompTest#testViolateIsolatedServicePolicy` 2 (isolated service seccomp policy).
- `HwBinderTest#testHwBinder` 1 (no `/dev/hwbinder`/HIDL service manager).
- `PerformanceHintManagerTest#testSetThreads` 1.
- `ParcelFileDescriptorProcessTest#testSocketDeathBeforeClose` 1.
- `StrictModeTest#testNonSdkApiUsage` 1 (no hidden-API enforcement).

The emulator baseline additionally fails `BuildVersionTest#testBuildFingerprint` and `StrictModeTest#testNoCleartextHttpTrafficAllowed` (ACOS passes both). `StrictModeTest` gives 46 passed, 1 ignored, 1 failed on ACOS (emulator 46 passed, 1 ignored, 1 cleartext failure).

### Graphics (`graphics-2`)

- `FrameRateOverrideTest` 7 (`testAppDisplayModeGetRefreshRateDisplayModeReturnsPhysicalRefreshRateEnabled`, `testGlobalBackpressure`, `testGlobalDisplayGetRefreshRate`, `testAppDisplayGetRefreshRate`, `testAppChoreographer`, `testGlobalDisplayModeGetRefreshRateDisplayModeReturnsPhysicalRefreshRateEnabled`, `testGlobalChoreographer`).
- `SystemPaletteTest` 5 failed + 1 no_result from timeout (only 12 of 210 tests reported).
- `BitmapTest` 3 (`testWrappedHardwareBufferBitmapNotLeaking`, `testDrawingHardwareBitmapNotLeaking`, `testHardwareBitmapNotLeaking`).
- `MatchContentFrameRateTest#testMatchContentFramerate_Always` 1 crashed/no_result; `SetFrameRateTest#testClearFrameRate` 1 crashed/no_result.
- `OpenGlEsDeqpLevelTest#testOpenGlEsDeqpLevel` 1; `VulkanDeqpLevelTest#testVulkanDeqpLevel` 1; `TypefaceTest#testSharedMemoryReadonly` 1.

Emulator baseline only fails 3 `VulkanFeaturesTest` cases; those pass on ACOS.

### Widget (`widget-2` + `widget-4`)

216 failed and 3 `no_result` in 3047 tests. Largest failure groups:

- `RemoteViewsTest` 86; `ToastTest` 26; `TextViewTest` 18 failed + 1 `no_result` (class timeout); `NumberPickerTest` 14; `ListViewTest` 11; `HorizontalScrollViewTest` 10; `ScrollViewTest` 10; `ListPopupWindowTest` 8; `TextViewFontScalingTest` 8.
- `ProgressBarTest` 3 failed + 1 `no_result` (class timeout); `LayoutDirectionTest` 3; `PopupMenuTest` 2; `ImageViewTest` 2; `SeekBarTest` 2; `TextClockTest` 2; `WidgetAttributeTest` 2; `ToolbarTest` 2.
- One failure each: `EditTextTest`, `SearchView_CursorTest`, `TextViewFadingEdgeTest`, `GridViewTest`, `TabWidgetTest`, `PopupWindowTest` (`null` method), `RelativeLayout_LayoutParamsTest`.
- `VideoViewTest` 1 `no_result` (class timeout, `testAudioAttributes`); `TextViewTest#testSmartSelection_dragSelection` was the `no_result` from its timeout.
- The timed-out `ProgressBarTest`, `TextViewTest` and `VideoViewTest` classes therefore report fewer tests than a full run.

### Content (`content-2` + `content-4`)

81 failed and 3 `no_result` in 779 tests:

- `ContentResolverTest` 46 (`testContentResolverCaching`, `testCrashOnLaunch`, `testCrashingOpenAssetFileDescriptor`, `testCrashingOpenTypedAssetFileDescriptor`, `testCrashingQuery`, `testDelete`, `testEncodeDecode`, `testGetType`, `testGetTypeAnonymous`, `testGetTypeInfo`, and others).
- `AvailableIntentsTest` 31 (`testAddNetworksIntent`, `testAlarmClockDismissAlarm`, `testAlarmClockSetAlarm`, `testAlarmClockSetTimer`, `testAlarmClockShowAlarms`, `testAlarmClockShowTimers`, `testAlarmClockSnoozeAlarm`, `testCalendarAddAppointment`, `testCreateDocument`, `testGetContentAny`, and others).
- `ContentResolverSyncTestCase` 2 failed + 1 `no_result` (class timeout): `testCallMultipleAccounts`, `testCancelSync`, `testRequestSync`.
- `ClipboardManagerTest` 2 failed: `testPrimaryClipNotAvailableWithoutFocus`, `testReadInBackgroundRequiresPermission`.
- `AccountAccessSameCertTest#testAccountAccess_sameCertAsAuthenticatorCanSeeAccount` 1 `no_result` (class timeout).
- `DeferSyncTest#deferSyncAndMakeSyncable` 1 `no_result` (class timeout).
- The emulator baseline fails `ContentProviderTest#createContentUriForUser_returnsCorrectUri` (ACOS passes this class) and `ContentResolverSyncTestCase#testCancelSync` (ACOS also fails it).

### App (`app-2` + `app-4`)

183 failed and 4 `no_result` in 580 tests:

- `UiModeManagerTest` 49; `ServiceTest` 21; `DownloadManagerTest` 19; `CloseSystemDialogsTest` 17; `ActivityManagerProcessStateTest` 9 failed + 1 `no_result` (class timeout); `ActivityManagerTest` 8 failed + 1 `no_result` (class timeout).
- `ActivityManagerFgsBgStartTest` 7 failed + 1 `no_result` (class timeout); `StatusBarManagerTest` 7; `InstrumentationTest` 6; `AttributionTagsTest` 5; `TaskDescriptionTest` 5; `RequestTileServiceAddTest` 5; `UpdateMediaTapToTransferSenderDisplayTest` 5; `AppTaskTests` 4.
- `ActivityManagerFgsDelegateTest` 3; `NearbyMediaDevicesProviderTest` 3; `SearchManagerTest` 3.
- One failure each: `BadProviderTest#testExitOnCreate`, `ActivityKeyboardShortcutsTest#testRequestShowKeyboardShortcuts`, `DialogTest#testTouchEvent`, `KeyguardManagerTest#testPrivateNotificationsAllowed`, `ManageFsiTest#testManageAppUseFsiIntent_ResolvesToActivity`, `DisplayTest#testRotation`, `UpdateMediaTapToTransferReceiverDisplayTest#noPermission_throwsSecurityException`.
- `BroadcastOptionsTest#testRequireCompatChange_disabled_failure` 1 `no_result` (class timeout).
- The timed-out classes (`ActivityManagerProcessStateTest`, `ActivityManagerTest`, `BroadcastOptionsTest`, `ActivityManagerFgsBgStartTest`) report fewer tests than a full run; their listed failures include the tests that finished before the 180 s limit.

### WebKit (`webkit-4`)

6 failures: `GeolocationTest` 5 (`testSimpleGeolocationRequestReject`, `testGeolocationRequestDeniedOnInsecureOrigin`, `testSimpleGeolocationRequestAcceptAlways`, `testGeolocationPermissions`, `testSimpleGeolocationRequestAcceptOnce`) due to missing location test-provider support, and `WebSettingsTest#testAllowMixedMode` 1 load-completion timeout. Emulator fails 2 geolocation tests. All other 279 tests pass, including `WebViewTest` 77/77, `WebSettingsTest` 50/51, `WebViewSslTest` 15/15.

## Required tests

Full Cargo suite command run:

```bash
ACOS_ALLOW_ART_SKIP=1 cargo test --no-fail-fast -p acos-apk -p acos-services -p acos-binder-peer -p acos-art -p acos-wm -p acos-cli -p acos-mcp
```

283 test result blocks ran. 10 blocks failed:

- `acos-art --test cam_sink_native`: 3 failed, native harness build errors from missing `fcntl`/`SYS_tgkill` declarations in the generated C slice.
- `acos-services` lib: `modules::jobs::tests::fire_oneshot_repeating_and_alarm_clock_with_early_by_ms_and_extra_alarm_count`, `ams::tests::host_broadcast_from_reports_actual_queued_deliveries`.
- `acos-services --test activity_launch_flags`: `a_refused_start_does_not_adopt_its_caller`, `unsupported_start_flags_are_refused_before_mutation`.
- `acos-services --test binder_refs`: `a_registered_broadcast_receiver_is_referenced_until_unregister` (permission denial for `registerReceiver` user -2).
- `acos-services --test keystore_owner`: `explicit_oaep_parameters_are_forwarded_and_validated`, `rsa_and_ec_signing_and_rsa_cipher_operations_match_reference`.
- `acos-services --test my_memory_state`: 4 tests (`an_unknown_pid_gets_the_untouched_out_parameter`, `a_backgrounded_process_is_cached_and_not_focused`, `get_running_app_processes_reports_the_live_process`, `a_process_without_activities_is_cached_empty`).
- `acos-services --test opaque_extras`: `a_styled_element_and_an_impossible_count_are_refused`.
- `acos-services --test parcelable`: `zero_span_char_sequence_and_partial_size_configuration_buckets_decode`.
- `acos-services --test w28_intent_filter`: 3 tests (same `registerReceiver` user -2 permission denial).
- `acos-services --test widgets_module`: `configure_result_sets_configured_and_cancel_deletes_widget`.

Targeted tests passed:

- `cargo test -p acos-services --lib implicit_intent_filters` — 1 passed.
- `cargo test -p acos-services --test dump_transaction` — 1 passed.
- `cargo test -p acos-binder-peer --test mproc3_foreign` — 17 passed.
- Doc tests: `acos-mcp --test docs` 1, `--test documentation_args` 4, `--test guide` 14; `acos-services --test modules_doc` 2. All passed.
- `python3 tools/build/gen-webview-provider.py --check` — rc 0.
- `webview-api` scenario: pass; 10-copy load test with 6 concurrent processes: 10 passed.

## Open points

- `os`: remaining 22 failures are mostly parity or sandbox policy gaps (hidepid, isolated seccomp, HwBinder, hidden-API enforcement, PerformanceHintManager thread limits, PFD socket death).
- `graphics`: hardware bitmap leaks, frame-rate override/match-content/set-frame-rate APIs, SystemPalette timeout, DEQP level checks, Typeface shared memory. `SystemPaletteTest` needs a longer timeout or class splitting; `MatchContentFrameRateTest`/`SetFrameRateTest` crashed in the class runner.
- `widget`/`content`/`app`: see failure groups above; emulator baselines for these three modules are incomplete. Several ACOS classes hit the 180 s class timeout (widget 3, content 3, app 4); those classes report partial test counts and `no_result`.
- WebKit: geolocation test provider and mixed-mode load completion remain open. `WebKit` scenario and load test pass on the updated provider.
- Full Cargo suite: the 10 failing blocks above remain; `cam_sink_native` is a native C compile-harness failure, and the lib/services test failures are recorded exactly above.

## Scratch cleanup

Run scratch created for this round under `.cache/cts/runs/` (`os-2`, `graphics-2`, `widget-2..5`, `content-2..5`, `app-2..5`, `webkit-2..4`), the required-test output files, and temporary files under `/tmp/opencode` created for this round were removed before handoff. No push was performed.

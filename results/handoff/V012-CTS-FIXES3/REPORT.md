# V012 CTS fixes 3

## Summary

| Item | Status | Evidence |
|---|---|---|
| 1. `IActivityManager.forceStopPackage` | Done | Commit `e3ce98d01`; `cargo test -p acos-services --test force_stop_package` 3/3 pass; `am force-stop` uses the service. |
| 2. `IAppOpsService` modes and `cmd appops` | Done | Commit `1527b4cc4`; `appops_checks` 14, `appops_direct_notes` 10, `appops_proxy_notes` 14, `media_volume_modes` 6, permissions module 4 pass. |
| 3. `IPackageInstaller` sessions | Design only | Package model can add/remove packages at runtime (`install_extra_package_from_apks_as`, `remove_package`, `pm install/uninstall`), but session API is not implemented. Design and cost below. |
| 4. Display refresh switching and preferred mode | Done (unit), CTS rerun timed out | Commit `166b43930`; `display_mode_settings` 3/3 pass. ACOS rerun of `DisplayRefreshRateTest` with `CtsViewTestCases` timed out at 60 s with `no_result` (not a pass). |
| 5. `AnimatorLeakTest#testPauseResume` | Done | Commit `1842259c2`; ACOS `AnimatorLeakTest` 2/2 pass (`testPauseDisablement`, `testPauseResume`). |
| 6. `dumpsys activity --proto` / `dumpsys window --proto` | Not done | Open point. No invented values were added. |
| 7. `ActivityManager*` app module classes | Partial (7-class subset) | Commit `d6f046984` (code); ACOS 7-class subset after fixes: 14 pass, 3 fail, 4 ignored of 21. Emulator same 7 classes: 16 pass, 1 fail, 4 ignored. Full `app-activitymanager` emulator baseline timed out at 270 s (21 pass, 2 fail, 2 ignored, 1 running of 26). |
| 8. UiAutomation unsupported records | Done | Commit `a7e01a0fa`; `cargo test -p acos-services ui_automation` 18/18 pass. `getWindowAnimationFrameStats` records one non-fatal `UnsupportedNote`; every `UNSUPPORTED_ANDROID_API` answer of `IUiAutomationConnection` now pushes a note drained to `unsupported.jsonl`. |
| 9. UiAutomation launch cost sentence | Done | Commit `2a0dcf5da`; 20-pair +4.0 ms (1.2%) recorded as a v0.13.0 loss; 40-pair remeasurement gave before 343.5 ms, after 340.0 ms, paired median -2.5 ms (mean +2.2 ms). |

## Item 5 cause and fix

Cause: `finishActivity` hid the finishing activity window before the next activity was made
visible and focused. During that gap, focus was `None` (and later the resumed activity's
`ViewRootImpl` was still stopped). `UiDevice.pressBack` injected BACK immediately after
`finishActivity`; the event had no target or was dropped by `VRI[EmptyActivity]` with
`Dropping event (window is stopped)`, so `EmptyActivity` never finished and the animator was
never paused.

Fix:
- `acos-wm`: `WindowManager::set_activity_visible(token, visible)` hides/shows all application
  windows of an activity token and queues `DispatchAppVisibility`.
- `acos-services`: WMS `set_activity_visible` refreshes input windows, focus and deliveries;
  `window_session` now delivers `DispatchAppVisibility { visible: false }` and forgets the
  visibility marker so a later `true` is delivered again.
- `atms`: `finish_activity` pre-shows the alive activity below the finished one before hiding
  the finished token; `publish_top_activity_to_wms` also shows the token's windows.
- `input_dispatch`: `token_ready` tracks whether the guest's own relayout last reported the
  window visible. `Injector` / peer hold injected keys up to 250 ms until the focused window
  relayouts visible, then publish.

ACOS `AnimatorLeakTest` result: `testPauseDisablement` pass, `testPauseResume` pass (2/2).

## Item 3 design and cost

The package model can install an extra package at runtime:
`PmsService::install_extra_package_from_apks_as`, `PmsService::remove_package`, and the `pm
install` / `pm uninstall` CLI paths already exist.

Missing is the runtime `IPackageInstaller` session layer:
- a session registry keyed by session id, with installer uid, package name, install flags,
  stage dir and state (`open`/`committed`/`abandoned`), plus `IPackageInstallerSession`
  (`openWrite`, `openRead`, `write`, `fsync`, `commit`, `abandon`, `setClientProgress` and
  status/callback delivery);
- `openWrite` receives a `ParcelFileDescriptor` from the guest; the host must duplicate/read
  the fd (or receive the staged path through the session's own filesystem namespace), then
  verify and install the APK through the existing `install_extra_package_from_apks_as`;
- permission/confirmation policy: caller `INSTALL_PACKAGES` or an explicit confirm result from
  the permission controller, installer package attribution, and denial status;
- callbacks to `IPackageInstallerCallback` and package-manager broadcast behavior on commit and
  uninstall;
- tests: positive install session (write APK bytes, commit, package visible to PMS/launch),
  abandon, bad APK/signature refusal, and missing-permission/denied confirm.

Estimated cost: 1-2 engineering days plus fixture tests; fd staging and callback/permission
behavior are the main risk. This is not implemented in this branch.

## Item 6 open point

`dumpsys activity --proto` and `dumpsys window --proto` parts read by `WindowManagerState`
are not implemented. No made-up values were added.

## Item 7 results

Classes run (7): `ActivityManagerFgsDelegateTest`, `ActivityManagerApi29Test`,
`ActivityManagerMemoryClassTest`, `ActivityManagerMemoryInfoTest`,
`ActivityManagerProcessErrorStateInfoTest`, `ActivityManager_RunningAppProcessInfoTest`,
`ActivityManager_RunningServiceInfoTest`. `ActivityManagerFgsBgStartTest` was excluded because
the emulator baseline hung in `testFgsLocationPendingIntent`.

| Class | ACOS before | ACOS after | Emulator |
|---|---|---|---|
| `ActivityManagerApi29Test` | 0 pass, 0 fail, 4 ignored | 0 pass, 0 fail, 4 ignored | 0 pass, 0 fail, 4 ignored |
| `ActivityManagerFgsDelegateTest` | 0 pass, 3 fail | 0 pass, 3 fail | 2 pass, 1 fail |
| `ActivityManagerMemoryClassTest` | 0 pass, 1 fail | 1 pass, 0 fail | 1 pass, 0 fail |
| `ActivityManagerMemoryInfoTest` | 3 pass, 1 fail | 4 pass, 0 fail | 4 pass, 0 fail |
| `ActivityManagerProcessErrorStateInfoTest` | 4 pass | 4 pass | 4 pass |
| `ActivityManager_RunningAppProcessInfoTest` | 0 pass, 1 fail | 1 pass, 0 fail | 1 pass, 0 fail |
| `ActivityManager_RunningServiceInfoTest` | 4 pass | 4 pass | 4 pass |
| **Total** | **11 pass, 6 fail, 4 ignored** | **14 pass, 3 fail, 4 ignored** | **16 pass, 1 fail, 4 ignored** |

Causes repaired:
- `wm size -d 0` / `wm density -d 0` (and `--display 0`) were refused as fixed at session
  start. `wm size` now accepts display 0 for reads; `wm density` accepts display 0 for reads.
  `ActivityManagerMemoryClassTest` now passes.
- `getRunningAppProcesses` returned an empty list. It now returns the live `ProcessRecord`s
  (nonzero pid, sorted by tag) as `RunningAppProcessInfo`, matching `getMyMemoryState`.
  `ActivityManager_RunningAppProcessInfoTest` now passes.
- `getProcessMemoryInfo` put total rollup PSS in `otherPss` and left `dalvikPss`/`nativePss`
  zero. It now reads real per-mapping `/proc/<pid>/smaps` counters and fills the dalvik,
  native and other categories. `ActivityManagerMemoryInfoTest` now 4/4.

Remaining ACOS cause (3 `ActivityManagerFgsDelegateTest` failures): `tearDown ->
cleanupResiduals` calls `UiAutomation.performGlobalAction(HOME)`. The session has no
installed `ACTION_MAIN` + `CATEGORY_HOME` activity, so `launch_home` refuses with
`no installed package handles action "android.intent.action.MAIN"`. The emulator has a
launcher; ACOS does not install one for this module. Not faked.

## Item 9 measurement

Re-ran the interleaved launch benchmark with 40 pairs per arm using the existing before/after
release binaries. Results: before median 343.5 ms, after median 340.0 ms, paired median
-2.5 ms, paired mean +2.2 ms. The report keeps the 20-pair paired median +4.0 ms (1.2%) as the
recorded v0.13.0 loss and notes that 40 pairs did not confirm it.

## Checks run

- `cargo test -p acos-services --test force_stop_package` (3 pass)
- AppOps targeted tests (pass counts above)
- `cargo test -p acos-services --test display_mode_settings` (3 pass)
- `cargo test -p acos-services ui_automation` (18 pass)
- `cargo test -p acos-services --test my_memory_state` (7 pass)
- `cargo test -p acos-services --test sdk_gap_queries` (7 pass)
- `cargo test -p acos-services --lib`: 676 pass, 1 unrelated failure
  (`modules::media_projection::tests::systemui_fixture_declares_the_consent_activity`,
  missing SystemUI fixture in this worktree)
- `cargo test -p acos-cli`: 488 pass in the bin target when `ACOS_ART_SYSROOT` is not
  exported; the other integration test targets pass with `ACOS_ART_WARM_DATA` set (the ART
  test needs that cache)
- ACOS `AnimatorLeakTest` 2/2 pass
- `tools/verify/check-layout.sh` passed

No push was done.

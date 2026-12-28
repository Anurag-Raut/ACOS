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
| 7. `ActivityManager*` app module classes | Not done | Emulator baseline for `app-activitymanager` timed out at 270 s with 21 pass, 2 fail, 2 ignored, 1 running of 26. No post-fix per-class ACOS/emulator counts were collected. |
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

## Item 7 open point

The `ActivityManager*` classes of the app module were not rerun after items 1 and 2. The
emulator baseline is recorded above; post-fix per-class ACOS and emulator counts and causes
remain to be collected.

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
- ACOS `AnimatorLeakTest` 2/2 pass
- `tools/verify/check-layout.sh` (see final command)

No push was done.

# W-CALLS report

## Summary

| Field | Value |
|---|---|
| Branch | `v0110/missing-calls` |
| Base | `1fab6b7cb` |
| Head | `35ecd7ad3` |
| Scope | 11 missing Android binder calls from the 50-app sweep; audio/media, Wi-Fi/NSD, and storage `mkdirs` untouched |
| Code state | All 11 items implemented and committed locally; branch not pushed |
| Unit tests | Targeted unit tests pass for every item; `acos-binder-peer` full suite passed at item 9 |
| Live runs | Item 2 and item 4 fixture/scenarios were not run live; no RunnerUp re-sweep was run |
| Metrics | Expected zero cost when unused: no new threads, processes, or startup work; new logic runs only on the affected binder calls |

## Commits and changes

| Item | Commit | Call(s) | Change | Files |
|---|---|---|---|---|
| 1 | `5f0dfd500` | `IActivityClientController.reportSizeConfigurations` (10) | Decode `SizeConfigurationBuckets` flags before conditional int arrays; stops `SERVICE_BAD_REQUEST` in 18 apps. | `crates/acos-services/src/parcelable.rs`, tests `parcelable.rs`, `replay.rs` |
| 2 | `10426bfaa` | `IActivityClientController.activityStopped` (6) | Keep `onSaveInstanceState` state across process death and restore it through `LaunchActivityItem.mState`; finishes `activityStopped` for the correct token. | `ams.rs`, `atms.rs`, `client_transaction.rs`, `declared.rs`, `tests/wcalls_activity_stopped.rs`, `fixtures/apps/proc-a/*`, `fixtures/apps/proc-b/*`, `scenarios/wcalls-activity-saved-state.yaml` |
| 3 | `218cda654` | `IWindowSession.updateRequestedVisibleTypes` (32) | Ignore updates for an unknown or foreign window instead of `SERVICE_INTERNAL`. | `wms.rs`, `tests/window_session_api34.rs` |
| 4 | `a1252ddd3` | `IActivityTaskManager.startActivity` (1) | Accept and record URI grant flags; `START_FLAG_ONLY_IF_NEEDED` on the caller's own component returns `START_RETURN_INTENT_TO_CALLER`; unknown flags still refused before mutation. | `ams.rs`, `intents.rs`, `tests/activity_launch_flags.rs`, `fixtures/apps/start-flags-probe/*`, `scenarios/wcalls-start-activity.yaml`, `tools/build/build-apps.sh` |
| 5 | `bf7bcefa1` | `IJobScheduler.schedule` (1) | Decode and retain `JobInfo` trigger content URIs and their URIs/permissions instead of `SERVICE_UNSUPPORTED_PARCELABLE`. | `job_info.rs`, `parcelable.rs` |
| 6 | `4f95c1fdf` | `IPackageManager` 105 `notifyPackageUse`, 13 `getReceiverInfo`, 179 `getModuleInfo`, 84 `setComponentEnabledSettings` | Implement the four call paths with input validation and existing package-manager state. | `codec.rs`, `pms.rs`, `tests/wcalls_pms_calls.rs`, `tests/instant_app_query.rs`, `tests/cw3_absent_queries.rs` |
| 7 | `f010b29fb` | `IAppWidgetService.getInstalledProvidersForProfile` (18) | Answer from installed package manifests, including widget receiver filters and enabled/package/profile filters; no widget host started. | `acos-apk/src/axml.rs`, `extras.rs`, `parcelable.rs`, `pms.rs`, `registry.rs`, `tests/wcalls_appwidget.rs`, `tests/cw3_absent_queries.rs` |
| 8 | `5ccb3dcfb` | `IAutoFillManager.setHasCallback` (11), `IAccessibilityManager.setAccessibilityWindowAttributes` (31) | `setHasCallback` accepted as a one-way no-op because ACOS has no autofill service/session and no getter; `setAccessibilityWindowAttributes` stores title and `LocaleList` by known window id and exposes them in accessibility window state. | `a11y_bind.rs`, `misc.rs`, `tests/wcalls_item8.rs` |
| 9 | `43f052c58` | `IActivityManager.finishReceiver` (24), `setProcessStateSummary` (224), code `1599296841` | `finishReceiver` accepted as a one-way no-op; `setProcessStateSummary` stores up to 128 bytes per `(uid, pid)` and rejects larger data with `EX_ILLEGAL_ARGUMENT`; code `1599296841` = `0x5F535549` = `_SUI` answered with an empty reply on the `android.app.IActivityManager` node only. | `ams.rs`, `acos-binder-peer/src/{lib.rs,peer.rs,protocol.rs}`, `acos-binder-peer/tests/peer.rs`, `tests/wcalls_item9.rs` |
| 10 | `a1a30b561` | `IActivityClientController` 27 `getLaunchedFromUid`, 48 `setShowWhenLocked`, 50 `setTurnScreenOn`, 52 `reportActivityFullyDrawn`, 55 `overridePendingTransition`, 57 `setRecentsScreenshotEnabled` | Record the launching UID and `shareIdentity`; return the recorded UID only to permitted callers; store screen-state flags on live activities; accept metrics/transition calls as no-ops. | `ams.rs`, `atms.rs`, `tests/mproc5c_idle_kill.rs`, `tests/wcalls_item10.rs` |
| 11 | `35ecd7ad3` | `ILocationManager.getProviderProperties` (40) | Read provider name, reject unknown providers with `EX_ILLEGAL_ARGUMENT` `provider "<name>" does not exist`, and write an AIDL typed `ProviderProperties` object; answer on both the filled and off location nodes. | `crates/acos-services/src/modules/location.rs`, `crates/acos-services/tests/location_module.rs` |

## Behavior details

* Item 8: `setHasCallback` is a one-way no-op. ACOS has no autofill service or session (`startSession` returns `NO_SESSION`) and no matching getter, so no state is invented.
* Item 9: `finishReceiver` is a one-way no-op. ACOS delivers unordered broadcasts only and keeps no receiver queue; AOSP ignores or logs a missing receiver app record. `setProcessStateSummary` stores `Option<Vec<u8>>` keyed by `(calling_uid, calling_pid)`; null clears it, and data over 128 bytes is refused. No live getter exists, so `getHistoricalProcessExitReasons` stays empty. Code `1599296841` is the Sui/Shizuku `_SUI` bridge code; it is special-cased only on the `android.app.IActivityManager` node, and other nodes still get a structured unsupported error.
* Item 10: `getLaunchedFromUid` returns the recorded UID only for an internal caller (`app_id(uid) == SYSTEM_UID`), `shareIdentity`, or the same UID; otherwise `-1`. Unknown, finished, or destroyed tokens return `-1` and setters ignore them. `reportActivityFullyDrawn` and `overridePendingTransition` are accepted no-ops because ACOS has no activity metrics or animations; the reason is recorded here rather than faking state.
* Item 11: `ILocationManager.aidl` (r75) places `getProviderProperties(String)` at code 40. The image `ILocationManager$Stub` writes `writeTypedObject` (presence `1` followed by the 7 booleans, `powerUsage`, `accuracy`), matching `ProviderProperties.writeToParcel`. `gps` matches `GnssLocationProvider` (satellite requirement, altitude/speed/bearing support, high power, fine accuracy); `fused` matches `FusedLocationProvider` (altitude/speed/bearing support, low power, fine accuracy); `passive` matches `PassiveLocationProvider` (defaults, low power, fine accuracy). The network provider APK is external to the r75 framework tree; `network` uses the classic network-provider properties (network requirement, low power, coarse accuracy).
* Item 11 off node: the default sweep launches RunnerUp with the `location` module detached, so the off node answers provider metadata (`getProviderProperties`) while still refusing location data calls such as `getLastLocation` and `getAllProviders`. Existing off-node contract test remains unchanged and passes.

## Tests run

Commands used the guarded light-build lock with `CARGO_TARGET_DIR=.cache/target`.

| Test command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --test parcelable size_configuration_buckets_flags_guard_the_arrays` | 1 passed |
| `cargo test -j 4 -p acos-services --test replay` | 4 passed |
| `cargo test -j 4 -p acos-services --test wcalls_activity_stopped` | 2 passed |
| `cargo test -j 4 -p acos-services --test window_session_api34` | 7 passed |
| `cargo test -j 4 -p acos-services --test activity_launch_flags` | 19 passed |
| `cargo test -j 4 -p acos-services --test w35_start_activity` | 2 passed |
| `cargo test -j 4 -p acos-services --test opaque_extras` | 16 passed |
| `cargo test -j 4 -p acos-services --test sysui1_permission_dialog` | 8 passed |
| `cargo test -j 4 -p acos-services --lib job_info` | 9 passed |
| `cargo test -j 4 -p acos-services --test parcelable` (codec field order test run earlier) | 1 passed |
| `cargo test -j 4 -p acos-services --test wcalls_pms_calls` | 5 passed |
| `cargo test -j 4 -p acos-services --test instant_app_query` | 4 passed |
| `cargo test -j 4 -p acos-services --test cw3_absent_queries` | 6 passed |
| `cargo test -j 4 -p acos-services --test w32_pms_component` | 5 passed |
| `cargo test -j 4 -p acos-services --test wcalls_appwidget` | 1 passed (positive and negative cases) |
| `cargo test -j 4 -p acos-services --test wcalls_item8` | 2 passed |
| `cargo test -j 4 -p acos-services --test wcalls_item9` | 2 passed |
| `cargo test -j 4 -p acos-services --test wcalls_item10` | 2 passed |
| `cargo test -j 4 -p acos-services --test location_module` | 16 passed |
| `cargo test -p acos-binder-peer` (run at item 9) | lib 26, authorized_processes 7, driver 2, mproc2 15, mproc3 12, peer 28, txn_heap 2 passed |
| `cargo test -j 4 -p acos-services --test activity_calling_package --test mproc5c_idle_kill` | 6 and 7 passed (run at item 10) |
| `tools/verify/check-layout.sh` and `git diff --check` | clean at item 11 and before final report |

## NOT RUN

* Live ART scenario for item 2: `scenarios/wcalls-activity-saved-state.yaml`. Fixture sources were added; no live run was done in this slice.
* Live ART scenario for item 4: `scenarios/wcalls-start-activity.yaml`. The fixture APK compiled at the item commit; the scenario was not run live.
* No live RunnerUp run or 50-app sweep re-check was done for item 11.
* No full-workspace build or full test suite was run; only the narrow tests listed above.

Suggested lead commands after a release build:

```bash
ACOS_APP_ONLY=proc-a tools/build/build-apps.sh
ACOS_APP_ONLY=proc-b tools/build/build-apps.sh
ACOS_APP_ONLY=start-flags-probe tools/build/build-apps.sh
acos verify --apk fixtures/build/apps/proc-a.apk --scenario scenarios/wcalls-activity-saved-state.yaml --json --artifacts <fresh-dir-a>
acos verify --apk fixtures/build/apps/start-flags-probe.apk --scenario scenarios/wcalls-start-activity.yaml --json --artifacts <fresh-dir-b>
```

## Risks and follow-ups

* Item 9 `finishReceiver`: if ordered broadcasts or a receiver queue are added later, revisit the no-op.
* Item 9 `setProcessStateSummary`: entries are keyed by `(uid, pid)` and bounded to 128 bytes per call, but no process-exit cleanup exists yet; `getHistoricalProcessExitReasons` remains empty by design.
* Item 9 `_SUI`: only the ActivityManager node answers it; any other interface keeps the structured unsupported refusal.
* Item 10 metrics/transition no-ops: `reportActivityFullyDrawn` and `overridePendingTransition` have no visible effect; do not treat them as implemented metrics or animations.
* Item 11 network properties: `gps`, `fused`, and `passive` come directly from r75 provider classes; `network` is a classic-value choice because the network provider APK is not in the r75 framework tree. Check against the emulator if an app depends on exact network flags.
* Items 2 and 4 live scenario proof remains pending.
* Disk cleanup: `.cache/target`, `.cache/wcalls`, `.cache/dex2`, and `.cache/appdex` were removed before handoff.

# v0.10.0 handoff report

## W1 · `v0100/nav-order`

### Summary

| Item | Result |
|---|---|
| Branch | `v0100/nav-order` from `origin/release/0.10.0` (`1bf2e253a`) |
| Unit tests | `81 passed; 0 failed; 0 ignored` (`cargo test -p acos-webview --lib`) |
| New unit tests | 6 ordered-delivery tests in `crates/acos-webview/src/cdp.rs` |
| Engine test | `lifecycle_identity` passed on pinned engine (`1 passed; 0 failed`) |
| Layout check | `check-layout: ok` |

### Changes

- `crates/acos-webview/src/cdp.rs`: Added ordered per-session queue items (`Event`, `Fence`, `Ordered`) and `CdpClient::send_ordered` for navigation. Fences are queued before dispatch. Ordered replies resolve only when the pump consumes them. Timeout, stale reply, and disconnect cleanup cover both direct and ordered pending senders.
- `crates/acos-webview/src/view.rs`: Pump consumes queue items in FIFO order and delivers ordered replies. Lifecycle events are enabled on both fresh and adopted targets.
- `crates/acos-webview/tests/engine_bare.rs`: Added `lifecycle_identity` engine test for a fresh target and an adopted target. It proves matching tagged load with loader/context correlation, and rejects setup replay and child loads.
- `tools/verify/test-prereq-optouts.txt`: Listed `lifecycle_identity` with the existing heavy cases.

### Tests Added

- `ordered_delivery_keeps_enqueue_order`
- `delayed_reader_keeps_old_events_before_the_fence`
- `ordered_reply_before_pump_waits_for_queue_consumption`
- `stale_ordered_reply_after_drop_is_ignored`
- `ordered_timeout_unregisters_pending_reply`
- `disconnect_wakes_ordered_waiter_immediately_without_pump`
- Engine test `lifecycle_identity`

### Verification

- `tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test -p acos-webview --lib` → `81 passed; 0 failed; 0 ignored`.
- `ACOS_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-wv -- tools/guard/guarded.sh --mem 12G --time 1800 -- cargo test --release -p acos-webview --test engine_bare lifecycle_identity` → `1 passed; 0 failed`.
- `tools/verify/check-layout.sh` → `check-layout: ok`.

### Skipped / Notes

- No W1 items skipped.
- No MCP or services documentation interfaces changed, so MCP doc tests and `modules_doc` were not run.
- Replacement of the old navigation path remains W2 scope; W1 proves the ordered path and engine identity on the pinned engine.

## J — battery transitions (`v0100/battery-events`)

| Item | Value |
|---|---|
| Branch | `v0100/battery-events` |
| Base | `1bf2e253a` (`origin/release/0.10.0`) |
| Scope | Prove real ART receiver callbacks for `system.battery` transitions; correct the jobs plan |
| Files | `fixtures/apps/jobs-probe/src/dev/acos/fixtures/jobsprobe/MainActivity.java`, `fixtures/apps/jobs-probe/res/layout/main.xml`, `scenarios/battery-transitions.yaml`, `scenarios/negative/battery-transitions-wrong.yaml`, `docs/BACKGROUND_JOBS_PLAN.md` |
| Behavior | No scheduler, battery module, or power behavior changed |

### Changes

- `jobs-probe` registers a dynamic transition receiver in `onCreate` before any state change and unregisters both dynamic receivers in `onDestroy`. It counts `ACTION_POWER_CONNECTED`, `ACTION_POWER_DISCONNECTED`, `ACTION_BATTERY_LOW`, `ACTION_BATTERY_OKAY`, `ACTION_DEVICE_STORAGE_LOW`, and `ACTION_DEVICE_STORAGE_OK` on `counters`, and logs each `TRANSITION <action>`.
- `scenarios/battery-transitions.yaml` drives charging on, then charging off at level 15 with `storage_low: true`, repeats that unchanged state, then moves to level 16 with `storage_low: false`. Exact counter waits demand one of each callback and no duplicate on repetition.
- `scenarios/negative/battery-transitions-wrong.yaml` expects `battery_low=2` after the unchanged repeat and must fail with `ASSERTION_FAILED`.
- `docs/BACKGROUND_JOBS_PLAN.md` records J1a-J10 status, per-job `forced` lists in `run` replies and `events`, `fire` selectors `{alarm_id?, package?, tag?}`, alarm D under `jobs-alarm-fire`, `jobs-off-wrong` as `non_pass` / `INVALID_ARGUMENT`, scripted `idle` feeding `system.jobs` only, and deferred PowerManager parity and verdict fields.

### Verification

| Command | Result |
|---|---|
| `release_guard cargo test -p acos-services --lib modules::battery` | `0 passed; 0 failed; 457 filtered out` (no lib tests match `modules::battery`; existing coverage is `tests/battery_module.rs`) |
| `release_guard cargo test -p acos-services --test battery_module` | `4 passed; 0 failed` |
| `release_build` (`cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview`) | Build succeeded |
| `ACOS_APP_ONLY=jobs-probe release_guard tools/build/build-apps.sh` | `fixtures/build/apps/jobs-probe.apk` built (20948 bytes, sha256 `3bba14dce5aa833eed9ba9e525e7966f37302c04020eeb9bde0abba7fba92d4a`) |
| `ACOS_APP_ONLY=battery-off-probe release_guard tools/build/build-apps.sh` | Built for the selected existing `battery-off-unsupported` and `negative/system-battery-off-wrong` controls |
| `release_scenarios 'scenario:battery-*,scenario:negative/battery-*,scenario:negative/system-battery-*,scenario:jobs-constraints-labelled,scenario:negative/jobs-run-unsatisfied-wrong'` | `total=8 passed=4 pinned_failed=4 failed=0 skipped=0 false_pass=0 expectation_mismatch=0` (workability report `.cache/verify/workability-20261219T135905Z.json`) |
| `release_docs` (`acos-mcp docs/guide/documentation_args`, `acos-services modules_doc`, `tools/verify/check-layout.sh`) | `docs` 1 passed, `documentation_args` 4 passed, `guide` 14 passed, `modules_doc` 2 passed, `check-layout: ok` |

Selected real-ART scenarios (`fidelity=art-reference`):

| Scenario | Expected | Result |
|---|---|---|
| `scenarios/battery-off-unsupported.yaml` | `pass` | `pass` |
| `scenarios/battery-sticky.yaml` | `pass` | `pass` |
| `scenarios/battery-transitions.yaml` | `pass` | `pass` (sha256 `51a3f23ddc96e3f36ce7b70831d539be747c5103c85272d53a48e876028d4219`) |
| `scenarios/jobs-constraints-labelled.yaml` | `pass` | `pass` |
| `scenarios/negative/battery-off-unsupported-wrong.yaml` | `fail` | `FAIL(pinned)` |
| `scenarios/negative/battery-transitions-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)`: expected `battery_low=2`, got `battery_low=1` |
| `scenarios/negative/jobs-run-unsatisfied-wrong.yaml` | `fail` | `FAIL(pinned)` |
| `scenarios/negative/system-battery-off-wrong.yaml` | `fail` | `FAIL(pinned)` |

Observed `AcosJobsProbe` transition logcat lines from `battery-transitions`: `ACTION_POWER_CONNECTED`, `ACTION_POWER_DISCONNECTED`, `BATTERY_LOW`, `DEVICE_STORAGE_LOW`, `BATTERY_OKAY`, `DEVICE_STORAGE_OK` (one each).

### Skipped or deferred

- No battery-module lib test was added; the named `--lib modules::battery` filter matches zero existing unit tests. Existing battery module coverage ran and passed via `--test battery_module`.
- No scheduler, battery, or power implementation was changed.
- PowerManager parity and new verdict fields remain deferred as documented in `docs/BACKGROUND_JOBS_PLAN.md`.

## J2 — battery low/okay parity (`v0100/battery-parity`)

| Item | Value |
|---|---|
| Branch | `v0100/battery-parity` |
| Base | `b836c57e3` (`origin/v0100/battery-events`) |
| Scope | Replace the single 15% threshold with AOSP `BatteryService` low state, sent-low flag, hysteresis, and plug behavior |
| Levels | Warning `20`, close bump `5`, close level `25` |
| Files | `crates/acos-services/src/modules/battery.rs`, `crates/acos-services/src/modules/jobs.rs`, `crates/acos-services/tests/battery_module.rs`, `scenarios/battery-transitions.yaml`, `scenarios/negative/battery-transitions-wrong.yaml`, `docs/BACKGROUND_JOBS_PLAN.md`, `docs/MODULES.md`, `results/handoff/V0100/REPORT.md` |

### Level provenance

`aapt2 dump resources /home/Qui/Projects/acos/.cache/art/sysroot/system/framework/framework-res.apk` reports:

- `integer/config_lowBatteryWarningLevel` (`0x010e009c`) = `20`
- `integer/config_lowBatteryCloseWarningBump` (`0x010e009b`) = `5`

So `BATTERY_LOW_WARNING_LEVEL = 20`, `BATTERY_LOW_CLOSE_WARNING_BUMP = 5`, and `BATTERY_LOW_CLOSE_WARNING_LEVEL = 25`. These match the AOSP defaults in `.cache/aosp/base/core/res/res/values/config.xml` lines 1427 and 1438.

### Changes

- Implemented `BatteryService.processValuesLocked` low-state rules (`BatteryService.java` 633-652) in `next_battery_level_low`, `shouldSendBatteryLowLocked` (388-403) in `should_send_battery_low`, and the LOW/OKAY dispatch (684-709). LOW enters only unplugged with status known and `level <= 20`; it leaves on plug, on `level >= 25`, or on a forced recheck at `level >= 20`. OKAY fires only after a sent LOW and `level >= 25`.
- `BatteryState` now stores `low` (`mBatteryLevelLow`) and `sent_low` (`mSentLowBatteryBroadcast`). `battery_low()` reports the low state used by `system.jobs`; `status` also reports `sent_low`.
- `EXTRA_BATTERY_LOW` in sticky `ACTION_BATTERY_CHANGED` uses `sent_low`. The slice brief said it follows `mBatteryLevelLow`, but AOSP `BatteryService.java` lines 758 and 805 put `mSentLowBatteryBroadcast`; this implementation follows the source. Plugging in clears the low state without sending OKAY and keeps the sticky extra true until `level >= 25`.
- Initial attach configuration computes the low/sent-low state; `reset` keeps the prior low/sent-low flags while applying the default values so the OKAY transition is preserved.
- Updated the positive scenario to warning `20`, hysteresis at `21`, and close `25`; the negative twin repeats the unchanged low state at level `20` and still requires `battery_low=2` (`ASSERTION_FAILED`).
- Updated `docs/BACKGROUND_JOBS_PLAN.md` and regenerated `docs/MODULES.md` from the registry control text.

### Verification

| Command | Result |
|---|---|
| `cargo test -p acos-services --test battery_module` | `9 passed; 0 failed` (4 existing + 5 new AOSP-rule tests) |
| `cargo test -p acos-services --lib modules::jobs` | `44 passed; 0 failed; 413 filtered out` |
| `cargo test -p acos-services --test modules_doc` | `2 passed; 0 failed` |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | `1 + 4 + 14 = 19 passed; 0 failed` |
| `cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview` | Build succeeded |
| `workability.sh --tier 2 --no-build --only 'scenario:battery-*,scenario:negative/battery-*,scenario:negative/system-battery-*,scenario:jobs-constraints-labelled,scenario:negative/jobs-run-unsatisfied-wrong'` | `total=8 passed=4 pinned_failed=4 failed=0 skipped=0 false_pass=0 expectation_mismatch=0` |
| `tools/verify/check-layout.sh` | `ok` |

New unit tests in `tests/battery_module.rs`: `aosp_low_enters_only_unplugged_and_status_known_at_warning_level`, `aosp_hysteresis_keeps_low_and_withholds_okay_until_close_level`, `aosp_okay_at_close_level_requires_a_previous_low`, `aosp_plug_clears_low_without_okay_and_keeps_sent_low_until_close`, `aosp_status_unknown_never_enters_low_or_sends_low`.

Selected real-ART scenarios (`fidelity=art-reference`):

| Scenario | Expected | Result |
|---|---|---|
| `scenarios/battery-off-unsupported.yaml` | `pass` | `pass` |
| `scenarios/battery-sticky.yaml` | `pass` | `pass` |
| `scenarios/battery-transitions.yaml` | `pass` | `pass` |
| `scenarios/jobs-constraints-labelled.yaml` | `pass` | `pass` |
| `scenarios/negative/battery-off-unsupported-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/battery-transitions-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/jobs-run-unsatisfied-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/system-battery-off-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |

## P1a · `v0100/broadcast-identity`

| Item | Value |
|---|---|
| Branch | `v0100/broadcast-identity` |
| Base | `0cc274637` (`release/0.10.0`) |
| Scope | Authenticated broadcast sender plumbing, PendingIntent creator validation, protected-action gate, sticky sender storage |
| Files | `crates/acos-runtime/src/ams_java.rs`, `crates/acos-services/src/{ams.rs,ams_tests.rs,atms.rs,host.rs,pending_intent.rs,permissions.rs,registry.rs}`, `crates/acos-services/tests/{modnotif4_notifications.rs,procuid_pending_intent.rs}` |
| Policy boundary | Receiver permission, export, and flag policy stays P1b |

### Changes

- Added `BroadcastSender { uid, package }` and `StickyBroadcast { intent, sender }`. Guest sends resolve the sender from the calling UID through the shared UID table, then the manifest table when the UID table has no entry. Ambiguous or unknown UIDs use an empty package. System UID 0 and 1000 normalize to UID 1000, package `android`.
- Added `sender` to `PendingReceiver`, `PendingManifestReceiver`, and `PendingIntentRecord`. Dynamic `performReceive` keeps `sendingUser = 0` and adds no sender fields. Manifest `scheduleReceiver` sets `sentFromUid` and `sentFromPackage` only when `share_identity` is true. Otherwise it sends `-1` and null.
- Parsed `android:broadcast.flags` with `FLAG_SHARE_IDENTITY = 1 << 4` from options at wire index 9 for `broadcastIntent` and index 12 for `broadcastIntentWithFeature`. Missing options mean false.
- Added PendingIntent creator validation before record mutation. UID 0 and 1000 pass as system. Isolated app IDs 99000 through 99999 fail with `EX_SECURITY`. Other callers must name a non-empty package that resolves to the same app ID through UID grants or manifest records. The record keeps that sender through fill-in and replay.
- Protected battery and storage actions use the explicit sender before sticky mutation, removal, queueing, or replay. Non-system senders return `EX_SECURITY`.
- Kept `Host::broadcast_intent` and `AtmsService::inject_broadcast` as system wrappers. Added restricted crate-level `broadcast_from` and `inject_broadcast_from` entries. Sticky compatibility wrappers use the system sender.
- Published PMS UID grants into the shared permission table from the PMS factory. Added `PermissionStore::package_for_uid` and `PermissionStore::uid_for_package` with unique-match rejection.
- Adapted the frozen `acos-runtime` caller with `BroadcastSender::system()` only. No broadcast queue counts or ordinary routing changed.

### Tests Added

Seven new tests in `crates/acos-services/src/ams_tests.rs`:

- `broadcast_sender_resolves_from_uid_not_destination_or_ambiguous_package`
- `broadcast_options_share_identity_on_both_wire_layouts`
- `pending_intent_creator_validation_uses_uid_grants_or_manifest_fallback`
- `get_intent_sender_rejects_forged_creator_before_mutating_both_layouts`
- `pending_intent_replay_preserves_creator_sender_through_fill_in`
- `protected_broadcast_uses_explicit_sender_for_state_and_host_wrappers`
- `sticky_replay_keeps_original_sender_and_dynamic_wire_user_zero`

Updated existing direct call sites and `procuid_pending_intent` UID grants.

### Verification

| Command | Result |
|---|---|
| `release_guard cargo check -p acos-runtime` | Check passed |
| `release_guard cargo test -p acos-services --lib` | `464 passed; 0 failed; 0 ignored; 0 measured` |
| `release_guard cargo test -p acos-services --test binderpid_identity --test mproc_intents --test battery_module` | `7 + 6 + 9 = 22 passed; 0 failed` |
| `release_guard cargo test -p acos-services --test procuid_pending_intent --test modnotif4_notifications --test w28_intent_filter` | `3 + 5 + 12 = 20 passed; 0 failed` |
| `release_build` (`cargo build --release -p acos-cli -p acos-art -p acos-mcp -p acos-netd -p acos-webview`) | Build succeeded |
| `ACOS_APP_ONLY="jobs-probe battery-off-probe" release_guard tools/build/build-apps.sh` | Selected APKs built |
| `release_scenarios 'scenario:battery-*,scenario:negative/battery-*,scenario:negative/system-battery-*,scenario:jobs-alarm-fire,scenario:negative/jobs-alarm-early-wrong'` | `total=8 passed=4 pinned_failed=4 failed=0 skipped=0 false_pass=0 expectation_mismatch=0` |
| `release_docs` (`acos-mcp docs/guide/documentation_args`, `acos-services modules_doc`, `check-layout.sh`) | `1 + 14 + 4 = 19` MCP tests passed, `2` modules doc tests passed, `check-layout: ok` |

Selected real-ART scenarios (`fidelity=art-reference`, report `.cache/verify/workability-20261219T150017Z.json`):

| Scenario | Expected | Result |
|---|---|---|
| `scenarios/battery-off-unsupported.yaml` | `pass` | `pass` |
| `scenarios/battery-sticky.yaml` | `pass` | `pass` |
| `scenarios/battery-transitions.yaml` | `pass` | `pass` |
| `scenarios/jobs-alarm-fire.yaml` | `pass` | `pass` |
| `scenarios/negative/battery-off-unsupported-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/battery-transitions-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/jobs-alarm-early-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |
| `scenarios/negative/system-battery-off-wrong.yaml` | `fail` (`ASSERTION_FAILED`) | `FAIL(pinned)` |

### Skipped or Deferred

- Receiver permission, exported state, and registration flag enforcement are P1b scope. P1a does not enforce `Component.permission`, `ReceiverRegistration.uid`, required permission, or export checks.
- No FCM scenario proof was added. P1a used the existing battery transition pair and sticky controls for real-ART regression coverage.
- `cargo fmt` was not run per worktree rules.

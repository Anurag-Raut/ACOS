# v0.10.0 Handoff Reports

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

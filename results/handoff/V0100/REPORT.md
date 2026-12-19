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

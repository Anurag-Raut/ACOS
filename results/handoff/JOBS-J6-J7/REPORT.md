# JOBS-J6-J7 Report — Constraint Evaluator, Readers, Backoff Bookkeeping & Periodic Re-arm

- **Branch:** `feat/jobs-j6-j7-constraints-backoff` (base `main` at `80067befe`)
- **Plan Slices:** Slices J6 + J7 (`docs/BACKGROUND_JOBS_PLAN.md`)
- **Off overhead:** `system.jobs` defaults to `off` (0 ms boot / 0 MiB RAM overhead preserved).

## What Changed

### Slice J6 — Constraint Evaluator & Readers
- **Connectivity reader (`crates/acos-services/src/connectivity.rs`, `crates/acos-services/src/modules/network.rs`, `crates/acos-services/src/host.rs`):**
  - Added `ConnectivitySource` (`None`, `Core`, `Network`), `ConnectivitySnapshot`, `ConnectivityState::new_network_module`, `ConnectivityState::snapshot`, `capabilities_bits_for`, and `ServiceHost::connectivity_snapshot`.
  - Reads live capability bits (`NET_CAPABILITY_INTERNET`, `NET_CAPABILITY_VALIDATED`, `NET_CAPABILITY_NOT_METERED`, `NET_CAPABILITY_NOT_ROAMING`) and distinguishes `network` module vs `core` default vs `none`.
- **Battery & constraint evaluation (`crates/acos-services/src/job_info.rs`, `crates/acos-services/src/job_bind.rs`, `crates/acos-services/src/modules/jobs.rs`):**
  - Decodes `required_network_capabilities`, `forbidden_network_capabilities`, and `required_network_transports` from `android.net.NetworkRequest` inside `JobInfo` Parcels in `job_info.rs`.
  - Evaluates `connectivity`, `unmetered`, `not_roaming`, `charging`, `battery_not_low`, `device_idle`, and `storage_not_low` using `ServiceHost::connectivity_snapshot()` and `ServiceHost::battery_state()` via `RunConstraintContext`.
  - When `system.battery` is `off`, all battery/idle/storage constraints are reported as `unknown` (never silently `satisfied`).
  - Expired `override_deadline` marks functional constraints runnable with `deadline_overridden: true`.
  - `min_latency` / backoff `eligible_at_ms` are surfaced on `list` (`earliest_at_ms`, `min_latency_satisfied`, `eligible_at_ms`) without blocking manual `run`.
- **Structured error & closed schema (`crates/acos-services/src/error.rs`, `crates/acos-cli/src/failure.rs`, `crates/acos-art/src/launch.rs`, `crates/acos-verify/src/executor.rs`, `docs/MODULES.md`):**
  - Added `codes::CONSTRAINT_UNSATISFIED` (`ServiceError::ConstraintUnsatisfied`), mapped in `acos-cli/src/failure.rs` to `ErrorCode::AssertionFailed`, and propagated in `acos-art` `service_error_reply` with `unsatisfied`, `unknown`, and `constraints`.
  - Extended `system.jobs` `run` closed schema to accept optional `force` (`bool` or `string[]`, rejecting unknown names with `ModuleRejected`).
  - Unmet & unforced constraints fail `run` with `CONSTRAINT_UNSATISFIED` before binding/starting `JobService`.
  - Forced runs preserve `forced` labels on `run` replies and `events`, and set `JobParameters.getNetwork()` to `null` when connectivity was forced.
  - Updated `acos-verify`'s `service_ctl_step` error path so `expect: { ok: false, ... }` checks `json_subset` against the structured error reply.
  - Regenerated `docs/MODULES.md`.

### Slice J7 — Backoff Bookkeeping & Periodic Re-arm
- **AOSP backoff formula (`crates/acos-services/src/job_scheduler.rs`):**
  - Implemented `compute_backoff_delay_ms` matching AOSP `JobSchedulerService.getRescheduleJobForFailureLocked` (`MIN_BACKOFF_MILLIS = 10_000`, `MAX_BACKOFF_DELAY_MILLIS = 18_000_000`, `DEFAULT_INITIAL_BACKOFF_MILLIS = 30_000`, default policy `BACKOFF_POLICY_EXPONENTIAL`, linear `initial * attempts`, exponential `initial * 2^(attempts - 1)`).
  - Added `compute_periodic_rearm_offset_ms`, `JobRecord::{attempt, reschedule_in_ms, eligible_at_ms}`, `JobState::record_reschedule`, and `JobState::rearm_periodic`.
- **Async/sync reschedule & periodic re-arm (`crates/acos-services/src/job_bind.rs`, `crates/acos-services/src/modules/jobs.rs`, `crates/acos-art/src/launch.rs`):**
  - Keeps rescheduled jobs pending on `wants_reschedule == true` (`acknowledgeStartMessage(false)`, `jobFinished(true)`, late `acknowledgeStopMessage(true)`), increments `attempt`, and records `reschedule_in_ms` and `eligible_at_ms = now_ms + reschedule_in_ms` in `run`/`stop`, `list`, and `events` without clock shifting.
  - Re-arms periodic jobs on `wants_reschedule == false`, resetting `attempt = 0` and reporting `rearmed: true` and `next_eligible_at_ms`.
  - Added a 100 ms `wait_terminal_timeout` grace window in `crates/acos-art/src/launch.rs` for `run` so fast async `jobFinished(params, true)` settles directly to `outcome: "rescheduled"`.
  - Preserves and tests `work_spec_id` decoding from `"EXTRA_WORK_SPEC_ID"` on `list`.

### Fixtures & Scenarios
- Extended `fixtures/apps/jobs-probe` (`ProbeJobService.java`, `MainActivity.java`, compact 2-column `res/layout/main.xml` keeping all buttons visible at `1080x2400`) with `job_status` display, `sched_c` (id=7, 10 s linear backoff, `fail_reschedule=1`), and `sched_charging` (id=8, `setRequiresCharging(true)`).
- Added scenarios:
  - `scenarios/jobs-constraints-labelled.yaml`
  - `scenarios/jobs-retry-backoff.yaml`
  - `scenarios/negative/jobs-run-unsatisfied-wrong.yaml`
  - `scenarios/negative/jobs-forced-not-labelled-wrong.yaml`

## Verification Results

### Rust Tests & Clippy
- `cargo test -j 4 -p acos-services --lib`: **306 passed, 0 failed** (includes `backoff_formula_table_matches_aosp_get_reschedule_job_for_failure_locked`, `record_reschedule_and_periodic_rearm_respect_generation_seq`, `constraint_evaluator_truth_table_covers_connectivity_battery_deadline_and_force`, `run_rejects_unsatisfied_without_binding_and_honors_force_labels_and_unknown_force_rejection`, `backoff_reschedule_and_periodic_rearm_end_to_end`).
- `cargo test -j 4 -p acos-services --test battery_module`: **4 passed, 0 failed**
- `cargo test -j 4 -p acos-services --test binder_refs`: **16 passed, 0 failed**
- `cargo test -j 4 -p acos-services --test module_kit`: **25 passed, 0 failed**
- `cargo test -j 4 -p acos-services --test modules_doc`: **2 passed, 0 failed**
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args`: **1 + 14 + 4 passed, 0 failed**
- `cargo test -j 4 -p acos-verify --lib executor`: **62 passed, 0 failed**
- `cargo test -j 4 -p acos-cli --bin acos failure`: **14 passed, 0 failed**
- `cargo clippy --no-deps -j 4 -p acos-services --lib`: **finished cleanly (exit 0)**, 0 warnings in edited files.

### Real ART Scenario Runs (`acos verify --engine art`)
- `scenarios/jobs-constraints-labelled.yaml`: **pass** (`fidelity: art-reference`, `wall_ms: 4367`, `jobs_ran=0` on `CONSTRAINT_UNSATISFIED`, `job_id=2 network=null` on forced run, hot-attached `system.battery` + `charging=true` ran `job_id=8` unforced with `battery_source: "system.battery"`).
- `scenarios/jobs-retry-backoff.yaml`: **pass** (`fidelity: art-reference`, `wall_ms: 3973`, attempt `1 -> 2`, `reschedule_in_ms` `10000 -> 20000`).
- `scenarios/negative/jobs-run-unsatisfied-wrong.yaml`: **fail as expected** (`ASSERTION_FAILED`, underlying `CONSTRAINT_UNSATISFIED: job constraints unsatisfied: job 2 ... unsatisfied=["connectivity"]`, `wall_ms: 1476`).
- `scenarios/negative/jobs-forced-not-labelled-wrong.yaml`: **fail as expected** (`ASSERTION_FAILED`, reply mismatch at `/value/forced (array length: expected 0, got 1)`, `wall_ms: 1523`).
- Regression scenarios verified after layout update:
  - `scenarios/jobs-pending-roundtrip.yaml`: **pass** (`wall_ms: 8937`)
  - `scenarios/battery-sticky.yaml`: **pass** (`wall_ms: 3881`)
  - `scenarios/jobs-alarm-fire.yaml`: **pass** (`wall_ms: 4306`)

#### Observed Real-ART Logcat Excerpts (`AcosJobsProbe`)
- From `jobs-constraints-labelled.yaml`:
  - `I AcosJobsProbe: schedule_b=1`
  - `I AcosJobsProbe: schedule_charging=1`
  - `I AcosJobsProbe: JOB-STARTED id=2 ongoing=false network=null fail_reschedule=false`
  - `I AcosJobsProbe: JOB-STARTED id=8 ongoing=false network=null fail_reschedule=false`
- From `jobs-retry-backoff.yaml`:
  - `I AcosJobsProbe: schedule_c=1`
  - `I AcosJobsProbe: JOB-STARTED id=7 ongoing=false network=null fail_reschedule=true` (x2)

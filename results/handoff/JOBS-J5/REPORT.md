# Jobs Slice J5 — Real `JobService` Execution (`run` & `stop`)

Branch: `feat/jobs-j5-run` (from `main` `4072dad5d`)

## Summary

Implemented real system->app `JobService` binding and execution for `system.jobs` (`scripted` profile):

1. **`android.app.job.JobParameters` codec (`crates/acos-services/src/parcelable.rs`, `crates/acos-services/tests/parcelable.rs`)**
   - Added `Verification::Full` spec matching the API-34 image `writeToParcel` order (`jobId`, `mJobNamespace`, `extras` (`PersistableBundle`), `transientExtras` (`Bundle`), conditional `ClipData` + `clipGrantFlags`, `callback`, `overrideDeadlineExpired`, `mIsExpedited`, `mIsUserInitiated`, `mTriggeredContentUris`, `mTriggeredContentAuthorities`, conditional `Network`, `mStopReason`, `mInternalStopReason`, `debugStopReason`).
   - Verified against `.cache/boot/android-34/dex/framework` via `codec_field_orders_match_the_framework_dex` and dedicated round-trip test `job_parameters_round_trips`.
2. **`JobInfo` bundle extraction & error codes (`crates/acos-services/src/job_info.rs`, `crates/acos-services/src/error.rs`, `crates/acos-cli/src/failure.rs`)**
   - Added `job_info::extract_bundles` so scheduled `PersistableBundle` extras and transient `Bundle` extras reach `JobService.onStartJob(JobParameters)`.
   - Added `JOB_START_TIMEOUT` and `JOB_STOP_TIMEOUT` structured service error codes mapped to `ErrorCode::Timeout` in `acos-cli`.
3. **Host-side `JobService` binding & `IJobCallback` (`crates/acos-services/src/job_bind.rs`, `host.rs`, `acos-art/src/launch.rs`)**
   - Plans `IApplicationThread.scheduleCreateService` / `scheduleBindService` (one active bind per `(package, class)`), claims the `publishService` token before accessibility's pending bind check, retains the guest `IJobService` binder, and delivers `IJobService.startJob(JobParameters)` / `stopJob(JobParameters)` (`oneway`).
   - Registers a per-execution host `IJobCallback` dynamic node handling `acknowledgeStartMessage(int, boolean)`, `acknowledgeStopMessage(int, boolean)`, and `jobFinished(int, boolean)` while rejecting unmodeled methods (`dequeueWork`, `completeWork`, etc.) with `UNSUPPORTED_ANDROID_API`.
   - Avoids blocking the peer thread: `JobsModule::control` (`run` / `stop`) queues deliveries and returns a `JobExecWait` handle; `acos-art`'s launcher thread waits boundedly (checking guest exit) and finalizes via `finalize_job_exec`, recording `JobEvent`s and unbinding idle services cleanly (`scheduleUnbindService` + `scheduleStopService` + `release_binder`).
   - Clean teardown across `detach`, `service_process_died`, and `release_all_refs`. Zero overhead when `system.jobs` is `off`.
4. **`system.jobs` controls, docs, fixture & scenario (`crates/acos-services/src/modules/jobs.rs`, `docs/MODULES.md`, `fixtures/apps/jobs-probe`, `scenarios/jobs-run-scripted.yaml`)**
   - Added `run` and `stop` control ops (`status` reports `running_jobs`, `list` reports per-job `running` state).
   - Regenerated `docs/MODULES.md`.
   - Extended `jobs-probe` (`ProbeJobService`, `MainActivity`, `main.xml`) to support ongoing jobs (`ongoing` / `reschedule` extras) while preserving existing round-trip and alarm-fire counter strings.
   - Added `scenarios/jobs-run-scripted.yaml`.

## Verification

### Host unit, integration, doc & lint checks

- `cargo test -j 4 -p acos-services --lib`: `279 passed; 0 failed` (including `modules::jobs::tests`: synchronous finish, `ongoing=true` + bind reuse + `stop` + async `jobFinished`, `JOB_START_TIMEOUT`, `UNSUPPORTED_ANDROID_API` on `dequeueWork`, unknown-arg rejection, and `detach` ref/node cleanup).
- `cargo test -j 4 -p acos-services --test module_kit`: `25 passed; 0 failed`.
- `cargo test -j 4 -p acos-services --test modules_doc`: `2 passed; 0 failed`.
- `cargo test -j 4 -p acos-services --test binder_refs`: `16 passed; 0 failed`.
- `cargo test -j 4 -p acos-services --test parcelable`: `15 passed; 0 failed`.
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args`: `1 passed`, `14 passed`, `4 passed` (`0 failed`).
- `cargo clippy --no-deps -j 4 -p acos-services --lib` and `cargo clippy --no-deps -j 4 -p acos-art --lib`: passed cleanly with zero warnings in `job_bind.rs` and `modules/jobs.rs`.
- `bash tools/verify/check-layout.sh`: `check-layout: ok`.

### Real ART scenarios (`--engine art`)

- `scenarios/jobs-run-scripted.yaml`: `verify: pass (ok=true, backend=acos-native, fidelity=art-reference)` (`steps: 17`, `apk sha 249da246a17c`).
- `scenarios/jobs-pending-roundtrip.yaml`: `verify: pass (ok=true, backend=acos-native, fidelity=art-reference)` (`steps: 28`, `system.jobs: off`).
- `scenarios/jobs-alarm-fire.yaml`: `verify: pass (ok=true, backend=acos-native, fidelity=art-reference)` (`steps: 12`, `system.jobs:scripted`).

Guest logcat excerpt from `jobs-run-scripted`:

```text
I AcosJobsProbe: schedule_a=1
I AcosJobsProbe: JOB-STARTED id=1 ongoing=false
I AcosJobsProbe: schedule_ongoing=1
I AcosJobsProbe: JOB-STARTED id=6 ongoing=true
I AcosJobsProbe: JOB-STOPPED id=6 reschedule=true
```

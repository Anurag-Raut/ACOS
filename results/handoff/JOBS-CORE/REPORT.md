# Background Jobs Core (Slices J1a-J2) — Verification Report

Branch: `feat/jobs-core`
Plan: [`docs/BACKGROUND_JOBS_PLAN.md`](../../../docs/BACKGROUND_JOBS_PLAN.md) (§5, §7, §8 slices J1a–J2, §9 D1–D6)

## Scope Delivered

1. **J1a (`JobInfo` wire codec & `IJobScheduler` pending round-trip)**
   - [`crates/acos-services/src/job_info.rs`](../../../crates/acos-services/src/job_info.rs): decodes `android.app.job.JobInfo` in the API 34 image field order while retaining exact raw bytes (`ParsedJobInfo.raw`).
   - [`crates/acos-services/src/parcelable.rs`](../../../crates/acos-services/src/parcelable.rs): added `android.net.UidRange` (`Int, Int`, `Verification::Full`) alongside `AlarmManager$AlarmClockInfo`, fixing forward decoding of `NetworkCapabilities`/`NetworkRequest` inside `JobInfo` when `JobInfo` is not the final argument (`enqueue` / `scheduleAsPackage`).
   - [`crates/acos-services/src/job_scheduler.rs`](../../../crates/acos-services/src/job_scheduler.rs): `getAllPendingJobs`, `getAllPendingJobsInNamespace`, `getPendingJob`, `getPendingJobReason`, `cancel`, `cancelAll`, and `cancelAllInNamespace` round-trip per `(uid, namespace, id)` with namespace as arg 0.
2. **J1b (Schedule validation & caller identity)**
   - [`crates/acos-services/src/pms.rs`](../../../crates/acos-services/src/pms.rs): read-only `PmsState::service_declaration` lookup.
   - [`crates/acos-services/src/job_scheduler.rs`](../../../crates/acos-services/src/job_scheduler.rs): validates `schedule`/`enqueue`/`scheduleAsPackage` against `PmsState` (missing component, uid mismatch, missing `android.permission.BIND_JOB_SERVICE` -> `EX_ILLEGAL_ARGUMENT`), enforces `MAX_JOBS_PER_APP` (150 -> `EX_ILLEGAL_STATE`), validates namespace length/emptiness, and resolves caller uid via `acos_parcel::calling_uid()`.
3. **J1c (`IAlarmManager` honest core & `AlarmClockInfo`)**
   - [`crates/acos-services/src/alarm_manager.rs`](../../../crates/acos-services/src/alarm_manager.rs): retains alarm trigger, window, clamped interval, flags, `PendingIntent` sender or `IAlarmListener` binder (with `GuestRefs` retention/release), and `AlarmClockInfo`. Implements `setAlarmClock`, `getNextAlarmClock`, `remove`, `removeAll`, and broadcasts `ACTION_NEXT_ALARM_CLOCK_CHANGED` via [`crates/acos-services/src/host.rs`](../../../crates/acos-services/src/host.rs) `drain_broadcasts()` when the next alarm clock changes. Keeps `canScheduleExactAlarms` / `hasScheduleExactAlarm` as `true` (D6=A).
4. **J2 (Framework-only fixture & scenarios)**
   - [`fixtures/apps/jobs-probe/`](../../../fixtures/apps/jobs-probe/) + [`tools/build/build-apps.sh`](../../../tools/build/build-apps.sh): framework-only APK (`dev.acos.fixtures.jobsprobe`).
   - [`scenarios/jobs-pending-roundtrip.yaml`](../../../scenarios/jobs-pending-roundtrip.yaml) and negative scenarios [`scenarios/negative/jobs-pending-wrong-count.yaml`](../../../scenarios/negative/jobs-pending-wrong-count.yaml) and [`scenarios/negative/jobs-ran-without-module-wrong.yaml`](../../../scenarios/negative/jobs-ran-without-module-wrong.yaml).

## Verification Results

### Real Android 14 ART (`acos verify --engine art`)

Built `jobs-probe.apk` (`16852` bytes, sha `d102ad26e44a`) with `ACOS_APP_ONLY=jobs-probe bash tools/build/build-apps.sh`:

| Scenario | Outcome | Steps | Detail |
|---|---|---|---|
| `scenarios/jobs-pending-roundtrip.yaml` | **pass** (`ok=true`, `art-reference`) | 28 | Pending list, cancel, namespaces, `IllegalArgumentException` validation, `setAlarmClock`/`getNextAlarmClock`, `ACTION_NEXT_ALARM_CLOCK_CHANGED`, `jobs_ran=0 alarms_fired=0` |
| `scenarios/negative/jobs-pending-wrong-count.yaml` | **fail** (`ok=false`, expected) | 6 | `ASSERTION_FAILED: expected text containing "pending=0", got text "pending=2\njob1=present latency=3600000 service=ProbeJobService\njob2=present network=true\nreason1=0 reason99=-2"` |
| `scenarios/negative/jobs-ran-without-module-wrong.yaml` | **fail** (`ok=false`, expected) | 5 | Immediate job (`sched_now`, 0 latency, no constraints) scheduled (`schedule_now=1`), then `ASSERTION_FAILED: expected text containing "jobs_ran=1", got text "jobs_ran=0 alarms_fired=0 next_alarm_changed=0"` |

### Unit, Contract, Doc & Clippy Checks

- `cargo test -j 4 -p acos-services --lib`: **228 passed, 0 failed** (including process-death listener alarm & `GuestRefs` cleanup, `cancelIntentSender` alarm removal & clock-change broadcast, positive-length undecodable transient `Bundle` offset recovery, disabled job service rejection, signature permission `UPDATE_DEVICE_STATS` denial, real image-captured `JobInfo` bytes, `AlarmClockInfo` codec, PMS validation, 150-job cap, namespace isolation, and `AlarmService` tests)
- `cargo test -j 4 -p acos-services --test modules_doc --test parcelable --test binder_refs --test binderpid_identity --test sysui3b_permission_info --test modnotif2_permissions --test net1_connectivity`: **2 + 14 + 15 + 7 + 5 + 4 + 11 passed, 0 failed**
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args`: **19 passed, 0 failed** (`1 + 14 + 4`)
- `cargo test -j 4 -p acos-binder-peer`: **all passed, 0 failed**
- `cargo clippy -j 4 --no-deps -p acos-services --all-targets`: **0 errors**, **0 warnings** in modified files

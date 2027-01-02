# Deterministic background job controls (WorkManager / JobScheduler / AlarmManager)

Status: owner decisions D1-D6 recorded in section 9 (2026-12-01); slices J1a-J10 are implemented on `feat/jobs-*` and integrated into `release/0.10.0`. Slice J (`v0100/battery-events`) adds the real-ART transition-receiver acceptance proof. Roadmap item: Tier 2 #6.

> **Decided scope (read this first).** One `system.jobs` module owns `jobscheduler` + `alarm` (D1=A). It is
> **scripted only**: nothing runs unless the agent says so (D2=A). There is **no virtual clock, no
> `advance_clock` and no guest clock shifting** (D3). Agents run a job with `run` and fire an alarm with
> `fire`, on demand; WorkManager retry/backoff is tested by really waiting its 10 s minimum. Battery,
> charging, idle and storage state live in a separate `system.battery` module (D4=B). Real `services.jar`
> schedulers are not reused (D5=A); `canScheduleExactAlarms` stays `true` (D6=A). Sections 4.4-9 below are
> simplified accordingly; section 4.2 (options) is kept as the historical analysis and, where older text
> mentions a virtual clock or `advance_clock`, section 9 wins.
>
> **v0.10.0 update.** `system.jobs` still never shifts the guest clock. The separate opt-in `system.time`
> module can. RTC alarm due times then follow the shifted guest clock; job times stay on the Host clock.
Measured 2026-12-01 on `origin/main` 2974cbce7, real ART (`raydo verify --engine art`, API 34 x86_64).
Probe sources (`jobs-probe`, `wm-probe`) stay untracked in the spec worktree; slice J2 commits the framework-only one.

## 1. Summary

- Android apps get background work from three system services plus in-process timers. In Raydo
  today **none of the three system paths ever runs anything**:
  - `JobScheduler.schedule()` returns `RESULT_SUCCESS`, but the job is not listed
    (`getAllPendingJobs()` is empty, `getPendingJob(id)` is `null`) and its `JobService` never starts.
  - `AlarmManager` accepts `set*`, but no alarm ever fires (a `PendingIntent` broadcast 1 s out did
    not arrive in 8 s). `setAlarmClock` throws `IllegalArgumentException` (no codec).
  - `Handler.postDelayed` works (it is plain in-process ART).
- **WorkManager 2.9.1 initialises and mostly works**, because its own `GreedyScheduler` runs
  unconstrained work in-process. What breaks is exactly the part agents want to test: work with a
  network/charging constraint and retry-with-backoff stay `ENQUEUED`, because WorkManager hands them to
  JobScheduler, which is a no-op here. The honest cause for the network case is real: Raydo's default
  network is not `VALIDATED` unless the `network` module is attached (`connectivity.rs`), and
  WorkManager requires `isConnected && isValidated`.
- The fix is a small module that owns the system side of JobScheduler and AlarmManager state,
  lets the agent list pending work, run one job or alarm now through the app's real `JobService` /
  `PendingIntent` receiver, and states in every result which constraints were satisfied or forced.
- Decided: core honesty fixes first (option (d): pending-list round trip, schedule validation,
  `setAlarmClock` codec; no module), then a `system.jobs` module (`off` default, `scripted`) and a
  `system.battery` module. No virtual clock, no guest clock shifting. Never fake a pass: a job whose
  constraints are not met does not run unless the agent forces it, and a forced run says so.

## 2. How apps schedule background work on API 34

Sources: AOSP android-14.0.0_r75 (`apex/jobscheduler/**`, read with `git show` from the partial clone in
`.cache/aosp/base`; the sparse checkout does not carry that directory), plus the real
`androidx.work:work-runtime:2.9.1` classes (`javap` / `strings`).

| Mechanism | App API | System side (AOSP) | Delivery to the app | Notes |
|---|---|---|---|---|
| **JobScheduler** | `JobInfo.Builder(id, ComponentName).set...().build()`, `JobScheduler.schedule/enqueue/cancel/getAllPendingJobs/getPendingJob` | `IJobScheduler` (`schedule(namespace, JobInfo)`, `enqueue(namespace, JobInfo, JobWorkItem)`, `cancel`, `getAllPendingJobs` returning `Map<namespace, ParceledListSlice<JobInfo>>`, `getPendingJob`...). `JobSchedulerService` validates the service: exists, same uid, `BIND_JOB_SERVICE` (`JobSchedulerService.java:4804-4824`, `IllegalArgumentException`), at most 150 jobs per uid (`:188`, `:1889`) | `JobServiceContext` binds the app's `JobService` (`bindServiceAsUser`, `BIND_AUTO_CREATE`, `JobServiceContext.java:430-452`), then calls oneway `IJobService.startJob(JobParameters)`; the app answers through `IJobCallback` (`acknowledgeStartMessage(jobId, ongoing)`, `jobFinished(jobId, reschedule)`, `dequeueWork`, `completeWork`). `JobService.onStartJob` runs on the app's main thread; returning `true` means "still working" until `jobFinished` | AOSP already ships a "run now" precedent: `cmd jobscheduler run [-f\|--force] [-s\|--satisfied] pkg id` (`JobSchedulerShellCommand.java:170-228`, `JobSchedulerService.executeRunCommand:5410`). Plain `run` ignores some constraints; `-f` forces all; `-s` requires all; unmet and not forced returns `CMD_ERR_CONSTRAINTS` |
| **Constraints** | `setRequiredNetworkType/setRequiredNetwork`, `setRequiresCharging`, `setRequiresDeviceIdle`, `setRequiresBatteryNotLow`, `setRequiresStorageNotLow`, `addTriggerContentUri`, `setMinimumLatency`, `setOverrideDeadline` | `ConnectivityController` (requests `INTERNET` + **`VALIDATED`**, `JobInfo.java:1523-1533`), `BatteryController`, `IdleController`, `StorageController`, `ContentObserverController`, `TimeController`; `QuotaController` and `DeviceIdleJobsController` add standby/Doze limits | n/a | Functional constraints can be overridden by `run -f`; time constraints are `minimum latency` and `deadline`; a missed deadline runs the job regardless |
| **Backoff** | `setBackoffCriteria(initial, LINEAR\|EXPONENTIAL)`; `JobService.jobFinished(params, wantsReschedule=true)` or `onStopJob` returning `true` | `getRescheduleJobForFailureLocked` (`JobSchedulerService.java:3021-3092`): linear `initial * attempts`, exponential `scalb(initial, attempts-1)`, floor 10 s (`MIN_BACKOFF_MILLIS`), cap 5 h (`MAX_BACKOFF_DELAY_MILLIS`), default 30 s / exponential | `earliestRuntime = now + delay`; the job is pending again with that latency | Periodic jobs: minimum period 15 min, flex 5 min (`JobInfo.java:210-221`) |
| **AlarmManager** | `set`, `setExact`, `setAndAllowWhileIdle`, `setExactAndAllowWhileIdle`, `setInexactRepeating`, `setAlarmClock`, `set(type, t, tag, OnAlarmListener, Handler)` | `IAlarmManager.set(pkg, type, trigger, window, interval, flags, PendingIntent, IAlarmListener, tag, WorkSource, AlarmClockInfo)` (code 1); `AlarmManagerService` batches inexact alarms, enforces `SCHEDULE_EXACT_ALARM`, throttles `ALLOW_WHILE_IDLE` (72 per hour, `:778-780`) | PendingIntent: `alarm.operation.send(ctx, 0, intent.putExtra(EXTRA_ALARM_COUNT, count), ...)` (`:5623`); listener: oneway `IAlarmListener.doAlarm(IAlarmCompleteListener)` (`:5659`) | Types: `RTC*` use the wall clock, `ELAPSED_REALTIME*` the boot clock. `setTime` is a system operation |
| **WorkManager 2.9.1** | `WorkManager.enqueue(OneTime\|PeriodicWorkRequest)` with `Constraints` and `BackoffPolicy` | Own Room DB; `androidx.startup.InitializationProvider` runs `WorkManagerInitializer` at process start; schedulers = `GreedyScheduler` (in-process, runs work whose constraints are met by in-process `ConstraintTracker`s) **and** `SystemJobScheduler` (a `JobInfo` per work spec, class `SystemJobService`, extras carry the work spec id); `ForceStopRunnable` and `RescheduleReceiver` re-register work after a force stop or boot | `SystemJobService.onStartJob` -> `WorkManagerImpl.startWork`. In-process trackers: network via `ConnectivityManager` callback (`NetworkConnectedController` needs `isConnected && isValidated`), charging/battery-not-low/storage-not-low via **sticky broadcasts** (`ACTION_BATTERY_CHANGED`, `DEVICE_STORAGE_LOW`) | `WorkerWrapper` refuses to run periodic or backed-off work before its scheduled wall time ("Delaying execution for %s because it is being executed before schedule", string in `WorkerWrapper.class`). So "run the job now" alone does not fast-forward WorkManager backoff; the wall clock must also have passed |
| **Handler / threads** | `postDelayed`, `Timer`, `ScheduledExecutorService` | none (in-process) | n/a | Already real in Raydo; deterministic only by waiting |
| **Foreground service** | `startForegroundService` + notification | `ActiveServices` | n/a | Not scheduling; shipped as started services (STARTSVC, `service_start.rs`, see `AGENT_GUIDE.md` limits). WorkManager's `SystemForegroundService` rides on it |

Constraint semantics worth stating plainly:

- **Network**: the job needs a network that satisfies `INTERNET` and `VALIDATED` (plus `NOT_METERED` or
  `NOT_ROAMING` when asked). "Connected" alone is not enough.
- **Charging / battery not low / storage not low / idle**: platform state the job scheduler reads
  (battery service, storage, device-idle controller).
- **Backoff**: applies only after a failure (`jobFinished(reschedule=true)`, a crash, a timeout);
  it never applies to a first run.
- **Time**: `minimum latency` delays the first run, `deadline` forces it even if functional constraints
  are unmet, periodic jobs re-arm after each run.

## 3. What Raydo does today

Code: `crates/raydo-services/src/extras.rs` (`JobSchedulerService` line 420, `AlarmService` line 233),
registered by `core` in `registry.rs:133,137,820,833`; JobInfo payload skipped opaquely in `codec.rs:158-163`;
PendingIntent sender machinery in `pending_intent.rs` and `ams.rs:2362` (`send_pending_intent`), already
used by the `system.notifications` module for `tap`.

### Measured with a framework-only probe (`jobs-probe`, ART, no modules)

```
getSystemService(jobscheduler) => android.app.JobSchedulerImpl      getSystemService(alarm) => android.app.AlarmManager
js.schedule(id=1..5, various constraints, periodic, backoff) => 1 (RESULT_SUCCESS) for all five
js.getAllPendingJobs().size()  => 0          <- Android: 5
js.getPendingJob(1)            => null       <- Android: the JobInfo
js.getPendingJobReason(1)      => 0
am.canScheduleExactAlarms()    => true
am.set / setExact / setAndAllowWhileIdle / setExactAndAllowWhileIdle / setInexactRepeating => accepted
am.setAlarmClock(+1s)          => THROW IllegalArgumentException: "bad request for android.app.IAlarmManager::set:
                                  arg 10 (AlarmManager$AlarmClockInfo): no parcelable codec"
am.set(listener, +1s)          => accepted
am.getNextAlarmClock()         => null
Handler.postDelayed(1500 ms)   => fired
after 8 s: no JOB-STARTED, no ALARM-FIRED (receiver and listener), getAllPendingJobs().size() still 0
```

### Measured with WorkManager 2.9.1 (`wm-probe`, real work-runtime and Room from the owner's Gradle cache; local only)

```
WM-WrkMgrInitializer: Initializing WorkManager with default configuration.     (InitializationProvider ran)
WM-Schedulers: Created SystemJobScheduler and enabled SystemJobService
WM-BatteryChrgTracker: getInitialState - null intent received                   (no sticky ACTION_BATTERY_CHANGED)
WORK-RAN ok         (no constraints, run immediately by GreedyScheduler)        -> SUCCEEDED
WORK-RAN periodic   (first run of a PeriodicWorkRequest, same path)             -> ENQUEUED for the next period
WORK-RAN retry attempt=0 -> Result.retry()                                      -> ENQUEUED, attempts=1, never ran again in 8 s
net (NetworkType.CONNECTED)                                                     -> ENQUEUED, never ran
charging (requiresCharging)                                                     -> ENQUEUED, never ran
JobScheduler pending as Raydo reports it                                         -> 0
```

### Findings per API

| API | Today | Honest? | Gap |
|---|---|---|---|
| `JobScheduler.schedule/enqueue` | Records `(namespace, id)` only; always `RESULT_SUCCESS` | Partly | Never validates the service (Android throws `IllegalArgumentException` for a missing service or one without `BIND_JOB_SERVICE`); no 150-job cap; the handler treats arg 0 as "package" but arg 0 of `schedule`/`enqueue` is the **namespace** in API 34 (`IJobScheduler.aidl`), so records are not keyed by package; the `JobInfo` is not decoded |
| `getAllPendingJobs`, `getPendingJob`, `getAllPendingJobsInNamespace` | Always empty / `null` | **No**: contradicts the app's own just-accepted `schedule` | WorkManager's `SystemJobScheduler.reconcileJobs` reads this on start and treats its own jobs as missing |
| `cancel`, `cancelAll` | Updates the list nobody reads | Yes (consistent) | none beyond the above |
| Job execution (`JobService` bind + `startJob`) | Never | Honest as "nothing runs", but there is no way to ask | The feature |
| `AlarmManager.set*` with `PendingIntent` | Records `(package, type)`; the sender binder, trigger time, flags are dropped | Partly | Nothing can fire it later; `PendingIntent.getBroadcast(NO_CREATE)` works, so the sender exists in `AmsState.intent_senders` |
| Alarm firing | Never | Honest as "nothing runs" | The feature |
| `setAlarmClock`, `getNextAlarmClock` | Throws `IllegalArgumentException` / `null` | **No** | `AlarmClockInfo` has no codec; `ACTION_NEXT_ALARM_CLOCK_CHANGED` never sent |
| `set(type, t, tag, OnAlarmListener, Handler)` | Accepted, never called | Honest as "nothing runs" | `IAlarmListener` binder not retained |
| `canScheduleExactAlarms` / `hasScheduleExactAlarm` | Always `true` | Differs from Android 14 default for new installs targeting 33+ (denied until granted; stated in the Android 14 behaviour-change notes, **not verified in the AOSP source here**) | Open question D6 |
| Sticky `ACTION_BATTERY_CHANGED` | `registerReceiver(null, filter)` returns `null` (`ams.rs:2667-2691`: no sticky store) | Honest ("no sticky store") but breaks every constraint tracker | Battery/storage platform state does not exist |
| Network constraint | Default network is up but not `VALIDATED` unless the `network` module is attached | **Yes**, and deliberate (`connectivity.rs:27`) | With `network:real` the capability is added (`default_capabilities_bits`), not re-measured here (`pasta` is not on PATH in this environment) |
| Doze, standby buckets, quotas | `power` answers "not idle, not power save" | Yes for a mains-powered host | Not modelled; stays so (label it) |

## 4. Design

### 4.1 What the system side has to do (the pieces any option needs)

1. **Keep what the app asked for.** Decode `JobInfo` far enough to know: id, namespace, service
   component, constraint flags, network request, minimum latency, deadline, periodic interval/flex,
   backoff policy/initial, persisted/expedited/user-initiated flags; keep the raw parcel bytes so
   `getAllPendingJobs` can echo the exact `JobInfo` back (no schema drift). Keep alarms as
   `(package, type, trigger, window, interval, flags, sender binder | listener binder + tag | AlarmClockInfo)`.
   The decode must follow the **image's** `JobInfo`/`AlarmClockInfo` field order, not r75 (IMAGE_ABI rule).
2. **Run a job like `JobServiceContext`**: system -> app bind of the job's service
   (`bindService` equivalent), `IJobService.startJob(JobParameters)` with a host-minted `IJobCallback`
   node, handle `acknowledgeStartMessage` / `jobFinished` / `dequeueWork` / `completeWork`, unbind.
   Raydo already has the template: `a11y_bind.rs` (system binds an app service, receives the binder via
   `publishService`, calls it, serves a host-owned callback node) and `service_bind.rs`
   (`ActiveServices`). `JobParameters` needs a codec from the image.
3. **Fire an alarm like `AlarmManagerService.deliverAlarmsLocked`**: for a `PendingIntent`, call the
   existing `AmsState::send_pending_intent_with_fill_in` with `EXTRA_ALARM_COUNT`
   (immutable senders ignore the fill-in, same as AOSP, `pending_intent.rs`); for a listener,
   deliver oneway `IAlarmListener.doAlarm(IAlarmCompleteListener)` with a host-minted completion node.
4. **Constraint state with an explicit source per constraint**, read by one function used by `list`,
   `run` and auto-run:

   | Constraint | Source today | Source with this plan |
   |---|---|---|
   | network any / unmetered / not roaming | `ConnectivityState` default-network up flag + `VALIDATED` bit (`network` module `real` adds it; `offline` removes the network and fires `onLost`) | same, read live; never overridden silently |
   | charging, battery-not-low, storage-not-low, idle | none (no battery service, no sticky store, `power` says not idle) | read from the new `system.battery` module (D4=B), whose state the agent sets; label `battery-module` (when that module is off: `unknown`, treated as unsatisfied). Scripted `idle` feeds `system.jobs` only; `PowerManager` keeps its mains-powered answers (parity deferred) |
   | content URI trigger | `ContentObserver` exists in the content module | out of MVP; reported as `unsupported_constraint` if present |
   | minimum latency, deadline, backoff, period | n/a | compared against the real clock and reported in `list`; the agent decides when to `run` |

5. **No clock of its own** (D3): due times come from the real clock; the guest clock is never shifted.

### 4.2 Options (historical analysis; the decision is in section 9)

**(a) Scripted module, agent-driven (`system.jobs`, profile `scripted`).** The controller owns
JobScheduler and Alarm state. Nothing runs by itself. `list` shows each job/alarm with its due time and
which constraints block it; `run`, `fire` and `advance_clock` execute on demand.
- Cost: M (about 8 slices). Honesty: highest (everything the agent does is explicit and labelled).
  Determinism: full. Metrics: `off` 0 ms / 0 MiB (core keeps today's records); attached about
  2 MiB / 5 ms declared budget (same class as `sensors`/`notifications`), no thread, no process
  (the job runs in the app process the Session already has; a cold start only if the app is not running).
- Weakness: an app that expects Android to run its job by itself (the common real-device behaviour
  after network returns) will wait for the agent to say so. That is the point of "deterministic", but
  it differs from a phone.

**(b) Real-time scheduling only (profile `real`).** The controller runs a timer thread and a
constraint watcher and runs jobs/alarms the way a device would: when latency elapses and constraints
are satisfied.
- Cost: M-L. Honesty: high if constraints are real, but charging/idle/storage have no real source
  (D4), so most constrained jobs never become eligible. Determinism: poor (a 15 min periodic job or a
  30 s backoff means a 15 min / 30 s test). Metrics: one timer thread per attached session.
- Weakness: does not meet the item's goal (trigger on demand); cannot test "after 3 retries".

**(c) Hybrid (recommended): one engine, two drivers.** Build (a) first. The engine's clock source is a
parameter: `manual` (scripted: only `advance_clock`/`run`) or `wall` (real: a lazy timer thread plus
connectivity/constraint change callbacks call the same `tick`). `run`, `fire`, `list`, `advance_clock`
work in both. `real` is added only if an agent needs autonomous behaviour (D2).
- Cost: (a) + about 2 slices for `real`. Honesty and metrics as (a), thread only in `real`.

**(d) Core-only honesty fixes, no module.** Pending round trip, schedule validation, `setAlarmClock`
codec, caller-package fix. Cost: S (3 slices). Metrics: none. Does not let agents trigger anything,
but is required by (a)-(c) anyway and is a correctness fix exempt from the rewrite gate.
Ship these first regardless (slices J1a-J1c).

**(e) Run the image's real `services.jar` `JobSchedulerService`/`AlarmManagerService`** in a guest
process (reuse-ladder rung 1). The classes are present in the image (`dex/services/classes.dex`:
`Lcom/android/server/job/JobSchedulerService;`, `JobServiceContext`, `AlarmManagerService`). Rejected for
now: they are `SystemService`s that need `system_server` plumbing (`LocalServices` for
ActivityManager/PackageManager/UsageStats/DeviceIdle/AppStateTracker/Battery internals, `SystemServiceManager`,
settings and `DeviceConfig` observers), Raydo does not run `system_server`, and each attached session
would pay a JVM process (not measured, tens of MiB at best). It also does not give deterministic control
by itself (the AOSP `cmd jobscheduler run` precedent needs the shell-command plumbing). Owner may ask for
a feasibility spike (D5).

### 4.3 WorkManager and the network constraint

- WorkManager constraints are decided **in the app process** by its own trackers from platform state;
  JobScheduler is only the fallback that survives process death and drives retries/backoff scheduling.
  The deterministic lever for a live process is therefore the platform state, not `jobs run`:
  network constraint -> existing `network` module (`raydo_net online|offline`, `onAvailable`/`onLost` already
  delivered to `NetworkCallback`s, NET6); with `network:real` the default network gains `VALIDATED` and
  WorkManager's `NetworkConnectedController` is satisfied; charging/battery/storage -> needs sticky
  `ACTION_BATTERY_CHANGED` (D4).
- `jobs run` is the lever for the **JobScheduler path**: process was dead, WorkManager handed the spec to
  `SystemJobScheduler`, `SystemJobService.onStartJob` starts the work. `list` must show these jobs with
  the work spec id (it is in the `JobInfo` extras) so an agent can tell which WorkManager job is which.
- "Offline sync" scenario: enqueue sync while `network` is offline -> `list` says `blocked_by: [connectivity]`
  -> `raydo_net online` -> app's own trackers run it (real path); with the module off the agent must either
  attach `network` or `run` with `force: [connectivity]` and accept the label.
- A forced network job does not magically get a network: `JobParameters.getNetwork()` is `null` and the app's
  own HTTP calls fail honestly. `force` only bypasses the scheduler's gate.

### 4.4 Backoff and the clock (simplified by D3)

- There is **no virtual clock and no `advance_clock`**. The guest clock is never shifted, so
  `System.currentTimeMillis()` is the real wall clock.
- JobScheduler backoff is only **recorded and listed**: after a failed run the job's `list` entry shows
  `attempt` and the `eligible_at_ms` AOSP would compute (`getRescheduleJobForFailureLocked`: linear
  `initial * attempts`, exponential `scalb(initial, attempts-1)`, floor 10 s, cap 5 h, default 30 s
  exponential). It is not simulated: the agent calls `run` again when it wants the next attempt.
- WorkManager retry/backoff is tested by really waiting its minimum backoff (10 s): `WorkerWrapper`
  refuses to run backed-off work before its scheduled wall time, and that is real time here.
- Alarms are compared with the real clock only to report `trigger_at_ms` and `early_by_ms`; `fire`
  delivers an alarm now regardless of its trigger time, and says how early it was.

### 4.5 Honesty labels (zero false passes)

Every control result carries:

```
profile: scripted
constraints: {satisfied: [...], unsatisfied: [...], unknown: [...], forced: [...]}
```

Rules:
1. `run` without `force` on an unsatisfied constraint returns a structured error
   (`CONSTRAINT_UNSATISFIED`, lists the constraints), never a pass. This is AOSP's `CMD_ERR_CONSTRAINTS`.
2. `force: [..]` names exactly which constraints were bypassed. The `run` reply
   carries the per-job `forced` list (and `constraints.forced`), and each job
   `events` entry carries the same `forced` list. A generic verdict note cannot
   establish per-job constraints. A scenario asserts per-job `forced` on `run`
   and `events`, and `forced: []` demands honest satisfaction.
3. Battery/idle/storage values come from the `system.battery` module and are labelled as such; with that module off they are `unknown`, never silently `satisfied`. Scripted `idle` feeds `system.jobs` constraint evaluation only; `PowerManager` parity and new verdict fields are deferred.
4. A job that never acknowledges `startJob` within its timeout is `JOB_START_TIMEOUT`, not success;
   `onStartJob` returning `false` counts as finished; an exception in `onStartJob` is reported with the
   stack, and AOSP's reschedule-on-crash rule applies (backoff, attempt+1).
5. An alarm fired before its trigger carries `early_by_ms`; one past its trigger carries `due: true`.
6. Anything not modelled answers `UNSUPPORTED_ANDROID_API` (content-URI triggers, JobWorkItem queues in
   MVP, expedited quotas, Doze windows, `IUserVisibleJobObserver`), never silent success.
7. Module `off` keeps the core honesty-fix behaviour exactly: pending round trip works,
   nothing runs, `service_ctl` on `system.jobs` is `module is off`.

## 5. Decided delivery order

1. **Core honesty (no module, no metric cost)**: pending round trip, schedule validation with the AOSP
   exceptions, correct namespace/caller handling, `AlarmClockInfo` codec, retained alarm records.
   Jobs and alarms are accepted and listed but **never executed** until step 2; this is stated in the
   agent guide, never faked.
2. **`system.battery`** (sticky `ACTION_BATTERY_CHANGED` store, agent-set state) and **`system.jobs`
   scripted**: `list`, `run`, `fire`, `cancel_all`, `events`, with the labels in 4.5.
3. **Oracle runs** with the real WorkManager probe (local only), reported in `results/handoff/<TASK>/REPORT.md`.

Why scripted only: determinism and honesty come cheapest; nothing is attached unless asked
(`off` 0 ms / 0 MiB, no auto-attach). Why not a real-time scheduler: it cannot test retries or periodic
jobs in test time, and charging/idle/storage have no real source. Why not the image's real services
(option (e)): they need `system_server` plumbing Raydo deliberately does not run.

## 6. Control surface

No new MCP tool or scenario step: it is `raydo_service_ctl {module, op, args}` and the existing `service_ctl:`
scenario step (with `expect.ok/op/value`), documented by the generated `docs/MODULES.md`.
Module id `system.jobs` (provides `jobscheduler`, `alarm`; replaces core's handlers on attach and takes over
their recorded state, the same ownership hand-over `system.notifications`/`system.permissions` use).
Attach: `hot`, profiles `off`, `scripted`. Declared budget about 2 MiB / 5 ms.

| op | args | result / behaviour |
|---|---|---|
| `status` | none | profile, counts, battery source (`system.battery` attached or not), connectivity source |
| `list` | `{kind?: jobs\|alarms, package?}` | every job (`id`, `namespace`, `package`, `service`, `constraints`, `blocked_by`, `earliest_at_ms`, `deadline_at_ms`, `attempt`, `work_spec_id?`) and alarm (`id`, `type`, `trigger_at_ms`, `due`, `exact`, `idle_ok`, `repeat_ms`, `delivery: pending_intent\|listener\|alarm_clock`) |
| `run` | `{job_id, namespace?, package?, force?: [constraints] \| true}` | runs one job now like `JobServiceContext`; result `{ran, outcome: finished\|rescheduled\|timeout\|crashed, reschedule_in_ms?, constraints, forced}` where per-job `forced` lists the bypassed constraint names (a reschedule is recorded and listed, not simulated) |
| `fire` | `{alarm_id?, package?, tag?}` (optional filters; exactly one alarm must match; `tag` matches a listener alarm tag) | delivers one alarm now (PendingIntent send or `doAlarm`); `{delivered, early_by_ms, via}` |
| `stop` | `{job_id}` | `IJobService.stopJob` with a reason; reschedule rule recorded |
| `cancel_all` | `{package?}` | clears records (same as the app calling `cancelAll`) |
| `events` | `{limit?}` | history of job runs, stops, alarm fires, repeating re-arms, and bulk cancels; each job event lists per-job `forced` constraints (what a verdict cites) |
| `reset` | none | clears history (not the app's jobs) |

`system.battery` (separate module, D4=B): `status`, `set {charging?, level?, idle?, storage_low?}` (the agent sets
the state; broadcasts `ACTION_BATTERY_CHANGED` sticky, `ACTION_BATTERY_LOW/OKAY`, `ACTION_POWER_CONNECTED/DISCONNECTED`,
`DEVICE_STORAGE_LOW/OK`), `reset`. `battery_low` follows AOSP `BatteryService`: it enters when unplugged at
level <= 20 (`config_lowBatteryWarningLevel`), leaves on plug or level >= 25 (`config_lowBatteryWarningLevel` +
`config_lowBatteryCloseWarningBump`, 5), and `ACTION_BATTERY_OKAY` fires only after a sent low at close level.
The jobs module reads it; with it off, battery constraints are `unknown`.
Scripted `idle` feeds `system.jobs` only; `PowerManager` parity and new verdict fields are deferred.

Closed-schema discipline: unknown args are rejected (`ModuleRejected`), like the other modules.

## 7. Acceptance scenarios

New fixture `fixtures/apps/jobs-probe` (framework only, committed in J2): a `JobService` that logs and
counts runs on screen (`jobs_ran=N`), can return "still working" or "reschedule" on a switch
(intent extra / tap), a manifest `AlarmReceiver`, and buttons that schedule: job A (latency 1 h), job B
(`NETWORK_TYPE_ANY`), job C (backoff linear 10 s, fails once), alarm D (RTC +1 h, broadcast), alarm E
(listener). Screen shows `report`, `jobs_ran`, `alarms_fired`.

Positive (under `scenarios/`):

| Scenario | Services | Steps and assertions |
|---|---|---|
| `jobs-pending-roundtrip` (J1, module off) | none | launch; schedule A/B; text `pending=2`; `getPendingJob(1)` present; cancel B -> `pending=1`; `schedule` to a service without `BIND_JOB_SERVICE` -> text `IllegalArgumentException`. Proves the core honesty fixes with no module |
| `jobs-run-scripted` | `system.jobs: scripted` | `service_ctl list` -> job A and ongoing job; `jobs_ran=0` still true after 3 s; `run {job_id: 1}` (no network constraint) -> `ran: true`, text `jobs_ran=1`; ongoing job runs then `stop` -> `jobs_stopped=1` |
| `jobs-alarm-fire` | `system.jobs: scripted` | alarm D (RTC +1 h PendingIntent): `list` shows it, `fire {package}` delivers it with `via: pending_intent`, `early_by_ms` > 0, `alarms_fired=1`, and `events` records it |
| `jobs-constraints-labelled` | `system.jobs: scripted` | job B: `run` -> error `CONSTRAINT_UNSATISFIED` with `[connectivity]`; `run {force: [connectivity]}` -> `ran: true`, `forced: [connectivity]`, `getNetwork()` shown as `null` on screen; `system.battery set {charging: true}` then charging job: `run` -> satisfied without `forced`, `battery` source named in the result |
| `jobs-retry-backoff` | `system.jobs: scripted` | job C fails: `run` -> `outcome: rescheduled`, `reschedule_in_ms: 10000`, attempt 1 shown in `list`; a second `run` -> attempt 2 listed with `reschedule_in_ms: 20000` (linear: initial x attempts, formula of `getRescheduleJobForFailureLocked`); nothing is simulated or waited |
| `jobs-offline-sync` (`needs_env: [pasta]`) | `network: real`, `system.jobs: scripted` | `raydo_net offline`; schedule sync job B; `list` -> `blocked_by: [connectivity]`; `network online`; `list` -> eligible; `run` runs it, `forced: []`, text `synced=1` |
| `jobs-alarm-listener` | `system.jobs: scripted` | listener alarm E: `fire` -> real `OnAlarmListener.onAlarm` runs (text), completion node answered |
| `battery-transitions` | `system.battery: scripted` | jobs-probe dynamically registers a receiver before changing state; `set {charging: true}` -> `power_connected=1`; `set {charging: false, level: 20, storage_low: true}` -> `power_disconnected=1`, `battery_low=1`, `storage_low=1`; unchanged repeat and `set {level: 21}` broadcast no transition and add no counter (no battery-okay at warning+1); `set {level: 25, storage_low: false}` -> `battery_okay=1`, `storage_ok=1` |

Local-only oracles (real Google/third-party jars from the Gradle cache, never committed):
`wm-probe` against the modules: WorkManager `retry` work succeeds after its real 10 s minimum backoff; `net` work ENQUEUED -> `network online` (needs `pasta`) -> `SUCCEEDED`
without `force`. Results in `results/handoff/<TASK>/REPORT.md` with the log lines.

Negative (under `scenarios/negative/`, declared `expectation: fail` or `non_pass` and must never `pass`):

| Scenario | What it asserts wrongly |
|---|---|
| `jobs-run-unsatisfied-wrong` | after plain `run` of the network job with `network` off, asserts `ran: true` and `jobs_ran=1` (proves Raydo does not pretend a constraint was met) |
| `jobs-forced-not-labelled-wrong` | after a forced run, asserts `forced: []` (proves the label cannot be dropped) |
| `jobs-alarm-early-wrong` | asserts the alarm fired with no `fire` (proves nothing runs by itself in `scripted`) |
| `jobs-off-wrong` | `non_pass` pinned to `INVALID_ARGUMENT` (underlying `SERVICE_MODULE_REJECTED`): with `system.jobs` off, asserts `service_ctl system.jobs list` returns `ok: true` and `alarms: []` (the `module is off` rejection, never fake success) |
| `battery-transitions-wrong` | after an unchanged repeat of the low-battery state, expects a second `ACTION_BATTERY_LOW` callback (`battery_low=2`) and must fail with `ASSERTION_FAILED` |

Unit tests (crate level, not scenarios): backoff formula table (linear/exponential, floor, cap, default),
`JobInfo` codec round trip against bytes captured from the image, `AlarmClockInfo` codec, constraint
evaluator truth table, and the "unknown arg rejected" test.

## 8. Slice plan (each at most about 60 minutes of agent work)

Common: `source tools/dev/agent-env.sh; export CARGO_TARGET_DIR=$PWD/.cache/target`; heavy runs through
`tools/guard/guarded.sh`; after doc or API edits run
`cargo test -p raydo-mcp --test docs --test guide --test documentation_args` and
`cargo test -p raydo-services --test modules_doc`; regenerate `docs/MODULES.md` with
`cargo run -p raydo-services --example gen-modules-docs > docs/MODULES.md`; update
`docs/explorer/explorer.html` and `docs/internals/decisions.md` when the module lands.

| Slice | Content | Files | Done when |
|---|---|---|---|
| ~~J0~~ | dropped (D3: no guest clock shifting) | | |
| J1a | **Implemented in `feat/jobs-core`.** Decode `JobInfo` (image field order) keeping raw bytes; `getAllPendingJobs`, `getPendingJob`, `getAllPendingJobsInNamespace`, `cancel*` round trip; namespace handled as arg 0 | `codec.rs`, `extras.rs`, `parcelable.rs` | `jobs-pending-roundtrip` first half passes, unit test against captured image bytes |
| J1b | **Implemented in `feat/jobs-core`.** `schedule` validation (missing service, uid, `BIND_JOB_SERVICE` -> `IllegalArgumentException`; 150 cap -> failure) via the PMS service table; caller package from the transaction's process | `extras.rs`, `pms.rs` (read-only helper), `host.rs` | scenario second half passes; negative `jobs-off-wrong` part passes |
| J1c | **Implemented in `feat/jobs-core`.** Alarm records keep trigger/window/interval/flags/sender; `AlarmClockInfo` codec; `setAlarmClock`, `getNextAlarmClock`, `remove`, `removeAll` consistent | `extras.rs`, `codec.rs`, `parcelable.rs` | probe `setAlarmClock` no longer throws; `getNextAlarmClock` returns it; `ACTION_NEXT_ALARM_CLOCK_CHANGED` sent |
| J2 | **Implemented in `feat/jobs-core`.** Fixture `jobs-probe` + `build-apps.sh` entry + scenario shells | `fixtures/apps/jobs-probe`, `tools/build/build-apps.sh`, `scenarios/` | APK builds; `jobs-pending-roundtrip` runs green |
| J3a | Sticky-broadcast store in AMS + module `system.battery` (manifest, `status`, `set`, `reset`, `BatteryManager` properties, conformance kit) | `ams.rs`, `modules/battery.rs`, `modules/mod.rs`, `registry.rs`, `docs/MODULES.md` | `registerReceiver(null, ACTION_BATTERY_CHANGED)` returns the sticky intent; modules doc green |
| J3b | Module `system.jobs` skeleton: manifest, profiles `off`/`scripted`, hand-over of core state, `status`, `list`, `reset`; conformance kit (detach removes everything) | `modules/jobs.rs`, `modules/mod.rs`, `module.rs`, `registry.rs`, `docs/MODULES.md` | `modules_doc` green; `off` byte-identical to J1 behaviour; `list` shows jobs and alarms |
| J4 | Alarm firing: `fire` for PendingIntent alarms via `send_pending_intent_with_fill_in` (+`EXTRA_ALARM_COUNT`), repeating and `early_by_ms` | `modules/jobs.rs`, `ams.rs` (call only) | `jobs-alarm-fire` and `jobs-alarm-early-wrong` |
| J5 | Job execution: `JobParameters` codec, system->app bind (a11y_bind pattern), host `IJobCallback` node, `run`, `stop`, timeouts, result labels | `modules/jobs.rs`, `job_bind.rs` (new), `parcelable.rs` | `jobs-run-scripted` job half; timeout case returns `JOB_START_TIMEOUT` |
| J6 | Constraint evaluator + connectivity and battery readers; `CONSTRAINT_UNSATISFIED`; force labels | `modules/jobs.rs`, `connectivity.rs` (read accessor) | `jobs-constraints-labelled`, `jobs-run-unsatisfied-wrong`, `jobs-forced-not-labelled-wrong` |
| J7 | Backoff bookkeeping (record attempt, compute and list `eligible_at_ms`, periodic re-arm record; no simulation) | `modules/jobs.rs` | `jobs-retry-backoff`; backoff unit table |
| J8 | Listener alarms (`IAlarmListener.doAlarm`, completion node), `setAlarmClock` fire | `modules/jobs.rs`, `job_bind.rs` | `jobs-alarm-listener` |
| J9 | Offline-sync scenario and WorkManager oracle (local-only `wm-probe`), report with numbers | `scenarios/jobs-offline-sync.yaml`, `results/handoff/JOBS9/REPORT.md` | oracle shows `net` work running after `network online` without `force`; backoff behaviour recorded |
| J10 | `docs/AGENT_GUIDE.md` section, ADR line in `docs/internals/decisions.md`, explorer update | docs | doc tests green |
| ~~J11~~, ~~J12~~ | dropped (D2=A scripted only; D3 no guest clock shifting) | | |

Dependencies: J1x before J3b; J3a before J6; J3b before J4-J8; J5 before J7/J8; J6 before J7; J9 after J7.

## 9. Owner decisions (architectural), recorded 2026-12-01

| | Decision | Effect |
|---|---|---|
| D1 | **A**: one `system.jobs` module owning `jobscheduler` + `alarm` | one attach, one doc row |
| D2 | **A**: `scripted` only; nothing runs unless the agent says so | slice J11 dropped; no timer thread, ever |
| D3 | Owner asked "are we overcomplicating this?" -> **no guest clock shifting at all and no virtual clock / `advance_clock` in the MVP**. Agents run jobs (`run`) and fire alarms (`fire`) on demand; WorkManager retry/backoff is tested by waiting its real minimum backoff (10 s) | slices J0 and J12 dropped; J4/J7 simplified; JobScheduler backoff is only recorded/listed, not simulated |
| D4 | **B**: a new `system.battery` module (sticky `ACTION_BATTERY_CHANGED` store, charging/level/idle/storage-low state set by the agent) instead of scripted values inside the jobs module | new slice J3a; jobs module reads battery state from it; `set_constraint` removed |
| D5 | **A**: do not reuse the image's real scheduler services | Rust semantics ported from AOSP, labelled |
| D6 | **A**: keep `canScheduleExactAlarms` `true` for now | label it in `status` |

Rejected alternatives (kept for the record): module split in two (D1-B), `real` timer profile (D2-B/C),
opt-in `artshim` wall-clock offset (D3-B), scripted battery values inside the jobs module (D4-A),
`services.jar` mini system_server spike (D5-B), default-deny exact alarms (D6-B).

## 10. Repro (local only)

```
cd .cache/wt-jobs-spec            # worktree on branch spec/background-jobs
.cache/build-probe.sh jobs-probe                                   # framework-only probe
.cache/build-probe.sh wm-probe .cache/wmlibs                       # work-runtime 2.9.1 + Room + deps from ~/.gradle (never committed)
raydo verify --apk .cache/apks/jobs-probe.apk --engine art --artifacts .cache/out/jobs-probe .cache/jobs-probe.yaml
grep -E 'RaydoJobsProbe|RaydoWmProbe|WM-' .cache/out/*/logs/logcat.txt
```

The `raydo` binary was the one built from `origin/main` 2974cbce7 in the sibling worktree. The probes and
the Gradle-cache jars are local scratch under `.cache/`; only this document is committed.

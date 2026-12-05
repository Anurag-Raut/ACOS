# Background Jobs & Alarms — Slice J8 (Listener Alarms + `setAlarmClock` Firing)

- **Branch**: `feat/jobs-j8-listener-alarms` (from `main` `4072dad5d`)
- **Plan**: `docs/BACKGROUND_JOBS_PLAN.md` (Slice J8)

## Summary of Changes

1. **Listener alarm dispatch & host `IAlarmCompleteListener` node (`crates/acos-services/src/alarm_manager.rs`, `crates/acos-services/src/modules/jobs.rs`, `crates/acos-services/src/host.rs`)**
   - Verified API 34 wire formats directly from the image's `framework.jar` (`dexdump`):
     - `android.app.IAlarmListener`: `doAlarm(in IAlarmCompleteListener callback)` (transaction code `1`, `oneway`, `writeInterfaceToken("android.app.IAlarmListener")` + `writeStrongBinder`).
     - `android.app.IAlarmCompleteListener`: `alarmComplete(in IBinder who)` (transaction code `1`, synchronous, `writeInterfaceToken("android.app.IAlarmCompleteListener")` + `writeStrongBinder`, no-exception reply).
     - `android.app.AlarmManager$ListenerWrapper`: `doAlarm` stores `mCompletion` and posts `this` to `mExecutor`; `run()` invokes `mListener.onAlarm()` and reports `mCompletion.alarmComplete(this)` in a `finally` block.
   - Added `AlarmCompletion` (`Mutex` + `Condvar` completion/detach state with bounded wait) and `AlarmCompleteListenerNode` (`ServiceObject` dynamic node serving `android.app.IAlarmCompleteListener`) in `crates/acos-services/src/alarm_manager.rs`.
   - Replaced the `UNSUPPORTED_ANDROID_API` listener branch in `system.jobs` `fire` (`crates/acos-services/src/modules/jobs.rs`) with real `IAlarmListener.doAlarm(complete_listener_binder)` dispatch:
     - Registers a host `IAlarmCompleteListener` dynamic node and queues a `PendingDelivery` to `alarm.listener`.
     - Removes one-shot listener alarms and releases their listener binder refs cleanly via `host.drain_alarm_released_refs()` (or re-arms repeating alarms with checked arithmetic before queuing).
     - Records `completed` dynamically from `AlarmCompletion` in both the `fire` result and `events` history without ever faking completion if the guest does not call `alarmComplete`.
     - Cleans up completed dynamic nodes automatically via `host.drop_dynamic_node(binder)` on `finished()` in `ServiceHost::transact_inner`, and drops any pending completion nodes and wakes waiters on `JobsModule::detach` and session teardown (`Drop`).
   - Updated `setAlarmClock` firing in `system.jobs` `fire` to report `via: "alarm_clock"` (with `EXTRA_ALARM_COUNT = 1`, one-shot removal, and `ACTION_NEXT_ALARM_CLOCK_CHANGED` broadcast).

2. **Bounded completion wait in ART launcher (`crates/acos-art/src/launch.rs`)**
   - Added `pending_alarm_completion` handoff on `ServiceHost` (zero overhead when `system.jobs` is `off`) and `alarm_completion` on `ServiceControlReply`.
   - After `control.submit` returns and `peer.tick()` delivers `doAlarm` to the guest, `launch.rs` waits boundedly (up to `frame_wait.min(5s)`, checking `child.try_wait()` every 50 ms) for `IAlarmCompleteListener.alarmComplete`, updating `reply["value"]["completed"]` honestly (`true` only if `alarmComplete` arrived).

3. **Docs, fixture app, unit tests, and real-ART scenario**
   - Regenerated `docs/MODULES.md` via `cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md`.
   - Updated `fixtures/apps/jobs-probe` (`res/layout/main.xml`, `MainActivity.java`) to add `alarm_e` (`AlarmManager.ELAPSED_REALTIME`, tag `"alarm-e"`, `OnAlarmListener`) and `listener_fired=N` in `counters` while preserving `jobs_ran`, `alarms_fired`, and `next_alarm_changed`.
   - Added `scenarios/jobs-alarm-listener.yaml`.
   - Added unit tests in `crates/acos-services/src/modules/jobs.rs` covering `IAlarmListener.doAlarm` parcel + `IAlarmCompleteListener` completion + node cleanup, `alarmComplete(null)` non-completion + detach cleanup, teardown cleanup, and `setAlarmClock` `via: "alarm_clock"` + `EXTRA_ALARM_COUNT = 1` + `ACTION_NEXT_ALARM_CLOCK_CHANGED`.

## Verification

### Unit, Conformance Kit, Doc, Clippy, and Layout Checks

- `cargo test -j 4 -p acos-services --lib` -> `279 passed; 0 failed; 0 ignored`
- `cargo test -j 4 -p acos-services --test module_kit --test modules_doc --test binder_refs` -> `25 passed` (`module_kit`), `2 passed` (`modules_doc`), `16 passed` (`binder_refs`)
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` -> `1 passed` (`docs`), `14 passed` (`guide`), `4 passed` (`documentation_args`)
- `cargo test -j 4 -p acos-art --lib` -> `261 passed; 0 failed; 1 ignored`
- `cargo clippy --no-deps -j 4 -p acos-services --lib` -> exit `0` (0 warnings in touched files)
- `cargo clippy --no-deps -j 4 -p acos-art --lib` -> exit `0` (0 warnings in touched files)

### Real-ART Scenarios (`acos verify --engine art`)

- `scenarios/jobs-alarm-listener.yaml`: `pass` (`12` steps, `fidelity=art-reference`, `jobs-probe.apk` sha256 `aca4611cef9f`, scenario sha256 `fb3a89e1c7c5`)
  - `list` showed `alarm_id: 1`, `kind: "listener"`, `type: "ELAPSED_REALTIME"`, `tag: "alarm-e"`.
  - `fire` returned `{"alarm_id": 1, "completed": true, "delivered": true, "due": false, "early": true, "early_by_ms": 3596712, "next_trigger_at_ms": null, "package": "dev.acos.fixtures.jobsprobe", "repeating": false, "tag": "alarm-e", "trigger_at_ms": 11549936, "type": "ELAPSED_REALTIME", "via": "listener"}`.
  - `events` returned `total: 1` with `via: "listener"`, `completed: true`, `delivered: true`; `counters` showed `listener_fired=1`.
  - Logcat:
    - `1796442389012     39  I AcosJobsProbe: alarm_e=set trigger=11549936`
    - `1796442392302     40  I AcosJobsProbe: LISTENER-FIRED alarm-e`
- `scenarios/jobs-alarm-fire.yaml`: `pass` (`12` steps, `fidelity=art-reference`, scenario sha256 `9a82ddae8e91`, `via: "pending_intent"`, `early_by_ms: 3596735`, `matched_receivers: 1`)
  - Logcat:
    - `1796442399196     40  I AcosJobsProbe: alarm_d=set trigger=1796445999196`
    - `1796442402462     41  I AcosJobsProbe: ALARM-FIRED alarm-d`
- `scenarios/jobs-pending-roundtrip.yaml`: `pass` (`28` steps, `fidelity=art-reference`, scenario sha256 `45872817f41c`, `core:real` only, `jobs_ran=0 alarms_fired=0`)
  - Logcat included `schedule_a=1`, `schedule_b=1`, `pending=2`, `cancel_b=done pending=1 job2=null`, `ns_schedule=1`, `bad_perm=IllegalArgumentException`, `missing=IllegalArgumentException`, `alarm_set=ok sender_exists=true alarm_cancel=ok`, `alarm_clock=set next_present=true next_matches=true show_intent=true`, `alarm_clock_cancel=done next=null`.
- `scenarios/battery-sticky.yaml`: `pass` (`13` steps, `fidelity=art-reference`, scenario sha256 `2b9e9144d7dd`)
- `scenarios/negative/jobs-alarm-early-wrong.yaml`: `fail` (`ASSERTION_FAILED` at step 4: `expected text containing "alarms_fired=1", got text "jobs_ran=0 alarms_fired=0 listener_fired=0 next_alarm_changed=0"`, matching `expectation: fail`)

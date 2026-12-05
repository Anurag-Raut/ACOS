# Background Jobs & Alarms — Slices J3b + J4 (`system.jobs` + PendingIntent Alarm Firing)

- **Branch**: `feat/jobs-j3b-j4-alarms` (from `main` `d5a7138f7`)
- **Plan**: `docs/BACKGROUND_JOBS_PLAN.md` (Slices J3b + J4)

## Summary of Changes

1. **`system.jobs` attachable module (`crates/acos-services/src/modules/jobs.rs`)**
   - Registered `JobsModule::new()` in `ModuleRegistry::standard()` (`crates/acos-services/src/module.rs`, exported from `crates/acos-services/src/modules/mod.rs`).
   - Manifest: `id = "system.jobs"`, default `Profile::Off`, supported `off` and `scripted`, `AttachMode::Hot`, `ram_mib = 2`, `startup_ms = 5`, `replaces = ["jobscheduler", "alarm"]`.
   - Shares the live core `JobState` and `AlarmState` handles exposed on `ServiceHost` (`crates/acos-services/src/host.rs`, wired in `crates/acos-services/src/registry.rs`).
   - Implements closed-schema control ops (rejecting unknown keys with `ServiceError::ModuleRejected`):
     - `status` (no args; `{profile, pending_jobs, pending_alarms, events, can_schedule_exact_alarms, auto_run}`)
     - `list` (`{package?, kind?}` where `kind` is `all` (default), `jobs`, or `alarms`; returns `{package, kind, jobs, alarms}`)
     - `fire` (`{alarm_id?, package?, tag?}` selecting exactly one pending alarm, firing its PendingIntent through the live `FireSender` with `android.intent.extra.ALARM_COUNT = 1`, reporting `early_by_ms`/`due`/`early` against RTC wall clock or `CLOCK_BOOTTIME` depending on alarm type, removing one-shot alarms and emitting `android.app.action.NEXT_ALARM_CLOCK_CHANGED` when the next alarm clock changes, re-arming repeating alarms (rejecting an unrepresentable next trigger before sending), reporting `delivered` from real evidence (`matched_receivers > 0` for broadcast senders), and rejecting missing, ambiguous, or listener alarms honestly)
     - `cancel_all` (optional `package`, removing matching pending jobs and alarms plus releasing alarm refs)
     - `events` (`{limit?}`; history of alarm fires and bulk cancels, retaining the latest 256 events with bounded strings) / `reset` (clearing module event history without wiping scheduled jobs or alarms)

2. **Core state helpers & AMS explicit manifest broadcast routing**
   - `crates/acos-services/src/job_scheduler.rs`: added `JobState::cancel_matching_package`.
   - `crates/acos-services/src/alarm_manager.rs`: added `AlarmState::remove_by_seq` and `AlarmState::remove_matching_package`.
   - `crates/acos-services/src/host.rs`: added `set_job_state`, `job_state`, `pms_state`, and made `drain_alarm_released_refs` public.
   - `crates/acos-services/src/ams.rs`:
     - `ManifestDb::resolve_receivers` now resolves explicit `intent.component` against manifest `<receiver>` declarations even when the receiver omits an `<intent-filter>` (stock `AlarmReceiver` case).
     - `AmsState::broadcast` skips dynamic `self.receivers` when `intent.component` is set so explicit actionless component PendingIntents do not misdeliver to dynamic action-only receivers.
     - Added regression unit test `ams::tests::explicit_component_broadcast_targets_manifest_receiver_only`.

3. **Docs, fixture app, conformance tests, and scenarios**
   - Regenerated `docs/MODULES.md` via `cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md`.
   - Updated module counts and `system.jobs` summary in `docs/explorer/explorer.html`.
   - Added `the_jobs_module_passes_the_conformance_kit` in `crates/acos-services/tests/module_kit.rs` and 6 unit tests in `crates/acos-services/src/modules/jobs.rs`.
   - Added `alarm_d` button (schedules `AlarmManager.RTC` at `+3_600_000L` ms via PendingIntent requestCode `8`, extra `tag = "alarm-d"`) in `fixtures/apps/jobs-probe/res/layout/main.xml` and `fixtures/apps/jobs-probe/src/dev/acos/fixtures/jobsprobe/MainActivity.java`.
   - Added real-ART scenarios:
     - `scenarios/jobs-alarm-fire.yaml`
     - `scenarios/negative/jobs-alarm-early-wrong.yaml`
     - `scenarios/negative/jobs-off-wrong.yaml`

## Verification

### Unit, Conformance Kit, Doc, and Clippy Checks

- `cargo test -j 4 -p acos-services --lib modules::jobs::tests` -> `6 passed; 0 failed`
- `cargo test -j 4 -p acos-services --lib ams::tests` -> `33 passed; 0 failed`
- `cargo test -j 4 -p acos-services --test module_kit -- the_jobs_module_passes_the_conformance_kit` -> `1 passed; 0 failed`
- `cargo test -j 4 -p acos-services --test modules_doc` -> `2 passed; 0 failed`
- `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` -> `1 passed` (`docs`), `4 passed` (`documentation_args`), `14 passed` (`guide`)
- `cargo clippy --no-deps -j 4 -p acos-services` -> exit `0` (0 warnings in touched/new files)

### Real-ART Scenarios (`acos verify --engine art`)

- `scenarios/jobs-pending-roundtrip.yaml`: `pass` (`28` steps, `fixtures/build/apps/jobs-probe.apk` sha256 `3d248acda459`, scenario sha256 `45872817f41c`).
- `scenarios/jobs-alarm-fire.yaml`: `pass` (`12` steps, `fire` returned `alarm_id: 1`, `package: "dev.acos.fixtures.jobsprobe"`, `type: "RTC"`, `trigger_at_ms: 1796439505779`, `early_by_ms: 3596733`, `delivered: true`, `due: false`, `early: true`, `repeating: false`, `fill_in_ignored: true`, `via: "pending_intent"`, `intent.component: "dev.acos.fixtures.jobsprobe/dev.acos.fixtures.jobsprobe.AlarmReceiver"`; logcat recorded `I AcosJobsProbe: alarm_d=set trigger=1796439505779` and `I AcosJobsProbe: ALARM-FIRED alarm-d`).
- `scenarios/negative/jobs-alarm-early-wrong.yaml`: `fail` (`ASSERTION_FAILED` at step 4: `expected text containing "alarms_fired=1", got text "jobs_ran=0 alarms_fired=0 next_alarm_changed=0"`; verdict note `negative control failed exactly as declared (ASSERTION_FAILED / None)`).
- `scenarios/negative/jobs-off-wrong.yaml`: `error` (`INVALID_ARGUMENT` / `art_code: "SERVICE_MODULE_REJECTED"` at step 2: `service module system.jobs: module is off, so "list" was not applied (no fake success)`; verdict note `negative control failed exactly as declared (INVALID_ARGUMENT / None)`).

# JOBS9 + JOBS10 Handoff Report — Offline-Sync, WorkManager 2.9.1 Oracle, and Docs/Explorer

Branch: `feat/jobs-j9-j10-oracle-docs` (from `main` `f11ca5747`)  
Date: 2026-12-06  
Engine: Real Google ART (`acos verify --engine art`, API 34 x86_64, `fidelity: art-reference`)

---

## 1. Slice J9: `scenarios/jobs-offline-sync.yaml` (Real ART)

`scenarios/jobs-offline-sync.yaml` (`needs_env: [pasta]`, `services: [network: real, system.jobs: scripted]`) ran against `fixtures/build/apps/jobs-probe.apk` (with minimal `synced=1` indicator in `ProbeJobService.java` when `p.getNetwork() != null`) and passed end-to-end:

- **Verdict:** `status: "pass"`, `fidelity: "art-reference"`, `wall_ms: 3291`, `peak_rss_bytes: 39612416` (~37.8 MiB)
- **Step evidence:**
  - `network` `offline` (`46 ms`): `{action: "offline", session: {address: "10.163.1.2", offline: true, veth: "acosv1"}}`
  - Schedule Job B (`id: 2`, `NETWORK_TYPE_ANY`): `report` = `"schedule_b=1"`; after `1500 ms` wait, `counters` = `"jobs_ran=0 alarms_fired=0 listener_fired=0 next_alarm_changed=0"`
  - `system.jobs` `list` while offline (`1 ms`): `id: 2`, `blocked_by: ["connectivity"]`, `connectivity_source: "network"`, `constraints.unsatisfied: ["connectivity"]`
  - `system.jobs` `run {job_id: 2}` while offline (`0 ms`): `ok: false`, `code: "CONSTRAINT_UNSATISFIED"`, `unsatisfied: ["connectivity"]`
  - `network` `online` (`25 ms`): `{action: "online", session: {offline: false}}`
  - `system.jobs` `list` while online (`1 ms`): `id: 2`, `blocked_by: []`, `connectivity_source: "network"`, `constraints.satisfied: ["connectivity"]`
  - `system.jobs` `run {job_id: 2}` without `force` (`3 ms`): `ran: true`, `outcome: "finished"`, `forced: []`, `connectivity_source: "network"`, `constraints.satisfied: ["connectivity"]`
  - UI confirmation (`288 ms` + `3 ms`): `counters` contains `jobs_ran=1`, `job_status` = `"job_id=2 network=100 fail_reschedule=false synced=1"`
- **Guest logcat lines:**
  - `I AcosJobsProbe: schedule_b=1`
  - `I AcosJobsProbe: JOB-STARTED id=2 ongoing=false network=100 fail_reschedule=false`

---

## 2. Local-Only WorkManager 2.9.1 Oracle (`wm-probe.apk`)

Tested the local scratch `wm-probe.apk` (`/home/Qui/Projects/acos/.cache/wt-jobs-spec/.cache/apks/wm-probe.apk`, sha256 `5a556781a50d`, never committed) against the newly built `acos` binary in `/tmp/acos-jobs9-oracle` (deleted before cleanup).

### 2a. `network: real` (online at launch) + `system.jobs: scripted`
- **Verdict:** `pass`, `wall_ms: 8643`, `peak_rss_bytes: 46313472` (~44.2 MiB)
- With `network: real` attached and online at launch, WorkManager's `GreedyScheduler` (`NetworkConnectedController`) observed `isConnected && isValidated` immediately and executed `NetWorker`:
  ```text
  D WM-WrkMgrInitializer: Initializing WorkManager with default configuration.
  D WM-PackageManagerHelper: androidx.work.impl.background.systemjob.SystemJobService enabled
  D WM-Schedulers: Created SystemJobScheduler and enabled SystemJobService
  I AcosWmProbe: WorkManager.getInstance => androidx.work.impl.WorkManagerImpl
  I AcosWmProbe: enqueued 5; JobScheduler pending (ACOS view) = 0
  E WM-BatteryChrgTracker: getInitialState - null intent received
  I AcosWmProbe: WORK-RAN net attempt=0
  I WM-WorkerWrapper: Worker result SUCCESS for Work [ id=4086d762-0c84-49ea-9734-a4f1d891d362, tags={ dev.acos.fixtures.wmprobe.Workers$NetWorker, net } ]
  I AcosWmProbe: STATES
  ok=SUCCEEDED attempts=1
  net=SUCCEEDED attempts=1
  retry=ENQUEUED attempts=1
  charging=ENQUEUED attempts=0
  periodic=ENQUEUED attempts=0
  ```
- `system.jobs` `list` showed the remaining `charging` job (`id: 3`, `work_spec_id: "ffc7b3d1-502c-488f-a1fa-af774330c855"`, `blocked_by: ["charging"]`, `connectivity_source: "network"`).
- **Caveat observed:** Calling `service_ctl {module: network, op: offline}` *before* `launch {clear_state: true}` did not keep `default_up=false` across session initialization, and `wm-probe` enqueues `net` directly in `MainActivity.onCreate` without an interactive button, so `wm-probe` alone does not exercise a mid-process `network: real` `offline -> online` transition (covered instead by `jobs-offline-sync.yaml`).

### 2b. `network` off (`connectivity_source: "core"`) + `system.jobs: scripted` + 22 s real wait (`net` + `retry` backoff)
- **Verdict:** `pass`, `wall_ms: 34712`, `peak_rss_bytes: 46952448` (~44.8 MiB)
- **Network-constrained `net` work (`id=54469a2d-5c9b-4eed-98c7-2c5caf0b2e21`):**
  - Remained `ENQUEUED` (`attempts=0`) because `core` connectivity lacks `VALIDATED`.
  - Listed in `system.jobs` (`job_id: 1`, `work_spec_id` decoded, `blocked_by: ["connectivity"]`, `connectivity_source: "core"`).
  - Unforced `system.jobs run {job_id: 1}` failed honestly with `CONSTRAINT_UNSATISFIED` (`unsatisfied: ["connectivity"]`).
  - Forced `system.jobs run {job_id: 1, force: ["connectivity"]}` bound `SystemJobService` and ran `NetWorker` to `SUCCEEDED`:
    ```text
    1796534637963 I AcosWmProbe: WORK-RAN net attempt=0
    1796534637963 I WM-WorkerWrapper: Worker result SUCCESS for Work [ id=54469a2d-5c9b-4eed-98c7-2c5caf0b2e21, tags={ dev.acos.fixtures.wmprobe.Workers$NetWorker, net } ]
    ```
- **Retry / 10 s minimum linear backoff (`id=7218c269-d938-4790-8c60-a43f68482043`):**
  - Attempt 0 ran on launch and returned `Result.retry()`; WorkManager's in-process scheduler fired Attempt 1 after **10,002 ms** (real 10 s minimum backoff), which returned `Result.retry()` again and scheduled `JobInfo` `id: 5` (`backoff_policy: "linear"`, `initial_backoff_ms: 10000`, `min_latency_ms: 19998`):
    ```text
    1796534629201 I AcosWmProbe: WORK-RAN retry attempt=0
    1796534629201 I WM-WorkerWrapper: Worker result RETRY for Work [ id=7218c269-d938-4790-8c60-a43f68482043, tags={ dev.acos.fixtures.wmprobe.Workers$RetryWorker, retry } ]
    1796534639203 I AcosWmProbe: WORK-RAN retry attempt=1
    1796534639203 I WM-WorkerWrapper: Worker result RETRY for Work [ id=7218c269-d938-4790-8c60-a43f68482043, tags={ dev.acos.fixtures.wmprobe.Workers$RetryWorker, retry } ]
    ```
  - Running `system.jobs run {job_id: 5}` **before** the 20 s backoff elapsed bound `SystemJobService` and returned `outcome: "rescheduled"`, `wants_reschedule: true`, `attempt: 1`, `reschedule_in_ms: 10000` (WorkManager refused early execution and requested reschedule).
  - After waiting 22 s real wall time, WorkManager fired Attempt 2 at **+20,003 ms** after Attempt 1 and reached `SUCCEEDED`, clearing `job_id: 5` from `system.jobs list`:
    ```text
    1796534659206 I AcosWmProbe: WORK-RAN retry attempt=2
    1796534659207 I WM-WorkerWrapper: Worker result SUCCESS for Work [ id=7218c269-d938-4790-8c60-a43f68482043, tags={ dev.acos.fixtures.wmprobe.Workers$RetryWorker, retry } ]
    ```

### 2c. Caveat on `wm-probe.apk` + `system.battery` hot-attach
- Hot-attaching `system.battery` and calling `set {charging: true}` delivered the real `ACTION_POWER_CONNECTED` broadcast to `wm-probe`'s manifest receiver `ConstraintProxy$BatteryChargingProxy`, which crashed with `java.lang.NoClassDefFoundError: Failed resolution of: Landroidx/lifecycle/LifecycleService` (`ConstraintProxy.java:36`) because the local scratch `wm-probe.apk` (`wmlibs` jars) did not bundle `androidx.lifecycle:lifecycle-service`.

---

## 3. Slice J10: Docs, ADRs, Explorer, and `rustc 1.100.1` Keep-Compiling Fix

- `crates/acos-native-loader/src/bionic/mod.rs`: added `#[allow(invalid_runtime_symbol_definitions)]` on the frozen `extern "C"` block declaring `fn exit();` so `acos-mcp` and `acos-services` build cleanly on `rustc 1.100.1` without custom `RUSTFLAGS`.
- `docs/AGENT_GUIDE.md`: documented `core` honest bookkeeping, `system.jobs` (`list`/`run`/`stop`/`fire`/`cancel_all`/`events`/`reset`), `system.battery` (`status`/`set`/`reset`), constraint/`force` labels, and no-virtual-clock backoff behavior (D3).
- `docs/internals/decisions.md` & `DECISIONS.md`: updated attachable module count (`core` + 30 attachable modules in `ModuleRegistry::standard()`) and recorded D1–D6 decisions.
- `docs/explorer/explorer.html` & `docs/explorer/TODO.md`: updated `ServiceHost` / `ADR-0029` / glossary for `system.jobs` + `system.battery` (D1–D6), `core` + 30 attachable modules (31 total), and 257 YAML scenarios (`185` top-level, `49` negative, `23` suite). Validated `#app-data` JSON, zero literal `</script>`, zero external CDNs, 100% `repo_refs` existence on disk, and `node --check`.

---

## 4. Verification Summary

### Rust & Doc Tests
| Check | Result | Notes |
|---|---|---|
| `cargo test -p acos-services --test modules_doc` | Pass (2/2) | `docs/MODULES.md` matches `ModuleRegistry::standard()` |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | Pass (19/19) | `docs` (1/1), `documentation_args` (4/4), `guide` (14/14) |
| `cargo test -p acos-services --lib modules::jobs` | Pass (43/43) | 43 passed, 0 failed |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-protocol --test scenarios --test services_block --test schemas` | Pass (15/15) | All 257 scenarios parse cleanly (`209` APK checks skipped under `ACOS_ALLOW_ART_SKIP=1`) |

### `jobs-*` Real-ART Scenario Suite
| Scenario | Expected | Actual | Wall (ms) | Notes |
|---|---|---|---|---|
| `scenarios/jobs-offline-sync.yaml` | `pass` | `pass` | 3291 | New Slice J9 scenario (`network: real` + `system.jobs: scripted`) |
| `scenarios/jobs-constraints-labelled.yaml` | `pass` | `pass` | 4362 | Regression pass |
| `scenarios/jobs-retry-backoff.yaml` | `pass` | `pass` | 4023 | Regression pass |
| `scenarios/jobs-alarm-fire.yaml` | `pass` | `pass` | 4225 | Regression pass |
| `scenarios/jobs-pending-roundtrip.yaml` | `pass` | `pass` | 8937 | Regression pass |
| `scenarios/jobs-run-scripted.yaml` | `pass` | `fail` | 10700 | Pre-existing drift on `main`: `MainActivity` counter label now includes `listener_fired=0` (added in J8) |
| `scenarios/jobs-alarm-listener.yaml` | `pass` | `fail` | 7002 | Pre-existing on `main`: `fire` reply returned `completed: false` before `alarmComplete` arrived (`LISTENER-FIRED alarm-e` logged) |
| `scenarios/negative/jobs-alarm-early-wrong.yaml` | `fail` | `fail` | 5672 | Honest refusal (`alarms_fired=0`) |
| `scenarios/negative/jobs-forced-not-labelled-wrong.yaml` | `fail` | `fail` | 1439 | Honest refusal (`forced` array length 1 != 0) |
| `scenarios/negative/jobs-off-wrong.yaml` | `fail` | `error` | 634 | `SERVICE_MODULE_REJECTED` (`module is off`) |
| `scenarios/negative/jobs-pending-wrong-count.yaml` | `fail` | `fail` | 6452 | Honest refusal (`pending=2` != `pending=0`) |
| `scenarios/negative/jobs-ran-without-module-wrong.yaml` | `fail` | `fail` | 5713 | Honest refusal (`jobs_ran=0`) |
| `scenarios/negative/jobs-run-unsatisfied-wrong.yaml` | `fail` | `fail` | 1464 | Honest refusal (`CONSTRAINT_UNSATISFIED`) |

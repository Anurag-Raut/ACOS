# STARTED-SERVICES report

Branch `feat/started-services`, based on `origin/fix/same-package-bind` (PR #43, `7099cb057`), which is
based on `origin/main` (68d3d5b3a). Rebase onto main once #43 merges: this change touches the bind table only
in `service_bind.rs::release_connection_of` (a started service is not brought down by an unbind),
`publish_service` (a null `onBind` does not drop a started record) and a new `starts` field on `HostServices`.

## Problem

`Context.startService` / `startForegroundService` resolved and returned the `ComponentName`, but nothing
reached the guest: no `Service.onCreate` / `onStartCommand` (found while building PR #43).

## What was built (AOSP-faithful, `ActiveServices` android-14.0.0_r75)

* `crates/acos-services/src/service_start.rs` (new): the started-service table `StartTable`, kept
  **separate from the bind table**. The service *instance* (token, owning process, `created`) stays the
  `BoundService` record, because the guest keeps one `Service` per token; a started-only service gets such a
  record with no connections. Start-specific state (start ids, pending/delivered `StartItem`s,
  `onStartCommand` result, `stopIfKilled`, foreground contract) lives in `StartRecord`.
  * `startService`/`startForegroundService`: `startServiceInnerLocked` (`startRequested`, `makeNextStartId`,
    queued `StartItem`, `fgRequired`), lazy process spawn through the existing `request_process`, then at
    the next delivery drain `realStartServiceLocked` (`scheduleCreateService`) + `sendServiceArgsLocked`
    (`scheduleServiceArgs`, a `ParceledListSlice<ServiceStartArgs>` with `startId`, `flags`
    START_FLAG_RETRY/REDELIVERY, the intent). A start that waits for its process is flushed after attach.
  * `stopService`, `Service.stopSelf()`/`stopSelf(startId)`/`stopSelfResult(startId)`
    (`stopServiceTokenLocked`, including the stale-startId rule) and the end of the last
    `BIND_AUTO_CREATE` connection all end in the `isServiceNeededLocked` test: a service is brought down
    (`scheduleStopService`) only when it is neither started nor held by an auto-create connection. A started
    service survives the last unbind (`scheduleUnbindService` only); a bound service survives `stopService`
    (which still answers `true`, like `stopServiceLocked`'s `1`).
  * `serviceDoneExecuting(START)`: `onStartCommand`'s result is recorded (`START_STICKY`,
    `START_NOT_STICKY` with `stopIfKilled` when it was the last start id, `START_REDELIVER_INTENT` keeps the
    item with `doneExecutingCount`).
  * `setServiceForeground` / `getForegroundServiceType`: `startForeground` marks the notification
    `FLAG_FOREGROUND_SERVICE | FLAG_ONGOING_EVENT` (`ServiceRecord.postNotification`) and posts it to the
    session's `INotificationManager` (`system.notifications` when attached, else the recorder `core`
    installs); `stopForeground` / service end releases it (`NotificationsService::stop_foreground`).
    `startForegroundService` records `fgRequired`, arms the 30 s deadline when `onStartCommand` was
    handed over, and clears it on `startForeground`.
* Wiring: `ams.rs` (`start_service_as`, `stop_service`, `stop_service_token`, `serviceDoneExecuting`,
  `stopServiceToken`, `setServiceForeground`, `getForegroundServiceType`; PendingIntent
  `getService`/`getForegroundService` senders now carry the foreground promise), `host.rs`
  (`take_started_service_deliveries`, pulled where the host drains every other `system -> app` queue;
  `started_services_status`; process death), `service_bind.rs` (see above).
* Diagnostics, no new MCP tool: `acos_services` `status`/`list` carries a `started_services` block and the
  `core` module has one read-only control op `started_services` (usable from scenarios as
  `service_ctl: {module: core, op: started_services}`; `docs/MODULES.md` regenerated). Per component it
  lists started, created, bound connections, last start id, pending/delivered starts,
  `start_command_result`, `stop_if_killed`, foreground state, plus `events` and a
  `background_start_check` note.
* Honest-absent unchanged: an unresolved component (Play Services) still answers `null` / `false`.

## Honestly not implemented (reported, never silent)

* **Restart after process death** (START_STICKY / REDELIVER restart with back-off,
  `scheduleServiceRestartLocked`): not implemented. When a process dies with a started service the record
  is dropped and an event `restart_not_implemented` (or `stopped_with_process` when `stopIfKilled`) is
  recorded in `started_services.events`. Unit-tested only.
* **startForegroundService contract**: if `startForeground` does not come within 30 s (AOSP default)
  the service is stopped and `foreground_start_timeout` is recorded; if the service is brought down while
  the call is owed, `foreground_contract_violated` is recorded. AOSP additionally raises an ANR / crashes the
  app with `ForegroundServiceDidNotStartInTimeException`; ACOS does not (the event says so). The deadline
  is checked when the host drains deliveries (every transaction/control op), not by a timer. Unit-tested
  only (a scenario would have to wait 30 s).
* **Background-start restrictions** (API 26+ `IllegalStateException`, API 31
  `ForegroundServiceStartNotAllowedException`, `appRestrictedAnyInBackground`, app ops, the delayed start
  list): not enforced. A start from a guest process is always allowed, which is the AOSP answer for a
  foreground app; for a background app ACOS does not throw. Stated in
  `started_services.background_start_check` and `docs/AGENT_GUIDE.md`.
* `startForeground` permission/type checks (`FOREGROUND_SERVICE`, manifest `foregroundServiceType` subset,
  short-service timeouts, BFSL) are not enforced; the service type is stored as passed
  (`FOREGROUND_SERVICE_TYPE_MANIFEST` is stored as 0 because PMS does not parse
  `android:foregroundServiceType`).
* **`android:process`** is not modelled by the ACOS launcher at all (one process per package; the lazy spawn
  and `ProcessRecord` are keyed by package). A service declared with another `android:process` therefore
  runs in the package's one process. The lazy-spawn path is exercised across packages (proc-a -> proc-b).
* `onTaskRemoved`, `Service.onTimeout`, and `onRebind` for a started service that is re-bound after the
  last unbind (the binding is marked unbound, so a re-bind calls `onBind` again) are not modelled.

## Fixtures and scenarios

* `fixtures/apps/gms-probe`: `StartedService` + `StartedProbe` (launch extra `mode=started` / `startedfg`);
  the manifest gains `FOREGROUND_SERVICE*` / `POST_NOTIFICATIONS` and the `dataSync` service.
* `fixtures/apps/proc-a` / `proc-b`: `Start svc B` / `Stop svc B` buttons and proc-b's `StartedService`.
* Scenarios (all pass): `started-services` (a..i: start ids, reuse, stopService, started+bound both ways,
  stopSelf, stopSelfResult stale/last, REDELIVER diagnostics, undeclared class null/false),
  `started-services-foreground` (startForegroundService, notification in `system.notifications`, diagnostics,
  stop removes it), `started-services-cross-process` (the start alone spawns proc-b; create + startId 1 +
  destroy in B's own pid).
* Negative twins pinned with `expect_error: {code: ASSERTION_FAILED}`: `started-services-wrong`,
  `started-services-foreground-wrong`, `started-services-cross-process-wrong`.
* `scenarios/same-package-bind.yaml`: comment updated (started services are asserted in the new scenarios).

## Results

| Check | Result |
|---|---|
| unit tests: 19 in `service_start` (new), 2 new in `ams` | pass |
| `cargo test -p acos-services --no-fail-fast` (fixtures built) | all pass |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args`, `-p acos-services --test modules_doc` | pass |
| `started-services`, `started-services-foreground`, `started-services-cross-process` | pass |
| the three negative twins | fail with `ASSERTION_FAILED` (expected) |
| `same-package-bind`, `gms-absent`, `mproc8-bind-only`, `mproc3-two-process`, `mproc1-intents`, `mproc1-multi-package`, `binderpid`, `refapp-bubble`, `jobs-run-scripted`, `jobs-alarm-fire`, `jobs-alarm-listener`, `jobs-constraints-labelled`, `jobs-offline-sync`, `jobs-pending-roundtrip`, `jobs-retry-backoff` | pass |
| `same-package-bind-wrong`, `gms-absent-wrong` | fail with `ASSERTION_FAILED` (expected) |

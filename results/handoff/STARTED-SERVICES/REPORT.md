# STARTED-SERVICES report

Branch `feat/started-services`, merged with `origin/main` after PR #43 landed (first version based on
#43's branch). The bind table is touched in `service_bind.rs` only where a started service changes its
lifecycle (`release_connection_of`, the shared `bring_down`, `publish_service`, `bind`) plus a `starts` field
on `HostServices`.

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

## Review follow-up (Gemini Neon review of PR #46, merged with origin/main)

1. `deliver_starts` builds the create/bind/args parcels on a staged copy of the instance record and
   mutates (`created`, pending -> delivered, instance push) only after every parcel was built. A failure
   is handled per component: the start is dropped, a `delivery_failed` event is recorded, and the other
   components' deliveries are kept (`apply_starts` no longer returns an error).
2. `started-services-cross-process-wrong` first asserts the positive precondition (start-svc-b,
   process-start, started-create, started-command id=1 flags=0, 60 s), then one wrong assertion.
3. Bring-down uses `connections.iter().any(|c| c.auto_create)` (`hasAutoCreateConnections`). The
   `service_bind.rs` bring-down tail is now one `bring_down` shared by unbind and stop: remaining plain
   connections get `connected(name, null, dead=true)` and are tracked in `dead_connections`;
   `scheduleUnbindService` (only when bound) precedes `scheduleStopService`. `AmsState::services` is
   reconciled through `drop_stopped_started_services`.
4. (a) a plain bind followed by `startService` now binds the service it creates; (b) a start followed by a
   plain bind binds the already-created service (`auto_create || created`); (c) the bind intent replaces
   the default intent filter while the record is not bound.
5. Death classification: restartable = `!stop_if_killed || delivered || pending`.
6. `AmsState::services` is cleared on foreground timeout, process death and bring-down, so `stopService`
   no longer answers true for a dead service and `process_has_work` no longer blocks the idle kill. Death
   drains the start table's effects and releases the foreground notification at once.
7. `startForeground` with a new id cancels the old notification; `stopForeground` resets the type to 0 and
   keeps the id except for REMOVE/DETACH; bring-down and death release with `remove: true` whenever an id
   is held (a legacy `stopForeground(false)` notification is cancelled on destroy).
8. `StartTable::forget` records `foreground_contract_violated` when `startForeground` is still owed.
9. Every stop path clears `pending_starts`; `stop_service_token` uses `find_mut` (no phantom record) and
   answers `start_id <= 0` for a service with no start record.
10. Started tokens are registered with `register_dynamic`; unused tokens are dropped at once, and a
    stopped service's token is dropped when the app acks the destroy (`serviceDoneExecuting(STOP)`) or its
    process dies (`drop_dynamic_node`).
11. `NotificationsService::stop_foreground` matches untagged entries only and clears
    `FLAG_ONGOING_EVENT` when ACOS (not the app) set it.
12. All comments added in `.rs`/`.java` are removed; edited existing comments are restored to their
    original text.
13. The unused parcel lines are gone from the args-parcel test.
14. Fixture phase F uses `stopSelf()`; phase G calls `stopSelfResult(startId - 1)` from its own start,
    asserts `destroy=0` one second later, then calls `stopSelfResult(startId)` from a third start.

New unit tests: delivery failure (state untouched, other components delivered), bring-down with plain
connections left (dead notice + unbind before stop), plain bind then start, start then plain bind,
start then bind with an action, `isServiceNeededLocked` with plain connections only, REDELIVER
classification on death, AmsState reconciliation, foreground id change / type reset / id retention /
legacy-stop cancel on destroy / dead FGS release, token retirement, no phantom record, pending cleared on
stop, `forget` violation.

## Second review round (Neon re-review of bbc7541d2, merged with origin/main)

* N1: `bring_down` queues the token for the destroy ack only when `scheduleStopService` was actually
  queued; otherwise (never created, no thread) the token is retired at once.
* N2: a null `onBind` keeps the `BoundService` (`binder` 0, new `published` flag) so a later unbind runs
  the normal bring-down (unbind + one stop, token retired after the ack); a second bind hears
  `connected(name, null, false)` like AOSP's received null binding.
* N3: when the host table is enabled, `AmsState` derives `stopService` liveness
  (`service_is_live`) and process service work (`service_work_for_package`, read by `process_has_work` and
  `getMyMemoryState`) from `host_services` instead of the mirrored map. The foreground timeout also marks
  the mirror not started when a binding keeps the service alive. A dead client's pending binds and bind
  count are pruned (`drop_binds_of_client`).
* N4: the `bindService` token uses `register_dynamic` and is dropped when the bind did not use it; retired
  tokens are drained on process death.
* N5: a started component with no package record (or no token) is a `delivery_failed` event; the
  pending starts are cleared and the work is not redone on every drain.
* N6: `forget` records `foreground_contract_violated` only when the service had run
  (`owner_tag.is_some()`).

New unit tests: never-started plain bind retires its token, null `onBind` lifecycle, missing package
record, foreground timeout of a bound service, dead owner, dead client, `forget` with and without a
running service.

## Third review round (Neon, head 4f78e1dd1)

* M1: a `publishService` that arrives while the binding is not bound (after the last unbind of a started
  service) is ignored, so it no longer leaves a stale published binder for the next client.
* M2: a `delivery_failed` for a service that never ran clears `start_requested` and the foreground promise,
  drops the start record and marks it stopped, so it no longer counts as live service work.
* M3: `service_is_live` (and so `stopService`) ignores an uncreated, never-started plain-bound record.

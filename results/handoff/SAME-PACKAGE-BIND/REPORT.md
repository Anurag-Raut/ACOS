# SAME-PACKAGE-BIND report

Branch `fix/same-package-bind`, base `origin/main` (68d3d5b3a).

## Reported bug

"In a GMS probe, `bindService` to a Service in the same app package returned true, but
`onServiceConnected` never arrived within 20 s."

## Verdict: not reproducible on main

`gms-probe` already binds its own `EchoService` (`own.bindService(ECHO) => ok:true`). On
unmodified main the `gms-absent` run logs `own service connected ...EchoService` a few
milliseconds after `DONE`. A dedicated fixture mode (below) shows the same: on main, p1
(`bindService(BIND_AUTO_CREATE)` to the app's own service) logs, within ~20 ms,
`service onCreate`, `service onBind`, `onServiceConnected`. A second connection to the running
service is answered at once with the same binder, and unbinding both connections calls
`onUnbind` + `onDestroy`. The reported 20 s hang was not reproduced; it was never compared
against a baseline, and nothing in the same-package bind path (`host_service_hook` ->
`HostServices::bind` -> `scheduleCreateService`/`scheduleBindService` -> `publishService` ->
`IServiceConnection.connected`) fails.

## What the new probe did find (AOSP divergence, fixed)

`bindService` without `BIND_AUTO_CREATE` and the "last auto-create connection leaves" rule were
wrong on main. Evidence, same probe on the unmodified binary:

```
p4.bindService(no auto_create) => true
p4.not brought up => connected=true create=1 bind=1 ...                   (AOSP: connected=false create=0)
p4.after last auto_create unbind => create=1 bind=1 unbind=0 destroy=0   (AOSP: unbind=1 destroy=1)
p4.plain onServiceDisconnected => 0                                       (AOSP: 1)
```

AOSP `ActiveServices.bindServiceLocked` only reaches `bringUpServiceLocked` for a connection
bound with `BIND_AUTO_CREATE`; `isServiceNeededLocked` keeps a service up only for
auto-create connections (or a start request); `bringDownServiceLocked` sends
`connected(name, null, true)` to the remaining plain connections. ACOS ignored the flag
(`ams.rs` `bind_service(.., _flags)`), created the service for any bind, and only stopped it
when the last connection of any kind left.

### Fix

* `crates/acos-services/src/service_bind.rs`: each `ServiceConnection` records `auto_create`.
  A plain bind records the connection and creates/binds nothing, and a process attach no
  longer creates a service only plain binds wait on (`waiting_for_process`/`assign_process`).
  `unbind` brings the service down when the last connection leaves or the leaving
  `BIND_AUTO_CREATE` connection was the last auto-create one: remaining plain connections get
  `connected(name, null, true)` (`onServiceDisconnected`), the app gets `scheduleUnbindService` +
  `scheduleStopService`, and those connections stay registered as dead until their own
  `unbindService` (so the host's reference ledger still releases them exactly once).
* `crates/acos-services/src/host.rs`: the `bindService` hook reads the flags (arg 5) and passes
  `auto_create`; the spawn request for a service's process is only made for `BIND_AUTO_CREATE`.
* `crates/acos-services/src/ams.rs`: `AmsState::bind_service` queues the process spawn only for
  `BIND_AUTO_CREATE` (it still answers true for a resolvable service, false otherwise).
* Unchanged: an unresolved bind (undeclared class, absent GMS) returns false and never connects.

## Not done: started services

`startService` of a service resolves and returns the `ComponentName`, but nothing is delivered
to the guest (no `onCreate`/`onStartCommand`; probed: `start=0` after 20 s), on main and on this
branch. So "bind to an already started service" and "unbind keeps a started service alive"
cannot be exercised or fixed in the bind table alone; they need a host-side started-service
path (`scheduleServiceArgs`, `stopServiceToken`, foreground-service state) and are a separate
feature. The scenario deliberately asserts no started-service line.

## Fixture and scenarios

* `fixtures/apps/gms-probe`: `SameBindService` + `SameBindProbe`, run by `MainActivity` when the
  launch extra `mode=samebind` is set (the default `gms-absent` run is unchanged).
* `scenarios/same-package-bind.yaml` (pass): p1 connect, p2 second connection same binder,
  p3 unbind lifecycle (no `onServiceDisconnected`), p4 `BIND_AUTO_CREATE` off, p5 undeclared
  class false, plus an ordered `assert_log` of create/bind/connected/unbind/destroy.
* `scenarios/negative/same-package-bind-wrong.yaml`: claims the plain bind connected; must fail
  with `ASSERTION_FAILED` (pinned via `expect_error`).

## Results

Unmodified main binary: `same-package-bind` FAILS at `p4.not brought up => connected=false ...`
(got `connected=true create=1 ...`). With the fix:

| Check | Result |
|---|---|
| `scenarios/same-package-bind.yaml` | pass |
| `scenarios/negative/same-package-bind-wrong.yaml` | fail, `ASSERTION_FAILED` (expected) |
| `scenarios/gms-absent.yaml` | pass |
| `scenarios/negative/gms-absent-wrong.yaml` | fail, `ASSERTION_FAILED` (expected) |
| `mproc8-bind-only`, `binderpid`, `mproc3-two-process` | pass |
| `refapp-bubble`, `jobs-run-scripted` | pass |
| `cargo test -p acos-services --no-fail-fast` | all pass (348 lib tests, 12 in `service_bind` of which 3 new) |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args`, `-p acos-services --test modules_doc` | pass |
| `tools/verify/check-layout.sh` | ok |

Failing identically on unmodified main (unrelated, not touched): `a11y-probe` (`installed=2`
vs the scenario's `installed=1`), `refapp-bubble-overlay` and `refapp-word-lookup`
(`GUEST_EXITED`), `jobs-offline-sync` (guest exit 127).

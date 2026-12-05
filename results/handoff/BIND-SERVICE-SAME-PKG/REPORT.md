# BIND-SERVICE-SAME-PKG: same-package & implicit `bindService` -> `onServiceConnected`

Branch `fix/same-package-bind-service` (based on `origin/main` `d5a7138f7`). Resolves the follow-up discovered by GMS-ABSENT (`results/handoff/GMS-ABSENT/REPORT.md`): same-package `bindService` in `gms-probe` returned `true` without ever delivering `onServiceConnected`.

## Root cause

`gms-probe` (`fixtures/apps/gms-probe/src/dev/acos/fixtures/gmsprobe/MainActivity.java`) calls:

```java
bindService(new Intent(OWN_ECHO).setPackage(own), own_conn, Context.BIND_AUTO_CREATE)
```

This is an **implicit** service intent (`action = dev.acos.fixtures.gmsprobe.ECHO`, `package = dev.acos.fixtures.gmsprobe`, `component = null`). During `IActivityManager.bindService`:

1. `AmsState::bind_service` (`crates/acos-services/src/ams.rs`) resolved the intent via `ManifestDb::find_service` and returned `1` (`true`) to the guest.
2. `ServiceHost::host_service_hook` (`crates/acos-services/src/host.rs`) required an explicit `intent.component.clone()` and returned early whenever `component` was `None`, never calling `HostServices::bind`. Consequently, no `scheduleCreateService`, `scheduleBindService`, `publishService`, or `IServiceConnection.connected` delivery ever occurred. (Cross-process `mproc8` passed because `proc-a` used `Intent.setClassName(...)`.)

Three related host-side `ActiveServices` issues were fixed alongside this:

1. **Token reuse before attach (`crates/acos-services/src/service_bind.rs`):** When a second `bindService` arrived for an existing `BoundService` record, `HostServices::bind` passed the newly minted `token_binder` to `ensure_running` instead of `BinderId(record.token)`.
2. **Already-published service binds (`crates/acos-services/src/service_bind.rs`):** Matching AOSP `ActiveServices.bindServiceLocked` (`if (s.app != null && b.intent.received) c.conn.connected(...)`), a new `IServiceConnection` binding to a service whose `publishService` binder (`record.binder != 0`) already arrived now receives `IServiceConnection.connected` immediately. Also preserves `action`, `data`, `mime_type`, and `categories` (`BoundIntentFilter`) on `scheduleBindService` / `scheduleUnbindService` and normalizes dotted relative class names (`.Class`) in `ManifestDb::component_by_class`.
3. **Per-connection binder ref accounting (`crates/acos-services/src/host.rs`):** `retain_binder` / `release_binder` now track `holds_connection(connection)` transitions so unbinding one of multiple connections releases its `IServiceConnection` ref without waiting for the last connection to leave.

## What changed

- `crates/acos-services/src/host.rs`: `host_service_hook` resolves `bindService`/`bindServiceInstance` via `ManifestDb::find_service` (including `resolvedType` fallback when `intent.component` and `intent.mime_type` are absent) and tracks `holds_connection` for `retain_binder`/`release_binder`.
- `crates/acos-services/src/service_bind.rs`: added `BoundIntentFilter`, `HostServices::holds_connection`, `BinderId(record.token)` reuse, immediate `connected` delivery when `record.binder != 0`, and 3 unit tests.
- `crates/acos-services/src/ams.rs`: normalized dotted relative class names in `ManifestDb::component_by_class` using `acos_apk::manifest::fq_name`.
- `crates/acos-services/tests/mproc8_service_bind.rs`: added 3 integration tests (`same_package_implicit_bind_service_delivers_connected_and_unbinds`, `same_package_explicit_bind_service_delivers_connected`, `multi_connection_unbind_releases_each_connection_ref_cleanly`).

## Verification

### Unit, integration, and doc tests

- `cargo test -p acos-services --lib service_bind`: **8 passed, 0 failed**
- `cargo test -p acos-services --lib ams`: **32 passed, 0 failed**
- `cargo test -p acos-services --test mproc8_service_bind`: **7 passed, 0 failed** (4 cross-process + 3 same-package/multi-connection)
- `cargo test -p acos-services --test gms_absent --test binder_refs --test modules_doc`: **7 + 15 + 2 passed, 0 failed**
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`: **1 + 14 + 4 passed, 0 failed**

### Real ART scenarios (`acos verify --engine art`)

- `scenarios/gms-absent.yaml`: **pass** (`steps: 35`, `fidelity=art-reference`), with `onServiceConnected` delivered in real-ART `logcat.txt` 13 ms after `bindService`:
  ```text
  69: 1796435162123     67  I AcosGmsProbe: own.bindService(ECHO) => ok:true
  70: 1796435162123     68  I AcosGmsProbe: DONE
  ...
  75: 1796435162136     73  I AcosGmsProbe: own service connected ComponentInfo{dev.acos.fixtures.gmsprobe/dev.acos.fixtures.gmsprobe.EchoService}
  ```
- `scenarios/negative/gms-absent-wrong.yaml`: **fail / `ASSERTION_FAILED`** as expected (`exit=1`).
- `scenarios/mproc8-bind-only.yaml`: **pass** (`steps: 6`, `fidelity=art-reference`).
- `scenarios/mproc3-two-process.yaml`: **pass** (`steps: 17`, `fidelity=art-reference`).

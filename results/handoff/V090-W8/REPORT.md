# W8 — airplane-mode network, battery off node, WebView zoom

Branch `v090/w8-offline-device` based on `origin/release/0.9.0`.

## Summary

| Item | Status | Change |
|---|---|---|
| Network off = airplane mode | done | Per-app `INTERNET` permission selects the seccomp blob (`seccomp.bpf` denies AF_INET/AF_INET6, `seccomp-inet.bpf` allows them). Offline sessions keep bwrap's own `--unshare-net` namespace, whose `lo` is already up, so loopback works for `INTERNET` apps while the host loopback is unreachable. Synthetic `/etc/hosts` (`127.0.0.1 localhost`, `::1 localhost`) and `--hostname localhost` make `localhost`/`InetAddress.getLocalHost` resolve. Non-loopback connect gives `ENETUNREACH`; DNS without `dnsproxyd` gives `UnknownHostException`; apps without `INTERNET` keep socket `EACCES`. |
| Battery off node | done | `system.battery` off installs a `batteryproperties` off node answering `getProperty` with AOSP unsupported-property status `-22` / no value (`BatteryManager.getIntProperty`/`getLongProperty` -> `INT_MIN`/`LONG_MIN`) and `scheduleUpdate` as a no-op. No sticky `ACTION_BATTERY_CHANGED` is invented (the module report reason documents this); `batterystats` remains a tombstone. |
| WebView zoom | partial (honest) | `setSupportZoom` and `setBuiltInZoomControls` are accepted and propagated via `view.settings`; `crates/acos-webview` handles two-finger pinch through CDP `Emulation.setPageScaleFactor` when both `supportZoom` and `builtInZoomControls` are on, and disables pinch otherwise. `setDisplayZoomControls(false)` is accepted; `setDisplayZoomControls(true)` keeps the honest `UnsupportedOperationException` because the pinned headless engine has no on-screen zoom controls. |
| Docs | done | ADR-0029 amended in `docs/internals/decisions.md`; `docs/AGENT_GUIDE.md` network/battery/zoom behaviour added. `docs/MODULES.md` regenerated (no manifest change, file unchanged). |

## Design notes

- **Confinement stays fail-closed (lead rework):** the first version replaced bwrap's `--unshare-net` with an outer `unshare -Urn` + `ip link set lo up` wrapper. The lead measured that `bwrap --unshare-net` already brings `lo` up (127.0.0.1/::1 work, external connect gives ENETUNREACH), so the wrapper was removed: `SANDBOX_FLAGS` keeps `--unshare-net`, the pasta/relay arms still drop it exactly as before, and no new Host tools (`unshare`, `ip`, `/bin/sh`) are needed. The only change that makes loopback reachable is the per-app seccomp blob. Seccomp still returns `EACCES` for disallowed families; `AF_NETLINK` remains denied.
- **Per-process permission:** primary and secondary processes query PMS `checkPermission(INTERNET)` and bind `seccomp-inet.bpf` over `/data/seccomp/seccomp.bpf` only when granted; unknown package/permission fails closed (deny).
- **Host loopback isolation proof:** unit test `offline_netns_isolates_host_loopback_and_keeps_its_own_loopback` starts a `TcpListener` on the Host `127.0.0.1`, runs a probe under `bwrap --unshare-net` (the flag `SANDBOX_FLAGS` asserts it carries): the connect to the Host listener fails, and a listener inside the namespace accepts a loopback connection.
- **Stock Android check (moto g35, `PHONE_SERIAL`, `ANDROID_ADB_SERVER_PORT=5137`):** installed `webview-settings-probe.apk`, launched `zoom=true`; logcat `WVSettings: zoom= supportZoom=true builtInZoomControls=true displayZoomControls=false` (stock accepts these setters and getters agree). Launched `reject=true, reject_zoom=true` and tapped the trigger: process stayed alive and no `AndroidRuntime` exception, i.e. stock accepts `setDisplayZoomControls(true)` and draws controls; ACOS refuses it honestly instead of silently accepting.

## Tests

- `cargo test -p acos-art --lib`: 284 passed, 1 ignored (includes new seccomp dual-blob test, offline host-loopback isolation test, argv/synthetic-etc updates).
- `cargo test -p acos-webview --lib`: 38 passed (includes `pinch_scale_zooms_in_out_clamps_and_rejects_bad_distances`).
- `cargo test -p acos-services --test battery_module`: 4 passed (off node returns `(-22, None)` for capacity/charge/unknown; scripted path unchanged).
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args` and `cargo test -p acos-services --test modules_doc`: all passed.

## Scenarios

| Scenario | Expected | Result |
|---|---|---|
| `scenarios/net-loopback-offline.yaml` | pass | pass (127.0.0.1 & ::1 echo `pong`, localhost/getLocalHost resolve, external `ENETUNREACH`, DNS `UnknownHostException`) |
| `scenarios/negative/net-loopback-offline-wrong.yaml` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `scenarios/net-no-internet-offline.yaml` | pass | pass (`socket failed: EACCES (Permission denied)`) |
| `scenarios/negative/net-no-internet-offline-wrong.yaml` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `scenarios/battery-off-unsupported.yaml` | pass | pass (`int=-2147483648 long=-9223372036854775808 status=-2147483648 sticky=null`) |
| `scenarios/negative/battery-off-unsupported-wrong.yaml` | fail `ASSERTION_FAILED` | fail `ASSERTION_FAILED` |
| `scenarios/webview-zoom.yaml` | pass | pass |
| `scenarios/negative/webview-zoom-controls-reject.yaml` | fail `APP_CRASHED` | fail `APP_CRASHED` |
| `scenarios/net-check-offline.yaml` | pass | pass (regex tightened: `SecurityException` no longer accepted for an INTERNET app) |
| `scenarios/counter.yaml` | pass | pass |
| `scenarios/net-network-off.yaml` / `net-network-real.yaml` / `net-network-offline.yaml` / `net-check.yaml` | pass | all pass |
| `scenarios/webview-settings.yaml` / `webview-probe.yaml` / `webview-fair.yaml` | pass | all pass |
| `scenarios/negative/webview-settings-reject.yaml` | fail `APP_CRASHED` | fail `APP_CRASHED` |
| `scenarios/perm-dialog-network-real.yaml` / `-deny.yaml` | pass | both pass |
| `scenarios/refapp-home.yaml` | pass | pass |

## Compat set (`tools/compat/run-app-set.py`)

| App | Before (release/0.9.0) | After W8 |
|---|---|---|
| Material Files 1.7.5 | crash `SecurityException` (INTERNET missing) at `InetAddress.getLocalHost` with network off | works (tree 6 nodes, 2 taps OK) |
| NewPipe 0.29.3 | crash NPE in `BatteryManager.getIntProperty` | works (tree 6 nodes, 2 taps OK) |
| RefApp dev-f52df4f (control) | works | works (tree 8 nodes, 1 tap OK) |
| Joplin 3.7.14 | crash `setBuiltInZoomControls(true)` refused | degraded: zoom blocker fixed, next honest refusal is `WebSettings.setSupportMultipleWindows(true)` (out of W8 scope; app still crashes on that unsupported setting) |

## Not done / remaining

- Joplin still crashes on the next unsupported WebView setting `setSupportMultipleWindows(true)`; implementing multi-window WebView support is a separate workstream.
- `setDisplayZoomControls(true)` remains an honest structured refusal (stock Android displays on-screen controls; headless Chromium has no such chrome).
- No sticky `ACTION_BATTERY_CHANGED` is published while `system.battery` is off; scripted values are only invented after explicit `system.battery:scripted` attach.
- Host-loopback isolation proof lives in the Rust unit test, not a scenario step (the scenario runner cannot start a host listener for the guest).

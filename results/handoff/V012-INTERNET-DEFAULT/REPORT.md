# V012: internet by default for apps that declare `INTERNET`

## Summary

| Item | Result |
|---|---|
| Rule | `network` attaches as `real` at launch when the manifest declares `android.permission.INTERNET`. An explicit `network` spec (also `off`) wins |
| When the Host cannot give a network | The app starts offline. The launch reply keeps the `network` row, `off`, with the reason in `auto` |
| Start time, `hello-jni` (15 fresh Sessions each) | 299.2 ms off, 320.8 ms on (+7 %) |
| Start time, `todo-list` (15 fresh Sessions each) | 346.1 ms off, 371.0 ms on (+7 %) |
| Scenarios of apps with `INTERNET` | 202 run with the new default. 17 describe an offline phone or use a server on the Host; they now say `network: off` |
| Decision | Owner, 2026-12-26: same as the API 34 emulator |

## Reasons to stay offline

`acos-netd` or `pasta` is missing, the Host has no `/dev/net/tun`, the persistent
Host Zygote runs the app, the launch has no Session id, or `gms: microg` is attached.

## Effects to know

- An app now reaches its real servers. For private data, telemetry or repeatable
  tests, launch with `network: off`, or with `network: real` and
  `{"block": ["telemetry"]}`.
- A WebView page on `127.0.0.1` no longer falls back to the Host. A server on the
  Host needs `acos session net hostport`. A phone refuses the address too.
- `auto-attach-webview.yaml` had old WebView defaults and failed with both network
  states. It now has the Android defaults.

## Open for v0.13.0

The network setup adds about 22 to 25 ms to each start.

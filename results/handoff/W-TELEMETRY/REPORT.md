# W-TELEMETRY: opt-in name block list for `network: real`

Branch: `v0110/telemetry-block` (base `v0110/integration` at `f142821eb`).

## Summary

| Item | State | Evidence |
|---|---|---|
| `network` config `{"block": [...]}` | done | unit + live |
| Preset `telemetry` | done | 10 hosts (Crashlytics, Firebase logging, app-measurement, Mixpanel) |
| Exact names and `*.suffix` wildcards | done | unit + live |
| Unknown config keys refused | done | unit + live launch error |
| Blocked lookup returns no-such-host (`UnknownHostException`) | done | live probe |
| Non-listed name still resolves / fetches | done | live probe + local HTTP server |
| `acos_net status` reports blocked names and count | done | live status |
| OFF by default, zero cost when unused | done | no thread/process/class load; empty list check only |
| Docs updated | done | `AGENT_GUIDE.md`, `MODULES.md` (regenerated), `decisions.md`, MCP help/descriptors |

## Behaviour

- `network` module config accepts only `session` and `block`.
  An unknown key fails with `INVALID_ARGUMENT` and names the accepted keys:
  `accepted keys: session, block`.
- `block` is an array of strings. Entries are `telemetry`, an exact host name,
  or a `*.suffix` wildcard. Names are lowercased, trailing dots are stripped,
  duplicates are removed.
- Preset `telemetry` expands to:
  `firebase-settings.crashlytics.com`, `e.crashlytics.com`,
  `apps.crashlytics.com`, `reports.crashlytics.com`,
  `firebaselogging.googleapis.com`, `firebaselogging-pa.googleapis.com`,
  `app-measurement.com`, `api.mixpanel.com`, `decide.mixpanel.com`,
  `api-js.mixpanel.com`.
- The Session's `dnsproxyd` checks the host name before resolution and answers
  `500`/`000` (bionic `EAI_NODATA`, Java `UnknownHostException`) for a match.
  Names outside the list resolve normally. Detach clears the list.
- The block is by name only. Direct IP connections, cached answers and other
  resolver paths are not blocked.
- `acos_net status` adds `blocked: {names: [...], count: N}`.
- Off by default: no config means an empty list; no new thread, process or
  guest class.

## Live proof

A local probe APK (built in scratch, not committed) made DNS lookups and fetched
a local HTTP server on host loopback (`127.0.0.1:18080` via the existing
`hostport` opt-in). No data was sent to an analytics host; only DNS name lookups
were made.

Positive session: `network:real` with
`{"block":["telemetry","blocked.acos.test","*.wild.acos.test"]}`.

```
RESULT blocked.acos.test = FAIL UnknownHostException
RESULT x.wild.acos.test = FAIL UnknownHostException
RESULT app-measurement.com = FAIL UnknownHostException
RESULT localhost = OK 127.0.0.1
FETCH http://localhost:18080/ = HTTP 200
```

`acos_net status`: `blocked.count = 12`, `blocked.names` = the 10 preset hosts
plus `blocked.acos.test` and `*.wild.acos.test`.

Negative twin: `network:real` with `{"block":["localhost"]}`.

```
RESULT localhost = FAIL UnknownHostException
FETCH http://localhost:18080/ = FAIL UnknownHostException
RESULT app-measurement.com = OK (not in list; lookup only, no connection)
```

`acos_net status`: `blocked.count = 1`, `blocked.names = ["localhost"]`.

Unknown-key launch:
`acos launch ... --service 'network:real,{"bogus":1}'` failed with
`INVALID_ARGUMENT`: `service module network: unknown network config key "bogus";
accepted keys: session, block`.

## Tests run

- `cargo test -p acos-services --test network_module`: 6 passed (added block
  config parsing, refusal messages, attach/detach state).
- `cargo test -p acos-art --lib spike_net`: 9 passed (added blocked lookup vs
  allowed lookup through `serve_dnsproxyd`).
- `cargo test -p acos-mcp --test docs`: 1 passed.
- `cargo test -p acos-mcp --test documentation_args`: 4 passed.
- `cargo test -p acos-mcp --test guide`: 14 passed.
- `cargo test -p acos-mcp --test net_ctl_parity`: 4 passed.
- `cargo test -p acos-services --test modules_doc`: 2 passed.
- `tools/verify/check-layout.sh`, `git diff --check`: clean.
- Release build of `acos-cli`, `acos-art`, `acos-mcp`, `acos-netd`: passed.

## Not run

- No whole-workspace build, full release regression, or full scenario matrix.
- No live data connection to any real analytics host.
- No changes to the shared sysroot.

## Remaining and risks

- Name-only block: a caller bypassing the guest resolver (direct IP, cached
  answer, host-side WebView traffic) is not covered.
- The preset is a fixed list; `acos_net status` shows the exact active names.
- No known metric regression; no new process, thread or guest class when unused.

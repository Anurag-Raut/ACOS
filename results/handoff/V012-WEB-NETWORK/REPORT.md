# V012-WEB-NETWORK report

## Summary

| Area | Result | Key evidence |
|---|---|---|
| WebView page network rules | Done | Per-Session SOCKS5 proxy, gate policy attach, netd egress helper, WebRTC UDP disabled; `webview_network` tests pass; 92/92 WebView scenarios match expected outcomes |
| Loopback isolation and DNS parity | Done | Chromium always sends loopback through the proxy (`proxyBypassList: "<-loopback>"`); `off` and `real` loopback dial inside the Session guest namespace; Host loopback needs an explicit Host port opt-in; page DNS uses the Session `dnsproxyd` and its block list and offline fault |
| Egress helper lifetime and lazy start | Done | Launch no longer requests session egress; the proxy requests it on the first page connection; the off helper uses a long-lived spawner thread with `PR_SET_PDEATHSIG=SIGKILL`; no orphan helper remains after tests |
| Multi-tag app locale list | Done | Guest uses Android 14 resolution through real framework APIs; host WMS mirrors locale tags from APK/split `resources.arsc`; `app-language`, `app-language-config-changes`, and `appcompat-locale` pass; wrong-permission negative fails `ASSERTION_FAILED` |
| Hidden page `visibilityState` and timers | Reported cause only | No supported CDP command on pinned engine 157.0.8103.78 can hide visibility or stop `setInterval`; documented in `docs/AGENT_GUIDE.md` |
| Required tests | Pass | 3525 passed, 0 failed, 42 ignored across 277 test binaries |
| Doc and layout checks | Pass | `docs`, `guide`, `documentation_args`, `modules_doc`; `check-layout.sh` and `check-private.py` pass |

## 1. WebView page WebSockets, DNS, HTTP(S), and WebRTC

### Cause

Before the change, WebView HTTP(S) requests used the Session network path, but page WebSocket handshakes and browser DNS used the Host network. A page in a Session with `network: off` could still connect to a Host WebSocket server. Two follow-up gaps remained:

- Chromium bypassed the proxy for loopback URLs unless a loopback deny rule existed. A page on `localhost`, `127.0.0.0/8`, `::1`, or a loopback alias could therefore reach the Host loopback instead of the Session guest loopback.
- In `network: real`, the proxy resolved names with the Host resolver before dialing through the Session egress helper. The page DNS path did not follow the Session `dnsproxyd` block list or offline fault.
- The launcher requested the Session egress helper at every launch for a Session with `webview: real` and `network: real`, even when the app never created a WebView or loaded a page. The off loopback helper was spawned from a per-connection thread, so its parent thread exit could kill it; a stale helper socket could also be reused after helper exit.

### Change

- Added a per-Session SOCKS5 proxy in the existing WebView broker (`crates/acos-webview/src/proxy.rs`, `netpolicy.rs`, `broker.rs`, `server.rs`, `gate.rs`). It applies the Session mode, deny list, loopback rule, and fail-closed egress rule.
- Every Session Chromium context sets `proxyServer` and `proxyBypassList: "<-loopback>"`, so Chromium never bypasses the proxy for loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`, `0.0.0.0`, `::`).
- With `network: off`, loopback connects inside the Session guest network namespace through an `acos-netd egress --loopback-only` helper that joins the guest netns. `localtest.me` is refused in `off` mode because no DNS resolution runs; the name is resolved only in `real` mode. With `network: real`, the proxy resolves names through the Session `dnsproxyd` and dials through the Session egress helper inside the Session network namespace.
- Host loopback is reachable only after an explicit Host port opt-in (`hostport`, `dev_server`, Metro or `adb reverse`): `off` connects to the opted-in Host port directly and `real` uses the Session network forwarder. Without opt-in, a Host server on the same port is never reached.
- Removed the provider loopback `req.intercept` fallback from `WebViewChromiumCore.java` (338 lines). The broker still accepts the legacy `loopbackIntercepts` field in `view.create` for older providers.
- Added the guest loopback WebSocket server and deferred live-reload load arms to `webview-probe` (`guest-ws`, `live-reload` `defer` and `go`). Updated the 10 WebView `dev_server` scenarios to opt in with `expose_to_guest: true` and `needs_env: [pasta, metro]`. Added `DevServerStep.expose_ports` (`acos-protocol` schema, `acos-verify` executor) so the two SSL scenarios also opt in Host TLS port 18082 before launch.
- Moved the `acos-netd` session egress request from launch (`crates/acos-art/src/launch.rs`) to the proxy's first page connection (`ensure_real_egress` in `proxy.rs`). The proxy stores the netd socket, Session name, `dnsproxyd` socket, guest pid, and netd binary in `NetworkPolicy`.
- Added a long-lived `wv-proxy-spawner` thread with `PR_SET_PDEATHSIG=SIGKILL` for the off helper. The helper survives per-connection proxy thread exit and dies with the broker process, including `SIGKILL`. `ensure_off_helper` checks `child.try_wait()` and removes stale sockets before reuse.

### Evidence

- Unit tests in `acos-webview` (144 passed) and `acos-netd` (10 passed): `loopback_aliases_stay_in_the_guest_loopback_in_both_modes`, `off_refuses_host_loopback_without_opt_in_and_records`, `off_opt_in_routes_loopback_to_the_host`, `real_connects_through_egress_and_missing_egress_fails_closed`, `real_lazily_requests_session_proxy_once_and_caches`, `real_resolves_names_through_session_dnsproxyd`, `real_dns_failure_from_session_resolver_records_and_refuses`, `deny_list_blocks_sent_hostname_without_connecting`.
- Engine integration tests `webview_network`: 2/2 passed. They include two Sessions with different rules on one engine and a deny rule for `localhost`, and the Session DNS/egress path.
- Live ART/Chromium integration tests in `crates/acos-cli/tests/webview_live_reload.rs`: 4/4 passed in 21.49 s.
  - `webview_live_reload_and_hostport_isolation`: Host same-port load is refused for both `off` and `real` before opt-in, and succeeds after `acos-netd hostport` opens the port.
  - `page_loopback_talks_to_guest_not_host`: guest WebSocket server opens and exchanges data on loopback in both `off` and `real`, and a Host server on the same port receives zero connections.
  - `concurrent_sessions_reach_own_guest_loopback`: two concurrent Sessions (`off` and `real`) reach their own guest loopback on the same port; the Host server receives zero connections.
  - `page_dns_follows_session_offline_fault`: after `service_ctl network offline`, a page load of `http://example.com/` fails with `net::ERR_NAME_NOT_RESOLVED`.
- No orphan `acos-netd egress` process remained after the integration suite; `PR_SET_PDEATHSIG` and the spawner thread were verified by process scan.
- DNS parity check:
  - Block list: proxy checks `host_blocked` before resolution using the same `parse_config` normalization as the `network` module; `host_blocked` is also checked by the Session `dnsproxyd`. A blocked host never reaches DNS and is recorded as `block_list`.
  - Offline fault: `dnsproxyd` returns `500 session-offline` while `acos_services::network::offline()` is set; the proxy maps the failure to `net::ERR_NAME_NOT_RESOLVED`.
  - Delay, speed and loss faults: the real egress helper connects inside the Session network namespace, so page TCP traffic traverses the Session veth and the relay's netem rules (speed caps also use the relay shaping path). DNS queries use the Session `dnsproxyd` socket.
  - `http_mocks`: no `http_mocks` implementation exists in this repository or its history (search found no matches); there is no mock path to mirror.
- Earlier targeted positives after the follow-up fix: `webview-api`, `webview-http-auth`, and `webview-ssl-error` pass. `webview-http-auth` uses the rebuilt fixture APK; the source stores `ada:ada` and the rebuilt artifact is build output, not committed.
- Full WebView scenario matrix: 92 expected outcomes in 586.2 seconds.
  - 49 positive scenarios: 49 `pass`.
  - 43 negative scenarios: 42 `fail` with `ASSERTION_FAILED` and 1 `crash` with `APP_CRASHED` (`neg-webview-settings-reject`).

### Measured costs

#### Page load with `network: real`

Measured at the follow-up commit with release programs. Baseline is `8fa080e65` (before the proxy); candidate is the current tree. Page load is the broker `view.loadUrl` `loadMs` result for a tiny three-resource page (HTML + CSS + JS) served from a Host HTTP server. The scenario loads the probe in `live-reload` deferred mode, opens the Host port with `service_ctl network hostport`, taps `go`, and logs `loadMs` from the instrumented provider. Warmup was excluded; 12 runs per arm were interleaved.

| Metric | Baseline (ms) | Current, network real (ms) |
|---|---:|---:|
| min | 7.6 | 11.4 |
| median | 8.45 | 11.90 |
| mean | 8.62 | 11.93 |
| max | 12.1 | 12.3 |

Median added cost is 3.45 ms (about 41%). The paired median difference is 3.6 ms; one baseline run had a 12.1 ms outlier. The added cost is the proxy hop plus the Session namespace egress path; the baseline browser connected directly.

#### Launch timing, eager versus lazy egress request

Measured with release programs: baseline `bab38a542` (launch-time `request_session_egress`) against the current tree. Each arm launched `hello-jni` and `webview-probe` with `--engine art --service network:real --service webview:real` into its own warm daemon, broker and netd supervisor. Warmup was excluded; 20 interleaved samples per app per arm (80 launches total) rotated app and arm order each round.

| App | Arm | Samples | min (ms) | median (ms) | mean (ms) | max (ms) |
|---|---|---:|---:|---:|---:|---:|
| hello-jni | Baseline eager | 20 | 274 | 294.0 | 292.45 | 307 |
| hello-jni | Current lazy | 20 | 281 | 293.0 | 293.30 | 312 |
| webview-probe | Baseline eager | 20 | 359 | 387.0 | 389.75 | 424 |
| webview-probe | Current lazy | 20 | 365 | 390.0 | 390.20 | 430 |

Paired median eager-minus-current differences were +0.5 ms for hello-jni and +1.5 ms for webview-probe; 10 of 20 current launches were faster for each app. No startup change beyond measurement noise was measured. The code path change is proven by `real_lazily_requests_session_proxy_once_and_caches`: no `session-proxy` request occurs before the first page connection, and the resolved path is cached.

### Open gaps

- Non-proxied WebRTC UDP is disabled rather than routed through the Session egress helper.
- In `network: off`, the proxy does not resolve names, so a loopback alias that requires DNS (`localtest.me`) is refused. Literal loopback addresses and `localhost`/`*.localhost` stay in the guest loopback.
- `http_mocks` does not exist in this repository, so page requests cannot match a non-existent mock layer.
- The proxy adds about 3.5 ms to a tiny local page load in `network: real`; this is measured above.

## 2. Multi-tag app locale list

### Cause

The guest locale resolution did not mirror Android 14 multi-tag matching, especially with AppCompat `setApplicationLocales` and layout direction. The host window manager also did not mirror the resource locale tags selected from APK and split `resources.arsc` data. One packed three-letter locale decode path used the wrong byte order.

### Change

- Guest resolution now uses the app's real `AssetManager.getNonSystemLocales()` and `getLocales()` and the stock hidden `LocaleList.getFirstMatchWithEnglishSupported` through reflection.
- Host WMS mirrors resolution using resource locale tags extracted from APK and split `resources.arsc`.
- Guest locale acknowledgement includes `layout_direction`.
- Fixed packed three-letter locale decoding to AOSP order.
- Added the AppCompat fixture source, pinned 1.7.0 dependencies and closure under `DEPS.md`, fetch script, and no-Gradle build script.
- Added scenarios `app-language-config-changes` and `appcompat-locale`, and extended `app-language`.

### Evidence

- Fresh release scenario runs:
  - `app-language.yaml`: `pass`.
  - `app-language-config-changes.yaml`: `pass`.
  - `appcompat-locale.yaml`: `pass`.
  - Negative `app-language-permission-wrong.yaml`: `fail` with `ASSERTION_FAILED`.
- WMS locale matching unit tests pass in the required test run.

### Open gaps

- A single matched resource tag keeps stock Android 14 behavior.
- The AppCompat fixture omits `AppLocalesMetadataHolderService` metadata because the provider's `autoStoreLocales=true` path wiped persisted framework locales on restart. Persisted locale storage uses framework locales.

## 3. Hidden page `visibilityState` and timers

### Cause

The pinned `chrome-headless-shell` 157.0.8103.78 has no safe CDP command that sets `document.visibilityState` to `hidden` for a live page. Direct probes showed:

- `Page.setWebLifecycleState` accepts only `frozen` and `active`. `frozen` leaves `visibilityState` as `visible`, fires no `visibilitychange`, and does not stop `setInterval`.
- Focus and target commands leave `document.visibilityState` as `visible`.
- The engine is started with `--disable-background-timer-throttling`, so background timer throttling is also disabled.

### Change

- Kept the unsupported limit honest. Updated `docs/AGENT_GUIDE.md` in commit `ed3394e5b` to record the exact cause and the absence of a supported command.

### Evidence

- Standalone CDP probes against the pinned engine tested lifecycle, focus, and target commands and measured visibility state, events, and `setInterval` behavior.
- The limitation is visible in the existing WebView API documentation.

### Open gaps

- Hidden document visibility and timer throttling remain unsupported on this pinned engine. Implementing them would require a different engine build or a supported engine primitive.

## Verification

### Required test command

Run without `ACOS_ART_SYSROOT` with `ACOS_ALLOW_ART_SKIP=1` and a view test directory:

```bash
cargo test -p acos-webview -p acos-services -p acos-art -p acos-cli -p acos-mcp -p acos-netd
```

Result: 3525 passed, 0 failed, 42 ignored across 277 test binaries.

| Crate | Passed | Ignored |
|---|---:|---:|
| `acos-art` | 478 | 1 |
| `acos-cli` | 649 | 36 |
| `acos-mcp` | 204 | 2 |
| `acos-netd` | 29 | 0 |
| `acos-services` | 1899 | 3 |
| `acos-webview` | 266 | 0 |
| Total | 3525 | 42 |

### Doc and contract checks

```bash
cargo test -p acos-mcp --test docs --test guide --test documentation_args
cargo test -p acos-services --test modules_doc
```

Result: `docs` 1, `guide` 14, `documentation_args` 4, `modules_doc` 2 passed. `cargo test -p acos-protocol --test schemas` passed 2/2. `cargo test -p acos-verify` passed 234 unit tests and 58 scenario tests.

### Layout

`tools/verify/check-layout.sh` passed, including `check-private: ok` and `check-layout: ok`.

## Commits

- `a7ffc62a1` `feat(webview): apply Session network rules to page connections`
- `91c16d7f4` `feat(locale): resolve multi-tag app locales like Android 14`
- `ed3394e5b` `docs(webview): record why hidden page visibility stays unsupported`
- `889b5dd2c` `fix(webview): keep loopback direct unless denied and report DNS failures`
- `a050da27b` `fix(webview): keep page loopback and DNS inside the Session`

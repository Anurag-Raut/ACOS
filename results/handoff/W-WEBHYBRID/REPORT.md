# W-WEBHYBRID — hybrid apps on WebView

| item | value |
|---|---|
| branch | `v0110/webview-hybrid` |
| base | `6832ff4dd` (`v0110/webview-cookie-policy`) |
| head | local commit containing this report (not pushed) |
| status | engine and provider work complete and live-tested; full ART fixture scenario NOT RUN |

## 1. What is delivered

| # | deliverable | state |
|---|---|---|
| 1 | `WebViewClient.shouldInterceptRequest` for `http(s)`, `file` and custom schemes, with method, headers, `isForMainFrame`, `hasGesture`, `isRedirect`, `frameId`, status, reason, headers, encoding and streamed body; `null` continues to the network; no POST body | done for page/iframe/subresource/fetch/XHR `Fetch` requests. Workers and `ServiceWorkerClient` are not covered (see §5). |
| 2 | `createWebMessageChannel`, `WebMessagePort` (post, close, callback, transfer), `postWebMessage` with target origin | done. String payloads work in both directions; non-string payloads are a structured refusal. |
| 3 | androidx.webkit support library boundary through the glue class | done. Reports only implemented features: `WEB_MESSAGE_LISTENER`, `DOCUMENT_START_SCRIPT:1`, `WEB_MESSAGE_PORT_POST_MESSAGE`, `WEB_MESSAGE_PORT_CLOSE`, `WEB_MESSAGE_PORT_SET_MESSAGE_CALLBACK`, `CREATE_WEB_MESSAGE_CHANNEL`, `POST_WEB_MESSAGE`, `WEB_MESSAGE_CALLBACK_ON_MESSAGE`. Never claims array-buffer or payload features. |
| 4 | WebSockets while cookies are off | done. Cookies-off allows WebSockets, clears the cookie store first, checks handshake headers, discards handshake-response cookies, emits structured warning `view.cookieLeaked` and stderr warning. Existing refusals remain for service/shared/nested workers and speculation rules. |
| 5 | tests and fixture | 4 new live engine tests; 3 updated existing test files; `webview-probe` `arm=hybrid` with `assets/hybrid/` and `scenarios/webview-hybrid.yaml`. No Capacitor runtime was present in local caches, so no Capacitor fixture was added. |
| 6 | Tuta Calendar needs | addressed at engine level: app-served `https://assets.tutanota.com/index-app.html`-style pages use `shouldInterceptRequest`; message channel and WebSocket-with-cookies-off work. The real app was not launched here. |

### 1.1 Cost for a normal page

When the app's client does not override `shouldInterceptRequest`, the provider does
not send `view.setInterceptAll`. The broker keeps only its default `file://` and
`content://` Fetch patterns, so `http(s)` page loads take no per-request pause.
The JavaScript bridge lane (thread and queue) is opened lazily only when an
interface, message listener, document-start script or message port is used. A
plain page has no extra thread.

## 2. Implementation notes

- Provider: `WebViewChromiumCore.intercept()` calls
  `shouldInterceptRequest(WebView, WebResourceRequest)` on the background caller
  thread when `mInterceptAll` is set; `mInterceptAll` is true only if the client
  class overrides the method. `WebResourceResponse` fields map to the wire.
  `WebViewChromium` delegates `createWebMessageChannel` and
  `postMessageToMainFrame`.
- Boundary: `SupportLibBoundary.java` provides the provider factory and handler
  objects; boundary interface classes are loaded from the handler's class loader
  and invoked reflectively. The provider Java does not reference
  `org.chromium.support_lib_boundary.*` directly. `gen-webview-provider.py`
  emits a public `android.webkit.WebMessagePort` hidden stub; `--check` is clean.
- Broker: `crates/acos-webview/src/view/bridge.rs` holds the interface shim,
  listener shim, document-start scripts, origin matcher and the page-world port
  hub. `server.rs` adds the wire ops, events, intercept fields and cookie-leak
  forwarding; `view.rs` adds cookie/WebSocket handling, intercept fields and
  fulfilled-response `Set-Cookie` retention; `cdp.rs` routes bridge events to
  the per-view lane.
- JS interface is synchronous as on Android: the page reports the call through
  the binding and waits in `prompt()`, which the broker answers with the
  provider's result.
- Fixture: `fixtures/apps/webview-probe` `arm=hybrid` serves
  `https://localhost/index.html` from `assets/hybrid/` via
  `shouldInterceptRequest` with CSS, a module script, fetch, a 404, an iframe,
  a network-bypass request (other origin returns `null`), wrong-target-origin
  message check, and a raw `WebMessageChannel` round trip both ways. The scenario
  `scenarios/webview-hybrid.yaml` asserts those neutral `hybrid ...` status
  lines.

## 3. Tests and live runs

Commands used (same pattern for every test binary; replace the test name):

```sh
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR=$PWD/.cache/target
unset TMPDIR
tools/art-runtime/run-exclusive.sh --task W-WEBHYBRID -- \
  tools/guard/guarded.sh --mem 8G --time 280 -- \
  env ACOS_WEBVIEW_TEST=1 CARGO_TARGET_DIR=$PWD/.cache/target \
  cargo test -j 2 -p acos-webview --test <name> -- --nocapture --test-threads=1
```

| run | result |
|---|---|
| `cargo test -j 2 -p acos-webview --lib` (guarded light build) | **126 passed, 0 failed** (0.82 s) |
| live `webview_hybrid` | **4 passed, 0 failed** (0.30 s): intercept assets/fields/404/redirect/POST method/continue; fail + recovery; listener + start script + origin filtering + removal; channel/origin/transfer/close |
| live `engine_gate` | **1 passed, 0 failed** (5.45 s) |
| live `cookie_policy` | **4 passed, 0 failed** (1.55 s) |
| live `wv_fix_b::javascript_bridge_replies_return_to_calling_frame` | **1 passed, 0 failed** (0.14 s) |
| live `wv_fix_b::adopted_popup_has_javascript_interfaces_before_first_inline_script` | **1 passed, 0 failed** (0.16 s) |
| live `wv_fix_b::file_iframe_img_load_and_script_reads_are_denied` | **1 passed, 0 failed** (0.18 s) |
| live `wv_settings::file_url_interception_covers_plain_and_localhost_urls` | **1 passed, 0 failed** (0.12 s) |

Build checks (guarded light build, disk 83%):

- `ACOS_APP_ONLY=webview-provider tools/build/build-apps.sh` built
  `fixtures/build/apps/webview-provider.apk` (74131 bytes).
- `ACOS_APP_ONLY=webview-probe tools/build/build-apps.sh` built
  `fixtures/build/apps/webview-probe.apk` (42162 bytes).
- `python3 tools/build/gen-webview-provider.py --check` exited 0.
- `cargo test -j 2 -p acos-webview --lib --tests --no-run` compiled all test
  binaries.

### Contract changes (named per COMMON rules)

1. `window.<interface>.<method>(...)` is now **synchronous** (returns the value,
   throws on provider error) instead of returning a Promise. Tests changed:
   `tests/engine_gate.rs` (`window.acosEcho.echo('ping')[0]` and synchronous
   try/catch) and `tests/wv_fix_b.rs` (bridge replies in main and srcdoc iframe).
2. Cookies-off now **allows WebSockets** instead of refusing them. Tests changed:
   `tests/cookie_policy.rs` expects `/ws` and `/worker-ws` to be requested with
   no cookie and updates the negative lists. `Set-Cookie` in fulfilled intercept
   responses is kept unless cookies are blocked.
3. A failed main-frame intercept makes `view.loadUrl` answer
   `NAVIGATION_FAILED` (`net::ERR_ACCESS_DENIED`); no `navigation.failed` event
   is emitted for that case.
4. `fetch()` pauses report `resourceType:"XHR"` (verified live); wire docs list
   the new ops/events/fields in `results/handoff/WVB/WIRE.md` (§4.2.2–§4.2.4,
   §4.3, §5.1–§5.3).

## 4. NOT RUN

Full ART/emulator fixture scenario was not run: no prebuilt `acos` binary was
present in this worktree, and COMMON restricts builds to narrow crates. Exact
command for the lead after building the CLI/runtime and linking the shared
sysroot assets:

```sh
ACOS_APP_ONLY="webview-provider webview-probe" tools/build/build-apps.sh
cargo build -j 2 -p acos-cli -p acos-art -p acos-netd
tools/art-runtime/run-exclusive.sh --task W-WEBHYBRID -- \
  tools/guard/guarded.sh --mem 8G --time 300 -- \
  target/debug/acos verify scenarios/webview-hybrid.yaml --engine art --json
```

Also not measured live: the full Tuta Calendar app launch, a Capacitor runtime
fixture (no local runtime in Gradle/npm caches), and exact cost delta on the ART
emulator for a normal page versus a client that overrides
`shouldInterceptRequest` (design cost is zero extra Fetch patterns and no bridge
thread; not timed on device).

## 5. Gaps, limits and risks

- `shouldInterceptRequest` covers page/frame/subresource/fetch/XHR requests
  paused by the view's Fetch domain. Workers and `ServiceWorkerClient` requests
  are not attached to that view session and are not intercepted; worker
  WebSockets still run and are checked for cookie leaks when cookies are off.
- WebMessage payloads are strings only; array-buffer and non-string payloads are
  refused in the page/host, never converted silently. Port transfer supports one
  level of ports per message.
- Listener and document-start-script installation applies from the next
  navigation; removal affects subsequent documents. A pre-existing document is
  not retrofitted with a listener object.
- The port hub lives in the main-frame page world and resets with the document;
  pair ids are lazily materialized, so after a navigation a not-yet-transferred
  pair id could be materialized again by the new document.
- The 30 s dead-callback/intercept timeout path is not exercised by the live
  tests.
- The `view.cookieLeaked` event is implemented and wired, but the current test
  server did not deterministically induce a leak, so that event/warning path has
  no live test assertion.
- Capacitor fallback to `addJavascriptInterface` remains available; unsupported
  androidx features get structured refusals. No Capacitor or Tuta live run was
  performed in this slice.

## 6. Expected metric impact

- Normal pages without an overriding client: expected neutral. No extra Fetch
  pattern, no bridge lane thread, no extra guest class load; not measured on the
  emulator.
- Pages with a hybrid client: one `req.intercept` round trip per request plus
  provider `shouldInterceptRequest` call; expected like Android's emulator, not
  measured here.
- Cookies-off sessions: enable request and response Fetch stages and worker
  auto-attach as before; unchanged cost for cookies-on sessions.

## 7. Files changed

- `crates/acos-webview/src/cdp.rs`, `server.rs`, `view.rs`,
  `view/bridge.rs` (new)
- `crates/acos-webview/tests/webview_hybrid.rs` (new), `cookie_policy.rs`,
  `engine_gate.rs`, `wv_fix_b.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/SupportLibBoundary.java` (new),
  `WebViewChromium.java`, `WebViewChromiumCore.java`
- `fixtures/apps/webview-provider/src/org/chromium/support_lib_glue/SupportLibReflectionUtil.java` (new)
- `fixtures/apps/webview-provider/hidden-stubs/WebMessagePort.java` (new)
- `tools/build/gen-webview-provider.py`
- `fixtures/apps/webview-probe/src/dev/acos/fixtures/webview/MainActivity.java`
- `fixtures/apps/webview-probe/assets/hybrid/*`, `assets/hybrid-secret.txt` (new)
- `scenarios/webview-hybrid.yaml` (new)
- `results/handoff/WVB/WIRE.md`, `results/handoff/W-WEBHYBRID/REPORT.md` (new)

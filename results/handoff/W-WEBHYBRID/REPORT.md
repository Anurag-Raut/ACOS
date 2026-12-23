# W-WEBHYBRID — hybrid apps on WebView

| item | value |
|---|---|
| branch | `v0110/webview-hybrid` |
| base | `6832ff4dd` (`v0110/webview-cookie-policy`); merged `v0110/integration` at `1a74ce015` |
| head | local commit containing this report (not pushed) |
| status | complete; live-tested on ART and Tuta Calendar |

## 1. Delivered behaviour

| # | deliverable | state |
|---|---|---|
| 1 | `WebViewClient.shouldInterceptRequest` for `http(s)`, `file` and custom schemes, with method, headers, `isForMainFrame`, `hasGesture`, `isRedirect`, `frameId`, status, reason, headers, encoding and streamed body; `null` continues to the network; no POST body | done for page/iframe/subresource/fetch/XHR `Fetch` requests. Workers and `ServiceWorkerClient` requests are not covered (see §5). |
| 2 | `createWebMessageChannel`, `WebMessagePort` (post, close, callback, transfer), `postWebMessage` with target origin | done. String payloads work in both directions; non-string payloads are a structured refusal. |
| 3 | androidx.webkit support library boundary through the glue class | done. Reports only implemented features: `WEB_MESSAGE_LISTENER`, `DOCUMENT_START_SCRIPT:1`, `WEB_MESSAGE_PORT_POST_MESSAGE`, `WEB_MESSAGE_PORT_CLOSE`, `WEB_MESSAGE_PORT_SET_MESSAGE_CALLBACK`, `CREATE_WEB_MESSAGE_CHANNEL`, `POST_WEB_MESSAGE`, `WEB_MESSAGE_CALLBACK_ON_MESSAGE`. Never claims array-buffer or payload features. |
| 4 | WebSockets while cookies are off | done. Cookies-off allows WebSockets, clears the cookie store first, checks handshake headers, discards handshake-response cookies, emits structured warning `view.cookieLeaked` and stderr warning. Existing refusals remain for service/shared/nested workers and speculation rules. The leak warning now has a deterministic live test. |
| 5 | WebMessage port id lifecycle | done. The host increments a port epoch on each main-frame document commit; pair ids are `e<epoch>c<n>a`/`e<epoch>c<n>b`; the page hub only materializes ids from the current epoch. |
| 6 | Page-driven animation frames | done. The provider pumps frames after a damaged render while pixels change (bounded by 40 frames, 600 ms and 8 identical frames). This fixes the Tuta Calendar frozen modal fade/scrim. |
| 7 | `ServiceWorkerController` without a crash | done. `getInstance()` returns one cached controller, settings store Android's four values, and `setServiceWorkerClient` accepts and stores the client with a warning. Service worker request interception callbacks remain unsupported. |
| 8 | tests and fixture | 3 new live engine tests (port navigation, JS interface timeout, WebSocket cookie leak); `WireGuest` gained `set_ignore_js_calls`; `webview-probe` has arms `hybrid`, `anim`, `sw`, `cost-normal`, `cost-intercept`. 32 positive and 30 negative `webview-*` scenarios. No Capacitor runtime was present in local caches, so no Capacitor fixture was added. |
| 9 | Tuta Calendar | latest live run: `works` (1/1, 20-node tree, 2 taps, launch 940 ms, first frame 351 ms). Post-fix series: 5/5 `works`. |

### 1.1 Cost when unused

When the app's client does not override `shouldInterceptRequest`, the provider does
not send `view.setInterceptAll`. The broker keeps only its default `file://` and
`content://` Fetch patterns, so `http(s)` page loads take no per-request pause.
The JavaScript bridge lane (thread and queue) is opened lazily only when an
interface, message listener, document-start script or message port is used. A
plain page has no extra thread.

## 2. Part 2 gap fixes

### 2.1 Port id lifecycle

`Bridge.port_epoch` in `crates/acos-webview/src/view/bridge.rs` increments on
each main-frame document commit. `create_message_channel` returns
`e<epoch>c<n>a`/`e<epoch>c<n>b`. `PORT_HUB.pairOf` requires the id epoch to match
the current document epoch, and the host sets `self.__acosPortEpoch` before it
evaluates the hub. A pair id from an earlier document is not materialized.

Live test: `webview_hybrid::message_port_ids_do_not_survive_navigation` passes.

### 2.2 Deterministic timeout and cookie-leak tests

- `WireGuest` now has `set_ignore_js_calls`. The test
  `unanswered_javascript_interface_call_times_out_and_page_stays_usable` waits
  the real 30 s `HOST_REQUEST_TIMEOUT`, asserts that the page sees the structured
  timeout error, asserts that the page remains usable, and then makes a second
  call succeed.
- `cookies_off_warns_when_a_worker_websocket_handshake_carries_a_cookie` uses a
  worker that opens `/worker-ws-cookie` (a 101 response with
  `Set-Cookie: srvworkerws=1`) and then immediately opens `/worker-ws2`, before
  `pump_cookies_off_workers` clears the store. The server observes the cookie in
  the second handshake, the broker emits `view.cookieLeaked` and the stderr
  warning, and the test asserts that the first handshake carried no cookie. The
  test takes about 0.28 s.

### 2.3 `ServiceWorkerController`

`AcosServiceWorkerController` and `AcosServiceWorkerWebSettings` are new
provider classes. `getServiceWorkerController()` returns a cached singleton.
The settings object stores `cacheMode`, `allowContentAccess`, `allowFileAccess`
and `blockNetworkLoads` with Android defaults (`-1`, `true`, `true`, `false`).
`setServiceWorkerClient` accepts and stores the client, and logs
`ServiceWorkerClient set; service worker request interception is unsupported`
when the client is non-null. The provider does not call the client's
`shouldInterceptRequest`.

Live scenario: `scenarios/webview-serviceworker.yaml` passes; the negative twin
`scenarios/negative/webview-serviceworker.yaml` fails with `ASSERTION_FAILED`.

### 2.4 Frame pump and Tuta animation

Root cause: page-driven CSS/WAAPI animation frames never advanced because guest
frame pulling was demand-only. Modal fade and scrim animations froze near the
start, which caused flaky `BLANK_WEBVIEW`.

Fix: after a render that reports `hasDamage:true`, the provider pumps up to 40
frames at 16 ms intervals while pixels change. It stops after 8 identical
frames, 40 frames or 600 ms. Pump state is under `mFrameLock` and resets on
`render.invalidated`. `setFrame` compares the new bitmap with the previous one
using `Bitmap.sameAs` and returns whether it changed.

Live scenario: `scenarios/webview-animation.yaml` passes; the negative twin
fails with `ASSERTION_FAILED`. Tuta Calendar reaches a fully painted Recover
dialog with a full scrim and the latest live run reports `works`.

## 3. Cost measurement

Method: `webview-probe` arms `cost-normal` and `cost-intercept` write timing
markers to logcat. Page load is the probe's `finished ms=`/`one ms=`/`many ms=`.
First frame is the first `ACOSWvProvider: frame decoded view=1` timestamp after
the `start` marker. I ran 10 alternating runs of installed v0.10.0 and the
current branch for `cost-normal`, plus 10 current-branch runs for
`cost-intercept`. Each run used its own artifact directory and isolated
sockets.

| run | n | page load median / p95 (min–max) | first frame median / p95 (min–max) |
|---|---|---|---|
| v0.10.0 normal page | 10 | 21.0 / 22.65 ms (20–24) | 23.5 / 25.55 ms (22–26) |
| current normal page | 10 | 21.0 / 21.55 ms (20–22) | 23.0 / 24.0 ms (22–24) |
| current intercept, 1 request | 10 | 21.0 / 22.0 ms (20–22) | 25.0 / 26.55 ms (24–27) |
| current intercept, 40 sequential XHRs | 10 | 33.0 / 34.55 ms (32–35) | — |

Per-request cost from `(manyMs - oneMs) / 39`: median **0.31 ms**. The
v0.10.0 provider does not support `http(s)` `shouldInterceptRequest`, so the
intercept case has no v0.10.0 baseline.

The normal-page load and first-frame medians match v0.10.0 within noise. One
extra bounded cost is visible in the logs: the animation pump produced 9 frames
for a static page load where v0.10.0 produced 1. This is the stable-frame stop
cost of the animation fix; it is bounded by 8 identical frames, 40 frames and
600 ms per damaged invalidation burst.

## 4. Tests and live runs

Commands used for the live engine tests (replace the test binary and filter):

```sh
source .cache/live-env.sh
ACOS_WEBVIEW_TEST=1 CARGO_TARGET_DIR="$PWD/.cache/target" \
  ACOS_WEBVIEW_CACHE="$PWD/.cache/webview" ACOS_VIEW_TEST_DIR="/tmp/opencode/lv" \
  tools/art-runtime/run-exclusive.sh --task W-WEBHYBRID -- \
  tools/guard/guarded.sh --mem 12G --time 600 -- \
  cargo test -p acos-webview --test <name> <filter> -- --nocapture --test-threads=1
```

| run | result |
|---|---|
| live `webview_hybrid` | **6 passed, 0 failed** (30.68 s); includes port navigation, JS interface timeout (30.0 s), and the four earlier hybrid tests |
| live `webview_hybrid` filter `message_` | **3 passed, 0 failed** (earlier gap (a) run) |
| live `cookie_policy` | **5 passed, 0 failed**; includes the deterministic worker WebSocket cookie-leak test (about 0.28 s) |
| `python3 tools/build/gen-webview-provider.py --check` | pass |
| `ACOS_APP_ONLY="webview-provider webview-probe" tools/build/build-apps.sh` | provider 74131 bytes; probe 42162 bytes |
| live positive scenarios `scenarios/webview-*.yaml` | **32/32 pass** |
| live negative scenarios `scenarios/negative/webview-*.yaml` | **30/30 expected fail** (27 `ASSERTION_FAILED`, 3 `APP_CRASHED`) |
| Tuta Calendar live run | **1/1 works**; 20-node tree, 2 taps, launch 940 ms, first frame 351 ms, peak RSS 141 MiB, guest exit 0 |

Scenario fix: `scenarios/webview-fair.yaml` accepted only frame sequence numbers
starting with `2-9`, so a valid `seq=16` after the animation pump did not match.
The pattern now accepts all sequences at or above 2. The scenario passes after
the fix.

## 5. Gaps, limits and risks

- `shouldInterceptRequest` covers page/frame/subresource/fetch/XHR requests
  paused by the view's Fetch domain. Workers and `ServiceWorkerClient` requests
  are not attached to that view session and are not intercepted. The
  `ServiceWorkerController` object exists and accepts settings and a client, but
  it does not deliver request callbacks.
- WebMessage payloads are strings only; array-buffer and non-string payloads are
  refused in the page/host, never converted silently. Port transfer supports one
  level of ports per message.
- Listener and document-start-script installation applies from the next
  navigation; removal affects subsequent documents. A pre-existing document is
  not retrofitted with a listener object.
- The 30 s JS interface timeout now has a live test. The 30 s `req.intercept`
  timeout still has no live test.
- The cookie-leak check is after the fact. It reports `view.cookieLeaked` and
  discards handshake-response cookies, but it cannot stop a handshake that
  already carries a cookie.
- The animation pump adds bounded frames on static pages (9 frames versus 1 for
  v0.10.0 on the cost probe). The limit is 8 identical frames, 40 frames and
  600 ms per damaged invalidation burst.
- Capacitor fallback to `addJavascriptInterface` remains available; unsupported
  androidx features get structured refusals. No Capacitor runtime was present in
  local caches. Tuta Calendar was run live and reports `works`.

## 6. Files changed

- `crates/acos-webview/src/cdp.rs`, `server.rs`, `view.rs`, `view/bridge.rs`
- `crates/acos-webview/tests/common/mod.rs`, `webview_hybrid.rs`,
  `cookie_policy.rs`, `engine_gate.rs`, `wv_fix_b.rs`
- `fixtures/apps/webview-provider/src/com/android/webview/chromium/AcosServiceWorkerController.java`,
  `AcosServiceWorkerWebSettings.java`, `SupportLibBoundary.java`,
  `WebViewChromium.java`, `WebViewChromiumCore.java`,
  `WebViewChromiumFactoryProvider.java`
- `fixtures/apps/webview-provider/src/org/chromium/support_lib_glue/SupportLibReflectionUtil.java`
- `fixtures/apps/webview-provider/hidden-stubs/WebMessagePort.java`
- `tools/build/gen-webview-provider.py`
- `fixtures/apps/webview-probe/src/dev/acos/fixtures/webview/MainActivity.java`
- `fixtures/apps/webview-probe/assets/hybrid/*`, `assets/hybrid-secret.txt`
- `scenarios/webview-hybrid.yaml`, `webview-animation.yaml`,
  `webview-serviceworker.yaml`, `webview-cost-normal.yaml`,
  `webview-cost-intercept.yaml`, `webview-fair.yaml`
- `scenarios/negative/webview-hybrid.yaml`, `webview-animation.yaml`,
  `webview-serviceworker.yaml`, `webview-cost-normal.yaml`,
  `webview-cost-intercept.yaml`
- `results/handoff/WVB/WIRE.md`, `results/handoff/W-WEBHYBRID/REPORT.md`

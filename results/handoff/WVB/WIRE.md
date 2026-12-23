# WVB/WV2 wire protocol (guest WebView provider ⇄ host WebView broker)

Version **2** (WV7). Owner: WVB (host broker, `crates/acos-webview`). Consumer:
WV2 (guest provider). This file is normative: the broker's `wire` module in
`crates/acos-webview/src/wire.rs` implements exactly this and its unit tests are
the executable copy of §1–§3. Changes bump `proto` and are additive otherwise
(unknown ops answer `UNSUPPORTED`, never a silent success).

### v2 (WV7: the version is an integer)

`proto` is the **integer** `2` on both sides. A version is a number, never a
float: a guest that says `1`, `1.0`, WV6's `1.1` or anything else is answered
`PROTO_VERSION`, whose message names `2` (never a silent coercion). Everything
WV6 added under its `1.1` label is part of v2, and the provider/broker
implementations are unchanged for it:

* `view.setVisibility` (`{view, visible, windowVisible}`) — a hidden View tells
  the engine (`Page.setWebLifecycleState`: frozen/active) so the renderer stops.
* `view.settings` (`{view, settings:{…}}` → `{applied:[…], rejected:[…]}`) —
  settings changed after `view.create`. A rejected key is never silently
  dropped: the provider raises, naming the setting.
* `view.scrollTo` (`{view, x, y}` → engine `contentWidth/contentHeight/
  scrollX/scrollY`); the same four fields are added to every `render` response,
  so `compute*ScrollRange/Offset/Extent` answer from engine truth after the
  first frame (guest geometry only until then).
* `view.clearCache` (`{view, includeDiskFiles:bool}` → `{view, includeDiskFiles,
  cleared:true}`) — clears the HTTP cache of the authenticated Session's
  `BrowserContext` only. `includeDiskFiles` is required and must be a JSON
  boolean; ACOS Session contexts have a memory-only HTTP cache, so both `false`
  and `true` evict that context's cached responses. Cookies, DOM storage and
  history are untouched, and another Session stays warm.
* `view.focusChanged` (host event `{view, focused, editable, type, tag}`) — the
  page's focused editable field, from `document.activeElement`; it backs
  `onCheckIsTextEditor`/`onCreateInputConnection`. The `ax` tree is exposed by
  the provider as virtual `AccessibilityNodeProvider` descendants (no new op).
* A connection-level error frame has id **`"g?"`** (a failed gate attach, or a
  second connection). Both are **fatal for every pending request** on that
  connection: the provider fails all of them with the frame's code (an attach
  failure is `ENGINE_UNAVAILABLE`) instead of waiting for their timeouts.

## 0. Transport

* One **Unix stream socket per session** (`SOCK_STREAM`). ACOS creates it at a
  host path it owns and bind-mounts it read-write into the guest; the guest path
  is `/run/acos/webview.sock` (the session sandbox binds it there; the socket fd
  is the only way out — the guest never sees a DevTools port, a target id or a
  Chromium pid).
* Nothing else is on the socket. No TCP, no WebSocket, no payload escaping
  beyond §1 (JSON is UTF-8, never base64-wrapped for frames).
* The guest connects once per session, sends `hello`, and keeps the connection
  for the session's life. `hello.proto` is `1.1` in v1.1. One connection per
  session socket; a second connection is rejected with `ALREADY_CONNECTED`.
* If the engine dies the broker restarts it, closes the socket with a final
  event `engine.restarted` (views are gone) and the guest provider must
  re-create its views. The broker never silently continues.

### 0.1 The gate ⇄ shared broker attach handshake (attach **v2**, WVSCOPE)

The per-session gate (`crates/acos-webview/src/gate.rs`) is the shared broker's
only client, and it is a *different binary* from it: the gate is linked into the
session launcher, the broker is `acos-webview --shared`. A broker that outlives
its spawner can therefore be a broker from **another build** — measured
(WVTAIL §3): the host-wide endpoint was held by a leftover daemon built from an
earlier branch, so a run of the new code silently measured the old code.

Before any framed byte on the shared socket, the gate sends **one line** (ASCII
JSON object + `\n`, at most 4096 bytes, never a wire frame):

```
{"attach":2,"build":"<client build id>","session":"<opaque session label>"}\n
  build id := "<crate version>+g<git sha>.<source hash>[-dirty]"
              (a digest of the workspace sources; `acos-webview::build_id()`)
```

The bytes are exactly that: `serde_json`'s sorted-key object, `attach` then
`build` then `session`, one `\n`. `gate::encode_attach` is the normative
implementation and its test pins the bytes.

The daemon answers **one line**:

| answer | meaning |
|---|---|
| `{"ok":true,"build":"<daemon build id>"}\n` | same build: the connection is a session; the framed wire follows |
| `{"ok":false,"code":"BUILD_MISMATCH","build":"<daemon>","sessions":n,"exiting":bool}\n` | another build. `sessions` is the daemon's live session count; `exiting:true` (only when `sessions` is `0`) means it is stopping itself now |
| `{"ok":false,"error":"attach version unsupported"}\n` | an attach version this daemon does not speak (a pre-v2 daemon answers exactly this to `attach:2`) |

Rules, both sides:

* `BUILD_MISMATCH` is not on the guest wire: the guest never sees it (this is the
  gate's own handshake; §3's codes are the guest's). The gate names both builds
  on stderr and in the broker log.
* A daemon of another build with **live sessions** is left alone (its engine
  belongs to a session somebody is still using) and the gate attaches to its own
  endpoint from then on: `<dir>/broker-<source8>.sock` next to `broker.sock`,
  where `<source8>` is the first 8 hex digits of the source hash — two builds
  cannot meet on one path by construction.
* A daemon of another build with **no session** is `exiting:true`: it stops
  itself, and the gate spawns this build's broker on the same `broker.sock` once
  the endpoint stops answering. No daemon is left behind, and no second daemon
  is started beside a dying one.
* A daemon that answers `ok` **without** a build id is refused like a mismatch:
  it cannot prove what it is, which is the whole point of the handshake.
* `attach:1` (a gate that predates v2) is still served by a v2 daemon — it is the
  *client* that must not trust a stranger, and the answer still names the build —
  with one line in the broker log saying so. Any other version is refused as
  above.
* The guest `hello` result carries the same fact for the guest's benefit (§4.1
  `broker.build`/`broker.pid`, and `engineStatus.build`), so a provider that
  reconnects can tell whether it is talking to the same engine build.

## 1. Framing (normative)

Every message is one **frame**:

```
frame   := uint32_be length, body[length]
length  := 1 .. 67_108_864            (64 MiB cap)
body[0] := kind
kind 1  := JSON message, body[1..] is UTF-8 JSON (a JSON *object*)
kind 2  := BLOB, body[1..] is:
             uint32_be nid, id[nid]        (UTF-8 id, ASCII)
             uint8 format                   0 = png, 1 = rgba8888
             uint32_be width, height, stride
             uint64_be seq                   (monotone per view, frame counter)
             data[rest]
```

* A `length` of 0 or > 64 MiB, or an unknown `kind`, is a fatal framing error:
  the peer sends one JSON frame `{"event":"fatal","code":"BAD_FRAME",...}` if it
  still can, then closes. Partial frames are never delivered.
* A BLOB's `id` **always** matches the `id` of the JSON response that precedes
  it on the same stream (`render`). Reading the JSON response and then the BLOB
  is the only legal order; the broker writes them back-to-back under one lock.
* BLOB data is `stride * height` bytes (`png`: `stride` is the byte length of
  the PNG and `height` is the view height in device pixels).

## 2. Messages

A JSON message has one of three shapes:

| shape | keys | direction |
|---|---|---|
| request | `{"id": "<dir><n>", "op": "<name>", …}` | both |
| response (ok) | `{"id": "<same>", "ok": true, "result": {…}}` | both |
| response (error) | `{"id": "<same>", "ok": false, "error": {"code","message","detail"?}}` | both |
| event | `{"event": "<name>", …}` (no `id`) | both |

* `id` = `"g<n>"` for guest→host requests, `"h<n>"` for host→guest requests
  (`n` decimal, per-direction counter, never reused within a connection). The
  prefix makes a misdirected reply detectable instead of a hang.
* Requests may be answered **out of order** and may be in flight concurrently
  (the broker handles them on a worker pool). The guest must not assume FIFO.
  Exceptions that are ordered on the wire: `render` JSON then its BLOB.
* Unknown `op` → `UNSUPPORTED`. Unknown JSON keys are ignored (forward
  compatibility). Unknown `event` names are ignored by the receiver.
* Input acks (v1.1, `input.touch`/`input.tap`): under
  `--enable-begin-frame-control` the engine routes a dispatched event **in** a
  compositor frame and acknowledges it at the end of the frame that **follows**
  that one. The broker produces that following frame itself (input priority) and
  waits for the ack, so `acked` is engine truth, never a guess; `events` is how
  many were sent, `frameMs`/`ackMs` split the time. `delivered:true` with
  `acked:false` is honest: the event was dispatched and its frame produced, and
  the broker says so in its log — it is never reported as a lost tap.

## 3. Error codes (stable strings)

`BAD_REQUEST` (malformed JSON/params), `BAD_FRAME`, `PROTO_VERSION` (unsupported
`proto`), `ALREADY_CONNECTED`, `NO_VIEW`, `VIEW_EXISTS`, `INVALID_VIEWPORT`,
`NAVIGATION_FAILED`, `JS_EXCEPTION`, `TIMEOUT`, `UNSUPPORTED`,
`ENGINE_UNAVAILABLE`, `ENGINE_CRASHED`, `ENGINE_RESTARTED`, `INTERCEPT_FAILED`,
`FRAME_FAILED`, `INTERNAL`. `message` is human text (< 2000 chars); `detail` is
optional JSON. `NO_VIEW` and `ENGINE_RESTARTED` are different facts: `NO_VIEW` is
"this id was never the session's", `ENGINE_RESTARTED` is "it was, and its target
died with the engine" (re-create it; the broker sent `engine.restarted`).
An unsupported behaviour is an error, never a fabricated success.

## 4. Guest → host requests

`view` is a small integer chosen by the guest provider, unique per session
(one View instance = one target/page). All geometry is in **device pixels**
(display coordinates), `density` is the Android density (`1080x2400 @ 2.625
dpr`). The broker converts to the CSS pixels DevTools input expects by dividing
by `density`; the guest never does that conversion, and the AX bounds it gets
back are already in the same space (measured: passing display pixels straight to
DevTools taps `density` times too far right and down).

### 4.1 Session

| op | params | result |
|---|---|---|
| `hello` | `{proto:1, client:"acos-webview/<ver>", session?:string}` | `{proto:1, session:"<opaque>", broker:{build,pid}, engine:{product, version, revision, protocolVersion, userAgent}, limits:{maxViews, maxFrameBytes}}` |
| `ping` | `{}` | `{pong:true, engineMs:number}` |
| `engineStatus` | `{}` | `{state:"up"\|"restarting"\|"down", restarts:int, build:string, engine:{pid:int, product, version, …}, idleShutdownInMs:int\|null}` |
| `memory` | `{detail?:bool}` | `{engine:{pssMiB,rssMiB,processes:n}, contexts:n, targets:n, blobBytes:n}` |

### 4.2 Views

| op | params | result |
|---|---|---|
| `view.create` | `{view, width, height, density, url?, userAgent?, javascriptEnabled?, transparent?}` | `{view, width, height, density}` |
| `view.destroy` | `{view}` | `{view, destroyed:true}` |
| `view.setViewport` | `{view, width, height, density}` | `{view, width, height, density}` |
| `view.loadUrl` | `{view, url, headers?:{k:v}}` | `{view, url, loadMs}` (returns after `load`; navigation events also fire) |
| `view.loadData` | `{view, data, mime:"text/html", encoding:"utf8"\|"base64", baseUrl?}` | `{view, url:"data:…", loadMs}` |
| `view.reload` / `view.stop` | `{view}` | `{view}` |
| `view.clearCache` | `{view, includeDiskFiles:bool}` | `{view, includeDiskFiles, cleared:true}`. Clears this Session's `BrowserContext` HTTP cache with `Network.clearBrowserCache` on the owned view's target, after earlier pending loads settle and before later loads start. Both boolean values evict the memory-only Session cache; no global profile or other Session cache is touched, and cookies, DOM storage and history are preserved. A missing/non-boolean `includeDiskFiles` is `BAD_REQUEST`; an unknown, destroyed, closed, stale-generation or foreign-context/target view is `NO_VIEW`; a real engine/CDP failure is returned with its wire error code (`INTERNAL`, `TIMEOUT`, `ENGINE_CRASHED`, ...), never a fabricated success. |
| `view.setUserAgent` | `{view, userAgent}` | `{view, userAgent}` |
| `view.setVisibility` | `{view, visible, windowVisible}` | `{view, visible, windowVisible}` (v1.1) |
| `view.settings` | `{view, settings:{key:value,…}}` | `{view, applied:[…], rejected:[…]}` (v1.1). Keys (additive; proto stays 2): `javascriptEnabled`, `userAgent`, `cacheMode` (integer `-1`/`2`), `loadsImagesAutomatically`, `blockNetworkImage`, `blockNetworkLoads`, `domStorageEnabled` (bool; `false` adds a `Page.addScriptToEvaluateOnNewDocument` script with `runImmediately:true` that makes `localStorage`/`sessionStorage` getters return `null`; `true` removes it and takes effect on the next navigation; per view, so another WebView is unaffected; cross-window `storage` events from another same-origin WebView are not suppressed), `useWideViewPort`, `loadWithOverviewMode`, `textZoom` (positive percent), `standardFontFamily`/`fixedFontFamily`/`sansSerifFontFamily`/`serifFontFamily`/`cursiveFontFamily`/`fantasyFontFamily` (one `Page.setFontFamilies` call per target), `defaultFontSize`/`defaultFixedFontSize` (clamped 1..72). WV8 adds the two viewport switches: `useWideViewPort` (default `false` = the layout viewport is the View's width in CSS px and `<meta viewport>` is ignored; `true` = honour the page's `<meta viewport>`, and without one use Chromium's Android default of 980 CSS px) and `loadWithOverviewMode` (default `false` = 100 % scale; `true` = `Emulation.setPageScaleFactor(cssWidth / layoutWidth)`, a visual scale that does not change the layout width). Both re-apply the engine's device metrics, so a guest that set them before `view.create` replays them right after it. |
| `view.scrollTo` | `{view, x, y}` (display px) | `{view, x, y, contentWidth, contentHeight, scrollX, scrollY}` (v1.1) |
| `view.evaluateJavascript` | `{view, script, timeoutMs?, userGesture?}` | `{view, valueJson:string\|null, type:"string"\|"number"\|…\|"undefined"}` — `valueJson` is the JSON text of the result (Android's `ValueCallback<String>` contract) |
| `view.addJavascriptInterface` | `{view, name, methods:[string]}` | `{view, name, methods}` |
| `view.removeJavascriptInterface` | `{view, name}` | `{view, name}` |
| `view.history` | `{view, action:"back"\|"forward"\|"clear"}` | `{view, canGoBack, canGoForward}` |
| `render` | `{view, format:"png"\|"rgba", timeoutMs?, ack?:bool}` | JSON `{view, seq, width, height, density, format, bytes, damage:{x,y,w,h}, engineMs, hasDamage, contentWidth, contentHeight, scrollX, scrollY}` **then** the BLOB (§1); the four scroll/content fields are v1.1. **v2 pixels:** `width`/`height` are the frame's real pixel size as the engine produced it, and the BLOB is exactly that. Measured (WV7): this pinned `chrome-headless-shell` cannot emit a device-resolution frame under `--enable-begin-frame-control` — `HeadlessExperimental.beginFrame`'s own `screenshot` captures at the CSS size and ignores `deviceScaleFactor` (a 900x560 device-pixel View came back 343x213 = /density), `Page.captureScreenshot` never answers (every variant times out), and `Page.screencastFrame` reports/carries the CSS size too. The broker therefore takes frames from the view's screencast (device-*surface* pixels, one `beginFrame` per `render`) and reports their real size; the guest scales them into the View (letterboxing, `FILTER_BITMAP`). A device-resolution PNG needs an engine that honours `deviceScaleFactor` in a capture path, which this one does not. |
| `ax` | `{view, maxNodes?, includeIgnored?}` | `{view, count, truncated, nodes:[…]}` (§4.4) |
| `input.touch` | `{view, action:"down"\|"move"\|"up"\|"cancel", points:[{id,x,y,radiusX?,radiusY?,force?}], holdMs?}` | `{view, delivered:true, acked, events, frameMs, ackMs}` |
| `input.tap` | `{view, x, y, holdMs?}` | `{view, delivered:true, acked, events, frameMs, ackMs}` (convenience: down→frame→up) |
| `input.scroll` | `{view, x, y, dx, dy}` | `{view, delivered:true}` |
| `input.key` | `{view, action:"down"\|"up"\|"press", key, code?, keyCode?, modifiers?:[alt,ctrl,meta,shift]}` | `{view, delivered:true}` |
| `input.text` | `{view, text}` | `{view, delivered:true}` (IME commit → `Input.insertText`) |
| `input.setFocus` | `{view, focused:bool}` | `{view, focused}` |

### 4.2.1 Frame pulls are fair across views (WVFAIR)

`HeadlessExperimental.beginFrame` is a browser-global command in the pinned
engine (two targets asking at once crashed it), so frame production is
**serialised per engine** — but the serialisation is a fair queue
(`crates/acos-webview/src/fair.rs`), and a guest may rely on:

* **one frame in flight per view**: however many `render` requests name one
  view, a view has at most one outstanding pull. A request that arrives while
  another for the same view is in flight joins it and gets the same frame (the
  counters say so: `engineStatus.frames.coalesced`);
* **bounded engine time per attempt**: each `beginFrame` attempt may hold the
  engine for `frame_attempt` (750 ms) while the engine serves another view. Once
  the engine serves only one view, an attempt gets the full 2 s it always had
  (`engineStatus.frames.attemptBudgetMs` / `attemptBudgetIdleMs`);
* **a fair queue**: waiting views are granted the engine in priority order, then
  FIFO; a transient retry re-enters at the back, so a slow page's retries
  interleave with other views instead of running back to back;
* **input first**: the frames `input.tap`/`input.touch`/`input.key` need are
  granted ahead of guest pull frames. A slow page therefore delays a tap by at
  most one bounded attempt per frame the tap needs — measured 65 ms on the host
  (worst-case pull 927 ms) and an end-to-end 3 ms tap→page-click in the ART
  two-WebView scenario;
* **no unbounded blocking**: a `render` whose `timeoutMs` elapses while queued
  fails with `TIMEOUT` (`FRAME_FAILED` when the attempts are used up and the view
  has never painted), never a silent hang. A view whose page cannot produce a
  frame inside the budget is answered with its **last real frame**
  (`hasDamage:false`) — never invented pixels.

`engineStatus` reports the gate's own counters under `frames`
(`pulls`, `coalesced`, `attempts`, `retries`, `timeouts`, `inputGrants`,
`contendedAttempts`, `maxWaitMs`, `maxAttemptMs`, `openViews`). They are what a
fairness claim is checked against.

The guest side mirrors the rule: a view pulls at most one frame at a time
(`requestFrame`), `evaluateJavascript` answers asynchronously (Android's
contract — a page that is slow must not block the guest's UI thread), and a
post-input `ax` read waits at most 250 ms for the engine before serving the last
snapshot, so one busy page cannot stall the whole screen tree.

After a `render` that reports `hasDamage:true`, the provider keeps pulling
frames at 16 ms intervals while the decoded pixels keep changing. It stops after
8 identical frames, 40 frames or 600 ms, whichever comes first, and a new
`render.invalidated` event resets that budget. This lets a page-driven CSS or
WAAPI animation advance without guest input. A static page still pays the
bounded stable-frame stop on each damaged invalidation burst.

`view.loadUrl` and friends are **async at the protocol level** even though the
response reports `loadMs`: the response is written after `Page.loadEventFired`
*or* after `Page.loadEventFired` already happened for that navigation; the guest
provider does not have to block its UI thread on it. Every navigation also
produces events (§5.1) in order.

### 4.2.2 Hybrid apps: interception opt-in, listeners, start scripts and message ports

These ops are additive (proto stays 2). The provider sends `view.setInterceptAll`
once when the app's `WebViewClient` overrides `shouldInterceptRequest`; without
that override the broker keeps its default `file://` and `content://` patterns
and pays no per-request pause for `http(s)`.

| op | params | result |
|---|---|---|
| `view.setInterceptAll` | `{view, enabled:bool}` | `{view, interceptAll:bool}` — switch the view's `Fetch` patterns to `*` (all requests paused and sent as `req.intercept`) or back to the default patterns. |
| `view.addWebMessageListener` | `{view, name, allowedOriginRules:[string]}` | `{view, name}` — install `window[name]` for frames whose origin matches, from the next navigation. Rules: `*`, `scheme://host[:port]`, `scheme://*.host[:port]`, or `scheme://` for any host. A duplicate name or invalid rule is `BAD_REQUEST`. |
| `view.removeWebMessageListener` | `{view, name}` | `{view, name}` |
| `view.replyToListener` | `{view, name, contextId, data}` | `{view, delivered:bool}` — call `window[name]`'s message handler in the execution context that sent the message; `false` when that context is gone. |
| `view.addDocumentStartScript` | `{view, script, allowedOriginRules:[string]}` | `{view, identifier:u64}` — run `script` before the page's own scripts in matching frames, from the next navigation. |
| `view.removeDocumentStartScript` | `{view, identifier:u64}` | `{view, identifier}` |
| `webmessage.createChannel` | `{view}` | `{view, ports:[portA, portB]}` — allocate one pair of port ids (`e<epoch>c<n>a`, `e<epoch>c<n>b`). A JS `MessageChannel` is materialized when either id is first used in the same document. |
| `webmessage.postToMainFrame` | `{view, data, targetOrigin, ports:[portId]}` | `{view, delivered:bool}` — deliver a `MessageEvent` to the main frame; if `targetOrigin` is not empty/`*`, it must equal the document origin. A wrong origin or an unknown/gone port returns `false` and moves nothing. |
| `webmessage.portPost` | `{view, port, data, ports:[portId]}` | `{view, delivered:bool}` — post on a port (string data). A transferred/closed/unknown port, or a transferred port id in `ports`, returns `false`. |
| `webmessage.portStart` | `{view, port}` | `{view, started:bool}` — start receiving messages on a port. |
| `webmessage.portClose` | `{view, port}` | `{view, closed:bool}` |

Port ids are opaque strings. `webmessage.createChannel` allocates a pair id
`e<epoch>c<n>a`/`e<epoch>c<n>b`. The host increments `<epoch>` on every
main-frame document commit and sets `self.__acosPortEpoch` before it evaluates
the port hub in the new document. A pair id is materialized lazily only when its
epoch matches the current document; an id from an earlier document is not
materialized. A transferred or closed id becomes `gone` and can never be reused.
Opaque ports received from the page get a per-document id. Payload support is
strings only: an array-buffer or non-string message is a structured refusal
(`ACOS UNSUPPORTED` in the page), not a silent conversion. The hub lives in the
page's main world and is reset with the document.

### 4.2.3 Cookies off and WebSockets

`cookie.setAccept {accept:bool}` → `{accept}` toggles the Session cookie policy
(`CookieManager.setAcceptCookie`). With `accept:false` the broker stashes and
clears the Session's cookie store, strips `Cookie` request headers and
`Set-Cookie` response headers (request and response `Fetch` stages), disables
`document.cookie` (`Emulation.setDocumentCookieDisabled`) and empties
`cookieStore`; `true` restores the stashed cookies. Explicit `cookie.get/set/
has/remove*` ops keep working against the stashed store. WebSockets are
allowed while cookies are off: the handshake is checked after the fact
(`Network.webSocketWillSendHandshakeRequest`) and a non-empty `Cookie` header in
it is reported as the structured warning/event `view.cookieLeaked` (never
silently accepted). Workers with cookies off are auto-attached and paused
before their first statement; service workers, shared workers, nested workers
and speculation rules stay refused.

### 4.2.4 `nav.shouldOverride` and subframes

`Page.frameRequestedNavigation` maps to `nav.shouldOverride` for the main frame
and for custom schemes in any frame. An `http(s)` subframe navigation does not
ask `shouldOverrideUrlLoading` (matching Android's main-frame-only contract).

### 4.2.5 Provider-side `ServiceWorkerController`

`ServiceWorkerController.getInstance()` returns one cached controller per
provider. `getServiceWorkerWebSettings()` returns an object that stores
`cacheMode`, `allowContentAccess`, `allowFileAccess` and `blockNetworkLoads`
with Android's defaults (`-1`, `true`, `true`, `false`). `setServiceWorkerClient`
accepts and stores the client, and logs `ServiceWorkerClient set; service worker
request interception is unsupported` when the client is non-null. The provider
does not call the client's `shouldInterceptRequest`: service worker request
interception is unsupported.

### 4.3 Request interception (`file:///android_asset`, `content://`, `http(s)`)

The broker pauses matching requests with `Fetch` and asks the guest, so the
asset/content bytes never leave the guest except through this channel. Patterns
are `file:///android_asset/*`, `content://*`, `file://*` from `view.loadUrl`,
and, when the guest opts in with `view.setInterceptAll`, `*` for
`shouldInterceptRequest` fidelity (main frame, iframes, subresources, fetch/XHR;
workers are not attached to the view's Fetch domain and stay unintercepted):

| direction | message |
|---|---|
| host → guest request | `{"id":"h7","op":"req.intercept","view":1,"requestId":"…","url":"file:///android_asset/index.html","method":"GET","headers":{…},"resourceType":"Document","isAsset":true,"frameId":"<id>","isForMainFrame":true,"hasGesture":false,"isRedirect":false}` |
| guest → host response | `{"id":"h7","ok":true,"result":{"action":"fulfill","status":200,"reason":"OK","mime":"text/html","encoding":"utf-8","headers":{"access-control-allow-origin":"*"},"bodyB64":"…"}}` |
| | `{"action":"continue"}` — let Chromium fetch it (http/https) |
| | `{"action":"fail","reason":"net::ERR_FILE_NOT_FOUND"}` |

`req.intercept` fields: `method` is the HTTP method without a POST body (Android
passes no POST body); `resourceType` is Chromium's resource type (`Document`,
`Stylesheet`, `Script`, `XHR` for `fetch()`, …); `frameId` is the requesting
frame; `isForMainFrame` is true only for the main-frame `Document` request;
`hasGesture` is Chromium's transient user activation (an input in the last
five seconds); `isRedirect` is true for a redirected request. `fulfill` takes
optional `reason` (HTTP reason phrase), `mime` and `encoding` (`charset=` is
appended to `mime` when `encoding` is given and `mime` has no charset);
`status` defaults to 200 and a missing `mime` leaves no `content-type` header.
`Set-Cookie` in fulfilled responses is kept unless cookies are off. `bodyB64`
cap: 8 MiB; larger → the guest answers `action:"fail"` with reason
`ERR_TOO_LARGE` (assets and content:// are small; a video from content:// is not
supported in v1 and says so). The host answers the pause within 30 s; on
timeout it fails the request with `net::ERR_TIMED_OUT` so a hung provider is
visible instead of a hang. A failed `fulfill`/`fail` intercept fails the
navigation (`view.loadUrl` answers `NAVIGATION_FAILED` for a failed main-frame
intercept; no `navigation.failed` event is emitted for that case).

Matching never uses `shouldInterceptRequest` for `data:` URLs (Chromium does not
network-fetch them). `shouldInterceptRequest` runs on the provider's background
caller thread, not the UI thread.

### 4.4 Accessibility nodes (`ax` result)

One node per non-`ignored` AX node, plus ignored nodes only when
`includeIgnored:true`. Bounds are **display coordinates** (device px, view
origin at 0,0, already scaled by `density`) — the same space as `input.tap`, so
a guest UI-tree merge does not need a transform:

```json
{"nodeId": 41, "parentId": 12, "role": "button", "name": "Tap me",
 "value": null, "description": null,
 "bounds": {"x": 96.0, "y": 512.0, "w": 288.0, "h": 112.0},
 "clickable": true, "editable": false, "focused": false,
 "checked": null, "disabled": false, "backendDOMNodeId": 27}
```

`role` is the Chromium AX role verbatim (`button`, `link`, `StaticText`,
`textField`, `image`, `heading`, `list`, `listitem`, `RootWebArea`, …).
`InlineTextBox`/`generic` nodes with no name and no interesting role are
dropped unless `includeIgnored`. `count` is the number of nodes returned,
`truncated` is true when `maxNodes` cut the list. Order is stable (document
order from the AX tree).

## 5. Host → guest

### 5.1 Events

| event | payload |
|---|---|
| `navigation.started` | `{view, url, isNewNavigation, isRedirect}` |
| `navigation.committed` | `{view, url}` |
| `navigation.finished` | `{view, url, title, canGoBack, canGoForward}` |
| `navigation.failed` | `{view, url, code:"net::ERR_…", message}` |
| `render.invalidated` | `{view, reason:"damage"\|"load"\|"scroll"}` — the provider should schedule a `render`; coalesced, never queued per pixel |
| `js.call` is a **request**, not an event (below) |
| `view.titleChanged` | folded into `navigation.finished` |
| `view.focusChanged` | `{view, focused, editable, type, tag}` — page focus/IME report (v1.1) |
| `webmessage.received` | `{view, listener, data, origin, isMainFrame, contextId}` — a page called `window[listener].postMessage(string)`; reply with `view.replyToListener` using `contextId`. |
| `webmessage.portMessage` | `{view, port, type, data, ports}` — a message received on a port the app started with `webmessage.portStart`; `type` is the JS `typeof` of the payload and `data` is the string payload (or `null` for non-string, which is unsupported); `ports` are newly received opaque port ids. |
| `view.cookieLeaked` | `{view, url}` — structured warning: a WebSocket handshake carried a non-empty `Cookie` header while cookies were off. The broker also logs `acos-webview: WARNING: {"warning":"cookie_leaked_in_websocket_handshake",…}` to stderr. |
| `engine.restarted` | `{restarts, reason}` — every view is gone; the socket stays open |
| `session.closing` | `{reason}` — broker is going away (idle shutdown, host exit); the guest must close and reconnect on the next session |

### 5.2 Host → guest requests

| op | params | guest result |
|---|---|---|
| `nav.shouldOverride` | `{view, url, isRedirect, isMainFrame, gesture}` | `{allow:bool, replace?:bool}` — `allow:false` cancels the navigation; the broker then emits `navigation.failed` with `ERR_ABORTED` only if the guest asked (`reportCancel:true`). |
| `js.call` | `{view, name, method, argsJson, callId}` | `{resultJson:string\|null, error?:string}` — the `prompt()` that waits for this call resolves with `resultJson` (or the call throws synchronously with `error`). |
| `req.intercept` | see §4.3 | see §4.3 |

Answer cap: 30 s per host request. A guest that never answers gets a
`TIMEOUT` on the page side (the JS call throws
`TIMEOUT: guest did not answer js.call within 30s`), and the broker records the
count in `engineStatus` as `unanswered`.

### 5.3 JS interface, both ways

`view.addJavascriptInterface {name, methods}` makes the broker

1. call `Runtime.addBinding({name:"__acos_jsi"})` once per view, and
2. install a page shim (an isolated-world-free `Runtime.evaluate` of a script
   that defines `window.<name>.<method>(...args)`).

A page call sends `Runtime.bindingCalled` with payload
`{"name":"<iface>","method":"<m>","args":[<json args>],"callId":"<n>"}`; the
broker forwards it as a `js.call` request, and the page's next `window.prompt`
waits for the provider's answer, which is decoded with `JSON.parse` and returned
synchronously. A provider error throws an `Error` in the page. The call is
synchronous as on Android's `@JavascriptInterface`; the shim only exposes the
`methods` list, so an unlisted method is a `TypeError` in the page (enforced
host-side). Guest→page is `view.evaluateJavascript`. There is no other path.

Message listener objects are installed per frame by a document-start script
and post a binding message `{"listener":name,"data":string}`; replies call the
frame's handler by `contextId`. `allowedOriginRules` are parsed on the host;
an invalid rule is `BAD_REQUEST`.

## 6. Lifecycle and failure semantics

* `hello` must be the first frame; anything else → `BAD_REQUEST` and the broker
  closes.
* Idle shutdown: with no views open for `idleShutdown` (default 10 min, config),
  the broker sends `session.closing{reason:"idle"}`, closes sockets, and stops
  Chromium. The next `hello` restarts it transparently (~250 ms).
* Crash: Chromium's pid and its `--remote-debugging-pipe` EOF are watched. On
  loss the broker restarts the engine, re-`hello`s nothing (the guest keeps its
  socket), emits `engine.restarted`, and every subsequent view op on an old
  view id answers `ENGINE_RESTARTED` — the restart, not `NO_VIEW`: the id was
  the session's and the engine took the target with it. The broker also logs the
  engine's exit status and stderr tail, and the number of views it dropped, so
  the restart cannot be mistaken for a bookkeeping fault.
* Every response is exactly one JSON frame; the only message that emits two
  frames is `render` (JSON + BLOB).

## 7. Versioning

`proto:2` (an integer). The broker rejects any other `proto` with
`PROTO_VERSION`; the message names `2`. Additive v1.1 ops/fields are listed at
the top of this file. Additive ops/fields do not bump the version; a changed
frame layout, id scheme, or an op whose semantics change does.

The gate ⇄ shared-broker attach line (§0.1) has its **own** version and it is
independent of `proto`: `attach:2` added the build id, its daemon answer carries
the daemon's, and a daemon of another build is refused rather than served. The
guest wire does not change when it moves.

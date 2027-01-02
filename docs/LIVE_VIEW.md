# Live view — protocol v1 (producer side)

Status: **implemented** (producer: track VIEW1a; browser hub: track VIEW1b; interactive input: track HUMANVIEW1; owner decisions ADR-0027 + ADR-0033). §1–§7 are the producer contract; §8 is the hub,
`raydo view`. Nothing here changes an agent-facing reply, the settle rules or a
tracked benchmark metric.

A live ART session can stream its screen and an action/event feed to local
viewers. The stream exists only while a viewer is connected: with no subscriber
the session's frame path does **one atomic load** and nothing else.

* Producer: `raydo-art` (the launcher owns the C1 compositor state).
* Socket: one Unix `SOCK_STREAM` per session, bound in its **own host-only
  directory** (`/run/user/<uid>/raydo-view-<pid>-<seq>/view.sock`, `sun_path`
  ≤ 107 bytes, directory 0700 and owned by this uid, socket 0600). **It is not in
  the session's socket directory** (`raydo-art-<pid>-<seq>`, which is bind-mounted
  into the guest as `/dev/socket`): the app under test and a shared zygote cannot
  see, connect to or replace it (VIEW1c M1). The producer refuses a directory it
  does not own or cannot make 0700, never `chmod`s by path (the mode is set with
  `fchmodat(AT_SYMLINK_NOFOLLOW)` on the directory fd), and serves a subscribe
  line only after `SO_PEERCRED` shows the peer is the same uid.
* Path published in the launcher's ready line as **`stream_socket`** (a string,
  or `null` when the socket could not be bound — a session without a stream is
  still a normal session).
* Registry: `raydo serve` publishes one small JSON file per ready session, see
  §5. A CLI-started session (no `raydo serve`) has a stream socket but no
  registry entry; the ready line and the `raydo serve` session list still name it.

## 1. Client → server

One JSON line, sent immediately after connecting, then nothing else on
`view.sock`. The frame/event socket itself stays unidirectional (`H`/`F`/`E`
out); interactive human input from `raydo view` is routed by the hub through the
session's `serve.sock` `InputDispatch` path (`panel_*`, ADR-0033), never injected
over `view.sock`.

```json
{"v":1,"subscribe":{"frames":true,"events":true,"max_fps":15,"scale":0.5,"format":"png"}}
```

| field | meaning |
|---|---|
| `v` | protocol version, must be `1` |
| `subscribe.frames` | deliver `F` messages (default `true`) |
| `subscribe.events` | deliver `E` messages (default `true`) |
| `subscribe.max_fps` | 1..30 (default 15) |
| `subscribe.scale` | 0.05..1.0 (default 0.5 → 540×1200 for a 1080×2400 session) |
| `subscribe.format` | `"png"` (default, measured cheapest) or `"jpeg"` |

**One encoder per session.** The *first* subscriber fixes `format`, `scale` and
`max_fps`; the hello says which values are active, and a later subscriber's
request for different ones is ignored (it still gets `frames`/`events` as it
asked). This keeps one encode per frame no matter how many viewers watch. The
environment variables `RAYDO_VIEW_FORMAT`, `RAYDO_VIEW_SCALE`, and
`RAYDO_VIEW_MAX_FPS` set the session's default parameters when a subscriber omits
those fields, while explicit fields in the first subscriber's `subscribe`
request override them (`RAYDO_VIEW_JPEG_QUALITY` configures JPEG quality when
JPEG encoding is active).

An unknown `v` is answered with one `E` message carrying `{"v":1,"error":…}` and
the connection is closed.

## 2. Server → client framing

Every message is:

```
+----------------+--------+---------------------------+
| u32 BE length  | u8 type| payload (length-1 bytes)  |
+----------------+--------+---------------------------+
```

`length` counts the type byte **plus** the payload (so it is always ≥ 1).
A consumer must refuse `length == 0` and should refuse `length > 64 MiB`.

### Type `H` — hello (once, first message)

JSON object:

```json
{"v":1,"session":12345,"display":{"w":1080,"h":2400},"format":"png","scale":0.5,"has_home":true}
```

| field | meaning |
|---|---|
| `v` | protocol version (1) |
| `session` | the launcher (`raydo-art`) pid |
| `display.w`,`display.h` | the **session display** size in pixels (frames are `scale` times this) |
| `format` | the active image format |
| `scale` | the active downscale factor |
| `has_home` | optional boolean: `true` when a `CATEGORY_HOME` activity is installed, `false` when none is installed, omitted when unknown |

### Type `F` — frame

Payload = a JSON header **line terminated by `\n`**, immediately followed by the
encoded image bytes (no length prefix of their own: the rest of the payload).

```json
{"seq":42,"generation":41,"w":540,"h":1200,"format":"png","ts_ms":1763158000123,"secure":false}
```

| field | meaning |
|---|---|
| `seq` | the C1 composite revision (monotonic; advances for every buffer the guest posts, and for every layer that goes away, hides, moves or gets another alpha, crop or z) |
| `generation` | the C1 store counter at the capture (advances only when a buffer is posted) |
| `w`,`h` | the encoded image size (`display * scale`, rounded) |
| `format` | `"jpeg"` or `"png"` |
| `ts_ms` | host wall clock at capture (ms since the Unix epoch) |
| `secure` | `true` when a visible window carries `FLAG_SECURE`: the image is then an **all-black placeholder** (1/8 of the display), never the app's pixels. The producer blanks it even if the source hands over content |

**`FLAG_SECURE`** is the window manager's flag (`LayoutParams.flags`); the host
`WmsState` publishes it to the compositor on every `relayout`, so the stream
knows it. While any non-hidden window has it the stream shows the placeholder,
like Android's own screenshot/screen-record blanking. A window the guest
positions itself (no WMS placement) can neither set nor hide it.

**Agent screenshots ignore `FLAG_SECURE`.** `observe` screenshots (`capture_c1`,
the agent's own pixel capture) do **not** honour `FLAG_SECURE`: an agent that asks
for a screenshot gets the real pixels of a secure window. Only the live stream
blanks secure windows. The stream is the surface that leaves the owner's
control, which is why the blanking lives there.

Frames are **not** acknowledged, ordered relative to events beyond `seq`/`ts_ms`,
or re-sent. Intermediate frames are dropped: the producer always encodes the
newest available frame, at most `max_fps` times per second. A viewer that cannot
keep up is disconnected (see §4).

### Type `E` — event

JSON object, one per line of the feed:

```json
{"ts_ms":1763158000123,"kind":"action","cmd":"tap","x":540,"y":1200,"status":"ok","frame_seq":7}
```

| field | meaning |
|---|---|
| `ts_ms` | host wall clock (ms since the Unix epoch) |
| `kind` | `"action"` \| `"activity"` \| `"lifecycle"` \| `"settle"` |
| `source` | `"agent"` (agent tool / CLI / MCP) or `"panel"` (human input via `raydo view` `/api/input`), when emitted by an input or action event |
| `cmd` | for `action`/`lifecycle`: `tap` \| `touch` \| `scroll` \| `key` \| `text` \| `swipe` \| `rotate` \| `tree` \| `screenshot` \| `reset` \| `close` \| `launch` \| `session` |
| `x`,`y`,`x2`,`y2` | input coordinates (display space) when the command had them |
| `key` | key code for `key`: **masked** (`"[masked]"`) exactly when `text` is (a key code is a keystroke, and `KEYCODE_A`…`KEYCODE_Z` spell a secret) |
| `text` | typed text: **masked** (`"[masked]"`) by default; shown (truncated to 64 characters + `…`) only when the reply of that very command carries a fresh tree that proves a **focused, non-password** field. A tree with no focused node, a password field, no tree at all, or a tree from an earlier command all mask |
| `status` | `"ok"` or the launcher's structured code (`ELEMENT_OFFSCREEN`, `NO_FRESH_FRAME`, `VERIFY_WATCH_ONLY`, …) |
| `activity` | focused activity (`<package>/<Class>`) on `activity`/`lifecycle` events |
| `frame_seq` | the launcher's logical frame id of the reply this event describes, when it has one |
| `settle` | present only when the reply's observation was **not settled** (a timeout or an animating screen): the launcher's settle object, verbatim |

Event kinds:

* `action` — every command the launcher executed (`tap`, `touch`, `scroll`,
  `key`, `text`, `tree`, `screenshot`, `swipe`, `rotate`), with its `source`
  (`"agent"` or `"panel"`) and result `status`. Continuous `touch` `move`
  events are intentionally omitted from the feed (only `down`/`up`/`cancel`
  edges are recorded). Emitted for failures (except `panel_touch` error replies
  that omit an `action` field, such as `INPUT_UNAVAILABLE`) and for valid
  verify-run `VERIFY_WATCH_ONLY` refusals that reach the watch-only check on
  `touch down`, `scroll`, `key down`/`press`, `text`, or `rotate` (not
  `touch move`/`up`, `key up`, malformed JSON, or queue-admission rejections).
* `activity` — the focused activity changed (once per distinct value).
* `lifecycle` — `launch` (the ready line, `status: "ok"` or the failure code),
  `reset`, `close`, `session` (the session ended by itself: guest exit, timeout,
  host memory limit).
* `settle` — the reply carried an unsettled observation. Attached to the
  `action`/`lifecycle` event it belongs to (not a separate message), so a viewer
  can grey out a frame it must not treat as settled.

Events go through a bounded queue (64); when a viewer is slower than the feed,
the **oldest** events are dropped and the count is reported in the producer's
stats, never a block.

## 3. Producer cost model (hard rules)

1. **No subscriber** → the tap thread does not exist. `LiveView` starts it with
   the first subscriber and stops it with the last, so an unviewed session runs
   exactly the threads it ran before the viewer existed (no extra condvar waiter,
   no timer, no atomic load on the command path). Events are discarded before the
   queue, and the writer thread blocks on a condvar until someone attaches.
   The one cheap check that remains is inside the tap step itself: one atomic
   load of `subscriber_count` and a return (test seam: `source_calls == 0`,
   `encodes == 0`).
2. **With a subscriber** → on a frame whose `seq` advanced, the launcher
   composites once (`capture_composite`, the same pixels a screenshot would use),
   box-filters it to `scale` (area average; 2×2 per output pixel at 0.5) and
   stores it in a single "latest" slot under a short lock. The compositor is
   never asked to `present`/`present_forced`; `frame_seq`, `generation`, damage
   and the settle state are untouched.
   The capture is itself rate-limited to `max_fps`: a frame captured more often
   than the stream can send it would only be dropped by the encoder, and a
   capture is the expensive step (a full 1080×2400 composite).
3. One encoder thread per session: latest wins, `max_fps` rate limit, one encode
   shared by every subscriber, non-blocking sends. A subscriber whose socket
   would block (or that closed) is dropped; the encoder never waits for it.
4. At most 4 subscribers; a fifth connection drops the oldest, so a viewer that
   reconnects is never locked out.
5. Text and key codes in the feed are masked unless a fresh tree proves a
   non-password focus, and truncated; watch-only subscribers default to `0.5`
   scale while interactive `raydo view` sessions upgrade to `1.0` scale only
   while `/api/input` is open.
6. At most `MAX_SUBSCRIBE_THREADS` (8) connections are in the subscribe phase at
   once (a connection beyond the cap is closed at accept, with no thread), and
   the whole subscribe line must arrive within one 5 s deadline: a peer that
   trickles bytes cannot hold a slot.
7. A message larger than the socket buffer (a large frame) is queued per
   subscriber with a write offset and delivered across several non-blocking
   writes; a viewer is dropped only on a write error or when more than 8 MiB is
   queued for it, so a slow-but-alive reader is not disconnected by a big frame.

**Password echo caveat.** Masking covers the *event feed* and the *frames of a
`FLAG_SECURE` window*. A password field that does not set `FLAG_SECURE` is drawn
by the framework as bullets (and, like Android, the *last typed character* may
be echoed in clear for about a second while typing). That glyph is in the
pixels, and the stream is those pixels; only `FLAG_SECURE` removes it. Apps that
handle credentials should set `FLAG_SECURE` on those screens (it also hides them
from the stream), and `raydo view` is for the owner's own sessions on a loopback
port with a token, not for sessions that carry real credentials.

## 4. Consumer rules

* Connect, send the subscribe line, then read messages in a loop. A closed
  socket, a short read or a message that breaks framing means **reconnect** (the
  session may still be live; the hub re-reads the registry).
* Treat the stream as a lossy preview: it is not evidence, it is not a capture,
  and `frame_seq` here is the C1 store counter, not the agent-facing logical
  `frame_seq` of `raydo_observe`.
* Decode `F` payloads with the image decoder matching `format`; `w`/`h` are the
  encoded size.
* Do not send anything after the subscribe line.

## 5. Registry (`raydo serve` side)

The daemon writes one file per ready session:

```
$XDG_RUNTIME_DIR/raydo/live/<session_id>-<daemon_pid>.json      (0700 dir, 0600 file)
```

written atomically (tmp file + `rename`), updated when the focused activity
changes, and removed on destroy/close/daemon exit. Document:

```json
{
  "v": 1,
  "session_id": "mcp-1234",
  "daemon_pid": 5678,
  "launcher_pid": 5701,
  "started_ms": 1763158000123,
  "client": {"name": "t3-code", "version": "1.2.3"},
  "project_dir": "/home/user/Projects/refapp",
  "apk": "/home/user/Projects/refapp/android/app/build/outputs/apk/debug/app-debug.apk",
  "package": "com.refapp",
  "app_label": "RefApp",
  "device_name": "RefApp Checkout",
  "watch_only": false,
  "serve_socket": "/run/user/1000/raydo/mcp-5678/session.sock",
  "activity": "com.refapp/.MainActivity",
  "display": {"w": 1080, "h": 2400},
  "stream_socket": "/run/user/1000/raydo-view-5701-0/view.sock",
  "has_home": true
}
```

* `client`/`project_dir` come from the environment the MCP server passes to its
  private daemon: `RAYDO_VIEW_CLIENT` (the MCP `initialize` `clientInfo`, as
  `{"name":…,"version":…}`) and `RAYDO_VIEW_PROJECT` (the MCP server's working
  directory). A CLI-started daemon publishes `"client": {"name": "raydo-cli",
  "version": ""}` and its own working directory.
* `device_name` comes from `raydo_launch {device_name}` or
  `raydo launch --device-name`, sanitized (control chars/newlines/`=` stripped,
  max 64 chars). When absent, the page falls back to `<app_label or package> · <session_id>`.
* `watch_only` is `true` for `raydo verify` runs (`serve_socket: null`); normal
  sessions publish `watch_only: false` and `serve_socket` so the hub can route
  panel input.
* `RAYDO_VIEW_REGISTRY_DIR` overrides the directory (tests and tools only).
* **Stale entries**: a reader must treat an entry whose `daemon_pid` is not
  alive (`kill(pid, 0)` → `ESRCH`) as stale and delete it — a SIGKILLed daemon
  cannot remove its own files. Pid reuse is possible, so the real liveness test
  is connecting to `stream_socket`; a hub should do both. `raydo-cli` exposes the
  helper (`live_registry::is_stale` / `sweep`) and the hub sweeps on each poll.
* `stream_socket` is `null` when the launcher could not bind one; such an entry
  is metadata only.
* `has_home` is an optional boolean (`true`, `false`, or `null` when unknown)
  reporting whether the session has an installed `CATEGORY_HOME` activity.
  `raydo view` propagates it into `/api/sessions` and SSE `state` (`entry.has_home`
  alongside `hello.has_home`) so the page disables the `Home` toolbar button
  when `has_home === false`.

## 6. Reference consumer

`tools/view/stream_probe.py` (stdlib only) subscribes, saves frames and events to
a directory and prints a JSON summary:

```bash
tools/view/stream_probe.py --socket "$SOCK" --out .cache/view1-probe/run1 \
    --frames 4 --seconds 20 --save-frames
```

`--idle-exit S` makes it end by itself S seconds after the last message, which is
how a probe watches a live session without a kill.

## 7. Measurements and the default format

Measured 2026-11-14 on this host (60 GiB, release build) from the producer's own
encoder clock during a real streamed session at scale 0.5 (1080×2400 → 540×1200,
`RAYDO_VIEW_STATS_FILE`, one encode per frame, JPEG quality 75):

| screen | format | mean bytes/frame | mean encode ms | frames | note |
|---|---|---|---|---|---|
| `counter.apk` (flat UI + text) | **png** | 20,042 | **1.23** | 29 | lossless, text exactly the framework's pixels |
| `counter.apk` | jpeg q75 | 22,657 | 11.57 | 26 | ringing around text, still readable |
| RefApp (RN, images/gradients) | **png** | 53,727 | **1.12** | 52 | 15 KB/frame larger than jpeg |
| RefApp | jpeg q75 | 38,337 | 9.44 | 46 | smaller on bytes, ~8× the CPU |

**Default: PNG.** It is 8-9× cheaper in CPU, which is the scarce resource — the
encoder thread shares the host with the real ART guest, so its cost must stay
away from the tracked M4–M8 metrics — and it is lossless, so half-resolution UI
text is readable by construction. JPEG stays selectable (per subscriber, or
`RAYDO_VIEW_FORMAT=jpeg`) and wins on bytes for image-heavy screens. Both are far
below the 15 fps budget (66 ms): a frame costs ≤ 12 ms of a separate thread.
At full `1.0` scale (1080×2400) for interactive `raydo view` (HUMANVIEW1), fast
adaptive PNG stays ~10× faster to encode than scalar JPEG (**2.08 ms** mean
encode, ~56 KB/frame on `counter.apk`) and delivers **p50 = 66.70 ms, p95 = 68.90 ms**
input-to-changed-frame latency at 30 fps.

Readability at 0.5 is checked by eye on the saved frames (`counter`: "Counter",
"1", "Increment", "Reset" all legible in both formats).

Viewer-on cost, measured the same way (3 interleaved bench reps each, a
`stream_probe` subscribed to every session the run published — 13-18 sessions,
301-313 frames received per rep):

| metric | viewer off | viewer on | delta |
|---|---|---|---|
| `cpu_active_tap_strict_pct` | 46.5 % | 58.1 % | **+11.7 pp of one core** |
| M4 warm launch (fast) | 163.5 ms | 169.8 ms | +3.9 % |
| M4 warm launch (strict) | 306.3 ms | 306.2 ms | −0.0 % |
| M5 screenshot | 24.20 ms | 24.20 ms | +0.0 % |
| M6 reset (fast / strict) | 198.2 / 339.5 ms | 199.1 / 347.3 ms | +0.4 % / +2.3 % |
| M7 tree (fast / strict) | 0.59 / 41.33 ms | 0.53 / 41.25 ms | −10 % (−0.06 ms) / −0.2 % |
| M8 tap counter (fast / strict) | 48.1 / 955.0 ms | 47.6 / 954.3 ms | −1.0 % / −0.1 % |
| M8 tap form (fast / strict) | 44.2 / 948.1 ms | 44.6 / 948.6 ms | +0.8 % / +0.1 % |

So a watching viewer costs ~12 % of one core on this host (capture ≈ 4-6 ms +
downscale ≈ 2 ms + encode ≈ 1.2 ms per frame at up to 15 fps) and leaves every
tracked latency metric inside noise. **Viewer-off is at parity** (see
`results/handoff/VIEW1a.md` for the interleaved A/B table).

A subscriber only receives events that happen **while it is connected**; the
current activity is in the registry entry and the `H` hello names the display
and the active format/scale. See `results/handoff/VIEW1a.md` for the viewer-on
benchmark table and the viewer-off A/B.

## 8. The browser hub (`raydo view`, VIEW1b + HUMANVIEW1)

`raydo view` is the consumer the owner uses: one process that serves a single
self-contained page, proxies the sessions' streams to it, and routes interactive
human input back to non-verify sessions (ADR-0033 amending ADR-0027 §5). It is
the **only** stream subscriber a session has while someone watches, and it holds
no session open on its own.

```bash
raydo view                 # prints one line, then serves until it is stopped
raydo view --json          # same, as one JSON record {url, bind, port, token}
raydo view --once --json   # list the live sessions and exit (tests, agents)
```

```
raydo view: http://127.0.0.1:54321/?t=<token>
```

* **127.0.0.1 only.** `--bind` accepts exactly `127.0.0.1`; any other address is
  refused before a socket exists (ADR-0027 §1). `--port 0` (the default) picks a
  free port and prints it.
* **Host check, connection cap, head deadline (VIEW1c).** A request whose
  `Host` header is not exactly `127.0.0.1:<port>` (this hub's own port) gets
  `403` before any route, which stops DNS-rebinding pages. At most 64
  connections are served at once (a connection beyond that is closed at accept)
  and the request head must arrive within one 5 s deadline. The hub verifies
  the upstream socket's server uid with `SO_PEERCRED` before it reads a frame
  from it, restarts the upstream if a browser attaches while the last one is
  detaching, and only reads a registry directory that this uid owns and that is
  not group/world-writable; the registry directory is created 0700 and an
  existing one that is another uid's, not a directory or a symlink is refused.
* **Token on every request.** A fresh 32-byte token (256 bits, hex) is read from
  `/dev/urandom` at startup and compared in constant time; `/?t=` missing or
  wrong is `HTTP 403` on the page, the JSON API, the MJPEG/SSE streams, and the
  `/api/input` WebSocket. Only `GET` is answered (`405` otherwise), except
  `POST /api/open_url/<session_id>` (URL opening),
  `POST /api/picker/<session_id>` (picker replies and file uploads), and
  `GET`/`POST`/`DELETE /api/annotations/<session_id>[/<id>]` (the visual
  annotator), all of which enforce the same `127.0.0.1:<port>` `Host` header
  check and constant-time `t=` token check before acting. `open_url` and
  `picker` are `POST`-only, `POST /api/annotations/<session_id>` and
  `DELETE /api/annotations/<session_id>/<id>` are also accepted on the
  annotator route (`GET`/`POST`/`DELETE`), and every other route is
  `GET`-only. The token is printed once and never logged again.
* **Browsing.** The page polls `/api/sessions` every 2 s: one card per live
  session from the registry, with a picture of the app in its real shape, the
  name (`device_name` when a person set one, else `app_label` or `package`),
  state, age, package, project dir, client and session id. Stale entries are
  swept and hidden. Clicking a card opens it. The page also follows `#s=<session>`
  in its address: a `hashchange` opens or switches to the named session (polling
  for up to 5 s when the session is not listed yet), and an empty or removed
  hash closes the open session.
* **Card pictures (`GET /api/thumb/<session_id>`).** The answer is one PNG/JPEG
  frame, or `204` when the session has not produced one. A session somebody
  watches answers with its live frame. Otherwise the hub returns the last frame
  it kept, and at most once per 10 s per session it first opens the `0.5` PNG
  subscription until one frame arrives, then closes it. That costs the Session
  Controller one composite and one encode (17-22 ms per request for 1080×2400
  on the development Host); the guest does nothing. The page asks only for cards
  on screen while the list is open and visible, so an idle hub with no page open
  opens no stream. The hub keeps at most one encoded frame per live session.
* **Watching one session.** The page opens two streams for the clicked session:
  `/api/frames/<session_id>` (one `multipart/x-mixed-replace` MJPEG response of
  the producer's PNG/JPEG frames, with `X-Frame-Seq`/`X-Frame-Generation`/`X-Frame-Size` and only the
  newest frame, so a slow browser skips frames) and `/api/events/<session_id>`
  (SSE: one `state` event — registry entry + `hello` (both carrying optional `has_home`) + `connected` — then one `ev` per `E`
  message, a `lag` event when the bounded ring dropped history, and a
  keep-alive). Overlays are drawn client-side from those events: a tap ripple at
  the event's `x/y` (display space, scaled to the frame), the current activity,
  and a timeline of recent actions (who: `agent` is shown as Agent and `panel` as
  Person; what; result; time). Equal rows in sequence become one row with a
  count. Successful UI tree reads are not listed: the page itself causes most of
  them, and the feed labels all of them `agent`. The page is ~180 KB of self-contained inline HTML/CSS/JS: no CDN, no
  external request, nothing served from disk, and no path parameter is used as a
  filesystem path (a session id is only matched against the registry).
* **WebView page changes without a guest frame post.** The WebView page shim
  watches DOM mutations, load and resize (16 ms throttle) and reports a `damage`
  WebAPI event. The broker sends `render.invalidated`, so the provider pulls a
  new frame and the live stream (and screenshots) show CSS or JS changes from a
  dev-server WebSocket without a page reload.
* **Look.** The page follows `prefers-color-scheme`; a button switches between
  system, light and dark, and the browser remembers the choice for that origin.
  `Back`, `Home` and `Recents` sit under the device, the other controls beside
  it, and the `?` button lists the gestures. The Activity/Annotations side panel
  starts hidden so the device fills the viewport (including narrow 500 px panes);
  a toolbar button toggles it and saves the choice in `localStorage` (`raydo-view-panel`).
* **Mirror DOM for host element pickers (T3 Code, Paseo, react-grab).** The page
  overlays one transparent `div.<ShortClass>.raydo-mirror-node` per visible Android
  view inside `#mirror-dom`, ordered in `z-index` so the smallest/deepest view at
  any point is on top (matching `findDeepestNodeAt`). Each element carries
  `data-testid` (React Native `testID` when present, else the full Android
  resource id), `role` (derived from the Android class), `aria-label` (class,
  text or content description, id, testID, bounds, and activity), and
  `data-android-class` / `data-resource-id` / `data-bounds` / `data-activity`.
  Annotate reports the same `testID`; a picked child without its own `testID`
  inherits the nearest ancestor's `testID`. The guest reads `testID` from the
  `react_test_id` view tag (resolved by name from the app's resources), or from
  a view id resource name that is not an Android `pkg:id/name` id. Long `TextView`s with two or more paragraphs also get one
  `role="paragraph"` box per paragraph and one `role="link"` box per line of
  each `ClickableSpan`/`URLSpan`, with `data-kind`, `data-url`, and the URL in
  `aria-label`. Boxes come from the real `android.text.Layout` (lines, scroll,
  padding, gravity, RTL), clipped to the visible part, capped at 64 paragraphs
  and 64 links per view. Link boxes sit above paragraph boxes above the
  `TextView`; the `TextView` stays selectable where no child covers it. The
  extra tree work (paragraph/link boxes and React Native `testID`) runs only
  for `/api/tree` (`text_boxes: true`), never for normal observe/MCP tree reads.
  Compose text semantics have no `android.text.Layout`, and Raydo has no
  Compose-specific reading code (only generic `AccessibilityNodeProvider`
  traversal), so Compose texts get no child boxes. Password field text (`password: true`) and its
  `text_boxes` are never exposed in the DOM or `/api/tree` responses. Refreshes reconcile elements in place by stable
  key (window + class + resource id, or tree path) so picked elements stay
  connected across animations and foreign hover classes (such as Paseo's
  `__paseo-hover`) survive updates; activity or orientation changes clear stale
  boxes immediately. Leftover `pointerup` events and host-picker keystrokes
  (`defaultPrevented`, T3 Code's overlay, Paseo select mode, or focus outside the
  page's own elements) never reach the guest app. A live picture that only changes
  its scale keeps the boxes. The page leaves out views that a person cannot see:
  views behind a dialog or behind later content, and wrappers without content.
* **Interactive input (`/api/input/<session_id>?t=<token>&g=<guest_gen>`, ADR-0033).**
  - Opened **lazily** on the first human pointer, wheel, keyboard, or toolbar
    (`Back`, `Home`, `Recents`, `Rotate`) interaction over an RFC 6455
    (`Sec-WebSocket-Version: 13`) WebSocket with the same `Host`, constant-time
    token, guest-generation (`g`, rejecting stale generations with `409`), and
    64-connection cap checks.
  - Messages are JSON in display coordinates:
    - `{"t":"touch","phase":"down|move|up|cancel","id":0,"x":540,"y":1200}`
    - `{"t":"scroll","x":540,"y":1200,"dx":0,"dy":450}`
    - `{"t":"key","code":"KEYCODE_BACK","phase":"down|up|press"}`
    - `{"t":"text","s":"hello"}`
    - `{"t":"rotate","rotation":0|1|2|3}`
  - **Ordering & safety.** One ordered worker per session routes each message
    over the session's `serve_socket` via the existing `InputDispatch` path
    (`panel_touch`, `panel_key`, `panel_text`, `panel_rotate`), tagging every
    emitted event `source: "panel"` in `/api/events`. On a mid-gesture
    disconnect, the worker attempts cleanup for the departing client's active
    pointers—sending indexed `ACTION_POINTER_UP` frames when other clients
    still hold active pointers rather than canceling the whole gesture, or
    `ACTION_CANCEL` when no other client has active pointers. Ambiguous
    touch-down failures (including post-write I/O errors and `TIMEOUT`
    replies) trigger a compensating cancel without replaying the down; failed
    initial or blocked `up`/`cancel`/disconnect releases are retained and only
    removed once confirmed (or once the guest is replaced/exits), and any
    pending recovery or release is retried with bounded backoff both while
    browsers remain connected and after the last client disconnects (stopping
    on confirmation, guest replacement/exit, or retry exhaustion, leaving
    recovery pending for the next gesture if the daemon stayed unreachable—so
    a disconnect does not by itself prove the guest released the pointer).
    `ArtSession` stamps monotonic `req_id`s echoed by `raydo-art` so late
    replies from timed-out commands are discarded rather than mistaken for
    cancel confirmations, rejects out-of-order `panel_touch` frames whose
    `event_time` precedes an already-processed `panel_touch`, and `raydo-art`
    preserves the pinned target window across transient `touch_frame` errors
    so compensating releases still hit the original window.
  - **Dynamic stream upgrade.** Watch-only stays `0.5` PNG @ `15` fps. While an
    input WebSocket is open, the hub upgrades the upstream subscription to `1.0`
    PNG @ `30` fps and reverts back to `0.5` PNG @ `15` fps when the last input
    socket closes.
* **Guest identity.** A replacement launch and `raydo_reset` give the session id
  a new registry `launch_token`, so the hub bumps `guest_gen`: a page watching
  the old guest shows `session ended` and the page opens the new one by itself at the next session poll, within about 2 s,
  and a control or picker request bound to the old guest is refused with
  `SESSION_REPLACED`.
* **Picker uploads.** `/api/picker` stages the uploaded file under the session's
  `artifacts_dir` (`<artifacts_dir>/picker/`), or under the registry's
  `picker-uploads/<sanitized-session-id>/` fallback directory when
  `artifacts_dir` is absent. It removes the staged file when `pick_file` was
  certainly refused (including when the initial daemon socket write fails before
  any request bytes are sent). After a lost or timed-out reply the file stays,
  because the app may already hold its `content://com.raydo.picker/...` URI.
* **Picker routing.** `intents.pick_file` and `intents.result` answer the guest
  process and activity that made the captured request. The captured start's reply
  carries the capture sequence number to the guest, which records the requester
  under it; the request code never selects the recipient, and an answer never
  goes to a guessed activity (a capture made without `startActivityForResult`
  goes to the current activity). The guest records the request's `resultWho`
  with the requester, so a platform `android.app.Fragment` receives its own
  result. If the requester is still not recorded when the
  guest's 5 s wait on an in-flight start ends, the guest retries the answer.
  Both ops refuse, changing no answer, with `PICKER_REQUESTER_GONE`
  when that process is no longer running, and with `PICKER_ALREADY_ANSWERED`
  once the guest watcher has acknowledged scheduling an answer via the
  framework. The acknowledgement names the answer attempt, so one for an earlier
  answer never confirms a replacement. `pick_file` answers only picker captures.
* **One result per capture.** The guest watcher remembers the last 256 captures
  whose answer it scheduled via `ActivityResultItem` in the framework and never
  schedules a second `ActivityResultItem` for one. A replacement for such a
  capture, possible when the first acknowledgement missed the Session
  Controller's 2 s wait, is acknowledged as `already-delivered`: both ops reply
  `PICKER_ALREADY_ANSWERED`, the capture records the answer whose scheduling
  the watcher acknowledged rather than the replacement, and files registered
  for refused attempts are unregistered. The capture stays answered even when
  the scheduled answer's payload is no longer among the 256 kept replaced
  answers. Known limit: a replacement is registered before the guest answers,
  so with all 64 picker entries in use it evicts the oldest one even if it is
  then refused.
* **Picker confirmation.** `/api/picker` answers 200 only when the daemon
  reports `delivered: true`, which confirms the guest watcher scheduled
  `ActivityResultItem` via the framework — not that the activity or fragment
  callback has already finished processing it. When the daemon sends a
  successful RPC reply without `delivered: true`, the endpoint answers 504
  `DELIVERY_UNCONFIRMED`, keeps the staged upload, and resends nothing. When the
  daemon closes the socket after reading the picker request (or fails after
  request bytes were sent), the endpoint returns 503 `UNAVAILABLE` and retains
  the staged file; a post-send `TIMEOUT` returns 500 `TIMEOUT` and a malformed
  daemon reply returns 500 `BAD_REPLY`, likewise retaining the staged file. None
  of those ambiguous error outcomes proves the request did not run.
* **Verify runs stay watch-only.** For sessions owned by `raydo verify`
  (`watch_only: true`), the page shows a `watch-only: verify run` banner with
  disabled toolbar buttons, and `/api/input` refuses every valid message that
  reaches the watch-only check with `{"ok":false,"code":"VERIFY_WATCH_ONLY"}`
  (malformed JSON and messages rejected earlier at queue admission return their
  own error codes and emit no watch-only marker). Refusals for `touch down`,
  `scroll`, `key down`/`press`, `text`, and `rotate` (not `touch move`/`up` or
  `key up`) are recorded in the event feed; the verify verdict and settle rules
  are unaffected. To support read-only element picking during verify runs, the
  verifier writes its latest parsed UI tree (with password text redacted) to an
  atomic `0600` `.tree` snapshot alongside its registry entry and publishes
  `has_tree: true` (`can_annotate: false`); `/api/tree/<session_id>` serves that
  read-only snapshot without opening a control socket or injecting guest input.
* **One upstream per session, only while watched.** The first browser
  connection to a session makes the hub connect to its `stream_socket` and send
  the one subscribe line; later connections join the same subscription (one
  encode per frame, per §3.3). When the **last** connection for that session
  ends the hub closes the socket and joins the thread before returning, so the
  producer's subscriber count goes back to zero and an unviewed session costs
  what it cost before. A browser that stalls a write for more than 2 s is
  dropped; it never blocks the producer or another browser. A closed tab is
  noticed by an EOF poll on the idle stream, not by waiting for the next frame.
* **Registry only.** `--registry-dir` overrides the directory
  (`$XDG_RUNTIME_DIR/raydo/live` by default); `RAYDO_VIEW_REGISTRY_DIR` has the
  same effect. The hub reads exactly that directory, sweeps entries whose
  `daemon_pid` is dead, lists a `stream_socket: null` entry as metadata only
  (not clickable), and reconnects by itself when a producer restarts.
* **T3 Code.** Paste the printed URL into T3 Code's preview pane. No patch and
  no plugin (ADR-0027 §3).
* **Cost.** `raydo view` is a separate process that only runs when it is started;
  it changes nothing on the producer's command path, so the tracked M4–M8
  metrics, memory, and idle CPU match `v0.4.1` within noise both with `raydo view`
  closed and open-but-idle (see `results/handoff/HUMANVIEW1/REPORT.md`).

The dev-only `RAYDO_VIEW_STATS_FILE` seam (§3, measurement only) now also writes
once when the last subscriber leaves, so a consumer test can show the producer's
subscriber count back at zero.

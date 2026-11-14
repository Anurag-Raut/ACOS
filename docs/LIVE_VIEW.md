# Live view — protocol v1 (producer side)

Status: **implemented** (track VIEW1a; owner decision ADR-0027). The consumer
(`acos view`, the local browser hub) is track VIEW1b and is built against exactly
this document. Nothing here changes an agent-facing reply, the settle rules or a
tracked benchmark metric.

A live ART session can stream its screen and an action/event feed to local
viewers. The stream exists only while a viewer is connected: with no subscriber
the session's frame path does **one atomic load** and nothing else.

* Producer: `acos-art` (the launcher owns the C1 compositor state).
* Socket: one Unix `SOCK_STREAM` per session, bound in the session's short
  runtime directory (`/run/user/<uid>/acos-art-<pid>-<seq>/view.sock`, the same
  directory as the session's peer socket, `sun_path` ≤ 107 bytes, mode 0600).
* Path published in the launcher's ready line as **`stream_socket`** (a string,
  or `null` when the socket could not be bound — a session without a stream is
  still a normal session).
* Registry: `acos serve` publishes one small JSON file per ready session, see
  §5. A CLI-started session (no `acos serve`) has a stream socket but no
  registry entry; the ready line and the `acos serve` session list still name it.

## 1. Client → server

One JSON line, sent immediately after connecting, then nothing else. The stream
is **view-only**: the producer ignores any later input (ADR-0027 §5).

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
asked). This keeps one encode per frame no matter how many viewers watch. A
session can also pin these from the environment (`ACOS_VIEW_FORMAT`,
`ACOS_VIEW_SCALE`, `ACOS_VIEW_MAX_FPS`, `ACOS_VIEW_JPEG_QUALITY`), in which case
the first subscriber's request is only honoured where the environment is silent.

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
{"v":1,"session":12345,"display":{"w":1080,"h":2400},"format":"png","scale":0.5}
```

| field | meaning |
|---|---|
| `v` | protocol version (1) |
| `session` | the launcher (`acos-art`) pid |
| `display.w`,`display.h` | the **session display** size in pixels (frames are `scale` times this) |
| `format` | the active image format |
| `scale` | the active downscale factor |

### Type `F` — frame

Payload = a JSON header **line terminated by `\n`**, immediately followed by the
encoded image bytes (no length prefix of their own: the rest of the payload).

```json
{"seq":42,"generation":41,"w":540,"h":1200,"format":"png","ts_ms":1763158000123}
```

| field | meaning |
|---|---|
| `seq` | the C1 store counter (monotonic; advances for **every** buffer the guest posts) |
| `generation` | the C1 layer generation of the captured buffer |
| `w`,`h` | the encoded image size (`display * scale`, rounded) |
| `format` | `"jpeg"` or `"png"` |
| `ts_ms` | host wall clock at capture (ms since the Unix epoch) |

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
| `cmd` | for `action`/`lifecycle`: `tap` \| `key` \| `text` \| `swipe` \| `tree` \| `screenshot` \| `reset` \| `close` \| `launch` \| `session` |
| `x`,`y`,`x2`,`y2` | input coordinates (display space) when the command had them |
| `key` | key code for `key` |
| `text` | typed text: **masked** (`"[masked]"`) when the focused field is a password field, otherwise always truncated to 64 characters (+ `…`) |
| `status` | `"ok"` or the launcher's structured code (`ELEMENT_OFFSCREEN`, `NO_FRESH_FRAME`, …) |
| `activity` | focused activity (`<package>/<Class>`) on `activity`/`lifecycle` events |
| `frame_seq` | the launcher's logical frame id of the reply this event describes, when it has one |
| `settle` | present only when the reply's observation was **not settled** (a timeout or an animating screen): the launcher's settle object, verbatim |

Event kinds:

* `action` — every command the launcher executed (`tap`, `key`, `text`, `tree`,
  `screenshot`, `swipe`), with its result `status`. Emitted for failures too.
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
5. Text in the feed is masked for password fields and truncated; the producer
   never sends full-resolution pixels.

## 4. Consumer rules

* Connect, send the subscribe line, then read messages in a loop. A closed
  socket, a short read or a message that breaks framing means **reconnect** (the
  session may still be live; the hub re-reads the registry).
* Treat the stream as a lossy preview: it is not evidence, it is not a capture,
  and `frame_seq` here is the C1 store counter, not the agent-facing logical
  `frame_seq` of `acos_observe`.
* Decode `F` payloads with the image decoder matching `format`; `w`/`h` are the
  encoded size.
* Do not send anything after the subscribe line.

## 5. Registry (`acos serve` side)

The daemon writes one file per ready session:

```
$XDG_RUNTIME_DIR/acos/live/<session_id>-<daemon_pid>.json      (0700 dir, 0600 file)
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
  "activity": "com.refapp/.MainActivity",
  "display": {"w": 1080, "h": 2400},
  "stream_socket": "/run/user/1000/acos-art-5701-0/view.sock"
}
```

* `client`/`project_dir` come from the environment the MCP server passes to its
  private daemon: `ACOS_VIEW_CLIENT` (the MCP `initialize` `clientInfo`, as
  `{"name":…,"version":…}`) and `ACOS_VIEW_PROJECT` (the MCP server's working
  directory). A CLI-started daemon publishes `"client": {"name": "acos-cli",
  "version": ""}` and its own working directory.
* `ACOS_VIEW_REGISTRY_DIR` overrides the directory (tests and tools only).
* **Stale entries**: a reader must treat an entry whose `daemon_pid` is not
  alive (`kill(pid, 0)` → `ESRCH`) as stale and delete it — a SIGKILLed daemon
  cannot remove its own files. Pid reuse is possible, so the real liveness test
  is connecting to `stream_socket`; a hub should do both. `acos-cli` exposes the
  helper (`live_registry::is_stale` / `sweep`) and the hub sweeps on each poll.
* `stream_socket` is `null` when the launcher could not bind one; such an entry
  is metadata only.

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
`ACOS_VIEW_STATS_FILE`, one encode per frame, JPEG quality 75):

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
`ACOS_VIEW_FORMAT=jpeg`) and wins on bytes for image-heavy screens. Both are far
below the 15 fps budget (66 ms): a frame costs ≤ 12 ms of a separate thread.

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

# Raydo MCP server

`raydo-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) (MCP)
stdio server that exposes the Raydo agent API to AI coding agents. It turns every
Raydo command into an MCP tool, so an agent can call `raydo_inspect`,
`raydo_verify`, `raydo_run`, `raydo_observe`, ... directly instead of shelling out
to the `raydo` CLI.

The server is deliberately thin: it does not re-implement the runtime. It
adapts the typed contract in [`crates/raydo-protocol`](../crates/raydo-protocol)
and dispatches to the `raydo` binary.

`tools/list` advertises **only what this build can run**. The protocol still
reserves every command name (the descriptors in `raydo_protocol::mcp_tools()` are
unchanged, and the table below lists them all), but a command with no
implementation on any route — `raydo_capture`, `raydo_assert`, `raydo_events`,
`raydo_profile`, `raydo_capability_report` — is hidden: calling one still returns
the same structured `unsupported` envelope with
`error.details.available = false`, it is simply not advertised to an agent that
would otherwise try it. (`raydo_run`, `raydo_observe`, `raydo_action`, `raydo_reset`
and `raydo_destroy` **are** advertised: the in-process session backend implements
them even though the `raydo` CLI has no such subcommand.)

| | |
|---|---|
| Binary | `target/release/raydo-mcp` (`cargo build --release -p raydo-mcp`) |
| Transport | MCP stdio: newline-delimited JSON-RPC 2.0 on stdin/stdout |
| Protocol revision | `2025-03-26` by default; also accepts `2025-06-18` |
| stdout | protocol frames only |
| stderr | logs (`RAYDO_MCP_QUIET=1` silences them) |
| Source | `crates/raydo-mcp/` |
| Tests | `crates/raydo-mcp/tests/`, `cargo test -p raydo-mcp` |

---

## 1. Register the server

The server needs to know where the `raydo` binary and the workspace are. Pass
them as environment variables in the client config.

### One command

```bash
tools/release/register-mcp.sh                     # install at ~/.local, user scope
tools/release/register-mcp.sh --prefix <prefix>   # an install elsewhere
tools/release/register-mcp.sh --dry-run           # prints the exact claude command + JSON
```

The script registers the server with Claude Code (`claude mcp add --scope user
-e RAYDO_BIN=… -e RAYDO_ALLOWED_ROOTS=… -- <raydo-mcp>`), resolves both binaries to
absolute paths, prints the equivalent `mcpServers` JSON for every other client,
and registers nothing when `--dry-run` is given. It is idempotent: an existing
`raydo` entry at that scope is removed before the new one is added, so a re-run
repairs stale paths instead of duplicating them.

**Installed Raydo wins.** When `<prefix>/bin/raydo` and `<prefix>/bin/raydo-mcp`
exist (default prefix: `$RAYDO_PREFIX`, else `~/.local`; `--prefix` to point
elsewhere) the script registers those **wrappers**, not a checkout build. The
wrappers export `RAYDO_HOME` pinned to the versioned install root, so the server
and every `raydo` it spawns read the installed tree from any directory and never
touch a checkout. Only when no install is present does it fall back to
`<checkout>/target/release/{raydo,raydo-mcp}` (then `PATH`). `tools/release/
install.sh --register-mcp` calls it for you after installing.

It defaults `RAYDO_ALLOWED_ROOTS` to `$HOME` — see below for why.

### Claude Code, by hand

```bash
claude mcp add --scope user raydo \
  --env RAYDO_BIN="$PWD/target/release/raydo" \
  --env RAYDO_ALLOWED_ROOTS="$HOME" \
  -- "$PWD/target/release/raydo-mcp"
```

Use `claude mcp list` to confirm it is connected and `claude mcp remove raydo` to
remove it.

### `RAYDO_ALLOWED_ROOTS`: what value an agent in another repo needs

Every path argument (`apk`, `scenario`, `artifacts`, `path`, …) must live under
one of the roots in `RAYDO_ALLOWED_ROOTS` (a `:`-separated list):

* the path is resolved **and** canonicalised, so a **symlink that escapes the
  roots is rejected**, even when the link itself is inside one;
* `..` components are rejected before resolution;
* anything else — a relative path that climbs out, an absolute path in another
  repo, a link into `/etc` — fails with **`UNSAFE_PATH`** (`error.hint` names
  the path and the roots; nothing is read and no guest starts);
* **a relative path is refused before any of that** (FB5): the server's cwd is
  not your shell's, so `apk`, `scenario` and `artifacts` must be absolute. A
  relative one returns **`INVALID_ARGUMENT`** with
  `details.resolved_path` = the absolute path the server *would* have used and
  `details.server_cwd`, plus a hint. Pass an absolute path.

`register-mcp.sh` defaults the value to **`$HOME`** so an agent working in
another repository (for example `~/Projects/refapp`) can pass that repo's APK and
its own `scenarios/*.yaml` while still being unable to reach outside the home
directory. The artifacts directory (`RAYDO_ARTIFACTS_DIR`) is always allowed in
addition. On a shared or multi-user host, list the specific repositories
instead (`RAYDO_ALLOWED_ROOTS=/srv/agent-a:/srv/agent-b`).

**If you get `UNSAFE_PATH`,** pick one:

1. move (or copy) the APK/scenario under an allowed root — the usual fix, since
   build outputs often live under the repo you are already allowed to read;
2. or add that repository to `RAYDO_ALLOWED_ROOTS` in the client's server config
   (colon-separated) and restart the server: with Claude Code,
   `claude mcp remove --scope user raydo` and re-run `register-mcp.sh
   --allowed-roots <roots>`;
3. keep produced evidence under the artifacts directory instead of the repo.

A symlinked *root* is fine: the roots themselves are canonicalised at startup, so
`RAYDO_ALLOWED_ROOTS=$HOME` accepts a path under a repository reached through a
link inside `$HOME`.

### Generic JSON config

Most MCP clients accept an `mcpServers` object (Claude Desktop, Cursor, Cline,
Continue, ...). Point `command` at the built binary:

```json
{
  "mcpServers": {
    "raydo": {
      "command": "/home/you/Projects/acos/target/release/raydo-mcp",
      "args": [],
      "env": {
        "RAYDO_BIN": "/home/you/Projects/acos/target/release/raydo",
        "RAYDO_ALLOWED_ROOTS": "/home/you/Projects/acos",
        "RAYDO_ARTIFACTS_DIR": "/home/you/Projects/acos/out"
      }
    }
  }
}
```

### Environment variables

Backend selection:

| variable | meaning |
|---|---|
| `RAYDO_BIN` | path to the `raydo` binary (default: `raydo` on `PATH`, else `target/{release,debug}/raydo` walking up from the cwd) |
| `RAYDO_ALLOWED_ROOTS` | `:`-separated path roots that path arguments may live under (default: the process cwd, plus the artifacts dir) |
| `RAYDO_ARTIFACTS_DIR` | directory that holds produced artifacts (default `<cwd>/.acos-mcp-artifacts`). `raydo_verify` writes `out/<scenario>/` inside it, bounded by retention (below) |
| `RAYDO_KEEP_ARTIFACTS` | artifact retention for runs started through this server: `all`, `referenced` (default) or `none-on-pass` (see `docs/AGENT_API.md` §10.2). A non-pass run always keeps everything |

Server limits (all optional):

| variable | default | meaning |
|---|---|---|
| `RAYDO_MCP_MAX_REQUEST_BYTES` | `4194304` | maximum size of one request frame |
| `RAYDO_MCP_MAX_CONCURRENCY` | `4` | maximum concurrent backend calls |
| `RAYDO_MCP_QUEUE_TIMEOUT_MS` | `5000` | how long a tool call waits for a slot |
| `RAYDO_MCP_CALL_TIMEOUT_MS` | `120000` | default call budget when the request declares none |
| `RAYDO_MCP_MAX_OUTPUT_BYTES` | `16777216` | maximum captured bytes per child stream |
| `RAYDO_MCP_MAX_IMAGE_BYTES` | `524288` | maximum bytes of the image inlined as MCP image content (a preview that would exceed it is downscaled further, then dropped to a link) |
| `RAYDO_MCP_PREVIEW_MAX_SIDE` | `1280` | long edge in pixels of an inlined image preview |
| `RAYDO_MCP_MAX_TEXT` | `4000` | maximum bytes for one string in a tool reply. A longer string (an error message carrying a 200-frame java tail and a 400-line native tail) is head/tail-capped with a marker naming its original size and the artifact path, and an identical repeat is replaced by a back-reference, so the full text appears once. The **whole reply** is also capped at 20 KiB (`raydo_protocol::reply::MAX_REPLY_BYTES`, see §1c); a tree is compacted/paged, and the full evidence is named by a path. `0` disables both bounds (the raw CLI behaviour). `raydo_help` bounds each guide topic itself (12 KiB) and writes the complete guide to `guide_path` |
| `RAYDO_MCP_SESSION_TTL_MS` | `600000` | idle session TTL in **milliseconds**; the FB5 fallback when `RAYDO_SESSION_IDLE_TTL_S` is unset |
| `RAYDO_SESSION_IDLE_TTL_S` | `600` | FB5: idle TTL in **seconds** for the sessions this MCP server launched (any later call renews it). `0` disables. `raydo_launch {idle_ttl_s}` overrides it per session |
| `RAYDO_MCP_SHUTDOWN_GRACE_MS` | `2000` | how long in-flight calls may finish after stdin closes |
| `RAYDO_MCP_QUIET` | unset | silence stderr logging |
| `RAYDO_ART_MEM_MAX` | `2G` | per-session guest cgroup memory ceiling (also the budget the host admission check accounts for) |
| `RAYDO_MEMORY_GUARD` | on | `off` disables the `HOST_MEMORY_LOW` admission check (the cgroup ceiling still applies) |
| `RAYDO_SESSION_DAEMON` | unset | `1` forwards session tools to a **running external** `raydo serve` at `RAYDO_SESSION_SOCKET`. Without it the server spawns its own private `raydo serve --engine art` (real ART) on first use |
| `RAYDO_SESSION_SOCKET` | `<runtime dir>/session.sock` | socket of that external daemon |
| `RAYDO_MCP_ENGINE` | unset (`art`) | `legacy` keeps the frozen in-process Rust VM / RN-bridge backend (diagnostics only; no real Android). Never chosen implicitly |

---

## 1b. Which engine do the tools run?

**Real ART, by default.** The MCP session tools (`raydo_launch`, `raydo_observe`,
`raydo_observe_tree`, `raydo_tap`, `raydo_text`, `raydo_key`, `raydo_logs`,
`raydo_files`, `raydo_status`, `raydo_reset`, `raydo_destroy`, and the network module's
`raydo_net` — same name and arguments as the session API's verb) do not run on the
frozen in-process
Rust VM any more. On the first session tool call the server lazily spawns **its
own private** `raydo serve --engine art` daemon on a socket under
`$XDG_RUNTIME_DIR/raydo/mcp-<pid>-<rand>/session.sock` and forwards every session
call to it, so the reply carries `engine: "art"`, `fidelity: "art-reference"`
and the real launch ladder to `first_frame`; `raydo_reset` honours its scope
(`task` restarts the guest and preserves app data with `data_cleared:false`;
`app`/`data`/`all` clear it with `data_cleared:true`). MCP requires an explicit
scope; the raw daemon treats an omitted scope as `all` (0.7 compatibility) but
rejects explicit `null` with `INVALID_ARGUMENT`. v0.8.0 migration: clean-state
automation must use `--scope all` / `scope:"all"`.

That daemon is a child of the server: `PR_SET_PDEATHSIG(SIGTERM)` is set when it
is spawned, and on MCP stdin EOF/exit the server destroys its sessions, sends
`SIGTERM` (the daemon closes every ART guest), reaps the child and removes the
socket directory. Nothing outlives `raydo-mcp`. **The same teardown runs on
`SIGTERM`/`SIGINT`** (FB5): a client that is killed never closes stdin, and a
supervisor stops the server with `SIGTERM` — both destroy exactly the sessions
this server launched, and no foreign `raydo serve` is signalled.

### The daemon must be the same build as the server (REL3D)

A daemon speaking an older build's protocol is a wrong-answer risk (MODA11Y: an
older `raydo serve` answered a newer client `code 5 unsupported` for a service the
new build implements), so the server never forwards to one:

* every daemon reports its identity in `hello`/`ping` — crate version plus a
  build id (`git sha` + a digest of the workspace sources + a hash of the
  binary, computed once at start) — and `DaemonClient` sends its own and
  compares **before any request**;
* the private daemon is checked the same way right after it is spawned. It is
  the `raydo` binary (`RAYDO_BIN`, the sibling of `raydo-mcp`, or `PATH`), which
  can be a different build than the server; the server then refuses it and the
  tool call fails with `DAEMON_VERSION_MISMATCH` naming both identities instead
  of answering from the other build;
* with `RAYDO_SESSION_DAEMON=1` an **external** daemon of another build is not
  attached: one stderr line carries the structured warning
  `{"code":"DAEMON_VERSION_MISMATCH","client":{…},"daemon":{…},"action":"private ART daemon (this server's own)"}`
  and the server uses its own private ART daemon instead.

The warning/error carries `client` and `daemon` identities (`version`, `git_sha`,
`build_id`, `exe`/`exe_hash`, `pid`, `auto_started`), so a report can name both
builds. `raydo doctor` prints the CLI's identity next to a running daemon's.

### Session hygiene (FB5)

Sessions cost memory (up to `RAYDO_ART_MEM_MAX` each), so the server reclaims the
ones it owns:

* **Idle TTL.** A session untouched for `RAYDO_SESSION_IDLE_TTL_S` (default 600 s;
  `0` disables) is destroyed by the server — one stderr line, the guest is gone.
  `raydo_launch {"idle_ttl_s": N}` overrides it per session; every later MCP call
  on the session renews the clock. The launch reply reports `idle_ttl_s` (and
  `label`), so the deadline is visible.
* **An expired session says so.** The next call on it returns
  `SESSION_NOT_FOUND` with `details.reason: "idle_ttl_expired"`, the
  `idle_ttl_s` it missed, and a hint to relaunch — never a generic "unknown id".
  `raydo_launch` on that id starts a fresh session.
* **`raydo_status` lists this server's sessions** under `sessions[]`:
  `session_id`, `label`, `package`, `activity`, `age_s`, `idle_s`,
  `idle_ttl_s`, `guest_pid`, `guest_rss_kb` (the guest's own `VmRSS`) and
  `live`. Use `raydo_launch {"label": "..."}` to give a parked session a name you
  can recognise.
* **Per-rung `ms`.** The launch ladder reports `ms` on every rung (and
  `total_ms`/`ms_basis`), so "how long did each stage take" is answerable
  without a separate timing call.

The in-process backend still exists but is **frozen and opt-in only**:
`RAYDO_MCP_ENGINE=legacy` selects it; it is for diagnostics and cannot run a real
APK. `RAYDO_SESSION_DAEMON=1` is unchanged: it connects to an **external**
`raydo serve` (any `--engine`) at `RAYDO_SESSION_SOCKET` when one is listening. If
that daemon is not listening the server falls back to its own private ART
daemon.

Default session ids are unique per server process (`mcp-<pid>`), so two agents
sharing one external daemon never address each other's session. When a session
tool omits `session_id` it resolves to the only live session; with two or more
live sessions it returns `SESSION_NOT_FOUND` (`details.reason=ambiguous_session`)
listing the live ids, and with none it returns `SESSION_NOT_FOUND`
(`details.reason=no_live_session`).

### The `engine` argument

`raydo_verify` advertises an `engine` argument, an enum of `art` (default, real
ART) and `rust-vm` (the frozen Rust VM). Omitted means `art`; the reply's
`fidelity` says which engine actually ran (`art-reference` or `native-runtime`),
and `required_fidelity: "art-reference"` on a non-ART run is refused
(`UNSUPPORTED_BACKEND`), never passed.

The **scenario YAML `engine:` field uses the same two words** (`art` /
`rust-vm`) and is metadata about what the scenario was written for; the
tool/CLI argument selects the execution engine. The legacy spellings
(`native-preferred`, `native-only` → `rust-vm`; `reference-only` → `art`) still
parse and produce a scenario warning naming the current word.

### Provenance: every reply names its inputs

`raydo_verify` and `raydo_launch` results carry a `provenance` block (also written
into `verdict.json` and printed in the CLI's summary line):

```json
"provenance": {
  "scenario": {"path": "/abs/s.yaml", "sha256": "<64 hex>", "sha256_12": "<12 hex>"},
  "apk":      {"path": "/abs/app.apk", "sha256": "<64 hex>", "sha256_12": "<12 hex>"},
  "engine": "art", "fidelity": "art-reference", "warnings": []
}
```

Paths are absolute and `launch` sets `scenario: null` (it has no scenario). A
warning is structured, never a fail: `SCENARIO_APP_OVERRIDDEN` means the
scenario's own `app:` names a different file than the `--apk` that ran. Use
`sha256_12` to check that the build you just made is the binary the verdict is
about.

### Unknown arguments are rejected

Every tool's `inputSchema` is a closed object (`additionalProperties: false`)
and the server enforces the same rule: an argument the tool does not have is
`INVALID_ARGUMENT`, naming the argument, the valid ones and a near-miss
suggestion. A silently ignored argument (for example `raydo_observe_tree
{"screenshot": true}` on a build without it) reads as a success for work that
never happened, so it is refused instead.

---

## 1c. `changes`: what an action did

`raydo_tap`, `raydo_text`, `raydo_key` and `raydo_swipe` return `result.changes`
**as a bounded summary by default** (`diff: false` omits it): true `counts`,
`screen_replaced`, and at most 20 entries per list, so the ordinary step is one
call instead of tap-then-observe. `diff: "full"` (or `diff: true`) returns the
pre-v0.8.0 complete diff.

```json
"changes": {
  "baseline": "session",
  "frames": {"before": 7, "after": 9},
  "activity": "dev.acos.fixtures.counter.MainActivity",
  "focused": {"id": "n6", "text": "", "content_desc": "",
              "class": "android.widget.Button", "bounds": [42, 368, 273, 494]},
  "added": [{"id": "n9", "text": "Settings", "content_desc": "Settings tab",
             "class": "android.widget.TextView", "bounds": [0, 2200, 360, 2337]}],
  "removed": [{"id": "n5", "text": "Home", "content_desc": "Home tab",
               "class": "android.widget.TextView", "bounds": [0, 2200, 360, 2337]}],
  "changed": [{"id": "n3", "text": "1", "content_desc": "",
               "class": "android.widget.TextView", "bounds": [42, 317, 63, 368],
               "fields": {"text": {"old": "0", "new": "1"}}}],
  "counts": {"added": 1, "removed": 1, "changed": 1},
  "truncated": false
}
```

Rules (they are part of the contract, not implementation detail):

* **No extra cost.** The diff is computed from two trees the session already
  holds — the tree bound before the input was injected and the tree the
  action's own settle produced. It never triggers a traversal, an extra capture
  or an extra guest round trip, and it does not change the settle the action was
  going to take anyway.
* **No invented diffs.** When the session held no pre-action tree (an action
  right after a launch that bound none, or after a reset) the reply carries
  `changes: {"baseline": "none"}` with empty lists and zero counts. It never
  reports the whole tree as "added".
* **Identity is the stable id path, not list position.** A node's identity is a
  chain of segments joined with `/` from the root: the Android `resource_id`
  when the node has one, else `class#N` where `N` is its ordinal among
  same-class *unnamed* siblings. A duplicate identity inside one tree is
  disambiguated `~N` in document order. A named node therefore keeps its
  identity when a different sibling is added or removed, while a node that
  really moved (or was replaced) is reported as removed + added — never as an
  edit of its neighbour.
* **Compared fields** for a matched node: `text`, `content_desc`, `hint`,
  `class`, `resource_id`, `bounds`, `visible_bounds`, `visible`, `enabled`,
  `focused`, `clickable`, `scrollable`, `checked`, `selected`. Each changed one
  is reported as `{"old": …, "new": …}`; a `changed` entry always has at
  least one field.
* **Bounded.** The default summary keeps the first **20 entries** per list.
  `counts` always carries the true totals and `truncated: true` says a list was
  cut. When most of the screen changed (`screen_replaced: true`) the lists are
  omitted and the counts are the answer, so a whole-screen navigation stays
  small.
* **`diff: "full"`** (or `diff: true`) returns the complete pre-v0.8.0 diff:
  each of `added`/`removed`/`changed` stops at **40 entries**, with the same
  true `counts` and `truncated`. `diff: "summary"` asks for the default
  explicitly.
* **`diff: false`** returns the reply with **no `changes` key**, byte for byte
  otherwise. A non-boolean/non-`"full"`/non-`"summary"` `diff` is
  `INVALID_ARGUMENT`. The same reply is what a CLI `raydo tap`/`raydo key`/
  `raydo text` prints through the session daemon (`raydo serve`), since both share
  one engine.

## 1d. `handled` and `target`: did the app consume it, and what was there

`state_changed: false` used to be ambiguous: it could mean *"nothing tappable
there / no handler consumed the press"* or *"the app handled it and nothing
changed"*. Every `raydo_tap`/`raydo_key`/`raydo_text`/`raydo_swipe` reply now
separates the two:

```json
"handled": false,
"handled_evidence": {"source": "guest", "published": 2, "acked": 2,
                     "unhandled": [11, 12]},
"target": {
  "selector": {"text": "Floating button"},
  "node":   {"id": "n5_…:id/title", "class": "android.widget.TextView",
             "text": "Floating button", "content_desc": "", "bounds": "[42,342][669,405]",
             "clickable": false, "scrollable": false, "enabled": true,
             "focused": false, "window": "main"},
  "point":  {"x": 355, "y": 373},
  "hit": {"method": "tree-geometry",
          "node":    {"class": "android.widget.TextView", "clickable": false, …},
          "clickable": false,
          "consumer": null,
          "suggest": {"id": "…:id/toggle", "class": "android.widget.Switch",
                      "text": "Floating button", "bounds": "[669,338][1038,409]",
                      "clickable": true, …}}
},
"handled_hint": "nothing tappable there: the node at this point is android.widget.TextView «Floating button» at [42,342][669,405], which is not clickable and neither is any ancestor, and the app's window answered `finishInputEvent(handled) = false` …; tap the nearest clickable android.widget.Switch … instead"
```

* **`handled` is the framework's answer, never a heuristic.** It is the bit the
  app window passes to Android's `InputEventReceiver.finishInputEvent(handled)`
  (AOSP `ViewRootImpl` sets it from `FLAG_FINISHED_HANDLED`, and a dropped event
  finishes with `false`). It arrives on the real `InputChannel` `FINISHED`
  message, one ack per published `InputMessage`.
  * any unhandled ack → `false` (nothing consumed that event);
  * every published event acked handled → `true`;
  * a short or missing ack list → `null` **unknown**, never "not handled".
  **Except** when the host recorded that the window this input was delivered to
  was removed during the step (a dialog dismissed by `back`): its
  `InputEventReceiver` is disposed before it can finish the event, so the removal
  is the consumer's proof and the answer is `true` with
  `handled_evidence.source: "host_window_removed"` — that outranks even an
  all-unhandled ack set, and such a step never carries `INPUT_UNHANDLED`.
  `handled_evidence` always travels with it: `source` (`guest` for an ack,
  `host_window_removed` for the host's removal fact, `none` when nothing was
  delivered), `published`, `acked` and the `unhandled` sequence numbers.
* **`target` says what was there, compactly.** By default each node in
  `target` is a compact reference (`id`, `resource_id`, `class`, `text`,
  `content_desc`, `bounds`, `clickable`, `window`); `verbose: true` returns the
  complete node objects. `node` is the node the selector resolved to
  (for a coordinate tap there is none); `hit` is the tree-geometry hit-test at
  the injected point from the same tree — the deepest visible node whose rect
  contains it (`node`), whether it is itself `clickable`, the nearest clickable
  ancestor-or-self (`consumer`), and, when nothing on that branch is clickable,
  the nearest clickable **sibling** (`suggest`; a switch beside a row's label
  wins over a nearer button in the next row). `hit.clickable: false` +
  `hit.consumer: null` is the "nothing tappable there" case.
* **`handled_hint`** explains the combination in one line, and only ever quotes
  the evidence above: nothing tappable + the node to tap instead; a clickable
  control that still refused the press (disabled or intercepted); a consumed
  input with no visible change (asynchronous handler or unchanged state); or an
  unknown answer.
* **`state_changed` is about the screen, `handled` is about the app.** Read
  `handled` first: with `handled: false` a `state_changed: false` is the correct
  outcome, not a broken tap.
* **Scenario steps** publish the same facts: every `tap`/`type`/`key`/`back`
  step JSON has an `input` block with `handled`, `handled_evidence`, `target`
  and `expect_change` — which is `"auto"` for a tap (its own state-change rule
  always runs) or the scenario's explicit `true`/`false`.

## 1d-bis. `raydo_swipe`: a real gesture, and `scroll_until`

On the ART engine `raydo_swipe` publishes a real interpolated `MotionEvent`
stream on the live input channel: `DOWN`, one `MOVE` every display refresh
interval (~16 ms) with real `eventTime` values, then `UP` — the same
`IWindowSession` channel `raydo_tap` uses. The app's `VelocityTracker` and
`OverScroller` see a genuine finger, so `ListView`/`RecyclerView`/RN `FlatList`
fling with their own physics instead of jumping.

```json
{"from": {"x": 300, "y": 1100}, "to": {"x": 300, "y": 400},
 "duration_ms": 300, "fling": true}
{"direction": "up", "distance": 900}
{"direction": "up", "until": {"text": "Row 80"}, "max_attempts": 12}
```

* `from`/`to` are display pixels; `direction` (`up`/`down`/`left`/`right`) with
  an optional `distance` covers the common scroll.
* `duration_ms` defaults to 400 (120 with `fling: true`). A fling is a short,
  fast gesture — the coast is the list's, not the tool's.
* `handled` is REL3E's per-event `finishInputEvent` bit:
  `handled_evidence.published == acked` for every published event and
  `unhandled` lists the sequences the window dropped. A 300 ms swipe is ~20
  events.
* `until: <selector>` is a bounded `scroll_until`: swipe, take a fresh **settled**
  traversal, look for the node, repeat (`max_attempts`, 1..50). The reply carries
  `until: {selector, found: true, attempts, frame_seq}`. A miss is
  `ELEMENT_NOT_FOUND` (every attempt used, or the swipe was not consumed:
  `details.gesture_consumed: false` with the hint "gesture not consumed (swipe
  missed the scroller?)"), or `END_OF_LIST` when **two consumed** swipes in a row
  moved nothing — the list ended, `details.end_of_list: true`,
  `details.unchanged_gestures: 2` — with `details.attempts`,
  `details.max_attempts`, `details.last_frame_seq` and
  `details.last_tree_texts`. `until` refuses `settle: fast` (navigation-only);
  `strict` (default) and `content` both settle and prove the found observation.
* `fling`/`direction`/`distance`/`until`/`max_attempts` on the frozen Rust VM are
  refused (`until` explicitly: only ART has settled-observation proof).
* `raydo_swipe` accepts `settle` (`strict` default, `content`, `fast`),
  `settle_timeout_ms` and `expect_change` like `raydo_tap`; `raydo_text` and
  `raydo_key` accept the same settle pair. A swipe that changes nothing reports
  `state_changed: false`: strict compares pixel md5 + full tree signature,
  content compares only the content signature (animated bounds/pixels are not a
  change), fast uses the guest's tree-change verdict.
* `raydo_text` also accepts `clear: true` (select the focused field's whole text
  and delete it through the InputConnection before typing; `text` is optional
  then) and `from_file` (UTF-8 under `RAYDO_ALLOWED_ROOTS`). The from-file text
  never appears in the reply, the logs or the artifacts: its target carries only
  `masked: true` and `chars`, and no `changes` block is returned.
* `raydo_tap` accepts `index` (the Nth match of the other selector fields) and
  `bounds` (`"[left,top][right,bottom]"`), the same two ways the CLI's
  `raydo session tap --index/--bounds` names one node among duplicates.

## 1d-ter. `long_press`

`raydo_action {"action": {"kind": "long_press", "x": .., "y": .., "duration_ms": ..}}`
(or a `selector`) publishes a real touch stream on the live input channel:
`DOWN` at the target, a hold for `duration_ms` (default 600 ms), then `UP` at
the same point. `OnLongClickListener`s and `GestureDetector.onLongPress` fire
while the pointer is still down. The reply carries the same `accepted`,
`state_changed`, `handled`, `acked`/`acks`, `target` and `changes` evidence as
other inputs; scenario `long_press` steps and CLI `raydo session long-press`
reach the same path. Top-level `settle`, `settle_timeout_ms`, `diff`,
`expect_change` and `session_id` are accepted on `raydo_action` like the
one-purpose input tools.

## 1e. Watching and interacting with a session (live view)

Every live ART session publishes one small file
(`$XDG_RUNTIME_DIR/raydo/live/<session_id>-<daemon_pid>.json`: `device_name`,
client, project dir, APK, package, activity, display, `watch_only`, and
`stream_socket`) and streams its screen and an action/event feed to any local
viewer that connects to that socket. With nobody watching, the session costs
what it cost before (one atomic load, zero encoding; ADR-0027). The wire
protocol — subscribe line, framing, `H`/`F`/`E` messages, cost rules, registry
fields, stale handling — is `docs/LIVE_VIEW.md`; `tools/view/stream_probe.py`
is a stdlib reference consumer. The MCP session tools remain unchanged except
`raydo_launch` accepts an optional `device_name` displayed by `raydo view`.

To watch or drive a live session interactively, start the browser hub in a terminal:

```
$ raydo view
raydo view: http://127.0.0.1:54321/?t=<token>
```

It binds `127.0.0.1` only, checks the `Host` header (`127.0.0.1:<port>`) and
that random 256-bit token on every request (missing or wrong → `403`), and
serves one self-contained page: the grid of live sessions and, for the session
you click, its live screen with Back/Home/Recents/Rotate controls, tap ripples,
the current activity, and the recent action feed. Open the printed URL in any
browser, or paste it into **T3 Code's preview pane** (no patch, no plugin).

Per **ADR-0033** (amending ADR-0027 §5), interacting with the screen opens a
per-session WebSocket (`/api/input/<session_id>?t=<token>`) on first input,
upgrades the session's stream from `0.5` PNG @ `15` fps to `1.0` PNG @ `30` fps
while interacting, and dispatches touch streams, wheel scrolls, keys, text, and
rotations through the same `InputDispatch` as agent tools, tagged
`source: "panel"` alongside `source: "agent"` in `/api/events`. Sessions owned by
`raydo verify` set `watch_only: true` and refuse input (`VERIFY_WATCH_ONLY`).
When the last input socket or tab closes, the hub reverts/closes the upstream
subscription so an unwatched session still costs nothing. `raydo view --once
--json` prints the session list and exits. Details: `docs/LIVE_VIEW.md` §8.

---

## 2. Tools

The protocol defines 13 commands (`raydo_<command>` in
`raydo_protocol::mcp_tools()`); the server adds two meta tools
(`raydo_capabilities`, `raydo_help`) and the server-local tools (the in-process
session tools plus `raydo_doctor` and `raydo_test`). The number *advertised* in `tools/list`
depends on what the installed `raydo` binary implements — see above; the table
below is the full structural list.

Whether a protocol command can run **today** is derived at runtime by probing
`raydo --help`, never hard-coded, so new commands appear as available as soon as
the CLI implements them. Each `tools/list` entry carries the live `available`
and `fidelity` annotations: run `raydo_capabilities` (or `tools/list`) for the
current set. The structural list below is generated from the descriptors, and
the `docs_tool_table_matches_descriptors` test fails if the docs drift from the
server.

<!-- RAYDO_TOOLS_BEGIN -->
| tool | kind | command | fidelity | required args |
|---|---|---|---|---|
| `raydo_inspect` | protocol | `inspect` | `static-analysis` | `apk`, `base` |
| `raydo_run_dex` | protocol | `run-dex` | `native-runtime` | `base`, `path` |
| `raydo_run` | protocol | `run` | `native-runtime` | `apk` |
| `raydo_observe` | protocol | `observe` | `native-runtime` | - |
| `raydo_capture` | protocol | `capture` | `native-runtime` | `base` |
| `raydo_action` | protocol | `action` | `native-runtime` | `action` |
| `raydo_assert` | protocol | `assert` | `native-runtime` | `assertion`, `base` |
| `raydo_events` | protocol | `events` | `native-runtime` | `base` |
| `raydo_reset` | protocol | `reset` | `native-runtime` | `scope` |
| `raydo_profile` | protocol | `profile` | `native-runtime` | `base` |
| `raydo_destroy` | protocol | `destroy` | `native-runtime` | - |
| `raydo_verify` | protocol | `verify` | `native-runtime` | `artifacts`, `base`, `scenario` |
| `raydo_capability_report` | protocol | `capability-report` | `static-analysis` | `apk`, `base` |
| `raydo_capabilities` | server | - | `n/a` | - |
| `raydo_help` | server | - | `n/a` | - |
| `raydo_net` | server | - | `native-runtime` | - |
| `raydo_launch` | server | - | `native-runtime` | - |
| `raydo_observe_tree` | server | - | `native-runtime` | - |
| `raydo_tap` | server | - | `native-runtime` | - |
| `raydo_key` | server | - | `native-runtime` | - |
| `raydo_text` | server | - | `native-runtime` | - |
| `raydo_swipe` | server | - | `native-runtime` | - |
| `raydo_logs` | server | - | `native-runtime` | - |
| `raydo_files` | server | - | `native-runtime` | `op`, `path` |
| `raydo_status` | server | - | `native-runtime` | - |
| `raydo_doctor` | server | - | `n/a` | - |
| `raydo_test` | server | - | `native-runtime` | `test_apk` |
| `raydo_services` | server | - | `native-runtime` | `op` |
| `raydo_service_ctl` | server | - | `native-runtime` | `module`, `op` |
| `raydo_annotations` | server | - | `native-runtime` | - |
| `raydo_record` | server | - | `native-runtime` | - |
<!-- RAYDO_TOOLS_END -->

Regenerate the block with `cargo run -p raydo-mcp --example gen-tools-docs`.

`raydo_verify` also accepts `engine: "art"` (mapped to the CLI's `--engine`).
`art` is the default in the tool, in the schema and in `raydo verify` itself
(one constant: `raydo_protocol::commands::DEFAULT_VERIFY_ENGINE`), so the CLI and
the tool never disagree about which engine a run used. Pass `engine: "rust-vm"`
only for the frozen VM.

`raydo_verify` accepts `animations: "on"|"off"` and `native: true` (REL3A), the
same options `raydo verify --animations/--native` have. Before that the tool
schema lacked both while the engine's own hints told agents to use
`animations: off`, so a run that hit a settle timeout had to leave MCP for a
shell. `animations: off` zeroes Android's three framework animation scales for
functional checks; it cannot stop an app that animates in its own code (RN
`Animated`, a spinner) — a `settle: content` step is the rule for those.

**Settle semantics (REL3A).** Every step JSON states the rule it used and how it
ended: `settle: {mode, settled, waited_ms, reason}`. `wait_for` and the tree/text
assertions (`assert_text`, `assert_visible`, `assert_not_visible`,
`assert_state`) default to *auto* — strict, then the content-stable rule when
strict never settles — and honour `timeout_ms`. A step whose settle timed out is
never a pass: in a scenario it is `status: timeout` with error class
`infra_timeout`; the live channel answers `raydo_tap`/`raydo_text`/`raydo_key`/
`raydo_swipe` with `status: timeout`, `details.reason: "settle_timeout"`, the
delivered facts in `details.delivery` and `handled`/`state_changed`/
`first_change_ms`/`acks` at the top level of `details`; the hint says the input
landed and suggests re-observing or `settle: "content"`. The scenario `capture`
step accepts `settle: strict|content` and `settle_timeout_ms`; `content` really
applies the content-stable rule, and an unknown mode is `INVALID_ARGUMENT` on
the live verbs / `INVALID_SCENARIO` in YAML. Content stability backs
tree/text/state claims only: a pixel claim (`assert_region`,
`assert_screenshot`) on a content-settled frame fails with
`details.reason: "content_settle_pixel"`, and a bounds claim with
`"content_settle_geometry"`. See `docs/AGENT_GUIDE.md` ("Settle modes").

A run owns its `artifacts` directory: a non-empty directory written by another
run is refused with `INVALID_ARGUMENT` naming the previous run id
(`error.details.previous_run_id`). Pass `overwrite: true` to discard that
evidence deliberately (`--overwrite` on the CLI). See `docs/AGENT_API.md` §10.4.

### `resources` and `prompts`

The same guide is served as MCP resources, for clients that read resources
instead of calling tools:

| uri | content |
|---|---|
| `raydo://guide` | the complete agent guide (markdown) |
| `raydo://guide/workflow`, `/mcp`, `/cli`, `/scenarios`, `/errors`, `/limits` | one section |
| `raydo://errors` | the error-code playbook (alias of `/errors`) |

`resources/list` advertises all of them with `mimeType: text/markdown`,
`resources/templates/list` advertises `raydo://guide/{topic}`, and
`resources/read` returns `contents[0].text`. An unknown URI is JSON-RPC
`-32602` (never an empty read).

One prompt, `verify_android_flow`, takes `apk` and `goal` and returns the
instruction for the whole verify loop (write the scenario, run `raydo_verify`,
branch on `error.code`, report what the evidence proves). `prompts/get` without
its arguments is `-32602`.

`initialize` advertises `capabilities.resources` and `capabilities.prompts`
alongside `capabilities.tools`; both are supported on `2025-03-26` and
`2025-06-18`.

The server-local tools are served in-process (they never shell out):
`raydo_launch` boots an APK into a session that persists across calls and returns
the stage ladder plus the **compact screen** by default (counts and visible texts;
`{"theme": "light"|"dark"}` sets the launch-time Android UI theme before the first
frame, changeable live with `raydo_service_ctl {module: "ui", op: "set_theme"}`;
`{"full": true}` returns the previous inline tree, and `tree_path` always names
the full tree file); launching the same live session id with the same APK is
idempotent (`reused_live_session:true`, `relaunch:false`) unless `replace:true`
restarts the task (`relaunch:true`); `raydo_status` reports `launched:false` +
`reason:"task_finished"` once the last activity is gone;
`raydo_observe_tree`/`raydo_tap`/`raydo_key`/`raydo_text`/`raydo_swipe`/`raydo_logs`/`raydo_status`
drive it; `raydo_record` records the live screen (`action: start|stop|status`,
`format: frames|apng|mp4`, `max_fps`, `scale`, resource limits; see below); and `raydo_doctor` runs the `raydo doctor --json` host preflight (Android
SDK/build-tools, `android.jar`, JDK, workspace helper, debug keystore,
boot-classpath cache, host memory) and returns each failing check's `fix`.
`raydo_test` runs `raydo test --json` on an app APK and its androidTest APK and
returns one record per test, the counts, the outcome, and the raw
`am instrument -w -r` text; a crash, a time limit, zero tests or a missing
result is never `ok: true`. `-e log true` and `-e listTestsForOrchestrator true`
only list the tests: each one has the status `listed`, and the reply is not a pass.

`raydo_logs` returns an **agent-relevant default view**: records at priority `W`
and above plus anything that names the app's own package, with `filter` naming
the defaults that were applied. The guest buffer is untouched —
`logs/logcat.txt` in a verify run is still the full log — and `"log_path"` in a
live session reply names that complete file. `{"all": true}` (or
`min_priority: "V"`) returns every record, subject to the 20 KiB reply cap.

### Screen recording (`raydo_record`)

`raydo_record {"action": "start", "format": "frames"|"apng"|"mp4", "max_fps": 10,
"scale": 0.5}` starts recording the live screen off the session's off-path
live-view stream and returns a `recording_id`; `{"action": "stop"}` finalises
and returns `frames`, `dropped`, `duration_ms`, actual `fps`,
`variable_frame_rate: true`, `stop_reason`, and `paths` (`dir`, `frames_dir`,
`manifest`, plus `apng`/`mp4` when requested); `{"action": "status"}` reports
the active or last recording. Every recording writes timestamped PNG frames and
`manifest.json` under `<session artifacts>/recordings/`; `format: apng` adds a
pure-Rust APNG (one frame size required — a size change is a structured error
while the PNG frames and manifest are kept), and `format: mp4` adds a
variable-frame-rate H.264 MP4 through `ffmpeg` on `PATH` (absent ffmpeg is
`UNSUPPORTED_BACKEND` naming `ffmpeg`; frames and APNG still work). Only one
recording may run per session; a second `start` is `INVALID_ARGUMENT`.
`start` waits for the initial captured frame (bounded 5 s; failure is an honest
timeout) and `stop` drains pending frames before finalising. `dropped` counts
observed C1 buffer gaps between recorded frames; drops after the last
received frame are not observable from the stream. In a scenario, a
`record: stop` fails on zero frames and supports `expect: {min_frames: N,
min_duration_ms: M}` alongside the JSON subset. The optional
limits `max_duration_ms`, `max_frames` and `max_bytes` stop automatically with
their reason in `stop_reason`; their defaults are also hard maxima (120000 ms,
3600 frames, 268435456 bytes) and values above them are `INVALID_ARGUMENT`.

### App-data seeding: `raydo_files`

`raydo_files` is the emulator-free replacement for `adb run-as`: it reads and
writes the held app's private data directory (`/data/data/<package>` in the
sandbox). The private ops are `push`, `pull`, `ls`, `rm` and `read`; `path` is relative to
that directory and must start with `files/`, `shared_prefs/`, `databases/`,
`cache/` or `no_backup/`. `..`, absolute paths and symlinks anywhere along the
path are refused (`UNSAFE_PATH`), and `host_path` is confined to
`RAYDO_ALLOWED_ROOTS`. Replies report `bytes` and `sha256` (push/pull/read) —
never file contents for push/pull. `read` may inline UTF-8 text only when the
file is at most 16 KiB; otherwise it returns `content_omitted: "too_large"` (or
`"not_utf8"`).

The shared-storage ops act as `com.android.shell` on the Session volume:
`shared_put` copies `host_path` to a shared `path` relative to
`/storage/emulated/0` (missing parent directories are created; `overwrite: true`
replaces an existing file), `shared_ls` lists one shared directory (`.` or empty
for the root), `shared_read` returns bytes, sha256 and inline UTF-8 text within
16 KiB, and `shared_rm` removes one shared file or empty directory. `..`,
absolute paths, symlinks and `host_path` on any other op are refused.

A push to `shared_prefs/` or `databases/` while the app is running returns
`live_cache_warning`: the live `SharedPreferencesImpl` / SQLite connection and
WAL will not observe the new bytes. Repeat with `restart_task: true` (push, then
restart the task through the reset `task` path: fresh guest, app data
preserved) or call `raydo_reset {"scope": "task"}`. To seed before the guest
ever starts, pass `raydo_launch {"app_files": [{"path": "...", "host_path":
"/abs/..."}]}`; a live session refuses `app_files` unless `replace: true`
(seed, then restart the task). Scenarios use the same shape as
`launch.app_files`. CLI: `raydo session files push|pull|ls|rm|shared-put|shared-ls|shared-read|shared-rm`.

### Service modules (ADR-0029)

`raydo_launch {"services": [{"id": "feedback.vibrator", "profile": "stub"}]}`
attaches modules before the guest boots (`core` is always attached first at
`real`). The launch reply lists only the **attached** `modules` (compact `id` and
`profile`) plus `modules_off`, `modules_total` and a pointer to
`raydo_services`; `verbose: true` returns the full catalog — `id`, `profile`,
`attach` (`hot`/`at-launch`), `state` and `fidelity` — for what was
**actually attached**, not what was requested. Subsequent step replies
(`raydo_observe_tree`, `raydo_tap`, `raydo_text`, `raydo_key`, `raydo_swipe`,
`raydo_logs`, `raydo_status`, `raydo_reset`, `raydo_service_ctl`, `raydo_net`) omit
the ~20 KB catalog and emit compact `modules_summary: {"attached": [{"id": ...,
"profile": ...}], "total": N}` instead. `raydo_services {"op": "list",
"base": {"session_id": …}}` returns the full `modules[]` rows for a live
session; `{"op": "attach"|"detach", "id": …}` changes the set and answers with
the new one. Only `hot` modules can change live: an `at-launch` module (e.g.
`core`) is refused with a structured error naming the launch call, never
silently ignored. `raydo_capabilities {"session_id": …}` includes
`session.attached` and `session.modules` for that session (the catalog alone
when no session is named).

A module at `stub` or `scripted` is a documented stand-in, not a real
implementation. Its fidelity is reported in the launch reply, `raydo_services`
and every `verdict.json` that used it (plus a `notes` line saying the pass
relied on it). A scenario step that declares `requires_services` is
`unsupported` when the module is `off`, never a pass. The generated module
catalog and the gap table are in `docs/AGENT_GUIDE.md` (`topic: "limits"`) and
`raydo_capabilities.modules`.

The three **meta** tools (`raydo_help`, `raydo_capabilities`, `raydo_doctor`)
report `fidelity: "n/a"`: they say nothing about the app under test, so
`static-analysis` would imply the reply came from the APK. `n/a` never satisfies
a fidelity requirement and is never a pass.

### Reply size: the compact screen, paging, and tree files

Every MCP tool and the CLI's `--json` output obey one rule (REL3C). A
tree-bearing reply is **not** a dump of the hierarchy:

* the default `tree` is the **compact screen**: every visible node with a
  non-empty `text` or `content_desc`, plus every visible interactive node
  (`clickable`, `long_clickable` or `scrollable`) even when it has no text, in
  document (reading) order, carrying its tree `id`, Android `resource_id`,
  `class`, `bounds`, `text`/`content_desc`, `clickable`, `window` and `package`.
  An interactive node with no label of its own takes the label of its first
  labelled descendant (or, for a flat virtual-provider tree, its first
  contained labelled sibling); the absorbed label node is not repeated in the
  compact tree. Structural wrappers (a `DecorView`, a `FrameLayout` with no
  words) carry no answer and are omitted;
* the compact list is **paged**, never head/tail-cut. The first page carries
  `next_cursor` (also `tree_next_cursor`); pass `{"cursor": N}` to read the next
  page. A middle-of-screen row is on page 3, not lost in the middle. An
  out-of-range `cursor` keeps the caller's `cursor`, sets
  `cursor_out_of_range: true` and `returned: 0` (`next_cursor` absent), and still
  preserves `tree_path`;
* `max_nodes` caps the **visible compact nodes after filtering** (so
  `max_nodes: 1` returns the first visible compact node, not zero because of
  structural wrappers), then the result is paged with `cursor`. The
  reply carries `tree.complete` (`true` only when neither `max_nodes` nor the
  guest probe omitted nodes) and `tree.truncated_by` (`"max_nodes"`, `"guest"`,
  or `null`), with the same facts at `result.tree_complete` /
  `result.tree_truncated_by` and the legacy `truncated` / `tree_truncated`
  booleans. An incomplete or truncated-to-zero compact tree never proves a node
  is absent; a complete empty compact tree is a valid canvas/icon-only screen;
* the **full untruncated tree** is always written to the session's
  `tree/<frame_seq>.json` (even when `max_nodes` caps the inline reply), and the
  reply names the absolute `tree_path` (each fresh `raydo_launch` gets its own
  unique `artifacts_dir`; verify runs keep `tree/<frame_seq>.json` in
  `--artifacts`). Read that file when you need the hierarchy, ids of non-text
  nodes, or bounds of an invisible node;
* `raydo_launch` defaults to the compact summary/visible texts; `{"full": true}`
  (or `{"full_tree": true}`) returns the old inline tree when it fits. The full
  tree is still the file above. `raydo_observe_tree`, `raydo_observe` and
  `raydo_reset` take the same arguments;
* the hard reply cap is **20 KiB** (`raydo_protocol::reply::MAX_REPLY_BYTES`). If
  even a requested full tree or a long log list does not fit, the reply keeps
  the compact/paged view and the path, and `_meta.raydo_mcp.reply_capped` says
  how many bytes were removed. A reply never silently exceeds the cap.

`raydo_logs` uses the same principle: the default view is small (`W` + the app's
package), while `log_path` names the complete `logs/logcat.txt` in the session
artifacts. `{"all": true}` returns the whole in-memory view (subject to the
20 KiB cap and `logs_truncated`), not a different file.

### Getting a screenshot through the observe verbs

`raydo_observe_tree` and `raydo_observe` both take `screenshot`:

```json
{"name": "raydo_observe_tree", "arguments": {"session_id": "mcp-1234", "screenshot": true}}
{"name": "raydo_observe_tree", "arguments": {"session_id": "mcp-1234", "screenshot": "/abs/out/home.png"}}
```

* `true` (or `"true"`) writes `<session artifacts>/screenshots/<verb>-<frame_seq>.png`,
  appending `-1`, `-2`, … instead of overwriting if that file already exists on
  the same `frame_seq` (`false` / `"false"` disables capture); a
  **relative** path resolves against the session's artifacts directory (never the
  daemon's cwd) and an **absolute** path must stay inside that directory, an
  allowed workspace root (`RAYDO_ALLOWED_ROOTS`), or the OS temp directory. A path
  string writes the PNG there and returns no inline image preview; one level of
  surrounding literal quotes is stripped (unbalanced quotes are refused). `..`
  components, a symlink that leaves the allowed roots and a destination that is
  the frame artifact itself are refused with `INVALID_ARGUMENT` before anything
  is created or written — a screenshot can never create directories or overwrite
  files outside the allowed roots. Anything that is not a boolean/boolean-string
  or such a path (`7`, `""`) is `INVALID_ARGUMENT` — never a silent no-op.
* The screenshot is always bound to the frame of the tree in the same reply: a
  request that asks for a screenshot makes the tree traversal capture pixels
  itself, so the reply's `screenshot.frame_seq` equals the tree's. A bound tree
  that has no pixels of its own is `NO_FRESH_FRAME` (refused) rather than paired
  with a newer capture.
* The reply's `result.screenshot` carries `path` (absolute), `bytes`, `md5`,
  `frame_seq`, `width`/`height` from the PNG's IHDR, and the coordinate mapping
  `display_size` + `display_origin`: PNG pixels are display pixels shifted by
  `display_origin` (`png_x = display_x - origin.x`), the same offset the input
  channel applies, so a tap by eye is not off by the status bar.
* `result.same_as_previous` (and `result.screenshot.same_as_previous`) is `true`
  when this screenshot's frame hash equals the previous screenshot this session
  wrote. It is `false` on the first screenshot or after any pixel change.
* The bytes are the launcher's own lossless artifact (60-140 KB for a 1080x2400
  frame), copied — never re-encoded.
* A placeholder frame (window exists, app content never mounted) has no app
  pixels: the call answers `NO_FRESH_FRAME` with `details.reason =
  "placeholder-content"` instead of writing the splash.
* The MCP reply also inlines the bounded preview (see *Content items* below) and
  a text line naming the lossless file, so the agent gets pixels and a path in
  one call.

### A launch that never mounts is `blocked`, not `pass`

`raydo_launch`,`raydo_reset` (and `raydo_verify`'s `launch`/`reset` step) report
`status: "blocked"` with `error.code = PLACEHOLDER_CONTENT` when the window and
its decor exist but the app's own content never mounts. The label needs evidence
beyond the tree: the frame is the bare window skeleton (<= 16 nodes, no app text)
**and** nothing about the frame moved while the whole first-frame budget ran —
no newer `frame_number`/`frame_seq` and the same pixel digest. A text-free
skeleton whose pixels *did* change (a custom `View`, a `SurfaceView`/GL surface,
an image-only activity, Flutter without semantics) is a normal pass with a
`warning` (`code: PLACEHOLDER_SUSPECT`, `result.first_frame.placeholder_suspect:
true`), never a blocked verdict. The reply keeps the ladder in `result` for
diagnosis: `stage_reached: "window"`, `content: {"mounted": false,
"reason": "placeholder-content"}`, the `first_frame` rung rewritten to
`blocked`, `error.details` with `nodes`, `traversals`, `waited_ms`, `budget_ms`,
`frames_advanced`, `pixels_changed`, and `error.details.log_hint` with the one
guest log line that explains it (`UnsatisfiedLinkError`, `SoLoader`, `couldn't
find`, `FATAL`, else the first `E` line).

Never retry a placeholder launch with a longer timeout: the launch already spent
its whole `RAYDO_ART_FIRST_FRAME_MS` budget (default 10000 ms) and the frame never
changed, so a bigger budget only reproduces the same answer more slowly. The
budget is for the opposite case — a **slow React Native bundle**: a launch whose
first paint lands after a second is waited for, and the wait is what makes the
first frame the app's content instead of the skeleton. Read the log line, then
`raydo_inspect`.

A placeholder label is never sticky: once a later frame carries content, the
session answers from the current frame (a second `raydo_launch`, a `reset` or a
screenshot are judged on what is on screen now).

### `raydo_inspect` cross-checks the native libraries

`raydo_inspect` stays static, but it now also answers "does the APK ship the
native libraries it asks for?": `result.native_lib_check` =

```json
{"abi": "x86_64", "platform_libs_ignored": 27,
 "warnings": [{"code": "NATIVE_LIB_MISSING", "lib": "libworklets.so",
               "abi": "x86_64", "source": "elf-needed",
               "referenced_by": ["libgesturehandler.so", "libreanimated.so"]}]}
```

References come from two places inside the APK: the ELF `DT_NEEDED` entries of
the libraries the APK ships for that ABI (`source: "elf-needed"`), and the string
arguments of the app's own `System.loadLibrary`/`SoLoader.loadLibrary` call sites
in the DEX (`source: "dex-load-library"`). A reference that resolves to a
`lib/<abi>/` entry is never a warning, and platform libraries (`libc.so`,
`libm.so`, …: the documented `SYSTEM_LIBS` set) are never warnings, so a healthy
APK answers `warnings: []` and a non-empty list is a packaging bug — usually the
cause of a `PLACEHOLDER_CONTENT` launch.

Every `tools/list` entry carries the protocol `description`, an `inputSchema`
generated from the request type, and annotations:

```json
{
  "name": "raydo_inspect",
  "description": "... [MCP: available=true fidelity=static-analysis command=inspect]",
  "inputSchema": { "...": "..." },
  "annotations": {
    "title": "raydo inspect",
    "readOnlyHint": true,
    "destructiveHint": false,
    "idempotentHint": true,
    "openWorldHint": false,
    "available": true,
    "fidelity": "static-analysis"
  },
  "_meta": {
    "raydo": {
      "available": true,
      "fidelity": "static-analysis",
      "command": "inspect",
      "tool": "raydo_inspect",
      "reason": null
    }
  }
}
```

`raydo_capabilities` re-probes the backend (`{"refresh": true}`) and reports the
supported/unsupported set, the resolved binary and version. `raydo_help {}`
returns the **short skeleton** of [`docs/AGENT_GUIDE.md`](AGENT_GUIDE.md) (the
three status rules, the loop in ten lines, and the topic list with one-line
descriptions), embedded into the binary at build time (`include_str!`).
`{"topic": "workflow"|"mcp"|"cli"|"scenarios"|"errors"|"limits"}` returns one
**bounded** section; a section over 12 KiB is cut at a line boundary and names
`guide_path` for the complete text. `{"topic": "all"}` writes the complete guide
to `guide_path` instead of inlining it. The MCP resource `raydo://guide` still
returns the full markdown text.

`{"topic": "mcp"}` is special: it is **generated from the tool descriptors on
every reply**, not a section of the markdown guide. It lists every tool
`tools/list` advertises for this build with its required and optional arguments,
one paste-able example call and what the reply contains, plus the recipes that
used to be unanswerable from the tool list (how to get a screenshot today, how
to type into a field, how to find a control by `content_desc`, how to prove a
flow). A tool this build does not implement is absent from the table, so the
guide never teaches a call that answers `unsupported`.

---

## 3. Calling conventions

Each tool's `arguments` are exactly the Raydo request object. Identity fields are
under `base`; only `base.request_id` is required.

```json
{
  "base": { "request_id": "req_1", "budget": { "wall_ms": 30000 } },
  "apk": "fixtures/build/apps/hello-views.apk"
}
```

The tool result contains the Raydo **envelope** as one text item. When the
negotiated revision is `2025-06-18`, the same envelope is also returned as
`structuredContent`:

```json
{
  "content": [{ "type": "text", "text": "{\"ok\":true,\"status\":\"pass\",...}" }],
  "structuredContent": { "ok": true, "status": "pass", "fidelity": "static-analysis", "...": "..." },
  "isError": false
}
```

`isError` is `true` for every non-`pass` status (`fail`, `error`, `unsupported`,
`crash`, `timeout`, `blocked`). The envelope always has `ok`, `status`,
`backend`, `fidelity`, `capabilities_used` and `metrics`; a non-pass status
always carries an `error` with a stable `code`, an actionable `hint`,
`retryable` and optional `details`. **Branch on `error.code`, not on `message`.**

Evidence paths under the artifacts directory are returned as MCP
`resource_link` items (2025-06-18) or text lines. A PNG image (a screenshot, a
capture) is additionally inlined as an MCP `image` content item — but only as a
**bounded preview**: at most `RAYDO_MCP_PREVIEW_MAX_SIDE` px on the long edge
(default 1280) and at most `RAYDO_MCP_MAX_IMAGE_BYTES` bytes (default 512 KiB).
A full 1080x2400 capture is downscaled to 576x1280 before it is inlined; the
reply also carries a text line naming both sizes and the path of the **lossless**
file (which is still linked), so an agent reads the exact pixels from disk when
it needs them instead of paying for a multi-megabyte base64 blob in its context.
A file that does not decode as a PNG is only linked, never inlined. JPEG/WebP
evidence is linked, not inlined (no JPEG/WebP encoder is available offline).

### Artifacts and retention

`raydo_verify` writes one run directory per scenario under `RAYDO_ARTIFACTS_DIR`
(§10 of `docs/AGENT_API.md`). Retention applies to MCP runs automatically:

* a **passing** run keeps the verdict, `engine.json`, `retention.json`, the step
  documents, the UI trees, the logs, the events and the frames its assertions or
  captures declare (plus the first and last frame). Retained frames are
  re-encoded losslessly, so a run that used to cost 0.5–2 GB costs single-digit
  MiB;
* a **failing, timing-out, erroring or unsupported** run keeps every artifact —
  that is the diagnosis an agent reads next;
* no retained JSON names a pruned file. `retention.json` says what was kept or
  pruned (`decision`, `kept_bytes`, `pruned_bytes`,
  `kept_because_referenced`), and the verdict's `notes` repeat the summary.

The server never prunes the collection itself. To bound old runs (a long agent
session accumulates them), run the CLI against the same root:

```bash
raydo artifacts gc --dir "$RAYDO_ARTIFACTS_DIR" --older-than 24h --keep-last 2 --dry-run
```

It never touches a non-pass run younger than `--older-than` nor the newest
`--keep-last` runs per scenario, and prints the freed bytes. Drop `--dry-run` to
prune.

### Example session

```jsonc
--> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"agent","version":"1"}}}
<-- {"jsonrpc":"2.0","id":1,"result":{
      "protocolVersion":"2025-03-26",
      "capabilities":{"tools":{"listChanged":false}},
      "serverInfo":{"name":"raydo-mcp","version":"0.1.0"},
      "instructions":"Raydo exposes an agent-oriented Android verification API..."}}

--> {"jsonrpc":"2.0","method":"notifications/initialized"}

--> {"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
<-- {"jsonrpc":"2.0","id":2,"result":{"tools":[ /* 23 tool descriptors */ ]}}

--> {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
      "name":"raydo_inspect",
      "arguments":{"base":{"request_id":"r1"},"apk":"fixtures/build/apps/hello-views.apk"}}}
<-- {"jsonrpc":"2.0","id":3,"result":{
      "content":[{"type":"text","text":"{\"ok\":true,\"status\":\"pass\",\"fidelity\":\"static-analysis\",\"result\":{\"package\":\"dev.acos.fixtures.helloviews\",...}}"}],
      "isError":false}}

--> {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
      "name":"raydo_run_dex",
      "arguments":{"base":{"request_id":"r2"},"path":"fixtures/build/dexprogs/01_hello/classes.dex","main":"Main"}}}
<-- {"jsonrpc":"2.0","id":4,"result":{
      "content":[{"type":"text","text":"{\"ok\":true,\"status\":\"pass\",\"fidelity\":\"native-runtime\",\"result\":{\"exit_code\":0,\"stdout\":\"Hello, Raydo!\\n...\"}}"}],
      "isError":false}}

--> {"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"raydo_verify","arguments":{...}}}
<-- {"jsonrpc":"2.0","id":5,"result":{
      "content":[{"type":"text","text":"{\"ok\":false,\"status\":\"unsupported\",\"error\":{\"code\":\"UNSUPPORTED_BACKEND\",\"hint\":\"This Raydo build does not implement `verify`...\"}}"}],
      "isError":true}}
```

A full captured transcript is in
[`results/mcp/transcript.txt`](../results/mcp/transcript.txt); the availability
snapshot is in [`results/mcp/tools.md`](../results/mcp/tools.md) and
[`results/mcp/capabilities.json`](../results/mcp/capabilities.json).

---

## 4. Protocol details

* **Revisions.** The server defaults to `2025-03-26` and also understands
  `2025-06-18`. If the client requests a known revision it is echoed; otherwise
  the server answers with `2025-03-26`, which the client may accept or close.
  `structuredContent`, resource links and the top-level `title` field are used
  only on `2025-06-18`.
* **Methods.** `initialize`, `ping`, `tools/list`, `tools/call`,
  `notifications/initialized`, `notifications/cancelled`, `logging/setLevel`.
  Unknown methods return JSON-RPC `-32601`; malformed JSON returns `-32700`;
  invalid params return `-32602`.
* **Batches.** JSON-RPC batch arrays are not supported; they are rejected with
  `-32600`. (Batching was removed from MCP in `2025-06-18`.)
* **Cancellation.** Send `notifications/cancelled` with the in-flight
  `requestId`. The worker kills the child process **and its whole process group**
  and replies with an `INTERNAL` envelope carrying `details.cancelled: true`.
* **Timeouts and limits.** A request budget (`base.budget.wall_ms`) is a hard
  wall-clock limit → `TIMEOUT`. Budget fields (`wall_ms`, `memory_mib`, `cpu_ms`)
  and `settle_timeout_ms` must be positive integers > 0; `0`, negative and
  non-integer values are rejected with `INVALID_ARGUMENT` naming the field
  (`details.field`) before anything launches. The captured-output cap, queue
  wait and memory budget map to `RESOURCE_LIMIT`. Exceeding
  `base.budget.memory_mib` when the backend reports peak RSS converts the result
  to `RESOURCE_LIMIT`.
* **Concurrency.** At most `RAYDO_MCP_MAX_CONCURRENCY` calls run at once;
  additional calls queue up to `RAYDO_MCP_QUEUE_TIMEOUT_MS`, then return a
  structured `RESOURCE_LIMIT`.
* **Sessions.** A registry keyed by `session_id` with an idle TTL (FB5, see
  §1b) backs the session tools (`run`/`observe`/`action`/...). `inspect` and
  `run-dex` are one-shot.
* **Shutdown.** Closing stdin makes the server wait
  `RAYDO_MCP_SHUTDOWN_GRACE_MS` for in-flight calls to finish, then cancels any
  remainder and exits.

---

## 5. Safety

* **No shell.** Children are spawned with an explicit argv.
* **Path allow-list.** Every path argument (`apk`, `path`, `scenario`,
  `artifacts`, ...) is resolved, `..` components are rejected, symlinks are
  resolved (a link that resolves outside the roots is rejected too), and the
  result must live under `RAYDO_ALLOWED_ROOTS` (default: cwd + artifacts dir;
  `register-mcp.sh` sets it to `$HOME`). Violations return `UNSAFE_PATH`; see
  §1 for how to fix it.
* **Argument limits.** String arguments are capped
  (`RAYDO_MCP_MAX_REQUEST_BYTES` bounds the whole frame), arrays/objects are
  bounded, nesting is bounded.
* **Resource limits.** Wall-clock, output size, concurrency and memory budgets
  are enforced; timed-out or cancelled children are killed as a process group.
* **Host memory admission.** Before starting an ART guest, Raydo compares
  `MemAvailable` (`/proc/meminfo`) with the session's memory budget
  (`RAYDO_ART_MEM_MAX`, default 2 GiB): if admitting it would leave the host
  under 10% of `MemTotal`, the launch fails fast with `HOST_MEMORY_LOW`
  (retryable, `error.details` names the measured `MemAvailable`, `MemTotal` and
  the requested budget). There is **no queue and no session-count limit** —
  free memory and call again. Each session still runs in its own cgroup with the
  `RAYDO_ART_MEM_MAX` ceiling. `RAYDO_MEMORY_GUARD=off` disables only the
  admission check.
* **stdout discipline.** Only protocol frames are written to stdout; all logs
  and diagnostics go to stderr.

---

## 6. Tests and manual use

```bash
# protocol + dispatcher + cancellation + concurrency (in-process over pipes)
cargo test -p raydo-mcp

# lint
cargo clippy -p raydo-mcp --all-targets -- -D warnings

# manual smoke test (bash + the server, no jq/python)
cargo build -p raydo-mcp
cargo build --release -p raydo-cli
crates/raydo-mcp/tests/smoke.sh

# printable transcript
crates/raydo-mcp/tests/transcript.sh

# server overhead vs the bare CLI (p50/p95 over N inspect calls)
crates/raydo-mcp/tests/bench-overhead.sh 50
```

Test fixtures `tests/fixtures/sleep.sh` and `tests/fixtures/lockcheck.sh` are
tiny `raydo` doubles used to prove cancellation kills a long-running child and
that the concurrency gate serialises calls; they are not part of the product.

---

## 7. Current limitations

* `raydo-mcp` exposes what the `raydo` binary implements today. Everything else is
  honestly labelled `unsupported` — never a pass.
* The capability probe parses the clap `--help` listing; if the CLI changes its
  help layout, call the `raydo_capabilities` tool with `refresh: true` after a
  rebuild. A future CLI could expose a machine-readable `--commands` list.
* MCP `resources` and `prompts` are advertised, but only for the agent guide
  (`raydo://guide…`, `verify_android_flow`); artifacts are still returned as
  tool-result content, not as resources.
* No HTTP/SSE transport (stdio only).

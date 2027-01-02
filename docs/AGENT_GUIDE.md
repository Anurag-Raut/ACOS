# Raydo agent guide

Raydo runs real Android apps on Google's ART (API 34, x86_64) inside an
unprivileged `bwrap` sandbox and reports what happened: a launch ladder, a live
UI tree, frames, logs, and an evidence-backed verdict. Agents are the only
users. `raydo_help` returns a short skeleton; `{"topic": ...}` returns one
section and `{"topic": "all"}` writes `guide_path`.

<!-- topic:overview -->

Three rules decide everything:

* `status: "pass"` — the engine **ran** the thing and the check held. Only a
  pass with its evidence files present counts.
* `status: "fail"` — the app ran and a check did **not** hold. Fix the app or
  the expectation.
* `status: "unsupported"` / `"blocked"` — the engine or the host cannot do it
  right now. Never a pass, never a reason to rewrite the app to hide the gap.

**Branch on `error.code`, never on `error.message`.** Every envelope has `ok`,
`status`, `backend`, `fidelity`, `capabilities_used`, `metrics`; a non-pass
status always carries `error.code`, `error.hint`, `error.retryable` and optional
`error.details`.

## The loop, in ten lines

```
doctor -> inspect -> launch -> observe_tree -> tap/text/key/swipe -> logs -> verify -> reset -> destroy
```

1. `raydo_doctor` — host preflight; fix every failing check's `fix:` first.
2. `raydo_inspect {"apk": ...}` — static: package, launcher, SDK, DEX/native/splits.
3. `raydo_launch {"apk": ...}` — boot it (**absolute** paths; accepts splits/`.apks`), read
   `reached_stage`; the first non-ok rung carries the blocker. The launch reply
   is compact (`tree_path` = full tree). Idle sessions expire after 600 s.
4. `raydo_observe_tree` — text/desc and interactive nodes with
   `id`/`bounds`/`clickable`; long lists page with `cursor`.
5. `raydo_tap` / `raydo_text` / `raydo_key` / `raydo_swipe` — then re-observe.
6. `raydo_logs` — the app's own words; `launched`/`stage_reached` included.
7. `raydo_verify {"apk","scenario"}` — the verdict and its artifacts are the
   product; `"engine": "art"` for anything with `animations: off`.
8. Read `verdict.json` + `steps/NN-*.json` on a non-pass; never guess.
9. `raydo_reset {"scope": "task"}` keeps app data; `"app"` clears it.
10. `raydo_destroy` — idempotent; sessions also die with the server.

## Topics

`raydo_help {"topic": "<name>"}` returns one section; `"all"` names `guide_path`.

* `overview` — this page: the rules, the loop, the topic list.
* `mcp` — every MCP tool: arguments, an example call, what it returns.
* `workflow` — the loop step by step, plus screenshot / type / find / prove-a-
  flow recipes.
* `cli` — every `raydo` command with a runnable example.
* `scenarios` — writing a YAML scenario: steps, selectors, settle rules.
* `errors` — error code → what to do next.
* `limits` — what this build cannot do (ABI, rotation/environment limits, RN/Flutter, paths).
* `all` — the complete guide in one reply (largest; ask for a section when you
  can).

Call `raydo_help {"topic": "workflow"}` next before running an app.

<!-- /topic:overview -->

<!-- topic:workflow -->
## Recipes (answer these first)

**Take a screenshot.** Pass `"screenshot": true` to `raydo_observe_tree` on a live
session: `raydo_observe_tree {"screenshot": true}` captures a lossless PNG of the
bound frame under `<artifacts_dir>/screenshots/<verb>-<frame_seq>.png` (appending
`-1`, `-2`, … instead of overwriting if that filename already exists) and
returns `screenshot.path` plus an inline preview — or `NO_FRESH_FRAME` when the
frame carries no pixels. Alternatives: (a) a
`capture: {name: shot, format: png, fresh: true}` step in an `raydo_verify`
scenario (`frames/<seq>.png`), or (b) on the CLI against a live daemon session,
`raydo observe --screenshot out/shot.png --json`.

**Record the screen.** Use `raydo_record` on a live session: `{"action":"start"}`
(or `{"action":"start","format":"apng"|"mp4","max_fps":10,"scale":0.5}`) returns
a `recording_id`; run the interaction; `{"action":"stop"}` finalises and returns
`paths` (`dir`, `frames_dir`, `manifest`, plus `apng`/`mp4` when requested) and
`{frames, dropped, duration_ms, fps, variable_frame_rate: true, stop_reason}`.
The recording consumes the off-path live-view stream, so it never perturbs
`frame_seq`, settle or the idle cost of an unrecorded session. Every recording
writes timestamped PNG frames and `manifest.json` (ordered `frame_seq`,
`monotonic_ms`, `wall_ms`, `width`, `height`) under
`<session artifacts>/recordings/`; `format: apng` adds a pure-Rust APNG, and
`format: mp4` adds a variable-frame-rate H.264 MP4 through `ffmpeg` when it is
on `PATH` (absent ffmpeg is `UNSUPPORTED_BACKEND` naming ffmpeg; frames and APNG
still work). Only one recording runs per session (a second `start` is
`INVALID_ARGUMENT`); `max_duration_ms`, `max_frames` and `max_bytes` stop
automatically and report `stop_reason`, with hard caps of 120000 ms, 3600
frames and 256 MiB (larger values are `INVALID_ARGUMENT`). APNG requires one
frame size; a size change (for example a `FLAG_SECURE` placeholder or rotation)
is an honest structured error while the PNG frames and manifest are kept (use
`frames` or `mp4` for such recordings). `dropped` counts observed C1 buffer
gaps between recorded frames; drops after the last received frame are not
observable from the stream. A scenario `record: stop` reports its `frames` and
`duration_ms` in the step evidence, fails on zero frames, and supports
`expect: {min_frames: N, min_duration_ms: M}` alongside a JSON subset (so the
scenario can prove the recording covered the interaction). Frames are never
duplicated or padded to fake an fps. CLI:
`raydo session record start|stop|status [--session ID] [--format frames|apng|mp4]
[--max-fps 10] [--scale 0.5] --json`; scenario steps:
`record: {action: start, ...}` and `record: {action: stop}`.

**Background the app and return.** Attach the guest launcher at launch with
`services: [{"id": "system.launcher", "profile": "real"}]` (CLI
`--service system.launcher:real`). Sending HOME (`raydo_key {"code": "home"}` /
`key: {key: home}`) pauses and stops the app (`onPause`, `onStop`) and brings the
launcher to the foreground; returning by launching the app from the launcher
(for example tapping its row) or relaunching the task restarts and resumes the
same task (`onRestart`, `onResume`). Without `system.launcher:real`, HOME returns
`UNSUPPORTED_ANDROID_API` with `HOME_UNAVAILABLE`; APP_SWITCH/recents (187) is
`UNSUPPORTED_ANDROID_API` (`recents not implemented`).

**Screenshot paths.** `screenshot: true` writes under the session's artifacts
and inlines a preview. `screenshot: "<path>"` writes the PNG to that path (inside
the session's artifacts, an allowed workspace root, or the OS temp directory)
and returns only the path metadata (`screenshot.path`, `bytes`, `md5`,
`frame_seq`, geometry) with no inline image; one level of surrounding literal
quotes is stripped (and unbalanced quotes are refused).

**Type into a field.** Observe the tree, tap the field (`raydo_tap {"id": ...}`
or `{"text": ...}`), type with `raydo_text {"text": "Ada"}`, then observe again to
read the value. Text goes to the *focused* editor through the real
`InputConnection`. When the tree names no focused field and every delivered key
event was acknowledged `finishInputEvent(handled) = false`, `raydo_text` (and a
scenario `type:` step) fails `INPUT_NOT_HANDLED` with `details.acks`, the focused
node (null) and a hint to tap the field first - never a `status: pass` with
nothing typed. `ELEMENT_NOT_FOUND` with `details.kind = NoFocusedEditor` on the
frozen Rust VM means the tap did not land on an editable field. If `raydo_text`
answers `UNSUPPORTED_BACKEND` on a live session, the same interaction as a
scenario `type:` step runs through `raydo_verify` and does work.

**Find a control by `content_desc`.** `raydo_observe_tree` returns `text` **and**
`content_desc` per node; icon buttons usually carry their name only in
`content_desc` (for example `Search the dictionary`). Select it in a
scenario with `selector: {content_desc: {contains: Search}}`, or hand the label
to `raydo_tap {"text": ...}` (text or content-desc), or tap the centre of the
node's `bounds` with `x`/`y`. Never read a coordinate off a PNG: PNG space is
offset by `frame.display_origin`.

**Prove a flow.** Put the interaction in a YAML scenario (`topic: "scenarios"`)
and run `raydo_verify` (real ART by default). The pass counts only with its
evidence on disk: `verdict.json`, `steps/NN-*.json` and the referenced frames —
and `expect_change: true` on the taps whose point is to change the screen is
what makes the pass mean something.

**Run instrumented tests.** `raydo test` installs the app APK and its androidTest
APK in a fresh Session and runs the runner through the stock framework:
`raydo test --json --app fixtures/build/apps/testlab.apk --test fixtures/build/apps/testlab-android-test.apk --artifacts out/testlab --timeout 240 -e class dev.acos.fixtures.testlab.UiAutomationTest`.
It reports one record per test, the counts, the outcome and the raw
`am instrument -w -r` text; a crash, a time limit, zero tests or a missing
result is never a pass. Use `-e class <class>[#<method>]` to select tests and
`--extra-apk` to install helper APKs. UiAutomation, UiAutomator,
`GrantPermissionRule`, Espresso, ActivityScenario and Compose `ui-test` work
(see `docs/ADB.md`); unimplemented UiAutomation methods fail with
`UNSUPPORTED_ANDROID_API` instead of returning a fake result. The Compose
fixture builds with `tools/build/build-compose-instrumented.sh`. `UiDevice.pressHome`
needs the guest launcher: pass `--service system.launcher:real`.

**Launch arguments.** Paths must be **absolute**: the server's cwd is not your
shell's, and a relative path is `INVALID_ARGUMENT` with
`details.resolved_path`. Each launch rung carries `ms`, and `raydo_launch` gives
every fresh launch its own unique `artifacts_dir` plus attached `modules`
list (step replies carry compact `modules_summary: {attached, total}`; call
`raydo_services` when you need the full catalog). Plain
`raydo_launch {"apk": "..."}` boots React Native APKs natively on ART (`"rn"`,
`"native"` and `"flutter"` are legacy-only; ART ignores them and adds a
`…_FLAG_UNNECESSARY_ON_ART` warning). Pass `"label": "..."` and, if you will park the session, `"idle_ttl_s": N`:
the server destroys its own sessions after the idle TTL (default 600 s,
`RAYDO_SESSION_IDLE_TTL_S`) and the next call on an expired one returns
`SESSION_NOT_FOUND` with `details.reason=idle_ttl_expired` and the TTL.

**Assert, do not eyeball.** `assert_text` (optionally with `bounds`),
`assert_visible` / `assert_not_visible` (collapsed content stays in the tree with
`visible: false`, so assert visibility, never presence) and `assert_log` turn a
visual claim into a machine check with a diff.
A step settles on the screen its action produced; a change the app makes **later** (a delayed post, a worker thread, a timer) may land after the step settled. Check such an effect with `assert_text` + `timeout_ms` (a real wait), not with the action step's result.

## The loop

```
doctor -> inspect -> launch -> observe_tree -> tap/text/key/swipe -> logs -> files -> verify -> reset -> destroy
```

1. **Preflight the host.** `raydo doctor --json` (CLI) or `raydo_doctor` (MCP).
   It checks the Android SDK, `d8`, `android.jar`, the JDK, the workspace
   helper, the signing keystore, the boot-classpath cache and host memory, and
   every failing check carries a `fix:` line. Fix those first: without them a
   later failure is a host problem wearing an app's clothes.
2. **Know the APK before running it.** `raydo_inspect` / `raydo inspect <apk>`
   is static only (package, launcher activity, min/target SDK, DEX and native
   inventory). It never executes the app and is never proof of runtime
   behaviour. It also cross-checks the **native libraries the app asks for**
   against the ones the APK ships: `result.native_lib_check.warnings` lists
   `{"code": "NATIVE_LIB_MISSING", "lib": "libworklets.so", "abi": "x86_64",
   "source": "elf-needed"|"dex-load-library", "referenced_by": [...]}` for every
   library named by a bundled library's `DT_NEEDED` or by a
   `System.loadLibrary`/`SoLoader.loadLibrary` call site in the DEX that has no
   `lib/<abi>/` entry. Platform libraries (`libc.so`, `libm.so`, …) are never
   warnings, and a healthy APK answers `warnings: []` — so a non-empty list is a
   **hint**, not the cause: it says "this library is referenced and absent", not
   "this is why the app misbehaves". Treat it as the first thing to check before
   debugging the UI, then confirm at runtime.
3. **Run it.** `raydo_launch {"apk": "..."}` (MCP, session persists) or
   `raydo launch <apk> --engine art --json`. **The MCP session tools always run
   real ART** (the server starts its own private `raydo serve --engine art`
   daemon); the `raydo` CLI's own default route is the frozen Rust VM, so pass
   `--engine art` there. Read the ladder:
   `apk_parsed -> process_booted -> bind_application -> application_on_create ->
   client_transaction -> activity_on_create -> on_resume -> first_frame`.
   `reached_stage` is the honest answer to "how far did it get"; the first
   rung that is not `ok` carries the blocker. **A launch that gets a window but
   never mounts the app's own content is `blocked` with
   `error.code = PLACEHOLDER_CONTENT`**, never `pass`/`first_frame`: the reply's
   `result.content` says `{"mounted": false, "reason": "placeholder-content"}`,
   `stage_reached` is `window`, and `error.details.log_hint` quotes the one guest
   log line that explains it (an `UnsatisfiedLinkError`, a `SoLoader` line, a
   `couldn't find` line, else the first `E` line; if the log says nothing the
   hint says so instead of guessing). The usual cause is a native library the
   APK references and does not ship — `raydo_inspect`'s
   `native_lib_check.warnings` names it statically. Do not retry the same APK
   with a longer timeout; it is the packaging.
4. **Observe before acting.** `raydo_observe_tree` returns nodes with
   `resource_id`, `text`, `content_desc`, `class`, `bounds`, `virtual`,
   `webview`, `clickable/enabled/focused/scrollable`. `virtual: true` marks a
   node from a WebView's page (`AccessibilityNodeProvider` virtual node), not an
   Android View; Android `View` nodes omit `virtual`. `webview: true` marks the
   Android View hosting a WebView (including subclasses); other nodes omit it.
   Interactive nodes (`clickable`,
   `long_clickable`, `scrollable`) stay in the compact tree even with no text
   of their own; an unlabeled clickable or long-clickable container takes the
   label of its first labelled descendant whose bounds it contains and that
   label does not appear twice. A purely scrollable container never takes a
   descendant label, so list headers stay visible, and absorbing a label never
   drops that node's visible child rows. Use those bounds
   and ids for the next step. `max_nodes` caps the visible compact nodes after filtering (so
   `max_nodes: 1` returns the first visible node, never zero because of
   structural wrappers); `tree.complete` is `false` and `tree.truncated_by` is
   `"max_nodes"` when the cap omitted visible nodes, or `"guest"` when the guest
   probe itself truncated. An incomplete (or truncated-to-zero) compact tree
   never proves a node is absent; a complete empty compact tree is a valid
   canvas/icon-only screen. Nodes fully covered by a later-drawn opaque sibling
   subtree are omitted from the compact tree and selectors, and counted in
   `tree.occluded_hidden` (the raw occluded node count, including when
   `include_occluded: true`); `include_occluded: true` returns them flagged
   `occluded: true`. Each window's nodes carry its `window` label; a
   dialog or React Native `Modal` appears only under its own dialog window,
   never also duplicated under `main`. The full untruncated tree is always
   written to `tree_path` (even when `max_nodes` caps the inline result); an
   out-of-range `cursor` reports `cursor_out_of_range: true` with `returned: 0`
   and still keeps `tree_path`. Before the app has a window the reply is
   `unsupported` with `details.reason = "not_ready"` — never an empty tree.
5. **Act.** `raydo_tap {"text": "Increment"}` (preferred),
   `raydo_tap {"content_desc": "Search the dictionary"}`,
   `raydo_tap {"id": "inc"}`, `raydo_tap {"x":.., "y":..}`,
   `raydo_key {"code": "back"}`, `raydo_text {"text": "hello"}` (types into the
   focused editor — the same guest `type_text` command a scenario `type` step
   sends), `raydo_swipe {"from":{"x":x1,"y":y1}, "to":{"x":x2,"y":y2}}`,
   `raydo_action {"action":{"kind":"long_press","x":..,"y":..,"duration_ms":..}}`
   (or a `selector`; the pointer is held for `duration_ms`, default 600 ms).
   `raydo_text`, `raydo_swipe`, `raydo_key` and `raydo_tap` all accept `settle`
   (`strict`|`content`|`fast`) and `settle_timeout_ms`; the scenario `capture`
   and shortcut steps take the same rule, and the CLI exposes `--settle` on
   `raydo session tap|text|swipe|key|long-press`. `text` names a node the
   way the platform does — its text, else its content description — so a React
   Native pressable (`accessibilityLabel`, e.g. a bottom tab) is reachable by the
   label you read on screen. `content_desc` and `id` are the *explicit* fields:
   use them when the label lives in a content description while the node's text
   is something else (an RN `TextInput` whose text is its placeholder), or simply
   when you want the model to be exact. A selector that matches **several** nodes
   the user can see is refused (`AMBIGUOUS_SELECTOR`, `error.details.candidates`
   lists every match with id/text/content_desc/bounds) — narrow it with
   `content_desc`/`id`/`bounds`, or pass `index`; nothing is tapped on a guess.
   A node that is not visible to the user is never tapped: `ELEMENT_OFFSCREEN`
   names its bounds. **The reply already says what changed** (FB3): `changes`
   carries the settled tree diff as a bounded summary — true `counts`,
   `screen_replaced` when most of the screen changed, and at most 20 entries per
   list (each with `id`, `text`, `content_desc`, `class`, `bounds`; a changed
   node also lists the `fields` that changed, old → new), plus the current
   `activity` and the `focused` node. A normal step is one call, not
   tap-then-observe; call `raydo_observe_tree` only when you need the whole tree
   or bounds you have not seen (`diff: "full"` restores the complete diff,
   `diff: false` omits it).
   `state_changed: false` with `accepted: true` means the event was delivered
   but the screen did not change — read the in-band `note` and `changes`.

   **Scrolling a list (REL3S).** The ART engine publishes a real gesture, not a
   jump: `DOWN`, one `MOVE` every ~16 ms (the display refresh cadence) with real
   event timestamps, then `UP`, on the same input channel a tap uses. The app's
   own `VelocityTracker`/`OverScroller` therefore decide the fling, so a
   `ListView`/`RecyclerView`/RN `FlatList` scrolls exactly as it does on a phone.
   Three ways to name the gesture:

   ```
   raydo_swipe {"from": {"x": 300, "y": 1100}, "to": {"x": 300, "y": 400},
               "duration_ms": 300, "fling": true}
   raydo_swipe {"direction": "up", "distance": 900, "duration_ms": 300}
   raydo_swipe {"direction": "up", "fling": true, "until": {"text": "Row 80"}}
   ```

   `direction` (`up`/`down`/`left`/`right`) gestures across the display centre;
   `up` moves the finger up, which scrolls the content up and brings later rows
   into view. `duration_ms` defaults to 400 (120 with `fling: true`); a slow
   drag follows the finger, a fling coasts on the list's own physics.

   **`hold_ms` drives a drag.** `raydo_swipe` and a scenario `swipe` accept
   `hold_ms` (default 0; CLI `raydo swipe --hold-ms` and
   `raydo session swipe --hold-ms`): the pointer goes DOWN at `from`, stays
   there for `hold_ms` milliseconds, then moves to `to` and lifts. A long hold
   lets the app's own long-press handler call `View.startDragAndDrop`; Raydo
   answers `IWindowSession.performDrag` with a real token, dispatches
   `ACTION_DRAG_STARTED`/`LOCATION`/`ENTERED`/`EXITED`/`DROP`/`ENDED` through
   `IWindow.dispatchDragEvent`, moves the drag with the held touch stream, and
   shows the drag shadow surface in frames while the drag is live. A drop
   calls `reportDropResult`; `cancelDragAndDrop`, `updateDragShadow` and a
   touch cancel end or update the drag. `DRAG_FLAG_GLOBAL` across apps stays
   `UNSUPPORTED_ANDROID_API` and the drag stays in the source window.

   **`until` is `scroll_until`.** With a selector, the call repeats the swipe
   (bounded by `max_attempts`, default 6, 10 with `fling`) and after **every**
   swipe takes a fresh **settled** traversal and looks for the node. `until.found`
   is only ever reported from such a traversal (`until.attempts`,
   `until.frame_seq` name it). **Two consumed swipes that move nothing end the
   search** (REL3H2): when the settled tree before and after two *consumed*
   gestures in a row is identical, the list has reached its end and the call
   fails with `END_OF_LIST` (`error.details.end_of_list: true`, `attempts`,
   `max_attempts`, `unchanged_gestures`, `last_tree_texts`) instead of spending
   the remaining attempts. One unchanged gesture is deliberately not enough: a
   list that is still loading is unchanged for a gesture too. **A swipe the app
   did not consume** (`finishInputEvent(handled) = false`, or a settle with
   `reason: unhandled_input`) moved nothing because it missed the scroller — that
   is `ELEMENT_NOT_FOUND` with the hint "gesture not consumed (swipe missed the
   scroller?)", never `END_OF_LIST`. Otherwise a node that never appears fails
   with `ELEMENT_NOT_FOUND`, `error.details.attempts`,
   `error.details.max_attempts` and `error.details.last_tree_texts` (what the
   list actually showed at the end) — never a pass, and never a guess from a
   cached tree. `until` requires the
   strict settle; `settle: fast`/`content` is refused because neither can prove a
   settled observation.

   `handled` works per event: a scrolling gesture reports
   `handled_evidence.published` equal to `acked` (a 300 ms swipe is ~20 events,
   not 2) and `unhandled` lists any event the window dropped — e.g. a gesture
   that lands on a non-scrollable view. `state_changed` compares the frame/tree
   before and after: `strict` requires changed pixels **and** a changed full
   tree signature; `content` compares only the content signature (animated
   bounds/pixels are ignored); `fast` reports the guest's tree-change verdict.
   A missing pre-action baseline never claims a change, so a swipe that changes
   nothing reports `state_changed: false`.

   **The same two steps in a scenario (REL3S).** A scenario scrolls with the
   same gesture and the same search:

   ```yaml
   - swipe: {direction: up, distance: 900, duration_ms: 300, fling: true}
   - scroll_until: {selector: {text: {exact: "Row 80"}}, fling: true, max_attempts: 12}
   - tap: {selector: {text: {exact: "Row 80"}}}
   ```

   `swipe` takes `from`/`to` points or `direction` (+ `distance`), `duration_ms`,
   `hold_ms`, `fling`, the per-step `settle`/`settle_timeout_ms` rules and SE1's
   `expect_change`. `long_press` takes `selector` or `x`+`y`, `duration_ms`
   (default 600), the same `settle`/`settle_timeout_ms` rules and
   `expect_change`/`expect_handled`; the pointer stays down for `duration_ms`
   before lifting. `scroll_until` takes the same geometry plus the `selector`
   to find and `max_attempts` (1..50); it always runs strict. Both report REL3E's
   `input` block (`handled`, `handled_evidence`, `target`), and `scroll_until`
   also reports `input.until {selector, found, end_of_list, attempts, frame_seq}`;
   a miss fails the step with `ELEMENT_NOT_FOUND` (every attempt used, or the
   swipe was not consumed) or `END_OF_LIST` (two consumed swipes moved nothing:
   the list ended) plus `details.attempts` / `details.last_tree_texts`. The next
   `assert_*` binds to the swipe/search's own settled frame.
   Identity rule, compared fields and the 40-entry cap: `docs/MCP.md` §1c.
   **`handled` is the app's own answer, and it is the one you branch on.**
   Every `raydo_tap`/`raydo_key`/`raydo_text`/`raydo_swipe` reply (and every
   scenario `tap`/`type`/`key`/`back` step JSON, under `input`) carries
   `handled`: the bit the app window passed to Android's
   `InputEventReceiver.finishInputEvent(handled)`. It is the framework's
   verdict, not a guess from pixels:

   - `handled: false` — **nothing in the app consumed the input.** A tap on a
     label whose row is not pressable (the switch beside it is) is exactly this:
     `state_changed: false` is then the correct, expected outcome, not a broken
     tap. The same reply's `target` names what happened: `target.node` is the
     node the selector resolved to, `target.hit.node` is what the injected point
     actually hit (its `class`, `text`/`content_desc`, `bounds`, `clickable`),
     `target.hit.consumer` is the nearest clickable ancestor-or-self (`null`
     when there is none), and `target.hit.suggest` is the nearest clickable node
     off that branch — the switch, the row's pressable, the button. A
     `handled_hint` spells it out: *"nothing tappable there … tap the nearest
     clickable android.widget.Switch … instead"*.
   - `handled: true` + `state_changed: false` — the app **did** consume it and
     the settled frame still shows no change: the handler may be asynchronous,
     or the control already had that state. `handled_hint` says so. Assert on
     the state you expect rather than expecting a change.
   - `handled: true` + `state_changed: true` — the press was consumed and the
     screen changed; `changes` says what.
   - `handled: null` — the guest did not ack every event
     (`handled_evidence.acked` < `published`): **unknown**, never reported as
     "not handled". `handled_evidence` always travels with the boolean
     (`source`, `published`, `acked`, `unhandled` seqs).
   - `handled: true` + `handled_evidence.source: "host_window_removed"` — the
     window the input was delivered to was removed during the step (a dialog
     dismissed by `back`). Its `InputEventReceiver` is disposed before it can
     finish the event, so the host's removal is the proof and it outranks an
     all-unhandled ack set (`source` is then `host_window_removed`, never
     `guest`, and the step carries no `INPUT_UNHANDLED` warning). `source` is
     `guest` when an ack answered, `none` when nothing was delivered.

   Two consequences worth knowing. (a) `state_changed` is evidence about the
   screen; `handled` is evidence about the app. An agent that only reads
   `state_changed` cannot tell "nothing tappable there" from "handled, nothing
   changed" — read `handled` first. (b) The hit-test in `target.hit` is
   computed from the tree the tap resolved against (visible rects, deepest
   node first); it tells you *what is there*. `handled` tells you *whether the
   app took it*. When they disagree (`hit.clickable: true`, `handled: false`)
   the control was hit but refused the press — disabled, or a parent
   intercepted it.
6. **Read the app's own words.** `raydo_logs` returns the guest log buffer and
   also `launched` / `stage_reached`, so an empty buffer is only clean if the
   app actually reached `onCreate`. The **default view is `min_priority: "W"`
   plus the app's own package** (records at warning or above, plus anything that
   names the app), which keeps SoLoader/framework noise out of the reply. The
   full buffer stays in `logs/logcat.txt` (a live reply names `log_path`),
   `"all": true` or `min_priority: "V"` returns all of it, and `tag` narrows
   further. If the guest died (including an app crash), `raydo_logs` still
   succeeds with `live: false`: it serves the persisted `logs/logcat.txt` and
   the `session-exit.json` crash record in `crash` (`exception`, `message`,
   `stack`, `root_cause`); `raydo_status` also reports `live: false`. Missing,
   unreadable or invalid persisted log evidence is a structured
   `ARTIFACTS_INVALID` diagnostic (`details.reason` is `logcat_missing`,
   `logcat_unreadable` or `logcat_invalid`), never an empty-success buffer.
   `reset` clears the previous guest's persisted log dump and logcat so the
   replacement guest cannot inherit stale log lines.
7. **Prove the flow.** `raydo_verify {"apk": ..., "scenario": ...}` (or
   `raydo verify <scenario.yaml> --artifacts out/<name>`) runs a YAML scenario and
   writes `verdict.json`, per-step JSON and the frames. The tool runs **real
   ART by default** (`engine: "art"`); pass `"engine": "rust-vm"` only to
   reproduce the frozen Rust VM, and the reply's `fidelity` then says
   `native-runtime`. With `required_fidelity: "art-reference"` a non-ART run is
   refused as `UNSUPPORTED_BACKEND` (achieved fidelity does not satisfy), never
   passed. A pass is valid only when its evidence exists on disk.
8. **Clean up.** `raydo_reset {"scope": "app"}` (relaunch in a fresh guest with
   an empty app-data directory) and `raydo_destroy` (idempotent). Sessions also
   die with the `raydo-mcp` process.

### Recipe: type into a search field

A live session can type — the same path a scenario `type` step uses — so a
search flow no longer has to become a scenario. In four calls:

```
1. raydo_observe_tree                      # read the field's name from the tree
2. raydo_tap {"content_desc": "Search the dictionary"}
3. raydo_text {"text": "kayou"}
4. raydo_observe_tree                      # the query is in the field, results below
```

* **Pick the field by `content_desc`, not by `text`.** A React Native
  `TextInput` reports its *placeholder* as `text` (AOSP's accessibility mapping
  takes the hint when the field is empty) and keeps the accessibility label in
  `content_desc`. So `raydo_tap {"text": "Search the dictionary"}` is
  `ELEMENT_NOT_FOUND` while `raydo_tap {"content_desc": "..."}` hits the field —
  the same value works in a scenario selector.
* **Tap first, then type.** Typing goes to the focused editor. The tap's
  `accepted: true` + `state_changed: true` is the delivery evidence; the next
  tree's `focused: true` on the field node is the focus evidence.
* **No class check is needed.** RN inputs are obfuscated subclasses
  (`Z4.g`), not `android.widget.EditText`; `raydo_text` does not care what the
  class is called — it sends the guest's `type_text` command and judges the
  settled result, exactly like `type:` in YAML.
* **No focus means no pass.** When the tree names no focused field and every
  delivered key event was acknowledged `finishInputEvent(handled) = false`, the
  call fails `INPUT_NOT_HANDLED` (`details.reason: "no_focused_field"`,
  `details.acks`, `details.focused_node`, and a hint to tap the field first; a
  focused non-editable view is reported with `details.no_focused_editor: true`).
  An empty `text` is `INVALID_ARGUMENT`. Partially handled key events (or a
  complete handled set) keep their measured result.
* **The tree proves it.** After `raydo_text {"text": "kayou"}` on RefApp, the next
  tree carries `kayou` in the field and the result list (`19 results`, `歌謡`,
  `かよう`, ...). Assert on those texts (or in a scenario with
  `assert_text`) — never on the call's `status` alone.
* **The reply names the field, and masks unless it is known to be plain.**
  `raydo_text`'s `result.target.node` is the focused field the input went to, as
  the tree shows it. The typed text is echoed (`target.text`) only when that
  field is focused and is not a password. Otherwise the reply carries
  `target.text_masked: true`, `target.chars` (the honest count), `target.text:
  "*"` and a `reason`: a focused password field, `mask: true`, or an
  **unknown target** (the tree names no focused field; nothing is guessed, and no
  other field is ever reported in its place). If no focused field exists and
  every key ack is unhandled, the call is an `INPUT_NOT_HANDLED` error instead
  of a pass (see the recipe above). Masking only hides the echo: the tree still
  shows what the app displays, so prove typing with the next `raydo_observe_tree`,
  not with the reply.
* **Replace a field with `clear: true`; keep a secret in a file.**
  `raydo_text {"clear": true}` selects the focused field's whole text and deletes
  it through the InputConnection before any `text` (so `text` is optional); a
  non-editable target fails `INPUT_NOT_HANDLED` instead of pretending it
  cleared. `raydo_text {"from_file": "/abs/secret.txt"}` reads UTF-8 from a file
  under `RAYDO_ALLOWED_ROOTS`. Its contents are never echoed in the reply, the
  logs or the artifacts: the reply's target carries only `masked: true`,
  `chars`, and no tree diff, and an oversized or non-file path is
  `INVALID_ARGUMENT`/`UNSAFE_PATH`. One trailing newline is stripped (`\n` or
  `\r\n`), so a file written by `echo secret > file` types the line without the
  newline. `raydo_action` with `kind: "type"` accepts the same `clear` and
  `from_file` arguments.

### Recipe: see a code change in the running app (`reload`)

After a build, put the new APK into the live session. Do not launch it again:

```
raydo session reload --session s_cli --apk app/build/outputs/apk/debug/app-debug.apk --json
raydo_service_ctl {"module": "app", "op": "reload", "args": {"apk": "fixtures/build/apps/hot-reload-body.apk"}}
```

Read `mode` in the reply:

| `mode` | What it means |
|---|---|
| `swapped` | The same process runs the new code and resources. Static fields, saved instance state and app data stay. The visible activity is recreated. |
| `app_restarted` | The process could not take the change; `reason` says why. The app starts again with the new APK and the old app data. Its last activity opens again if it is exported. |
| `no_change` | The code and the files of the two APKs are equal. |

* **Swapped:** changed method bodies, added methods, fields and classes, changed
  strings, layouts and assets. Java, Kotlin and Compose apps work the same way.
* **Restarted:** a changed manifest or native library, and for a class that is
  already loaded: a removed member, new modifiers, another superclass, or a
  changed static initializer (also a new value of a constant). An app that is
  not `debuggable` always restarts.
* A swap does not run `Application.onCreate` or a static initializer again. State
  that the app does not save (a plain activity field, a `remember` value) is new,
  as after a rotation.
* Another package (`PACKAGE_MISMATCH`) or signer (`SIGNATURE_MISMATCH`) is
  refused with `INVALID_ARGUMENT`; `error.details.art_code` has the code and the
  app does not change. A session with split APKs cannot reload.
* **Limits:** a swap needs the app in the foreground; if another app or a system
  dialog is on top, the app restarts. The first swap makes the live process
  debuggable (ART's class redefinition); do not measure app speed after it. ART
  keeps each redefined class's DEX data; after 256 MiB, the next reload
  restarts the app. `Application.onCreate` and static initializers do not run
  again, and a Kotlin edit that removes a lambda removes a method, so the app
  restarts. The repository has no Compose fixture or scenario; the Compose app
  was checked by hand outside it. The opt-in Host Zygote (`RAYDO_ART_ZYGOTE=on`)
  was not tested. Flutter hot reload is not included; use Metro and
  `module: react_native` for React Native JavaScript.
* Scenario step: `service_ctl: {module: app, op: reload, args: {apk: …},
  expect: {mode: swapped}}` (example: `scenarios/hot-reload-body.yaml`).

### Recipe: seed app data (SharedPreferences, databases, files)

An app that only shows state built over time (a tally, a saved list, a database
row) is testable without an emulator `adb run-as`. `raydo_files` is confined to
the app's private data directory: `path` must start with `files/`,
`shared_prefs/`, `databases/`, `cache/` or `no_backup/`, and `..`, absolute
paths and symlinks are refused. `host_path` is an absolute path under
`RAYDO_ALLOWED_ROOTS`.

Seed **before the guest starts** with a scenario `launch.app_files`, so the
app's own first read sees the bytes:

```yaml
- launch:
    activity: dev.acos.fixtures.prefsseed/.MainActivity
    app_files:
      - path: shared_prefs/refapp_lookup_tally.xml
        host_path: fixtures/app-files/refapp_lookup_tally.xml
- assert_text: {selector: {id: tally}, text: {exact: "Tally: 7"}}
```

The same seed at launch through MCP:

```
raydo_launch {"apk": "/abs/prefs-seed.apk", "app_files": [{"path": "shared_prefs/refapp_lookup_tally.xml", "host_path": "/abs/refapp_lookup_tally.xml"}]}
```

On a **live** app, push and restart the task in one call; app data is kept, so
the new guest reads the new value:

```
raydo_files {"op": "push", "path": "shared_prefs/refapp_lookup_tally.xml", "host_path": "/abs/prefs.xml", "overwrite": true, "restart_task": true}
```

A push to `shared_prefs/` or `databases/` without `restart_task` returns
`live_cache_warning`: the running app's in-memory `SharedPreferencesImpl` or
SQLite connection/WAL will not observe the new bytes. Restart the task
(`raydo_reset {"scope": "task"}`, app data preserved) or repeat with
`restart_task: true`.

`pull` writes a host file and reports the `sha256` of the bytes written, so a
round trip is checkable; `ls` lists one data directory; `rm` removes one file or
empty directory; `read` returns `bytes` + `sha256` with UTF-8 text inline only
when it is at most 16 KiB (`content_omitted` says `too_large` or `not_utf8`
otherwise).

The Session's shared storage volume (`/storage/emulated/0`) has four shell-side
operations on the same tool. `path` is relative to the shared root, such as
`Download/report.txt`; `..`, absolute paths and symlinks are refused:

```
raydo_files {"op": "shared_put", "path": "Download/report.txt", "host_path": "/abs/report.txt"}
raydo_files {"op": "shared_ls", "path": "Download"}
raydo_files {"op": "shared_read", "path": "Download/report.txt"}
raydo_files {"op": "shared_rm", "path": "Download/report.txt"}
```

`shared_put` creates missing parent directories and needs `overwrite: true` to
replace an existing file. `shared_ls` accepts `.` or an empty path for the root.
`shared_read` returns `bytes`, `sha256` and inline UTF-8 text within the same
16 KiB cap. Shared replies carry `scope: "shared"` and `guest_path` under
`/storage/emulated/0`; an existing file without `overwrite: true` is
`INVALID_ARGUMENT`, and a missing path is `ELEMENT_NOT_FOUND`.

An app that uses `DownloadManager` gets the stock Android download provider: the
`system.downloads` module attaches by itself. The download needs `network: real`
(on by default for an app with the `INTERNET` permission). With the network off a
download waits, as on a phone in airplane mode. The stock provider refuses an
`http://` URL when the app does not allow cleartext traffic. `raydo_service_ctl
{"module": "system.downloads", "op": "status"}` lists the waiting and running
downloads. If the provider APK is missing, the launch reply says so: run
`tools/fetch/art-sysroot.sh` again.

<!-- /topic:workflow -->

<!-- topic:cli -->
## CLI reference (runnable examples)

```
raydo guide                                    # the agent guide (same text as MCP raydo_help)
raydo guide workflow                           # one topic: workflow|cli|scenarios|errors|limits|mcp
raydo guide all                                # the whole guide
raydo doctor --json                            # includes `gles`: angle-swiftshader | none
raydo inspect fixtures/build/apps/counter.apk --json
raydo inspect fixtures/build/apps/split-lab/base.apk fixtures/build/apps/split-lab/split_config.res.apk fixtures/build/apps/split-lab/split_config.x86_64.apk fixtures/build/apps/split-lab/split_feature.apk --json
raydo inspect fixtures/build/apps/split-lab/split-lab.apks --json
raydo launch fixtures/build/apps/counter.apk --engine art --json
raydo launch fixtures/build/apps/split-lab/base.apk fixtures/build/apps/split-lab/split_config.res.apk fixtures/build/apps/split-lab/split_config.x86_64.apk fixtures/build/apps/split-lab/split_feature.apk --engine art --json
raydo launch fixtures/build/apps/split-lab/split-lab.apks --engine art --json
raydo launch fixtures/build/apps/counter.apk --engine art --keep --json   # session survives in the daemon
raydo launch fixtures/build/apps/counter.apk --engine art --service feedback.vibrator:stub --json
raydo launch fixtures/build/apps/counter.apk --engine art --keep --label counter --device-name "Counter Lab" --json
raydo observe --tree --json                        # the daemon's live session
raydo observe --tree --apk fixtures/build/apps/counter.apk --json         # one-shot: launch then observe
raydo observe --screenshot out/counter.png --json
raydo tap --text Increment --json
raydo tap --id inc --json
raydo tap --content-desc "Search the dictionary" --json
raydo tap 100 400 --json
raydo key back --json
raydo swipe 540 1800 540 600 --duration-ms 300 --json
raydo scroll 540 1800 600 --json                   # x, from-y, to-y
raydo session tap --id inc --settle content --json
raydo session tap --text Continue --index 1 --json      # pick one of several visible matches
raydo session tap --bounds "[0,60][100,120]" --json     # exact screen bounds
raydo session text --text Ada --settle content --json
raydo session text --clear --json                       # clear the focused field
raydo session text --text "Ada" --clear --json          # replace the focused field
raydo session text --from-file secret.txt --json        # never echoed; reports chars + masked
raydo session swipe --direction up --distance 900 --settle content --json
raydo session swipe 540 1800 540 600 --settle content --json  # positional X1 Y1 X2 Y2
raydo session swipe 540 611 540 1163 --hold-ms 900 --duration-ms 320 --settle content --json
raydo session scroll --direction up --distance 900 --settle content --json
raydo session long-press --id longclick --duration-ms 700 --json
raydo session key back --settle content --json          # names or numeric codes (67 = DEL)
raydo session net offline --session s_cli --json
raydo session net status --session s_cli --json
raydo session net speed --session s_cli --preset edge --json
raydo session net speed --session s_cli --down-kbps 512 --up-kbps 256 --json
raydo type --text "Ada" --json                     # focused editor only
raydo logs --tag RaydoCounter --min-priority I --json
raydo session list --json
raydo session status --json
raydo session record start --session s_cli --format apng --json
raydo session record stop --session s_cli --json
raydo session files push shared_prefs/refapp_lookup_tally.xml --host-path fixtures/app-files/refapp_lookup_tally.xml --restart-task --json
raydo session files pull shared_prefs/refapp_lookup_tally.xml --host-path /abs/out/refapp.xml --json
raydo session files ls shared_prefs --json
raydo session files rm files/seed.bin --json
raydo session files shared-put Download/report.txt --host-path /abs/report.txt --json
raydo session files shared-ls Download --json
raydo session files shared-read Download/report.txt --json
raydo session files shared-rm Download/report.txt --json
raydo session reload --session s_cli --apk fixtures/build/apps/hot-reload-body.apk --json   # new build, same process
raydo session reset --json
raydo session destroy --json
raydo test --json --app fixtures/build/apps/testlab.apk --test fixtures/build/apps/testlab-android-test.apk --artifacts out/testlab --timeout 240 -e class dev.acos.fixtures.testlab.UiAutomationTest
raydo verify scenarios/counter.yaml --artifacts out/counter --json
raydo verify scenarios/counter.yaml --artifacts out/counter --overwrite --json  # replace a prior run's evidence
raydo verify scenarios/form-validation.yaml --engine art --json
raydo verify scenarios/split-lab.yaml --engine art --json
raydo verify scenarios/split-lab.yaml --split fixtures/build/apps/split-lab/split_config.alt_res.apk --engine art --json
raydo serve                                       # unix-socket session daemon; stop it when done
raydo serve --detach --json                       # new session, log in the runtime dir, prints pid + socket
raydo view                                        # local interactive browser hub (127.0.0.1 + token)
raydo view --once --json                          # list live view-registry sessions and exit
raydo frame-diff reference.png candidate.png --json
raydo parity --recorded hello-views --raydo-tree out/tree.json --json
raydo native-inventory fixtures/build/apps/hello-jni.apk --abi x86_64 --json -
raydo sandbox-probe --help
```

Notes that save a run:

* Top-level `observe/tap/key/swipe/logs/type` use a **running** daemon when one
  exists and otherwise fall back to a one-shot in-process session; `--apk`
  always launches a fresh one. `raydo session …` always talks to the daemon
  (auto-starting it). `RAYDO_NO_DAEMON=1` disables the daemon.
* **A daemon must survive a harness that kills the command's process group.**
  `raydo serve --detach` starts it in its own session, redirects its output to
  `<runtime-dir>/serve.log`, prints `pid` and `socket` (`--json` for an object)
  and exits. `raydo launch --keep` starts its daemon the same way and its reply
  carries `kept: true`, `daemon_pid` and `socket`. With no daemon running,
  `raydo observe --session …` answers `SESSION_NOT_FOUND` with
  `details.reason: "daemon_not_running"` and the socket path instead of a
  standalone `not_ready` tree.
* `raydo launch --engine art` uses real ART. Without `--engine art` the **CLI's**
  default route is the frozen Rust VM, which verifies far less. The **MCP**
  session tools are not like that: they run real ART by default (see Limits).
  Use `--engine art` on the CLI for anything you intend to trust. Passing
  multiple APKs, a `.apks`/`.xapk`/`.apkm` archive, or an APK folder to
  `raydo launch` selects `--engine art` automatically; `--engine rust-vm`
  refuses splits with `UNSUPPORTED_BACKEND`.
* `--stable-for <seconds>` / `raydo_launch {stable_for_ms}` waits after the first frame and fails `APP_CRASHED` if the app dies in that window (off by default). After the wait it reads the screen again, so `tree`, `frame` and `settle` describe the end of the wait; check `raydo session status` again before you report a pass.
* `--service id[:profile][,config]` attaches a service module to the session
  (repeatable; `core` is always attached first at `real`). It needs a session
  host, so use `--engine art` (or `--keep`); the bare in-process Rust VM has no
  service table and refuses with `UNSUPPORTED_BACKEND` instead of ignoring the
  flag. The launch reply's `modules[]` reports what was actually attached and
  its `fidelity` (`real`/`stub`/`scripted`/`off`); check it before trusting a
  result that depends on a module. Live sessions change the set with
  `raydo_services` (MCP).
* `reset` and `destroy` are daemon verbs: `raydo session reset|destroy`, or the
  MCP tools `raydo_reset` / `raydo_destroy`. There is no top-level `raydo reset`.
  `raydo session reset` defaults to `--scope task` (fresh guest process, app data
  preserved); pass `--scope app|data|all` to clear app data (`--keep-data` is an
  explicit alias for `--scope task`).
* `raydo run-dex <path> --main Main` executes a DEX `main` on the Rust
  interpreter: console-tier checks only, not UI evidence.
* `raydo guide [topic]` prints the agent guide from the same source as the MCP
  `raydo_help` tool (`docs/AGENT_GUIDE.md`); `raydo guide all` is the whole text.
  A CLI-only agent does not need the checkout to read the scenario schema.
* **Human output contract:** with `--json`, stdout is the JSON document and
  nothing else; the human summary (status line, warnings, the next action) goes
  to stderr. In text mode the human summary is stdout. Never parse text mode to
  get a verdict, and never mix the streams (`2>&1`) when the output is JSON.
* Every command takes `--json` and prints the same envelope the MCP tools
  return. So `raydo verify … --json > out.json 2>&1` is *not* JSON — send stderr
  elsewhere (`2>err.txt`).
* `raydo verify --artifacts <dir>` gives one run ownership of that directory. A
  non-empty dir written by another run is refused (`INVALID_ARGUMENT` naming the
  previous run id); use a fresh dir, or `--overwrite` to replace that evidence
  deliberately. Without `--artifacts` the run uses `out/<scenario stem>`, and a
  rerun there simply replaces the previous run (the fix -> rerun loop needs no flag).

<!-- /topic:cli -->

<!-- topic:scenarios -->
## Writing a scenario (`raydo verify`)

A scenario is YAML with `version: 1`. Minimal, runnable shape:

```yaml
version: 1
name: counter-increment
app: fixtures/build/apps/counter.apk
# Optional split APKs (or point `app:` at a `.apks`/`.xapk`/`.apkm` archive or APK directory):
# splits:
#   - fixtures/build/apps/split-lab/split_config.res.apk
#   - fixtures/build/apps/split-lab/split_config.x86_64.apk
#   - fixtures/build/apps/split-lab/split_feature.apk
engine: rust-vm                 # art | rust-vm (the same names --engine takes)
fallback: report-and-escalate   # report-and-escalate | report-only | forbid
api_level: 34
isolation: process              # shared-task | process | sandbox | core | vm
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
capabilities: [lifecycle, ui.text, input]
budgets: {memory_mib: 512, wall_ms: 60000}  # every budget field must be > 0
expectation: pass               # pass | fail | non_pass
steps:
  - launch: {activity: dev.acos.fixtures.counter/.MainActivity, clear_state: true}
  - wait_for: {selector: {id: count}, timeout_ms: 5000}
  - assert_text: {selector: {id: count}, text: {exact: "0"}}
  - tap: {selector: {id: inc}, expect_change: true}
  - assert_text: {selector: {id: count}, text: {exact: "1"}}
  - assert_no_crash: {}
```

`engine:` and `fallback:` are **metadata** about what the scenario was written
for; the execution engine is chosen by `raydo verify --engine art|rust-vm` (CLI)
or the `engine` argument of `raydo_verify` (MCP). Both use the **same two words**:
`art` (real ART) and `rust-vm` (the frozen Rust VM). The default is `art` in
both front doors, from one constant, so `--help` cannot disagree with behaviour.

The pre-v0.3 YAML spellings still parse and are reported as a warning that names
the current word: `native-preferred` and `native-only` mean `rust-vm`,
`reference-only` means `art`. `engine: art` is accepted, not
`INVALID_SCENARIO: unknown variant 'art'`.

A step is a **one-key map**. Valid keys:

| step key | payload |
|---|---|
| `launch` | `activity` / `intent_action` / `data` / `extras` / `clear_state`, `settle`, `settle_timeout_ms`, `app_files[]` (`path` data-relative, `host_path` under the allowed roots; seeded before the guest starts) |
| `wait_for` | `selector`, `timeout_ms`, `require_visible`, `settle`, `settle_timeout_ms` |
| `tap` | `selector` or `x`+`y`, optional `timeout_ms`, `settle`, `settle_timeout_ms`, `expect_change` (`true` = must change, `false` = transient effect / no change claimed, unset = the auto tree rule), `expect_handled` |
| `long_press` | `selector` or `x`+`y`, `duration_ms` (default 600), `settle`, `settle_timeout_ms`, `expect_change`, `expect_handled` |
| `type` | optional `selector`, `text`, `clear`, `settle`, `settle_timeout_ms`, `expect_change`, `expect_handled` |
| `key` | `key` (`back`, `home`, `enter`, `tab`, `delete`, `escape`, `menu`, `dpad_*`), `settle`, `settle_timeout_ms`, `expect_change`, `expect_handled` |
| `back` | `{}`, `{expect_change: true}` or `{expect_handled: false}` |
| `rotate` | `orientation: portrait\|landscape` — rotates the live display (`portrait` = 0, `landscape` = 1) and delivers `Configuration` / relaunch per `android:configChanges`; refused when a secondary process is foreground or a `multiwindow` split/freeform task is active (unsupported on `rust-vm`) |
| `assert_text` | `selector`, `text` matcher, optional `bounds`, `timeout_ms`, `settle` |
| `assert_visible` / `assert_not_visible` | `selector`, optional `bounds`, `timeout_ms`, `settle` |
| `assert_state` | `selector` + at least one of `visible/enabled/focused/clickable/scrollable/checked`, `timeout_ms`, `settle` |
| `assert_log` | `tag`, `patterns` (regex list), `ordered`, `since_previous_step`, `timeout_ms`, `min_matches` |
| `assert_no_crash` | optional `since_seq` |
| `assert_screenshot` | `baseline`, `tolerance` (0..1), `region_masks` (display pixels) |
| `assert_region` | `x`, `y`, `w`, `h` (**display pixels**) plus `equals_png` / `hash` / `min_distinct_colors` / `max_distinct_colors` |
| `capture` | `name`, `format: png\|raw`, `fresh`, `settle` (`strict` default or `content`), `settle_timeout_ms` |
| `record` | `action: start\|stop\|status`; `start` also takes `max_fps` (1..=30), `scale` (0.05..=1.0), `format: frames\|apng\|mp4`, `max_duration_ms`, `max_frames`, `max_bytes`; optional `expect` JSON subset, plus `expect.min_frames` / `expect.min_duration_ms` lower bounds on `stop`. `stop` fails on 0 frames |
| `reset` | `scope: task\|app\|data\|all` — `task` restarts the guest and keeps app data; `app`/`data`/`all` clear it, including per-app language choices |
| `set_network` | `offline`, `rules[]` (`method`,`url`,`status`,`headers`,`body`,`delay_ms`,`times`) — unsupported on ART (`environment: false`; use `service_ctl` `network`) |
| `set_permission` | `permission`, `state: grant\|deny\|revoke\|reset` — unsupported on ART (`environment: false`; use `service_ctl` `system.permissions`) |
| `set_theme` | `theme: light\|dark` — sets Android night mode (`Configuration.uiMode`) live through the same `ActivityThread` configuration-change path as `rotate`: an Activity that declares `android:configChanges="uiMode"` gets `onConfigurationChanged`; one that does not is recreated with state restored. All non-finishing activities in the process are updated. Refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the foreground. `theme: system` is `UNSUPPORTED_BACKEND` (no system night setting). To launch already dark, set the scenario's top-level `theme: dark` (or `raydo_launch {theme}` / `raydo launch --theme dark`). |
| `set_locale` | `locale` (BCP-47-ish, e.g. `fr-FR`, `ar-EG`, `pt_BR`; underscores normalize to `-`) — live display locale on ART: updates `LocaleList` and `userSetLocale`, resolves app resources by locale qualifier, sets RTL layout direction for RTL languages/scripts, and broadcasts `ACTION_LOCALE_CHANGED` through the real `ActivityThread` configuration path. Activities declaring `android:configChanges="locale\|layoutDirection"` get `onConfigurationChanged`; others relaunch with state restored. Refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the foreground. Also `service_ctl: {module: ui, op: set_locale, args: {locale: fr-FR}}`. |
| `set_density` | `density_dpi` (72..1000) — live display density on ART: updates `Configuration.densityDpi`, `DisplayMetrics`/`density`, density-dependent dp resources, `screenWidthDp`/`screenHeightDp`/`smallestScreenWidthDp` and `screenLayout`. Activities declaring `android:configChanges="density\|screenSize\|smallestScreenSize\|screenLayout"` get `onConfigurationChanged`; others relaunch with state restored. Refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the foreground. Also `service_ctl: {module: ui, op: set_density, args: {density_dpi: 320}}`. |
| `set_time` | `timestamp` (RFC 3339 UTC), optional `timezone` — sets the per-session guest wall clock and/or time zone on ART through `system.time` (`real`, hot): attaches the module live when detached, applies `set_timezone {tz}` when given, then `set_time {timestamp_ms}`; guest-side failure refuses the step (`GUEST_TIME_FAILED`, `INVALID_ARGUMENT`). See the time-zone and guest-clock note below. |
| `service_ctl` | `module`, `op` (`attach`/`detach`/a module control op), optional `profile`+`config` (attach), `args` (control arguments), `expect` (a JSON subset the reply must contain — this is what makes the op an assertion) |
| `dev_server` | `op` (`start`\|`edit`\|`wait_serves`\|`fast_refresh`\|`reload`\|`dev_menu`\|`stop`) — drives a run-owned host Metro server for a React Native dev loop (`needs_env: [pasta, metro]`); `start` copies `project`, opens the relay host-loopback opt-in (`expose_to_guest`, default `true`; `expose_ports` adds more host ports to open before launch), optionally writes the app's `debug_http_host = localhost:<port>` before the guest boots (`debug_http_host: true`, must precede `launch`), and waits for `/status`; `edit` edits only the copy; `fast_refresh` (default) waits for Metro to serve the edit for `/hot` delivery; `reload` sends best-effort `POST /reload`; `dev_menu` opens the RN dev menu without a shake (Metro `/message` broadcast `devMenu`; fails when no React Native app is connected, or when the peer probe could not tell); `stop` terminates Metro and deletes the copy (also enforced automatically on every exit path, failure, or timeout) |
| `assert_js_error` | the React Native JS error (redbox / LogBox / `ExceptionsManager`) in scope: `name` (exact), `message` (substring), `file` (frame file suffix) + `line`, `symbolicated`; or `none: true` (no error, e.g. after a fix + reload — usually with `since_previous_step: true`, or `since_last_js_assert: true` when the fix spans several steps); or `bundle_unreachable: true`. Optional `timeout_ms` (counted from the start of the step, its first log fetch included) waits until the whole assertion holds, source frame included; no read starts after it, and evidence completed later never passes the step (without it, one read). An unreachable bundle fails a JS-error assertion as `BUNDLE_UNREACHABLE` (blocked), never as a JS fail. When the screen and a log line fetched after it was read disagree on whether the bundle failure or the JS error came last, every form fails with `order unknown` (`ASSERTION_FAILED`); with `timeout_ms` the step reads again first. A blank/placeholder (non-meaningful) frame is no screen evidence: `none: true` never passes on it (`NO_FRESH_FRAME`; with `timeout_ms` the step reads again first), while log evidence is judged as usual |
| `assert_tree` | `record: <label>` (remember the UI tree node count) or `not_grown_since: <label>` (assert node count `<=` the recorded count so a stale/doubled root fails), optional `timeout_ms`, `settle` |
| `call_activity_method` | only for debuggable, source-owned builds with an injected hook |

There is no `sleep` step and no polling: `wait_for` and the assertions are
event-driven.

**`wait` is only for time-based behaviour, never for synchronisation.** It
exists so a scenario can prove something that depends on the *clock* — the
launcher's `idle_kill_seconds` firing, a timeout expiring — because those cannot
be observed by waiting for a UI change. It asserts nothing and it is not a way to
let the app catch up: waiting for a fixed number of milliseconds before an
assertion is a race (fast host: too early; loaded host: the test is slow and
flaky). To synchronise, use `wait_for` or an assertion's own `timeout_ms`, which
poll until the app really reached the state. Use `wait` only when the thing under
test *is* the passage of time.

**Service modules (`services:`).** A scenario attaches modules at launch with the
same shape as the launch request. A pass that relied on `stub`/`scripted` says so
in the verdict's `notes`, and `verdict.json` carries `modules[]` with each
module's profile and fidelity:

```yaml
services:
  - id: feedback.vibrator     # see raydo_capabilities.modules
    profile: stub             # off | stub | scripted | real (omit for the default)
    config: {}                # optional module config
steps:
  - launch: {activity: dev.acos.fixtures.counter/.MainActivity}
  - assert_text: {selector: {id: count}, text: {exact: "0"}}
    requires_services: [feedback.vibrator]   # off -> the step is `unsupported`, never pass
```

A step that declares `requires_services` is `unsupported` (with
`details.module`) when the module is `off`; Raydo never runs an assertion against
behaviour the session does not have. The scenario `services:` block needs
`--engine art`; the Rust VM refuses it.

With `security.keystore` omitted (no spec, no inherited `RAYDO_ART_KEYSTORE`),
the module stays `off` with a lightweight `AndroidKeyStore` first-use provider
hook and zero vault, file, crypto or owner work. The first authenticated
`raydo.keystore` transaction from a real `KeyStore` or provider-first
`KeyGenerator`/`KeyPairGenerator`/`SecretKeyFactory`/`KeyFactory` use attaches
`security.keystore: real` once, reports `auto: first security.keystore
transaction` on success and failure verdicts, and includes
`SECURITY_LEVEL_SOFTWARE` in status/report details without exposing any Host
vault path. Explicit `real` (or inherited enabling values `on|1|software`)
attaches eagerly; explicit `off` (or inherited disabling/unknown non-empty
values) installs no host `raydo.keystore` node and keeps the honest
`AndroidKeyStore not found` diagnostic breadcrumb.

With `media.session` omitted (no spec, no manual attach), the module stays
`off` with a lightweight `ISessionManager.createSession` first-use hook and
zero session state. The first valid authenticated `createSession` transaction
attaches `media.session: scripted` once, reports `auto: first media.session
transaction`, and validates the `packageName` claim against the calling UID.
Malformed wire shapes or unrelated calls leave it `off`; explicit specs
(including `off`), manual attach and detach always win. See the separate
first-use measurements in the `gms` section below.

**Driving a scripted module mid-run (`service_ctl`).** `service_ctl` is the
scenario spelling of `raydo_services {op: attach|detach}` and
`raydo_service_ctl {module, op, args}` (MCP): it attaches/detaches a module or
applies one of its control ops **between** steps, so a scripted feed can be
changed while the app runs. The reply is the step's evidence (what the module
actually applied), never a pass claim; `expect` (a JSON subset of that reply)
is what turns the control op into an assertion.

```yaml
services:
  - id: sensors
    profile: scripted
steps:
  - launch: {activity: dev.acos.fixtures.sensorprobe/.MainActivity}
  - wait_for: {selector: {id: sensor_count}, timeout_ms: 20000}
  - assert_text: {selector: {id: sensor_count}, text: {exact: "sensors: 7"}}
  - service_ctl:            # a sensor value, delivered as a real sensor event
      module: sensors
      op: set_value
      args: {sensor: accelerometer, values: [1.5, -2.0, 9.81]}
  - wait_for: {selector: {id: accel_seen}, timeout_ms: 15000}   # event-driven wait
  - assert_text: {selector: {id: accel}, text: {exact: "accel: 1.5 -2.0 9.8"}}
  - service_ctl: {module: sensors, op: shake, args: {count: 12, amplitude: 12}}
  - service_ctl: {module: sensors, op: detach}
```

`assert_text` reads **one** tree (it does not poll), so after a `service_ctl`
that only changes app state, wait for something the app makes appear
(`wait_for`) before asserting; `timeout_ms` on an assertion is not a retry.
A `reset` re-applies the scenario's `services:`, by design — to see a module's
`off` state in the app, run a scenario that never attaches it.

### Sensors (`sensors`)

`sensors` serves Android's **native** sensor stack (`android.gui.ISensorServer`
+ `ISensorEventConnection` + a `BitTube` of `ASensorEvent` records), so
`SensorManager`, `SensorEventListener`, `flush()` and `onFlushCompleted` work
exactly as on a phone. Profiles: `off` (the app sees the stock
device-without-sensors list: empty), `stub` (the seven-sensor table with fixed
values) and `scripted` (the agent drives the values). There is **no `real`
profile** — Raydo has no sensor hardware, and a measured accelerometer cannot
exist; every verdict row for it says `fidelity: scripted`.

| control op | arguments | effect |
|---|---|---|
| `status` | — | the sensor table, current values, live connections, counters |
| `set_value` | `{sensor, values: [..]}` | set a sensor's value and deliver it to every enabled listener now |
| `play` | `{sensor, samples: [{t_ms, values}], loop}` | schedule a timeline of events at their own offsets |
| `shake` | `{amplitude?, count?, period_ms?}` | an alternating accelerometer timeline (a shake) |
| `tilt` | `{angle_deg?, axis?, duration_ms?}` | ramp the gravity vector about x or y |
| `enable` / `disable` | `{sensor, period_ns?}` | enable/disable a sensor on every open event connection |
| `events` | `{limit?}` | the delivered events the verdict can cite |
| `reset` | — | clear values, timelines and the event log |

```
raydo launch fixtures/build/apps/sensor-probe.apk --engine art --service sensors:scripted --json
raydo verify scenarios/sensors-scripted.yaml --engine art --json      # the module's real-app proof
raydo verify scenarios/sensors-off.yaml --engine art --json           # the honest off state
```

Honest limits (also in every report): values are agent-chosen, never measured;
delivery is not permission-gated (the table still carries AOSP's
`requiredPermission`, e.g. `ACTIVITY_RECOGNITION` on the step counter); there is
no batching/FIFO (`maxBatchReportLatencyNs` is accepted and ignored); and a
**hot** attach cannot change the sensor list an app already read
(`SystemSensorManager` caches it per process), so attach at launch when the app
must see the sensors.

### Media playback (`media.playback`)

`media.playback` lets an app play real audio and record microphone input. You do
not have to name it: a default Session starts with it `off` (0 ms, 0 MiB, nothing
loaded), and the first call that needs audio output, audio input, audio focus, a
codec, an extractor or a media player attaches it once as `real`. The verdict and
`raydo_services` then show `media.playback` with
`auto: first media.playback transaction`, and a scenario can use
`service_ctl media.playback` without a `services:` entry. Volume keys, stream
volume and audio mode never attach it; `core` and the module share one volume,
mute and mode state, so a value set before the attach stays after it. To choose
the microphone source before an app starts recording, attach the module at launch
with `services: [{id: media.playback, profile: real}]` or
`raydo_launch {"services": [{"id": "media.playback", "profile": "real"}]}`.

Set `media.playback: "off"` to test an app without playback: nothing attaches,
`MediaCodecList` is empty, and `AudioTrack`, `MediaPlayer` and `MediaExtractor`
fail in well under a second. `real`, `stub` and `scripted` can still be named at
launch (`--service media.playback:real`, or `services:` in a scenario); a live
`attach` is refused. Neither first use nor `real` works on the Zygote seams
`RAYDO_ZYGOTE_SESSION` / `RAYDO_ZYGOTE_APP`. The codec bridge `libacos_media.so` is
built once per Host with NDK `clang++` and cached by content hash.

A Session has no real speaker and no real microphone. `AudioRecord` and
`IAudioFlinger.createRecord` return a real `IAudioRecord` with a shared ring
buffer. The default microphone source is **silence** (a quiet room). Use
`set_microphone` to play a generated WAV file as the microphone. The module
converts sample rate, channel count and PCM format as the app asks, sends frames
at real-time speed, and plays the file once followed by silence or repeats it
with `loop: true`. The status reports `microphone.source`, `recording`,
`active_records`, `frames_read` (frames the app has read), `frames_produced` and
`records`; `AudioManager.getActiveRecordingConfigurations` lists active records
with the session, source, format, package and port. `RECORD_AUDIO` follows API 34:
without it, `AudioRecord.Builder` throws `UnsupportedOperationException`, the
direct constructor stays uninitialized and `startRecording()` throws
`IllegalStateException`. The permission checker service answers
`IPermissionChecker.checkPermission` from the same runtime permission store.
`AudioRecord.getMinBufferSize` uses the API 34 formula (`16000` mono `PCM_16BIT`
answers `1024`). `MediaRecorder` with `AudioSource.MIC` prepares, starts,
pauses, resumes, stops and reports `getMaxAmplitude` from the same microphone
source. It encodes 3GP with AMR-NB, MP4 with AAC and OGG with Opus through the
stock software encoders; the stock software decoders decode each file to the
source tone and duration. A recorded file needs no Host audio device.
Without `RECORD_AUDIO`, `MediaRecorder.setAudioSource` throws
`RuntimeException: setAudioSource failed.` and creates no recording.
The audio sink plays in **real time**: it takes samples at the
sample rate and speed of the track, so a clip of 40 s needs 40 s. As on Android, a
stream starts when its buffer is full or on `stop()`, an underrun holds the
position, and frames that the app flushes or releases before they play are in no
level and no capture.

`DynamicsProcessing` is the only audio effect, and it is control-only. It keeps
its parameters, its enabled state and the priority of its handles, but it
changes no sample. While it is enabled, `status`, `audio` and `capture_audio`
measure the samples **before** the effect and say so: `effects` holds
`processed: false`, `effects_note` names the effect, and `fidelity` is
`real(swcodec,null-audio-sink,effects-unprocessed:DynamicsProcessing)`. The note
stays until `reset`. `Equalizer`, `BassBoost`, `Virtualizer`,
`LoudnessEnhancer`, `Visualizer`, an effect on session 0 and all other effects
are refused by name as `IAudioFlingerService.createEffect`.

`real` runs the stock API-34 software codecs and extractors **inside the Guest
App Process**: a small bridge library (`libacos_media.so`) answers the codec
service lookups locally, so `MediaCodecList` lists the `c2.android.*`
decoders, `MediaCodec` decodes AVC/HEVC/VP8/VP9/AV1/AAC/MP3/Opus/Vorbis/FLAC,
`MediaExtractor` and `MediaMetadataRetriever` open MP4/MKV/OGG/WAV/FLAC/MP3/AAC,
and `MediaPlayer`, `VideoView` and AndroidX Media3 `ExoPlayer` play files and
HTTP/HLS streams (HTTP needs `network:real`). Decoded video reaches a
`SurfaceView` and is composited by C1 (YV12/I420 are converted to RGBA using the
allocation dimensions for placement and the decoder crop for sampling), so
`assert_region` sees real pixels; decoded audio goes to the module's null
audio sink, which counts and hashes the PCM instead of playing it. `stub` and
`scripted` have no decoders: they only answer audio-service queries and let an
agent script focus, volume and errors (`fidelity` says which one you got).

| control op | arguments | effect |
|---|---|---|
| `status` | none | fidelity, audio frames and non-silence, `has_video_frames`, `video_frames_rendered`, active codecs, `microphone` source and record counters |
| `codecs` | none | the codec instances apps created (observed through the resource manager), never a declared catalogue |
| `audio` | `{drain?}` | per-track PCM accounting of the samples played until now (`drain` first takes the samples that are due): frames, non-silent frames, head position, RMS, SHA-256 |
| `focus` | `{action}` or `{change}` | send an audio-focus change to the current owner |
| `set_volume` | `{stream, index}` | change a stream volume and broadcast `VOLUME_CHANGED_ACTION` |
| `inject_error` | `{target, code?, clear?}` | make the next `create_track`, `get_output`, `focus` or `start` call fail; `codec`, `player`, `extractor` and `audio_service` are rejected because they run inside the guest |
| `set_frame` | `{source, count?}` | `scripted` only: count synthetic video frames |
| `capture_audio` | `{path, track_id?}` | `real` only: write the captured PCM as a WAV (IEEE-float WAV for float tracks); without `track_id` it is refused when the captured tracks differ in sample rate, channels or sample type, so pass `track_id` then |
| `set_microphone` | `{source?: "silence"\|"wav", path?, loop?}` | `real` only: choose silence or a WAV file as the microphone source; `path` is required for `wav`; `loop` defaults to `false`; WAV accepts PCM 8/16/24/32-bit or float 32-bit, 1 to 8 channels, 8 to 192 kHz, up to 64 MiB |
| `events` / `reset` | `{limit?}` / none | the ordered event log / clear the counters |

```
raydo verify scenarios/media-first-use-video.yaml --engine art --json       # default modules, attach on first use
raydo verify scenarios/media-player-av-real.yaml --engine art --json        # MediaPlayer + VideoView + extractor
raydo verify scenarios/media-codec-video-surface-real.yaml --engine art --json   # H.264 -> SurfaceView pixels
raydo verify scenarios/audio-record-tone.yaml --engine art --json           # AudioRecord hears the 440 Hz WAV
raydo verify scenarios/audio-record-mediarecorder-3gp.yaml --engine art --json   # MediaRecorder 3GP/AMR-NB decodes to the WAV tone
raydo verify scenarios/audio-record-mediarecorder-aac.yaml --engine art --json   # MediaRecorder MP4/AAC decodes to the WAV tone
raydo verify scenarios/media-projection-record.yaml --engine art --json      # screen capture recorded to H.264 MP4
raydo verify scenarios/media-projection-record-mic.yaml --engine art --json  # screen capture + microphone recorded to MP4
raydo verify scenarios/camera-record.yaml --engine art --json                # Camera2 capture recorded to H.264 MP4
raydo verify scenarios/negative/audio-record-tone-wrong.yaml --engine art --json   # must fail
raydo verify scenarios/negative/camera-record-wrong.yaml --engine art --json      # must fail
```

Choose the microphone source through the same typed service control path:

```yaml
services:
  - id: media.playback
    profile: real
steps:
  - launch: {activity: dev.acos.fixtures.audiorecordprobe/.MainActivity}
  - service_ctl:
      module: media.playback
      op: set_microphone
      args:
        source: wav
        path: fixtures/build/media/media-playback-probe/sample.wav
        loop: false
      expect: {ok: true, value: {source: wav}}
```

The MCP call is `raydo_service_ctl {"module": "media.playback", "op": "set_microphone", "args": {"source": "wav", "path": "fixtures/build/media/media-playback-probe/sample.wav", "loop": false}}`.
The CLI call is `raydo session ctl --module media.playback --op set_microphone --args '{"source":"wav","path":"fixtures/build/media/media-playback-probe/sample.wav","loop":false}'`.

Honest limits: software decoders only (no hardware codecs, no `MediaDrm` /
Widevine: `new MediaDrm` throws `UnsupportedSchemeException` and
`MediaDrm.isCryptoSchemeSupported` throws `IllegalArgumentException` because the
DRM HAL lookup fails, never fake frames);
the microphone never opens the Host microphone and has no speech recognizer;
`AAudio` input keeps `UNSUPPORTED_ANDROID_API` (`media.aaudio` has no service;
no tested recorder app needs it, because the tested apps use `AudioRecord` or
`MediaRecorder`), and OpenSL ES input is not a separate path;
`MediaRecorder` audio output formats are 3GP/AMR-NB, MP4/AAC and OGG/Opus, and
video recording takes a `Surface` input (screen capture or camera) into H.264
MP4; CameraX `VideoCapture` records through the camera path and playback audio
capture records the allowed playback mix; `VideoSource.CAMERA` keeps the limit
below;
no real speaker, so audio is judged by
the PCM counters, not by listening; a `TextureView` shows its video, camera or GL
picture through a CPU copy, `isHardwareAccelerated()` is false, and a buffer
format other than RGBA or YUV 4:2:0 is not drawn; the first video frame
after a `strict` settle needs the stream to be paused or finished, because a
playing video keeps changing the screen.

### Location (`location`)

**Feeding a scripted module (`service_ctl`).** A `scripted` module is driven by
control operations, live, from a scenario step or from `raydo_service_ctl`. The
module's `controls` in `raydo_capabilities` lists every op and its arguments:

```yaml
services:
  - id: location                    # no GPS in a sandbox: `scripted` is the top profile
    profile: scripted
    config: {permissions: fine}      # the launch config grants the permission
steps:
  - launch: {activity: dev.acos.fixtures.locationprobe/.MainActivity}
  - service_ctl:                     # one module control op, applied to the live session
      module: location
      op: set_location
      args: {lat: 37.4220, lng: -122.0841, accuracy: 4.0, provider: gps}
  - wait_for: {selector: {id: last, text: {contains: "37.4220"}}, timeout_ms: 10000}
  - service_ctl:
      module: location
      op: play_track
      args: {interval_ms: 250, points: [{lat: 37.423, lng: -122.085},
                                        {lat: 37.424, lng: -122.086}]}
  - assert_text: {selector: {id: fix}, text: {contains: "provider=gps"}}
```

`service_ctl` needs a backend with a module registry (`art`); elsewhere the step
is `unsupported`, never a pass. A module that is `off` refuses the op with
`SERVICE_MODULE_REJECTED` naming the attach call. On a live session the same
call is `raydo_service_ctl {"module": "location", "op": "set_location", "args":
{...}}` (a single control op) and `raydo_services {"op": "list"}` /
`{"op": "attach"|"detach", "id": "location", "profile": "scripted"}` for the
lifecycle. What a module delivered is recorded in the session: `verdict.json` →
`modules[].reason` names the delivered fixes, and `ctl_op: "delivered"` returns
the list itself.

**A live attach/detach is visible through the app's own `LocationManager`.** The
`location` name is published by `core` (the disabled-device answer) and the
module fills that same binder (ADR-0029 note MODSENS), so an app that resolved
`LocationManager` while the module was off still talks to the live module after
`raydo_services {"op": "attach", "id": "location", "profile": "scripted"}`,
and a detach answers the honest disabled state again on the same handle. Before
that fix the attach replaced the binder and the cached proxy kept answering the
old node. Full scenario: `results/handoff/MODLOC3/location-live-attach.yaml`.

**`requestLocationUpdates(PendingIntent)`** is supported (PIFILLIN). The
registration keeps the app's `IIntentSender`; every fix fires it with a
*fill-in* intent carrying the `Location` under
`LocationManager.KEY_LOCATION_CHANGED` (`"location"`), and a provider toggle
fires `"providerEnabled"`, exactly like the image's
`LocationPendingIntentTransport`. The system side merges the fill-in into the
stored intent with `Intent.fillIn` (the image's
`PendingIntentRecord.sendInner`: mutable senders merge, `FLAG_IMMUTABLE`
senders ignore it) and delivers the merged activity/broadcast/service intent.
`service_ctl set_location` reports `pending_intent_fires`. Full scenario:
`scenarios/location-pending-intent.yaml`.

**Default fix.** On attach, `location` sets a default fix on every provider
(`gps`, `network`, `fused`, `passive`) at the Googleplex (`37.4220, -122.0841`,
accuracy 4.0), like the stock Android emulator. `getLastLocation`,
`getCurrentLocation`, and new listener registrations receive it without
`set_location`. `config.initial: {lat, lng, ...}` replaces the
default; `config.initial: "none"` or `null` starts with no fix. `reset` clears
delivered fixes and the geocoder script and restores the attach-time fix
(default, `config.initial`, or no fix).

A `PendingIntent` a module fires (a notification `tap`, a location fix) is a
real `IIntentSender.send`: a **mutable** sender's fill-in is merged and
delivered, an `FLAG_IMMUTABLE` sender's is ignored and named on the evidence
(`fill_in_ignored: true`). `PendingIntent.send` from the app follows the same
rules: activity, broadcast and service senders, `OnFinished`, the required
permission, one-shot and cancelled senders. Live senders are created on demand
with no fixed pool size. `Activity.createPendingResult` senders deliver an
activity result to the target activity; `OnFinished` on a broadcast with
receivers runs after the last receiver finishes, with the final result code,
data and extras. An unknown sender is refused by name with
`UNSUPPORTED_ANDROID_API`.

**Task and instance of an activity start.** Every start follows the Android 14
`ActivityStarter`, whether the app, the shell, a notification, Home or a
`PendingIntent` makes it:

- `FLAG_ACTIVITY_NEW_TASK` and `launchMode` `singleTask` look for a task by its
  root activity, then by `taskAffinity`. The new activity goes on top of a task
  that was found by affinity.
- A task whose root is the started activity only comes to the front, but an
  Intent with another action, data, type, category or component makes a new
  instance.
- `FLAG_ACTIVITY_CLEAR_TOP` finishes the activities above the target. The target
  gets `onNewIntent` with `FLAG_ACTIVITY_SINGLE_TOP` or a non-standard launch
  mode. Otherwise a new instance replaces it.
- A `singleInstance` task is never joined.

### Background jobs & battery (`system.jobs`, `system.battery`)

**Core bookkeeping when `off` (`core` default).** Without attaching
`system.jobs`, `core` keeps honest pending-state records for `JobScheduler` and
`AlarmManager`: `schedule`/`enqueue` validate the service (`BIND_JOB_SERVICE`,
same UID, 150-job per-UID cap), `getAllPendingJobs`/`getPendingJob`/namespaces
and `setAlarmClock`/`getNextAlarmClock` (`ACTION_NEXT_ALARM_CLOCK_CHANGED`)
round-trip the app's own records, and **nothing executes** on its own. Calling
`raydo_service_ctl {"module": "system.jobs", "op": "list"}` while `off` is
refused with `SERVICE_MODULE_REJECTED`.

**`system.jobs` (`off` / `scripted`, `hot` attach).** Owns `jobscheduler` and
`alarm`. There is **no `real` timer thread and no virtual clock**, and
`system.jobs` never shifts the guest clock itself: nothing runs unless the agent triggers it (`run` / `fire`), and
`canScheduleExactAlarms()` stays `true` (reported in `status`). When
`system.time` has shifted the guest wall clock, `due`, `early_by_ms` and the
repeating re-arm of RTC alarms use the shifted clock; elapsed-realtime alarms and
job times do not change.

| control op | arguments | effect |
|---|---|---|
| `status` | — | profile, job/alarm counts, `battery_source`, `connectivity_source`, constraint readiness, `auto_run=false`, `can_schedule_exact_alarms=true` |
| `list` | `{kind?: "all"\|"jobs"\|"alarms", package?}` | pending jobs (`constraints`, `blocked_by`, `attempt`, `eligible_at_ms`, `reschedule_in_ms`, `work_spec_id`) and alarms (`type`, `kind`, `trigger_at_ms`, `due`, `is_alarm_clock`) |
| `run` | `{job_id, namespace?, package?, force?: bool\|[constraints], timeout_ms?}` | binds `JobService` via `IJobService.startJob`; fails with `CONSTRAINT_UNSATISFIED` if blocked and not covered by `force` or deadline |
| `stop` | `{job_id, namespace?, package?, reason?, timeout_ms?}` | sends `IJobService.stopJob` to a running job and records backoff if rescheduled |
| `fire` | `{alarm_id?, package?, tag?}` | delivers one `PendingIntent`, alarm-clock, or `IAlarmListener.doAlarm` alarm now (`early_by_ms`, `due`, repeating re-arm) |
| `cancel_all` | `{package?}` | clears matching pending jobs and alarms |
| `events` | `{limit?}` | history of job runs, stops, alarm fires, and bulk cancels |
| `reset` | — | clears module event history without wiping scheduled jobs or alarms |

```
raydo_launch {"apk": "...", "services": [{"id": "system.jobs", "profile": "scripted"}, {"id": "system.battery", "profile": "scripted"}]}
raydo_services {"op": "attach", "id": "system.jobs", "profile": "scripted"}
raydo_service_ctl {"module": "system.jobs", "op": "list", "args": {"kind": "jobs"}}
raydo_service_ctl {"module": "system.jobs", "op": "run", "args": {"job_id": 2}}
raydo_service_ctl {"module": "system.jobs", "op": "run", "args": {"job_id": 2, "force": ["connectivity"]}}
raydo_service_ctl {"module": "system.jobs", "op": "fire", "args": {"tag": "alarm-e"}}
raydo_service_ctl {"module": "system.jobs", "op": "stop", "args": {"job_id": 6, "reason": "user"}}
```

**`system.battery` (`off` / `scripted`, `hot` attach).** Owns `batteryproperties`,
`batterystats`, and sticky `ACTION_BATTERY_CHANGED` plus power/battery/storage
transition broadcasts: `status`, `set {charging?, level?, idle?, storage_low?}`,
`reset`. When off, `batteryproperties` is an off node answering AOSP's
unsupported-property status `-22` (so `BatteryManager` returns `MIN_VALUE`),
`batterystats` is an off node answering the no-battery state (`isCharging`
false, `computeBatteryTimeRemaining`/`computeChargeTimeRemaining` -1,
accounting no-ops only with `UPDATE_DEVICE_STATS`), and AOSP's no-battery sticky
`ACTION_BATTERY_CHANGED` is published with `present=false` (status/health
unknown, level 0, scale 100, plugged 0, voltage/temp 0, empty technology,
the six stock zero extras, `seq=1`). Example:
`raydo_service_ctl {"module": "system.battery", "op": "set", "args": {"charging": true, "level": 80}}`.

**Constraint labels, `force` honesty, and backoff bookkeeping.**
- Connectivity constraints read live `ConnectivityState` (`network` module when
  attached, else `core` where `VALIDATED` is absent); battery/idle/storage
  constraints read `system.battery` when attached, else `unknown` (treated as
  unsatisfied, never silently satisfied).
- `run` without `force` refuses unmet or unknown constraints with
  `CONSTRAINT_UNSATISFIED`, except once the override deadline has passed for a
  non-periodic job with a non-negative `max_execution_delay_ms` (deadline =
  schedule time + `max_execution_delay_ms`): that job then runs unforced
  (`deadline_overridden: true`) and still reports any remaining unmet
  constraints in `constraints.unsatisfied`. `force: ["connectivity"]` (or `true`) records the
  bypassed names in `forced` and still passes `JobParameters.getNetwork() ==
  null` when connectivity is not actually satisfied.
- JobScheduler backoff (`linear`/`exponential`, 10 s floor, 5 h cap) is
  bookkeeping only (`attempt`, `reschedule_in_ms`, `eligible_at_ms` updated in
  `list` and `events`); WorkManager retry/backoff uses real wall time (10 s
  minimum), and `system.time` does not shorten it.

`launch.activity` takes the same component spellings Android does, expanded
before the launch gate runs: `com.example.app/.MainActivity` (a real
`adb shell am start` component, `ComponentName.unflattenFromString`),
`com.example.app/MainActivity`, `.MainActivity` and a bare `MainActivity`
(`PackageParser.buildClassName`). A component prefix may differ from the
manifest package (`com.refapp` + `com.refapp.app/.MainActivity`). A target the APK
does not declare is `INVALID_SCENARIO` (status `error`, the app never ran) with
`details.requested`, `details.resolved` and `details.declared_activities` — not
`ASSERTION_FAILED`.

If `launch.activity` names a declared activity other than the launcher activity,
the session starts with that activity, as `adb shell am start -n` does. An
activity that is not exported opens too, as it does from a root shell. All
`launch` steps of one scenario must name the same activity. To open a second
screen in the same session, tap to it or use `service_ctl: {module: intents, op:
start_activity}`.

**Selectors.** All given fields are ANDed; matching is case-sensitive.

```yaml
selector:
  id: dev.acos.fixtures.counter:id/count   # exact; bare `count` matches the suffix after `/`
  text: {exact: "0"}                        # or {contains: "0"} or {regex: "^[0-9]+$"}
  content_desc: {contains: Submit}
  class: android.widget.Button
  bounds: [42, 368, 273, 494]               # display pixels [left, top, right, bottom]
  index: 0                                  # 0-based, pre-order document order
```

**Visited vs. named: what a `tap` selector resolves to.** `visible` in a tree is
Android's own `View.isVisibleToUser()` answer — attached, the view and every
ancestor `VISIBLE`, alpha > 0, and an on-screen clipped rect — copied verbatim,
never recomputed by Raydo. `assert_visible`/`assert_text`/`wait_for` match only
the nodes that answer yes to it. A **tap** additionally resolves the selector
against the platform's *accessible name*, which is the node's text, else its
content description (`AccessibilityNodeInfo.getText()`, else
`getContentDescription()`), because that is the name an agent (and UiAutomator's
`By.desc`, and an `agent-device` `label`) targets. Concretely, `raydo_tap
{"text": "Settings"}` finds a visible node whose own text is `Settings`, or — when
no visible node has that text — a visible node with no text of its own whose
`content_desc` is `Settings`. React Native renders every pressable as a
text-less `ViewGroup` carrying its `accessibilityLabel` in the content
description, so this is what makes tap-by-label work on RN apps (`text` is empty
on the tab pressable, and the tab's decorative label `TextView` is not visible
to the user at all). The tap lands at the centre of the target's *visible* rect
(or `x`/`y`), and a node that is not visible to the user is never a tap target:
if only such a node matches, the reply is `ELEMENT_OFFSCREEN` with its bounds,
never a tap. When several nodes match, the first in document order wins;
`index` picks another. (The **live** channel — `raydo_tap`/`raydo_assert` on a
`raydo serve` session and the CLI `tap` that forwards to it — refuses several
user-visible matches instead: `AMBIGUOUS_SELECTOR` with the candidates listed.
A scenario step is a fixed document: it keeps first-match-plus-`index`.)

**Settle modes (the part that decides whether a pass is real).**

There are four settle rules. Every step's JSON states the rule it used and how it
ended: `settle: {mode, settled, waited_ms, reason}` (`bound`, `window_ms`,
`traversals`, `pixels_changed` and `fallback_from` join it when they apply).

* `settle: "strict"` waits for a *settled* observation — a frame/tree where the
guest reports no pending framework UI work. Timeout is `TIMEOUT`, never a pass.
* `settle: "content"` is the **content-stable** rule: settled when the UI tree's
content signature (text, classes, ids, content-desc, state flags, window and
node structure/order — every field a selector or assertion reads, except
geometry) is unchanged across at least two *fresh, distinct* traversals spanning
at least 300 ms, **whether or not the pixels keep animating**. That is the rule
for a screen that animates forever: a React Native `Animated` timeline, a
spinner, an indefinite `ProgressBar`, a splash that never stops drawing.
* `settle: "fast"` returns the first fresh sample immediately. It is for
  latency-sensitive probing only: it may be mid-animation, it is **never**
  assertion evidence, and `raydo_assert`, `wait_for` and every `assert_*` reject it
  with `INVALID_SCENARIO` (scenario) / `INVALID_ARGUMENT` (live channel).
* **No `settle:` at all** is the documented default per step kind:
  * `wait_for` and `assert_text`/`assert_visible`/`assert_not_visible`/`assert_state`
    are **auto**: strict first, then content-stable when strict proves it cannot
    settle. So a text wait/assertion on an animating screen passes on the stable
    tree instead of spending its whole timeout on a rule that can never win, and
    the step's `settle` record says `mode: content` with `fallback_from: strict`,
    `pixels_evidence: false`.
  * `tap`/`long_press`/`type`/`key`/`back`/`swipe`/`launch`/`reset` are **strict** (an action's frame
    is evidence; an endless animation there is a real `TIMEOUT`). Pass
    `settle: content` on the action when you only need the tree to be stable.
    `scroll_until` takes no `settle` option: every attempt is one real gesture
    followed by its own fresh settled traversal.
  * `capture` is **strict pixels** by default; `capture {settle: content}`
    explicitly takes a content-stable observation and records `mode: content`
    (the pixels may still be animating). `settle: fast` is rejected on a
    capture. `assert_screenshot` and `assert_region` always take their own
    strict pixel capture and never accept content stability as evidence.

Never weakened: an assertion still requires its condition on a *settled*
observation, of the mode it reports.

* **A content pass needs two observations.** Under `settle: content` — explicit
  or the automatic fallback — the condition must hold on **two consecutive
  content-settled observations at least one content window apart** (>= 300 ms)
  before the step passes. One stable-looking sample is not a verdict. A poll
  that is not satisfied (or never settles) resets the confirmation, so an
  intermittent condition cannot slip through on unrelated stable samples.
* **The residual hazard.** Content stability is *not* proof that the app
  finished loading. A stalled JS thread, a paused renderer or a loading state
  that simply has not updated the tree yet can look perfectly stable for a whole
  window. `settle: content` answers "the readable content is not changing", not
  "the app is ready". For a screen whose text arrives in a later phase, wait for
  a **post-transition marker** (the destination screen's unique id/text, or a
  ready flag the app sets) instead of the start button or the spinner, and only
  then assert. Two observations reduce this window; they cannot eliminate it.
* **The rule never leaks.** A content observation is scoped to the step that
  asked for it. A `capture` without an explicit `settle` always takes its own
  strict pixel capture; a frame bound by a content record (including an explicit
  `capture {settle: content}`) is refused as evidence for
  `assert_screenshot`/`assert_region` with `details.reason:
  "content_settle_pixel"` rather than reported as pixel evidence.

* **Content settle backs UI/text/state claims only.** The content signature does
not hash geometry (a view translated by an animation changes its `bounds` every
frame), so a `bounds` claim — an assertion's own `bounds` **or**
`selector.bounds` — on a content-settled frame fails closed with
`details.reason: "content_settle_geometry"`, and a pixel claim
(`assert_region`/`assert_screenshot`) on a content-bound frame fails with
`"content_settle_pixel"`. Assert the text/state instead, or settle strictly.
* **A `tap` step always runs its own state-change check**
  (`expect_change: "auto"`). The step JSON's `input` block says
  `expect_change: "auto"` for every tap, so this is no longer hidden: when the
  tap's settled frame differs from the previous observation, the step
  additionally requires the change to be visible in **both** the UI tree and the
  screenshot (`state_change` assertion), and fails with `ASSERTION_FAILED` if
  only one moved. A tap that the app did
  not handle (`input.handled: false`) or that changed nothing
  (`state_changed: false`) passes with an `input_delivery` assertion and an
  explanatory message — the auto rule never asks a no-op tap to repaint. Set
  `expect_change: true` when you want "this tap must change something" to be a
  hard requirement; `input.expect_change` then reads `true`.
* **A tap whose effect is transient says so: `expect_change: false`.** Some
  taps really do change the screen, but not by the time the settle ends: a
  control that hides and re-shows itself (RefApp's bubble while its lookup
  runs), or a handler that posts its work to another thread (an accessibility
  `performGlobalAction` that lands as a Back key later). The auto tree rule then
  samples the tree on either side of the transient and can see it unchanged, so
  the step is a sampling race. An explicit `expect_change: false` makes the
  assertion an `input_delivery` claim instead — "the input was delivered, no
  change is claimed" — and the step JSON carries
  `input.expect_change: false` plus `change_claimed: false` in the assertion's
  actual. It is never a silent pass: `true` *and* the default still require the
  change, and the event that really matters is then asserted on its own
  (`assert_log` with `timeout_ms`, or a `wait_for`). Combine it with
  `settle: fast` when the wait for a settle would only burn the budget, as
  `scenarios/a11y-probe.yaml`'s async Back tap does.
* Strict settle does *not* require pixels to change. `expect_change: true` on a
  `tap`/`type`/`key`/`back` step is the opt-in that does: `pixels_changed:false`
  then fails with `ASSERTION_FAILED` / `details.reason: "expect_change"`.
  `expect_change: true` + `settle: fast`/`content` is rejected at parse time. Use
  it for any flow whose point is that a control did something.
* **Unhandled input is a settled observation, not a timeout (REL3H).** When
  *every* event of an action was delivered and acknowledged
  `finishInputEvent(handled) = false` and the app drew nothing, the strict settle
  ends immediately with `settle: {mode: "strict", settled: true, reason:
  "unhandled_input", bound: "unhandled-input", pixels_changed: false}` (the live
  reply and every step JSON carry it; REL3E's `handled: false` hint still names
  the clickable neighbour). Nothing consumed the input, so the unchanged screen
  *is* the outcome - a pass for the delivery rule only: an assertion after it
  still sees the unchanged screen, and `expect_change: true` fails on
  `pixels_changed: false`. If any event was handled, or the ack list is short
  (unknown, never "not handled"), the normal settle applies. The shortcut binds
  only a sample taken *after* the gesture's last ack (so the handler had
  finished) that stays on the same draw for one confirmation window, so a
  handler's posted side effect (`post()` + `setText`) is caught by the normal
  rule instead of settling on the pre-change screen (REL3H2).
* **An unhandled input is never a *silent* pass (REL3H2).** A step that
  passes with `input.handled: false` also carries a structured warning -
  `INPUT_UNHANDLED` in the step JSON's `warnings[]` **and** in the verdict's
  `provenance.warnings[]` - naming the step, the acked events and (when there is
  one) the clickable neighbour. The status stays `pass`: the warning says the
  step made no change claim, not that it failed. Two scenario fields decide what
  you get instead:
  * `expect_handled: true` - a claim: the app must consume this gesture. An
    unhandled ack fails the step with `INPUT_NOT_HANDLED` (error class
    `assertion`, `details.reason: "expect_handled"`, plus the target and the
    settle record). Use it on every tap whose point is that a control reacts; a
    green `pass` then means the control really took the press. If the guest acks
    no complete set of events the claim cannot be verified and the step is
    `unsupported` (`UNSUPPORTED_ASSERTION`), never a silent pass.
  * `expect_handled: false` - the annotation "this press is a no-op on purpose":
    it silences `INPUT_UNHANDLED` and changes nothing else (a handled event is
    still fine).
  * `type` with no focused field is stricter still: when the tree names no
    focused node and the ack list is complete, non-empty and every ack is
    unhandled, the step fails `INPUT_NOT_HANDLED` (`details.reason:
    "no_focused_field"` with the acks, `focused_node` and a hint to tap the
    field first, and `details.no_focused_editor` when the focused view has no
    editable connection) even without `expect_handled`. Partially handled input
    keeps its measured result.
* A step that provokes no draw at all *and was handled* (or whose acks are
  unknown) cannot settle and ends as `TIMEOUT`
  (`reason: "no-draw-after-action"`). A content settle whose signature keeps
  changing ends as `TIMEOUT` (`reason: "content-not-stable"`). Both are
  non-passes.
* **A settle that timed out is never a pass.** In a scenario the step is
  `status: timeout` with `error.code: TIMEOUT` (error class `infra_timeout`);
  on the live channel (`raydo_tap` & co.) the reply is `status: timeout` with
  `details.reason: "settle_timeout"`, `details.settle`, the delivered facts in
  `details.delivery` and the same evidence at the top level of `details`
  (`handled`, `state_changed`, `first_change_ms`, `acks`). The hint says the
  input landed and suggests re-observing (`raydo_observe_tree`) or
  `settle: "content"`. `settle_timeout_ms` moves the deadline; it never turns a
  still-changing screen into a pass.
* `animations: off` is *not* the answer for an app that animates in its own code
  (RN `Animated`, a custom `ValueAnimator`, a spinner). It only zeroes Android's
  three framework animation scales. Use `settle: content` for those screens.

**Animated screens: the recipe.**

* **Strict** is the default for every action and the only rule that proves a
  pixel/full-tree observation. On a screen that animates forever it ends as
  `TIMEOUT`; the failing step's error `details` name what kept the screen
  changing — `infinite_animators` (running animator callbacks),
  `active_view_animations` (views with an active animation) and
  `changing_regions` (draw regions/views still moving) — and the hint suggests
  `settle: content` or `animations: off`.
* **`settle: content`** is the honest rule for a screen whose pixels keep moving
  while its UI tree is stable (a React Native `Animated` timeline, a shimmer or
  an indefinite `ProgressBar`). Put it on the action or `launch`/`capture` that
  needs the stable tree; `wait_for` and `assert_*` accept it explicitly and fall
  back to it by default. It never backs pixel or `bounds` claims.
* **`settle: fast`** is for probing only: one fresh sample, immediately. It
  never backs an assertion and is rejected on `wait_for`/`assert_*`/`capture`.
* **`animations: off`** zeroes Android's framework animation scales at launch,
  so framework ripples, `ValueAnimator`/`ObjectAnimator`/`StateListAnimator`
  and `RenderNodeAnimator` press animations do not delay a functional check. It
  does not stop app-driven loops (RN `Animated`, custom update-listener
  animators); those still need `settle: content`. Do not use it when the test is
  about animation/transition/ripple behaviour.
* **Target resolution is fresh for selector-based inputs.** Selector taps
  (including exact-text `tap: {text: ...}`) and `long_press` resolve their point
  on one fresh fast traversal of the current tree before acting (never the
  previous step's cached bounds), then apply the post-action settle rule you
  requested. If that traversal returns `NO_FRESH_TREE` under `settle: strict`
  or `settle: fast`, the target falls back to the session's bound tree
  (`resolve_kind: "bound-cache"`); under `settle: content` the error is returned.
  `type` and `key` inputs have no point selector (keys go to the focused window,
  text goes through the IME), and a plain `swipe` uses explicit points. The
  reply's `timing.input` (or input timing) records `resolve_kind`
  (`fresh-fast` or `bound-cache`), `resolve_ms` and `resolve_age_ms` (age of the
  resolved tree sample when the input began), alongside `guest_command_ms`,
  `absorb_ms`, `input_ack_ms` and `settle_estimate_ms`.
* **On-screen keyboard.** The software IME uses the measured phone geometry: 883 px portrait and 686 px landscape at 1080x2400 and 420 dpi, derived from dp for other display densities and sizes. The same keyboard rectangle drives IME insets, insets animation, `adjustResize`, `adjustPan`, `adjustNothing`, dialogs above the keyboard, the services IME window frame, the UI tree, a plain keyboard drawing, and `raydo view`. A tap, swipe or long press inside the visible keyboard area is consumed by the IME and never reaches the app below (the reply says `settle.handled_by: "keyboard"` with a `warning`); `text` and `key` remain the typing paths, and the drawn keys do not type. The old hardware-keyboard toolbar state is a session option: `raydo_service_ctl {module: "ui", op: "set_ime_mode", args: {"mode": "toolbar"}}` or scenario `service_ctl: {module: ui, op: set_ime_mode, args: {mode: toolbar}, expect: {ok: true, ime_height: 126}}`. `mode` is `full` (aliases `phone`, `soft`) or `toolbar` (alias `hardware`); the toolbar is 48 dp tall. Set the mode before showing the keyboard.

**Assertions and `timeout_ms`.** `assert_text`, `assert_visible`,
`assert_not_visible` and `assert_state` honour `timeout_ms`: with it they poll
fresh settled observations until the condition holds or the deadline passes;
without it they evaluate the frame the previous step bound (one observation, no
extra traversal). A scenario that cannot prove its claim must fail.

**Occlusion contract (v0.8.0).** A node covered by a later-drawn opaque sibling
subtree is marked `occluded: true` and is not user-visible for selectors or
assertions. `assert_not_visible` and `assert_state {visible: false}` first check
whether any user-visible, non-occluded match exists: if one does, the assertion
fails even when an occluded match appears earlier in the tree. Only when no
visible match exists do they pass on an occluded node; that passing actual
includes `occluded: true` and its message says the node is occluded.
`assert_visible`/`assert_text`/`tap` on a selector that matches only an occluded
node fail with `ELEMENT_OFFSCREEN`.

`settle` on an assertion therefore takes effect **only together with
`timeout_ms`**: without a timeout there is no second observation to make, so the
assertion reads the already-bound frame exactly as before (its `settle` record
reports the rule that frame was bound with, not the one the step named). We keep
that shape because it adds no default latency to the common case; spell out
`timeout_ms` whenever you need `settle: content` (or want the assertion to wait
at all).

**Two coordinate spaces.** Tree bounds, `tap` `x`/`y`, `assert_region` and
`region_masks` are **display** pixels (1080x2400 on the API-34 profile). A
captured PNG is the display's application area, so its own `(0,0)` is at
`frame.display_origin` (`[0,128]` there). `assert_region` converts internally; a
PNG pixel written where a display pixel belongs fails loudly with both
rectangles in the diff.

**Expectations.** `expectation: pass` requires a pass. `expectation: fail`
requires exactly `fail` — `unsupported`, `timeout` and `crash` do not satisfy
it. `expectation: non_pass` accepts any non-pass. If a negative scenario
"passes", the runner is broken; report a harness bug.

**Read the evidence.** `--artifacts out/<name>` writes `verdict.json`,
`steps/NN-*.json`, frames and events. `verdict.json` carries both `verdict` and
`status` (the envelope's field name), and every assertion echoes `expected` and
`actual` on a pass as well as a failure, so the artifacts say *what* was checked.
A `capture: {name: x}` step writes `frames/<seq>-x.png` and adds
`captures: {"x": "frames/<seq>-x.png"}` to the verdict. On a non-pass, read the
step file for the first failing step, its `error.code`, the diff and the linked
frame. Reusing another run's `--artifacts` directory is `INVALID_ARGUMENT`
(`--overwrite` replaces it).

**Screenshots are compressed, losslessly.** A capture is a PNG with real deflate
and adaptive row filtering: the same pixels as the compositor's buffer (region
and frame assertions decode it, so nothing about them changed) in roughly
**60-100 KB** instead of the old 10.4 MB stored-block file. `png_bytes` in the
reply says which. Read the file for exact pixels:
`raydo observe --screenshot out/counter.png`.

**In an MCP reply `screenshot: true` inlines a bounded preview.** `raydo_observe`
(and any tool that returns a screenshot) inlines at most 1280 px on the long
side and 512 KiB (`RAYDO_MCP_PREVIEW_MAX_SIDE`, `RAYDO_MCP_MAX_IMAGE_BYTES`); a
1080x2400 capture arrives as a 576x1280 PNG plus the path of the lossless file.
Use the file when you need to compare pixels, and the inline preview for "is it
the right screen". A path-valued screenshot (`screenshot: "<path>"`) writes the
file and returns no inline image; it reports the path metadata only.

**Ask the observe verb for the frame you just read.**
`raydo_observe_tree {"screenshot": true}` (or `screenshot: "<path>"`) writes a PNG
of the tree's own frame and returns its absolute path, `display_size` and
`display_origin` in the same reply — `png_x = display_x - display_origin.x`, the
same offset the input channel applies. `screenshot: true` lands under the
session's artifacts (`<artifacts>/screenshots/`), so it is reachable from any cwd.
On a placeholder frame (window exists, app content never mounted) the answer is
`NO_FRESH_FRAME`, never a splash PNG presented as the app.

### Google Play services / scripted FCM (`gms`)

`gms` is `off` by default and costs nothing then: no synthetic package, UID, SEND grant, Messenger node, connection, broadcast hook, process, timer or implicit attach. Absence stays the default; an app that probes absent Google Play services raises the informational `gms_probed` prompt (`none_required`) and Raydo never attaches `gms` automatically. Attach it explicitly at launch (`raydo_launch {"apk": "...", "services": [{"id": "gms", "profile": "scripted", "config": {"fcm": {"token": "raydo-test-token"}}}]}`) or hot (`raydo_services {"op": "attach", "id": "gms", "profile": "scripted"}`).

`stub` installs the same synthetic package, SEND reservation and service, but every FCM request returns top-level `unsupported:true`, and `set_token`/`push` are refused. `scripted` serves the configured token reply, delivery acknowledgements and data-only push. Both attach profiles install an unsigned synthetic `com.google.android.gms` (versionCode `230000000`, targetSdk 34) with `com.google.android.c2dm.permission.SEND` reserved and granted only to that package, plus the exported service `com.google.android.gms.fcm.RaydoFcmService` for `com.google.android.c2dm.intent.REGISTER`. It is not real Google Play services, never claims a Google signature (`spoofed_signature:false`; `isGooglePlayServicesAvailable` stays `9`), and an attached profile is labelled `gms:scripted(fcm)` or `gms:stub(fcm)` in the module report and verdict note; `off` has no attached label. Detach removes only the owned package, grant, node, bindings and pending state.

| control op | arguments | effect |
|---|---|---|
| `status` | none | profile, `label`, `synthetic_package`, `version_code`, `service`, `fcm.token_set`, `pushes`, `pending_acks`, `rejected_acks`, `spoofed_signature:false`; never prints a token |
| `set_token` | `{token}` | scripted only; validates a non-empty token (at most 4096 UTF-8 bytes) and returns status; refused on stub and off |
| `push` | `{data:{string:string}, from?, message_id?}` | scripted only; closed schema, data capped at 4096 UTF-8 bytes, unknown/reserved protocol keys rejected; queues a data-only `com.google.android.c2dm.intent.RECEIVE` from the synthetic GMS sender and returns `{matched, package, message_id}` |

```
raydo_service_ctl {"module": "gms", "op": "status"}
raydo_service_ctl {"module": "gms", "op": "set_token", "args": {"token": "raydo-test-token"}}
raydo_service_ctl {"module": "gms", "op": "push", "args": {"data": {"alpha": "one"}, "message_id": "msg-1"}}
```

**Permission boundary and no cold start.** `push` sends from the synthetic GMS UID holding SEND to the primary package. Only eligible receivers in the live running app process are queued: exported receivers whose required permission the synthetic GMS holds (or that require none). Private receivers and receivers requiring another permission stay at zero, a denied receiver or failed enqueue counts zero, and `matched` counts only transactions actually queued for this push. `push` never starts a stopped process, service or app; a push with no eligible delivery returns `matched: 0` and records no pending ack ID. Pending IDs are capped at 64 entries, bound to their target UID and package, and cleared on detach or target death; a duplicate pending ID is rejected before dispatch.

**Unconfigured token.** Omitting `fcm.token` leaves the token unset (`fcm.token_set: false`); a `what=1` token request answers nested `data.error: "SERVICE_NOT_AVAILABLE"`, never a synthetic default token. Delete requests, `gcm.topic` subscriptions and topic scopes also answer `SERVICE_NOT_AVAILABLE`. `set_token` changes only the scripted reply; it is not a real FCM registration. A stub request returns top-level `unsupported:true`, never a token or success.

**Queued, acknowledged and app-observed are separate.** `push` returning `matched > 0` proves only that the Session Controller queued a RECEIVE transaction for a live receiver. An accepted `what=2` ack (matching `google.message_id`, top-level `ack:true`) proves the app's receiver sent a matching ack for a queued ID once; replay, unknown and wrong-caller IDs get `ack:false` and increment `rejected_acks`. An app's own UI or log after processing the broadcast proves app-observed delivery; neither a queue count nor an ack alone proves display or `onMessageReceived`. Assert the app-side effect separately.

**Unsupported and limits.** The scripted module does not implement legacy `com.google.iid.TOKEN_REQUEST`, `com.google.android.gms.iid.IMessengerCompat`, RPCs `what=3/4/5` or unknown `what`, notification messages, notification display/click/dismiss handling, real FCM/GCM transport, Firebase Installations (FIS) IDs/auth tokens/app IDs, Google signature validity, Play Integrity/SafetyNet, Play Billing, Play Store/Review/Asset Delivery or other genuine Google services. Real `FirebaseMessaging.getToken()` needs an HTTPS FIS exchange to Google and stays unsupported offline; the framework-only probe exercises the scripted Messenger reply, not real SDK registration. `isGooglePlayServicesAvailable` stays `9` (`SERVICE_INVALID`). See `docs/PLAY_SERVICES_PLAN.md`.

#### Opt-in stock microG profile (`gms: microg`)

`gms: microg` is explicit opt-in and never the default. Fetch the stock pair with
`tools/gms/fetch-microg.sh`: microG Services `v0.3.18.252432`
(`com.google.android.gms-252432036.apk`, package `com.google.android.gms`, versionCode
`252432036`, versionName `0.3.18.252432`, SHA-256
`1094fa60ace2367ac52bd08d1bd4f33fa8144ba930e355121b28234b8ebbf382`) and microG Companion
(`com.android.vending-84022636.apk`, package `com.android.vending`, versionCode `84022636`,
versionName `0.3.18.40226`, SHA-256
`3f1bde2f72bca746fbb53b61a32c2a85fcb026f886ee96d6fe9a05de9a6c6d5b`). Both APKs must carry
exactly one signer certificate with SHA-256
`9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165`. The script validates
signer, package, version and digest in full before it publishes to the private cache. Raydo
never ships or enables these APKs, and no default Session reads the microG cache.

- **Guest sockets offline, and exclusive:** `gms: microg` requires `network: off`. Raydo rejects
  `gms: microg` while `network` is attached, and rejects `network` while `gms: microg` is
  attached, in both directions for launch and live attach (`attach`/`attach_live`), before
  APK inspection or state mutation. It rejects multiple `gms: microg` entries, any other
  `gms` profile in the same Session in either order, and any `microg` config or FCM token.
  An attached `webview` follows the Session network rules: `network: off` blocks
  non-loopback page requests and WebSocket handshakes (and WebRTC UDP), `network: real`
  routes them through the Session network namespace, and the `network` deny list blocks
  matching hosts for HTTP(S), WebSocket and DNS. `webview` attaches automatically when the
  app needs it; in a `gms: microg` Session it runs offline with only loopback allowed.
- **Identity before activation:** Raydo inspects both APKs before host mutation: exact
  package pair, version floor (`252432036` / `84022636`), full v2 signature verification
  against the pinned release signer, and approved `fake-signature` metadata resolved from
  resources. Activation requires both verified packages installed with matching installed
  UID, file SHA-256 and single stored signer certificate digest. Missing, untrusted,
  rolled-back, substituted or forged records fail closed. A single pending package never
  activates or spoofs. Detach removes both packages and restores prior permission state.
- **Labelled reply-only signature emulation:** when active, `getPackageInfo` and
  `getInstalledPackages` return the approved fake certificate only for
  `com.google.android.gms` and `com.android.vending`, only to the nonzero primary package
  UID, and only with a signing flag (`GET_SIGNATURES` or `GET_SIGNING_CERTIFICATES`).
  Stored PMS records, package tables and `checkSignatures` stay real. Every verdict row for
  the active module carries `fidelity_label: gms:microg+spoofed-signature`, including failed
  operations. Ordinary and `scripted` Sessions never spoof and carry no microG label.
- **Narrow verified broker grant:** verified active `com.google.android.gms` receives
  `android.permission.UPDATE_APP_OPS_STATS` only when its manifest declares it.
  `com.android.vending` never receives it, and Raydo clears the grant on deactivation or
  detach. The grant supports verified microG cross-UID AppOps proxy attribution for fused
  location; it never bypasses the client app's own location permission.
- **Failure modes:** absent or untrusted pairs fail closed (`isGooglePlayServicesAvailable`
  returns `9` / `SERVICE_INVALID`, no fused bind or location delivery, no microG verdict
  label). Active microG without the client app's location grant returns `SecurityException`;
  a Session location permission `none` or a disabled location setting returns `last=null`
  and no updates. A concurrent two-Session proof passed `34/34` steps per Session with no
  cross-delivery, label leak, egress, check-in or retry. Scripted FCM remains unchanged
  (`total=8 passed=3 pinned_failed=5 failed=0 skipped=0 unsupported=0 false_pass=0
  expectation_mismatch=0`).

```
raydo_launch {"apk": "...", "services": [{"id": "gms", "profile": "microg"}]}
raydo_services {"op": "attach", "id": "gms", "profile": "microg"}
```

Isolated measurements (MG8, container tier, binaries built from `98d19d1b1`, not the final
v0.10.0 runtime: `12/12` batches, `300/300` valid samples, `0` failures, `off_work=0`; timings pool all recorded Sessions:
`N=30` Sessions / `120` warm ops at `c=1`, `N=150` pooled Sessions / `600` pooled warm ops at
`c=5`):

| arm | key measurements |
|---|---|
| `reference` vs `scripted-fcm` | No failed gate and no measured regression on evaluated scripted-FCM latency/idle-CPU metrics within spread: `c=1` launch `372.77` vs `371.99` ms, warm callback `18.00` vs `18.00` ms, 60 s idle CPU `13` vs `13` ticks; `c=5` launch `382.53` vs `378.50` ms, warm callback `18.00` vs `18.00` ms, warm op `44.64` vs `46.22` ms. |
| `microg-installed-unused` | `gms:off`, zero off-work; pooled install cost `792.43` ms (`c=1`, `N=30`) / `1167.46` ms (`c=5`, `N=150`); 60 s idle CPU `7` (`c=1`) / `19` (`c=5`) ticks. |
| `microg-active` | Pooled cold first fix `2558.58` ms (`c=1`, `N=30`) / `3126.18` ms (`c=5`, `N=150`), cold tap-to-callback `48.03` (`c=1`) / `171.17` (`c=5`) ms; warm dispatch-to-callback `2.00` ms median / `3.00` ms p95 across `120` (`c=1`) and `600` (`c=5`) pooled updates; 60 s idle CPU `7` (`c=1`) / `23` (`c=5`) ticks; idle PSS `141.1` (`c=1`) / `309.7` (`c=5`) MiB. |

Limits: there is no Play Store or networked GMS. The reports contain `egress_attempts=0` and
`retries=0`, but the workload writes them as constants; they are not measurements. The container
sampler reports `wakeups: null` because the counter is unavailable and reports voluntary
context switches instead. Callback timings use ms-resolution logcat stamps. The 60 s idle
phase covers batch 1 rep 5 per concurrency.

#### Separate first-use service disclosures (`media.session`, `security.keystore`)

The first-use auto-attach of `media.session` and `security.keystore` is independent of
microG and of `gms`. Neither service attaches `gms`, and neither is a microG feature. Both
are proven in their own isolated container batches (MA, binaries built from `98d19d1b1`,
not the final v0.10.0 runtime: `4/4` batches — `media/c1`,
`media/c5`, `keystore/c1`, `keystore/c5` — `100/100` valid samples, `off_work=0`, `0`
failures):

- **`media.session`:** an omitted module stays `off` with zero session state. The first
  valid authenticated `ISessionManager.createSession` transaction attaches it `scripted`
  once and reports `auto: first media.session transaction`. Malformed or unrelated calls
  leave it `off`; explicit specs (including `off`), manual attach and detach always win.
  Unused arms report `media.session:off`, `off_work=0`, zero active events, and do no module
  work. Omitted first-use matches explicit-attached: `c=1` first-call median `462.70` vs
  `453.97` ms, warm CPU `26` vs `25` ticks, PSS `231.27` vs `231.55` MiB; `c=5` first-call
  median `454.32` vs `454.62` ms, warm CPU `164` vs `165` ticks, PSS `376.72` vs `378.64`
  MiB. Explicit-off refusal latency is kept separate from active latency: `462.79` ms
  median (`c=1`) and `454.50` ms (`c=5`).
- **`security.keystore`:** an omitted module with no inherited `RAYDO_ART_KEYSTORE` stays
  `off` with a lightweight `AndroidKeyStore` first-use hook and zero vault, file, crypto or
  owner work. The first authenticated `raydo.keystore` transaction attaches it `real` once
  and reports `auto: first security.keystore transaction`. Explicit `real`/`off` or
  inherited values always win. Unused arms report `security.keystore:off`, `off_work=0`,
  and zero vault directories/files/bytes. Omitted first-use matches explicit-attached on
  evaluated latency, CPU, and memory metrics: `c=1` launch/first-use median `320.45` vs
  `321.50` ms, warm PSS `208.30` vs `209.93` MiB, one `221`-byte vault file per Session;
  `c=5` median `338.89` vs `332.97` ms, warm PSS `352.65` vs `351.73` MiB (non-zero `c=5`
  physical file/vault totals are withdrawn because five workers scanned one shared root;
  unused vault counts remain verified `0/0/0` at both `c=1` and `c=5`). Explicit-off refusal
  latency is kept separate: `315.19` ms median (`c=1`) and `331.76` ms (`c=5`).

Both explicit-off negative twin scenarios fail with the expected `ASSERTION_FAILED`.
`wakeups` is `null` in the container sampler; voluntary context switches are reported
instead.

### Clipboard (`core` controls)

`core` owns `IClipboard` (`crates/raydo-services/src/clipboard.rs`). An app's
copy and paste use the framework's own `ClipData` bytes, and the agent controls
read and write the same store through `raydo_service_ctl` or scenario
`service_ctl`:

| op | args | effect |
|---|---|---|
| `clipboard_set` | `{text}`, `{uri}`, or `{text, html}` (`html` needs `text`); optional `label` | store one clip with MIME type `text/plain`, `text/uri-list` or `text/html`; `set: true` and `listeners_notified` are returned |
| `clipboard_get` | none | read the stored clip: `present`, `label`, `mime_types`, `item_count`, `has_text`/`has_uri`/`has_intent`, `text`, `html`, `uri`, `source` (null when absent) |
| `clipboard_clear` | none | clear the clip; returns `present: false`, `cleared`, `listeners_notified`; listeners are told only when a clip was present |

The module reply `value` carries the result. Agent-set clips have source
`dev.raydo.agent`. `clipboard_set` refuses missing or empty content, non-string
values, unknown fields, `uri` mixed with `text` or `html`, and `html` without
`text` (`SERVICE_MODULE_REJECTED`, reported as `INVALID_ARGUMENT`). Android's
`ClipData.Item` throws `IllegalArgumentException` for HTML without plain text, so
no app could read that clip. Registered `IOnPrimaryClipChangedListener`s get
real oneway `onPrimaryClipChanged()` binder callbacks after a set, or after a
clear that removed a clip. Scenario: `scenarios/clipboard-controls.yaml`;
negative twin: `scenarios/negative/clipboard-controls-wrong.yaml`.

### Accessibility services and overlays (`accessibility`)

The `accessibility` module is `off` by default and costs nothing then: the app's
`AccessibilityManager.isEnabled()` is false (enabled bit 0 of
`IAccessibilityManager.addClient`'s state word), so apps send no accessibility
events and register no interaction connection. It is true exactly when an
accessibility service is enabled (service enabled below or an `accessibility`
spec with a non-empty `enable` list), when a session explicitly attaches it
with `config: {introspection: true}`, or on a Flutter app: an APK that bundles
`lib/x86_64/libflutter.so` or `lib/arm64-v8a/libflutter.so` auto-attaches
`accessibility` (`real`, `config: {introspection: true}`) at launch so Flutter's
`AccessibilityBridge` publishes semantics under UiAutomation-style
introspection; the launch reply's `modules[]` row carries
`auto: "APK bundles lib/x86_64/libflutter.so"` (or the arm64 path) and
`details` with `enabled: false` (no service is bound). That bit does not change
`Settings.Secure.ACCESSIBILITY_ENABLED` (still `"0"` by default). Attach the
module (`real`, `hot`) and **enable** a service, which is what the Settings
switch does (a `Settings.Secure` write, not the consent screen), and the module
binds it like `AccessibilityManagerService`: the service's `onServiceConnected`
runs in the app, and it may live in **any installed package**. A service whose
package has no process gets one from the bind alone (a service process, no
activity), so a service in an `extra_apks` package reading the app under test is
the normal two-package case.

```
services: [{id: accessibility, profile: real, config: {enable: []}}]
raydo_service_ctl {"module": "accessibility", "op": "enable",
                  "args": {"services": ["pkg.of.service/.MyAccessibilityService"]}}
raydo_service_ctl {"module": "accessibility", "op": "status"}
raydo_service_ctl {"module": "accessibility", "op": "list_events", "args": {"type": 32}}
raydo_service_ctl {"module": "accessibility", "op": "disable"}
```

What a bound service gets, and how to see it:

* **Overlay windows.** `TYPE_ACCESSIBILITY_OVERLAY` is accepted only on the token
  the bind handed the service (`init`); any other context gets
  `BadTokenException`. Overlays sit above apps (layer 31) and a tap goes to the
  topmost touchable window under the point, so a tap on a bubble reaches the
  service and a tap beside it reaches the app. `status.windows[]` lists every
  window of the session with `type` (4 = accessibility overlay), `process`
  (which guest process owns it), `flags`, `touchable`, `focusable`, `bounds`.
  `assert_windows` and the UI tree describe the **foreground process only**: the
  overlay of a service process is read from `status.windows[]`.
* **Reading other apps.** `getWindows()`, `getRootInActiveWindow()`, node
  queries and `performAccessibilityAction` go to the window's own interaction
  connection, in the same or in another process, gated by the capabilities the
  service declares (`canRetrieveWindowContent` plus
  `flagRetrieveInteractiveWindows` for the window list). A service without them
  gets the AOSP refusal (an empty window list, `null` nodes), never the data.
  A binder transaction is limited as on Android (about 1 MiB, half of that
  one-way): a 315 KiB node list crosses processes, a bigger one fails on the
  sender with `TransactionTooLargeException` and a service waiting for it times
  out after 5 s, exactly as on a device.
* **Events.** The events apps send reach `onAccessibilityEvent` after AOSP's
  filter (event-type mask, package names, importance, data sensitivity), with the
  service's connection id. `system.notifications` builds
  `TYPE_NOTIFICATION_STATE_CHANGED` for the notifications it posts. `list_events`
  rows say `delivered` or `dropped_by` (`not_bound`, `event_types`,
  `package_names`, `not_important`, `data_sensitive`, `unsupported_payload`,
  `unsupported_record`, `malformed`), `{"type": T}` adds `for_type {seen, any_delivered,
  dropped_by}` and `{"dropped_by": "reason"}` keeps only the events dropped for that reason (a
  deterministic claim: the events sent before the service bound are `not_bound`). `notificationTimeout` coalescing is not modelled: events arrive at
  once.
* **Screenshots and gestures.** `takeScreenshot` returns the composited frame
  (333 ms between requests; a `FLAG_SECURE` window answers the secure-window
  error code) and `dispatchGesture` is paced over the stroke's own timeline.
  A gesture goes to the touchable window under its first point (never a focused
  window elsewhere); one with no touchable live window under that point is
  cancelled (`onPerformGestureResult(sequence, false)`), publishes no events,
  and reports `accepted: false` in the module status.
* **Service process death.** When the bound service's process dies the module unbinds it:
  `status.service_bound` is false, its overlay windows and references are gone, and the events
  apps send afterwards are `not_bound`. It is bound again only when the enable set changes.
* **Not modelled.** `isAccessibilityTool` is not parsed, so a data-sensitive event is never
  delivered (`data_sensitive`); AOSP delivers it to accessibility tools.
* **One service.** The first enabled service binds; every further one is listed
  in `status.not_bound` with `reason: "single-service limit"`.
* **Refused, not faked.** `performGlobalAction` presses Back; HOME, RECENTS and
  NOTIFICATIONS are refused naming the system app they need. The `global_action`
  control op always refuses with that reason.

Pitfalls: tapping or swiping on an overlay owned by a service process cannot be
settled by the app's own draw, so give such a step `settle: content`; a handler
that re-lays the overlay out on every `MOVE` makes the guest batch the stream and
only the first sample's position survives, so move the window on `ACTION_UP` (or
read `getRawX()` at `UP`).

### Multi-window, freeform & PiP (`multiwindow`)

`multiwindow` (`off` by default / `real`, `hot` attach, no `stub`/`scripted`
profile) mutates real `WmsState` task bounds and delivers `Configuration` +
`onMultiWindowModeChanged` / relaunch per `android:configChanges`. Attaching
it also publishes the `android.software.picture_in_picture` feature.

| control op | arguments | effect |
|---|---|---|
| `enter_split` | `{top, bottom, orientation?, ratio?}` or `{position?, ratio?, task?}` | two-activity multi-resume split (`top` focused/top-resumed, tap routes focus) or single-task split (`ratio` in `0.2..=0.8`) |
| `resize` | `{ratio, position?, task?}` | move the split divider (`0.2..=0.8`) and deliver new task bounds + `Configuration` |
| `enter_freeform` | `{bounds: [l, t, r, b], task_id?, activity?}` | put the task in `WINDOWING_MODE_FREEFORM` (display px, inside display frame, `>= 220dp` per side; `appBounds == bounds`, recomputing `smallestScreenWidthDp` and `orientation`) |
| `move_resize` | `{bounds: [l, t, r, b], task_id?}` | move/resize the active freeform task with the same bounds validation |
| `exit` | `{task?}` (or `{}`) | restore `WINDOWING_MODE_FULLSCREEN` (two-activity split keeps `top` fullscreen and finishes `bottom`) |
| `enter_pip` | `{}` | pin the foreground activity in `WINDOWING_MODE_PINNED` (2) at the stock PiP default bounds using its stored `PictureInPictureParams` (or stock defaults), pause it with `autoEnteringPip=true` and send the mode-2 window update; refused while a split or freeform is active, when the activity manifest lacks `supportsPictureInPicture`, or when nothing is resumed |
| `expand_pip` | `{}` | expand the pinned task back to fullscreen: clear its bounds, raise and focus it, resume its activity and send the mode-1 window update |
| `close_pip` | `{}` | close the pinned task: clear its bounds and menu, finish its activity and send the guest finish command |
| `pip_action` | `{index: i32}` (0-based) | fire the enabled remote action at `index` from the pinned activity's `PictureInPictureParams` through its `PendingIntent`, dismiss the menu and report the delivery result; refused for a disabled action, an out-of-range index, or a missing or cancelled sender |
| `status` | none | current mode (`fullscreen` / `single_task` / `two_activity` / `freeform` / `pinned`), panes, bounds, dp sizes, resumed/focused flags, and the pinned `pip` snapshot (task, bounds, params, menu state) only while pinned |

```
raydo_service_ctl {"module": "multiwindow", "op": "enter_freeform", "args": {"bounds": [120, 200, 720, 1000]}}
raydo_service_ctl {"module": "multiwindow", "op": "move_resize", "args": {"bounds": [240, 500, 960, 1500]}}
raydo_service_ctl {"module": "multiwindow", "op": "exit"}
raydo_service_ctl {"module": "multiwindow", "op": "enter_pip"}
raydo_service_ctl {"module": "multiwindow", "op": "expand_pip"}
```

While a task is pinned, `raydo_observe` / `raydo_observe_tree` include a `pip`
snapshot (`mode`, `active`, `task_id`, `activity`, `process`,
`windowing_mode`, `in_picture_in_picture_mode`, `bounds`, `app_bounds`,
`menu_open`, `menu`, `source_rect_hint`, `params`); the key is absent when no
task is pinned. `menu` holds `{open, bounds, items}`; each item has `kind`
(`close`, `action`, `expand`), `bounds`, `enabled`, `title`, and actions also
have a 0-based `index`.

The host draws the PiP menu strip (48dp at the bottom of the pinned window:
close, actions, expand) as a C1 overlay layer `raydo-pip-menu` above all
windows. A tap in the pinned window toggles the menu, a tap outside closes it,
and a tap on a menu item runs close, `pip_action`, or expand. A swipe that
starts on the pinned window or its menu drags the window within the display
insets and snaps it to the closest horizontal edge; a swipe outside an open
menu dismisses it. The launcher consumes these gestures before guest input and
reports `gesture.handled_by: "pip"` with `settle.bound: "host-pip"`; a disabled
action is consumed and leaves the menu open. The reply waits for the screen that
shows the result. An action and expand wait for a draw of the app after the
gesture, close waits until the window is gone, and a menu or move gesture binds
a tree and a picture taken after it. If that does not happen in time, the reply
says `settled: false`, `settle.bound: "timeout"` and the `settle.reason` (for
example `no-draw-after-action` when the app does not react to the action). `close_pip` and the close menu
item fire the enabled custom close action (`setCloseAction`) before finishing.

On the Home key, a resumed fullscreen activity with
`setAutoEnterEnabled(true)` enters PiP before Home shows. The pinned task stays
above Home windows. Without auto-enter, Home sends a `user_leaving=true` pause
so `onUserLeaveHint` / `onPictureInPictureRequested` can enter PiP before the
activity stops. Without either path the activity stops normally.

Honest limits: `resizeableActivity=false` targets are refused
(`UNSUPPORTED_ACTIVITY_NOT_RESIZABLE`); empty, inverted, off-display, or
smaller-than-`220dp` bounds are refused (`SERVICE_BAD_REQUEST`); secondary-process
`enter_freeform` is unsupported; active split or freeform blocks display
`rotate` (call `exit` first); active split or freeform also blocks `enter_pip`,
and a pinned task blocks split/freeform controls until `expand_pip` or
`close_pip`. PiP entry requires the manifest `supportsPictureInPicture` flag
and keeps the stock `IllegalStateException` messages otherwise.
`scenarios/pip-lifecycle.yaml`, `scenarios/pip-home-auto.yaml`, and the
negative twins under `scenarios/negative/negative-pip-*.yaml` drive the
`pip-probe` fixture on the ART engine.

### Home screen widgets (`system.widgets`)

`system.widgets` (`off` by default / `real`, `at-launch`) serves the real
`IAppWidgetService` records, discovers installed widget providers, binds
providers, and renders RemoteViews through the guest Launcher
(`com.raydo.launcher`) AppWidgetHost. The stock API path applies to every widget,
including Compose and Glance widgets.

| control op | arguments | effect |
|---|---|---|
| `state` / `list` | none | Providers, widget records, listening hosts, lifecycle events and the RemoteViews tree (texts, clicks, collections) |
| `providers` | none | Installed app widget providers from PackageManager |
| `open` | none | Start the guest Launcher widget host activity |
| `add` | `{provider, width?, height?, update_period_ms?}` | Allocate and bind a widget, start the Launcher host, start the configure activity when declared, and send `onEnabled`/`onUpdate` |
| `resize` | `{id, width, height}` | Update widget options and send `APPWIDGET_UPDATE_OPTIONS` |
| `update` | `{id?}` | Send `APPWIDGET_UPDATE` now for one widget or every bound widget |
| `remove` | `{id}` | Delete the widget, notify the host and send `onDeleted`/`onDisabled` |
| `tap` | `{id, viewId?, text?}` | Fire the RemoteViews click PendingIntent that matches `viewId` or `text` |
| `configure` | `{id}` | Run the provider configure activity when it is declared |
| `pin` | `{provider, width?, height?, update_period_ms?}` | Pin a widget on a listening Launcher host, bind it and deliver its update |
| `period` | `{id, update_period_ms}` | Set the agent-controlled `updatePeriodMillis` for one widget (`0` stops the timer) |

`observe` (`raydo_observe_tree` / `wait_for`) shows the rendered widget nodes in
the Launcher tree. `state` shows the same RemoteViews tree per widget; the
`collections` field reports a `RemoteViewsService` adapter intent
(`kind: adapter_intent`) or a `RemoteCollectionItems` adapter
(`kind: collection_items`, with `child_count`).

```
raydo_service_ctl {"module": "system.widgets", "op": "providers"}
raydo_service_ctl {"module": "system.widgets", "op": "add", "args": {"provider": "dev.acos.fixtures.widgets.FixtureWidgetProvider", "width": 320, "height": 160}}
raydo_service_ctl {"module": "system.widgets", "op": "state"}
```

Honest state: when no Launcher host listens, `AppWidgetManager` answers as a
device without widgets for that profile. `requestPinAppWidget` returns false
and `isRequestPinAppWidgetSupported` returns false. With `system.widgets` off,
the core `appwidget` service answers empty widget queries and refuses widget
mutations with `UNSUPPORTED_ANDROID_API`. Controls reject unknown providers,
unknown argument keys, invalid sizes, negative periods and missing widgets with
`SERVICE_MODULE_REJECTED`.

Guest apps call `AppWidgetManager.requestPinAppWidget` directly; the `pin`
control covers the agent path. Provider callbacks receive the widget id,
options bundle and configure result; `RemoteViewsService` factories and
`RemoteCollectionItems` adapters render through the Launcher host. Scenarios
`widgets-lifecycle`, `widgets-config`, `widgets-collections`, `widgets-items`,
`widgets-timer`, `widgets-pin`, `widgets-request-pin`, `widgets-refusals` and
`widgets-off-honest` cover the fixture providers; each has a negative twin under
`scenarios/negative/`.

### React Native Metro dev loop (`dev_server`, `assert_tree`, `assert_js_error`)

A scenario can drive a **run-owned** host Metro server alongside a debug React
Native APK (`services: [{id: network, profile: real}]`, `needs_env: [pasta, metro]`):

```yaml
services:
  - id: network
    profile: real
needs_env: [pasta, metro]
steps:
  - dev_server: {op: start, project: fixtures/apps/rn-hello-dev, port: 8081, timeout_ms: 180000, debug_http_host: true}
  - launch: {activity: dev.acos.fixtures.rnhello/.MainActivity, clear_state: true, settle_timeout_ms: 120000}
  - assert_text: {selector: {text: {exact: "Hello Raydo"}}, text: {exact: "Hello Raydo"}, timeout_ms: 120000}
  - assert_tree: {record: before, timeout_ms: 10000}
  - dev_server: {op: edit, file: App.js, find: "'Hello Raydo'", replace: "'Hello Metro'"}
  - dev_server: {op: wait_serves, contains: "Hello Metro", absent: "Hello Raydo", timeout_ms: 120000}
  - dev_server: {op: fast_refresh, timeout_ms: 120000}
  - assert_text: {selector: {text: {exact: "Hello Metro"}}, text: {exact: "Hello Metro"}, timeout_ms: 60000}
  - assert_not_visible: {selector: {text: {exact: "Hello Raydo"}}, timeout_ms: 10000}
  - assert_tree: {not_grown_since: before, timeout_ms: 10000}
  - dev_server: {op: stop}
  - assert_no_crash: {}
```

Rules and lifecycle guarantees:

* **Owned copy, never the source tree.** `op: start` copies `project` into run
  scratch, hard-links `node_modules` (from `node_modules:`, `$RAYDO_METRO_NODE_MODULES`,
  or `.cache/rn-0.81.4/jsproject/node_modules`), refuses an already-busy `port`,
  opens the relay's host-loopback opt-in (`expose_to_guest`, default `true` — the
  `adb reverse` equivalent; `expose_ports` opens additional host ports before the
  guest starts) before the ART guest starts, and waits until
  `GET /status` answers `packager-status:running`. `op: edit` edits only the copy
  via atomic rename and fails if `find` is absent (never a silent no-op) or if
  `file` escapes the project / touches `node_modules`.
* **Fast Refresh is the default dev loop (`op: fast_refresh`).** The update
  reaches the running app over Metro's `/hot` websocket in the same JS context
  without restarting the React root; `assert_tree: {not_grown_since: before}`
  proves the single-root invariant.
* **Full `/reload` (`op: reload`) is best-effort on RN 0.81's legacy architecture.**
  `POST /reload` only reports broadcast delivery; on the legacy architecture,
  fast context recreation can race the old root's unmount and leave a doubled
  tree (`scenarios/metro-reload-full.yaml` keeps strict assertions and is
  excluded from gate matrices).
* **No orphan `node` processes.** Metro runs in its own process group
  (`process_group(0)`). `op: stop`, scenario completion, step failure, timeout,
  and `Drop` all signal the entire process group (`SIGTERM` then `SIGKILL`),
  save the log tail to `dev-server/metro.log`, and delete the scratch copy.
* **Where is Metro? `localhost:PORT`, never `10.0.2.2`.** On a phone a debug app
  reaches the dev machine through `adb reverse tcp:PORT tcp:PORT`. The Raydo
  equivalent is the network relay's **host-port opt-in**: `raydo_net {action:
  "hostport", port: 8081}` on a live session (or `raydo-netd hostport add 8081
  [--session raydo-<id>]` on the host; `dev_server: {op: start}` does it for you
  before the guest exists). The app must dial `localhost:PORT`: Raydo reports a
  stock-emulator fingerprint, so React Native's default guess is `10.0.2.2:8081`,
  an address no Raydo session routes to (and Raydo never fakes it). Point the app
  at `localhost:PORT` with React Native's own setting, `debug_http_host` in the
  app's default SharedPreferences: `dev_server: {op: start, debug_http_host:
  true}` writes it before the guest boots (or set
  `RAYDO_RN_DEBUG_HTTP_HOST=localhost:PORT` in the environment of `raydo serve` /
  `raydo launch`). Unset, nothing is written.
* **The redbox is data (`assert_js_error`, `js_error`, `bundle_unreachable`).**
  Raydo reads React Native's own error reports from the guest log (and the
  redbox dialog's text when the tree is available) into
  `{js_error: {name, message, frames: [{file, line, column, fn}],
  component_stack, kind, source, log_tail, symbolicated,
  symbolication_reason}}`. A bundle the app could not fetch (`Could not
  connect to development server`, `Unable to load script`,
  `catalyst_reload_error`, `ECONNREFUSED`) is a separate record,
  `{bundle_unreachable: {url, error}}`: no JS ran, so it is never reported as a
  JS error. A Metro build error (`SyntaxError` in a file) *is* a JS error, with
  the source file and line Metro named. Both land in `verdict.json` (`rn`) and in
  the live `raydo_logs` reply (`rn`); a non-RN app has no `rn` block at all.
* **What a dev build reports (verified on React Native 0.81.4).** An uncaught
  or `console.error`-ed `Error` is one `E ReactNativeJS` line with **no
  stack**: `[ReferenceError: ...]`, or `{ [TypeError: ...] componentStack: ... }`
  for a render error. That gives `name` and `message`. The frames, already
  symbolicated by Metro, and `kind: fatal` come from the **LogBox dialog**,
  which opens by itself for an uncaught or render error; `assert_js_error` reads
  it (`symbolication_reason: react native logbox`) and `verdict.json` keeps what
  it read. Assert while the dialog is open. LogBox is recognised only by its
  structure (a dialog window whose content view is a React Native root view), so
  an app screen or `<Modal>` showing the same words is not an error. No frames:
  `console.error(error)` (LogBox shows only a toast), and the live `raydo_logs`
  reply, which reads the log alone. A thrown non-`Error` (`throw 'text'`) has
  the text as `message`, an empty `name`, no frames and `kind: soft`.
  `console.log` / `console.warn` of an error never counts. An error-level line
  that starts with `[SomeError: ...` counts even when its brackets could be
  read as several values: `name` and `message` are then best-effort. So does a
  custom name (`[A: ...`; one with spaces or punctuation, like
  `[My Failure: ...]`, only when the line also ends with `]` or `}`), which also
  means a `console.error` string written in that shape counts.

  ```yaml
  - dev_server: {op: edit, file: App.js, find: "return (", replace: "return (("}
  - assert_js_error: {name: SyntaxError, file: App.js, timeout_ms: 60000}
  - dev_server: {op: edit, file: App.js, find: "return ((", replace: "return ("}
  - dev_server: {op: reload}
  - assert_js_error: {none: true, since_previous_step: true, timeout_ms: 60000}
  ```

  `since_previous_step` covers the lines from the step before the assertion.
  When the fix takes several steps, `since_last_js_assert: true` covers
  everything from the first step after the previous `assert_js_error`, so an
  error logged during the edits or the refresh cannot slip out of scope.
* **Source maps (`symbolicated`).** Frames from a dev bundle point at
  `index.bundle:1:483920`. Raydo maps them to source with Metro's own `POST
  /symbolicate`, then (Metro unavailable for that) the bundle's `index.map`,
  each call with a strict timeout. A `dev_server` run caches maps under
  `<artifacts>/source-maps/` per **bundle revision** (a new one per `start` and
  `edit`): an error maps from the cache after Metro stopped, and an error older
  than the latest edit is never mapped with the newer bundle. A live session
  cannot know the revision, so `raydo_logs` caches no map on disk: it remembers
  the answer per logged error, and a repeated poll does not ask Metro again (a
  failed attempt is retried after 10 s). Poll soon after the error: Metro
  answers for the bundle it serves at that moment. When neither works the
  frames are left as they are with `symbolicated: false` and a reason
  (`no metro configured`, `symbolicate_unreachable: ...`, `no map: ...`), never a
  guessed position. On a live session, frames that name no server are mapped
  only through the configured `debug_http_host`; an opened `hostport` alone is
  not enough. Columns follow Metro's convention (0-based).
* **Reload and the dev menu without a shake.** `dev_server: {op: reload}` is
  Metro's `POST /reload` and `{op: dev_menu}` Metro's `devMenu` broadcast (the
  CLI's `r` and `d`). On a live session (any Metro, or none),
  `raydo_service_ctl {module: "react_native", op: "reload"}` broadcasts
  `<package>.RELOAD_APP_ACTION` (the receiver React Native's dev support
  registers) and `op: "dev_menu"` sends `KEYCODE_MENU` (what `Ctrl+M` / `adb shell
  input keyevent 82` do); `args: {metro_port: 8081}` also sends the Metro
  command. A reload nobody receives is `UNSUPPORTED_RN` (a release build, or not
  React Native), never a pass. `dev_menu` fails unless the focused window handled
  the key or Metro had a React Native app to send to (`apps_connected: null` with
  `probe_incomplete` means the peer probe could not tell, which confirms
  nothing); `handled: true` is the window's answer, not proof the menu opened, so
  read its items with `raydo_observe_tree`. A scenario spells the same controls `service_ctl:
  {module: react_native, op: reload}` (no `services:` entry needed).
* **Host preflight.** `raydo doctor` includes a `metro` check using the same
  rule as `dev_server: start` (Node.js on `PATH` plus a `node_modules` containing
  `react-native/cli.js` and `metro/`). Missing Node or Metro is reported clearly
  as a warning with a `fix:` hint, and `tools/verify/run-matrix.sh` skips
  `needs_env: [metro]` scenarios cleanly rather than failing mysteriously.

<!-- /topic:scenarios -->

<!-- topic:errors -->
## Error codes → what to do

| code(s) | what it means | what to do |
|---|---|---|
| `UNSUPPORTED_ANDROID_API`, `UNSUPPORTED_JAVA_API`, `UNSUPPORTED_BYTECODE`, `UNSUPPORTED_NATIVE_SYMBOL`, `UNSUPPORTED_RELOCATION`, `UNSUPPORTED_BACKEND`, `NEEDS_REAL_DEVICE`, `REQUIRES_GMS`, `WRONG_ABI`, `NO_DISPLAY`, `NO_TEXT` | the engine cannot do this | read `details.api`/`details.at`/`details.symbol`/`details.reason`, avoid the API, or report unsupported. Never rewrite the app to hide it |
| `ASSERTION_FAILED`, `ELEMENT_NOT_FOUND`, `ELEMENT_OFFSCREEN`, `AMBIGUOUS_SELECTOR`, `TREE_TRUNCATED` | the app ran, a check did not hold | read the diff, re-observe the tree, fix the app or the expectation. `AMBIGUOUS_SELECTOR` means several visible nodes match: pick one with `id`/`content_desc`/`bounds` or `index` (`error.details.candidates` lists them) |
| `PLACEHOLDER_CONTENT` | the window exists but the app's own content never mounted (a bare skeleton tree **and** no frame movement: `frame.placeholder: true`, unchanged `frame_number`/`frame_seq`, identical pixels, after the whole `RAYDO_ART_FIRST_FRAME_MS` budget) | read `error.details.log_hint` (one quoted log line) and `error.details` (`nodes`, `traversals`, `waited_ms`, `budget_ms`, `frames_advanced`, `pixels_changed`); then run `raydo_inspect` and look at `native_lib_check.warnings` (`NATIVE_LIB_MISSING`) — a missing `lib/<abi>/*.so` is a common **hint**, not a proven cause. A longer timeout cannot help (the budget was already spent). Not a pass, and not an app verdict until the library or the JS bundle is fixed |
| `JS_ERROR` | the React Native app threw (redbox / LogBox) | read `details.js_error` (name, message, frames, component_stack); frames are source positions when `symbolicated` is true, otherwise `symbolication_reason` says why. Fix the JS, reload, then `assert_js_error: {none: true, since_previous_step: true}` |
| `BUNDLE_UNREACHABLE` | the debug app never got its JS bundle (Metro down, port not opted in, app pointed at `10.0.2.2`) — no app code ran | not a JS bug: start Metro, open its port (`raydo_net {action: "hostport", port: 8081}`, the `adb reverse` equivalent), point the app at `localhost:PORT` (`debug_http_host`). `details.bundle_unreachable` has `url` and the low-level `error` |
| `APP_CRASHED`, `APP_NOT_RESPONDING`, `JAVA_EXCEPTION` | the app crashed or hung | read `error.message` (exception class and message), one copy of the stack in `details.crash` (`exception`, `message`, `stack`, `root_cause`), `details.session_exit_path` for the full exit record, and `raydo_logs` (`live: false` with the persisted logcat and `crash` after death); fix the app. A crash during `wait_for` fails fast as `APP_CRASHED`, never as a timeout |
| `APK_*`, `AXML_MALFORMED`, `ARSC_MALFORMED`, `DEX_*`, `ELF_MALFORMED`, `NATIVE_*` | the build artifact is broken (includes `APK_SPLIT_INVALID`, `APK_SPLIT_MISMATCH`, `APK_SPLIT_SIGNER_MISMATCH`, `APK_SPLIT_AMBIGUOUS`, `APK_ARCHIVE_UNSAFE`, `APK_ARCHIVE_LIMIT`) | rebuild/re-sign/repackage or fix the split set, then `raydo inspect` again. Not an app verdict |
| `INSTALL_FAILED_MISSING_SPLIT` | the base APK requires splits (`isSplitRequired` or `requiredSplitTypes`) that were not supplied | pass all required config/feature splits (or the `.apks`/`.xapk`/`.apkm` archive / APK directory containing them) |
| `UNSUPPORTED_ABI` | the APK or its native splits ship native code but no `lib/x86_64/` or `lib/arm64-v8a/` entry in the device ABI list, or the sysroot lacks the stock ARM translator | rebuild with `x86_64` or `arm64-v8a`, include that ABI split, or use an SDK image whose sysroot has the stock ARM translation bridge; read `details.arm64_missing` when arm64 translation is unavailable |
| `SYSTEM_APK_MISSING` | a `real` service module's declared system app APK (`com.android.permissioncontroller`, `com.android.webview`) is not staged | read `details.module`/`package`/`missing_apk`/`staging`, stage that APK or point the module config/env at a built APK, then relaunch. Refused before any guest starts, never a fake success |
| `UNSUPPORTED_CONFIGURATION` | `network: real` was requested under the persistent Host Zygote (`RAYDO_ART_ZYGOTE=on`) | run without the zygote (unset `RAYDO_ART_ZYGOTE` and relaunch): the keeper has no session network profile, so the launch is refused before any guest starts, never run silently offline |
| `SESSION_NOT_FOUND`, `SESSION_BUSY`, `STALE_REF` | session misuse — or the session **expired**: `details.reason=idle_ttl_expired` means the server destroyed it after `details.idle_ttl_s` seconds of idleness. On the CLI, `details.reason=daemon_not_running` means no `raydo serve` is listening at `details.socket` | create/relaunch the session (`raydo_launch`, or `raydo serve --detach` once and then `raydo launch --keep`), serialise mutations on one session, re-observe before using a node; pass a longer `idle_ttl_s` if you intend to park it |
| `TIMEOUT`, `NO_FRESH_FRAME`, `RESOURCE_LIMIT`, `RAM_GUARD`, `RAM_ABORT` | a deadline or budget was hit | raise the explicit budget, wait for the next frame, reduce concurrency. A timeout is never a pass |
| `NO_FRESH_FRAME` with `error.class: assertion`, `error.retryable: false` and `error.details.task_finished: true` | the input just delivered removed the app's last window (`input.handled_evidence.source: host_window_removed`); nothing is drawn after that, so the frame-bound read (a `settle: content` input, for example `key: back`) has no frame to bind | do not retry: the app closed itself. Use a `back: {}` step (it binds on the empty window forest, `window-gone`) for the input that finishes the task, or assert that the app finished. The step still fails; only the class, the retry flag and the hint differ from the plain `NO_FRESH_FRAME` row above |
| `HOST_MEMORY_LOW` | **no** session was started: `MemAvailable` minus this session's budget would leave the host under 10% of `MemTotal` | free memory (destroy a session, clear scratch) and call again. Nothing is queued; `error.details` carries `mem_available_mib`, `mem_total_mib`, `requested_mib`, `min_free_mib` |
| `HOST_MEMORY_LIMIT` | a memory ceiling was hit **while** the guest ran | reduce concurrency or run on a host with more headroom; the guest was capped by its cgroup |
| `HOST_DISK_FULL` | the scratch filesystem is full | free space under `.cache/`, or point `--artifacts` elsewhere, then retry |
| `UNVERIFIED_FIDELITY`, `ARTIFACTS_INVALID`, `INSUFFICIENT_HOST_EVIDENCE` | the evidence does not support the claim | re-run at a qualifying fidelity with fresh artifacts; never accept a pass without evidence |
| `UNSAFE_PATH` | a path (or a symlink it names) escaped `RAYDO_ALLOWED_ROOTS` | move the file under an allowed root, or add that root to `RAYDO_ALLOWED_ROOTS` and restart; see Limits → Paths |
| `INVALID_ARGUMENT`, `INVALID_SCENARIO` | bad request or bad YAML | read `details`/the validation `path` and fix it |
| `INTERNAL`, `HOST_PANIC`, `GUEST_EXITED` | Raydo harness failure, needs triage | capture request/scenario/artifacts, report the harness bug; do not count it as a pass |
| `DAEMON_VERSION_MISMATCH` | the `raydo serve` daemon (or the MCP server's private daemon) is **another build** — an older daemon left over from before an upgrade, or a second checkout. Its answer would be that build's behaviour, not yours | nothing to fix in the app: the CLI never uses that daemon. `raydo session …` replaces an idle auto-started daemon and otherwise runs a build-private one (stderr carries `{"code":"DAEMON_VERSION_MISMATCH","client":…,"daemon":…,"action":…}` with both identities, and the tool call that follows runs on *your* build). An operator-started `raydo serve` is never signalled, so after an upgrade restart it (`raydo doctor` prints its pid and build id next to the CLI's) |

Two session-specific hints worth memorising:

* `UNSUPPORTED_BACKEND` + `details.reason = "not_ready"` — the app has no
  window/frame yet (`tap --text` resolves a node, so with no tree there is
  nothing to resolve). Launch, read the ladder, then act.
* `ELEMENT_NOT_FOUND` + `details.kind = NoWindowAtPoint` / `NoFocusedWindow` —
  there is no window at that point / no focused window, so a coordinate tap,
  key or swipe cannot be delivered.

<!-- /topic:errors -->

<!-- topic:limits -->
## Limits and what is not supported (as of this build)

## v0.8.0 migration: lean replies

Default replies are smaller; the pre-v0.8.0 shape is one argument away.

* `raydo_launch` lists only the **attached** `modules` (compact `id`/`profile`)
  plus `modules_off` and a pointer to `raydo_services`. Pass `verbose: true` for
  the full module catalog.
* `raydo_tap`/`raydo_key`/`raydo_text`/`raydo_swipe`/`raydo_action` return `changes`
  as a bounded summary: true `counts`, `screen_replaced: true` when most of the
  screen changed, and at most 20 entries per list. `diff: "full"` (or `diff: true`)
  returns the complete pre-v0.8.0 diff; `diff: false` turns it off. `raydo_action`
  and `raydo_reset` also accept `verbose: true`.
* Input and observation replies keep a compact `target`, `settle` and `timing`.
  Pass `verbose: true` for the full hit-test and every settle/timing field.
* `raydo_inspect` keeps its scalar summary inline when the full result exceeds
  the reply cap and writes the full JSON to `full_result_path`.
* A capped reply keeps artifact and capture paths inline (`captures`,
  `evidence`, `tree_path`, `verdict_path`, `artifacts_dir`).
* `raydo_help {}` is the short skeleton; every topic is bounded, and
  `topic: "all"` returns `guide_path`.
* `raydo_observe {include_frame: false}` omits the frame block.
* `metrics.wall_ms` is the real measured wall time for CLI launches and
  observations (it was always `0` before).
* CLI `--full` returns the complete inline tree when it fits the reply cap;
  an oversized tree stays paged inline with the complete file at `tree_path`
  in the session's artifacts directory (never `./out/sessions` under the
  caller's cwd).

* **API 34, x86_64 + arm64-v8a translation.** The runtime is Google's ART from
  the API-34 ART APEX on an x86_64 host image. The device ABI list is
  `x86_64,arm64-v8a` when the runtime sysroot contains the stock ARM
  translation bridge (`system/lib64/libndk_translation.so`, its
  `libndk_translation_proxy_*.so` libraries, `system/lib64/arm64` and
  `system/etc/cpuinfo.arm64.txt`). That translator comes from the user's own SDK
  image and is never part of Raydo. `x86_64` always wins when the package has
  `lib/x86_64/`; a package with only `lib/arm64-v8a/` runs translated
  (`abi: "arm64-v8a", translated: true`). 32-bit-only packages and arm64-only
  packages on a sysroot without the translator are `UNSUPPORTED_ABI` on every
  route (that is a gate, not a silent fallback); when a translator component is
  missing, `details.arm64_missing` and the hint name it. On the ART path the
  decision is made **before any guest starts**, so you get `UNSUPPORTED_ABI`
  (never `GUEST_EXITED`, never `INTERNAL`) with `status: "unsupported"` and
  `details.apk_abis` / `details.host_abi` / `details.libs_sample` naming exactly
  what the APK does ship. The decision is AOSP's, per **package**: one matching
  ABI directory is enough to launch, only that directory is installed, and a
  library that exists solely under another ABI fails later at its own `dlopen`
  (`UnsatisfiedLinkError`) — an app packaging bug, not an ABI gate. A pure-Java
  APK (no `lib/` at all) launches. Launch results, `session status`/`list`,
  `raydo inspect` and verdicts report the ABI that ran (`abi`) and whether it was
  translated (`translated`); normal x86_64 apps do not load the translator.
  Translated processes see only the GL extensions their proxy can call, get a
  synthesized arm64 auxv from `cpuinfo.arm64.txt` (`HWCAP_CPUID` only when
  `cpuid` is listed), and get versioned Vulkan features only when the selected
  GL provider stages a Vulkan ICD. An `android:isolatedProcess` service runs in
  its own translated process with an isolated uid and no Internet access. The
  stock ART APEX is bound child by child with the boot image at
  `/apex/com.android.art/bootimg`; no per-run APEX copy is created.
* **Software GL (GL ES 3.1) is on; HARDWARE bitmaps draw in views, while
  app-owned software canvases still throw the stock error.** The guest ships
  **ANGLE on SwiftShader's CPU Vulkan ICD**, ON by default
  (`gles: angle-swiftshader` in `raydo doctor` and in `raydo_capabilities`;
  `gles: none` when the provider is not staged, in which case every app still
  launches exactly as before and `raydo doctor` prints the exact repair command
  `tools/fetch/art-sysroot.sh --out <path>`; that script stages the provider and
  builds the ICD with `tools/fetch/build-swiftshader-icd.sh` when needed). What
  that buys you: a real EGL context at
  `OpenGL ES 3.1` inside the guest, so `Bitmap.wrapHardwareBuffer` +
  `Bitmap.copy(ARGB_8888)`, `Bitmap.Config.HARDWARE` decodes and GPU readbacks
  run on the CPU rasteriser (SwiftShader), including the 1080×2400
  `AccessibilityService.takeScreenshot` buffer. Raydo paints windows on a
  software `Surface.lockCanvas` inside `ViewRootImpl.drawSoftware`, and the
  framework overlay enables `setHwFeaturesInSwModeEnabled(true)` only on that
  window canvas (activities, dialogs, popups and app-added windows) while
  `Bitmap.getNativeInstance()` substitutes a cached `ARGB_8888` CPU copy. So
  `ImageView`s and `View.onDraw`/`BitmapShader` using a HARDWARE bitmap render
  their real pixels on Raydo just like on a phone. The stock rule stays intact
  everywhere else: an app-owned `new Canvas(bitmap)`, a SurfaceView/TextureView
  surface, or `View.draw(new Canvas(bmp))` still throws
  `IllegalArgumentException: Software rendering doesn't support hardware
  bitmaps` (`BaseCanvas.throwIfHwBitmapInSwMode`), exactly as on stock Android;
  read the bitmap back to `ARGB_8888` before drawing it into your own canvas
  (and `disallowHardwareConfig()` on Glide/Coil when you do). That window
  renderer is not the GL provider. `RAYDO_GUEST_GLES=off` disables software GL;
  `RAYDO_GUEST_GLES=<tag>` selects another staged provider (`mesa-host` is
  reserved for the GPU track's host-Mesa provider — it is not part of this
  image, and asking for it when it is not staged is a structured error, never a
  silent fallback). Software GL costs a process that never touches EGL
  **nothing**: the provider is a read-only bind and two properties, the driver
  pages are mapped only when libhwui asks for a context, and its file digests
  are cached per host next to the provider (`<sysroot>/gles/<tag>/.verified`),
  re-hashed only when a file's size/mtime/inode moves.
* **Screen recording is off the live-view stream.** `raydo_record {action: start|stop|status}` /
  `raydo session record start|stop|status` records timestamped PNG frames plus
  `manifest.json` under `<session artifacts>/recordings/`, with optional
  pure-Rust APNG and `ffmpeg`-backed variable-frame-rate MP4 (MP4 is refused
  with `UNSUPPORTED_BACKEND` naming `ffmpeg` when `ffmpeg` is not on `PATH`).
  `frames`, `dropped`, `duration_ms`, actual `fps` and
  `variable_frame_rate: true` are always reported; frames are never duplicated.
  One recording per session; bounded by `max_duration_ms` (default and maximum
  120000), `max_frames` (default and maximum 3600) and `max_bytes` (default and
  maximum 256 MiB). `start` waits for the initial captured frame (bounded 5 s)
  and `stop` drains pending frames before finalising; a scenario `record: stop`
  fails on 0 frames and asserts `expect.min_frames` / `expect.min_duration_ms`
  when supplied. APNG refuses mixed frame sizes with an honest structured error
  and keeps the PNG frames and manifest. `dropped` counts observed C1
  buffer gaps between recorded frames; drops after the last received frame
  are not observable from the stream. No recording attached means no live-view
  subscriber and zero added work on the frame path.
* **Live view (`raydo view`) is interactive for normal sessions, watch-only for verify runs, and zero-cost when unused (ADR-0027 + ADR-0033).** A live
  session publishes a registry entry (`$XDG_RUNTIME_DIR/raydo/live/`, using
  `device_name` when supplied to `raydo_launch` / `raydo launch --device-name`)
  and a `stream_socket` for local viewers (half-resolution 0.5× PNG ≤ 15 fps
  while watching only, automatically upgraded to full-resolution 1.0× PNG @ 30 fps
  while a human is interacting). With nobody watching, the frame path does a
  single atomic load and zero encoding. Nothing an agent reads or asserts comes
  from the stream; agent screenshots (`observe` screenshot / `capture_c1`) do
  **not** honour `FLAG_SECURE`, whereas the live stream blanks secure windows.
  To **watch or interact** with a session from a browser or **T3 Code**, run
  `raydo view` in a terminal and open the URL it prints:

  ```
  $ raydo view
  raydo view: http://127.0.0.1:54321/?t=<token>
  ```

  The page lists every live session (display name, agent/client, project, APK,
  activity, age). Clicking a session opens its live screen, Back/Home/Recents/Rotate
  toolbar, tap ripples, and the mixed agent/human action feed. Each visible
  Android view is a mirror DOM element (name, role, id, bounds), so host element
  pickers in T3 Code and Paseo work on the app; keys typed into a host notes
  field do not reach the app, and the Activity/Annotations panel is hidden by
  default. Pointer taps,
  drags, mouse-wheel scrolls, and keyboard typing are sent over
  `/api/input/<session_id>?t=<token>` (opened lazily on first interaction) and
  tagged `source: "panel"` in the event feed alongside `source: "agent"` tool
  calls. Sessions started by `raydo verify` advertise `watch_only: true`, show a
  `watch-only: verify run` banner, and refuse all input (`VERIFY_WATCH_ONLY`).
  The server binds `127.0.0.1` only and checks the token and `Host` header on
  every request (treat the URL as a secret); frames stop the moment the last tab
  closes. `raydo view --once --json` lists the sessions and exits. In **T3 Code**,
  open that URL in the built-in preview pane (paste it in the pane's address
  bar); no patch or plugin is needed. The page follows `#s=<session>` in its
  address: a `hashchange` opens or switches to the named session (polling up to
  5 s when it is not listed yet), and an empty or removed hash closes it. The
  mirror DOM and Annotate report React Native `testID` (`data-testid` prefers
  `testID` over the Android resource id; Annotate inherits the nearest
  ancestor's `testID`). Long `TextView`s with two or more
  paragraphs also get one mirror box per paragraph and one per line of each
  `ClickableSpan`/`URLSpan`, with the link text and URL. Boxes come from the
  real `android.text.Layout` (lines, scroll, padding, gravity, RTL), clipped to
  the visible part, capped at 64 paragraphs and 64 links per view. Link boxes
  sit above paragraph boxes above the `TextView`; the `TextView` stays
  selectable where no child covers it. The extra tree work (`testID` and text
  boxes) runs only for the live view's tree request; normal `raydo observe` and
  `raydo_observe_tree` output is unchanged. Compose text semantics have no
  `android.text.Layout`, and Raydo has no Compose-specific reading code (only
  generic `AccessibilityNodeProvider` traversal), so Compose texts get no child
  boxes.
* **The MCP session tools run real ART by default.** On the first session tool
  call the server starts its **own** private `raydo serve --engine art` on a
  private socket under `$XDG_RUNTIME_DIR/raydo/mcp-<pid>-…/` and forwards
  `raydo_launch/observe/tap/text/key/logs/status/reset/destroy` to it, so the
  loop is the same real-ART loop `raydo verify --engine art` runs. That daemon is
  a child of the server: on stdin EOF/exit its sessions are destroyed and it is
  terminated and reaped, so sessions never outlive `raydo-mcp`.
  `RAYDO_SESSION_DAEMON=1` still forwards to an external `raydo serve` when one is
  listening. The server finds the CLI it spawns as `RAYDO_BIN` when set, else the
  `raydo` next to its own executable (how a normal install ships it), else the
  first `raydo` on `PATH`. `RAYDO_MCP_ENGINE=legacy` selects the frozen in-process Rust VM /
  RN-bridge backend: it is **legacy, diagnostics only**, cannot run real APKs
  and is never chosen implicitly. Default session ids are unique per server
  (`mcp-<pid>`), so two agents on one daemon cannot collide.
* **Rotation on ART works in scenarios (`rotate`) and `raydo view` (`panel_rotate`), with no live agent verb.**
  `raydo verify` / `raydo_verify` supports `- rotate: {orientation: portrait|landscape}`
  (`portrait` = 0, `landscape` = 1), rotating the live WMS display and sending
  `ROTATE` to the primary guest so `ActivityThread` relaunches or dispatches
  `onConfigurationChanged` per `android:configChanges` (bound to a fresh probe
  and settled frame at the rotated size). In `raydo view`, the Rotate toolbar
  button drives `panel_rotate` (`0..3`) over `/api/input`. There is **no** live
  `raydo_rotate` MCP tool or `raydo rotate` CLI command. On ART, rotation is
  refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the
  foreground (`Stdio::null()` has no stdin `ROTATE` pipe) or while a
  `multiwindow` split or freeform task is active (call `multiwindow` `exit`
  first). (`rust-vm` does not support `rotate` and returns `UNSUPPORTED_BACKEND`.)
* **Dark theme on ART.** `raydo_launch {theme:"light"|"dark"}` / `raydo launch --theme dark` / a scenario's top-level `theme: dark` set `Configuration.uiMode` before the first frame, so `-night` resources and day/night themes are dark from the first frame. Change it live with `raydo_service_ctl {module:"ui", op:"set_theme", args:{"theme":"dark"|"light"}}` (CLI: `raydo session ctl --module ui --op set_theme --args '{"theme":"dark"}'`) or scenario `set_theme` / `service_ctl: {module: ui, op: set_theme}`. `UiModeManager.getNightMode()`/`setNightMode()` answer the same state (`MODE_NIGHT_NO=1`, `MODE_NIGHT_YES=2`; auto/custom schedules are unsupported; an invalid mode raises `IllegalArgumentException`); the Binder `setNightMode()` updates manager and WMS state but does not push a live configuration change to already-running activities, so use the `ui` control op or `set_theme` for live delivery. The live control succeeds only when the guest acknowledges that same command: `ok: true` means the process configuration has the new theme, also during a launch or when no Activity is left. A refusal carries the same `rollback` field as `set_locale` (see the next entry). Activities declaring `android:configChanges="uiMode"` get `onConfigurationChanged`; others are relaunched with saved state via `ActivityRelaunchItem`, as AOSP does, and all non-finishing activities in the process are updated. Live theme is refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the foreground. `theme: system` is `UNSUPPORTED_BACKEND`.
* **WebView CSS color-scheme is not changed by Raydo theme control.** If the `webview` module is attached, the host-shared Chromium broker has no theme channel: `prefers-color-scheme` keeps the broker default. Theme replies and `raydo verify` verdicts for a dark request carry `webview_css_color_scheme: "unchanged"` and an explicit `fidelity_note`; Android framework resources (`-night`) and `uiMode` are changed, WebView CSS is not.
* **Locale and density on ART.** Change the live display locale with `raydo_service_ctl {module:"ui", op:"set_locale", args:{"locale":"fr-FR"}}` (CLI: `raydo session ctl --module ui --op set_locale --args '{"locale":"fr-FR"}'`) or scenario `set_locale` / `service_ctl: {module: ui, op: set_locale}`. The locale is BCP-47-ish (`fr-FR`, `ar-EG`, `zh-Hans-CN`; `_` normalizes to `-`). The change updates `Configuration`'s `LocaleList` and `userSetLocale` through the real `ActivityThread` configuration-change path, resolves resources by locale qualifier (e.g. `values-fr`), sets RTL layout direction for RTL languages/scripts, and broadcasts `ACTION_LOCALE_CHANGED`. The control (and `set_density`) succeeds only when the guest acknowledges that same command; a guest failure returns `GUEST_CONFIG_FAILED` (`INVALID_ARGUMENT`) at once, and no acknowledgement in time returns `NO_FRESH_TREE`. A refused `set_theme`, `set_locale` or `set_density` carries `rollback: {session_controller: "restored", guest: "unknown"}` in `error.details.reply`: the Session Controller put its own state back, but an Activity can keep part of the change, or the guest can still apply it later. Send the control again, or relaunch, before you trust the screen. If only the locale broadcast failed, the field is `{session_controller: "kept", guest: "applied"}`. Activities declaring `android:configChanges="locale|layoutDirection"` get `onConfigurationChanged`; others relaunch with saved state. The live reply carries `locale`, `layout_direction` (`0` ltr, `1` rtl), `broadcast_action` and `receivers`. Launches always start at the default locale (`en-US`); there is no launch-time locale option. Change the live display density with `raydo_service_ctl {module:"ui", op:"set_density", args:{"density_dpi":320}}` (CLI: `raydo session ctl --module ui --op set_density --args '{"density_dpi":320}'`) or scenario `set_density` / `service_ctl: {module: ui, op: set_density}`: `density_dpi` is `72..=1000`, updates `Configuration.densityDpi`, `DisplayMetrics`/`density`, dp resources, `screenWidthDp`/`screenHeightDp`/`smallestScreenWidthDp`, `screenLayout` and the density-derived status-bar strip. Activities declaring `android:configChanges="density|screenSize|smallestScreenSize|screenLayout"` get `onConfigurationChanged`; others relaunch with saved state. Live locale and density are refused (`UNSUPPORTED_ANDROID_API`) when a secondary process is in the foreground. `ui` also exposes `rotate` (`args: {"rotation": 0|90|180|270}`), `set_theme` (`args: {"theme": "dark"|"light"}`) and `set_ime_mode` (`args: {"mode": "full"|"toolbar"}`, reply `mode` and `ime_height`; see the on-screen keyboard rule above).
* **Per-app language on ART.** Platform `LocaleManager` (`setApplicationLocales`,
  `getApplicationLocales`, `getSystemLocales`, `setOverrideLocaleConfig`,
  `getOverrideLocaleConfig`) works per package, so apps that use AppCompat on
  API 33+ have a working language picker. `AppCompatDelegate.setApplicationLocales`
  and `getApplicationLocales` use the platform `LocaleManager` service directly
  on API 34 (verified with AppCompat 1.7.0). The package configuration and layout
  direction change live: the effective locale list is the app-specific tags
  followed by the system locale (`en-US` when unset), deduplicated in order.
  When the list has several tags, the best match against the package's own
  resource locales (the APK and split resource tables; English is always treated
  as supported, as in Android 14 `LocaleList.getFirstMatchWithEnglishSupported`)
  moves to the front if it was not first. Resources select that single best
  matched tag (no per-string fallback across the list), and layout direction
  follows the resolved configuration's first tag. Other packages keep their
  own. An Activity that
  declares `android:configChanges="locale|layoutDirection"` gets
  `onConfigurationChanged` with the resolved configuration; other Activities
  are recreated with state restored. The live `ui set_locale` reply reports the
  layout direction the guest resolved. The choice survives app restart and
  `reset` scope `task`; clearing scopes (`app`, `data`, `all`) remove it. An
  empty `LocaleList` removes the choice and restores the system language.
  `getApplicationLocales` returns only the stored app-specific list (empty when
  none), and `getSystemLocales` returns the session system locale, also after
  `ui set_locale`. `setOverrideLocaleConfig` stores the status and tags per
  package (`null` removes it), and `getOverrideLocaleConfig` returns them.
  **Limits:** only user 0 is served; the foreground-IME exception of
  `getApplicationLocales` is not implemented; override configs are stored and
  returned without AOSP's unsupported-locale cleanup or a system picker UI; the
  Session Controller's multi-tag resolution for merged configuration infers
  explicit script plus common Chinese and English likely scripts, while the
  Guest App Process uses stock `LocaleList` matching.
* **Per-app locale permissions and broadcasts.** The package's own uid can call
  `setApplicationLocales`; another caller needs
  `android.permission.CHANGE_CONFIGURATION`. `getApplicationLocales` allows the
  package's own uid, its installer, or
  `android.permission.READ_APP_SPECIFIC_LOCALES`. `setOverrideLocaleConfig`
  allows the package's own uid or
  `android.permission.SET_APP_SPECIFIC_LOCALECONFIG`; `getOverrideLocaleConfig`
  and `getSystemLocales` need no permission. Denials throw `SecurityException`
  with `<call>: Neither user <uid> nor current process has <permission>.` For
  `setApplicationLocales`, `getApplicationLocales` and `setOverrideLocaleConfig`,
  an unknown package or a user other than 0 throws
  `IllegalArgumentException("Unknown package: <package> for user <user>")`. A
  changed app locale list broadcasts `ACTION_LOCALE_CHANGED` to the package,
  `ACTION_APPLICATION_LOCALE_CHANGED` to the installer when present, and an
  implicit `ACTION_APPLICATION_LOCALE_CHANGED` that requires
  `READ_APP_SPECIFIC_LOCALES`; both extras are `Intent.EXTRA_PACKAGE_NAME` and
  `Intent.EXTRA_LOCALE_LIST`. A same-list set and an empty clear with no stored
  choice are no-ops.
* **Guest time zone and wall clock on ART (`system.time`).** The optional
  `system.time` module (`off` by default, `real`, hot attach, 0 MiB and 0 ms
  when unused) provides `status`, `set_timezone {tz}` and `set_time {timestamp_ms}
  | {offset_ms}` through `raydo_service_ctl`, `raydo session ctl`, and scenario
  `service_ctl`; the `set_time` scenario step uses the same module (it attaches
  the module live when detached). `set_timezone` validates a strict IANA id
  against guest `TimeZone.getAvailableIDs()`, updates `persist.sys.timezone`,
  Settings Global `auto_time_zone=0`, and `TimeZone.getDefault()`, then
  broadcasts `ACTION_TIMEZONE_CHANGED` (`time-zone` extra). `set_time` sets only
  the per-session `CLOCK_REALTIME` offset (monotonic clocks, `elapsedRealtime`
  and `nanoTime` stay true), updates Settings Global `auto_time=0`, broadcasts
  `ACTION_TIME_CHANGED`, and is visible to `System.currentTimeMillis()`, `Date`,
  and native `time()`, `gettimeofday()`, `clock_gettime(CLOCK_REALTIME)` and
  `timespec_get(TIME_UTC)`. Direct syscalls and vDSO clock reads bypass
  `libartshim.so` interposition and observe the host clock. RTC alarms
  (`system.jobs`), the `time` of new `location` fixes and `AndroidKeyStore` key
  validity follow the offset; a fix taken before the change keeps its time.
  **Limits:** both controls reach only the
  primary Guest App Process. A secondary process (`android:process`, another app, a
  system app) keeps the host clock and zone, and the control does not refuse while
  one runs; its `AndroidKeyStore` keys are checked against the host clock too. Other
  Session Controller times, such as job times, `set_at_ms` and
  keystore creation dates, stay on the host clock. The control returns
  pending until the guest acknowledges, then commits the property/settings/
  broadcast and returns the applied state; a second control while pending is
  refused, a guest failure or timeout aborts without applying state, and
  detaching clears pending state while keeping applied time zone and offset.
* **Other environment steps (`set_network`, `set_permission`) remain unsupported on ART.**
  `set_network` and `set_permission` return `UNSUPPORTED_BACKEND`
  (`capability: environment`). Drive network and permissions on ART through
  `service_ctl` / `raydo_service_ctl` / `raydo_net` (`network`,
  `system.permissions`).
* **App types, one row per route.** Same APK, same engine, same verdict rules:

  | app type | MCP session tools (`raydo_launch` -> `raydo_verify`) | CLI `raydo launch/observe/verify --engine art` | notes |
  |---|---|---|---|
  | Framework Views (Java/Kotlin native) | supported | supported | The reference path: real ART, real `View` tree, real frames. |
  | React Native | **supported** (real ART via the MCP session tools, since v0.2.0) | **supported** (real ART, since v0.2.0) | Verified end-to-end on a React Native release APK: launch ladder, tree, taps and `raydo_verify` pass with `fidelity: art-reference`. The tree is the framework `View` hierarchy the RN host creates, not a JS component tree. |
  | Flutter | **supported** (real ART via the MCP session tools, since v0.9.0) | **supported** (real ART, since v0.9.0) | Real Flutter apps render pixels on ART through the legacy gralloc0 shim and AIDL display replies. Flutter semantics text appears in the tree when the app's `AccessibilityBridge` is active (an APK bundling `lib/x86_64/libflutter.so` or `lib/arm64-v8a/libflutter.so` auto-attaches `accessibility` with `introspection: true`, making `AccessibilityManager.isEnabled()` true); widgets the app does not expose as semantics remain absent from the tree. Flutter hot reload is not included. |

* **`reset` is host-side**: it stops the guest and starts the same APK again in
  a fresh process. `scope: task` preserves app data, runtime-permission state,
  app-op state and per-app language choices (`data_cleared:false`); `scope: app`,
  `data` and `all` clear app data/caches, reset runtime permissions and remove
  per-app language choices like stock `pm clear` (`data_cleared:true`). Special
  app-op modes such as `MANAGE_EXTERNAL_STORAGE` stay across that clear, as
  `AppOpsService` is not reset by `pm clear`. The scenario `reset` step honours
  the same scopes, and an unsupported or explicit `null` scope is
  `INVALID_ARGUMENT` before anything is deleted. The app's own Reset button is
  never tapped for you.
* **App data is addressable without an emulator (`raydo_files`).** `push`,
  `pull`, `ls`, `rm` and `read` are confined to the app's private data directory
  (`files/`, `shared_prefs/`, `databases/`, `cache/`, `no_backup/`) and reject
  `..`, absolute paths and symlinks. A push to prefs/databases of a running app
  warns that the live in-memory cache will not see it; `restart_task: true` (or
  `raydo_reset {"scope": "task"}`) restarts the guest with app data preserved.
  A scenario seeds before boot with `launch.app_files[]`. The `shared_put`,
  `shared_ls`, `shared_read` and `shared_rm` ops act as the shell on the
  Session's private shared storage volume (`/storage/emulated/0`).
* **Shared storage is one private volume per Session.** `/storage/emulated/0`
  (also `/sdcard`) is a FUSE mount of the volume at
  `<app data>.storage/@shared/volume`. No Host folder is in it. Each Guest App
  Process has its own mount, so the volume knows the caller of each operation:
  `java.io.File`, libc, a raw syscall and a child process follow the same rules
  and get the errno of the API 34 `MediaProvider`. An app without a permission
  uses its own files in the standard folders, `READ_MEDIA_*` adds the media of
  other apps, and all-files access opens the volume. The MediaStore provider
  (`content://media/...`) shows the same files with the same owners. Its insert
  and update never replace a file: a used name gets a number (`report (1).txt`),
  and a pending or trashed file has a hidden `.pending-` or `.trashed-` name.
* **Change a storage permission during the run** with `system.permissions`
  `grant` or `revoke`, also for `android.permission.MANAGE_EXTERNAL_STORAGE`, or
  with the switch in the Settings app (attach `system.settings`; without it an
  app gets `ActivityNotFoundException` for the all-files screen). The next path
  operation uses the new state. A descriptor that is open keeps its access.
  Android stops the app process when all-files access or a granted runtime
  permission is revoked; Raydo stops the primary guest process too. Granting
  never stops it. `raydo_reset {"scope": "task"}` relaunches the app and keeps
  its data, runtime grants and app-op state; a clearing scope resets runtime
  permissions like stock `pm clear` and keeps special app-op modes.
* **Limits of shared storage.** Raydo does not read the tags or the EXIF data of a
  file: columns such as `duration`, `artist` and `width` are `NULL`, and location
  data in a picture is not removed for an app without `ACCESS_MEDIA_LOCATION`. A
  query of audio artists, albums, genres or playlists is empty while the caller
  can see no audio, and `UNSUPPORTED_ANDROID_API` after that. `FileObserver` sees
  only the changes of its own process. Two processes that map one file with
  `MAP_SHARED` do not see each other's writes. A file that the agent adds sends no
  observer message to the app. The directory tree picker is available: fulfill an
  `ACTION_OPEN_DOCUMENT_TREE` capture with `intents` `pick_tree`
  (`{path?, cancel?, capture_seq?}`) for a folder under `/storage/emulated/0`.
  `com.android.externalstorage.documents` serves queries, opens, creates,
  renames and deletes only inside selected trees. Selected trees and persisted
  URI grants survive `raydo_reset {"scope": "task"}`; a clearing scope drops them.
* **When the Host allows no FUSE mount** (no `/dev/fuse`, or no unprivileged user
  namespaces, as in many containers), and with the opt-in Host Zygote
  (`RAYDO_ART_ZYGOTE=on`), an app sees only a read-only `/storage/emulated/0` with
  its own `Android/data/<package>`. MediaStore and the agent operations still
  work. The launcher writes `shared storage has no FUSE mount on this Host` to its
  log.
* **External app files are Session-private.** Each Session provisions its own
  `/storage/emulated/0/Android/data/<package>/{files,cache}` tree for
  `getExternalFilesDir()` and `getExternalCacheDir()`. It is a native bind mount
  inside the shared volume, so it costs no FUSE request. Other packages and other
  Sessions cannot read or write it. `reset` scope `task` preserves this tree with
  app data; `app`, `data` and `all` clear it.
* **v0.8.0 reset-scope migration**: `task` is now the CLI default and preserves
  app data. Existing clean-state automation that relied on bare `raydo session
  reset` wiping data must pass `--scope all` (or `--scope app`). For 0.7
  compatibility the raw daemon `raydo_reset` still treats an *omitted* scope as
  `all`, while an explicit `scope:null` is rejected; MCP `raydo_reset` requires
  an explicit scope. Legacy Flutter/RN sessions accept only `scope all`, and the
  CLI default returns an error naming `--scope all` for them.
* **v0.8.0 contract changes (session addressing, recents, screenshot paths):**
  omitting `session_id` on a session-targeted MCP tool resolves to the only live
  session; with two or more live sessions it returns `SESSION_NOT_FOUND` with
  `details.reason=ambiguous_session` and the live ids in
  `details.live_session_ids` (zero live sessions returns `SESSION_NOT_FOUND`
  with `details.reason=no_live_session`). Key 187 / `APP_SWITCH` (recents)
  returns `UNSUPPORTED_ANDROID_API` (`recents not implemented`) instead of a
  no-op pass. A path-valued screenshot (`screenshot: "<path>"`) writes the PNG
  without inlining an image preview in the MCP reply; only `screenshot: true`
  inlines a preview.
* **Launching a live session id is idempotent**: `raydo_launch` with the same APK
  (and same split set) returns the existing tree with `reused_live_session:true`
  and `relaunch:false`. Pass `replace:true` to restart the task through the
  reset `task` path (app data preserved) — including when replacing a package
  with a different split set for the same `package` name; the reply says
  `relaunch:true`, `data_preserved:true`. A launch after the task has finished
  (`launched:false`, `reason:"task_finished"`) restarts the task with app data
  preserved and reports `restarted_finished_task:true`.
* **Split APKs (ART only)**: `raydo_inspect`, `raydo_launch`, `raydo_verify`, CLI
  `raydo inspect`/`launch`/`verify`, and `adb install-multiple` accept a base
  APK plus split APKs (`splits: [...]`), a `.apks`/`.xapk`/`.apkm` archive, or
  an unambiguous APK folder. Archives are untrusted: entry count and byte caps,
  path-traversal checks, and symlink refusal apply; `bundletool` `toc.pb`
  selects the highest API <= 34 variant and config splits are selected for the
  Session ABI (`x86_64` or `arm64-v8a`), density (default 420 dpi), and locale
  (default `en-US`, `en` tag), reported in `selected_splits` and
  `skipped_splits`. The frozen `rust-vm` engine refuses splits with
  `UNSUPPORTED_BACKEND`.
* **Shared APK mount points use no disk copy.** The shared `<data>/app/` holds
  one empty mount-point file per APK name, not a copy of each launched APK.
  Each Session binds its own staged APK over the mount point; only an APK that
  joins an already running Session fills its mount point once in place.
* **`raydo_status` after the last activity finishes** reports `launched:false`
  with `reason:"task_finished"` instead of claiming a live task with no window.
* **`type` needs focus.** Type goes to the focused editor through the real
  `InputConnection` (`text_path: "input-connection"`); if the focused view is
  not an editor it falls back to `KeyEvent`s (`text_path: "key-events"`,
  ASCII/US layout only) and characters it cannot represent are a structured
  `UNSUPPORTED_BACKEND` rather than a dropped character. Observe, tap the field,
  then type.
* **No session count limit.** As many sessions as the host has memory for; each
  guest runs in its own cgroup with a memory ceiling (`RAYDO_ART_MEM_MAX`,
  default 2 GiB). The one admission rule is `HOST_MEMORY_LOW` above: a launch
  never queues and never starts without room. Free memory instead of waiting.
  `RAYDO_MEMORY_GUARD=off` disables that admission check on a lab host with
  known-static memory; it does not disable the cgroup ceiling.
* **Taps before the first frame are delivered but do not land** (`accepted:
  true`, `state_changed: false`, non-empty `note`). Launch to `first_frame` and
  observe before asserting.
* **The pressed-state ripple is a declared flat-colour fallback**, not a
  pixel-identical device animation. Do not read interaction frames as a device
  screenshot.
* **Signing.** Raydo never installs APKs on a device; it reads them. A debug
  keystore is only needed to *build* fixtures (`tools/build/build-dogfood-apps.sh`
  generates one) and `raydo doctor` reports it.
* **Paths.** Every path argument (`apk`, `scenario`, `artifacts`, `path`,
  `from_file`) must resolve under one of the roots in `RAYDO_ALLOWED_ROOTS`
  (`:`-separated). The
  registered server defaults it to your home directory, plus the artifacts
  directory. The path is canonicalised, so a **symlink that resolves outside the
  roots is rejected** even when the link itself is inside one, and `..` is
  rejected before resolution; any violation is `UNSAFE_PATH` and nothing is read
  and no guest starts. Fix it by (a) copying/pointing at the APK or scenario
  inside an allowed root (its build output directory usually is one), or (b)
  adding that repository to `RAYDO_ALLOWED_ROOTS` in the client's server config
  and restarting the server, or (c) writing evidence to the artifacts
  directory. Relative paths resolve against the server's working directory,
  never against the APK's directory.

* **`display` on `raydo_launch`** applies to both the in-process engine and
  ART sessions (`WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI[/STATUS[/NAV]]`, for example
  `1125x2436`; width and height are `1..=8192`, density is `72..=1000`, insets
  are non-negative with their total less than the height, and omitted density
  or insets default to `420`, `128`, and `63`); on a live ART session it is
  launch-time and a differing value is refused until `raydo_destroy` then
  relaunch. The reply has `display.requested` and `display.effective` when you
  ask for a display. Malformed or out-of-range specs return `INVALID_ARGUMENT` with
  `details.field` set to `display` or `density` before any session is created
  or replaced. Plain
  `raydo_launch {"apk": "..."}` boots React Native APKs on real ART (`"rn": true`
  is only for `RAYDO_MCP_ENGINE=legacy` and adds a non-fatal
  `RN_FLAG_UNNECESSARY_ON_ART` warning on ART).
* **`raydo_destroy`** accepts `{}` or `{"session_id": "..."}` directly without
  requiring a `base` envelope.

* **Service modules are opt-in and honest.** A session attaches `core` (the
  service table every app needs) plus whatever `services:`/`--service` names.
  `system.permissions` accepts only the config keys `grant`, `deny`,
  `deny_never_ask_again` (arrays of permission names), `system_ui`
  (`"dialogs"` or `"off"`) and `apk`; an unknown key is refused with
  `INVALID_ARGUMENT` naming the accepted keys. Its control ops are `grant
  {permission}`, `deny {permission, never_ask_again?}`, `revoke {permission}`
  and `state`.
  Launch auto-attaches `system.permissions` (`real`) when the APK manifest
  declares a dangerous permission, `webview` (`real`) when the manifest
  declares `android.software.webview` or its DEX references WebView,
  `system.settings` (`real`) when the DEX names a handled `android.settings.*`
  action, `accessibility` (`real`, `config: {introspection: true}`) when the
  APK bundles `lib/x86_64/libflutter.so` or `lib/arm64-v8a/libflutter.so`
  (Flutter semantics), and `network` (`real`) when the manifest declares
  `android.permission.INTERNET` and the Host can give a network. The app
  then reaches real servers, as on a phone. Test a development build. For a
  production build, a build whose server you do not know, private data or
  repeatable tests, launch with
  `services: [{"id": "network", "profile": "off"}]`, unless the user asks for a
  real server test. `network` stays `off` with
  the reason in `auto` when the Host has no `pasta`, under the persistent Host
  Zygote, and with `gms: microg`. An explicit
  `services` entry for that module (including `off`) always wins, and an
  auto-attached module whose system APK is missing is skipped as `off` with
  the reason added to `auto` in the launch reply's `modules[]` row (an
  explicit `real` spec still refuses with `SYSTEM_APK_MISSING`). Off
  hardware modules answer like a stock phone without the hardware (off nodes:
  no biometric hardware, empty USB/MIDI device lists, no camera); other names
  a module does not serve are either a tombstone that answers
  `UNSUPPORTED_ANDROID_API` naming the module and the attach call, or Android's
  real missing path (`null`) where AOSP builds working behaviour out of it — see
  [`../MODULES.md`](../MODULES.md). With `network: real`, `raydo_net`,
  `raydo_service_ctl {module: "network", op: ...}`, and `raydo-netd` expose the hot
  controls `offline`, `online`, `delay {ms, jitter_ms, loss_pct}`, `speed
  {down_kbps, up_kbps}` or `{preset: gsm|edge|umts|hsdpa|lte|full}`, `hostport`,
  and `status`; `speed` caps both directions with `tc tbf` on the session veth
  (downlink on the relay veth, uplink on the session peer), and `0/0` or `full`
  clears the caps. The opt-in `network` config
  `{"block": ["telemetry", "host.example.com", "*.example.com"]}` makes the
  Session's `dnsproxyd` answer "no such host" (`UnknownHostException`) for those
  names; `telemetry` expands to the Crashlytics, Firebase logging,
  Google Analytics and Mixpanel hosts, and `raydo_net status` reports the active
  names, their count and `lookups_refused`. It is **by name only**: direct IP
  connections, cached answers and other DNS paths are not blocked. Unknown
  config keys are refused. WebView page DNS also uses the Session `dnsproxyd`
  through the per-Session proxy. The same block list and offline fault apply
  to pages. `network: real` sends real telemetry from release builds. Use this
  preset (or add your own names) when the app must not reach those hosts.
  With the `network` module off the session is
  an airplane-mode device: apps holding `INTERNET` get a private netns with only
  `lo` up (127.0.0.1/::1, `localhost` and `InetAddress.getLocalHost` work;
  non-loopback connects fail with `ENETUNREACH` and DNS with
  `UnknownHostException`; the host's loopback is unreachable), while apps
  without `INTERNET` get seccomp `EACCES`. Under the opt-in persistent Host
  Zygote (`RAYDO_ART_ZYGOTE=on`), a session requesting `network: real` is refused
  before any guest starts with `UNSUPPORTED_CONFIGURATION`: `network: real` is
  not supported under the persistent Host Zygote (`RAYDO_ART_ZYGOTE=on`); run
  without the zygote. An offline session under the `RAYDO_ZYGOTE_APP` seam keeps
  the default deny blob, so an app holding `INTERNET` gets `EACCES` instead of
  the private netns (the pre-W8 behaviour). With `system.battery` off, `batteryproperties` is an off
  node answering AOSP's unsupported-property status `-22`
  (`BatteryManager.getIntProperty`/`getLongProperty` return `MIN_VALUE`),
  AOSP's no-battery sticky `ACTION_BATTERY_CHANGED` is published with
  `present=false` (health/status unknown, level 0, scale 100, plugged 0,
  voltage/temp 0, empty technology, the six stock zero extras, sequence 1), and
  `batterystats` is an off node answering the no-battery state (`isCharging`
  false, time-remaining -1, accounting no-ops only with
  `UPDATE_DEVICE_STATS`). WebView zoom:
  `setSupportZoom`/`setBuiltInZoomControls` are honoured via CDP page-scale
  pinch clamped to the page's `minimum-scale`/`maximum-scale` and
  `user-scalable=no`. `setBuiltInZoomControls` and `setDisplayZoomControls` store
  their values and never throw, like stock. The effective state
  `builtInZoomControls && displayZoomControls` is refused with a synchronous
  `UnsupportedOperationException` from the page-load entry points
  (`WebView.loadUrl`, `loadData`, `loadDataWithBaseURL`, `reload`) and from
  `goBack`/`goForward`, so the stock/React Native sequence
  `setBuiltInZoomControls(true); setDisplayZoomControls(false)` before a load works
  (including when layout runs between the setters), and a caller's `try/catch`
  around the load sees the refusal. `setDisplayZoomControls(true)` with built-in
  controls off is accepted (nothing can show); changing settings to the conflicting
  state on an already-loaded WebView is not refused until the next load or
  `goBack`/`goForward`, and in-page link navigation does not re-check the conflict
  (it stays unhonoured until a guarded entry point). The broker's raw-wire default
  is `displayZoomControls=true`.
  A `real` module's declared system APK missing from
  the host refuses launch with `SYSTEM_APK_MISSING` naming the module, package,
  file and staging command. A module at `stub`/`scripted` is a documented
  stand-in, never a real implementation: `raydo_launch` lists the attached
  modules only (`verbose: true` keeps the full catalog), `raydo_services` and
  `verdict.json` carry the full `modules` rows with profile and fidelity, while
  per-step replies (`raydo_tap`, `raydo_observe_tree`, …) carry a compact
  `modules_summary` (`{attached, total}`). Only `hot` modules can be
  attached/detached on a live session; an `at-launch` module (e.g. `core`) is
  refused with the launch call in the message.
  `raydo_capabilities {"session_id": "..."}` shows one session's attached set.

* **Google Play services are absent by default, and Raydo says so like a phone without them.**
  By default, sessions have no `com.google.android.gms`, `com.android.vending` or
  `com.google.android.gsf`, and nothing fakes them (if a session installs a
  GMS/microG package — for example via `--extra-apk` — queries for that
  installed package are answered normally from the session package table and are
  not counted as absent). When absent, the framework answers as stock
  Android does: `getPackageInfo`/`getApplicationInfo` throw `NameNotFoundException`,
  `resolveService` is `null`, `queryIntentServices`/`queryBroadcastReceivers` are
  empty, `checkSignatures` is `SIGNATURE_UNKNOWN_PACKAGE` (-4), `getInstalledPackages`
  lists only what the session installed plus the image's own `android` package, `bindService` returns `false`,
  `startService` returns `null` (an implicit, package-less service intent still throws
  `IllegalArgumentException: Service Intent must be explicit` on targetSdk >= 21, from
  the framework itself). Real Google client libraries degrade on that (the
  availability check answers `SERVICE_INVALID`, Play Review/Asset Delivery report
  `PLAY_STORE_NOT_FOUND`, `FirebaseMessaging.getToken()` does not produce a token).
  Play Integrity, Billing and real FCM delivery are not available; an app that
  hard-requires GMS stays on its own error screen.
  When an app probes any of those packages while absent, or a GMS/Play action
  such as `com.google.android.c2dm.intent.REGISTER` that resolves to nothing
  (probes targeting an installed GMS/microG package are answered normally and are
  not counted as absent probes; an attached synthetic `gms` package never produces
  an absence claim), Raydo counts it as **`gms_probed`**
  (packages, actions and the Android API used): the first probe raises one
  `info_only` capability prompt with `none_required` ("app probed Google Play
  services; Raydo answered absent, as a phone without GMS would"; absence is the
  default and nothing is faked), `raydo_services` `status`/`list` carries the live
  `gms_probed` block, and `verdict.json` carries `gms_probed` plus a `notes` entry
  once the run ended. If a test needs the labelled `gms` FCM module, attach it
  explicitly with `gms:stub` or `gms:scripted`; it exercises scripted token and
  RECEIVE push only, never attaches automatically, and reports
  `spoofed_signature:false`. Use `gms_probed` to explain a failure ("the screen
  shows an error because the app wanted GMS"), not to work around it: never rewrite
  the app to hide it and never read it as a pass. A session whose app never probes
  carries no `gms_probed` field and pays nothing.

* **WebView settings (`webview: real`) follow an explicit support matrix, never a silent no-op.**
  The provider stores every getter's value. Values Raydo cannot honour throw a structured
  `UnsupportedOperationException` naming the setter and value (the app crashes with that
  message; the verdict's `error.details.session_exit.guest_crash` carries it).
  Values applied to the engine (`view.settings`; pre-create values are replayed after
  `view.create`):

  | setter | applied values | engine action |
  |---|---|---|
  | `setJavaScriptEnabled`, `setUserAgentString` | any | `view.create` / `Emulation.setScriptExecutionDisabled`, `view.setUserAgent` |
  | `setCacheMode` | integer `LOAD_DEFAULT` (-1), `LOAD_NO_CACHE` (2) | `Network.setCacheDisabled` (false / true); non-integer/null is `BAD_REQUEST` |
  | `setLoadsImagesAutomatically`, `setBlockNetworkImage` | any | `Network.setBlockedURLs` image patterns |
  | `setBlockNetworkLoads` | any | `Fetch` pauses each `http(s)` request: the app's `shouldInterceptRequest` answers first, everything else fails with `BlockedByClient` |
  | `setUseWideViewPort`, `setLoadWithOverviewMode` | any | `Emulation.setDeviceMetricsOverride` (`mobile`) / `Emulation.setPageScaleFactor` |
  | `setTextZoom` | positive percent | `text-size-adjust` style injected per document + `Emulation.setDeviceMetricsOverride` `textLayoutMode: mobile` |
  | `setStandardFontFamily`, `setFixedFontFamily`, `setSansSerifFontFamily`, `setSerifFontFamily`, `setCursiveFontFamily`, `setFantasyFontFamily` | any string, once per WebView | `Page.setFontFamilies` (CDP permits one call per target; a later different value is rejected, the same value is accepted) |
  | `setDefaultFontSize`, `setDefaultFixedFontSize` | clamped 1..72 | `Page.setFontSizes` |
  | `setDomStorageEnabled` | any bool | per-view `Page.addScriptToEvaluateOnNewDocument` (`runImmediately: true`) overriding `localStorage`/`sessionStorage` getters to `null`; re-enabling removes the script (takes effect on the next navigation) |
  | `setSupportMultipleWindows` | any bool | provider `setSupportMultipleWindows(true)`: `window.open` / `target=_blank` reaches `WebChromeClient.onCreateWindow(view, isDialog, isUserGesture, resultMsg)` with a `WebViewTransport`; returning `false`, setting no WebView, or adopting a target the opener already destroyed closes the popup target (`NO_VIEW`, handled as a cancelled adoption that resets the child without throwing into the app), setting a live WebView adopts it. The broker auto-attaches popup targets and resumes them with `Fetch.enable` armed from the opener's file policy; concrete popups pause at their first Document request, so a closed popup never loads its URL and a file/content popup cannot read the Host filesystem. A blank/`about:blank` popup is not held before the guest decides, so inline content written into it by the opener can run before `onCreateWindow` returns; avoid relying on a closed blank popup never executing inline script. A popup pairs with a `window.open` only from the same opener target within the 500 ms window; when more than one target or open is eligible, the gesture is withheld for every member and an ambiguous blank popup carries no URL. An expired or cancelled blank popup clears its claim immediately, while a concrete target's URL claim is guarded for the window. When the popup's paused Document URL is already known, the broker supplies it for the `newWindow` event before the provider decides. An adopted popup applies the child WebView's `view.create` settings (user agent, JavaScript, and `javascriptInterfaces`) once on the server before starting its first navigation (the provider does not replay them); a target lost anywhere in adoption is a cancelled adoption (`NO_VIEW` resets the child without throwing into the app), while validation errors keep `BAD_REQUEST`/`UNSUPPORTED` even if cleanup destroys the target. The paused Document request is redirected to `about:blank` and re-navigated, so a form POST body and its `Referer` are not replayed on that first navigation. Evicting the oldest popup clears it from the opener pump and closes its target on a worker with retries; failed closes are retained and reported in `engineStatus.evictionFailures`. With the stock default `setSupportMultipleWindows(false)`, the provider closes the paused target, runs `WebViewClient.shouldOverrideUrlLoading`, and calls `loadUrl` in the same WebView; `onCreateWindow` is never called. Raw wire `view.settings {supportMultipleWindows:false}` instead installs `POPUP_BLOCK_SOURCE` (restored on `true`), closes popup targets, and emits no `newWindow`. A popup without a user gesture follows `setJavaScriptCanOpenWindowsAutomatically`. |
  | `setJavaScriptCanOpenWindowsAutomatically` | any bool | default `false`, as on stock. The broker decides once the popup is paired with its `window.open`: with `false` a popup without a user gesture has its target closed and sends no `newWindow`, so there is no navigation and no callback; with `true` it takes the same path as a tapped popup and `onCreateWindow` reports `isUserGesture=false` (with `setSupportMultipleWindows(false)` it navigates the same WebView). A popup with a user gesture is never affected. A gesture withheld as ambiguous counts as no gesture. Unlike stock, a blocked `window.open` returns a window that closes instead of `null`. A raw wire client that never sends the setting is offered every popup. |
  | `setMixedContentMode` | `ALWAYS_ALLOW` (0), `NEVER_ALLOW` (1), `COMPATIBILITY_MODE` (2) | default is `NEVER_ALLOW` (matching stock target >= 21). `0` allows insecure subresources; `1` blocks every insecure subresource of an `https`/`wss` document in the Fetch intercept; `2` blocks active mixed content (everything except `Image`/`Media`). Blocking follows the requesting frame's URL (tracked per frame from `frameNavigated`), including an `https` iframe inside an `http` page; `http(s)` subframe `Document` requests are paused while a restricting document is present (top-level navigation is never a mixed-content subresource). Loopback `http` pages (`localhost`, `127.0.0.0/8`, `::1`) are not restricting documents, matching Chromium, so they load insecure subresources |
  | `setAllowFileAccess` | any bool | default `false` for every app regardless of its `targetSdkVersion`; stock defaults to `true` when the app targets API 29 (Q) or below and `false` for API 30+ (R+). With `true`, Raydo serves regular files only under the app's own `getDataDir()` (the files and cache directories are derived from it) through the provider intercept with the right MIME type and status 200: the provider opens the path once with `Os.open` using `O_NONBLOCK` before `fstat`, validates the opened descriptor's `/proc/self/fd` real path and regular-file status, and reads from that same descriptor; paths with `..` or NUL, symlink/canonical escapes and a symlink swapped after canonicalisation are denied, and the trusted root is recomputed from the app's mutable data-directory path, so a guest that replaces its own package directory with a symlink can redirect reads only to files it could already read (no Host or cross-Session escape). It refuses with `net::ERR_ACCESS_DENIED` (the same error as `false`): `getExternalFilesDir()`/`getExternalCacheDir()`, `getObbDir()`, shared/external storage (`/sdcard`, `/storage`, `/mnt/...`) and every other path outside the app data directory — stock with `allowFileAccess=true` serves any file the app can read. `false` denies all non-asset `file://` (including `file://localhost/...`); `file:///android_asset/` is always served, while `file:///android_res/` is not implemented and is refused honestly with `ERR_ACCESS_DENIED`. Files are read whole without a size cap or `Range` support (a large file can hit the wire/frame limit). An optional initial `url` on `view.create` is navigated after the view's settings and interception policy are installed, so it follows the same `file://` policy and is never loaded directly by the engine target creation. The broker enforces `file://` per view, fails closed on any non-fulfill file answer, and has no global `--allow-file-access-from-files` flag. `fetch()` on a `file://` page is transported over XHR by a new-document shim that captures native `XMLHttpRequest`/`URL` and preserves `Request` bodies; the same per-view policy gates every request. |
  | `setAllowFileAccessFromFileURLs` | any bool | default `false`. Controls script-initiated cross-origin `file://` reads: `false` refuses `XHR`/`Fetch`/`EventSource`/`Ping`/`Other` requests in the broker (the fetch shim sends `fetch` over XHR), `true` allows served app files and asset script reads. Images, stylesheets, fonts, media, scripts and iframe documents load normally when the file itself is allowed (`allowFileAccess=true` or `file:///android_asset/`), matching stock; `android_asset` embeds are served regardless of `allowFileAccess`. `Access-Control-Allow-Origin: *` is added only when `allowFileAccessFromFileURLs=true` and is stripped from fulfilled file responses otherwise. The wire `view.settings` accepts `allowFileAccess` and `allowFileAccessFromFileURLs`; for an older provider that does not send them the broker infers script-read access from `access-control-allow-origin: *`; universal file-origin access stays refused. |
  | `setDownloadListener` | any listener | provider stores the `DownloadListener`; CDP `Browser.setDownloadBehavior` (`deny`) + `downloadWillBegin` send the broker's download event to the provider, which calls `onDownloadStart(url, userAgent, contentDisposition, mimeType, contentLength)` |
  | `CookieManager` (singleton) | `setAcceptCookie(bool)`, `setAcceptThirdPartyCookies(view, bool)`, `setCookie`, `getCookie`, `removeAllCookies`, `removeAllCookie`, `removeSessionCookies`, `removeSessionCookie`, `removeExpiredCookie`, `hasCookies`, `flush` | mapped to the session's Chromium `BrowserContext` through `Storage.*Cookies` with the context id. `setAcceptThirdPartyCookies` defaults to `false` and is applied per view/target (measured isolated across two Sessions on one shared engine with `Network.setCookieControls`; `Network.enable` is called once per view only when a network/cookie setting needs it). `setCookie` parses RFC 1123/850/asctime HTTP-date `Expires=` with `Max-Age` taking precedence; `hasCookies` ignores expired cookies; `parse_cookie_url` strips ports from bracketed IPv6 hosts; cookie ops on a stale engine generation return `NO_VIEW`. `setAcceptCookie(false)` applies to every page, popup and later WebView of the Session, and never to another Session: requests carry no cookie (the engine writes an empty `Cookie:` header), `Set-Cookie` is discarded, `document.cookie` and `cookieStore` read empty and `navigator.cookieEnabled` is `false`. The app's own `setCookie`/`getCookie`/remove calls keep working on the stored cookies, as on Android, and `setAcceptCookie(true)` gives them back to open pages without a reload. While cookies are off, the features whose requests the engine cannot strip are refused: WebSocket (the page gets an `error` event), and service worker, shared worker, nested worker and speculation rules (`NotSupportedError` with `Raydo UNSUPPORTED: …`, or no request). `setAcceptCookie(false)` itself throws with `UNSUPPORTED` when a service or shared worker already started in the Session. The context is ephemeral, so `flush()` is a no-op that reports `persisted: false, ephemeral: true` |
  | `canGoBack`, `canGoForward`, `goBack`, `goForward`, `copyBackForwardList` | — | `view.history` wire op over CDP `Page.getNavigationHistory` / `navigateToHistoryEntry`; the initial `about:blank` entry is hidden when real history exists. `copyBackForwardList()` returns a read-only `WebBackForwardList` of the engine entries (URL, title, current index and item; out-of-range `getItemAtIndex` returns `null`; `getOriginalUrl` returns the entry URL and `getFavicon` returns `null`) |
  | `getProgress` | — | progress is `10` when the new page starts and `100` when it is finished, and `onProgressChanged` gets both; `loadUrl`/`loadData` before layout are queued until `view.create` (never `NO_VIEW`); navigation tickets order only the `Page.navigate` command dispatch, not the load-completion wait, so a later explicit load starts promptly behind a stalled initial popup or `view.create` URL and wins, while two app `loadUrl`/`loadData` calls stay serialised as in stock WebView |
  | `WebViewDatabase` (singleton) | — | the provider saves no form data or passwords: `hasFormData` and `hasUsernamePassword` answer `false`. HTTP-auth credentials that the app sets are kept for the life of the process and returned to `getHttpAuthUsernamePassword` (for use in `onReceivedHttpAuthRequest`) |
  | `WebViewFactoryProvider.Statics` | — | `getDefaultUserAgent` returns the shared engine UA; `findAddress` returns `null`; `setWebContentsDebuggingEnabled` accepted; `clearClientCertPreferences` runs its callback; `parseFileChooserResult` uses stock intent parsing; safe-browsing `initSafeBrowsing`/`setSafeBrowsingWhitelist` answer `false`; `getSafeBrowsingPrivacyPolicyUrl` returns a non-null policy URL. `getWebViewClassLoader` returns the provider class loader, so `WebViewFeature.isFeatureSupported` answers `false` honestly |

  The rest of the `WebView` API works as on Android, with these limits:

  | area | works | limit |
  |---|---|---|
  | Size | `getContentHeight`, `getContentWidth`, `getScale`, `wrap_content`, a WebView that is not attached yet | — |
  | Drawing | `postVisualStateCallback`, `onPageCommitVisible`, `capturePicture` | the picture is the last frame |
  | Loading | extra headers, `postUrl`, `loadDataWithBaseURL` with the base URL as the origin and the history URL in `getUrl()`, `javascript:` URLs, `saveWebArchive` | — |
  | Callbacks | page start, progress, title, console, resources, HTTP errors, `onReceivedError`, visited history, scale, close window, alert / confirm / prompt / before-unload dialogs, `onShowFileChooser` (`content://` and `file://` URIs), `onGeolocationPermissionsShowPrompt` / `HidePrompt` + `GeolocationPermissions` (reads from Session `location` module), `onPermissionRequest` / `onPermissionRequestCanceled` (`getUserMedia`; grants without a capture device return `NotFoundError`, never fake media), `onShowCustomView` / `onHideCustomView` (`element.requestFullscreen`), `onReceivedHttpAuthRequest` (`HttpAuthHandler` proceed/cancel/useHttpAuthUsernamePassword), `onReceivedSslError` (`SslErrorHandler` proceed/cancel, `SslError` primary error/url/X.509 certificate), `onReceivedIcon` / `onReceivedTouchIconUrl` / `getFavicon` (favicon downloads start at the first `WebIconDatabase.open`, provider-wide; before open a page with a declared icon makes no icon request and reports only its touch icon URLs) | no client-certificate callback |
  | History | `saveState`, `restoreState`, `clearHistory`, `goBackOrForward` | restored entries load again from the network |
  | JavaScript | interface results keep their type; `evaluateJavascript` | — |
  | Input | hardware keys, mouse wheel, long press, the View's own focus | — |
  | Find | `findAllAsync`, `findNext`, `clearMatches` | a match must be inside one text node; no `showFindDialog` |
  | Timers | `pauseTimers` and `resumeTimers` stop and restart `setTimeout`, `setInterval` and `requestAnimationFrame` in every WebView of one Session, including existing frames, cross-origin frames, new WebViews and pages created while paused, with pending delays keeping their remaining time; another Session is unaffected; the provider queues the wire call off the UI thread in call order; the shim is invisible to pages with no enumerable globals or pause marker and keeps native timer metadata (`name`, `length`, property descriptors and `toString` text); `onPause` stops frames | layout, HTML parsing, CSS transitions and animations, media, `Worker` timers and engine-internal timers are not paused (the pinned Chromium has no page timer-pause primitive); a pause or resume on a page blocked by a JavaScript dialog, HTTP auth or TLS error returns an honest error instead of blocking |
  | Storage | `WebStorage` delete and usage | no `getOrigins` |
  | Not available | — | printing, translation, tracing |

  The guest wire `hello` is bound to the connection's gate-assigned Session: a
  non-empty `session` that differs is rejected with `BAD_REQUEST` and a later
  greeting cannot rebind the connection; omitting `session` (or repeating the
  same connection's greeting) still works. `view.create` accepts an optional
  `javascriptInterfaces` object (`{name: [method,…]}`) so pre-registered
  interfaces are installed on the new document before the first popup page or
  initial navigation runs. The broker still accepts `loopbackIntercepts: true`
  on `view.create` for older providers; the current provider does not send it
  and does not intercept loopback page requests.

  A WebView page follows the Session network rules for HTTP(S), WebSocket and
  DNS: the shared broker runs a per-Session SOCKS5 proxy and gives every
  Session Chromium context its own `proxyServer` (`Target.createBrowserContext`)
  and `proxyBypassList: "<-loopback>"`, so Chromium sends loopback requests
  through the proxy too, never directly from the engine. With `network: off`,
  non-loopback connections fail before connect (the page gets an `error`
  event) and the Session's `unsupported.jsonl` gets a `kind:
  webview_network_block` record; loopback (`localhost`, `*.localhost`,
  `127.0.0.0/8`, `::1`, `0.0.0.0`/`::`) stays allowed but connects inside the
  Session guest network namespace through a loopback-only egress helper, so it
  reaches a guest server and never the Host. In `off` mode names are not
  resolved, so a name that would resolve to loopback (`localtest.me`) is
  refused. A `network` deny-list entry (exact host or `*.` wildcard) blocks
  matching hosts before resolution with reason `block_list`. With `network:
  real`, the proxy resolves names through the Session `dnsproxyd` (the same
  resolver, block list and offline fault as app `HttpURLConnection`), so
  `localtest.me` resolves and reaches the guest loopback; every connection
  dials through the Session egress helper inside the Session network namespace.
  The egress helper is requested from `raydo-netd` on the first page
  connection, not at launch. Host loopback is reachable only through an
  explicit Host port opt-in (`hostport`, `dev_server`, Metro or `adb reverse`):
  `off` mode connects to the opted-in Host port directly and `real` mode uses
  the Session network forwarder; without an opt-in a Host server is never
  reached. A missing or exited helper fails closed with reason
  `egress_unavailable` and the page sees `net::ERR_CONNECTION_REFUSED`;
  proxy name-resolution failures report `net::ERR_NAME_NOT_RESOLVED`, and
  block or `off` failures keep their recorded reason. WebRTC non-proxied UDP
  is disabled in the engine
  (`--force-webrtc-ip-handling-policy=disable_non_proxied_udp`); UDP
  association attempts are refused and recorded with reason `webrtc_udp`.
  Two Sessions on one engine keep separate proxies and rules. Broker attach
  lines without a `network` field (older callers) stay unrestricted. DNS
  queries are never made for a blocked host. An attached `webview` follows
  `network: off`, including `gms: microg`.

  A WebView page that changes DOM, CSS or JS without a guest frame post (for
  example a dev-server WebSocket live reload) reports a `damage` WebAPI event
  from an injected MutationObserver (16 ms throttle, also on load and resize).
  The broker sends `render.invalidated`, so the provider pulls a new frame and
  the live view and screenshots show the change without a page reload.

  Main-frame document requests in a served view are paused by `Fetch` until
  `nav.shouldOverride` answers: a denied navigation fails with `net::ERR_ABORTED`
  without committing or entering history, and an allowed navigation continues
  before `shouldInterceptRequest`. Explicit app loads skip the override
  callback, and `view.history` back/forward stops pausing documents for that
  navigation.

  `WebSettings` parity: a `WebSettings` setter never crashes an app with
  `UnsupportedOperationException` when the Android 14 emulator accepts the call.
  Defaults match Chromium `AwSettings` on API 34: `getDefaultTextEncodingName() == "UTF-8"`,
  `getMinimumFontSize() == 8`, `getMinimumLogicalFontSize() == 8`,
  `getDefaultFontSize() == 16`, `getDefaultFixedFontSize() == 13`,
  `getLayoutAlgorithm() == NARROW_COLUMNS`, `getDomStorageEnabled() == false`,
  `getAllowContentAccess() == true`, `getAllowFileAccess() == false`,
  `getMediaPlaybackRequiresUserGesture() == true`, `getMixedContentMode() == MIXED_CONTENT_NEVER_ALLOW`,
  `getSafeBrowsingEnabled()` follows the manifest meta-data (default `true`).
  Invalid `setLayoutAlgorithm(null)` throws `IllegalArgumentException`, and
  `setBlockNetworkLoads(false)` without `INTERNET` permission throws `SecurityException`,
  matching Android 14.

  Real per-view engine behaviour: `setTextZoom` (> 0), `setDefaultTextEncodingName`
  (injects `charset` when header, BOM, and `<meta charset>` omit it),
  `setCacheMode` (`LOAD_DEFAULT`, `LOAD_NO_CACHE`, `LOAD_CACHE_ONLY`),
  `setMixedContentMode` (0, 1, 2; out-of-range treated as never allow),
  `setAllowContentAccess` (`content://` via `ContentResolver`),
  `setAllowFileAccess`, `setAllowFileAccessFromFileURLs`,
  `setAllowUniversalAccessFromFileURLs` (per-view CORS headers for `file://` documents only),
  `setMediaPlaybackRequiresUserGesture` (per-view user activation when `false`),
  `setDomStorageEnabled`, `setJavaScriptEnabled`, font sizes and first font-family apply,
  viewport and image/network blocking.

  No visible effect on Android 14 (accepted and returned by getters): `setDatabaseEnabled`
  (WebSQL removed; getter returns `false`), `setSafeBrowsingEnabled`, `setOffscreenPreRaster`,
  `setLayoutAlgorithm(NORMAL | SINGLE_COLUMN | NARROW_COLUMNS)` (deprecated layout modes;
  Chromium 157 only uses the value to enable text autosizing for `TEXT_AUTOSIZING`),
  and the deprecated setters (`setSavePassword`, `setSaveFormData`, `setLightTouchEnabled`,
  `setEnableSmoothTransition`, `setRenderPriority`, `setPluginState`, `setDatabasePath`,
  `setGeolocationDatabasePath`, `setDefaultZoom`).

  Honest per-view limitations (accepted, returned by getters, and logged once per view to
  logcat and the Session's `unsupported.jsonl` with `kind: "webview_limitation"`):
  `setMinimumFontSize`, `setMinimumLogicalFontSize`, `setNeedInitialFocus`,
  `setDisabledActionModeMenuItems` (non-zero), `setTextZoom` (<= 0),
  `setCacheMode(LOAD_CACHE_ELSE_NETWORK)` (expired entries are not served without revalidation),
  `setBuiltInZoomControls(true)` with `setDisplayZoomControls(true)` (no on-screen zoom buttons),
  `setLayoutAlgorithm(TEXT_AUTOSIZING)` (text autosizing is not enabled),
  and a second different font-family change after `Page.setFontFamilies` was applied.
  `CookieManager.setAcceptCookie(false)` after a service or shared worker started still throws.
  DOM-storage caveats: disabling takes effect immediately and on every new document/iframe
  via the injected getters; `delete window.localStorage` cannot restore it; another
  same-origin WebView with DOM storage enabled is unaffected, but cross-window `storage`
  events from it are not suppressed; re-enabling takes effect only on the next navigation.

  Visibility is provider-side only: hiding a WebView stops the provider pulling frames, and
  the broker's `view.setVisibility` changes no engine state. Its reply reports
  `engineApplied: false` and `engineVisibility: "unchanged"` (never echoes the request as
  applied). `document.visibilityState` stays `visible`, `visibilitychange` never fires, and
  JS timers are not throttled. The pinned `chrome-headless-shell` 157.0.8103.78 has no CDP
  command that changes page visibility: `Page.setWebLifecycleState` accepts only
  `frozen`/`active` (`hidden` fails with `Unidentified lifecycle state`), leaves
  `document.visibilityState` `visible`, dispatches no `visibilitychange` and did not stop
  `setInterval`; `Emulation.setFocusEmulationEnabled` changes focus only;
  `Target.createTarget` `hidden`/`background`/`focus` options, `Page.bringToFront` and
  `Target.activateTarget` leave `document.visibilityState` `visible`. The engine also runs
  with `--disable-background-timer-throttling`. Page lifecycle freeze/resume is not
  emulated (the pinned engine leaves its compositor stuck after
  `Page.setWebLifecycleState` frozen/active).

* **Started services run like AOSP's `ActiveServices`; a few things are reported, not modelled.**
  `Context.startService` / `startForegroundService` to a service of any installed package
  (the package's process is spawned lazily if it has none) delivers `onCreate` once and then
  `onStartCommand(intent, flags, startId)` with `startId` counting 1, 2, ... per service;
  `stopService`, `Service.stopSelf()`, `stopSelf(startId)` and `stopSelfResult(startId)` end the
  start (a stale `startId` does not stop it) and `onDestroy` runs only when nothing needs the
  service any more: a started service survives the last unbind, a bound service
  (`BIND_AUTO_CREATE`) survives `stopService` until it is unbound. A start to a component that
  does not resolve still returns `null` / `stopService` `false`. `startForeground` posts its
  notification (marked `FLAG_FOREGROUND_SERVICE`) to `system.notifications` when attached, else
  to the recording notification service. The `core` control `started_services` (and the
  `started_services` block of `raydo_services` `status`/`list`) lists every started service:
  start ids, queued/delivered starts, the last `onStartCommand` result
  (`START_STICKY`/`START_NOT_STICKY`/`START_REDELIVER_INTENT`), `stop_if_killed`, foreground state,
  and `events`. Not modelled, and said so in `events` instead of silently passing: restarting a
  sticky service after its process died (`restart_not_implemented`); the 30 s
  `startForegroundService` -> `startForeground` contract is enforced by stopping the service
  (`foreground_start_timeout`, `foreground_contract_violated`) but raises no ANR/crash;
  background-start restrictions (`IllegalStateException` / `ForegroundServiceStartNotAllowedException`
  for a background app) are not enforced (`background_start_check`); `android:process` is not
  modelled (one process per package).

* **Protected broadcasts need the image's own list.** An app that sends a framework
  `<protected-broadcast>` gets a `SecurityException`. If Raydo cannot read `framework-res.apk`,
  it refuses only its 13 built-in actions. The first check that needs the list then adds one
  `warnings` entry to `raydo_services` `status`/`list`, with code
  `PROTECTED_BROADCAST_LIST_UNAVAILABLE` and the `reason`. Run `raydo doctor` and restore the
  image before you trust a broadcast result from that Session.

* **`RenderNode`s, blur and layer shadows.** Raydo windows have a software canvas.
  When a window draws a `RenderNode`, or shows a `RenderEffect` or a raised
  Compose layer, Raydo records the whole window and replays it on the CPU with the
  image's own `libhwui`. The window stays in this mode until it closes. Its row in
  `windows` of the UI tree then has `render_nodes: "replay"`, and it needs no
  action. `render_nodes: "lost"` means that Raydo does not know this `libhwui`
  build: effects and layer shadows are missing from the pixels, and
  `Canvas.drawRenderNode` throws the stock `IllegalArgumentException: Software
  rendering doesn't support drawRenderNode`. Raydo then adds the warning
  `RENDER_EFFECT_LOST` to the launch and observation replies, and the note
  `render_effect_lost` to a verdict. Do not trust a pixel check of such a window.
  Known differences from a phone:
  * An app-owned `new Canvas(bitmap)` still throws on `drawRenderNode`, as on a phone.
  * In a window without a trigger, the shadow of a raised view and the overscroll
    stretch are not drawn. The state of the stretch (`EdgeEffect.getDistance()`)
    is the same as on a phone.
  * Force dark is not applied.
  * `Canvas.drawMesh`, and `Canvas.drawPicture` with a picture that holds a
    `RenderNode`, throw the stock exception of the software canvas in a window
    without a trigger.
  * `isHardwareAccelerated()` of a view is `true` only in a window in replay mode.
  * A frame with the overscroll stretch shader takes about 0.3 s.

* **Live wallpaper chooser (`system.wallpaper`).** The `real` profile stages the
  `com.android.wallpaper.livepicker` system app to answer `LIVE_WALLPAPER_CHOOSER`,
  `CHANGE_LIVE_WALLPAPER` and `SET_WALLPAPER`. It lists installed live wallpapers
  and previews the real `WallpaperService.Engine`; its frames render through the
  software window canvas (`Surface.lockHardwareCanvas()` from framework overlay
  v4). "Set" stores the component, returns `RESULT_OK`, and
  `WallpaperManager.getWallpaperInfo()` reports that component. Raydo has no
  home-screen wallpaper to draw, so the live wallpaper does not appear behind
  apps. The module auto-attaches when the app manifest declares
  `android.software.live_wallpaper` or its DEX references a live wallpaper
  service or intent; explicit `system.wallpaper:real` is also accepted.

* **Screen capture (`system.media-projection`).** The `real` profile stages the
  `com.android.systemui` consent activity
  `com.android.systemui.media.MediaProjectionPermissionActivity` and the
  `media_projection` service (`android.media.projection.IMediaProjectionManager`).
  `MediaProjectionManager.createScreenCaptureIntent()` resolves to that activity
  through the framework's `config_mediaProjectionPermissionDialogComponent`
  resource. The dialog shows the Android 14 title and warning with the app
  label, `Entire screen` / `A single app`, `Start now` and `Cancel`. `Start now`
  creates a real `IMediaProjection` token and returns `RESULT_OK` with its binder;
  `Cancel` returns `RESULT_CANCELED` with no data. A single-app choice is refused
  honestly with `RESULT_CANCELED` (single-app capture is not implemented). The
  Android 14 rules are enforced: starting projection requires a foreground
  service of type `mediaProjection` (`FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION`,
  type 32), `registerCallback` must run before `createVirtualDisplay`, and a
  token can be used once (a second capture on a targetSdk 34 token stops the
  current projection and throws the `REUSE_ERROR` `SecurityException`). A
  `VirtualDisplay` surface receives the Session's composited frames through the
  existing guest camera frame-sink path, scaled to the requested size. Layers
  with `FLAG_SECURE` composite as opaque black, `IVirtualDisplayCallback`
  receives `onPaused`, `onResumed` and `onStopped`, and a capture with no frame
  sink adds one `unsupported.jsonl` note. `MediaRecorder` with
  `VideoSource.SURFACE` records the screen to an H.264 MP4, with or without
  microphone audio (`AudioSource.MIC`); `MediaCodec.createInputSurface()` and
  `createPersistentInputSurface()` + `setInputSurface` work with the
  `c2.android.*` encoders. `MediaCodecList` reports 54 codecs including
  `video/avc` (`c2.android.avc.encoder`), `video/hevc`, `video/mp4v-es`,
  `video/3gpp`, `video/x-vnd.on2.vp8` and `video/x-vnd.on2.vp9`.
  CameraX `VideoCapture` records H.264 MP4 from Camera2 frames; the known
  `libgui` build answers `H2BGraphicBufferProducer@2.0 getConsumerUsage` and
  the guest registers the `EGLExt` JNI natives.
  `MediaRecorder.VideoSource.CAMERA` stays unsupported: `prepare()` succeeds,
  then `start()` fails with
  `RuntimeException: start failed.` because API-1 `ICameraService.connect`
  answers `UNSUPPORTED_OPERATION` (`hw.camera: connect (API-1 camera)`).
  Playback audio capture works: `IAudioService.registerAudioPolicy` accepts
  `AudioPolicyConfig` (`AudioMix` and `AudioMixingRule`), enforces the
  registration permissions, and holds callback references. `AudioRecord`
  playback-capture sources receive the mixed PCM of matching active
  `AudioTrack`s, honour usage, `ALLOW_CAPTURE_BY_*` policy and
  `forceRemoteSubmixFullVolume`, and release their policy on stop. RecorderX
  with internal sound records H.264 video with AAC audio. The module
  auto-attaches when the
  manifest declares `android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION` or the
  DEX references `MediaProjection`, `MediaProjectionManager` or
  `android.media.projection.ACTION_SCREEN_CAPTURE`; explicit
  `system.media-projection:real` is also accepted.

* **Package installer (`PackageInstaller`).** `IPackageInstaller` sessions stage APK files under the Session and verify signatures. Installs go through the package manager (`install_prepared_extra_package`), not a second path. Split APKs in one session, updates, uninstall and `requestUserPreapproval` work. Without `INSTALL_PACKAGES`, commit sends `STATUS_PENDING_USER_ACTION` to the stock `com.google.android.packageinstaller` screen. The caller must declare `REQUEST_INSTALL_PACKAGES`, and `system.settings` answers `MANAGE_UNKNOWN_APP_SOURCES`. Limits: the staging cap is 512 MiB per session, staged and multi-package sessions answer `UNSUPPORTED_ANDROID_API`, and v1-only JAR signatures are refused. Installer session state is in memory only. Preapproval checks the package name at commit and does not check label or locale.

* **Other known limits (v0.12.0).** Guest FPCR trap bits `#0x700`
  can map to host MXCSR unmasked bits and crash SwiftShader with `FPE_FLTINV`;
  an app that sets them (for example a camera light-meter preview) can fail.
  The network module's DNS block list is by name only. WebView WebRTC UDP is
  disabled rather than routed through the Session network.
  Compose text semantics have no `android.text.Layout`, so they get no
  paragraph or link boxes in the live view.

<!-- modules:generated -->

<!-- /topic:limits -->

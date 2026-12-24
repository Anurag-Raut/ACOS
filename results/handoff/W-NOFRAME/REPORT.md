# W-NOFRAME: `NO_FRESH_FRAME` in a running Session, layer lifetime, fast launch

## Summary

| Item | Result |
|---|---|
| A. `NO_FRESH_FRAME: C1 has stored no buffer yet` in a wait or an assert | Fixed. The app was dead, no frame was lost. |
| Cause of A | A Session teardown killed the Host-shared network relay, and every networked app dies with the relay |
| Regression? | No. Installed v0.10.0 shows it in 2 of 12 runs. f996ca296 was not run; its relay code is the same. |
| B. `retire_superseded_surface_siblings` (W-NEXTPLAYER) | Replaced by a rule on handle and parent. No layer that the guest still holds is dropped. |
| B. Detached `SurfaceView` layer that stays | Fixed: not drawn when detached, destroyed when its handle is released |
| C. Fast launch or reset answers `settled: false` after 0 ms | Fixed: 60 of 60 launches and 60 of 60 resets settle |

## A. The app was dead

The first networked Session starts the relay supervisor (`acos-netd serve`).
Four paths then ended that supervisor while other Sessions used it:

1. **Teardown by ownership (the main cause).** `acos-cli` ends a Session with a
   SIGKILL to each process that carries the session token or descends from its
   launcher. The supervisor matched both. The WebView broker matched too.
2. **Teardown by cgroup.** The supervisor lived in the memory scope of its
   first Session.
3. **A client of another build.** It stopped the supervisor of the other build,
   also with live Sessions.
4. **A replaced binary.** After a rebuild or an upgrade, the running supervisor
   could not start its port forwarder (this one gives `GUEST_EXITED`).

The kernel then killed the apps, C1 dropped their windows, and the next
question to C1 found no buffer.

Fixes:

- Host-shared daemons start with `ACOS_HOST_DAEMON=1`. A teardown skips such a
  process and all processes below it.
- The supervisor has its own systemd scope, as the WebView broker has.
- Each build has its own state folder. A client stops another build only when
  no Session uses it (`ShutdownIdle`), else it answers `SupervisorBusy`.
- The supervisor starts its helpers through `/proc/<pid>/exe`.
- When the app process is gone, a wait answers `GUEST_EXITED` with the signal,
  not `NO_FRESH_FRAME`. The `NO_FRESH_FRAME` guard is unchanged: no old picture
  is bound. No retry was added, because no moment without a layer was found in
  a live app.
- `acos-netd run` returned 136 (SIGFPE) for "killed with the relay". It is now
  137 (SIGKILL).

## B. Layer lifetime against AOSP 14

SurfaceFlinger never uses names or siblings. It destroys a layer when its handle
is released **and** it has no parent (`RequestedLayerState::canBeDestroyed`,
`LayerLifecycleManager::onHandlesDestroyed`). It does not draw a layer that lost
its parent (`canBeRoot`, `LayerHierarchy`).

| Question | Answer for the old name rule | New rule |
|---|---|---|
| Can it drop a layer that the client still holds? | Yes: each older sibling with a matching name, held or not | No: only a released handle |
| Two `SurfaceView`s | Safe, each has its own parent container | Safe |
| One parent with several held surfaces of these names | The older one is lost | Both stay |
| A moment without a picture | No, it acted after the new store | No: the old layer stays until the new one has drawn |
| Detached `SurfaceView` layer | Stayed and was drawn | Not drawn, then destroyed |

One rule is still ACOS's own: a released window UI layer goes when a newer one
of the same window has drawn. This rule is older than W-NEXTPLAYER, but it
skipped a layer with children. That is why the portrait layer stayed after the
rotation. The children (window bounds, `SurfaceView`) now move to the new layer.

A handle that one app process passed to another is marked as shared. The release
by one process then does not end the layer.

The display-size fix of W-NEXTPLAYER and its two scenarios are kept.

## C. Fast launch and reset

The first draw was often still on its way to C1 (`window-frame-behind`). A fast
launch or reset now waits for that store. It wakes on the store, with no fixed
sleep, for at most 750 ms or `settle_timeout_ms`. A miss answers
`settled: false` with `frame_block` in `settle` and in `first_frame`. Other fast
tree requests do not wait.

60 launches and 60 resets each, `counter.apk`, builds alternated, exclusive Host lock:

| | Settled, before | Settled, now | Median before -> now | p95 before -> now |
|---|---|---|---|---|
| Fast launch | 24 / 60 | 60 / 60 | 160.9 -> 174.8 ms | 179.7 -> 180.6 ms |
| Fast reset | 23 / 60 | 60 / 60 | 183.4 -> 199.5 ms | 200.0 -> 201.5 ms |

The added time is one frame.

## Live results

All runs use the release build of the final code, except the 60 + 60 fast runs,
which used the build just before the teardown fix.

| Run | Result |
|---|---|
| `net-speed`, 60 runs, 3 at a time | 60 pass, 0 `NO_FRESH_FRAME` |
| `metro-reload`, 20 runs | 20 pass |
| `negative/metro-reload-wrong-text`, 20 runs | 20 fail with `ELEMENT_NOT_FOUND`, as expected |
| 48 scenarios named settle, wait, capture, reload, window, dialog, pip or task-start | 27 pass, 21 negative twins fail as pinned, 0 false pass |
| `rotated-frame-viewport` and its twin | pass; `ASSERTION_FAILED` as expected |
| Next Player, 30 s video in landscape, then back to its list | video, sound (1,440,768 frames, 0 read errors) and list correct; composite goes from layers 8 + 11 to 15 + 21 with no old portrait layer |
| SIGKILL of the app during a wait | `GUEST_EXITED`, signal 9 |

An earlier 60 of 60 did not prove the fix: its supervisor had been started
outside a Session. Later runs, where a Session started it, failed in 6 of 15.
That showed the teardown path (cause 1). The final 60 runs started with no
supervisor.

## Tests

| Suite | Result |
|---|---|
| `acos-services`, lib and tests | 1757 pass |
| `acos-binder-peer` | 97 pass |
| `acos-netd`, `acos-netd-ctl` | 44 pass |
| `acos-webview`, lib | 128 pass |
| `acos-art`, lib | 368 pass, 1 fail (not from this branch, see below) |
| `acos-cli`, `acos` binary | 467 pass, 1 not proven (see below) |
| `acos-mcp` docs, guide, documentation_args; `modules_doc` | 19 + 2 pass |

New tests cover: the relay marker and scope, a busy supervisor of another build,
a replaced binary, the teardown exclusion, held, released, detached and shared
layers, and the fast wait. The two supervisor tests failed with the old client
code. The other new tests were not run against the old code.

## Not run, open points and risks

- **Integration has a failing test.**
  `launch_main_routes_results_only_to_a_captured_requester` fails: commit
  5d400a97e raised `MAX_CAPTURES` to 256 in `intents.rs`, but `LaunchMain.java`
  still has 32. This branch does not change it.
- `a_launcher_that_dies_before_argv_fails_fast_with_its_stderr` needs a short
  `TMPDIR` (socket path limit) and did not run to its end here.
- Not run: the full workspace tests, the full scenario matrix, the isolated
  metrics, two `SurfaceView`s in a live app, PiP with a `SurfaceView`, and the
  teardown exclusion for the WebView broker in a live run.
- Without `systemd --user` the supervisor stays in the cgroup of its first
  Session, and a warning says so.
- The state folder of the relay changed to one folder per build. A tool that
  reads the old socket path must use the newest `*/netd.sock`
  (`tools/bench/acos_bench.py` does).
- A supervisor with no Session stays until a client of another build starts and
  finds it unused for 60 s.

Cost when unused: no new process, thread or guest class. A Session without
network does not start the relay. The layer rules run only on a release or a
reparent. The fast wait costs nothing when the frame is already stored.

# Release review follow-up (`v0110/review-frames`)

| # | Finding | Result |
|---|---|---|
| 1 | A no-op tap "changed" the screen after a window vanished | Fixed. A live run shows the false pass before and the failure after |
| 2 | PiP gestures always said `settled: true` | Fixed. They wait for the result, or answer `settled: false` with the reason |
| 3 | The clock of the status strip counted as a change | Fixed. The delivered picture and its hashes stay exact |
| 4 | `--stable-for` answered with the tree from before the wait | Fixed. The reply describes the end of the wait |

## 1. When a capture is still the screen

`SurfaceState::composite_revision` counts each change that can alter the
picture: a stored buffer, a layer that goes, hides, moves or gets another
parent, crop, alpha or z, the display geometry, and the strip. A transaction
that repeats the same state does not raise it, so it costs no new capture.
`latest_generation` keeps its meaning, "a buffer was stored".

Users of the old counter that now use the revision:

- the action baseline, also for PiP, and every stored capture;
- the live view: it now shows a window that vanished or became secure without a
  new buffer. The viewer page compares rotation with the store counter in the
  new header `X-Frame-Generation`. The recorder counts dropped frames with the
  store counter.

Users that stay on the store counter, because they ask "did an app draw?": the
settle rules, the probe binding, rotation, `replay_intent` and the panel.

Changes in the opposite direction and in what a reply claims:

- `fast` no longer compares with an old capture. No standing capture means no
  hash.
- `pixels_changed` is `null` when there is no picture to compare, for example
  when Back closed the last window. It was `false`. `expect_change` still does
  not pass; the code is now `UNSUPPORTED_ASSERTION`.

## 2. PiP gestures

- An action waits for a draw of the app after the gesture, or for the end of
  the pinned task. Expand waits for a draw.
- Close waits until the windows of the pinned task are gone, then binds the
  screen below.
- A menu or move gesture binds a tree walked after the gesture to its frame.
- Strict also needs a settled app and the 24 ms confirmation. The picture is
  read under the locks of the bind check.
- On a timeout the reply has `settled: false`, `bound: "timeout"` and `reason`.
- `fast` waits at most 750 ms for the draw, as before.

An action that never makes the app draw is now a strict `TIMEOUT`
(`no-draw-after-action`), as for a normal tap.

`PIPWINDOW` has no acknowledgement in the guest. After a drag, only a tree whose
walk began 24 ms after the command counts.

## 3. Status strip

`FrameCapture.change_hash` leaves out the strip, but keeps the app's own choice
of a visible strip and light icons. A posted notification that only changes the
strip is therefore not a change. With the strip on, a capture reply has the
extra field `app_pixels`, and the CLI compares it in place of `md5`.

## 4. `--stable-for`

After the wait the launch reads the screen again with its own settle rule, for
a fresh, a reused and a replaced guest. The reply shape is the same. An app
that never settles now also spends the settle budget at the end of the wait.

## Live results

| Check | Result |
|---|---|
| All overlay, layer, dialog, pip, popup, rotate, settle, stable, strict, sysui, wait and window scenarios (116) | 71 pass, 45 pinned negatives, 0 false pass |
| `window-vanish` | pass |
| `negative-window-vanish-noop` | `ASSERTION_FAILED`; the old build passed the no-op tap |
| `pip-late-action` | pass; the old build answered with `fired=0` |
| `negative-pip-action-no-reaction` | `TIMEOUT`; the old build did not time out |
| `looper-wake --stable-for 6` | reply shows `bg-update`; the old build showed `idle` |
| `record-counter`, `record-impossible-frames`, `record-double-start` | as pinned |
| `net-speed` | 20 of 20 |

A framework `Toast` opens no window in ACOS today (NMS only records it), so the
scenarios use an app window that behaves like one.

## Latency and idle CPU

Old (`c7c5e1c9c`) and new build in turns on the same machine, 60 repeats,
exclusive lock, strict settle. Two rounds.

| Metric (ms) | Old median / p95 | New median / p95 |
|---|---|---|
| Counter tap, round 1 | 452.2 / 462.3 | 452.2 / 462.9 |
| Counter tap, round 2 | 452.2 / 462.5 | 452.1 / 462.3 |
| Counter tap with `expect_change`, round 1 | 462.0 / 463.2 | 461.6 / 472.4 |
| Counter tap with `expect_change`, round 2 | 461.6 / 463.2 | 461.3 / 462.7 |
| Form tap, round 1 | 465.0 / 466.2 | 465.2 / 466.8 |
| Form tap, round 2 | 465.2 / 474.1 | 464.9 / 467.2 |
| Typing, round 1 | 104.0 / 105.6 | 104.0 / 112.0 |
| Typing, round 2 | 104.0 / 109.4 | 103.9 / 111.6 |
| Idle CPU, two Sessions, % of one core | 1.30, 1.15 | 1.25, 1.13 |

The medians do not move. The p95 of typing was higher in both rounds (6.4 ms and
2.2 ms), about one 10 ms poll of the settle loop. No cause was found.

## Tests

| Suite | Result |
|---|---|
| `acos-services` and `acos-binder-peer` | 1858 pass |
| `acos-art`, lib | 374 pass, 1 skipped by hand (see below) |
| `acos-cli`, `acos` binary | 466 pass, 3 need a shorter socket path |
| `acos-mcp` docs, guide, documentation_args; `modules_doc` | 19 + 2 pass |

New: `composite_revision.rs` (4), six cases in `window_bind_tests.rs`, one
`--stable-for` case in `serve_tests.rs`. The unit tests were not run against
the old code; the live rows above were.

One assertion changed: `a_cached_baseline_is_captured_again_when_c1_moved_on`
compared the cached key with the store counter and now compares it with the
revision.

## Not run, open points and risks

- `sandbox_commands_relax_the_launcher_data_limit` lowers the memory limit of
  the whole test process and aborted the `acos-art` run here, also with the new
  tests left out. Alone it passes. The base commit was not tested for this.
- Two of the three `zygote_host` tests pass with a shorter `TMPDIR`.
  `a_launcher_that_dies_before_argv_fails_fast_with_its_stderr` is not proven.
- The rotation button of the live viewer page was not tried in a browser.
- Not run: PiP with a video `SurfaceView`, PiP over Home with a late reaction,
  a live run with the status strip over a clock minute, the full matrix.
- A PiP action that only changes the player state and draws nothing now times
  out in strict mode. Use `settle: fast` for such an action.

Cost when unused: one integer compare per action and per live view tick, and a
small struct compare per layer transaction. With the strip on, a capture hashes
the pixels twice.

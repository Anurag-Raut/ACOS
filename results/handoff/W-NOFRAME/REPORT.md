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

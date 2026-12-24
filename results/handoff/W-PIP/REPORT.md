# W-PIP report: picture-in-picture

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/pip`, base `8c449f3a0` (local `v0110/integration`) |
| Head before this report commit | `d96afa472` (7 local commits, not pushed) |
| PiP lifecycle | `enterPictureInPictureMode`, params, callbacks, pinned task and layer, pause state |
| Agent controls | `enter_pip`, `expand_pip`, `close_pip`, `pip_action`; `observe --pip` / status snapshot |
| Host UI | Pinned layer above fullscreen tasks, menu tap, drag/snap, expand, close |
| Home entry | Auto-enter when `autoEnterEnabled=true`; legacy `onUserLeaveHint` entry |
| Negative twins | Unsupported activity and bad aspect ratio both fail live with `ASSERTION_FAILED` |
| Real app check | Jellyfin `MainActivity` pinned, menu opened, expanded; live pass (9 steps) |
| Live scenarios | `pip-lifecycle` pass (44), `pip-home-auto` pass (26), Jellyfin pass (9), two negatives fail as expected |
| Unit/contract tests | `acos-wm` 122, `acos-services` PiP/multiwindow 45, `acos-mcp` docs 19, `modules_doc` 2 |
| Layout checks | `tools/verify/check-layout.sh`, `check-private`, `git diff --check` clean |
| Cost when unused | No new process, thread, or guest class load; module off keeps PiP state inactive and layers unchanged |

## Commits

1. `ddf095642` feat: add PiP lifecycle and parameter validation
2. `3bef6439c` feat: pin PiP task bounds and layer
3. `dc999aa63` feat: add PiP agent controls and observe snapshot
4. `542375f2a` feat: add PiP menu, drag and host pointer handling
5. `d71842a17` feat: auto-enter PiP on Home and deliver onUserLeaveHint
6. `d96afa472` test: add PiP fixture scenarios and negative twins
7. Slice 7 commit adds `scenarios/private/pip-compat-jellyfin.yaml` and this report

## What works

1. **Lifecycle and params.** `setPictureInPictureParams` accepts the stock API-34
   aspect-ratio range `0.418410..2.390000` and throws
   `IllegalArgumentException` outside it. Actions, close action, source rect
   hint, auto-enter, seamless resize, and `isInPictureInPictureMode` follow the
   framework. Entry pauses the activity, keeps it visible, sends the mode-2
   configuration, and delivers `onPictureInPictureModeChanged` and
   `onMultiWindowModeChanged`. An activity without `supportsPictureInPicture`
   throws `IllegalStateException`; agent `enter_pip` reports
   `SERVICE_ANDROID_EXCEPTION`.
2. **Pinned layer and bounds.** A pinned task uses the stock API-34 size and
   default corner bounds `[440, 1959, 1038, 2295]` on the 1080x2400 display.
   Its C1 layer stays above a later fullscreen window such as Home. Pinned
   tasks do not adopt unrelated fullscreen windows. A lone pinned task keeps
   focus so host gestures and input settle work; when a fullscreen window exists,
   that window takes focus instead.
3. **Agent controls and observe.** `multiwindow` exposes `enter_pip`,
   `expand_pip`, `close_pip`, `pip_action`, and the `pip` status snapshot.
   `observe` reports the pinned task, activity, process, bounds, params, and
   menu. Refusals use structured service error codes.
4. **Menu and drag.** Tapping the pinned window opens the host-drawn menu strip
   with close, enabled/disabled remote actions, and expand. Disabled actions are
   consumed. Drag moves the window and snaps to the edge. Expand restores the
   fullscreen task with callbacks; close fires the custom close action before
   finishing.
5. **Home auto-enter.** With `autoEnterEnabled=true`, Home enters PiP before
   showing the launcher and preserves the pinned layer above it. With
   `onUserLeaveHint` arming, Home calls `onUserLeaveHint` and enters PiP through
   the legacy path. Without PiP arming, Home pauses and stops the activity
   without entering PiP.
6. **Fixture and scenarios.** `fixtures/apps/pip-probe` has `PipActivity` and the
   negative `PlainActivity`. Scenarios: `scenarios/pip-lifecycle.yaml`,
   `scenarios/pip-home-auto.yaml`,
   `scenarios/negative/negative-pip-non-pip-wrong.yaml`,
   `scenarios/negative/negative-pip-bad-ratio-wrong.yaml`. The private real-app
   scenario is `scenarios/private/pip-compat-jellyfin.yaml`.

## Live results

All live runs used the release `acos` binary on the ART engine with the
`multiwindow:real` module. Raw artifacts stay outside git.

| Scenario | Result | Steps |
|---|---|---|
| `scenarios/pip-lifecycle.yaml` | `pass` | 44 |
| `scenarios/pip-home-auto.yaml` | `pass` | 26 |
| `scenarios/negative/negative-pip-non-pip-wrong.yaml` | `fail`, `ASSERTION_FAILED` (expected) | 9 |
| `scenarios/negative/negative-pip-bad-ratio-wrong.yaml` | `fail`, `ASSERTION_FAILED` (expected) | 7 |
| `scenarios/private/pip-compat-jellyfin.yaml` | `pass` | 9 |

## Tests

| Command | Result |
|---|---|
| `cargo test -p acos-wm` | 122 passed, 0 failed |
| `cargo test -p acos-services --test pip_lifecycle --test multiwindow_module` | 19 + 26 passed, 0 failed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed, 0 failed |
| `cargo test -p acos-services --test modules_doc` | 2 passed, 0 failed |
| `tools/verify/check-layout.sh` (base `8c449f3a0`) | clean |
| `git diff --check` | clean |

## Not run

- `cargo test -p acos-services --lib` did not run: the existing
  `instrumentation.rs` constant overflows `i64` and blocks compilation. This
  branch does not modify that file.
- Full `tools/verify/workability.sh` and the full scenario regression suite did
  not run. Only the PiP scenarios, negative twins, and the Jellyfin compat
  scenario ran live.
- VLC `VideoPlayerActivity` did not complete as a real-app check: scenario
  launch starts the manifest launcher (`StartActivity`), which waits on
  first-run UI and a media URI route. Jellyfin `MainActivity` declares
  `supportsPictureInPicture` and completed the check directly.
- Full workspace `cargo check` and release benchmark runs did not run. The
  release binaries needed by the live runs built successfully.

## Risks and limits

- Live runs cover one display size (`1080x2400`, 420 dpi). Other sizes and
  rotations rely on the stock bounds constants and unit tests.
- Jellyfin covers host `enter_pip`, menu open, and expand. It does not exercise
  remote actions or app-initiated PiP in a real app; the fixture covers those.
- Menu action dispatch and close use the fixture PendingIntent path; no real app
  with custom PiP actions was tested.
- The pre-existing `acos-services` library test compile error remains outside
  this branch.

## Expected metric impact

- With `multiwindow` off or no PiP entry, the new paths allocate no PiP state,
  spawn no process or thread, and add no guest class load. Boot time, memory,
  and frames should match the base within noise.
- When PiP is active, the pinned task reuses the existing C1 layer stack and the
  existing window session; the only added surface is the host menu overlay while
  the menu is open.
- No published metric numbers were measured in this task.

# W-A11Y-GESTURE — v0.11.0 `dispatchGesture` regression

## Summary

| Item | Result |
|---|---|
| Symptom | `a11y-probe` step 12 failed: all three `dispatchGesture` strokes returned `completed=true`, but the app saw no press, scroll, or drag. |
| Breaking commit | `b7c0cb4c2` (`fix: complete instrumented-test parcel and token handling`) changed `PointerCoords` axis bits to `reverse_bits()` to match AOSP `BitSet64`. The guest now reads pointer axes with `MotionEvent.transform` (`getX = axis_x + tx`), so `channel_events` applied the point twice. |
| Root cause | `channel_events` sent absolute pointer axes `(x, y)` and the same absolute transform `(x, y)`. The tap landed at `(1080, 2522)` off-screen. `dispatch_gesture` also routed every stroke to the focused window instead of the window under the touch point, and reported `completed=true` before the paced events were published. |
| Fix | Send relative pointer axes (`(0, 0)` for pointer 0), window-local `transform`, and display `raw_transform`. Route the stroke to the touchable window under its first point. Cancel empty gestures, untargeted gestures, and dead channels with `onPerformGestureResult(sequence, false)` and no events. Complete `true` only after every paced event reaches a live target channel. |
| Live proof | 40/40 positive scenarios passed, 802/802 steps. `a11y-probe` passed 16/16 steps, including step 12 and all app effects. 19/19 negative twins ended with their expected failure code. |
| Focused unit and doc tests | 89/89 focused integration tests passed across 12 test binaries. 19/19 `acos-mcp` doc/guide/schema tests passed. 2/2 `acos-services` module doc tests passed. |
| Remaining item | The pre-existing ~5 s tap result delay from the same-process accessibility interrogation stall (`interrogatingPid=0`) remains. It is documented in `results/handoff/MODA11Y4/README.md` and is not caused by `b7c0cb4c2`. |
| Branch | `v0110/a11y-gesture` from `v0110/integration` (`f996ca296`), one scoped commit, not pushed. |

## Reproduction and bisect

- The original live failure is recorded under `~/acos-evidence/v0110/LIVE-1/plain/a11y-probe/`.
- The failure reproduced twice locally before the fix. In the trace, each tap step reached `onPerformGestureResult` with `completed=true`, but the gesture DOWN ack reported `handled=false`: the doubled touch point was outside the display.
- `b7c0cb4c2` corrected the `PointerCoords` axis-bit layout. Before that commit the guest decoded no pointer axes, which hid the double application. After it, `MotionEvent.getX/getY` computed `calculateTransformedAxisValue(axis, transform)` from both absolute values.
- The same commit is the first bad commit in the local `v0110/integration` history. The regression matches the start of the failed step 12 run.

## Fix details

### One coordinate application (`crates/acos-services/src/a11y_native.rs`)

`channel_events(events, down_time_ns, display_id, origin)` now does the following:

- Sets pointer 0 axes to `(0, 0)` and later pointers to their offset from pointer 0.
- Sets `transform` to the window-local point `(x - origin.0, y - origin.1)`.
- Sets `raw_transform` to the display point `(x, y)`.

Other input paths already used this contract and were checked: `inject_tap`, `inject_swipe`, `inject_long_press`, `inject_motion_frame`, and `instrumentation.rs`.

### Target routing (`crates/acos-services/src/misc.rs`, `a11y_bind.rs`)

- `A11yState::gesture_target(x, y)` replaces `gesture_token()`.
- When the session has a layer stack, it calls `InputHost::touch_target(x, y)` and returns the window token plus its display origin.
- A point with no touchable live window under it returns `no touchable window at (x, y)` instead of falling back to another window.
- A bare host with no layer stack keeps the focused-window fallback.

### Honest completion (`crates/acos-services/src/a11y_bind.rs`)

- `dispatch_gesture` builds and validates the event stream before accepting the request.
- An empty gesture answers `onPerformGestureResult(sequence, false)` and is never left in flight.
- A gesture with no target or a dead target channel answers `false` and publishes no events.
- A valid gesture is paced over its declared timeline. `advance_paced` finishes it with `true` only after every event is published into the live target channel. A publish failure still finishes with `false`.

### Regression tests (`crates/acos-services/tests/a11ynative.rs`)

- `a_gesture_in_a_window_keeps_its_point_once_and_controls_are_relative` checks the window-local transform, display raw transform, and relative pointer axes.
- `a_gesture_under_a_window_reaches_it_and_completes` sends a gesture through the real connection node to a real WMS window and checks both motion events and `(sequence, true)`.
- `a_gesture_with_no_window_under_its_point_is_cancelled` puts focus on a window outside the gesture point and checks `(sequence, false)`, zero motion events, `accepted=false`, and the `no touchable window` reason.
- `an_empty_gesture_is_cancelled_not_left_in_flight` checks `(sequence, false)`, zero motion events, and no pending deadline.
- The captured-parcel test now asserts the exact relative-axis and transform bytes.

### Documentation

- `docs/IMAGE_ABI_NOTEBOOK.md`: row 18 records the single coordinate application contract and the `b7c0cb4c2` axis-bit change.
- `docs/AGENT_GUIDE.md`: documents touchable-window routing and cancelled gesture results.
- `docs/A11Y_OVERLAY_PLAN.md`: updates the `dispatchGesture` capability row.

## Live verification

Live runs used `--required-fidelity art-reference` through the `v0110-a11y` slice and the shared `art-reference` sysroot. Raw output remains untracked under `.cache/runs/`.

### `a11y-probe`

| Check | Result |
|---|---|
| Steps | 16/16 pass; step 12 `assert_log` pass |
| Stroke results | tap, swipe, drag each `gesture_result ... completed=true` |
| App effects | `gesture_target_pressed count=1`, `list_scrolled y=...` (including `y=11` and final `y=617`), `drag_end dx=-300 dy=0 steps=24` |
| Stroke latencies | tap ~5.03 s (pre-existing stall), swipe ~0.24 s, drag ~0.40 s |

### Positive scenarios (40/40 pass, 802/802 steps)

| Scenario | Steps |
|---|---|
| `a11y-names` | 9/9 |
| `a11y-overlay-bad-token` | 6/6 |
| `a11y-overlay-basic` | 19/19 |
| `a11y-overlay-callback-too-large` | 8/8 |
| `a11y-overlay-drag` | 19/19 |
| `a11y-overlay-events` | 12/12 |
| `a11y-overlay-filtered` | 7/7 |
| `a11y-overlay-foreign-read` | 9/9 |
| `a11y-overlay-large-tree` | 7/7 |
| `a11y-overlay-screenshot` | 10/10 |
| `a11y-overlay-second-service` | 4/4 |
| `a11y-overlay-service-death` | 16/16 |
| `a11y-overlay-too-large` | 5/5 |
| `a11y-overlay-unbind` | 23/23 |
| `a11y-probe` | 16/16 |
| `a11y-screenshot-wrap` | 3/3 |
| `layer0-overlay-stack` | 18/18 |
| `multiwindow-freeform` | 48/48 |
| `multiwindow-split` | 38/38 |
| `multiwindow-two-activity` | 64/64 |
| `pip-home-auto` | 26/26 |
| `pip-lifecycle` | 44/44 |
| `pip-task-switch` | 16/16 |
| `sysui1-shade` | 14/14 |
| `sysui1-permission-allow` | 17/17 |
| `sysui1-permission-deny` | 13/13 |
| `sysui1-permission-pregranted` | 9/9 |
| `sysui2-shade-gestures` | 30/30 |
| `sysui3-shade-rows` | 51/51 |
| `sysui4-shade-custom` | 11/11 |
| `sysui5-heads-up` | 31/31 |
| `sysui6-heads-up-timeout` | 29/29 |
| `sysui7-heads-up-replace` | 20/20 |
| `sysui8-heads-up-ranking` | 44/44 |
| `sysui9-heads-up-swallow` | 20/20 |
| `sysui10-status-bar` | 58/58 |
| `sysui11-status-bar-off` | 16/16 |
| `touchdisp-dispatch-probe` | 4/4 |
| `touchdisp-gesture` | 3/3 |
| `touchdisp-posted-side-effect` | 5/5 |

### Negative twins (19/19 match expected outcome)

| Negative scenario | Outcome | Expected code |
|---|---|---|
| `a11y-names-wrong` | fail | `ELEMENT_NOT_FOUND` |
| `a11y-overlay-event-filtered` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-module-off` | error | `INVALID_ARGUMENT` |
| `a11y-overlay-no-capability` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-no-token` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-oversized-reply` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-second-service` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-secure-shot` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-touch-consumed` | fail | `ASSERTION_FAILED` |
| `a11y-overlay-wrong-text` | fail | `ASSERTION_FAILED` |
| `multiwindow-freeform-stale-hit` | unsupported | `UNSUPPORTED_BACKEND` |
| `multiwindow-freeform-wrong` | fail | `ASSERTION_FAILED` |
| `multiwindow-split-stale-hit` | unsupported | `UNSUPPORTED_BACKEND` |
| `multiwindow-split-wrong` | fail | `ASSERTION_FAILED` |
| `multiwindow-two-activity-wrong` | fail | `ASSERTION_FAILED` |
| `negative-pip-bad-ratio-wrong` | fail | `ASSERTION_FAILED` |
| `negative-pip-non-pip-wrong` | fail | `ASSERTION_FAILED` |
| `sysui-heads-up-wrong` | fail | `ASSERTION_FAILED` |
| `sysui-status-bar-wrong` | fail | `ASSERTION_FAILED` |

## Focused test summary

| Command area | Result |
|---|---|
| `a11ynative` | 16 passed |
| `a11yov_bind` | 8 passed |
| `input_channel` | 21 passed |
| `input_dispatch` | 10 passed |
| `moda11y2_bind` | 4 passed |
| `moda11y3_windows` | 7 passed |
| `moda11y4_back` | 4 passed |
| `moda11y5_overlay` | 1 passed |
| `moda11y6_gate` | 6 passed |
| `moda11y6_windows_changed` | 3 passed |
| `window_session_api34` | 7 passed |
| `window_session_framework_order` | 2 passed |
| `acos-mcp`: `docs`, `guide`, `documentation_args` | 1 + 14 + 4 passed |
| `acos-services`: `modules_doc` | 2 passed |

## Files changed

- `crates/acos-services/src/a11y_native.rs`
- `crates/acos-services/src/misc.rs`
- `crates/acos-services/src/a11y_bind.rs`
- `crates/acos-services/tests/a11ynative.rs`
- `docs/IMAGE_ABI_NOTEBOOK.md`
- `docs/AGENT_GUIDE.md`
- `docs/A11Y_OVERLAY_PLAN.md`
- `results/handoff/W-A11Y-GESTURE/REPORT.md`

## Remaining items

- Keep the known ~5 s `dispatchGesture` result delay on the same-process probe. It comes from the documented accessibility interrogation stall (`results/handoff/MODA11Y4/README.md`), not from this regression.
- Do not push this branch without explicit request.

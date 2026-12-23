# W-SHADE report: notification shade

Branch `v0110/notification-shade`, based on the merged `v0110/integration` at
`4683a25fa`. Part 1 commits: `77938aba7` (rows), `f8aca08b3` (gestures and
focus), `0949061a9` (heads-up), `bdb6c6642` (shade docs). Part 2 commits:
`2f90e7134` (heads-up rules and status bar strip), `2a728c13e` (scenarios),
`9d2830afe` (docs), plus the report commit. Not pushed.

## Summary

| Item | Result |
|---|---|
| (1) Status bar strip | **Done** — opt-in and off by default; launch config `status_bar: true` or control op `status_bar` turns it on; C1 draws clock, notification, battery and Wi-Fi glyphs from scripted session state |
| (2) Shade gestures and focus | **Done** — top-edge swipe, `expandNotificationsPanel`, `open_shade`, Back, swipe up and outside close paths; app stays resumed and focus returns |
| (3) Stock notification rows, actions, reply, dismiss, clear | **Done** — stock `recoverBuilder()` content views; `sysui3-shade-rows` and `sysui4-shade-custom` pass |
| (4) Heads-up for `IMPORTANCE_HIGH` | **Done** — stock 5700 ms timeout, accessibility timeout extension, 2000 ms minimum, ranking, replacement, sticky FSI, touch acceptance delay, app taps pass through |
| (5) `acos observe` shade tree | **Done** — stable ids `shade_row_N`, `shade_action_<row>_<i>`, `shade_reply_input_N`, `shade_reply_send_N`, `shade_clear_all`, `shade_title`, `shade_rows`, `shade_empty`, `shade_heads_up` |
| Positive live scenarios | 11 passed: `sysui1-shade` through `sysui11-status-bar-off` |
| Negative twin scenarios | 2 failed as expected with `ASSERTION_FAILED`: `sysui-heads-up-wrong`, `sysui-status-bar-wrong` |
| Unit and integration tests | Status strip lib 4, notifications lib 15, eight module/launcher test binaries; all passed |
| Doc and contract tests | `docs` 1, `documentation_args` 4, `guide` 14, `modules_doc` 2; all passed |
| Layout and whitespace | `tools/verify/check-layout.sh`, `check-private.py` and `git diff --check` clean |
| Transient failure | One `sysui4-shade-custom` run timed out after a systemui guest abort; the immediate rerun passed in 2257 ms. Cause not reproduced. |

## Live results

All positive runs use `fidelity=art-reference` and the rebuilt `acos` and
fixture APKs.

| Scenario | Status | Wall ms |
|---|---|---:|
| `sysui1-shade` | pass | 3155 |
| `sysui2-shade-gestures` | pass | 9793 |
| `sysui3-shade-rows` | pass | 10509 |
| `sysui4-shade-custom` | pass (rerun) | 2257 |
| `sysui5-heads-up` | pass | 11583 |
| `sysui6-heads-up-timeout` | pass | 17316 |
| `sysui7-heads-up-replace` | pass | 4884 |
| `sysui8-heads-up-ranking` | pass | 17278 |
| `sysui9-heads-up-swallow` | pass | 10908 |
| `sysui10-status-bar` | pass | 4526 |
| `sysui11-status-bar-off` | pass | 491 |
| `negative/sysui-heads-up-wrong` | fail (expected) | 216 |
| `negative/sysui-status-bar-wrong` | fail (expected) | 262 |

The negative twins prove the checks are not vacuous:

- `negative/sysui-heads-up-wrong` posts the default-importance notification and
  asserts a non-empty `heads_up` list. ACOS fails with `ASSERTION_FAILED` at
  `/value/heads_up` (array length: expected 1, got 0).
- `negative/sysui-status-bar-wrong` launches with the strip off and asserts at
  least two colours in the status bar band. ACOS fails with `ASSERTION_FAILED`
  because the band has only 1 distinct colour.

## What works

### Shade rows and observe tree (items 5 and 3)

`system.notifications` passes each full `android.app.Notification` payload to
the lazy `com.android.systemui/.ShadeActivity` as `acos.shade.notification.<i>`.
The guest rebuilds each row with `Notification.Builder.recoverBuilder(this, n)`
and applies `createBigContentView()` or `createContentView()` and
`RemoteViews.apply()`. Action buttons use stock handlers. A systemui-context
wrapper gives each button a stable id.

Rows cover standard, BigText, BigPicture, Inbox, Messaging, progress, custom
RemoteViews, group child and summary, ongoing, action buttons, and inline reply
(`RemoteInput`). Result ops are `tap`, `action`, `dismiss`, `clear_all` and
`reply`. Content taps cancel dismissible notifications and keep ongoing or
foreground-service notifications. Actions never cancel. Inline reply fires the
action sender with AOSP `RemoteInput` results in `ClipData`
(`text/vnd.android.intent`, label `android.remoteinput.results`). Dismiss and
clear all refuse ongoing and foreground-service notifications.

`sysui1-shade` taps row 0: the content `PendingIntent` opens `TargetActivity`
with `from=content`, and the posted list becomes empty. `sysui3-shade-rows`
covers ten row kinds and the inline reply path. `sysui4-shade-custom` taps the
custom row button: `CustomActivity` opens from `custom-107` and the custom
record stays posted.

### Gestures and focus (item 2)

Three open paths start the shade: a swipe down from the top gesture edge,
`IStatusBarService.expandNotificationsPanel`, and the `open_shade` control op.
The launcher recognizes a top-edge pull down (`is_shade_pull_down`: start inside
the mandatory gesture or status bar edge, vertical distance at least 120 px,
vertical greater than horizontal). It submits the `open_shade` control op. If
the module is detached, it falls back to the live input swipe. The status bar
module installs an `expand_hook` at attach and clears it at detach.

Closing works by swipe up, Back, or a tap outside the panel. The shade logs
`closed reason=swipe_up|back|outside`. `AtmsState` treats the shade as a
top-of-task overlay: the app does not pause or stop, stays resumable, keeps its
window, and receives `WindowFocusChanged(false)` then `true`.

Live `sysui2-shade-gestures`: pass. Evidence: a swipe below the top edge does
not open the shade. The top-edge swipe, the `expand` button and `open_shade`
open it. All three close paths log and return the app to
`resume=1 pause=0 stop=0 focus=true`.

### Heads-up rules (item 4)

A post with channel importance at least `IMPORTANCE_HIGH` (4) opens the heads-up
overlay. The shade system app inflates `heads_up.xml`, keeps the stable row and
action ids, and writes to the same result sink. The rules below hold:

- The row hides after the stock 5700 ms timeout: 700 ms touch acceptance delay
  plus 5000 ms decay. An accessibility recommended UI timeout can lengthen the
  timer. For example, 8000 ms gives delay 8700 ms. The minimum is 2000 ms.
- The notification stays posted in the shade after the row hides.
- The row never takes focus, never pauses the app, and never stops the app.
- The row swallows row taps during the 700 ms touch acceptance delay. Touches
  outside its row pass to the app below.
- A swipe up hides the row. A new heads-up replaces the old row and restarts the
  timer.
- A full-screen intent is sticky and ranks above a critical call. A critical
  call ranks above a normal notification. A newer normal notification does not
  replace a full-screen intent or a critical call.
- Strict settle ignores the non-focusable heads-up window.

Live heads-up evidence:

| Scenario | What it proves |
|---|---|
| `sysui5-heads-up` | Default importance posts no row. High importance opens the row with timer 5700 ms. A tap below the row reaches the app (`app_tap x=540 y=1200`) while the row is visible. Swipe up closes with `reason=swipe_up`. The app has no focus losses. A later row tap opens `TargetActivity` with `from=heads-up-8` and cancels the row. |
| `sysui6-heads-up-timeout` | With no accessibility timeout, the row is visible after an app tap reaches the app, then hides with `closed reason=timeout` and stays posted. With accessibility UI timeout 8000, the timer delay is 8700 ms, the row stays visible past 6200 ms, and it hides later by timeout. The app keeps focus with zero focus losses. |
| `sysui7-heads-up-replace` | A second high-importance post replaces the visible row, logs `heads-up replaced`, starts a fresh 5700 ms timer, and lists only the new key as active. Swipe up hides the row and keeps both notifications posted. |
| `sysui8-heads-up-ranking` | A full-screen intent row is sticky with no timer. It stays after 6200 ms, accepts an app tap (`app_tap x=190 y=761`) that posts another notification, and does not get replaced by that normal row. A normal row then accepts an app tap (`app_tap x=214 y=1139`) that posts a critical call. The call replaces the normal row with a fresh timer. A newer normal post (`app_tap x=190 y=761`) does not replace the call. Swipe up hides each row. |
| `sysui9-heads-up-swallow` | A tap on the row before 700 ms logs `swallowed` and leaves the row visible. The app below receives a later tap (`app_tap x=540 y=1200`). Swipe up closes the row with `reason=swipe_up`, keeps the notification posted, and leaves zero focus losses. The scenario sets accessibility UI timeout 8000 so the swallow, app tap and swipe checks fit before the row hides (delay 8700 ms). |

Every scenario that posts importance at least 4 now proves that the app below
receives taps while the row is visible. `sysui5` and `sysui7` already had that
proof; `sysui6`, `sysui8` and `sysui9` now assert it explicitly.

### Opt-in status bar strip (item 1)

The strip is opt-in and off by default. Enable it with the `system.notifications`
launch config `config: {status_bar: true}` or with the runtime control op
`status_bar` and args `{enabled: true}`. Call `status_bar` with `{}` to query
the snapshot. A disabled strip does not change pixels, does not draw in C1, and
starts no systemui window or process for the strip.

When enabled, C1 draws the strip over the top 128 rows from scripted Session
state:

- Clock `HH:MM` from session time, the `system.time` offset and
  `persist.sys.timezone`.
- One bell icon per posted notification, capped at six.
- Battery outline, level fill and charging plus from `system.battery`.
- Wi-Fi arcs and dot from `net.wifi` enabled and connected state.
- Icon colour from app appearance flags: light icons when
  `APPEARANCE_LIGHT_STATUS_BARS` or the legacy light-status flag is set, else
  dark.

The strip hides when the app hides system bars (`SYSTEM_UI_FLAG_FULLSCREEN` or a
cleared `statusBars()` requested-visible bit) or when it disables the strip.
Window bounds and insets stay unchanged. Chrome bits live on the window layer;
C1 reads them from the parent chain when the buffer sits on a BLAST child layer.
The strip applies before frame hash calculation in both the composite and
single-layer pass-through paths.

`set_time` fixes the session timestamp and timezone so strip pixels repeat.
These region SHA-256 hashes cover the `[0,0,1080,128]` band in `sysui10` and
`sysui11`:

| State | SHA-256 of region RGBA |
|---|---|
| UTC 12:34, 1 notification, battery 33 charging, Wi-Fi on, dark icons | `39bd1cd553d83f748fdf34ddcd75f8f192e658523e4b3924e699b9b34b16c00d` |
| Asia/Tokyo 21:34 (same instant) | `b1b5480ec9a213e4af52ecdd8ed7085cd5f102c4aaf001b4510da5058cd41e28` |
| Light icons | `016941f80b087911bdb67daa2a1441b300d86e32e449f709ecfcfe5d87a56a3f` |
| No notification | `d24e863b04549bebc28f5c8a73b1649f02c78d8715fc9b06fa5a3483dd395027` |
| Battery 20, not charging | `e6960896f632bf0d559873c44c7f103b9983b3f128b4fcb3c8add67fec23d0ac` |
| Wi-Fi off | `2fe4b10b011c28c5fb7fcc3da14a82e18330035cfaa4c4b220b51f94e00dd1c3` |
| Bars hidden (solid app band) | `c45d44e8c04779439a8f20e8e83279f1474f00827b8d5728fbe2791ce2231c25` |
| Strip off (solid app band) | `ea12fa50c1bdd9bdd1cecc0e3312f67df6bfbb5d8c62972e0d3ec7c153402047` |

`sysui10-status-bar` proves launch config enable, UTC and Asia/Tokyo clock
changes, hash repeat after returning to the same time, light and dark icons,
dismiss changing the bell count, battery set and restore, Wi-Fi disable and
restore, hide and show bars, runtime disable and enable, and an app-only window
stack. `sysui11-status-bar-off` proves the default off state: snapshot reports
`enabled=false` and `visible=false`, the band is one solid colour, and the
window stack is app-only. Runtime enable adds glyphs with the window stack still
app-only. Runtime disable restores the exact solid hash with zero focus losses.

## Tests run

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --lib status_strip` | 4 passed |
| `cargo test -j 4 -p acos-services --lib modules::notifications::tests` | 15 passed |
| `cargo test -j 4 -p acos-services --test modnotif4_notifications --test mproc5_top_of_task --test battery_module --test time_module --test wifi_module --test moda11y2_bind --test moda11y6_gate --test activity_launch_flags` | all passed |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed |
| `cargo test -j 4 -p acos-services --test modules_doc` | 2 passed |
| `tools/verify/check-layout.sh` | ok |
| `python3 tools/verify/check-private.py` | ok |
| `git diff --check` | clean |

Live verification used rebuilt `acos` and `acos-art` binaries and rebuilt
`systemui` and `notif-perm-probe` APKs.

## Not run

- Full workspace test suite and full `cargo test -p acos-services`.
- Keyboard preservation across a heads-up: the row is non-focusable and does not
  take focus, but no scenario asserts an open IME across a heads-up.
- Repeated soak runs of the heads-up timers and status strip hash scenarios.
- `git push` (not requested).

## Remaining risks and work

- One `sysui4-shade-custom` run failed after a systemui guest abort during shade
  creation. The immediate rerun passed, and earlier runs passed. The cause is not
  reproduced and remains a stability risk for the lazy systemui process.
- Wall-clock timers use real time. Timing margins in timeout scenarios depend on
  host load.
- The status strip draws the top 128 rows only when enabled. Scripted state does
  not cover real radio or battery hardware.
- The strip has no animation. It redraws when the frame is captured or
  composited.

## Cost when unused

`system.notifications` is an in-process hot module: 0 MiB when off and about
1–2 MiB when attached. The `com.android.systemui` process is a lazy system app
and uses 0 MiB until the shade or a heads-up opens it. The status bar strip adds
no extra process, window or Host-shared daemon. When off, C1 skips the strip draw
and capture stays pixel-identical.

# W-SHADE report: notification shade

Branch `v0110/notification-shade`, from `v0110/integration` (`a5ccb1152`).
Commits: `77938aba7` (rows), `f8aca08b3` (gestures and focus), `0949061a9`
(heads-up), plus the docs commit for this report. Not pushed.

## Summary

| Item | Result |
|---|---|
| (5) `acos observe` shade tree with stable selectors | **Done** — tree serves `ShadeActivity`; ids `shade_row_N`, `shade_action_<row>_<i>`, `shade_reply_input_N`, `shade_reply_send_N`, `shade_clear_all`, `shade_title`, `shade_rows`, `shade_empty` |
| (3) Stock notification rows, actions, reply, dismiss, clear | **Done** — stock `recoverBuilder().createContentView/createBigContentView`; live `sysui3-shade-rows` and `sysui4-shade-custom` pass |
| (2) Top-edge swipe, `expandNotificationsPanel`, agent control, close paths | **Done** — live `sysui2-shade-gestures` passes; app stays resumed, loses then regains focus |
| (4) Heads-up for `IMPORTANCE_HIGH` | **Done** — live `sysui5-heads-up` passes; default importance posts no heads-up |
| (1) Status bar strip | **STOPPED at gate** — not implemented; options below |
| Live scenarios | 5 passed (`sysui1-shade`, `sysui2-shade-gestures`, `sysui3-shade-rows`, `sysui4-shade-custom`, `sysui5-heads-up`), 0 failed |
| Unit tests | 14 notifications lib tests, 6 `modnotif4_notifications`, 8 `mproc5_top_of_task`, 2 `shade_gesture` |
| Doc tests | `docs` 1, `documentation_args` 4, `guide` 14, `modules_doc` 2; all passed |
| Layout / whitespace | `tools/verify/check-layout.sh` clean; `git diff --check` clean |

## What works

### Shade rows and observe tree (items 5 and 3)

`system.notifications` passes each full `android.app.Notification` payload to the
lazy `com.android.systemui/.ShadeActivity` as `acos.shade.notification.<i>`.
The guest rebuilds each row with `Notification.Builder.recoverBuilder(this, n)`
and applies `createBigContentView()` or `createContentView()` and
`RemoteViews.apply()`. Action buttons use stock handlers; a systemui-context
wrapper gives each button a stable id.

Rows cover standard, BigText, BigPicture, Inbox, Messaging, progress, custom
RemoteViews, group child and summary, ongoing, action buttons, and inline reply
(`RemoteInput`). Result ops are `tap`, `action`, `dismiss`, `clear_all`, and
`reply`. Content taps cancel dismissible notifications and keep ongoing or
foreground-service notifications. Actions never cancel. Inline reply fires the
action sender with AOSP `RemoteInput` results in `ClipData` (`text/vnd.android.intent`,
label `android.remoteinput.results`). Dismiss and clear all refuse ongoing and
foreground-service notifications.

Live results (`fidelity=art-reference`):

| Scenario | Status | Wall ms |
|---|---|---|
| `sysui1-shade` | pass | 3140 |
| `sysui3-shade-rows` | pass | 10656 |
| `sysui4-shade-custom` | pass | 5001 |

`sysui1-shade` taps row 0: the content `PendingIntent` opens `TargetActivity`
with `from=content`, and the posted list becomes empty. `sysui3-shade-rows`
covers all ten row kinds and the inline reply path. `sysui4-shade-custom` taps
the custom row button: `CustomActivity` opens from `custom-107` and the custom
record stays posted.

### Gestures and focus (item 2)

Three open paths start the shade: a swipe down from the top gesture edge,
`IStatusBarService.expandNotificationsPanel`, and the `open_shade` control op.
The launcher recognizes a top-edge pull down (`is_shade_pull_down`: start inside
the mandatory gesture or status bar edge, vertical distance at least 120 px,
vertical greater than horizontal). It submits the `open_shade` control op. If
the module is detached it falls back to the live input swipe. The status bar
module installs an `expand_hook` at attach and clears it at detach.

Closing works by swipe up, Back, or a tap outside the panel. The shade logs
`closed reason=swipe_up|back|outside`. `AtmsState` treats the shade as a
top-of-task overlay: the app does not pause or stop, remains `Resumed`, keeps
its window, and receives `WindowFocusChanged(false)` then `true`.

Live `sysui2-shade-gestures`: pass in 11572 ms. Evidence: a swipe starting below
the top edge does not open the shade; the top-edge swipe, the `expand` button,
and `open_shade` open it; all three close paths log and return the app to
`resume=1 pause=0 stop=0 focus=true`.

### Heads-up (item 4)

`enqueueNotificationWithTag` checks `NotificationStore::channel_importance` for
the posted notification's channel. When the post succeeds and importance is at
least `IMPORTANCE_HIGH` (4), the module starts `ShadeActivity` with
`acos.shade.heads_up=true` and the one posted notification. The same activity
inflates `heads_up.xml`, keeps the stable row and action ids, and writes to the
same result sink. `sysui5-heads-up` also proves that a default-importance post
on `probe` does not show a heads-up.

Live `sysui5-heads-up`: pass in 3436 ms. Evidence: the default post leaves the
app focused with no `shade_heads_up`; tapping `heads_up` logs
`high channel created id=probe-high`, `heads-up posted id=8`,
`heads-up created rows=1 keys=8:heads-up`; the row shows `Heads-up title` and
`Heads-up text`; tapping row 0 logs `tapped key=8:heads-up action=-1`,
`TargetActivity opened from=heads-up-8 action=dev.acos.fixtures.notifpermprobe.OPEN`,
and the posted list retains only notification 7.

## Status bar strip gate (item 1)

**Measured C1 output today.** The ART C1 frame is a full-display 1080x2400 PNG
with `display_origin [0,0]` and app window bounds `[0,0,1080,2400]`. The status
bar band `[0,0,1080,128]` contains only the app's decor background. For
`notif-perm-probe` it is solid RGB `(25,28,30)` on every sampled row from 0
through 127. No clock, battery, Wi-Fi, or notification icon is drawn.

**Emulator reference.** The oracle `hello-views` screenshot has the same
`(25,28,30)` background in the bar band, plus white status bar glyphs near
display y 50 through 90. The oracle tree has `android:id/statusBarBackground`
at `[0,0][1080,128]`. So the emulator shows a status bar strip even for an app
with no notifications.

**Pixel impact.** Any always-on strip changes the top 128 rows for every app
frame with system bars, with or without notifications. Existing scenario
assertions:
- There is one exact PNG baseline (`scenarios/suite/T03-render-good.yaml`); it
  starts at display y 128, so the bar band is outside it.
- Region hashes (`w42-back-frame`, camera and form scenarios) start at y at
  least 240.
- Only three scenarios assert inside the bar band: `orientation-restore`
  (full frame, `min_distinct_colors >= 2`) and the negative content-settle
  scenarios (`rel3a-content-pixel`, `rel3a-content-sticky`, expected non-pass).
  No exact hash covers the bar band.
- Every captured frame PNG and screenshot in the suite would change its top 128
  rows. That is many scenarios, and the emulator difference is the only
  justification.

Per the stop rule, the strip is not implemented. Options:

1. **Gate the strip behind explicit session/scenario opt-in.** Add a scenario
   key or session control for system bars. Existing screenshots stay unchanged.
   New scenarios assert clock, battery, Wi-Fi, and notification icons. Lowest
   risk; needs a decision on the opt-in name.
2. **Always-on systemui status bar window.** Add a lazy systemui status bar
   surface at `[0,0,1080,128]` (layer for `TYPE_STATUS_BAR`), composited over
   the app only when the app does not hide system bars. It needs scripted
   battery, Wi-Fi, and clock inputs plus notification small icons. All frame
   evidence PNGs change in the bar band; update any downstream snapshot
   consumers outside this repo.
3. **Host/C1 overlay in the capture path.** Paint the strip from scripted
   session state when C1 composites a frame. It keeps the guest unchanged but
   changes the same frames and needs its own glyph source.
4. **Keep the current gap and document it.** The shade and heads-up work without
   a status bar strip because C1 composition does not need it.

## Tests run

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --lib modules::notifications::tests` | 14 passed; 0 failed |
| `cargo test -j 4 -p acos-services --test mproc5_top_of_task --test modnotif4_notifications` | 6 passed + 8 passed; 0 failed |
| `cargo test -j 4 -p acos-art --lib shade_gesture` (earlier Step 2 run) | 2 passed; 0 failed |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | 1 + 14 + 4 passed; 0 failed |
| `cargo test -j 4 -p acos-services --test modules_doc` | 2 passed; 0 failed |
| `tools/verify/check-layout.sh` | clean |
| `git diff --check` | clean |

Live verification used rebuilt `acos` and fixture APKs:
- `release_build` exited 0.
- `ACOS_BUILD_ONLY=systemui` and `ACOS_BUILD_ONLY=notif-perm-probe`
  `tools/build/build-apps.sh` exited 0.
- All five `sysui` scenarios passed after the final rebuilt binaries. The four
  pre-heads-up scenarios were re-run after Step 4 to check for regressions.

## Not run

- Full workspace test suite and full `cargo test -p acos-services` run.
- Status bar strip implementation or a new status bar scenario.
- `git push` (not requested).

## Remaining work and risks

- Status bar strip remains open pending an option choice.
- Heads-up has no auto-timeout dismissal; it closes by row tap or the standard
  close paths. The task did not require timeout behavior.
- The status bar area currently stays plain app background, so a viewer sees no
  clock, battery, Wi-Fi, or notification icons until item 1 is decided.
- Existing shade rows use the system app's own full-display background; C1
  window composition orders the shade above the app by window stack.

## Cost when unused

`system.notifications` is an in-process hot module: 0 MiB when off, 1-2 MiB
attached. The `com.android.systemui` process is a lazy system app: 0 MiB until
the shade or a heads-up opens. No Host-shared daemon is added. The status bar
strip adds no cost because it is not implemented.

# A11YOV: accessibility services across apps (events, cross-app reading, overlays)

Branch `spec/a11y-overlay` (PR #44), plan `docs/A11Y_OVERLAY_PLAN.md` (section 14 is the as-built
record). Owner decisions Q1 A, Q2 A, Q3 A, Q4 A. Measured on real ART, API 34, release build of
`acos` + `acos-art`.

## OV3 spike: cross-process callbacks work, no peer or driver change

A service in package A (`a11y-bubble`, an `extra_apks` package whose process exists only because the
system bound the service) reads the windows of package B (`a11y-target`, the launched app):

| What crossed the process boundary | Result |
|---|---|
| `getWindows()` (3 windows: 2 overlays + the app) and `getRoot()` of B | works |
| 601 nodes of a 600-row screen, one `getChild` per node (prefetch chunks) | works |
| text search answered by 100 nodes (one ~52 KiB reply) | works |
| `takeScreenshot` | works (1080x2400, status 0; secure window status 6) |
| text search answered by 600 nodes (one ~315 KiB reply) | **lost**: the service times out after 5 s |

The one failure is a transport limit, not callback forwarding: the guest binder driver
(`E3G_MAX_FRAME`) and the peer (`MAX_FRAME`) refuse a transaction above 256 KiB, and the target's
`catch (RemoteException)` ignores it ("the other side will time out"). Cost to lift it: raise both
constants and the seqpacket buffers (host `wmem_max` dependent: 4 MiB here, 208 KiB stock) or
fragment frames; a protocol change, not done here. Pinned as the negative
`a11y-overlay-oversized-reply` so it cannot be called working.

## Slices

| Slice | State | Notes |
|---|---|---|
| OV0 docs | done | module header, manifest summary, `list_events`/`status`/`global_action` text, `docs/MODULES.md` regenerated, `AGENT_GUIDE` section, `decisions.md` line, `explorer.html` line (JSON validated) |
| OV1 re-measure | done | see below |
| OV2 fixtures | done | `a11y-bubble` (3 services, bubble, sheet toggle, sheet, no-token button), `a11y-target` (text, password, second/secure/big activities, notification, touch pad); `build-apps.sh` entries |
| OV3 spawn on bind + foreign read | done | `plan_bind` records a service-kind spawn request (`bindService`), the serve loop drains it also on control and idle turns, retry at `attachApplication`, service config read from the service's own APK (it read the primary's) |
| OV4 event relay | done | real event bytes kept, AOSP `wantsEventLocked` filter, `packageNames` parsed, cache-critical exception, connection id patched, source cleared without content capability |
| OV5 notification events | done | `system.notifications` builds `TYPE_NOTIFICATION_STATE_CHANGED` with the real `Notification` as parcelable data |
| OV6 diagnostics | done | `delivered`/`dropped_by` rows, `for_type`, delivered/dropped counters, `windows[]` gain `process`, `flags`, `touchable`, `focusable`, `bound_services`, `not_bound` |
| OV7 touch | done | touch-through, display-space `getRawX/Y` fix, drag from the overlay, touch-consumed negative |
| OV8 screenshot/secure/unbind + negatives | done | 7 of the 8 planned negatives plus the oversized-reply one |
| OV9 RefApp scenarios | not done | needs a refreshed RefApp APK and the red `refapp-bubble-overlay` fixed first (separate agent) |
| OV10 | partly | explorer + decisions done; no `results/metrics/vX.Y.Z.md` (the lead cuts the release); cost below |

### OV1 findings

* `refapp-bubble-overlay`: red on `main` and on this branch at the same step (15, `tap`,
  `GUEST_EXITED`); `a11y-probe`: red on `main` at step 1 (`installed=2`). Not fixed here.
* A `launch` step cannot name an activity of a non-primary package (`INVALID_SCENARIO`).
* G6: a tap right after the service logs `bubble_added` reached the bubble 3 of 3 times, so the
  2.5 s wait is not needed for a service process's overlay (not shown for RefApp's in-process bubble).
  `MotionEvent.getRawX/Y` were window-local (an overlay at (40,428) saw raw 80,80 for a tap at
  120,508): fixed, display space now; the window transform keeps the local point.
* A handler that calls `updateViewLayout` on every `MOVE` loses the stream: the guest batches the
  samples and only the first one's position survives (pointer axes read as 0,0 in this image; the
  position rides in the transform). Putting the position in the pointer axes was tried: they arrive
  as 0,0. The fixture moves the window on `UP`. Not fixed.

## Behaviour that is not what the spec said

* `assert_windows` and the UI tree describe the foreground process. A service process's overlay is
  not in them, so scenarios read `status.windows[]` (host truth). Taps and swipes on such an overlay
  need `settle: content` (strict settle waits for a draw in the foreground process).
* A rejected overlay add from an activity context kills the app with a `NullPointerException`
  between the add reply and the `BadTokenException` (`ViewRootImpl.setView`, `mAdded` still true,
  `WindowManagerGlobal.addView` masks it). The host refusal is correct and unit-pinned; the
  end-to-end negative `a11y-overlay-no-token` ended in `GUEST_EXITED` instead of an assertion, so it
  is not shipped. A fully populated `InsetsState` and a compat scale of 1 on the rejection were
  tried: no effect; root cause not found.
* Same-process service plus a click event is a 5 s main-thread stall: the now-delivered
  `TYPE_VIEW_CLICKED` makes `AccessibilityCache` refresh a cached node synchronously (AOSP code).
  `a11y-probe`'s service dropped `typeViewClicked`; documented in the fixture and the AGENT_GUIDE.
* `notificationTimeout` coalescing is not modelled; an app event with binder objects is counted
  `unsupported_payload`.

## Verification (final binary)

New scenarios, all `pass`: `a11y-overlay-basic`, `-foreign-read`, `-large-tree`, `-events`,
`-filtered`, `-drag`, `-screenshot`, `-unbind`, `-second-service`.

Negatives (`expectation: fail`, `expect_error: ASSERTION_FAILED`), each failing at its intended last
step (checked by step index): `a11y-overlay-oversized-reply` (06), `-event-filtered` (05),
`-module-off` (02, `assert_windows`), `-no-capability` (04), `-wrong-text` (04), `-secure-shot` (07),
`-second-service` (03), `-touch-consumed` (05).

Existing scenarios on the branch, `pass`: `a11y-screenshot-wrap`, `a11y-names`,
`mproc1-multi-package`, `mproc3-two-process`, `mproc8-bind-only`, `touchdisp-gesture`,
`multiwindow-split`, `multiwindow-freeform`, `back-layers`, `notif-perm-granted`, `counter`.
`a11y-probe`: unchanged red at step 1 (`installed=2`, the known one); a copy with `installed=2`
passes every step (on `main` that copy fails at step 10). `refapp-bubble-overlay`: red, same step as
`main`. One change to `scenarios/a11y-probe.yaml`: `timeout_ms: 30000` on the secure-window
assertion (the probe's last line is a wait, not a sample; the events shift its timeline).

Tests: `cargo test --no-fail-fast -p acos-services -p acos-binder-peer -p acos-wm` all pass (new
`a11y_event` unit tests and `tests/a11yov_bind.rs`; fixture APKs copied from the main checkout for
`apk_facts_cache`); `cargo test -p acos-mcp --test docs --test guide --test documentation_args` and
`cargo test -p acos-services --test modules_doc` pass; `tools/verify/check-layout.sh` ok.

## Cost

Module `off`: unchanged (apps send no events while `isEnabled()` is false; the new state is empty
collections). Module on with a bound service in another package: peak cgroup memory 63 MiB (target
only, `a11y-overlay-module-off`) vs 67 MiB (service process, 2 overlays, reads,
`a11y-overlay-basic`); single runs, not a controlled benchmark (the ADR-0028 pooled bench was not
run).

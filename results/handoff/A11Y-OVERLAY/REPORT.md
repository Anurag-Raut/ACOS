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
| text search answered by 600 nodes (one ~315 KiB reply) | works after the follow-up (fragmented frames); lost before it (256 KiB frame cap) |

The one failure found was a transport limit, not callback forwarding: the guest binder driver
(`E3G_MAX_FRAME`) and the peer (`MAX_FRAME`) refused a transaction above 256 KiB. Fixed in the
follow-up below.

## Follow-up (coordinator items 1-3)

1. **Rejected overlay add (fixed, root cause found).** `acos-wm` returned the `addToDisplay` failure
   codes as positive numbers (`ADD_BAD_APP_TOKEN = 1`, `ADD_NOT_APP_TOKEN = 3`, `ADD_DUPLICATE_ADD = 5`).
   `WindowManagerGlobal`'s are negative and `ViewRootImpl.setView` throws on `res < ADD_OKAY`, so the
   app read `1` as success plus a flag bit, built a `WindowInputEventReceiver` on the uninitialised
   channel ("InputChannel is not initialized") and died with an NPE on the next traversal
   (`InsetsState.calculateInsets` on the empty rejected state). The codes are `WindowManagerGlobal`'s
   now (`crates/acos-wm/src/wms.rs`); the app gets `BadTokenException`. New positive
   `a11y-overlay-bad-token` (exception caught, a following tap still reaches the app, stack is the
   app window only) and the negative `a11y-overlay-no-token` (fails at the `assert_text`, pinned
   `ASSERTION_FAILED`).
2. **Frame limit (done, contained in binder-peer + driver).** `E3G_MAX_FRAME`/`MAX_FRAME` stay the
   per-message bound; a transaction is now up to Android's buffer (`MAX_TXN`, `BINDER_VM_SIZE` less
   3 pages; half of it one-way) and is sent as fragments of at most 128 KiB, so nothing depends on
   `net.core.wmem_max` (208 KiB stock; 4 MiB here). Header carries total sizes and `F_FRAG` on the
   first message, `F_FRAG_NEXT` continuations, one send lock per side keeps a frame's fragments
   together, fds ride on the first. Over the limit: `BR_FAILED_REPLY` for sync and one-way calls and
   a failure status to the caller of a too-large reply; the framework turns it into
   `TransactionTooLargeException`. Tests: 3 new `protocol::fragment_tests` (round trip at 0 / 1 KB /
   128 KiB / +1 / 256 KiB / 315 KiB / `MAX_TXN`, refusal above `MAX_TXN`, fds on the first fragment).
   Scenarios: `a11y-overlay-large-tree` now also expects the 600-node, ~315 KiB search to return all
   600; new `a11y-overlay-too-large` (2 MiB `startActivity` extra: `RuntimeException` caused by
   `TransactionTooLargeException`, app alive); `negative/a11y-overlay-oversized-reply` now claims the
   2 MiB send succeeded and must fail. Risk left: a 2 MiB extra reaches the framework as
   `RuntimeException(cause TransactionTooLargeException)` as on a device for `startActivity`; other
   call sites are not enumerated.
3. **OV9 (RefApp).** PR #45 is not merged. I merged `origin/fix/main-red-scenarios` (0b54e63fa) into a
   throwaway local branch (`tmp-ov9`, never pushed, deleted) and ran with my branch's build:
   `refapp-bubble-overlay` **pass** (28 steps), `refapp-word-lookup` **pass** (64 steps), `a11y-probe`
   **pass** (15 steps, installed=2 from PR #45). The cached RefApp APK (f344272) was used, not
   refreshed; no new RefApp scenarios were written (`refapp-bubble-drag`, `refapp-bubble-foreground`
   of the plan stay unbuilt: they need a refreshed APK). So OV9 is verified as "RefApp's bubble and
   word-lookup scenarios keep passing with the overlay changes", not extended.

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
| OV9 RefApp scenarios | verified, not extended | `refapp-bubble-overlay` and `refapp-word-lookup` pass with PR #45 merged locally; new RefApp scenarios not written (need a refreshed APK) |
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

## Review round (Neon findings, all addressed)

| # | Finding | Fix |
|---|---|---|
| 1 | `module-off` negative vacuous | now `service_ctl enable` on the off module (pinned `INVALID_ARGUMENT`), precondition `assert_text` that the target launched, then the `connected` log claim that would pass if the profile were ignored |
| 2 | fragment reassembly | zero-byte and over-long continuations refused, fragment count bounded (512), `FdGuard` closes received descriptors on every exit, a timeout inside a fragmented frame becomes `InvalidData` (connection closed), a stray `F_FRAG_NEXT` as first message refused; 8 new unit tests |
| 3 | truncated parcel panic | source tail needs window + node id + display + record seal; `service_event` bounds-checks and returns `None`; a service without content access also gets `connection_id = -1` |
| 4 | no cleanup on process death | `A11yState::process_died` called from `service_process_died_with_binders`: prunes app threads, clients, connections, windows ids, releases overlay token and refs, clears bound/pending/awaiting/spawn state, drops the connection node; 4 unit tests plus scenario `a11y-overlay-service-death` (service halts its process; status `service_bound:false`, windows only the app, later events `not_bound`) |
| 5 | `mText` entries | `VAL_CHARSEQUENCE`, `VAL_STRING`, `VAL_NULL` handled, unit tests |
| 6 | pixels | `assert_region` with a pixel hash exists, used: bubble colour at its position (`basic`) and at the dragged position plus gone from the old one (`drag`); no new tool |
| 7 | driver | `m < 0` checked first, empty continuation refused, size arithmetic bounded, descriptors closed on error paths, `MSG_TRUNC/CTRUNC` refused, `BC_REPLY_SG` oversized sends the failure `F_REP`; native driver test gained 7 checks (31 total) |
| 8 | Rust peer | one-way limit enforced on write and read, `MSG_TRUNC/CTRUNC` refused, checked size arithmetic, `SO_SNDTIMEO` 5 s on accepted sockets, a failed write closes the destination connection (not the sender's) |
| 9 | stale state | `sync_enabled_services` considers `awaiting_process`, `plan_unbind` clears `spawn_requests` and flags the connection node for dropping, `disable()` resets every bind, spawn and filter field |
| 10 | negatives and fixtures | precondition `assert_log` steps before the failing step in `wrong-text`, `no-capability`, `secure-shot`; `oversized-reply` is now distinct: a 1400-row node list (~735 KiB) over the one-way callback fails in the target as on Android (positive twin `a11y-overlay-callback-too-large` asserts the 100-node search works and the full one returns 0); the events fixture logs `source=true` and the notification title/text, and the scenario asserts them |
| 11 | comments | about 306 added comment lines removed from `.rs/.c/.java/.sh/.xml` (the module header `//!` in `accessibility.rs`, the spec'd OV0 documentation, was rewritten in place and kept); YAML comments trimmed |
| 12 | `isAccessibilityTool` | documented in the module header and AGENT_GUIDE, not implemented |
| 13 | filtered determinism | `list_events` takes `dropped_by`; the scenario asserts `any_delivered:false` for type 32 and `dropped_by:[event_types]` on the filtered view |
| - | `a11y-probe` flake | waits for the probe's own `secure_overlay added=false removed=true` line before `assert_windows`; 3 of 3 runs pass |

Two defects found while verifying, both mine: the sealed word of the event record (an event with a
source made `getSource()` throw `IllegalStateException` in the service), and `drop_dynamic_node` on the
shared connection node released the whole accessibility reference ledger (it broke `a11y-overlay-unbind`;
the node is now removed without releasing the shared ledger). `moda11y6_windows_changed` now expects
the record seal word `1`.

## Final verification (review round, merged with origin/main 0f1f9134d)

Pass: `a11y-overlay-{basic,foreign-read,large-tree,callback-too-large,events,filtered,drag,screenshot,unbind,second-service,bad-token,too-large,service-death}`;
`a11y-probe` (3 runs), `a11y-screenshot-wrap`, `a11y-names`, `refapp-bubble-overlay`, `refapp-word-lookup`,
`mproc1-multi-package`, `mproc3-two-process`, `mproc8-bind-only`, `touchdisp-gesture`,
`multiwindow-{split,freeform,two-activity}`, `back-layers`, `notif-perm-granted`, `counter`,
`multi-activity`, `form-validation`, `hello-views`.
Negatives, each failing at the claim step with its precondition steps passing:
`a11y-overlay-{oversized-reply,no-token,event-filtered,module-off,no-capability,wrong-text,secure-shot,second-service,touch-consumed}`
(`module-off` ends in the pinned `INVALID_ARGUMENT` at the `service_ctl enable` step).
Cargo: `acos-services`, `acos-binder-peer` (including the native driver build and its 31 checks) and
`acos-wm` all pass; `acos-mcp` docs/guide/documentation_args, `modules_doc` and `check-layout` pass.

## Second review round (Neon: 7, 8, 11 partial)

1. `serve.rs`: the delivery loop is `deliver_outs`; a failed write closes only the destination, the loop `continue`s (later frames for the closed process are dropped with their fds closed, frames for healthy processes are delivered) and `drop_conn` removes the poll entry together with the connection so `index` and the poll set stay aligned (this also removes the old skip after any `close_conn`). Test `a_write_failure_to_one_destination_still_delivers_the_others_and_keeps_the_poll_set_aligned`.
2. `a11y-overlay-service-death` now asserts a type-64 notification event posted after the death (none exists before it, checked first) is `not_bound`. Mutation check: with dropped notification events not recorded the scenario fails at that step.
3. `process_died` clears the config, package names and cache flag on a death mid-bind and no longer sets `drop_connection_node` (the host drops the node synchronously); allocating a node clears the flag.
4. An event whose record tail cannot be parsed (more than 64 `mText` entries, Spanned text, `mParcelableData`) is dropped as `unsupported_record`, never delivered unsealed; `service_event` uses `checked_add` for the seal offset.
5. `binder_driver.c`: `MSG_TRUNC|MSG_CTRUNC` is refused for every message before the fragment split; `send_frame` and `emit_transaction` check each size before the sum.
6. Removed the broken doc fragment above `read_frame` (the full original doc is back), the `#` line in `a11y-probe.yaml`, the stray `//!` in `accessibility.rs`; pre-existing comments my earlier strip pass had removed from lines I only touched are restored.

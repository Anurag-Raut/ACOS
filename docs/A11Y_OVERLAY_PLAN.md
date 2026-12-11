# Accessibility overlay windows (`TYPE_ACCESSIBILITY_OVERLAY`) plan

Status: **implemented** (OV0-OV8 and OV10, owner decisions Q1-Q4 all A, section 10; OV9, the RefApp
scenarios, is not built, see section 14). Roadmap item: Tier 3 #8 (`docs/ROADMAP.md`).
Written 2026-12-07 against `origin/main` 68d3d5b3a by reading code, tests, scenarios and the
checked-in handoff reports. **Nothing here was re-run**: no ART session, no build. Every
"works today" claim cites the test or scenario that pins it and the handoff report that measured
it; every "missing" claim cites the code that proves the gap. The first slice (OV1) re-measures.

## 1. Summary

- **The roadmap line is out of date: most of this feature already shipped.** A bound
  `AccessibilityService` can own `TYPE_ACCESSIBILITY_OVERLAY` windows today: the window token,
  the permission rule, layer 31, touch routing by point, `getWindows`/node reads inside one app,
  `takeScreenshot`, paced `dispatchGesture`, enable-set bind/unbind, and RefApp's real bubble
  (`scenarios/refapp-bubble-overlay.yaml`, 28/28 steps, 10/10 runs in `results/handoff/REFAPPE2E`).
- **What an agent still cannot verify** is the part that makes the overlay *useful*: the service
  reacting to **another app**. Five gaps, ordered by value (section 3):
  1. app accessibility events never reach `onAccessibilityEvent` (only `TYPE_WINDOWS_CHANGED`
     does) — RefApp's foreground tracking and interruption handling run on those events;
  2. reading a **foreign** app's windows (service in package A, inspected app in package B) is
     untested and the service bind cannot start a process for it;
  3. one bound service per session, the second enabled service is silently ignored;
  4. no agent-visible record of *why* an event or window was not delivered;
  5. docs: `docs/MODULES.md`/module header still say "service binding not yet", and
     `docs/AGENT_GUIDE.md` has no accessibility section.
- Recommendation: **keep the module model and finish the loop in five small steps**: real second
  package for the inspected app (Q1-A), real event relay with host-side filtering (Q2-A), keep one
  service (Q3-A), reuse `acos_service_ctl` (Q4-A). No new crate, no new MCP tool, no new default
  cost. Size: **M** (about 12 slices of at most 60 minutes), **L** if cross-process callback
  forwarding needs binder-peer changes (the one real risk, section 12).
- Cost when unused is **zero by construction**: `accessibility` is `off`, `hot`, in-process
  (manifest budget 2 MiB / 10 ms only while attached), and with the module off the guest's
  `AccessibilityManager.isEnabled()` is false, so apps never send an event or register an
  interaction connection.

## 2. Current state (what exists, with evidence)

| Capability | State | Evidence |
|---|---|---|
| Module, `real` profile, hot attach, `enable`/`disable`/`list_events`/`status` ops | done | `crates/acos-services/src/modules/accessibility.rs`; `docs/MODULES.md` row |
| Enable by settings write; bind/unbind follows the **enable set** (AOSP `SettingsObserver` -> `bindServices`) | done | `a11y_bind.rs` `sync_enabled_services` (:1845), `plan_unbind` (:1763); `tests/refappboot2_a11y_settings.rs`; `results/handoff/REFAPPBOOT2` |
| System-initiated bind: `scheduleCreateService` + `scheduleBindService` -> `publishService` -> `IAccessibilityServiceClient.init(connection, id, windowToken)` | done | `a11y_bind.rs` `plan_bind` (:219), `init_delivery` (:369); `tests/moda11y2_bind.rs` |
| Capabilities and flags read from the service's own `<accessibility-service>` XML (resource table -> zip entry -> binary XML) | done | `a11y_config.rs`; `tests/moda11y6_gate.rs` |
| Overlay window token registered at bind, released at unbind | done | `misc.rs` (:508 overlay-token comment), `acos-wm/src/wms.rs` `overlay_tokens` (:258) |
| `addWindow` accepts type 2032 **only** on that token, else `ADD_BAD_APP_TOKEN` (`BadTokenException` in the app) | done | `acos-wm/src/wms.rs:358-375`; `tests/moda11y5_overlay.rs`; unit test `accessibility_overlay_needs_the_accessibility_overlay_token` |
| Layer 31, above apps/IME/status bar/shade, below magnification (32), secure overlay (33), boot (34), pointer (35) | done | `acos-wm/src/layers.rs:294`; `docs/WINDOW_LAYERS.md`; test `policy_layers_match_the_aosp_table` |
| Touch routing: topmost **touchable** window containing the point (`FLAG_NOT_TOUCHABLE` skipped), keys by focus (`FLAG_NOT_FOCUSABLE` overlay never steals focus) | done | `input_dispatch.rs` `touch_target` (:985), `publish_on_focused`; unit tests `focus_target_tests`, `touch_target_tests` |
| `getWindows`/`getWindow`, window ids, `TYPE_WINDOWS_CHANGED` on stack changes (so the guest cache invalidates) | done | `misc.rs` `window_snapshot` (:829); `a11y_bind.rs` `windows_changed_deliveries` (:442); `tests/moda11y3_windows.rs`, `tests/moda11y6_windows_changed.rs` |
| `getRootInActiveWindow`, `findAccessibilityNodeInfo*`, `performAccessibilityAction` relayed to the window's own `IAccessibilityInteractionConnection`, gated by `canRetrieveWindowContent` / `FLAG_RETRIEVE_INTERACTIVE_WINDOWS` | done, **same process only** | `a11y_bind.rs` `relay_find` (:760), `relay_action` (:1178); `tests/moda11y3_windows.rs`, `tests/moda11y6_gate.rs` |
| `takeScreenshot` from the composited frame (`HardwareBuffer` Bundle, 333 ms interval rule, `FLAG_SECURE` refusal) | done | `a11y_bind.rs` `take_screenshot` (:1062), `a11y_native.rs`; scenario `a11y-screenshot-wrap` |
| `dispatchGesture` published **paced** over the stroke's own timeline (tap, swipe, drag) | done | `a11y_bind.rs` `dispatch_gesture` (:879); scenario `a11y-probe` (drag `dx=-300`) ; `results/handoff/A11YPACE` |
| `performGlobalAction(BACK)` as a real key on the focused window | done | `tests/moda11y4_back.rs` |
| `performGlobalAction` HOME / RECENTS / NOTIFICATIONS / others | structured refusal (`ModuleRejected`), by design | `a11y_bind.rs` (`performGlobalAction` arm); `modules/accessibility.rs:294-321` |
| Capability prompt that offers `accessibility.enable` when an app opens `ACCESSIBILITY_SETTINGS` | done | `capability_prompts.rs:646`; fixture `fixtures/apps/settings` |
| Fixture with service, overlay, screenshot, gestures, windows | done (one app, one process) | `fixtures/apps/a11y-probe`; `scenarios/a11y-probe.yaml`, `a11y-screenshot-wrap.yaml` |
| RefApp bubble end to end: switch -> manifest receiver -> bubble windows -> tap -> screenshot -> OCR input -> lookup overlay window | done | `scenarios/refapp-bubble-overlay.yaml`, `results/handoff/REFAPPE2E`, `REFAPPBOOT2` |

## 3. What is missing, exactly

| # | Gap | Proof in code | Why it matters |
|---|---|---|---|
| G1 | **App accessibility events are recorded, never delivered.** `IAccessibilityManager.sendAccessibilityEvent` keeps only `(type, time)` and drops the parcel; the only event a service ever receives is the host-built `TYPE_WINDOWS_CHANGED`. | `codec.rs:89-99` (reads `isSealed`, `eventType`, skips the rest); `misc.rs:1431` (`record_event`); `a11y_bind.rs:398-480` (the only `onAccessibilityEvent` producer) | An overlay service that does anything beyond "draw a button" is event driven. RefApp subscribes to `typeWindowStateChanged` and `typeNotificationStateChanged` (section 5): foreground package, "another app took the screen", call/alarm interruptions. None of that can fire today, so it is not verified, and a scenario cannot honestly claim it. |
| G2 | **Service-in-A reading windows of B is untested, and the bind cannot start B's process.** `plan_bind` needs an existing `IApplicationThread` for the service's package and fails with "no IApplicationThread yet" otherwise; app `bindService` already spawns on demand (MPROC8). Callbacks from B to A's `IAccessibilityInteractionConnectionCallback` rely on the peer's foreign-node forwarding, never exercised by an a11y test. | `a11y_bind.rs:219-262`; `service_bind.rs:204`; `acos-binder-peer/src/peer.rs:1360-1400` | "Floating button over **other apps**" is the feature. Today the inspected app is always the service's own app. RefApp's collector even treats its own windows specially (section 5). |
| G3 | **One bound service.** `bound_service: Option<_>`; `plan_bind` binds `enabled_services[0]` and returns; a second enabled service stays in `status.enabled_services` with no bind and no explanation. | `a11y_bind.rs:219-236`, `misc.rs:191` | Silent half-truth. At minimum it must be reported; real devices bind several. |
| G4 | **No delivery diagnostics.** `list_events` shows events the apps sent, not whether a service received them or why not (`eventTypes` mask, `packageNames`, no capability, not bound). | `modules/accessibility.rs` ops; `A11yState::event_counts` | Agents debugging "my overlay never reacted" cannot tell app-side from system-side. |
| G5 | **Stale docs.** Manifest summary and module header say "service binding not yet"; `global_action` op text says "performed through the session's input path" but always refuses; `docs/AGENT_GUIDE.md` has no accessibility section. | `modules/accessibility.rs:84`, `:294-321`; `docs/MODULES.md:13` | Agents read these. Wrong docs make a working feature look absent (AGENTS: rewrite in place). |
| G6 | Not gaps, but unverified assumptions to measure in OV1: the "overlay layer takes input a moment after it is added" wait (`scenarios/refapp-bubble-overlay.yaml`, `wait: 2500`); `FLAG_WATCH_OUTSIDE_TOUCH`/`ACTION_OUTSIDE` delivery (not modelled in `layers.rs`); a host `swipe` that starts on the bubble (A11YPACE concluded "not feasible" only for `dispatchGesture` from RefApp's own service). | `input_dispatch.rs:985`; `results/handoff/A11YPACE/README.md` §5.1 | Decide whether they are bugs, flakes or non-features before building on them. |

Out of scope on purpose: `TYPE_APPLICATION_OVERLAY` (`SYSTEM_ALERT_WINDOW`, layer 11) is a different
feature and token model; magnification overlays (32); `TYPE_ACCESSIBILITY_MAGNIFICATION_OVERLAY`.

## 4. How AOSP does it (reference for the design)

Paths under `.cache/aosp/base` (r75 sparse checkout, see `docs/AOSP_REFERENCE.md`).
`native/services/inputflinger` (InputDispatcher) is **not** in the checkout; ACOS's touch rule is
transcribed from `acos-wm`'s own notes, so touch semantics beyond hit-testing must be confirmed
against the image or by adding that directory.

| Step | AOSP | Source |
|---|---|---|
| Token | When `AccessibilityManagerService` connects a service it asks WMS to create a window token of type `TYPE_ACCESSIBILITY_OVERLAY` per display and keeps it per connection | `services/accessibility/java/com/android/server/accessibility/AbstractAccessibilityServiceConnection.java:1578-1610` (`addWindowTokenForDisplay`) |
| Hand-over | `AccessibilityServiceConnection.onServiceConnected` -> `serviceInterface.init(this, mId, token)`; `AccessibilityService` stores it and fills it into the service's own `WindowManager.LayoutParams` | `.../AccessibilityServiceConnection.java:291`; `core/java/android/accessibilityservice/AccessibilityService.java:2803` |
| Permission | `addWindow`: for `rootType == TYPE_ACCESSIBILITY_OVERLAY` the token's `windowType` must be 2032, else `ADD_BAD_APP_TOKEN`; no token -> invalid. `sanitizeWindowType` grants the type only to such a token. `checkAddPermission` has no `SYSTEM_ALERT_WINDOW` requirement for it (a new app-op `OP_CREATE_ACCESSIBILITY_OVERLAY` is behind a flag in r75) | `services/core/java/com/android/server/wm/WindowManagerService.java:1630-1636, 1907-1912, 9914-9928`; `services/core/java/com/android/server/policy/PhoneWindowManager.java:3061-3095` |
| Layer | `getWindowLayerFromTypeLw`: 31 for 2032 (above IME 13, status bar 15, shade 17, volume 22, nav bar 24, drag 30) | `services/core/java/com/android/server/policy/WindowManagerPolicy.java:618` (`docs/WINDOW_LAYERS.md`) |
| Input | An accessibility overlay is a **trusted overlay**: touches are not subject to the obscured-touch policy, so a bubble over an app does not block or taint the app's touches outside its frame | `services/core/java/com/android/server/wm/InputMonitor.java:750-762` (`isTrustedOverlay`) |
| Window visibility to services | `getWindows` needs `canRetrieveWindowContent` **and** `FLAG_RETRIEVE_INTERACTIVE_WINDOWS`; node reads need the capability and a retrieval-allowed window; screenshots need `canTakeScreenshot` | `.../AccessibilitySecurityPolicy.java:317-346, 392`; `AbstractAccessibilityServiceConnection.java:449-459` |
| Reading another window | The inspected app's `ViewRootImpl` registers an `IAccessibilityInteractionConnection` when accessibility is enabled; the service's `findAccessibilityNodeInfo*` is relayed to it and the app calls the service's callback directly | `core/java/android/view/ViewRootImpl.java:11349` (`ensureConnection`); `core/java/android/view/accessibility/AccessibilityManager.java:1557`; `.../AbstractAccessibilityServiceConnection.java` (`findAccessibilityNodeInfo*`) |
| Events | App: `AccessibilityManager.sendAccessibilityEvent` -> `IAccessibilityManager.sendAccessibilityEvent(event, userId)` -> `AccessibilityManagerService` -> each connection's `notifyAccessibilityEvent`, which filters on `eventTypes`/`packageNames`/capability (cache-critical events pass regardless) and calls `IAccessibilityServiceClient.onAccessibilityEvent(event, serviceWantsEvent)`. `system_server` originates some itself (notifications). | `core/java/android/view/accessibility/AccessibilityManager.java:726-778`; `.../AccessibilityManagerService.java:1254`; `.../AbstractAccessibilityServiceConnection.java:1724-1860` |
| Window list | `AccessibilityController`/`AccessibilityWindowsPopulator` build the list, with the overlay marked `TYPE_ACCESSIBILITY_OVERLAY` and excluded from "windows that can obscure" checks | `services/core/java/com/android/server/wm/AccessibilityController.java:1775-1785` |

ACOS follows the **behaviour** of this chain inside one Session Controller instead of a
`system_server`: `acos-wm::WmsState` is WMS, `A11yState` + `a11y_bind.rs` is AMS-a11y, deliveries
travel on the existing `system -> app` queue.

## 5. What RefApp actually uses (read-only, `~/Projects/refapp` `dev`, summarised)

Never modified; no code is copied here.

- **Service config** (`app/src/main/res/xml/accessibility_service_config.xml`): events
  `typeWindowStateChanged | typeNotificationStateChanged`, `feedbackGeneric`, 100 ms notification
  timeout, flags `flagDefault | flagRetrieveInteractiveWindows | flagIncludeNotImportantViews`,
  `canRetrieveWindowContent`, `canTakeScreenshot`. No `canPerformGestures`, no `packageNames`.
  Manifest: `BIND_ACCESSIBILITY_SERVICE`, exported service with the standard action + meta-data;
  a manifest receiver for `FLOATING_BUTTON_CHANGED`; the lookup triggers go to a receiver the
  service registers itself at runtime.
- **Overlay windows** (`trigger/FloatingTriggerButton.kt`, `ui/overlay/OverlayWindowController.kt`),
  all `TYPE_ACCESSIBILITY_OVERLAY` added with the service's own window manager:
  the **bubble** (small, not focusable, not touch-modal, draggable, fades when idle); a **remove
  target** (hidden, `FLAG_NOT_TOUCHABLE` until a drag starts); the full-screen **lookup sheet**
  (opaque, focusable so the keyboard works, keep-screen-on, asks for hardware acceleration).
- **What it reads from other apps**: a screenshot (`takeScreenshot`, for OCR), then
  `service.windows` -> each `window.root` -> text, bounds, visibility, password/hint flags, and
  `refreshWithExtraData` for per-character rectangles (`ocr/AccessibilityText.kt`); falls back to
  `rootInActiveWindow`. It treats its own package's windows as non-obscuring.
- **Events it acts on** (`RefAppAccessibilityService.kt` `onAccessibilityEvent`): window-state events
  (package, class name, `isFullScreen`) to track the foreground app and to end a lookup when another
  app takes the screen; notification-state events (the posted `Notification`'s category, call type,
  full-screen intent) to dismiss on calls and alarms.
- **Global actions** it calls: `BACK`, `DISMISS_NOTIFICATION_SHADE`.

Mapping to the gaps: the screenshot, the bubble, the drag target and the lookup sheet are covered
today; the foreign-window text pass (G2) and both event types (G1) are not asserted by any scenario.

## 6. Design

No new crate, no new default, no new MCP tool. Everything lives in the `accessibility` module's
state (`A11yState`, `a11y_bind.rs`) and in the launcher's existing lazy-spawn path.

### 6.1 G1: relay app events to the bound service (`a11y_bind.rs`, `misc.rs`, `codec.rs`)

- Stop discarding the event: `codec::read_args_override` keeps the full parcel bytes (bounded,
  for example 64 KiB) next to `(type, time)`.
- In the drain that already produces `windows_changed_deliveries`, add `event_deliveries`: for the
  bound service, apply AOSP's filter (`eventTypes` mask, `packageNames` from the event's package,
  capability for content events, cache-critical types always) **on the host, before building any
  parcel**, then queue `IAccessibilityServiceClient.onAccessibilityEvent(event, serviceWantsEvent)`
  at the service's client binder (code 2, the same target `windows_changed_deliveries` uses).
- The event carries `mConnectionId`, which the system sets (`AccessibilityEvent.setConnectionId`):
  patch that field in the forwarded bytes, using the field order the existing
  `windows_changed_event` builder already encodes from the image's `writeToParcel`. Do not
  re-encode the rest; unknown tail bytes are copied verbatim (the image is authoritative).
- System-originated events: `TYPE_NOTIFICATION_STATE_CHANGED` is sent by `system_server`'s
  notification service in AOSP, so the `system.notifications` module builds it when it posts
  (parcelable data = the `Notification`). Only when the module is attached and a service is bound.
- Coalescing follows `notificationTimeout` (the service's own setting). Queue bounded; overflow is
  counted and reported (G4), never silently dropped.

### 6.2 G2: inspected app in a second package (`a11y_bind.rs`, launcher/service_bind)

- `plan_bind`: when the service's package has no process, record a **spawn request** exactly as
  `service_bind.rs` does for app binds (lazy spawn, deliveries flushed at attach), instead of
  failing with "no IApplicationThread yet". The bind is the only thing that starts the process, as
  in AOSP (`mproc8-bind-only` is the model).
- Foreign windows need no new wire: process B registers its `IAccessibilityInteractionConnection`
  on `addAccessibilityInteractionConnection` (already stored per window with package), the relay
  addresses `BinderId(connection)` (owner process encoded in the id, routed by the peer), and B's
  callback to A's callback binder goes through the peer's foreign-node forwarding. OV3 proves it
  with a test before any code change; the likely failure is the oneway
  `ParceledListSlice<AccessibilityNodeInfo>` result (large lists use an extra binder), so the
  spike checks a >64 KiB tree.
- `status.windows[]` already carries `package` per window; add `process` (which guest process owns
  it) so an agent can see foreign vs own.

### 6.3 G3: one service, said out loud (Q3-A)

`status` gains `bound_services` and `not_bound: [{component, reason: "single-service limit"}]` for
every enabled service beyond the first. No state refactor in this plan.

### 6.4 G4: delivery diagnostics (`misc.rs`, module ops)

`list_events` rows gain `delivered: true|false` and `dropped_by: "event_types"|"package_names"|
"no_capability"|"not_bound"|"queue_full"`; `status` adds per-type delivered/dropped counters.
`windows[]` rows gain `touchable`, `focusable`, `flags` (so an agent can see why a tap went through
an overlay) and `process`. These are the only new controls; the surface stays
`acos_service_ctl` and `assert_windows` (Q4-A).

### 6.5 G5: docs

Rewrite the module header and manifest summary (`modules/accessibility.rs`), fix the
`global_action` op text to say it always refuses with a reason, regenerate `docs/MODULES.md`, add
an "Accessibility services and overlays" section to `docs/AGENT_GUIDE.md` (enable, windows, events,
screenshots, what is refused), update `docs/explorer/explorer.html` and the ADR-0029 line in
`docs/internals/decisions.md`.

### 6.6 Layering and input: what changes

Nothing in `acos-wm` unless OV6 finds a bug. Layer 31 and the token rule are pinned by tests.
`FLAG_WATCH_OUTSIDE_TOUCH` stays out unless a fixture or RefApp needs it (then it is a separate,
documented addition to the touch rule).

## 7. Agent controls and honest failures

Agent flow (scenario syntax; the same ops work through `acos_service_ctl {"module":
"accessibility", "op": "status"}` and `acos_services` attach/detach):

```
services: [{id: accessibility, profile: real, config: {enable: []}}]     # attached, nothing enabled
service_ctl accessibility enable {"services": ["pkg/.Service"]}             # Settings switch
service_ctl accessibility status                                            # service_bound, windows[], screenshots
assert_windows: {order: [...accessibility_overlay], types: [...]}
tap / swipe on the overlay                                                  # routed by point
service_ctl accessibility list_events {"limit": 20}                         # delivered/dropped (G4)
```

| Situation | Answer (existing behaviour unless marked new) |
|---|---|
| Module not attached, app asks for accessibility | `AccessibilityManager.isEnabled()` false; the `accessibility` service name answers the unattached tombstone (`module.rs` "not attached" path; the control-op wording is confirmed in OV1); overlay add without a token is `BadTokenException` |
| Overlay added with no / wrong token | `ADD_BAD_APP_TOKEN` -> `BadTokenException` (pinned) |
| Service lacks `canRetrieveWindowContent` / interactive-windows flag | `getWindows` empty, node reads null, reason in `status.unsupported` (pinned by `moda11y6_gate`) |
| Inspected window has no registered interaction connection | "no result" to the service (never a made-up node), window id listed in `status.unsupported` |
| Screenshot of a `FLAG_SECURE` window or too soon after the last one | AOSP error codes 3/4 or secure refusal, never a blank success |
| `performGlobalAction` HOME/RECENTS/NOTIFICATIONS/other | `ModuleRejected` naming the missing system app (unchanged) |
| Second enabled service | listed under `not_bound` with `single-service limit` (new) |
| Event not wanted by the service | counted `dropped_by`, not delivered (new) |
| Event parcel too large or malformed | (new) dropped, counted, reported; the app is not failed |
| Display other than 0 | structured refusal (single display session; the screenshot path already checks `display_id`) |

A scenario never gets a `pass` for an overlay behaviour the module did not execute: every scripted
or synthesised piece is labelled in the verdict (Q2-C if ever chosen).

## 8. Cost

| Item | When `off` (default) | When attached |
|---|---|---|
| Boot / launch | 0 (hot module, not in the launch path) | manifest budget 10 ms, 2 MiB in the Session Controller |
| Guest process | none | the service runs in its app's **existing** process (RefApp: same process); a service with `android:process` or in another package costs one lazy guest process (~23-37 MiB, see overview) only in that session |
| Per event | none: `isEnabled()` false, apps send nothing | one binder oneway per app event, filtered on the host first; coalesced by `notificationTimeout`; bounded queue |
| CPU idle | none | no timers except the existing gesture pacing deadline while a stroke runs |
| `acos-wm` | layer table already compiled in; no per-session work | overlay windows are ordinary layer-stack entries |

Acceptance: `module_kit` conformance (detach leaves no registrations, threads, fds), a before/after
launch bench with the module `off` equal to main (pooled trimmed mean per ADR-0028), and a release
metrics line in `results/metrics/` with the attach cost measured, not assumed.

## 9. Test plan

### 9.1 Fixtures (framework-only, built by `tools/build/build-apps.sh`, no RefApp code)

- Keep `a11y-probe` (one-process regression, already green).
- New **`a11y-bubble`**: an `AccessibilityService` (capabilities: window content, interactive
  windows, screenshot; events window-state + notification-state + content-changed) that adds a
  small draggable **bubble** (`TYPE_ACCESSIBILITY_OVERLAY`, not focusable, not touch-modal) and a
  full-screen **sheet**. A bubble tap logs `ACOSOVL read pkg=<p> texts=[...] windows=N` using
  `getWindows` -> `root` -> text, skipping its own package, and requests a screenshot. A hidden
  "add from activity context" button tries the add **without** the token (negative).
  `onAccessibilityEvent` logs `ACOSOVL event type=.. pkg=.. cls=..`.
- New **`a11y-target`**: the inspected app, own package and process. Activities: labelled text
  (`texts: hello-target`), a password field, a `FLAG_SECURE` activity, a button that posts a
  notification (with `system.notifications` attached), a second activity to trigger window-state
  events.
- Both are small; the target is launched as the primary app and the bubble as `extra_apks`, so the
  service is **not** in the launched app and the bind must spawn it (G2).

### 9.2 Positive scenarios (`scenarios/`)

1. `a11y-overlay-basic`: enable via `service_ctl`, overlay on stack above the app
   (`assert_windows`), content visible in the tree, tap on the bubble reaches the service
   (`assert_log`), tap **outside** the bubble reaches the target (touch-through).
2. `a11y-overlay-foreign-read`: bubble tap reads `hello-target` from the **other package's**
   window (G2); `status.windows[]` shows two processes; password field text absent.
3. `a11y-overlay-events`: opening the second activity yields `onAccessibilityEvent` with
   `TYPE_WINDOW_STATE_CHANGED`, package and class of the target (G1); posting a notification yields
   `TYPE_NOTIFICATION_STATE_CHANGED` with the `Notification` payload.
4. `a11y-overlay-drag`: host `swipe` starting on the bubble pins to it and moves it (`from`/`to`
   on the overlay; resolves G6).
5. `a11y-overlay-screenshot`: screenshot taken over a target, size equals the display, secure
   activity refused.
6. `a11y-overlay-unbind`: `disable` removes the overlay windows and the stack returns to the app only.

### 9.3 Negative scenarios (`scenarios/negative/`, `expectation: fail`, must never pass)

| File | Asserts the false thing | Must fail because |
|---|---|---|
| `a11y-overlay-no-token` | "add overlay from the activity context succeeded" | `BadTokenException` / `ADD_BAD_APP_TOKEN` |
| `a11y-overlay-module-off` | an accessibility overlay window exists | module not attached, nothing binds |
| `a11y-overlay-no-capability` | the service read `hello-target` | service config without `canRetrieveWindowContent` |
| `a11y-overlay-wrong-text` | the service read `bye-target` | the target shows `hello-target` |
| `a11y-overlay-event-filtered` | the service got `TYPE_WINDOW_STATE_CHANGED` | its `eventTypes` excludes it (variant APK config) |
| `a11y-overlay-secure-shot` | the screenshot of the secure activity shows its content | refused / failure code |
| `a11y-overlay-second-service` | both enabled services are bound | `not_bound` reports the single-service limit |
| `a11y-overlay-touch-consumed` | a tap outside the bubble was consumed by the overlay | it reached the target |

Unit and wire tests sit beside the code: event filter table (every AOSP filter branch),
`connectionId` patching on a captured parcel (as `tests/a11ynative.rs` does), spawn-on-bind
deliveries, cross-process relay with a large tree, `status` field shape, `module_kit` detach.

### 9.4 Optional RefApp run (do not run in the spec task)

The cached APK `.cache/refapp/refapp-dev-f344272-x86_64-release-unsigned.apk` is pinned by the
existing scenarios and is older than the current `dev` tip. To refresh without touching
`~/Projects/refapp` (procedure of `results/refapp/G1.md` §1.2): `git clone --branch dev
--single-branch /home/user/Projects/refapp .cache/refapp/src-<sha>` (a clone reads the source, never
writes it), `npm ci`, copy the gitignored assets **from** the read-only tree into the clone, set the
daemon heap in the clone's `gradle.properties` only, then
`tools/guarded.sh --mem 12G --time 1500 -- ./gradlew assembleRelease -PreactNativeArchitectures=x86_64
--max-workers=4 --no-daemon`. New RefApp scenarios, kept thin: `refapp-bubble-drag` (host `swipe`
from the bubble to the remove target, assert the bubble leaves) and
`refapp-bubble-foreground` (RefApp as `extra_apks` service app, `a11y-target` in front, assert
`RefAppA11y` log lines "Accessibility pass: N text nodes" and the foreground-change dismissal).
Both depend on OV3/OV4 and on OV1 confirming that a `launch` step can name an activity of a
non-primary package; if it cannot, the foreground scenario is blocked, not faked.

## 10. Open questions for the owner (architecture only)

**Owner decisions (2026-12-07):** Q1 A (real second app process; the OV3 spike decides, fallback B with a documented limit), Q2 A (relay real app events plus module-built notification events; no scripted emit), Q3 A (one bound service, extras reported `not_bound`), Q4 A (reuse `acos_service_ctl` and `assert_windows`, extend `status`/`list_events`).

**Q1. How is "the other app being inspected" modelled?**
- A) **A real second package/process in the session** (`extra_apks`, service spawned by the bind).
  Pros: real `AccessibilityNodeInfo` from a real `ViewRootImpl`, AOSP-faithful, exactly the RefApp
  situation, no new fake. Cons: depends on cross-process callback forwarding that no a11y test has
  exercised; one extra guest process (~23-37 MiB) in those sessions only.
- B) Same package only (today). Pros: nothing to build. Cons: "reads text from the foreground app"
  is never really exercised; RefApp treats own windows as non-obscuring.
- C) Host-synthesised node trees from ACOS's own UI tree for foreign windows. Pros: no second
  process. Cons: not what an app's accessibility stack returns (known parity gaps,
  `docs/PARITY.md`); a fake. Rejected.
- **Recommendation: A**, with the OV3 spike deciding; fall back to B + a documented limit if the
  peer cannot forward the callbacks.

**Q2. Where do accessibility events come from?**
- A) **Relay the real events apps send**, filtered on the host, plus system-originated ones the
  owning module builds (notifications). Pros: real payloads (package, class, `isFullScreen`,
  `Notification`), nothing invented. Cons: needs `connectionId` patching on an opaque parcel.
- B) Host-synthesised events only (from window changes and notifications). Pros: deterministic,
  small. Cons: misses everything the app emits; fabricated payloads.
- C) A plus a labelled scripted `emit_event` control op for events ACOS cannot originate (a "call
  window", an alarm). Pros: lets agents test interruption handling. Cons: a scripted pass; needs a
  verdict label; easy to abuse.
- **Recommendation: A now; C only if the owner wants interruption flows tested.**

**Q3. How many accessibility services at once?**
- A) One bound service, extras reported as `not_bound` (this plan). Pros: no refactor; honest.
  Cons: cannot test two services together (for example a screen reader plus RefApp).
- B) N services: `bound_service` becomes a map, each with its own token, connection id,
  capabilities and event fan-out. Pros: AOSP behaviour. Cons: a state refactor across
  `misc.rs`/`a11y_bind.rs` (size M on its own) with no current need.
- **Recommendation: A**, revisit when a real flow needs two.

**Q4. Agent control surface.**
- A) Reuse `acos_service_ctl` and `assert_windows`; extend `status`/`list_events` fields.
  Pros: no schema change, no new docs test surface. Cons: overlay listing is a view of `status`.
- B) A first-class `acos_overlays` tool / `acos overlays` CLI. Pros: discoverable. Cons: closed
  schema, MCP docs regeneration, a second way to read the same state.
- C) New scenario steps (`assert_overlay`). Pros: terse scenarios. Cons: protocol schema growth
  for what `assert_windows` + `assert_visible` already say.
- **Recommendation: A.**

## 11. Slices (each at most about 60 minutes of agent work) and size

| Slice | Content | Done when |
|---|---|---|
| OV0 | Docs (G5): module header/summary, `global_action` text, regenerate `MODULES.md`, `AGENT_GUIDE` section, ADR line | `cargo test -p acos-mcp --test docs --test guide --test documentation_args`, `cargo test -p acos-services --test modules_doc` |
| OV1 | Re-measure on main: run `refapp-bubble-overlay`, `a11y-probe`; confirm whether a `launch` step can start a non-primary package's activity; measure the 2.5 s input wait; record in `results/handoff/OV1/REPORT.md` | numbers recorded; G6 items classified |
| OV2 | Fixtures `a11y-bubble`, `a11y-target`, `build-apps.sh` entries | both APKs build; fixtures run standalone |
| OV3 | Spike then fix: service spawn on bind (`plan_bind` reuses the lazy-spawn path) and cross-process node relay incl. a large tree | scenario 2 passes; negative `no-capability` fails |
| OV4 | G1 event relay: parcel retention, host filter, `connectionId` patch, `onAccessibilityEvent` delivery | scenario 3 (window-state half) passes; `event-filtered` negative fails |
| OV5 | System-originated `TYPE_NOTIFICATION_STATE_CHANGED` from `system.notifications` | scenario 3 (notification half) passes |
| OV6 | G4 diagnostics + G3 `not_bound` + `windows[]` fields | fields in `status`/`list_events`; `second-service` negative fails |
| OV7 | Touch edge cases: touch-through, drag from the overlay, remove the input wait if OV1 finds a bug | scenarios 1 and 4, `touch-consumed` negative |
| OV8 | Screenshot/secure/unbind scenarios and remaining negatives | scenarios 5-6; all 8 negatives fail |
| OV9 | RefApp scenarios (section 9.4) on a refreshed APK, only if OV3/OV4 are green | recorded in `results/handoff/OV9/REPORT.md` |
| OV10 | Metrics line, `explorer.html`, decisions, roadmap entry | `results/metrics/` row; explorer refs verified |

Dependencies: OV3 needs OV2; OV4/OV5 need OV2; OV7-OV9 need OV3+OV4. **Size: M** (about 11
slices, OV3 the only uncertain one); **L** if OV3 requires binder-peer changes.

## 12. Risks (honest list)

1. **Cross-process callback forwarding** (OV3). The a11y relay assumes callback and connection can be
   in different processes; the peer forwards "foreign nodes" (MPROC3) but oneway results with large
   `ParceledListSlice` payloads were never exercised. Biggest schedule risk.
2. **Event parcel patching.** `connectionId` and other system-set fields sit in an opaque parcel
   whose layout is the image's, not the source's. Mitigated by capturing a real parcel first (the
   `a11ynative` method) and copying every unknown byte.
3. **Timing flakes.** RefApp's bubble hides and re-shows during a lookup (1 in 20 tap steps missed the
   transient before `expect_change: false`); the "overlay takes input a moment later" wait is
   unexplained. Both are measured in OV1 before scenarios depend on them.
4. **Guest-only walls already known**: a HARDWARE bitmap drawn into a `View` is unsupported
   (`docs/AGENT_GUIDE.md`), so any service that does that fails honestly; GL readback works.
5. **RefApp drift.** The cached APK is older than `dev`; refreshed builds need models and assets that
   are gitignored and copied from the read-only tree. The word sheet needs OCR output and a second
   tap and is not claimed here.
6. **Consent is bypassed.** `enable` is a settings write, as `adb shell settings put` would be, not
   the Settings consent screen; verdict text must say so. The capability prompt covers the app's
   own "open Accessibility settings" path.
7. **IME vs overlay layering.** Layer 13 (IME) is below 31, yet RefApp's focusable lookup sheet needs
   the keyboard. `tests/ime_wire.rs` pins the focus rule; the visual stacking of keyboard over the
   sheet is not verified.
8. **No obscured-touch policy** in `acos-wm`. AOSP exempts accessibility overlays, so behaviour
   matches for them; other overlay types are out of scope.
9. **Roadmap prevalence is a judgement**: "~3-5% of apps" is the roadmap's estimate, not measured;
   the value here is RefApp plus any screen-reading or assistive-overlay app.
10. **Doc/test coupling**: this file is scanned by `documentation_args.rs`; any `acos_*` call
    example must use accepted top-level arguments.

## 13. Repro and verification (local only)

- Existing evidence: `scenarios/refapp-bubble-overlay.yaml`, `scenarios/a11y-probe.yaml` under
  `tools/art-runtime/run-exclusive.sh` + `tools/guarded.sh --mem 10G --time 700` (see
  `results/handoff/REFAPPBOOT2/README.md` §6 for the exact command).
- After editing this doc: `cargo test -p acos-mcp --test documentation_args`,
  `tools/verify/check-layout.sh`.

## 14. As built (deviations from this plan, measured)

- **OV3 spike: cross-process callbacks work on the existing peer.** A service in package A
  (`extra_apks`, its process started by the bind alone) reads package B's windows: window list, a
  601-node tree walked node by node, a 100-node text search (about 52 KiB in one reply) and the
  screenshot. No peer or driver change was needed; the work was the spawn request on bind
  (`ProcessSpawnRequest` with reason `bindService`, drained also on control and idle turns of the
  serve loop), the retry at `attachApplication`, and reading the service's
  `<accessibility-service>` block from **its own** APK (it read the primary's before).
- **Transport limit, lifted (follow-up):** the guest binder driver (`E3G_MAX_FRAME`) and the peer
  (`MAX_FRAME`) refused a transaction above 256 KiB, so a text search matching 600 nodes (one 315
  KiB list) was lost and the service timed out. Transactions now go up to Android's buffer
  (`BINDER_VM_SIZE` less bookkeeping, `MAX_TXN`/`E3G_MAX_TXN`, half of it one-way) and the socket
  carries them as fragments of at most 128 KiB, so the limit does not depend on the host's
  `net.core.wmem_max` (208 KiB stock): the first message keeps the header with the total sizes and
  `F_FRAG` in its type, continuations are `F_FRAG_NEXT`, one send lock keeps a frame's fragments
  together, descriptors ride on the first. A transaction over the limit is `BR_FAILED_REPLY` (a
  failed one-way or sync call, a failure status to the caller of a too-large reply), which libbinder
  turns into `TransactionTooLargeException` for a parcel over 200 KiB. The 600-row search now
  returns all 600 rows (`a11y-overlay-large-tree`); a 2 MiB `startActivity` extra fails with
  `RuntimeException` caused by `TransactionTooLargeException` and the app survives
  (`a11y-overlay-too-large`, negative `a11y-overlay-oversized-reply`).
- **Events:** the old decoder read the `writeTypedObject` presence marker as the event type. The
  real event bytes are now kept (up to 64 KiB, no binder objects), filtered with AOSP's
  `wantsEventLocked` and delivered with the connection id patched; a service without
  `canRetrieveWindowContent` gets the source cleared. `notificationTimeout` coalescing is not
  modelled. `TYPE_NOTIFICATION_STATE_CHANGED` is built by `system.notifications` from the real
  `Notification` payload.
- **Observation:** the UI tree and `assert_windows` come from the foreground process's probe, so a
  service process's overlay is not in them; scenarios read `status.windows[]` (host truth, with
  `process`, `flags`, `touchable`, `focusable`) and use `settle: content` for taps and swipes on such
  an overlay (strict settle waits for a draw in the foreground process).
- **Input (G6):** `MotionEvent.getRawX/getRawY` were window-local; they are display coordinates now
  (the window transform keeps the local point). A handler that relayouts on every `MOVE` makes the
  guest batch the stream and keeps only the first sample's position (the pointer axes read as
  zero in this image, the position rides in the transform); the fixture moves its window on `UP`.
  The "overlay takes input a moment later" wait (`wait: 2500` in the RefApp scenario) is not
  needed for a service process's overlay: three runs tapped the bubble right after its
  `bubble_added` log line and the tap reached it every time (a measurement of this fixture, not a
  proof for RefApp's in-process bubble).
- **Rejected overlay add (follow-up, fixed):** the `addToDisplay` failure codes were positive
  (`ADD_BAD_APP_TOKEN = 1`, ...). `WindowManagerGlobal`'s are negative and `ViewRootImpl.setView`
  throws on `res < ADD_OKAY`, so the app read `1` as success with a flag bit, built an input
  receiver on an uninitialised channel and died with a `NullPointerException` on the next
  traversal. The codes are `WindowManagerGlobal`'s now; the app gets `BadTokenException`, may catch
  it, and keeps running (`a11y-overlay-bad-token`, negative `a11y-overlay-no-token`).
- **OV9:** with PR #45 merged locally (not pushed) `refapp-bubble-overlay` (28 steps), `refapp-word-lookup`
  (64) and `a11y-probe` (15) pass on this branch's build against the cached RefApp APK. The plan's new
  RefApp scenarios (`refapp-bubble-drag`, `refapp-bubble-foreground`) are not written: they need a refreshed
  APK.
- **Review round (Neon):** events whose `mText` holds `String` or null entries are parsed (`VAL_STRING`,
  `VAL_NULL`), a parcel cut inside the source ids is refused instead of panicking, a service without
  window-content access gets the source and the connection id cleared, and the record `mSealed`
  word is set with the event's (an unsealed record made `getSource()` throw `IllegalStateException`
  in the service). Process death unbinds the service (`A11yState::process_died`, dropping the
  connection node without releasing the shared reference ledger). Fragment reassembly rejects empty,
  stray and over-long continuations, closes received descriptors on every error, turns a mid-frame
  timeout into a closed connection, bounds one-way frames at half the buffer and truncated messages;
  the driver does the same and fails an oversized `BC_REPLY_SG`. Pixel claims use `assert_region`
  with a pixel hash (no new tool): the bubble's colour at its position in `a11y-overlay-basic`, and at
  the new position (and gone from the old one) in `a11y-overlay-drag`. `isAccessibilityTool` stays
  unparsed (documented).

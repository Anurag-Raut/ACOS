# v0.6.1 Plan — On-Demand Capability Prompts & Hot-Attachable Settings

## Problem Statement

When a user or agent tests a real Android app (e.g., RefApp) on Raydo with default modules (`off` per ADR-0029):

1. **Missing opt-in capabilities look like dead buttons:** Tapping `"Open settings"` (sending `android.settings.ACCESSIBILITY_SETTINGS`) silently fails (`START_NOT_FOUND = -91` → `ActivityNotFoundException`, often swallowed by the app) when `system.settings` / `accessibility` are `off`. Even with `system.settings:real`, `com.android.settings` previously only handled `SETTINGS`, `WIFI_SETTINGS`, and `APPLICATION_DETAILS_SETTINGS` — not `ACCESSIBILITY_SETTINGS`.
2. **Captured external intents give no interactive feedback:** Tapping `"Install AnkiDroid"` fires `ACTION_VIEW` for `https://play.google.com/store/apps/details?id=com.ichi2.anki`, which [`intents.rs`](../crates/raydo-services/src/intents.rs) captures cleanly for headless agents, but in `raydo view` nothing appears on screen.

## Metric & Honesty Invariants

- **0 ms boot / 0 MiB RAM overhead when `off`:** All optional modules remain `off` by default, except launch auto-attach of `system.permissions` (`real`) when the APK manifest declares a dangerous permission, `webview` (`real`) when the APK needs it, and `accessibility` (`real`, `introspection: true`) for a Flutter APK bundling `lib/x86_64/libflutter.so` (ADR-0029 amendment 2026-12-16). Capability prompts only allocate on error/capture paths.
- **Zero false passes:** Apart from that launch auto-attach (recorded as `auto` in `modules[]`), prompts never auto-attach a module. Every other enable action is an explicit human click in `raydo view` or an explicit agent call (`raydo_services`), recorded honestly in `modules[]`; an explicit `off` always wins.
- **Screenshot & UI-tree purity:** Interactive human popups live strictly in the host `raydo view` web UI chrome — never injected into the Android window stack.
- **No Play Store / browser bloat:** External store links stay honestly captured with a clear notice (`--extra-apk` for multi-app testing).

## Architecture (3 Steps)

### Step 1 — Unified `CapabilityPrompt` Broker (`raydo-services`, `raydo-art`, `raydo-cli`, `raydo-mcp`)
- Add [`crates/raydo-services/src/capability_prompts.rs`](../crates/raydo-services/src/capability_prompts.rs) owned by `ServiceHost` and shared with `AmsState` / `AtmsState`.
- Emit bounded, structured `CapabilityPrompt` records (`seq`, `utc_ms`, `trigger`, `request`, `title`, `message`, `options[]`) from three host-side paths:
  1. `intent_not_found`: `android.settings.*` actions supported by `com.android.settings` when `system.settings` is not attached (preserving the original `IntentFacts` in a bounded replay buffer so `replay_intent` can re-fire it after attach).
  2. `service_tombstone`: unattached binder service lookups hitting `TOMBSTONES` (naming the module and its `AttachMode`).
  3. `intent_captured`: unmatched `ACTION_VIEW` / `ACTION_SEND` / `ACTION_PICK` / `ACTION_GET_CONTENT` intents captured by `IntentState`, with dedicated store-link detection (`play.google.com/store/apps/details?id=<pkg>` and `market://details?id=<pkg>`).
  4. `gms_probed` (info only, `docs/PLAY_SERVICES_PLAN.md` S3): the app probed `com.google.android.gms`, `com.android.vending` or `com.google.android.gsf` (package lookups, service/receiver queries, `bindService`/`startService`, a GMS content-provider authority) and Raydo answered "absent" as a phone without GMS would. One prompt per session; the counters live in `CapabilityPromptState::gms_probes()` and surface as `gms_probed` in `services` `list`/`status` and in `verdict.json`.
- **Agent surfacing:**
  - Actions (`tap`, `key`, `type_text`, `swipe`) snapshot the prompt cursor before dispatch and attach `"capability_prompts": [...]` to the reply **only when non-empty** (0 extra tokens on normal actions).
  - `{"cmd": "services", "op": "list" | "status"}` includes `"capability_prompts"` when non-empty; new `{"cmd": "services", "op": "replay_intent", "intent_id": N}` replays a saved intent after the agent/user attaches `system.settings`.
- **Live view event stream:**
  - `raydo-art` pushes new `CapabilityPrompt`s into `LiveViewHandle` (`{"kind": "capability_prompt", "prompt": ...}`). With 0 subscribers, `LiveViewHandle::push_event` is a single atomic load (0 cost).

### Step 2 — `ACTION_ACCESSIBILITY_SETTINGS` Toggle + Hot-Attach `system.settings`
- Extend [`fixtures/apps/settings/`](../fixtures/apps/settings):
  - Declare `android.settings.ACCESSIBILITY_SETTINGS`, `android.settings.APP_NOTIFICATION_SETTINGS`, and `android.settings.action.MANAGE_OVERLAY_PERMISSION` (with and without `package:` scheme) in `AndroidManifest.xml`, plus `WRITE_SECURE_SETTINGS`.
  - In `SettingsActivity.java`, when opened for `ACTION_ACCESSIBILITY_SETTINGS`, list services from `AccessibilityManager.getInstalledAccessibilityServiceList()` with native `Switch` toggles that write `Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES` and `Settings.Secure.ACCESSIBILITY_ENABLED`.
  - Reuses Raydo's existing [`ServiceHost::take_accessibility_deliveries`](../crates/raydo-services/src/host.rs) + [`a11y_bind.rs`](../crates/raydo-services/src/a11y_bind.rs) settings observer to bind/unbind the real `AccessibilityService` live with no new host service.
- Upgrade `system.settings` from `AttachMode::AtLaunch` → `AttachMode::Hot`:
  - `SettingsModule` remains zero-cost when `off` and lazily spawned by `SecondaryPool` when `real`.
  - On live `attach` (`system.settings:real`), `raydo-art` stages `settings.apk` into the session's run dir, installs it into `PMS` + `ATMS` (`ManifestDb`), and registers its `SecondarySpec` in `SecondaryPool` — zero restart of the primary app.
  - On live `detach`, `raydo-art` stops any running `com.android.settings` secondary process and removes its package/manifest entries from `PMS` + `ATMS`, restoring honest `START_NOT_FOUND`.

### Step 3 — `raydo view` Interactive Popup & `panel_capability` Route
- Add `panel_capability` to [`crates/raydo-cli/src/engine/serve.rs`](../crates/raydo-cli/src/engine/serve.rs) and `InputCommand::CapabilityAction` to [`crates/raydo-cli/src/view/hub.rs`](../crates/raydo-cli/src/view/hub.rs) (strictly disabled on watch-only verify sessions):
  - Executes the user's chosen option: hot-attach module(s), optional control op (e.g. `accessibility.enable`), and optional `replay_intent`.
- Update [`crates/raydo-cli/src/view/page.rs`](../crates/raydo-cli/src/view/page.rs):
  - Render a dismissible floating card over the viewer chrome when `capability_prompt` arrives (and log it in the activity feed).
  - Clicking an action button invokes `{"t": "capability", ...}` over the input WebSocket and clears the card on completion.

# DARK-THEME (v0.8.0 D5): dark theme on ART

Branch: `v080/dark-theme`, based on `origin/release/0.8.0`.

## Summary

| Item | Result |
|---|---|
| `UiModeManager` night state (`get/setNightMode`, `setNightModeActivated`, invalid mode -> `IllegalArgumentException`) | implemented; WMS + `client_transaction` config propagation |
| Launch-time theme (`acos_launch {theme}`, `acos launch --theme`, scenario top-level `theme: dark`) | implemented; dark `-night` resources from the first frame |
| Live theme (`set_theme` scenario step, `acos_service_ctl {module:"ui", op:"set_theme"}`) | implemented through the `ActivityThread` configuration path: `configChanges="uiMode"` gets `onConfigurationChanged`; others relaunch via `ActivityRelaunchItem` with state preserved |
| Secondary-process refusal | same as `rotate` (`UNSUPPORTED_ANDROID_API`); no delivery to a foreground secondary process |
| WebView CSS `prefers-color-scheme` | **not applied**: host Chromium broker has no theme channel; explicit `webview_css_color_scheme: "unchanged"` + `fidelity_note` returned when `webview` is attached; documented |
| Positive scenario / configChanges fixture / negative twin | all passed (negative fails with `ASSERTION_FAILED` as pinned) |
| RefApp dark verification | dark system launches Settings dark once RefApp Appearance is set to `System`; live light/dark switch repaints RefApp via `onConfigurationChanged` |
| Regression scenarios (`rot1-rotate`, `counter`, `a11y-probe`, `multiwindow-split`, `theme-backstack`) | all pass |
| Review fixes: zygote reset theme, scenario `service_ctl` ui, secondary shared theme, multiwindow override preservation, no-op set_theme, rollback, verify rust-vm/WebView note, back-stack activities, docs | all fixed and verified (details below) |
| Docs/tests/layout | docs/AGENT_GUIDE, docs/AGENT_API, generated schema, docs/MCP table, docs/MODULES check, doc tests, check-layout pass |

## Implementation

* **Services/configuration**: `UiModeState` now stores `nightMode` (`MODE_NIGHT_NO=1`, `MODE_NIGHT_YES=2`) and answers `getNightMode`, `setNightMode` (and image variants), `setNightModeActivated`, `setNightModeActivatedForCustomMode`, `getNightModeCustomType`, `getAttentionModeThemeOverlay`, `getContrast`; auto/custom schedules remain unsupported, unknown modes raise Android `IllegalArgumentException` (`EX_ILLEGAL_ARGUMENT`). `setNightMode` also updates the live WMS `ui_mode`. `process_configuration_with_ui_mode` (and `AtmsState`'s shared `uimode`) writes `UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES/NO` into the ClientTransaction `Configuration`; `UiModeManager` and WMS initial state are seeded from launch opts.
* **Host WMS**: `WindowManager.ui_mode` defaults to light (`0x11`), is updated by launch/theme, and flows into `reference_merged_configuration_with_ui_mode` / `merged_configuration_for_task_with_ui_mode` for every relayout reply.
* **Guest launch & live change**: `LaunchMain.displayConfiguration()` reads `ACOSLAUNCH_THEME`; `THEME dark|light` on the guest control pipe updates `Configuration.uiMode`, calls `ActivityThread.handleConfigurationChanged`, and either delivers `handleActivityConfigurationChanged` or `ActivityRelaunchItem` based on `ActivityInfo.getRealConfigChanged()` (`CONFIG_UI_MODE`). Relayout + fresh probe sample backs the reply. Theme is passed to secondary guest processes too.
* **End-to-end wiring**:
  * scenario `set_theme` -> `EngineBackend::configure` -> `ArtSession::set_theme`; ART `environment` capability enabled (other `EnvironmentChange` steps still return `UNSUPPORTED_BACKEND`); scenario top-level `theme` forwarded to session startup.
  * `acos_launch {theme:"light"|"dark"}` and `acos launch --theme` are launch-time; `theme` is echoed in launch/status replies.
  * live control uses the existing `acos_service_ctl` shape: `module: "ui"`, `op: "set_theme"`, `args: {"theme":"dark"|"light"}` (also CLI `acos session ctl --module ui --op set_theme --args '{"theme":"dark"}'`). This was chosen over a new `acos_action` kind because the service-control channel already has open op/args schema, works through MCP, CLI and scenario `service_ctl`, and needed no new tool descriptor.
  * `UiModeManager.getNightMode()` reads back the same state; fixture verifies dark launch reports `mode=2` and light `mode=1`.
* **Fixtures**: `fixtures/apps/theme-probe` (light `#FFFFFF` / night `#101820` colors, count state, logs `AcosTheme`) and `fixtures/apps/theme-config-probe` (same colors, `android:configChanges="uiMode"`, logs `onConfigurationChanged`).

### Review follow-up fixes

* **Zygote reset keeps the live theme**: when `self.theme` differs from the keeper binding key's theme, reset builds the new `ZygoteStart` with `key.theme = self.theme` and `reuse_tag = None`, so a fresh keeper is keyed to the new theme instead of reusing the stale launch-light child. Verified with `ACOS_ART_ZYGOTE=on` + a freshly built zygote guest dex: launch light, `set_theme` dark, reset, dark pixels persisted after reset (two distinct zygote key directories, fresh child).
* **Scenario `service_ctl` for `ui`**: `ArtSession::service_op` now intercepts `{op: "ctl", id: "ui"}` and shares the `ui_ctl` helper with `ArtSession::ctl`; scenario validation accepts the session-owned `ui` `set_theme` control. New `scenarios/theme-service-ctl.yaml` passes.
* **Secondary process theme**: `secondary.shared.theme` is updated on a successful live theme change so lazily spawned secondary processes inherit the current theme.
* **Multiwindow preservation**: `LaunchMain.applyTheme` clones the existing `ActivityClientRecord.overrideConfig` (and sets its `uiMode` to the target) for both the relaunch `MergedConfiguration` and `handleActivityConfigurationChanged`, instead of replacing it with an empty `Configuration`. New `scenarios/theme-multiwindow-split.yaml` enters a top-half split, calls `set_theme`, and asserts the bounds/dp configuration are kept.
* **No-op `set_theme`**: `applyTheme` compares the existing night bits first; when unchanged it posts `finishTheme` immediately with `via=noop` and no relaunch (verified: one `onCreate` and `ACOSLAUNCH MARK theme ... via=noop`).
* **Rollback**: a timeout/failed guest theme reply restores `live.wms.wm.ui_mode` and `live.uimode` (`night_mode`, `custom_night_mode_type`) to their pre-request values and reports `rolled_back: true` on the timeout.
* **`verify` honesty**: `--engine rust-vm` now rejects any explicit scenario `theme` (light or dark), not only dark; `verify::annotate` adds `webview_css_color_scheme: "unchanged"` and `fidelity_note` when `webview` is attached and dark was requested at launch or through `set_theme`/`service_ctl`.
* **Back stack**: live theme updates every non-finishing `mActivities` record. Activities handling `uiMode` get `handleActivityConfigurationChanged` with their preserved override config; others are relaunched per token, with background records left at created state (no forced resume/focus change) and the current token resumed. New `scenarios/theme-backstack.yaml` opens a second activity, switches dark, verifies both activities recreated with saved state, and returns to the first activity with its message restored.
* **Nit fixes**: secondary-process error string has the missing `\` continuation; docs note that Binder `UiModeManager.setNightMode()` updates manager/WMS state but live activity delivery goes through `set_theme` / `acos_service_ctl` (`module: "ui"`).

## Tests and verification

| Check | Result |
|---|---|
| `cargo test -p acos-wm` (incl. dark ui_mode config test) | pass |
| `cargo test -p acos-services --test ui_mode` (4 tests: round-trip, invalid mode, WMS sync, config uiMode propagation) | pass |
| `cargo test -p acos-services --test client_transaction` (10 tests incl. dark ATMS launch config) | pass |
| `cargo test -p acos-services --lib` (with fixture APKs) | 440 pass |
| `cargo test -p acos-art --lib` | 271 pass, 1 ignored |
| `cargo test -p acos-cli --bin acos` | 347 pass |
| `cargo test -p acos-mcp --lib` | 103 pass |
| `cargo test -p acos-services --lib` (post-merge rerun) | 440 pass |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args --test args` | pass |
| `cargo test -p acos-verify --lib` | 224 pass |
| `cargo test -p acos-runtime --test client_transaction_java` | pass |
| `cargo test -p acos-protocol` (with `ACOS_ALLOW_ART_SKIP=1` for missing fixtures; `UPDATE_SCHEMA=1` refreshed `schema/scenario.json`) | pass (incl. every checked-in scenario parses/validates) |
| `cargo test -p acos-services --test modules_doc` | pass |
| `scenarios/theme-dark-light.yaml` (dark launch pixels hash -> light live pixels hash + state preserved) | pass (14 steps) |
| `scenarios/theme-config-probe.yaml` (`configChanges="uiMode"`, `onConfigurationChanged` logged, colors updated) | pass (13 steps) |
| `scenarios/theme-service-ctl.yaml` (`service_ctl {module: ui, op: set_theme}` dark/light) | pass (11 steps) |
| `scenarios/negative/theme-dark-light-wrong.yaml` | expected `ASSERTION_FAILED` (hash mismatch after switch) |
| `scenarios/theme-multiwindow-split.yaml` (split, then live dark, bounds preserved) | pass (9 steps) |
| `scenarios/theme-backstack.yaml` (both activities recreated with saved state, back stack restored) | pass (13 steps) |
| No-op same-theme check (temp scenario, `.cache/theme-noop-probe.yaml`) | pass; only one `onCreate`, mark `via=noop` |
| Zygote reset theme check (`ACOS_ART_ZYGOTE=on` + rebuilt zygote dex, `.cache/theme-zygote-reset.yaml`) | pass; dark pixels after reset |
| `acos verify --engine rust-vm` with explicit `theme: dark` and `theme: light` | both `UNSUPPORTED_BACKEND` (`theme:<value> is an ART-engine setting`) |
| `acos verify` dark launch with `webview:real` attached (temp scenario) | pass; verdict carries `webview_css_color_scheme: "unchanged"` + `fidelity_note` |
| MCP `acos_launch {theme:"dark"}` + `acos_service_ctl {module:"ui",op:"set_theme"}` dark/light | pass (tree text changed `night=true mode=2` -> `night=false mode=1` -> dark) |
| MCP launch/live theme with `webview:real` attached | reply carries `webview_css_color_scheme:"unchanged"` + explicit `fidelity_note` |
| CLI `acos launch --engine art --theme dark` + `acos session ctl --module ui --op set_theme --args '{"theme":"light"}'` | pass |
| RefApp (`refapp-dev-f344272-x86_64-release-unsigned.apk`): dark launch, Appearance -> System, Settings screenshots (rerun after review fixes) | dark frames avg RGB ~(16,17,20), light ~(253,253,253); live switch dark -> light -> dark works without recreation (`configChanges="uiMode"`) |
| Regressions: `rot1-rotate`, `counter`, `a11y-probe`, `multiwindow-split` | all pass |

## RefApp note

RefApp ships with its app preference defaulting to **Light** (not System), so a fresh dark system launch alone keeps RefApp light until Appearance → Theme → System is selected. Once set to System, RefApp follows system `uiMode` dark/light and live `set_theme` switches it correctly through its existing `configChanges="uiMode"` path.

## Not done / limitations

* WebView CSS `prefers-color-scheme` is not changed (documented, explicit fidelity note returned); no broker protocol change was added.
* `MODE_NIGHT_AUTO` / `MODE_NIGHT_CUSTOM` schedules and `theme: system` are unsupported structured refusals (no twilight/bedtime controller).
* Zygote reset was verified with `ACOS_ART_ZYGOTE=on` using a rebuilt guest dex under `.cache/` (not committed); zygote is off by default.
* Rollback on a forced guest THEME timeout is implemented and covered by the state restore path, but no scenario forces a guest timeout in this task.

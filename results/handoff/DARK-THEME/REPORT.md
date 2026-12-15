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
| Regression scenarios (`rot1-rotate`, `counter`, `a11y-probe`, `multiwindow-split`) | all pass |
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

## Tests and verification

| Check | Result |
|---|---|
| `cargo test -p acos-wm` (incl. dark ui_mode config test) | pass |
| `cargo test -p acos-services --test ui_mode` (4 tests: round-trip, invalid mode, WMS sync, config uiMode propagation) | pass |
| `cargo test -p acos-services --test client_transaction` (10 tests incl. dark ATMS launch config) | pass |
| `cargo test -p acos-services --lib` (with fixture APKs) | 440 pass |
| `cargo test -p acos-art --lib` | 271 pass, 1 ignored |
| `cargo test -p acos-cli --bin acos` | 345 pass |
| `cargo test -p acos-mcp --lib` | 102 pass |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args --test args` | pass |
| `cargo test -p acos-verify --lib` | 224 pass |
| `cargo test -p acos-runtime --test client_transaction_java` | pass |
| `cargo test -p acos-protocol` (with `ACOS_ALLOW_ART_SKIP=1` for missing fixtures; `UPDATE_SCHEMA=1` refreshed `schema/scenario.json`) | pass |
| `cargo test -p acos-services --test modules_doc` | pass |
| `scenarios/theme-dark-light.yaml` (dark launch pixels hash -> light live pixels hash + state preserved) | pass (14 steps) |
| `scenarios/theme-config-probe.yaml` (`configChanges="uiMode"`, `onConfigurationChanged` logged, colors updated) | pass (13 steps) |
| `scenarios/negative/theme-dark-light-wrong.yaml` | expected `ASSERTION_FAILED` (hash mismatch after switch) |
| MCP `acos_launch {theme:"dark"}` + `acos_service_ctl {module:"ui",op:"set_theme"}` dark/light | pass (tree text changed `night=true mode=2` -> `night=false mode=1` -> dark) |
| MCP launch/live theme with `webview:real` attached | reply carries `webview_css_color_scheme:"unchanged"` + explicit `fidelity_note` |
| CLI `acos launch --engine art --theme dark` + `acos session ctl --module ui --op set_theme --args '{"theme":"light"}'` | pass |
| RefApp (`refapp-dev-f344272-x86_64-release-unsigned.apk`): dark launch, Appearance -> System, Settings screenshots | dark frames avg RGB ~(16,17,20), light ~(253,253,253); live switch dark -> light -> dark works without recreation (`configChanges="uiMode"`) |
| Regressions: `rot1-rotate`, `counter`, `a11y-probe`, `multiwindow-split` | pass |

## RefApp note

RefApp ships with its app preference defaulting to **Light** (not System), so a fresh dark system launch alone keeps RefApp light until Appearance → Theme → System is selected. Once set to System, RefApp follows system `uiMode` dark/light and live `set_theme` switches it correctly through its existing `configChanges="uiMode"` path.

## Not done / limitations

* WebView CSS `prefers-color-scheme` is not changed (documented, explicit fidelity note returned); no broker protocol change was added.
* `MODE_NIGHT_AUTO` / `MODE_NIGHT_CUSTOM` schedules and `theme: system` are unsupported structured refusals (no twilight/bedtime controller).
* `host_zygote` / zygote key paths carry `theme` in the key and `ACOSLAUNCH_THEME` in the keeper env, but were not exercised by a scenario in this task (zygote is off by default).

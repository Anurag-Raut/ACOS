# W-WIDGET: Home screen widgets (v0.11.0)

Branch: `v0110/widgets` (base `v0110/integration` at `2f9ff1a23`).

## Summary

| Item | Status | Evidence |
|---|---|---|
| Widget service records and provider lifecycle | works | `system.widgets` (`off`/`real`, `at-launch`) serves `IAppWidgetService` records, provider discovery, bind/unbind and lifecycle broadcasts |
| Launcher host and RemoteViews pixels/tree | works | guest `com.acos.launcher` `WidgetHostActivity` uses stock `AppWidgetHost`; launcher UI tree shows rendered widget nodes and refreshes on widget id changes |
| Agent controls | works | `state`/`list`, `providers`, `open`, `add(provider,size)`, `resize`, `update`, `remove`, `tap(id, viewId/text)`, `configure`, `pin`, `period`; unknown keys and invalid states return structured refusals |
| RemoteViews collections | works | `RemoteViewsService` factory rows and `RemoteCollectionItems` entries bind and render through the launcher host |
| `updatePeriodMillis` timer | works | `period` sets 300 ms scheduling (refresh count rises to 3) and `0` stops scheduling (`scheduled: 0`) |
| `requestPinAppWidget` and configure activity | works | agent `pin` and guest `requestPinAppWidget` bind widgets, render them, fire the callback sender, and run configure activities |
| Honest off/no-host state | works | `system.widgets` off keeps core `appwidget` empty queries and structured `UNSUPPORTED_ANDROID_API` refusals; no listening host makes `isRequestPinAppWidgetSupported` and `requestPinAppWidget` return false |
| Real app widget | works | Markor `TodoWidgetProvider` discovered, bound, hosted by the launcher with its `TodoWidgetService` collection intent |
| Unit tests | pass | `acos-services` lib: 518 passed; `widgets_module`: 11 passed; `modules_doc`: 2 passed |
| Docs and contract tests | pass | `acos-mcp` docs/guide/documentation_args: 19 passed; protocol schemas: 2 passed; `docs/MODULES.md` regenerated; `docs/AGENT_GUIDE.md` and explorer updated |

## Live scenarios

All scenarios below ran with the final release build and fixture APK; each positive exited 0, and each negative failed with `ASSERTION_FAILED` as declared.

| Scenario | Result |
|---|---|
| `scenarios/widgets-lifecycle.yaml` | pass (providers, add, render, resize/options, update, tap, remove) |
| `scenarios/widgets-config.yaml` | pass (configure activity on add and via `configure`) |
| `scenarios/widgets-collections.yaml` | pass (`RemoteViewsService` factory rows in tree) |
| `scenarios/widgets-items.yaml` | pass (`RemoteCollectionItems` rows in tree) |
| `scenarios/widgets-timer.yaml` | pass (300 ms updates, stop at 0) |
| `scenarios/widgets-pin.yaml` | pass (control `pin`, collection render on second widget) |
| `scenarios/widgets-request-pin.yaml` | pass (guest `requestPinAppWidget`, callback id=2, render) |
| `scenarios/widgets-refusals.yaml` | pass (10 structured refusals) |
| `scenarios/widgets-off-honest.yaml` | pass (off profile returns false, control refused) |
| `scenarios/private/widgets-markor.yaml` | pass (Markor To-Do widget and collection intent) |
| `scenarios/negative/widgets-*.yaml` (8 files) | expected fail, `ASSERTION_FAILED` |
| `scenarios/private/negative/widgets-markor-wrong-provider.yaml` | expected fail, `ASSERTION_FAILED` |

## What was not run

- Full `run-matrix.sh` across all scenarios; only the widget scenarios and the targeted contract/unit tests ran.
- No live reset of the shared sysroot or post-review merge with `v0110/notification-shade`.
- Compose/Glance was not tested with a separate Compose APK; the stock RemoteViews path is shared by Glance widgets.

## Remaining and risks

- `v0110/notification-shade` also changes `crates/acos-services/src/parcelable.rs`, `crates/acos-services/src/host.rs` and `docs/MODULES.md`. Expect merge conflicts there; keep both feature paths and regenerate `docs/MODULES.md`.
- Adding a second widget resolves through launcher id polling rather than new-intent delivery. The host remains listening while the launcher Activity is stopped and stops in `onDestroy`.
- Squashed `ApplicationInfo` decoding is scoped to RemoteViews nested reads. A bad squashed offset returns a decode error and has a negative twin test.
- `system.widgets` is opt-in (`off` by default). When off, it stages no launcher APK, starts no host process, and adds no timer thread; cost is the detached module record only.

## Notes

- The module launches the shared `launcher` fixture APK (`com.acos.launcher`), which now includes `WidgetHostActivity` and launcher widget id polling.
- The fixture providers live in `fixtures/apps/widget-probe`; the fixture APK is built by `tools/build/build-apps.sh`.
- Raw evidence stays local outside git under `~/acos-evidence/v0110/W-WIDGET/`.

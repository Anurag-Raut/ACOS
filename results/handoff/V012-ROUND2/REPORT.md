# V012-ROUND2 report

## Summary

| Item | Before |
|---|---|
| New 100, both / emulator | **78 / 84 (92.9 %)** |
| Old 50, both / emulator | **48 / 49 (98.0 %)** |
| All 150, both / emulator | **126 / 133 (94.7 %)** |
| Previous reported score (new 100) | 55 / 82 |

## Part 1: before measurement

All five programs (`acos`, `acos-art`, `acos-mcp`, `acos-netd`, `acos-webview`) came from clean commit `2be7f1c2e` (release build). `tools/build/build-apps.sh` built all fixtures. `run-app-set.py --retries 1` ran the new 100 and old 50 on ACOS. No emulator was started.

Stored emulator evidence from the new 100 and old 50 was re-scored with the current paint checks. Six new-100 apps have `FLAG_SECURE` screenshot failures, one has a tree failure (`Sudoku`), and two exited before a frame (`AELF`, `Neo Backup`); their recorded outcome is kept. One old-50 app (`Ente Auth`) has the same `FLAG_SECURE` screenshot failure. Stored `uiautomator` trees have no window markers or WebView virtual nodes, so window-scoped and WebView-text paint rules cannot be applied exactly to the emulator side.

### Before score by framework

New 100:

| Framework | Both / emulator |
|---|---|
| WebView | 22 / 23 |
| Views | 7 / 8 |
| Jetpack Compose | 29 / 33 |
| Flutter | 19 / 19 |
| React Native | 1 / 1 |
| **Total** | **78 / 84** |

Old 50:

| Framework group | Both / emulator |
|---|---|
| Jetpack Compose (all variants) | 7 / 8 |
| Classic XML/Kotlin (all variants) | 23 / 23 |
| Flutter | 2 / 3 |
| React Native (all variants) | 5 / 5 |
| Other (Camera, Maps, Material, Media, WebView, KMP) | 11 / 11 |
| **Total** | **48 / 49** |

### Before failures: emulator works, ACOS fails (7)

| App | Set | ACOS result | Cause |
|---|---|---|---|
| Matrix Rain Live Wallpaper 1.0.3 | new 100 | degraded APP_CRASHED | No activity handles `CHANGE_LIVE_WALLPAPER` |
| RiPlay 0.8.10 | new 100 | degraded OBSERVATION_UNSETTLED | Last observation not settled (`queue`) |
| MinLauncher 0.1.2 | new 100 | crash APP_CRASHED | No activity handles `MANAGE_DEFAULT_APPS_SETTINGS` |
| Valencia Transit Reloaded 0.1.1 | new 100 | crash APP_CRASHED | `UnknownHostException` for `www.fgv.es` |
| Assistral 3.2.8 | new 100 | degraded BLANK_WEBVIEW | Uniform white WebView; site returns HTTP 403 |
| Key Mapper 4.7.3-foss | new 100 | degraded APP_CRASHED | Null `ITelephonyRegistry.listenWithEventList` |
| Unitto Titanium yellow | old 50 | degraded TEXT_UNVERIFIED | Covered text `No history` not checked |

### Before failures: both sides fail

New 100: Track & Graph 10.5.1 (`launched`), Kreate 2.3.0-fdroid (`crash`), Kwik DEM (eur.rus) 1.11 (`launched`), Classical Music Tagger 1.11 (`degraded`), Stack Tower 3D 1.0.0 (`degraded`, second observation), Neo Backup 8.4.0 (`crash`), Clean Your TV 0.4.8 (`degraded`).

### Counter fixture baseline

Five `acos launch fixtures/build/apps/counter.apk --json` runs on clean `2be7f1c2e`, with a private runtime and the shared boot image:

| Run | CLI wall ms | Guest wall ms | Peak RSS MiB | Loaded classes |
|---|---|---|---|---|
| 1 | 2017.2 | 1643 | 692.1 | 2549 |
| 2 | 1535.2 | 1170 | 640.2 | 2549 |
| 3 | 1534.9 | 1167 | 640.4 | 2549 |
| 4 | 1506.6 | 1139 | 640.0 | 2549 |
| 5 | 1533.2 | 1158 | 640.6 | 2549 |

Median CLI wall: 1534.9 ms. Guest wall: 1139 - 1643 ms (median 1167 ms). Peak RSS: 640.0 - 692.1 MiB. Loaded classes: 2549 on every run.

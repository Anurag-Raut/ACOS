# V0.12.0 per-app language handoff

## Summary

| Item | Result | Evidence |
|---|---|---|
| Per-app language change | Done | Platform `LocaleManager.setApplicationLocales` updates the target package configuration, resources and layout direction live. Other packages keep their language. |
| Persistence and clearing | Done | The choice survives app restart and `reset` scope `task`. A clearing scope (`app`, `data`, `all`) removes it. An empty list restores the system language. |
| System locale and queries | Done | `getSystemLocales` returns the session system locale. `getApplicationLocales` returns the stored app list or an empty list. `LocaleConfig` override status and tags round-trip. |
| Permissions and errors | Done | Owner, installer and permission rules match AOSP. Denials return `SecurityException` with the exact AOSP message. Unknown packages and nonzero users return `IllegalArgumentException`. |
| Positive scenario | Pass | `scenarios/app-language.yaml` passes. It proves German text, persistence over restart and task reset, Arabic RTL, return to system, clearing scope removal, system locale union and broadcasts. |
| Negative scenario | Pass as expected failure | `scenarios/negative/app-language-permission-wrong.yaml` fails with `ASSERTION_FAILED` on the deliberate `set=allowed` assertion after the log proves both permission denials and the unknown-package error. |
| Existing locale scenario | No regression | `scenarios/emu-config-probe.yaml` passes. `scenarios/negative/emu-config-stale-wrong.yaml` fails with `ASSERTION_FAILED`. |
| Changed-crate tests | Pass | `acos-services` 158 result blocks, 1887 passed, 0 failed, 3 ignored. `acos-wm` 9 result blocks, 129 passed, 0 failed. `acos-cli` 43 result blocks, 648 passed, 0 failed, 33 ignored. `acos-mcp` 22 result blocks, 204 passed, 0 failed, 2 ignored. `acos-art` 23 result blocks, 476 passed, 0 failed, 1 ignored. |
| Doc contract tests | Pass | `acos-mcp` docs, guide and `documentation_args`: 19 passed. `acos-services` `modules_doc`: 2 passed. |
| `counter.apk` launch time | Same within host noise | 10 interleaved runs each: median 355.5 ms before, 365.5 ms after. Paired median difference -1.5 ms; mean 493.6 ms before, 468.9 ms after. |
| Layout and private-data check | Pass | `tools/verify/check-layout.sh` reports `check-private: ok` and `check-layout: ok`. |

## Behavior

- `LocaleManager` methods handled:
  - `setApplicationLocales(String, int, LocaleList, boolean)` validates the package and user, checks owner or `CHANGE_CONFIGURATION`, stores the list, updates WMS and queues broadcasts only when the stored list changes.
  - `getApplicationLocales(String, int)` validates the package and user, allows the owner, the installer, or `READ_APP_SPECIFIC_LOCALES`, and returns the stored app list or an empty list.
  - `getSystemLocales()` returns the WMS system locale (`en-US` when unset).
  - `setOverrideLocaleConfig(String, int, LocaleConfig)` validates the package and user, checks owner or `SET_APP_SPECIFIC_LOCALECONFIG`, and stores or removes `(status, tags)`.
  - `getOverrideLocaleConfig(String, int)` returns the stored override or `None`.
- The effective app locale list is the stored app-specific tags followed by the system locale, deduplicated in order. Resources and layout direction use this list, so the first tag controls RTL. Other packages keep their own lists.
- On a changed list, the service queues:
  - `android.intent.action.LOCALE_CHANGED` to the package, flags `0x11200000`;
  - `android.intent.action.APPLICATION_LOCALE_CHANGED` to the installer when it exists, flags `0x11000000`;
  - an implicit `android.intent.action.APPLICATION_LOCALE_CHANGED` with required receiver permission `android.permission.READ_APP_SPECIFIC_LOCALES`, flags `0x11000000`.
  Both extras are `android.intent.extra.PACKAGE_NAME` and `android.intent.extra.LOCALE_LIST`.
- The per-app choice and override configs persist in `.acos-app-locales.json` in the session app-data directory. The launcher loads this file, copies app overrides into WMS, passes the effective locale to the guest, and sends `LOCALE <effective>` when a pending change arrives.
- An Activity with `android:configChanges="locale|layoutDirection"` gets `onConfigurationChanged`. Other Activities are recreated with saved state. The positive fixture does not declare `configChanges`, so it recreates.
- Settings and IME behavior was not changed.

## Scenario proof

`scenarios/app-language.yaml` uses the platform `LocaleManager` fixture (`fixtures/apps/app-language/`) with English, German and Arabic resources and three buttons. Observed status lines:

| Step | Observed status |
|---|---|
| Initial launch | `loc=en-US res=Hello dir=ltr app= sys=en-US override=0:en,de,ar bc=0 last=none` |
| Tap German | `loc=de,en-US res=Hallo dir=ltr app=de sys=en-US override=0:en,de,ar bc=1 last=android.intent.action.LOCALE_CHANGED|dev.acos.fixtures.applanguage|de` |
| Reset task | `loc=de,en-US res=Hallo dir=ltr app=de sys=en-US override=0:en,de,ar bc=0 last=none` |
| Tap Arabic | `loc=ar,en-US res=مرحبا dir=rtl app=ar sys=en-US override=0:en,de,ar bc=1 last=android.intent.action.LOCALE_CHANGED|dev.acos.fixtures.applanguage|ar` |
| Tap System | `loc=en-US res=Hello dir=ltr app= sys=en-US override=0:en,de,ar bc=2 last=android.intent.action.LOCALE_CHANGED|dev.acos.fixtures.applanguage|` |
| Tap German, then reset app | `loc=en-US res=Hello dir=ltr app= sys=en-US override=0:en,de,ar bc=0 last=none` |
| Set system locale `fr-FR` | `loc=fr-FR res=Hello dir=ltr app= sys=fr-FR override=0:en,de,ar` |
| Tap German with system `fr-FR` | `loc=de,fr-FR res=Hallo dir=ltr app=de sys=fr-FR override=0:en,de,ar` |

The negative scenario logs:

`set=denied setApplicationLocales: Neither user 10192 nor current process has android.permission.CHANGE_CONFIGURATION.;get=denied getApplicationLocales: Neither user 10192 nor current process has android.permission.READ_APP_SPECIFIC_LOCALES.;unknown=error Unknown package: dev.acos.missing for user 0`

The negative scenario then fails with `ASSERTION_FAILED` because it asserts `set=allowed`.

## `counter.apk` launch timing

Method: release `acos launch fixtures/build/apps/counter.apk --engine art --session <unique> --json`, private runtime per arm, shared v0110 sysroot, warm daemon, one warmup per arm excluded, 10 interleaved launches per arm. A session was destroyed after each launch.

| Metric (10 runs) | Before (`ef1ecf92c`) | After (`v0120/app-language`) |
|---|---:|---:|
| `result.timing.total_ms` median | 355.5 ms | 365.5 ms |
| `result.timing.total_ms` mean | 493.6 ms | 468.9 ms |
| `result.timing.total_ms` min / max | 335 / 1359 ms | 321 / 891 ms |
| `boot_ms` median | 215.5 ms | 222.0 ms |
| Paired difference median | - | -1.5 ms |
| Paired difference mean | - | -24.7 ms |

Host load was high during both arms and both arms had outlier boots. The paired median and mean show no regression; the unpaired median is 10 ms higher (2.8%), within the observed noise.

Raw `total_ms` samples:
- Before: 536, 350, 360, 353, 358, 353, 588, 1359, 344, 335.
- After: 753, 891, 363, 368, 335, 346, 563, 321, 420, 329.

## Tests

| Command | Result |
|---|---|
| `cargo test -p acos-services` | 158 result blocks: 1887 passed, 0 failed, 3 ignored |
| `ACOS_ALLOW_ART_SKIP=1 ACOS_NETD_BIN=<release acos-netd> cargo test -p acos-wm -p acos-cli -p acos-mcp` | 74 result blocks: 981 passed, 0 failed, 35 ignored; `acos-wm` 129 passed, `acos-cli` 648 passed (33 ignored), `acos-mcp` 204 passed (2 ignored) |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -p acos-art` | 23 result blocks: 476 passed, 0 failed, 1 ignored |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 3 result blocks: 19 passed, 0 failed |
| `cargo test -p acos-services --test modules_doc` | 1 result block: 2 passed, 0 failed |

The `acos-art` setup has no warm `.cache/art/data` guest dex cache in this worktree, so `ACOS_ALLOW_ART_SKIP=1` allowed counted skips: 15 in `acos-art` and 5 in `acos-cli`. No test failed. `acos-cli` also needs `ACOS_NETD_BIN` pointing at the built release `acos-netd` when the debug build directory has no `acos-netd` binary.

## What does not work or is limited

- The fixture uses the platform `LocaleManager` API on API 34. No AppCompat APK was run. AppCompat on API 33+ calls this platform API, so the fixture proves the service path rather than AppCompat's own wrapper.
- `getApplicationLocales` permits the owner, installer, or `READ_APP_SPECIFIC_LOCALES`. It does not include AOSP's foreground-IME exception.
- `setOverrideLocaleConfig` stores and returns the override but does not run AOSP's `removeUnsupportedAppLocales` cleanup. ACOS has no system per-app language picker UI that consumes the override config.
- Only user 0 is supported; any other user returns `Unknown package: <package> for user <user>`.
- A clearing reset also resets the session system locale to `en-US`, which is existing reset behavior. The scenario proves app-choice clearing at the default system locale and proves system-locale interaction separately with `ui set_locale fr-FR`.

## Files changed

| Area | Files |
|---|---|
| Services | `crates/acos-services/src/extras.rs`, `ams.rs`, `atms.rs`, `host.rs`, `registry.rs`, `wms.rs` |
| Window manager | `crates/acos-wm/src/wms.rs` |
| ART launcher and guest | `crates/acos-art/src/launch.rs`, `window_bind_tests.rs`, `network_join_tests.rs`, `guest/java/dev/acos/art/LaunchMain.java` |
| Fixture and scenarios | `fixtures/apps/app-language/`, `scenarios/app-language.yaml`, `scenarios/negative/app-language-permission-wrong.yaml`, `tools/build/build-apps.sh` |
| Docs | `docs/AGENT_GUIDE.md` |

## Commits

| Commit | Subject |
|---|---|
| `866b66834` | feat(locale): apply per-app language on ART |
| `1b3ce580f` | test(locale): add app-language fixture and scenarios |
| `10cbc58a2` | docs: describe per-app language behavior on ART |

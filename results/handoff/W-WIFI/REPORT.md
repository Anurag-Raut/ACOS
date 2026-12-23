# W-WIFI — simulated Wi-Fi on first use and in-session NSD

## Summary

| Item | Result |
|---|---|
| Branch | `v0110/wifi-first-use` based on `1fab6b7cb` (local `v0110/integration`) |
| Commit | One scoped local commit, not pushed |
| Exact first-use label | `net.wifi:simulated(first-use)` |
| Auto reason | `first wifi service lookup` |
| What works | First `wifi` or `servicediscovery` lookup attaches `net.wifi` at `scripted`, publishes `android.hardware.wifi` before the binder returns, and labels every surface as simulated. Scan throttle, multicast locks, location-gated scans and Wi-Fi info, and in-session NSD register/discover/resolve all answer. Explicit `off` wins. |
| Unit tests | `module_kit` 45, `wifi_module` 15, `wifi_first_use_nsd` 6, `wifi_network_gate` 2, `modules_doc` 2 — all passed. |
| Live scenarios | NOT RUN: `~/Projects/acos/.cache/v0110/LIVE-OK` is absent. |
| Compat scenarios | KDE Connect and WiFiAnalyzer scenarios written, NOT RUN (same gate). |
| Fixture APK | Source extended and compiled with `javac`; shared `fixtures/build` is read-only, so no APK was rebuilt. |
| Layout check | `tools/verify/check-layout.sh` and `git diff --check` verified clean after commit. |

## Behaviour delivered

1. **First-use attach.** `ServiceHost` has a service lookup hook API. The registry installs hooks for `wifi` and `servicediscovery` only while `net.wifi` is default detached, not explicit and not attempted. The first lookup attaches `net.wifi` at `scripted` in the same call, then `check_service` returns the real binder. The feature is published inside the attach, before the binder returns. Explicit `off`, manual attach and manual detach clear the hooks. An unused session keeps the module off and pays no attach cost.
2. **Simulated label.** The exact label is `net.wifi:simulated(first-use)`. It appears as `fidelity_label`, in `details` (`simulated: true`, `first_use: true`, `fidelity`, `label`), and in the report and status reason. `auto` records `first wifi service lookup`.
3. **Wi-Fi service.** `IWifiManager` codes 35/36 now follow scan access: configured `scan_access`, otherwise `ACCESS_FINE_LOCATION` through `PermissionStore` and `calling_uid()` (root/system are granted). Denied `getScanResults` returns an empty list. Denied `startScan` returns `false` with no broadcast or callback. `WifiInfo` redacts SSID/BSSID, including in the network-state broadcast. Codes 145/146 implement `setScanThrottleEnabled` (`NETWORK_SETTINGS`) and `isScanThrottleEnabled` (`ACCESS_WIFI_STATE`), default `true`, with counters. Codes 63–66 cover multicast lock calls. `reset` clears the new counters too.
4. **NSD.** `servicediscovery` has a null tombstone when off. When on, `INsdManager.connect` returns a per-connection `INsdServiceConnector` using the image dex codes 1–9. Register, unregister, discover, stop discovery and resolve stay in the Session. No multicast reaches the Host network. An empty discovery sends started and then no found events. Resolve answers `127.0.0.1` and `localhost` for a service registered in the Session. Codes 8 and 9 return structured `UNSUPPORTED_ANDROID_API`.
5. **Fixture and scenarios.** `wifi-probe` gains `Throttle`, `Multicast` and `Nsd` buttons plus NSD callbacks, and declares `CHANGE_WIFI_MULTICAST_STATE`. New scenarios: `wifi-first-use.yaml`, `wifi-first-use-explicit-off.yaml`, `scenarios/private/wifi-compat-kde-connect.yaml`, `scenarios/private/wifi-compat-wifianalyzer.yaml`.

## Contract and test changes

- New host API: `ServiceHost::set_service_lookup_hook`, `clear_service_lookup_hook`, `has_service_lookup_hook`; `check_service` consumes a matching hook when the name is absent.
- `net.wifi` report, verdict rows and status rows now carry first-use label details. `docs/MODULES.md` was regenerated; `servicediscovery` is listed in the tombstone table.
- `scenarios/modfill-wifi.yaml` and `modfill-wifi-network-real.yaml` pre-grant `ACCESS_FINE_LOCATION` so their existing visible-scan expectations stay valid under Android location rules.
- `scenarios/negative/net-wifi-off-wrong.yaml` now declares `net.wifi: off` explicitly, because an omitted module now auto-attaches on lookup.
- Existing test assertion changed for the new contract: `wifi_module::redaction_without_scan_access_matches_wifi_info_make_copy` now expects an empty `getScanResults` list instead of `SecurityException` (the brief requires Android location rules).
- Existing baseline changed for the new contract: `module_kit::the_standard_install_attaches_core_and_tombstones_the_gaps` now asserts the default `net.wifi` profile exists instead of expecting a null `wifi` lookup, because lookup now auto-attaches.
- No new non-documentation comments were added; `cargo fmt` was not run.

## Tests run

| Command | Result |
|---|---|
| `cargo test -j 4 -p acos-services --test wifi_module --test wifi_first_use_nsd --test module_kit` | 15 + 6 + 45 passed, 0 failed |
| `cargo test -j 4 -p acos-services --test wifi_network_gate --test modules_doc` | 2 + 2 passed, 0 failed |
| `cargo test -p acos-protocol` (earlier) | 9 passed, 1 failed because shared `fixtures/build/apps/opaque-extras-probe.apk` is absent (prerequisite, not a code failure) |
| `cargo test -p acos-mcp --test docs --test documentation_args` (earlier) | Passed |
| `cargo test -p acos-mcp --test guide` (earlier) | 6 passed, 8 failed because the `acos` binary was not built (prerequisite, not a code failure) |
| `javac` on `wifi-probe` `MainActivity.java` against API 34 `android.jar` with a temporary `R` stub | Compiled; deprecation notes only |
| `git diff --check` | Clean |

All Cargo runs used the shared `sccache` setup, the light-build lock, low priority, and the 8 GiB / 1500 s guard.

## NOT RUN and exact live commands

The live gate file `~/Projects/acos/.cache/v0110/LIVE-OK` does not exist. No ART, live scenario, or compat run was started. Before live runs, rebuild the fixture APK into a writable fixture build (the current `fixtures/build` symlink is read-only shared output):

```bash
ACOS_APP_ONLY=wifi-probe tools/build/build-apps.sh
```

Copy or link the cached APK directory to `.cache/compat-apks` so the two private scenarios can resolve their relative APK paths. Then run each command under the shared live lock:

```bash
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-first-use -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/wifi-first-use.yaml --engine art --artifacts .cache/wifi-run/first-use --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-first-use-off -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/wifi-first-use-explicit-off.yaml --engine art --artifacts .cache/wifi-run/first-use-off --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-modfill -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/modfill-wifi.yaml --engine art --artifacts .cache/wifi-run/modfill --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-network -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/modfill-wifi-network-real.yaml --engine art --artifacts .cache/wifi-run/network --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-off-neg -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/negative/net-wifi-off-wrong.yaml --engine art --artifacts .cache/wifi-run/off-neg --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-kde -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/private/wifi-compat-kde-connect.yaml --engine art --artifacts .cache/wifi-run/kde --overwrite --json
env -u TMPDIR tools/art-runtime/run-exclusive.sh --task W-WIFI-wifianalyzer -- tools/guard/guarded.sh --mem 12G --time 300 -- .cache/target/debug/acos verify scenarios/private/wifi-compat-wifianalyzer.yaml --engine art --artifacts .cache/wifi-run/wifianalyzer --overwrite --json
```

## Gaps and follow-ups

- **Location mode toggle:** Android's location-master switch is not modeled. Location permission gates scans, but the `location` module's mode is separate.
- **NSD info callbacks:** connector codes 8/9 return structured `UNSUPPORTED_ANDROID_API`; only the four legacy listener flows plus resolve are supported.
- **NSD discovery payload:** registration/discovery uses the image's actual `NsdServiceInfo` payload rather than `AdvertisingRequest`/`DiscoveryRequest`, because the image dex is authoritative.
- **Pre-existing connectivity mismatch:** the `connectivity` service reports WIFI transport availability independent of `net.wifi` first use and radio state. After first use, the feature, service, manager and transport agree; before first use or with Wi-Fi off, the connectivity state can still show WIFI. Changing that needs a separate connectivity-contract decision and was not done silently.
- **Fixture APK rebuild:** source is compile-checked only; the new buttons and NSD flow need the rebuilt APK before live scenarios pass.
- **Compat scenario selectors:** KDE Connect and WiFiAnalyzer main-screen text waits and captures are unverified until live runs are allowed.

## Risks

- Auto-attaching on lookup changes the default `net.wifi` state for any APK that probes `WifiManager` or `NsdManager`; explicit `off` is the escape hatch and is covered by the twin scenario and test.
- Scan access now depends on runtime location permission when `scan_access` is unset; existing scenarios that depended on unredacted info or visible scans must pre-grant `ACCESS_FINE_LOCATION` (the two modfill scenarios do).
- The NSD implementation is Session-local; it cannot discover peers on the Host LAN, which is intentional and documented.
- Private compat scenarios depend on cached APKs outside git; they are public-excluded and must be supplied at run time.

## Expected metric impact

- Default session with no Wi-Fi or NSD lookup: zero measurable change; no extra attach, thread, guest class load, or memory. Only a small string-keyed lookup hook map entry exists and is cleared on explicit `off` or first attach.
- After first Wi-Fi lookup: `net.wifi` attaches in-process with its documented 1 MiB / 5 ms budget. In-session NSD adds only a few small heap collections and no Host multicast socket or thread.
- Unit-test and build time unchanged within noise.

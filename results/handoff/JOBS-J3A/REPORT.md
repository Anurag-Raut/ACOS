# Slice J3a Report: Sticky Broadcast Store + `system.battery` Module

**Branch:** `feat/jobs-j3a-battery` (based on `main` @ `d5a7138f7`)

## Summary

Implemented Slice J3a from `docs/BACKGROUND_JOBS_PLAN.md`:

1. **AMS/ATMS sticky broadcast store (`crates/acos-services/src/ams.rs`, `atms.rs`, `host.rs`)**
   - Added `AmsState::sticky_broadcasts: BTreeMap<Option<String>, Vec<IntentFacts>>` with `IntentFilter`-based replacement (`intent_filter_equals`), lookup (`matching_sticky_broadcasts`, `matching_sticky_broadcast`), removal (`remove_sticky_broadcast`, `remove_sticky_broadcast_intent`), and direct receiver dispatch (`broadcast_to_receivers`).
   - Updated both `ams::dispatch_with_caller` and `AtmsService::call` (`registerReceiver` / `registerReceiverWithFeature`) so `registerReceiver(null, filter, ...)` and `registerReceiver(receiver, filter, ...)` return the matching sticky `Intent` parcelable (or `Parcelable::Null`), skip registering a receiver when `receiver == 0`, and queue `PendingReceiver` deliveries when `receiver != 0`.
   - Updated `broadcastIntent[WithFeature]` and `unbroadcastIntent` to maintain sticky entries (`sticky == true`), and added `ServiceHost::set_sticky_broadcast`, `remove_sticky_broadcast`, `set_battery_state`, `battery_state`, and `has_activity_manager`.
   - Zero synthetic `ACTION_BATTERY_CHANGED` sticky intent exists by default when `system.battery` is `off`.

2. **Attachable `system.battery` module (`crates/acos-services/src/modules/battery.rs`, `modules/mod.rs`, `module.rs`)**
   - Added `BatteryModule` (`MODULE_ID = "system.battery"`, profiles `off` and `scripted`, hot-attach, `in-process`), registered in `ModuleRegistry::standard()`.
   - Shares `Arc<Mutex<BatteryState>>` via `ServiceHost` (default scripted state: `charging=false, level=80, idle=false, storage_low=false`).
   - Publishes and refreshes sticky `android.intent.action.BATTERY_CHANGED` (matching API-34 `BatteryManager` / `Intent` extra names) and dispatches transition broadcasts (`ACTION_POWER_CONNECTED`, `ACTION_POWER_DISCONNECTED`, `ACTION_BATTERY_LOW`, `ACTION_BATTERY_OKAY`, `ACTION_DEVICE_STORAGE_LOW`, `ACTION_DEVICE_STORAGE_OK`) on state changes.
   - Provides `batteryproperties` (`android.os.IBatteryPropertiesRegistrar`, returning `BatteryProperty` with 64-bit `mValueLong` capacity/status/counter properties) and `batterystats` (`com.android.internal.app.IBatteryStats` including `isCharging()`).
   - Closed-schema control ops: `status`, `set {charging?: bool, level?: 0..=100, idle?: bool, storage_low?: bool}`, and `reset`.
   - Clean `detach()` removes `system.battery` sticky broadcasts and restores tombstone / `off` behavior.
   - Regenerated `docs/MODULES.md`.

3. **Real-ART verification (`fixtures/apps/jobs-probe/`, `scenarios/battery-sticky.yaml`)**
   - Added `check_battery` action to `jobs-probe` calling `registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED))` and `BatteryManager.getIntProperty(BATTERY_PROPERTY_CAPACITY)` / `isCharging()`.
   - Added `scenarios/battery-sticky.yaml` exercising `system.battery:scripted` + `service_ctl` `set` and `reset`.

## Verification Results

All builds and checks ran with `tools/guard/guarded.sh --mem 12G` and `source tools/dev/agent-env.sh`.

### Rust unit, integration, contract, and lint checks

| Command | Result | Notes |
|---|---|---|
| `cargo test -j 4 -p acos-services --test battery_module --test module_kit --test modules_doc --test w28_intent_filter --test binder_refs` | Passed | `battery_module`: 4 passed; `binder_refs`: 15 passed; `module_kit`: 24 passed; `modules_doc`: 2 passed; `w28_intent_filter`: 12 passed |
| `ACOS_ALLOW_ART_SKIP=1 cargo test -j 4 -p acos-services --lib` | Passed | 252 passed, 0 failed (`SKIP SUMMARY: 1 test(s) skipped` for `pms::tests::from_apk_reads_provider_authorities` because `fixtures/build/apps/service-provider.apk` is not produced by `tools/build/build-apps.sh`) |
| `cargo test -j 4 -p acos-mcp --test docs --test guide --test documentation_args` | Passed | `docs`: 1 passed; `documentation_args`: 4 passed; `guide`: 14 passed |
| `cargo clippy --no-deps -j 4 -p acos-services` | Exit 0 | Zero warnings in new/modified code (`battery.rs`, `battery_module.rs`, `ams.rs`, `atms.rs`) |
| `bash tools/verify/check-layout.sh` | Passed | `check-layout: ok` |

### Real-ART (`--engine art`) scenario runs (`fidelity=art-reference`)

| Scenario / Check | Mode | Result | Observed Evidence |
|---|---|---|---|
| `scenarios/jobs-pending-roundtrip.yaml` | `system.battery` `off` | `pass` (`ok=true`, 28 steps, 9093 ms step sum) | Regression check after `jobs-probe` update |
| Ad-hoc `battery-off-check` (`jobs-probe` tapping `check_battery`) | `system.battery` `off` | `pass` (`ok=true`, 4 steps, 1504 ms step sum) | `registerReceiver(null, ACTION_BATTERY_CHANGED)` -> `battery_sticky=null` |
| `scenarios/battery-sticky.yaml` | `system.battery:scripted` | `pass` (`ok=true`, 13 steps, 4077 ms step sum) | Default `level=80 status=3 plugged=0 low=false prop_cap=80 bm_chg=false` -> `set {charging:true, level:92}` -> `level=92 status=2 plugged=1 low=false prop_cap=92 bm_chg=true` -> `set {charging:false, level:12}` -> `level=12 status=3 plugged=0 low=true prop_cap=12 bm_chg=false` -> `reset` -> `level=80 ... bm_chg=false` |

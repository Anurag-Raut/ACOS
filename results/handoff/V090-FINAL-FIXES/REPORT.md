# V090 Final-Review Fixes

## Summary

| Item | Change | Tests |
|---|---|---|
| 1 | P7 cold-file accounting includes all regular files under the boot cache recursively, and `phase_m3` passes the boot cache path | `tools/bench/test_p7_cold_files.py` |
| 2 | `gralloc0_lock` validates width/height, rectangle bounds, 64-bit span and mapped-buffer offset/span; fixed the offset-span limit arithmetic | `cargo test -p acos-art --test gralloc_shim_native` (6 passed) |
| 3 | `bind_guest_seccomp` centralizes inet override mounting; persistent Host Zygote never applies the per-app inet override | `crates/acos-art/src/seccomp_bind_tests.rs`; docs updated |
| 4b | Exact-text taps resolve their target like selector taps (fresh fast traversal, bound-tree fallback on `NO_FRESH_TREE` for strict/fast, content errors preserved) | `cargo test -p acos-cli --bin acos` (421 passed) |
| 5 | Host sends `PROBE RESET` at strict settle entry and fast-tree first request; guest clears `recentDirtyRegions` when flagged | `crates/acos-art/src/probe_channel_tests.rs`; `acos-art --lib` (288 passed, 1 ignored) |
| 6 | Compat classifier degrades empty-tree/placeholder frames and reports 0-tap nonempty trees as `launched` / `no tappable targets` | `tools/compat/test_run_app_set.py` |
| 7 | `FingerprintOffService` delivers `onError(FINGERPRINT_ERROR_HW_NOT_PRESENT)` to `IFingerprintServiceReceiver` and answers authenticate with a request id; USB off mappings verified against image DEX; `hw.biometric`, `hw.camera`, `hw.usb` off reports carry hardware reasons | `cargo test -p acos-services --lib --tests`; native/unit tests |
| 8 | Failed hot-attach and feature-rollback paths reinstall tombstones/off nodes; detach error handled before returning | `crates/acos-services/tests/w5_modules_when_off.rs` |
| 9 | Added `batteryproperties` tombstone/off-node documentation; regenerated `docs/MODULES.md`; documented generators/accessibility auto-attach, 32-module count, fresh input-target resolution and `NO_FRESH_TREE` fallback | `cargo test -p acos-mcp --test docs --test guide --test documentation_args`; `cargo test -p acos-services --test modules_doc` (2 passed) |
| 10 | Overlay script detects an already-patched input regardless of paths, copies when `IN_JAR != OUT_JAR`, stages beside output with `mktemp` and `mv -f` | `tools/build/test_framework_overlay.py` |
| 12 | `infiniteAnimators` records only repeat count `< 0`; `appendViewJson` initializes null `occluded` | `cargo test -p acos-art --lib -- --test-threads=1` |
| 4a / 11 | Already fixed by lead in `21283c968`; not modified | `tools/verify/check-layout.sh` passed |

## Item detail

### 1. P7 cold files

`p7.cold_files(boot_cache=None)` now walks the boot cache recursively and returns every regular file, and `phase_m3` passes the boot cache path. Unit test added in `tools/bench/test_p7_cold_files.py`.

### 2. gralloc0 lock validation

`crates/acos-art/shim/gralloc_shim.c` adds `mul_within`/`lock_rect_ok` validation for `gralloc0_lock`: rejects zero/negative geometry, out-of-range left/top and right/bottom, overflow in the 64-bit span, and spans beyond the mapped buffer. The offset+span check now compares `end_bytes > limit` directly instead of double-subtracting the base offset. Native tests extend `crates/acos-art/tests/native/gralloc_shim_test.c` with out-of-range and overflow cases expecting `-22`.

### 3. Zygote seccomp limitation

`bind_guest_seccomp` in `crates/acos-art/src/launch.rs` now owns the seccomp mount/override logic. When `zygote_app.is_some()`, the per-app INTERNET override is not applied: the first APK would otherwise over-mount `seccomp-inet.bpf` for every later forked session. Under the Host Zygote, offline INTERNET apps therefore get `EACCES` (pre-W8 behavior). Documented in `docs/AGENT_GUIDE.md` (network-off section) and the W8 note in `docs/internals/decisions.md`.

### 4b. Fresh exact-text tap resolution

`crates/acos-cli/src/engine/mod.rs` routes `tap: {text: ...}` through the fresh input-target resolution path rather than `require_cached_tree()`. On `NO_FRESH_TREE`, strict/fast modes fall back to the bound tree; content mode preserves the error. Engine mock tests cover the fallback and content error behavior.

### 5. Probe reset and dirty regions

Host sends `PROBE RESET` when strict settle starts and on the first fast-tree request. `LaunchMain.java` clears `recentDirtyRegions` when the reset flag is seen in `emitProbe`, so timeout diagnostics contain only the current wait window. Source/FIFO test added in `crates/acos-art/src/probe_channel_tests.rs`.

### 6. Compat classification

`tools/compat/run-app-set.py` no longer reports `works` for an empty tree or placeholder frame. A nonempty tree with no tappable target reports `launched` with cause `no tappable targets`. `tools/README.md` wording updated; unit tests in `tools/compat/test_run_app_set.py`.

### 7. Off hardware nodes

- `FingerprintOffService` parses authenticate code 5 (token binder, int64 operation id, receiver binder), queues `IFingerprintServiceReceiver` code 6 `onError` with args `[12, 0]` (`FINGERPRINT_ERROR_HW_NOT_PRESENT`), and returns int64 `0`.
- USB off-node return mappings were checked against the image DEX `IUsbManager`: code 39 `setPortRoles` is void, code 43 `registerForDisplayPortEvents` returns boolean int32, codes 39–42/44 are void. The image DEX differs from AOSP r75 (`isModeChangeSupported` is absent in the image); the image mapping is authoritative.
- Off reports now carry explicit hardware reasons for `hw.biometric`, `hw.camera` and `hw.usb` (`crates/acos-services/src/modules/tail_stubs.rs`).

### 8. Attach rollback

`ModuleRegistry::attach` reinstalls tombstones/off nodes on attach errors and feature rollback, handling detach errors before returning the original error. Test in `crates/acos-services/tests/w5_modules_when_off.rs` verifies a failing hot-attach leaves `checkService` answers on the off nodes.

### 9. Docs and generated module docs

`TOMBSTONES` includes `batteryproperties` (`OffNode`, module `system.battery`, descriptor `android.os.IBatteryPropertiesRegistrar`). `docs/MODULES.md` was regenerated with `cargo run -p acos-services --example gen-modules-docs > docs/MODULES.md`, including the accessibility Flutter auto-attach row and off-node documentation. Module count in `docs/internals/overview.md`/`docs/README.md` updated to 32; auto-attach wording updated in overview, `AGENT_GUIDE.md`, `CAPABILITY_PROMPTS_PLAN.md`, and `decisions.md`; `AGENT_GUIDE.md`/`AGENT_API.md` now state exact fresh-resolution inputs and the `NO_FRESH_TREE` bound-tree fallback.

### 10. Framework overlay script

`tools/build/build-framework-overlay.sh` detects an already-patched input even when `IN_JAR` and `OUT_JAR` differ, copies the input instead of re-patching, and stages temporary output next to the final jar using `mktemp` + `mv -f`. Tests in `tools/build/test_framework_overlay.py` cover already-patched input and atomic staged move/failure cleanup.

### 12. LaunchMain diagnostics

`collectAnimatorDiagnostics` records only repeat count `< 0` in `infiniteAnimators`; finite animators are excluded. `appendViewJson` initializes `occluded` when null instead of dereferencing it. Source invariant test added.

## Test runs

| Command | Result |
|---|---|
| `python3 tools/bench/test_p7_cold_files.py` | pass |
| `cd tools/bench && python3 -m unittest discover` | pass |
| `python3 tools/compat/test_run_app_set.py` | pass |
| `cd tools/compat && python3 -m unittest discover` | pass |
| `python3 tools/build/test_framework_overlay.py` | pass |
| `cargo test -p acos-art --lib -- --test-threads=1` | 288 passed, 1 ignored |
| `cargo test -p acos-art --test gralloc_shim_native` | 6 passed |
| `cargo test -p acos-services --lib --tests` | pass |
| `cargo test -p acos-cli --bin acos` | 421 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | pass |
| `cargo test -p acos-services --test modules_doc` | 2 passed |
| `tools/verify/check-layout.sh` | ok |

## Acceptance scenarios

All runs used `.cache/target/debug/acos verify --engine art` under `run-exclusive.sh` and `guarded.sh --mem 12G --time 600`.

| Scenario | Expected | Observed |
|---|---|---|
| `counter` | pass | pass, exit 0 |
| `a11y-probe` | pass | pass, exit 0 |
| `text-clear` | pass | pass, exit 0 |
| `auto-attach-permissions` | pass | pass, exit 0 |
| `gaten-home` | pass | pass, exit 0 |
| `hw-bitmap-draw` | pass | pass, exit 0 |
| `net-loopback-offline` | pass | pass, exit 0 |
| `net-no-internet-offline` | pass | pass, exit 0 |
| `hw-biometric-off` | pass | pass, exit 0; `FINGERPRINT isHardwareDetected=false hasEnrolledFingerprints=false`, `BIOMETRIC canAuthenticate=NO_HARDWARE` |
| `negative/hw-biometric-off-wrong` | expected `ASSERTION_FAILED` | `ASSERTION_FAILED`, exit 1 |
| `anim-hw-probe-fast-tap` | pass | pass, exit 0 |
| `anim-hw-probe-strict-timeout` | expected non-pass `TIMEOUT` | `TIMEOUT` (`infra_timeout`), strict settle timed out, exit 1 |
| `negative/anim-hw-probe-wrong-text` | expected `ASSERTION_FAILED` | `ASSERTION_FAILED` (expected `taps: 99`, got `taps: 1`), exit 1 |

Note: `anim-hw-probe-strict-timeout` declares `expectation: non_pass` / `expect_error: {code: TIMEOUT}`; the CLI exits non-zero for the expected timeout, matching the scenario expectation. Missing fixture APKs (`anim-hw-probe`, `hw-bitmap-probe`, `net-loopback-probe`, `net-no-internet-probe`) were rebuilt/copied into `fixtures/build/apps/`; `tail-probe.apk` was rebuilt after the source update.

## Compat report

Command: `python3 tools/compat/run-app-set.py --acos .cache/target/debug/acos --apk-dir /home/Qui/Projects/acos/.cache/compat-apks`

| App | Framework | Result | First failure code | Cause |
|---|---|---|---|---|
| Gaten dev-f52df4f (control) | React Native | works | - | launched, tree 16 nodes, 2 tap(s) OK |
| Jerboa 0.0.88 | Jetpack Compose | works | - | launched, tree 18 nodes, 2 tap(s) OK |
| Joplin 3.7.14 | React Native | degraded | INTERNAL | acos-art: INTERNAL: no guest probe sample newer than the floor 31 and the frame store that was current at request entry arrived within 750 ms (last probe_seq...) |
| Breezy Weather 6.2.2 | Jetpack Compose | launched | - | no tappable targets |
| Material Files 1.7.5 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Tusky 33.1 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Fossify Gallery 1.14.3 | Classic XML/Kotlin (Glide) | works | - | launched, tree 7 nodes, 2 tap(s) OK |
| NewPipe 0.29.3 | Classic XML/Kotlin | works | - | launched, tree 6 nodes, 2 tap(s) OK |
| Aves 1.15.14 | Flutter | works | - | launched, tree 13 nodes, 2 tap(s) OK |
| FluffyChat 2.11.6 | Flutter | works | - | launched, tree 6 nodes, 2 tap(s) OK |

The Joplin `INTERNAL` row is a probe-freshness timeout during launch/observe; it is reported honestly as `degraded`, not `works`. Breezy Weather has a nonempty tree with no tappable target, so it reports `launched` / `no tappable targets` per the new classifier.

## Caveats

- No new code comments were added in the edited code.
- Item 11 and item 4a were already fixed by the lead in `21283c968` and were not touched.
- The zygote INTERNET limitation under a persistent Host Zygote is documented and intentionally not overridden per app.
- `USB` mapping follows the image DEX rather than AOSP r75; `isModeChangeSupported` is absent in the image.
- `.cache/target` is removed after the final push; no binaries, generated captures or run output were committed.

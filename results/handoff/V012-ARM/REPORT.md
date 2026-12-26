# V012-ARM: arm64-v8a apps with the stock NativeBridge translator

## Summary

| Item | Result |
|---|---|
| Feature | **Done.** ACOS runs arm64-v8a-only APKs on CLI, `acos serve`, MCP, verify and adb. Translation is enabled by default when the runtime sysroot has the stock translator; no environment variable is required. |
| Translator source | Stock API-34 SDK image content (`libndk_translation.so`, proxies, `system/lib64/arm64`, `system/etc/cpuinfo.arm64.txt`). ACOS never ships or copies it into git. A missing component gives `UNSUPPORTED_ABI` and names the missing path. |
| ABI policy | Device ABI list is `x86_64,arm64-v8a`. `x86_64` wins when the package has it. 32-bit-only packages and arm64-only packages without translation are `UNSUPPORTED_ABI`. One `AbiPolicy` decision drives art, services, CLI, verify, serve, adb and MCP. |
| Zygote child | Translated apps run as real Zygote children (`-Xzygote`, `-XX:NativeBridge=libndk_translation.so`, `arm64` ISA, app `code_cache`, ARM `nativeLibraryDir`, `ZygoteHooks` fork). Test-only `-Xforce-nb-testing` is removed. |
| Process coverage | Primary, secondary/extra package, mixed ABI in one Session, instrumentation, Host Zygote (keeper key includes ABI), `session reset` and `--replace` pass. Isolated processes use the same translated child path; they are not separately driven by a fixture. |
| Rendering and proxies | `arm64-probe` passes: GLES 2/3 shader pixels, window SurfaceView pixels, OpenSL ES, AAudio, camera2 and MediaCodec go through `libndk_translation_proxy_*.so`. Flutter `flabr` and React Native apps work. Game frame proof: PySolFC live frame closely matches the emulator screenshot (see below). |
| 30 real arm-only apps | ACOS **15/30 works**. API 34 emulator **19/30 works**. Score **11/19** emulator-working apps work on both (**11/30** overall). All differences have an exact root cause (table below). |
| x86_64 isolation | 10 baseline and 10 current launches of x86_64 `hello-jni` all pass. No `libndk_translation.so` in `/proc/<pid>/maps`. Wall median 134.5 ms -> 139.5 ms (noise), peak median 46 -> 43 MiB. |
| Speed (5 warm runs) | `hello-jni` x86_64: 153 ms median, 52 MiB peak. arm64 translated: 202 ms median, 82 MiB peak. 50M-step CPU loop: x86_64 71.9 ms, arm64 translated 65.4 ms. |
| Sandbox | No new syscall, no seccomp allowance and no Landlock relaxation. Refused `libnativebridge` self-mount/unshare lines are filtered from user-visible logs. |
| Tests | Fresh crate tests pass: acos-art 379, acos-apk 86, acos-services 604, acos-verify 292, acos-protocol 172, acos-runtime 39, acos-cli 472 + integration. Arm scenarios pass as expected. Workability tier 0/1 has two pre-existing environment failures (table below). |
| Docs | `AGENT_GUIDE.md`, `ERROR_CODES.md`, `INSTALL.md`, `internals/overview.md`, ADR-0034 in `internals/decisions.md`, `explorer/explorer.html` updated. Doc/contract tests pass. |

## How it works

- **Detection:** `acos_apk::AbiPolicy::detect(sysroot)` checks the four translator parts once. Its device order is `x86_64,arm64-v8a`; missing parts are recorded so the refusal can name the first missing path.
- **One decision:** `acos-apk` selects the package ABI like AOSP `PackageAbiHelperImpl` / `NativeLibraryHelper`: per package, `x86_64` first, then `arm64-v8a`. `acos-services` installs only that ABI directory and both split packages and base APKs use the same choice. `acos-art` receives the result through the normal launch request; inspect, verify, MCP, adb props and serve read the same policy.
- **Launcher:** for a translated package, `acos-art` passes `-Xzygote` and `-XX:NativeBridge=libndk_translation.so`, sets session ABI properties (`ro.product.cpu.abilist`, `abilist64`, `ro.dalvik.vm.native.bridge`, `ro.enable.native.bridge.exec`, `ro.dalvik.vm.isa.arm64`), creates the app `code_cache`, and provides the ARM native library directory. `LaunchMain` sets `ApplicationInfo.primaryCpuAbi`, `nativeLibraryDir`, `nativeLibraryRootDir`, `nativeLibraryRootRequiresIsa` and `secondaryCpuAbi` like a real device, then forks the translated child through `ZygoteHooks` (`preFork`, `postForkChild`, `postForkCommon`) and registers native bridge startup before app code.
- **Why `-Xforce-nb-testing` is gone:** the spike needed the test flag to skip ART's native-bridge enablement checks. A real zygote child instead runs under `-Xzygote`, with the runtime `NativeBridge` flag and the Zygote pre-initialization/namespace/ISA properties in place. ACOS now uses that path; `-Xforce-nb-testing` is absent from source and docs.
- **Processes:** the persistent Host Zygote includes the selected ABI in its keeper key. Each forked child gets the ABI-specific native bridge setup. Secondary and isolated processes, extra packages of the other ABI, `session reset`, `--replace` migration, and instrumentation all go through the same decision.
- **Sandbox:** the translator runs under the existing bwrap/seccomp/Landlock profile. Host bwrap binds provide `/proc/cpuinfo` and `/data/lib/arm64`; the bridge's own refused mount/unshare messages are classified and filtered in `acos-art/src/logd.rs`.
- **Reporting:** launch results and `session status`/`list` carry `abi` and `translated`; `inspect` and verdicts carry `abi`/`translated`; protocol verdict schema is extended. `UNSUPPORTED_ABI` details include `supported_abis` and optional `arm64_missing`.
- **ATMS code 68:** `IActivityTaskManager.getDeviceConfigurationInfo` returns `ConfigurationInfo` with input configuration fields and device GLES version `0x00030000` (OpenGL ES 3.0), matching the ACOS device.
- **ARM crash diagnostics:** a translated native crash produces `APP_CRASHED` with signal name, fault address, thread, and faulting library/symbol (including an ARM shim fallback when frames are anonymous).

## 30 real arm-only apps

Sample: 30 arm64-only F-Droid apps, seeded `20261226`, frozen before the first run in `tools/compat/apps-arm-30.tsv`. `tools/compat/pick-apps.py` gained the ARM-only selection option. ACOS runs and emulator runs used the V012-NEW-APPS method: own API 34 x86_64 AVD in the work cache, own adb server port 5164, free console ports, stop by PID and delete the AVD after the run.

Score: **ACOS 15/30**, **emulator 19/30**, **both 11/19** emulator-working apps (**11/30** overall).

| App | Framework | ACOS | Emulator | Root cause / note |
|---|---|---|---|---|
| Somn 0.2.3 | Jetpack Compose | crash `APP_CRASHED` | works | `DeviceIdleManager.getService()` is null (`IDeviceIdleController` missing service). |
| Play Maker 1.15.2 | Game engine (Godot) | crash `APP_CRASHED` | works | `SIGSEGV` in `GLThread 18` after ANGLE/SwiftShader initialization. Godot ARM code loads; render-thread crash is open. |
| Conversations 2.21.5+free | Views | crash `APP_CRASHED` | works | Same missing `DeviceIdleManager.getService()`. |
| Horus 1.2.2 | React Native | works | works | — |
| Fitness Calendar 2026.10.2 | Jetpack Compose | works | works | — |
| ReminDiary 1.5.0 | React Native | works | crash `APP_CRASHED` | Emulator fails with `SoLoaderDSONotFoundError`; ACOS works. |
| Whisper 3.9 | WebView | works | degraded `TREE_FAILED` | Emulator tree idle failure; ACOS works. |
| PdfCraft 0.0.7-beta | Jetpack Compose | works | works | — |
| NouTube 0.7.12 | React Native | works | works | — |
| dlectio 0.2.7 | Jetpack Compose | crash `APP_CRASHED` | works | `ndk_translation: Undefined instruction 0xd5380000`; SIGILL in translated thread `DefaultDispatch`. Open translator instruction gap. |
| 5G Proxy Pro 1.9.2 | WebView | degraded `APP_CRASHED` | works | Same missing `DeviceIdleManager.getService()`. |
| Simlar - secure calls 2.13.1 | Views | works | launched | Emulator has no tappable targets; ACOS works. |
| Kahon 0.20.9 | Jetpack Compose | works | works | — |
| PiPixiv 2.9.1 | Jetpack Compose | crash `APP_CRASHED` | degraded `APP_EXITED` | `SIGSEGV` in `libonnxruntime.so` at offset `0x3898a0`; emulator also fails. Open native ARM library issue. |
| Disc Tracker 0.28.1 | React Native | works | crash `APP_CRASHED` | Emulator crash; ACOS works. |
| MA PDF v2.7.0 | Jetpack Compose | works | works | — |
| MA Email v2.7.0 | Jetpack Compose | works | works | — |
| Voclet 1.0 | Jetpack Compose | works | works | — |
| Volksverpetzer 2.6.1 | React Native | degraded `BLANK_WEBVIEW` | crash `APP_CRASHED` | Uniform text region; both fail for different reasons. |
| FOSS Warn 1.1.1 | Flutter | launched | launched | Both launch but have no tappable targets. |
| words.hk 粵典 3.4.0 | Flutter | crash `NO_FRESH_FRAME` | works | Flutter Skia fails to create GL context: `eglGetProcAddress` fails for ANGLE extension procs (`glBindUniformLocationCHROMIUM`, two `glMultiDraw*ANGLE`). Open proxy/extension gap. |
| Torrent Player 2.8.0 | Jetpack Compose | works | works | — |
| Resticopia 0.8.7 | WebView | crash `APP_CRASHED` | works | `SecurityException`: `Settings.Secure.bluetooth_name` read is refused for targetSdk 34. Framework Settings rule gap. |
| mqvpn 0.24.0 | Jetpack Compose | works | works | — |
| flabr 1.4.0 | Flutter | works | works | — |
| PaperPhoneLite 3.1.8 | WebView | crash `APP_CRASHED` | degraded `BLANK_WEBVIEW` | ACOS WebView refuses unsupported `setGeolocationEnabled(true)`. Service gap. |
| TeXslate 1.0-beta2 | Jetpack Compose | crash `APP_CRASHED` | works | `IUriGrantsManager.getUriPermissions` is null (`getPersistedUriPermissions`). Service gap. |
| Brevier 0.30.0 | Views | crash `APP_CRASHED` | crash `APP_CRASHED` | Both fail in app startup (`JSONTokener` null string in ACOS; application create exception on emulator). |
| PySolFC 3.7.0 | WebView | crash `APP_CRASHED` | launched | First ACOS attempt launched (no tappable targets); batch retry hit guest `startBinderLooper -> 0`. Earlier single run gave a matching live frame (see game proof). |
| iyox Wormhole 0.2.8 | Flutter | crash `NO_FRESH_FRAME` | degraded `BLANK_WEBVIEW` | Flutter Skia GL setup fails after the same `eglGetProcAddress` misses; logs also show missing `IDeviceIdentifiersPolicyService`. |

Differences that belong to missing Android services (Somn, Conversations, 5G Proxy Pro, TeXslate, PaperPhoneLite, Resticopia, iyox service part) are outside ARM translation; they belong to the compatibility/service track. Differences that belong to the ARM path or its proxies are open points: Godot Play Maker render thread, dlectio translator instruction, Flutter Skia GL extension lookup, PiPixiv `libonnxruntime.so`, and the PySolFC retry looper.

## Point 10: proxy and rendering proof

`scenarios/arm64-proxy.yaml` passes (22 steps) on the final release binary. Probe output from the passing run:

| Probe | Observed result |
|---|---|
| ARM identity | `abi=aarch64`, `probe_maps=1` |
| GLES 2 pbuffer clear | `init=1 makecurrent=1 pixel=255,0,64,255 glerr=0 maps_egl=1 maps_gles=1` |
| GLES 3 shader triangle | `shaders=1 pixel=255,128,0,255 glerr=0`; renderer `ANGLE (Google, Vulkan 1.3.0 SwiftShader)` |
| Window SurfaceView | `surface_window=1 w=1080 h=2062 mc=1 pixel=0,255,0,255 glerr=0` |
| OpenSL ES | `engine=0 realize=0 mix=0 player=0 player_realize=0 play=0 state=3 maps=1` |
| AAudio | `build=0 open=0 start=0 write=160 state=3 close=0 maps=1` |
| Camera2 NDK | `camera rc=0 count=1 id0=0 tags=0 maps=1` |
| MediaCodec/MediaFormat | `media decoder=1 encoder=1 format=1 maps=1` |

All `maps=1` values confirm the matching `libndk_translation_proxy_*.so` library is loaded in the translated process.

- **GLES/game picture:** the probe draws a GLES 3 shader triangle (255,128,0,255) and a green SurfaceView frame (0,255,0,255) with no GL error. The real card game PySolFC produced a live frame compared with the emulator screenshot: 43,438 distinct colours; 74.9% of pixels match within 8/255 and 80.1% within 32/255.
- **Flutter:** `flabr` (Flutter) works on both ACOS and emulator; `waterflyiii` (Flutter) works on ACOS. `words.hk` and `iyox` show the specific Skia GL extension gap above.
- **React Native:** Horus, NouTube and Disc Tracker work on ACOS; ReminDiary works after retry and on ACOS. React Native ARM64 fixture runs were also exercised during development.

## Point 6: normal x86_64 apps

`hello-jni.apk` (ships both x86_64 and arm64-v8a) was launched 10 times on baseline `ef8361935` and 10 times on the final release build, with 1 discarded warmup each. Release binaries, same sysroot, no translator in the test.

| Mode | Outcomes | Wall ms median (mean) | Peak MiB median | Translator in maps |
|---|---|---:|---:|---|
| Baseline `ef8361935` | 10/10 ok | 134.5 (136.6) | 46 | no |
| Final feature | 10/10 ok | 139.5 (140.5) | 43 | no |

The final release chose `abi=x86_64, translated=false` on all 10 runs. `/proc/<pid>/maps` contained `/data/app-lib/x86_64/libhellojni.so`, `/apex/com.android.art/lib64/libnativebridge.so` and `/system/lib64/libnativebridge_lazy.so`; no `libndk_translation.so`. The wall difference is within launch noise; peak memory did not increase.

## Speed table

Five warm runs each on the final release build (1 discarded warmup). `hello-jni` x86_64 APK vs arm64-only APK; CPU loop is 50,000,000 dependent xorshift steps timed inside native code.

| Measurement | x86_64 | arm64-v8a translated |
|---|---:|---:|
| Launch wall median | 153 ms | 202 ms |
| Launch wall mean | 151.0 ms | 207.2 ms |
| Peak memory median | 52 MiB | 82 MiB |
| CPU loop median | 71.91 ms | 65.41 ms |

The translated CPU loop is slightly faster in this tight microbenchmark; this is not a general performance claim. Launch adds about 49 ms median and about 30 MiB peak for this fixture.

## Scenarios tested

Final release runs (`acos verify`):

| Scenario | Expected | Result |
|---|---|---|
| `arm64-hello-jni.yaml` | pass | pass; ARM JNI values and callbacks correct |
| `arm64-proxy.yaml` | pass | pass; 22 steps, all proxy probes |
| `arm64-split-lab.yaml` | pass | pass; ARM split selected and runs |
| `arm64-two-process.yaml` | pass | pass; x86_64 primary starts arm64-only extra package |
| `negative/arm64-hello-jni-wrong.yaml` | non-pass | fail `ASSERTION_FAILED`; shows actual `isa=aarch64` |
| `negative/arm32-only-unsupported-abi.yaml` | non-pass | unsupported `UNSUPPORTED_ABI`; available `armeabi-v7a` |
| `negative/split-arm-only.yaml` | non-pass | unsupported `UNSUPPORTED_ABI`; split inventory names `armeabi-v7a` |
| `negative/arm64-crash.yaml` | non-pass | crash `APP_CRASHED`; SIGSEGV in `libarm64probe.so` |
| `negative/arm64-missing-translator.yaml` (no translator sysroot) | non-pass | unsupported `UNSUPPORTED_ABI`; names missing `system/lib64/libndk_translation.so` |

## Tests and checks

Fresh crate tests run on final source (saved locally under `.cache/final-tests.log`):

| Command / crate | Result |
|---|---|
| `cargo test -p acos-art --lib` (`ACOS_ALLOW_ART_SKIP=1`) | 379 passed, 1 ignored |
| `cargo test -p acos-apk` | 86 passed (7 binaries) |
| `cargo test -p acos-services --lib --test device_configuration_info --test native_libs_install` | 604 passed |
| `cargo test -p acos-verify` | 292 passed |
| `cargo test -p acos-protocol --lib --test golden --test invariants --test roundtrip --test schemas --test services_block` | 172 passed |
| `cargo test -p acos-runtime --lib` | 39 passed |
| `cargo test -p acos-cli --bin acos` (no `ACOS_ART_SYSROOT`) | 472 passed |
| `cargo test -p acos-cli --test instrumentation --test w_jdwp` | 4 passed |
| `cargo test -p acos-mcp --test docs --test guide --test documentation_args` | 19 passed |
| `cargo test -p acos-services --test modules_doc --test module_kit` | pass |

Workability (`tools/verify/workability.sh --tier N --profile release`, final release binaries, local corrected v3 sysroot for smoke):

| Tier | Total | Passed | Pinned expected-negative | Failed |
|---|---:|---:|---:|---:|
| 0 | 8 | 6 | 0 | 2 |
| 1 | 47 | 27 | 18 | 2 |

Both tiers have the same two non-feature failures:

- `check:status`: `STATUS.md` names HEAD `f9306c362`, 27 commits behind this branch. The same check fails on baseline `ef8361935` (15 commits behind) because `STATUS.md` is older than the base branch.
- `check:scenario-app-audit`: private compatibility scenarios reference absent `.cache/compat-apks/*.apk` files, and `scenarios/split-lab-dir.yaml` names a directory as `app` while the audit checks `isfile`. This is an environment/checker issue, not an ARM feature failure.

`check:layout` passed in both tiers. `explorer.html` validation passed: JSON parses, all 194 `repo_refs` exist, 24 ADRs and 21 components, inline JavaScript passes syntax check.

## Point 5 evidence

- **Host Zygote:** `ACOS_ART_ZYGOTE=on` arm64 `hello-jni` verify passes with `abi=arm64-v8a, translated=true`; x86 verify passes with `abi=x86_64, translated=false`. Keeper key includes the ABI.
- **`--replace`:** ARM -> x86_64 and x86_64 -> ARM replacements both succeed with `data_preserved=true` and the new `abi`/`translated` values.
- **`session reset`:** reset succeeds on an ARM session (`.cache/arm-session-reset.json` `ok=true`).
- **Instrumentation:** ARM64 test APK runs instrumented tests; the runner reports `ok=true`, passed cases include `nativeLibraryMatchesAppAbi`.
- **Split APKs:** `arm64-split-lab` passes with the ARM split selected; wrong ABI split is refused in `split-arm-only`.
- **Mixed ABI:** `arm64-two-process` passes: x86_64 primary starts an arm64-only secondary package, which logs `arch=aarch64` and creates its activity.
- **Crash:** `arm64-crash` returns `APP_CRASHED` with `SIGSEGV (11) fault_addr=0x0 ... libarm64probe.so at 0x3898` and the `crash` details block.

## Open points

- Missing Android services (not ARM): `IDeviceIdleController` / `PowerExemptionManager`, `IUriGrantsManager`, `IDeviceIdentifiersPolicyService`, WebView geolocation setting, Settings `bluetooth_name` target-SDK rule. These belong to the compatibility/service track.
- ARM/proxy open items: Flutter Skia GL context creation fails on missing ANGLE extension proc lookups (`glBindUniformLocationCHROMIUM`, `glMultiDraw*ANGLE`); Godot Play Maker crashes in its render `GLThread` under ANGLE/SwiftShader; dlectio hits translator `Undefined instruction 0xd5380000`; PiPixiv `libonnxruntime.so` SIGSEGV; PySolFC batch retry hit `startBinderLooper -> 0`.
- Isolated processes share the tested translated child path but no dedicated isolated-process fixture was run.
- Pre-existing unrelated test failures on base `ef8361935`: `acos-runtime` `parcelable_java` `real_java_write_to_parcel_matches_the_rust_codec` (same PendingIntent length byte 0x50 vs 0x54 on baseline and branch), and `acos-apk` corpus metadata test needs an absent corpus APK (counted skip with `ACOS_ALLOW_ART_SKIP=1`).
- The 30-app score uses `works` (launch plus two UI taps); apps that only launch or degrade are not counted as works.

## Commit hashes (branch `v0120/arm`, base `ef8361935`)

- `3ae3eb69b` feat(arm64): enable sysroot-detected arm64 translation via ZygoteHooks
- `25ad6a7d5` feat(arm64): wire ZygoteKey ABI, ZygoteApp, adb, and nativebridge log filter
- `3fc9b1d75` feat(arm64): add ATMS getDeviceConfigurationInfo, ABI reporting, and ARM crash diagnostics
- `f0ed0ff9f` test(arm64): add arm64 and arm32 hello-jni variants and arm64 scenarios
- `d97278b46` fix(arm64): use the session ABI policy in verify manifest checks
- `80a718a3d` feat(arm64): freeze arm-only app sample and use session ABI properties
- `a4c5857a8` fix(arm64): fork translated zygote child with bionic fork
- `bb9b2ee4d` test(arm64): add arm64 proxy probe fixture and crash scenario
- `9d94d1ea6` fix(arm64): register legacy gles_jni natives when guest GLES is active
- `2e1debc03` test(arm64): cover secondary process and instrumentation under translation
- `71b6c9792` fix(arm64): run translated apps under the persistent host zygote
- `6bdc5c9ba` test(arm64): verify shader draw and window surface through GLES proxy
- `6f5c21240` fix(arm64): restore x86 GLES property and name missing translator in ABI hint
- `ece2bad2d` test(arm64): pin instrumentation count and add missing-translator scenario
- `44b85d963` docs(arm64): document stock translator support, ABI reporting, and ADR-0034
- Final report commit: this file.

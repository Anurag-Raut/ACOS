# V012-SPLITS Plan and Report

## Plan

### Architecture check
No new daemon, process, or ACOS wire protocol is needed. Splits travel through the existing CLI/MCP/scenario/adb -> `acos serve` -> `acos-art` -> guest (`LaunchMain` + `acos-services`) path and stock Android `ApplicationInfo`/`PackageInfo`/`ComponentInfo` Binder fields.

### Places that currently assume one APK
1. `acos-apk` (`manifest.rs`, `apk.rs`, `error.rs`): parses one APK; omits `split`, `isFeatureSplit`, `configForSplit`, `uses-split`, `isSplitRequired`, `requiredSplitTypes`, `splitTypes`, `isolatedSplits`, `revisionCode`, `classLoaderName`, and component `splitName`.
2. `acos-services` (`pms.rs`, `parcelable.rs`, `value.rs`, `ams.rs`, `manifest_resolve.rs`, `native_libs.rs`, `host.rs`, `client_transaction.rs`): `InstalledPackage`/`ManifestDb`/`NativeLibInstall` accept one APK path; `AppInfo`/`PackageInfo`/`ComponentInfo` write null for `splitNames`, `splitSourceDirs`, `splitPublicSourceDirs`, `splitDependencies`, `splitRevisionCodes`, `splitClassLoaderNames`, `primaryCpuAbi`, and `splitName`; `FieldOp::SparseArray` only writes null.
3. `acos-art` (`main.rs`, `launch.rs`, `zygote_prod.rs`, `LaunchMain.java`): stages and ro-binds one base APK (`/data/app/<name>`), extracts native libs from one APK, passes single `sApk` to `LaunchMain.buildAppInfo()`.
4. `acos-cli` (`launch.rs`, `main.rs` inspect, `verify.rs`, `session.rs`, `live_registry.rs`, `engine/art.rs`, `engine/serve.rs`, `adb/package.rs`, `adb/am.rs`, `adb/mod.rs`): single `apk: PathBuf` in `LaunchArgs`/`InspectArgs`/`VerifyArgs`/`HeldArtSession`/`ArtSession`/`adb::Package`; `--replace` rejects changed APK/split paths; `adb` refuses `install-multiple` and `install-create/-write/-commit` and splits.
5. `acos-mcp` (`descriptors.rs`, `session_backend.rs`, `server.rs`) & `acos-protocol` (`scenario.rs`, `commands.rs`): `acos_launch` and scenario YAML take one `apk`/`app` string.
6. `acos-verify` (`backend.rs`, `executor.rs`, `verify.rs`, `manifest.rs`): checks `apk.is_file()` and loads one manifest.

### Data type
`acos_apk::PackageApks` (new `crates/acos-apk/src/splits.rs`):
- `base: PathBuf`, `splits: Vec<PathBuf>` (sorted by `splitName`, AOSP order), `selected: Vec<SplitChoice>`, `skipped: Vec<SplitChoice>`.
- Single-APK fast path: `PackageApks::single(path)` has empty `splits` (zero extra opens, zero extra memory or allocations).
- `resolve_package_inputs(inputs, selector, extract_dir)` accepts: 1 `.apk`, N `.apk` files, 1 `.apks`/`.xapk`/`.apkm` archive (streamed with entry-count/size limits, path-traversal and symlink refusal), or 1 directory of APKs (refusing ambiguity).
- `SplitSelector { abi: "x86_64", density_dpi, locale }` chooses matching ABI/density/locale config splits from multi-config archives/folders and reports selected vs skipped splits.

### Design (one path, AOSP-faithful)
1. **Validation (`acos-apk/src/splits.rs`)**: enforce AOSP `ApkLiteParseUtils` + `PackageInstallerSession` rules: exactly one base, matching package name + versionCode + signer certificates, no duplicate split name, `isSplitRequired`/`requiredSplitTypes`/`uses-split`/`configForSplit` completeness and acyclicity (`INSTALL_FAILED_MISSING_SPLIT`), package-wide ABI gate (`UNSUPPORTED_ABI` for ARM-only splits).
2. **Services (`acos-services`)**: extend `InstalledPackage::from_apks`, `ManifestDb::add_package_apks`, `native_libs::install_package`, and `manifest_resolve` to take base + `&[PathBuf]` splits (empty slice = existing single-APK path). Populate `splitNames` (sorted), `splitSourceDirs`, `splitPublicSourceDirs`, `splitRevisionCodes`, `splitClassLoaderNames`, `primaryCpuAbi`, `PRIVATE_FLAG_ISOLATED_SPLIT_LOADING`, `SparseArray<int[]>` `splitDependencies` (exact `SplitDependencyLoader` algorithm), and merged split components with `ComponentInfo.splitName`.
3. **Runtime (`acos-art` + `LaunchMain.java`)**: stage + ro-bind every split APK, extract `lib/x86_64/*.so` from all splits, add `split_apks` to `ZygoteKey`, forward split fields to `LaunchMain.buildAppInfo()`/`buildActivityInfoNamed()`/`providerList()` only when splits are non-empty so stock `LoadedApk` and `ResourcesManager` load split DEX, resources, assets, native libs, and isolated split classloaders.
4. **Surfaces (`acos-cli`, `acos-mcp`, `acos-protocol`, `acos-verify`, `adb`)**:
   - CLI: `acos launch <apks...>`, `acos inspect <apks...>`, `acos verify --apk <path> [--split <path>...]`.
   - Scenario YAML: `app` (`.apk`/archive/dir) + optional `splits: [...]`.
   - MCP closed schema: keep `apk: string` (now also accepting archive/dir) and add optional `splits: [string]`.
   - `--replace`: allow replacing a live session's guest for the same package with a different split set while keeping app data.
   - `adb`: implement `pm install-create`, `pm install-write`, `pm install-commit`, `pm install-abandon`, `pm install-multiple`, multi-line `pm path`, and split-aware `am start`.

## Result summary

| Area | Result |
|---|---|
| Architecture | Unchanged: one `PackageApks` path from CLI/MCP/scenario/ADB to services and ART guest; single-APK path uses `PackageApks::single` with empty splits. |
| Split scenarios | 4 positive release scenarios pass; 6 negative scenarios return their expected codes; 0 provenance warnings. |
| ADB | `install-multiple`, `install-create/-write/-commit`, `install-abandon`, multi-line `pm path`, and split-aware `am start` work; shell path checks return the Android error codes. |
| Real packages | Jellyfin Libre and Zulip Flutter launch to `first_frame`; Pocket Casts stops with an honest `UNSUPPORTED_ANDROID_API` for `IMediaRouterService.getSystemRoutes`. |
| Single-APK comparison | Current release vs installed 0.11.1: 301 vs 313 ms launch, 158 vs 170 ms boot, 259.2 vs 257.5 MiB session HWM sum (5 launches each). |
| Workability release | Tier 0 8/8 pass. Tier 1 47/47 items pass (29 pass, 18 pinned negative, 0 failed, 0 false pass). |
| Crate tests | All changed-crate targets pass after environment/prerequisite reruns except one pre-existing `acos-runtime` `parcelable_java` Notification case. |
| Docs and layout | MCP docs 1, guide 14, documentation_args 4, modules_doc 2 pass; `tools/verify/check-layout.sh` ok. |

## What works

### Inputs and checks

- `acos launch`, `acos inspect`, and `acos verify` accept one `.apk`, several APK paths, one `.apks`/`.xapk`/`.apkm` archive, or an unambiguous folder of APKs.
- Scenario YAML keeps `app` and adds `splits`. MCP keeps `apk` and adds `splits`, with closed schemas (`additionalProperties: false`) for `acos_inspect`, `acos_verify`, and `acos_launch`.
- Archives are streamed to disk with entry-count and size limits. Path traversal and symlink entries are refused before extraction (`APK_ARCHIVE_UNSAFE`).
- Validation follows the stock package/split rules: exactly one base, matching package name, version code, and signer, unique split names, required split/type/`uses-split` completeness, dependency acyclic checks, and the package-wide ABI gate.
- Archive selection uses `toc.pb`/manifest data and the Session display: x86_64 ABI, density for 420 dpi (xxhdpi), and locale `en`. The inspect/verify split report lists each selected and skipped split with its reason.

### Runtime and services

- `ApplicationInfo` and `PackageInfo` populate `splitNames`, `splitSourceDirs`, `splitPublicSourceDirs`, `splitRevisionCodes`, `splitClassLoaderNames`, `splitDependencies`, `isolatedSplits`, and split components with `splitName`.
- Split DEX, resources, assets, native libraries (x86_64), and feature-split components load through the stock ART framework. The isolated-split scenario loads the feature Activity in its own split ClassLoader (`isolated=true`).
- `--replace` keeps app data across a different split set. The probe started base + res + x86_64, wrote `files/probe.txt`, replaced with base + res + x86_64 + feature (`relaunch=true`, `data_preserved=true`), and the file survived; replacing with the `.apks` archive (5 selected, 3 skipped) kept the file too.

### ADB

Private ADB server on port 5157 (not port 5037), release CLI from `eb7709a1b`:

- `adb install-multiple base res x86 feature` -> `Success`.
- `pm path dev.acos.fixtures.splitlab` -> four `package:` lines (base, config.res, config.x86_64, feature).
- `am start -W -n dev.acos.fixtures.splitlab/.MainActivity` -> `Status: ok`, `LaunchState: COLD`, `TotalTime: 406`.
- `pm install-create -r` -> session `[2]`; four `pm install-write -S` streamed 16861/8605/12705/12691 bytes; `pm install-commit 2` -> `Success`. Session `[3]` abandoned with `Success`.
- Pushing the APKs to `/data/local/tmp` and running `pm install-multiple` through `adb shell`: base alone -> `INSTALL_FAILED_MISSING_SPLIT`; full set -> `Success`; ARM-only set -> `INSTALL_FAILED_NO_MATCHING_ABIS` with the ARM/x86_64 native-library message.

### Real packages

| Package | Inspect selection | Launch |
|---|---|---|
| Jellyfin Libre (`org.jellyfin.mobile` 2.7.3) | Selected `config.x86_64`, `config.xxhdpi`; 9 skipped | Pass, `first_frame` settled, 726 ms total, 555 ms boot, `org.jellyfin.mobile.MainActivity` |
| Pocket Casts (`au.com.shiftyjelly.pocketcasts` 8.26.4) | Selected `config.x86_64`, `config.xxhdpi`, `config.en`; 82 skipped | `APP_CRASHED`: honest `UNSUPPORTED_ANDROID_API` for `android.media.IMediaRouterService` code 12 (`getSystemRoutes`) inside `MainActivity.onCreate` |
| Zulip Flutter (`com.zulipmobile` 30.0.275) | Selected `config.x86_64`, `config.xxhdpi`, `config.en`; 81 skipped | Pass, `first_frame` settled, 877 ms total, 304 ms boot; first Activity is `com.android.permissioncontroller.permission.ui.GrantPermissionsActivity` (permission screen, not the app main Activity) |

Inspect replies for Pocket Casts and Zulip are capped by large component counts; the full local result file records the split selection above.

## Corrections made during verification

- `66d65e440`: `acos verify` pre-resolves archives/folders once and passes the original inputs; `verify_with_resolved` and `ResolvedInputs` preserve the split selection report and remove the false `SCENARIO_APP_OVERRIDDEN` warning.
- `ead1fd099`: mapped split error codes in `failure.rs` and fixed split-lab resource/signer fixtures.
- `209ad2b97`: selected the matching API-34 variant from bundletool `toc.pb` in `.apks` archives.
- `04acfcf55`: `tools/verify/workability.py` scenario app audit accepts APK directory app paths.
- `b732463a0`, `f264625db`: filled the new split fields in existing `PackageRecord`/test fixtures.
- `eb7709a1b`: recorded v0.12 split-APK status and limits in `STATUS.md`.

## Test results

### Split scenarios (release)

| Scenario | Status | Selected / skipped | Warnings |
|---|---|---|---|
| `scenarios/split-lab.yaml` | pass | 3 explicit / 0 | 0 |
| `scenarios/split-lab-archive.yaml` | pass | 5 (res, feature, x86_64, xxhdpi, en) / 3 (arm64_v8a, xhdpi, fr) | 0 |
| `scenarios/split-lab-dir.yaml` | pass | 3 / 0 | 0 |
| `scenarios/split-lab-isolated.yaml` | pass | 3 explicit / 0 | 0 |
| `negative/split-missing-required.yaml` | error `INSTALL_FAILED_MISSING_SPLIT` | - | 0 |
| `negative/split-wrong-signer.yaml` | error `APK_SPLIT_SIGNER_MISMATCH` | - | 0 |
| `negative/split-wrong-version.yaml` | error `APK_SPLIT_MISMATCH` | - | 0 |
| `negative/split-duplicate-name.yaml` | error `APK_SPLIT_INVALID` | - | 0 |
| `negative/split-arm-only.yaml` | unsupported `UNSUPPORTED_ABI` | - | 0 |
| `negative/split-archive-traversal.yaml` | error `APK_ARCHIVE_UNSAFE` | - | 0 |

### Crate tests

Full run at `04acfcf55`: `cargo test -p acos-apk -p acos-protocol -p acos-services -p acos-art -p acos-cli -p acos-mcp -p acos-verify -p acos-runtime --no-fail-fast -- --test-threads=4` (guarded).

| Crate | Full-run passed | Failed | Ignored |
|---|---:|---:|---:|
| `acos-apk` | 81 | 1 | 0 |
| `acos-art` | 454 | 2 | 1 |
| `acos-cli` | 624 | 6 | 32 |
| `acos-mcp` | 200 | 4 | 2 |
| `acos-protocol` | 186 | 0 | 0 |
| `acos-runtime` | 119 | 1 | 10 |
| `acos-services` | 1804 | 0 | 1 |
| `acos-verify` | 294 | 0 | 2 |

Targeted reruns resolved the environment/prerequisite failures:

- `acos-art` `cleanup::leak_scan_is_scoped_to_this_tests_own_processes`: 1 pass single-threaded; `shared_mount` shared-map test: 1 pass single-threaded.
- `acos-cli` `root::tests::the_sysroot_is_the_one_the_launcher_resolves`: 1 pass with `ACOS_ART_SYSROOT` unset (the test expects the unset path); `acos-mcp` `paths::tests::the_guest_sysroot_is_resolved_like_the_launcher_does`: 1 pass with `ACOS_ART_SYSROOT` unset.
- `acos-cli` `instrumentation`: 3 pass after `tools/fetch/fetch-androidx-test-deps.sh` and `tools/build/build-instrumented-tests.sh` built `testlab.apk` and `testlab-android-test.apk`.
- `acos-cli` `w_jdwp`: 1 pass after building debug `acos-netd`.
- `acos-mcp` `record`: 3 pass with `ACOS_BIN` pointing at the matching debug `acos` binary.
- `acos-apk --lib` with `ACOS_ALLOW_ART_SKIP=1`: 59 result + 1 counted skip (the corpus editor APK is absent under `.cache/corpus/k1/apks`; it is not in the working checkout). `acos-cli --test sandbox_s8` with `ACOS_ALLOW_ART_SKIP=1`: 7 result + 1 counted skip (live hostile gate `ACOS_S8_LIVE_HOSTILE=1` is opt-in).
- `acos-runtime` `parcelable_java`: 1 pass, 1 failure in the pre-existing `Notification (with a PendingIntent)` Java-vs-Rust byte comparison, unrelated to split fields.

### Single-APK speed and memory

5 launches of `fixtures/build/apps/counter.apk` each, release binaries, private runtime folders, warm daemon, unique Session per sample, same v0110 sysroot; medians:

| Metric | Current (`eb7709a1b`) | Installed 0.11.1 |
|---|---:|---:|
| Launch time (`result.timing.total_ms`) | 301 ms | 313 ms |
| Boot time (`boot_ms`) | 158 ms | 170 ms |
| CLI outer wall | 10369.9 ms | 10386.2 ms |
| CLI peak RSS (`ru_maxrss`) | 13.1 MiB | 12.9 MiB |
| `acos-art` launcher VmHWM | 20.0 MiB | 19.1 MiB |
| Guest `dalvikvm64` VmHWM | 235.6 MiB | 234.8 MiB |
| Launcher + descendant VmHWM sum | 259.2 MiB | 257.5 MiB |
| Session Controller RSS | 19.5 MiB | 20.9 MiB |

Outer wall includes the same 10-second client exit wait in both builds. Launch path time is not slower, and memory is within 1.7 MiB (0.7%) of the baseline.

### Workability and docs

- `tools/verify/workability.sh --tier 0 --profile release`: **8/8 pass** (`layout`, `status`, `silent-skips`, `protocol-tests`, `build`, `mcp-docs-tests`, `services-doc-tests`, `scenario-app-audit`).
- `tools/verify/workability.sh --tier 1 --profile release`: **47/47 items pass** (29 passed + 18 pinned negative scenarios, 0 failed, 0 skipped, 0 unsupported, 0 false pass, 0 expectation mismatch; includes `mcp:full` and `smoke:system-apps`). The first tier-1 run failed only `smoke:system-apps` because the worktree `.cache/art` link pointed at an older framework overlay; pointing the local worktree link at the v0110 sysroot fixed the prerequisite, with no product change.
- `cargo test -p acos-mcp --test docs --test guide --test documentation_args`: docs 1, guide 14, documentation_args 4 pass.
- `cargo test -p acos-services --test modules_doc`: 2 pass.
- `tools/verify/check-layout.sh`: ok (`check-private: ok`).

## Gaps and limits

- Pocket Casts cannot pass launch until `IMediaRouterService.getSystemRoutes` is implemented or handled; ACOS reports the real `UNSUPPORTED_ANDROID_API` error and crash detail instead of a pass.
- Zulip Flutter reaches the stock permission controller Activity, not its own main Activity; the split launch path succeeds but the app's permission flow is outside this feature.
- `adb shell pm install-multiple` accepts device paths under `/data/local/tmp` (after `adb push`); host paths passed directly to `adb shell` are refused by the existing shell path whitelist as intended. `adb install-multiple` client streaming works with host paths.
- `acos inspect` replies for very large split apps are capped; the full split selection is in the local full result file.
- The frozen Rust VM engine does not take split APKs; this feature targets the ART engine.
- Test prerequisites not committed as binaries: corpus editor APK under `.cache/corpus/k1/apks` is absent; `testlab` APKs are built by `tools/build/build-instrumented-tests.sh`; live hostile S8 is opt-in.
- Pre-existing failure: `crates/acos-runtime/tests/parcelable_java.rs` Notification-with-PendingIntent byte comparison.

## Commits (branch `v0120/splits`)

`aeb173d43` parse split manifests, validate sets, extract archives
`5fd0fda42` services split metadata, SparseArray codec, native libs
`d85bb1ef4` art staging, bind mounts, LaunchMain split wiring
`70f406c05` protocol/verify/MCP split inputs
`ec9b60aba` CLI launch/inspect/verify/serve/ADB splits
`c45b0a59e` split-lab fixture sources, build target, scenarios
`ead1fd099` split error-code mapping and fixture fixes
`209ad2b97` bundletool `toc.pb` variant selection
`ece99e21c` docs and `toc.pb` test
`b732463a0` test fixture split fields (part 1)
`f264625db` test fixture split fields (part 2)
`66d65e440` verify resolved-input report fix
`04acfcf55` workability APK-directory audit fix
`eb7709a1b` STATUS.md v0.12 update


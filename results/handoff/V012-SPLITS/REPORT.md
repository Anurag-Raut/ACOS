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

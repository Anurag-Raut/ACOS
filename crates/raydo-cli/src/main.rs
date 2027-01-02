//! The `raydo` command-line interface.
//!
//! Implements exactly one command so far: `raydo inspect <apk> [--json]`.
//! Unimplemented subcommands deliberately do not exist yet.

mod adb;
mod artifacts_gc;
mod bench;
mod bench_pool;
mod bench_sessions;
mod doctor;
mod engine;
mod failure;
mod frame_diff;
mod guide;
mod instrument;
mod launch;
mod live_registry;
mod native_inventory;
mod native_launch;
mod observe_tree;
mod parity;
mod prewarm;
mod provenance;
mod root;
mod sandbox_probe;
mod serve;
mod session;
mod trust;
mod verify;
mod view;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use raydo_apk::arsc::ResourceTable;
use raydo_apk::manifest::{Component, ComponentKind};
use raydo_apk::{Apk, ApkError};
use raydo_vm::{Vm, VmError, VmOptions};
use clap::{Parser, Subcommand};

/// `raydo artifacts <subcommand>`: the artifact collection, not one run.
#[derive(Debug, Subcommand)]
enum ArtifactsCommand {
    /// Prune old run directories under an artifacts root, keeping failures.
    Gc(artifacts_gc::ArtifactsGcArgs),
}
use serde::Serialize;
use serde_json::{json, Value};

/// Raydo — agent-native Android execution OS (static analysis front-end).
#[derive(Debug, Parser)]
#[command(
    name = "raydo",
    version,
    about,
    long_about = None,
    after_help = "Run `raydo guide [topic]` for the agent guide — the same text as the MCP `raydo_help` tool \
                  (`workflow`, `cli`, `scenarios`, `errors`, `limits`, `mcp`, or `all`)."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect an APK and print a static-analysis summary.
    Inspect(InspectArgs),
    /// Execute a DEX/APK's `main` on the Raydo Rust interpreter.
    RunDex(RunDexArgs),
    /// Boot an app and report the launch stage ladder.
    Launch(launch::LaunchArgs),
    /// Observe the latest completed frame of a session.
    Observe(session::ObserveArgs),
    /// Tap a point or a text label.
    Tap(session::TapArgs),
    /// Press a key code.
    Key(session::KeyArgs),
    /// Swipe between two points.
    Swipe(session::SwipeArgs),
    /// Scroll a vertical distance (a vertical MotionEvent DOWN/MOVE/UP sequence).
    Scroll(session::ScrollArgs),
    /// Type text into the focused editor (same path as `raydo session text`).
    Type(session::SessionTextArgs),
    /// Read the guest log buffer.
    Logs(session::LogsArgs),
    /// Run the local session daemon (unix socket) so the CLI is not stateless.
    Serve(serve::ServeArgs),
    /// Session daemon lifecycle: list, status, observe, tap, key, text, logs,
    /// reset, destroy. `text` types into the focused editor.
    Session {
        #[command(subcommand)]
        command: session::SessionCommand,
    },
    /// Run a YAML scenario and write an evidence-backed verdict.
    Verify(verify::VerifyArgs),
    /// Run a project's own instrumented tests (JUnit, Espresso) from its APKs.
    Test(instrument::TestArgs),
    /// Artifact collection maintenance (bounded evidence: prune old runs).
    Artifacts {
        #[command(subcommand)]
        command: ArtifactsCommand,
    },
    /// Static import inventory of guest `.so` files or an APK (no execution).
    NativeInventory(native_inventory::NativeInventoryArgs),
    /// Numerically compare two frames (per-pixel + structural diff).
    FrameDiff(frame_diff::FrameDiffArgs),
    /// Compare a real device's UI capture (or a recorded capture) with Raydo.
    Parity(parity::ParityArgs),
    /// Measure an Raydo V1 metric (BENCHMARKS.md §2/§5).
    Bench(bench::BenchArgs),
    /// Probe confinement capabilities and report which layers are active (JSON).
    SandboxProbe,
    /// Print the agent guide (same text as the MCP `raydo_help` tool).
    Guide(guide::GuideArgs),
    /// Preflight the host toolchain (SDK, JDK, helper, memory) before building.
    Doctor(doctor::DoctorArgs),
    /// Serve a 127.0.0.1-only, token-gated, view-only live view of live sessions.
    View(view::ViewArgs),
}

#[derive(Debug, clap::Args)]
struct RunDexArgs {
    /// Path to a `.dex`, `.apk`, or a directory containing `classes.dex`.
    path: PathBuf,

    /// Fully-qualified main class, e.g. `Main` or `com.example.Main`.
    #[arg(long, default_value = "Main")]
    main: String,

    /// Emit the standard Raydo JSON response envelope instead of text.
    #[arg(long)]
    json: bool,

    /// A program argument passed to `main(String[])` (repeatable).
    #[arg(long = "arg")]
    args: Vec<String>,

    /// Core-library provider: `bootstrap` (Rust built-ins) or `real`
    /// (the real Android 14 boot-classpath DEX).
    #[arg(long, default_value = "bootstrap")]
    corelib: String,

    /// Boot-classpath cache directory (default: `.cache/boot/android-34`).
    #[arg(long = "boot-dir")]
    boot_dir: Option<PathBuf>,

    /// Record every native invocation and emit `natives.tsv`.
    #[arg(long = "trace-natives")]
    trace_natives: bool,

    /// Where to write the native trace (implies `--trace-natives`).
    #[arg(long = "trace-natives-file")]
    trace_natives_file: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct InspectArgs {
    /// Path(s) to the APK(s), `.apks`/`.xapk`/`.apkm` archive, or APK directory to inspect.
    #[arg(required = true, value_name = "APK")]
    apks: Vec<PathBuf>,

    /// Target display density (dpi) for selecting config splits from an archive or directory.
    #[arg(long, default_value_t = 420)]
    density: u32,

    /// Target locale for selecting config splits from an archive or directory.
    #[arg(long, default_value = "en")]
    locale: String,

    /// Emit the standard Raydo JSON response envelope instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Serialize)]
struct Envelope {
    request_id: String,
    ok: bool,
    status: &'static str,
    backend: &'static str,
    fidelity: &'static str,
    capabilities_used: Vec<&'static str>,
    error: Option<ErrorObj>,
    result: Option<Value>,
    metrics: Metrics,
}

#[derive(Debug, Clone, Serialize)]
struct ErrorObj {
    code: String,
    message: String,
}

#[derive(Debug, Serialize)]
struct Metrics {
    wall_ms: u128,
}

const FIDELITY: &str = "static-analysis";
const BACKEND: &str = "raydo-native";

fn main() -> ExitCode {
    failure::install_panic_hook();
    // Confined native session child: parse and confine before any thread (the
    // daemon re-execs `raydo --confined-child --rw … --ro …`).
    if let Some(profile) = serve::confined_child_profile() {
        return serve::run_confined_child(profile);
    }
    // A harness panic must still produce a structured HOST_PANIC envelope and a
    // normal nonzero exit, never rc 101 with empty stderr (W43 saw nine of
    // those during the ENOSPC window).
    let dispatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Test seam: prove the panic hook + exit path without a real bug.
        if std::env::var("RAYDO_FAULT_INJECT").as_deref() == Ok("panic") {
            panic!("injected panic (W46 test seam)");
        }
        let cli = Cli::parse();
        match cli.command {
            Command::Inspect(args) => inspect(args),
            Command::RunDex(args) => run_dex(args),
            Command::Launch(args) => launch::run(args),
            Command::Observe(args) => session::observe(args),
            Command::Tap(args) => session::tap(args),
            Command::Key(args) => session::key(args),
            Command::Swipe(args) => session::swipe(args),
            Command::Scroll(args) => session::scroll(args),
            Command::Type(args) => session::session(session::SessionCommand::Text(args)),
            Command::Logs(args) => session::logs(args),
            Command::Serve(args) => serve::run(args),
            Command::Session { command } => session::session(command),
            Command::Verify(args) => verify::run(args),
            Command::Test(args) => instrument::run(args),
            Command::Artifacts { command } => match command {
                ArtifactsCommand::Gc(args) => artifacts_gc::run(args),
            },
            Command::FrameDiff(args) => frame_diff::run(args),
            Command::Parity(args) => parity::run(args),
            Command::Bench(args) => bench::run(args),
            Command::NativeInventory(args) => native_inventory::run(args),
            Command::SandboxProbe => sandbox_probe::run(),
            Command::Guide(args) => guide::run(args),
            Command::Doctor(args) => doctor::run(args),
            Command::View(args) => view::run(args),
        }
    }));
    match dispatch {
        Ok(code) => code,
        // The hook already wrote the HOST_PANIC envelope to stderr.
        Err(_) => ExitCode::FAILURE,
    }
}

fn inspect(args: InspectArgs) -> ExitCode {
    let request_id = new_request_id();
    let started = Instant::now();

    match load_and_build(&args.apks, args.density, &args.locale) {
        Ok(result) => {
            let metrics = Metrics {
                wall_ms: started.elapsed().as_millis(),
            };
            if args.json {
                let result = bounded_inspect_result(result);
                let envelope = Envelope {
                    request_id,
                    ok: true,
                    status: "pass",
                    backend: BACKEND,
                    fidelity: FIDELITY,
                    capabilities_used: vec!["apk.inspect"],
                    error: None,
                    result: Some(result),
                    metrics,
                };
                print_json(&envelope);
            } else {
                print_text(&result);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            let error = ErrorObj {
                code: err.code().to_string(),
                message: err.message().to_string(),
            };
            if args.json {
                let envelope = Envelope {
                    request_id,
                    ok: false,
                    status: "error",
                    backend: BACKEND,
                    fidelity: FIDELITY,
                    capabilities_used: vec!["apk.inspect"],
                    error: Some(error.clone()),
                    result: None,
                    metrics: Metrics {
                        wall_ms: started.elapsed().as_millis(),
                    },
                };
                print_json(&envelope);
            } else {
                eprintln!("error: {}: {}", error.code, error.message);
            }
            ExitCode::FAILURE
        }
    }
}

fn load_and_build(paths: &[PathBuf], density_dpi: u32, locale: &str) -> Result<Value, ApkError> {
    struct InspectExtractDir(PathBuf);
    impl Drop for InspectExtractDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let is_single_plain = paths.len() == 1
        && paths[0].is_file()
        && !raydo_apk::is_archive_path(&paths[0]);
    let mut _extract_guard: Option<InspectExtractDir> = None;
    let (base_path, split_paths, selected_splits, skipped_splits) = if is_single_plain {
        (paths[0].clone(), Vec::new(), Vec::new(), Vec::new())
    } else {
        let needs_extract = paths.iter().any(|p| raydo_apk::is_archive_path(p));
        let extract_dir = if needs_extract {
            let root = std::env::var_os("RAYDO_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    paths[0]
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(std::path::Path::to_path_buf)
                })
                .unwrap_or_else(std::env::temp_dir);
            let dir = root.join(format!(
                ".raydo-inspect-splits-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).map_err(|e| {
                ApkError::new(
                    raydo_apk::error::APK_IO,
                    format!("cannot create {}: {e}", dir.display()),
                )
            })?;
            Some(InspectExtractDir(dir))
        } else {
            None
        };
        let abi_policy = crate::root::abi_policy();
        let selector = raydo_apk::SplitSelector::from_policy(&abi_policy, density_dpi, locale);
        let resolved = raydo_apk::resolve_package_inputs(
            paths,
            &selector,
            extract_dir.as_ref().map(|d| d.0.as_path()),
        )?;
        _extract_guard = extract_dir;
        (
            resolved.apks.base,
            resolved.apks.splits,
            resolved.apks.selected,
            resolved.apks.skipped,
        )
    };

    let apk = Apk::open(&base_path)?;
    let manifest = apk.manifest()?;
    let mut opened_splits: Vec<(PathBuf, Apk, raydo_apk::manifest::Manifest)> =
        Vec::with_capacity(split_paths.len());
    for split_path in &split_paths {
        let split_apk = Apk::open(split_path)?;
        let split_manifest = split_apk.manifest()?;
        opened_splits.push((split_path.clone(), split_apk, split_manifest));
    }
    let abi_policy = crate::root::abi_policy();
    if !opened_splits.is_empty()
        || manifest.is_split_required
        || !manifest.required_split_types.is_empty()
    {
        let mut all_opened = Vec::with_capacity(1 + opened_splits.len());
        all_opened.push((base_path.clone(), &apk, manifest.clone()));
        for (path, split_apk, split_manifest) in &opened_splits {
            all_opened.push((path.clone(), split_apk, split_manifest.clone()));
        }
        raydo_apk::splits::validate_opened_apks_with_policy(&all_opened, &abi_policy)?;
    }

    let resources = apk.resources()?;
    let res_ref: Option<&ResourceTable> = resources.as_ref();

    let label = manifest.app_label(res_ref);
    let mut launcher = manifest.launcher_activity().map(|c| c.name.clone());

    let mut activities = components_json(&manifest.activities, res_ref, None);
    let mut services = components_json(&manifest.services, res_ref, None);
    let mut receivers = components_json(&manifest.receivers, res_ref, None);
    let mut providers = components_json(&manifest.providers, res_ref, None);

    let mut dex_files: Vec<Value> = apk
        .dex_files
        .iter()
        .map(|d| json!({"name": d.name, "size": d.size}))
        .collect();

    let mut native_abis_set: std::collections::BTreeSet<String> =
        apk.native_abis().into_iter().collect();
    let mut native_libs: Vec<Value> = apk
        .native_libs
        .iter()
        .flat_map(|(abi, libs)| {
            let abi = abi.clone();
            libs.iter()
                .map(move |l| json!({"abi": abi, "name": l.name, "size": l.size}))
        })
        .collect();
    let mut provided_host_libs: std::collections::BTreeSet<String> = apk
        .native_libs
        .get(raydo_apk::HOST_ABI)
        .into_iter()
        .flatten()
        .map(|l| l.name.rsplit('/').next().unwrap_or(&l.name).to_string())
        .collect();

    let mut assets: Vec<Value> = apk
        .assets
        .iter()
        .map(|a| json!({"name": a.name, "size": a.size}))
        .collect();

    let mut total_size = apk.raw_bytes().len();
    let mut total_entries = apk.entries.len();
    let mut split_summaries: Vec<Value> = Vec::with_capacity(opened_splits.len());

    for (_, split_apk, split_manifest) in &opened_splits {
        total_size += split_apk.raw_bytes().len();
        total_entries += split_apk.entries.len();
        let split_res = split_apk.resources().ok().flatten();
        let split_res_ref = split_res.as_ref().or(res_ref);
        let split_name = split_manifest.split.as_deref();
        if launcher.is_none() {
            launcher = split_manifest.launcher_activity().map(|c| c.name.clone());
        }
        activities.extend(components_json(
            &split_manifest.activities,
            split_res_ref,
            split_name,
        ));
        services.extend(components_json(
            &split_manifest.services,
            split_res_ref,
            split_name,
        ));
        receivers.extend(components_json(
            &split_manifest.receivers,
            split_res_ref,
            split_name,
        ));
        providers.extend(components_json(
            &split_manifest.providers,
            split_res_ref,
            split_name,
        ));
        for d in &split_apk.dex_files {
            dex_files.push(json!({"name": d.name, "size": d.size, "split": split_name}));
        }
        native_abis_set.extend(split_apk.native_abis());
        for (abi, libs) in &split_apk.native_libs {
            for l in libs {
                if abi == raydo_apk::HOST_ABI {
                    provided_host_libs
                        .insert(l.name.rsplit('/').next().unwrap_or(&l.name).to_string());
                }
                native_libs.push(json!({"abi": abi, "name": l.name, "size": l.size, "split": split_name}));
            }
        }
        for a in &split_apk.assets {
            assets.push(json!({"name": a.name, "size": a.size, "split": split_name}));
        }
        split_summaries.push(json!({
            "name": split_manifest.split,
            "path": split_apk.source,
            "size_bytes": split_apk.raw_bytes().len(),
            "revision_code": split_manifest.revision_code,
            "is_feature_split": split_manifest.is_feature_split,
            "config_for_split": split_manifest.config_for_split,
            "uses_splits": split_manifest.uses_split_names,
            "native_abis": split_apk.native_abis(),
            "dex_count": split_apk.dex_files.len(),
        }));
    }

    let components = json!({
        "activities": activities,
        "services": services,
        "receivers": receivers,
        "providers": providers,
    });

    let resource_summary = match res_ref {
        Some(res) => json!({
            "present": true,
            "packages": res.packages.len(),
            "entries": res.entry_count(),
            "type_specs": res.packages.iter().map(|p| p.type_specs.len()).sum::<usize>(),
            "global_strings": res.global_strings.len(),
            "types": res.type_summary().iter().map(|(name, count)| {
                json!({"name": name, "entries": count})
            }).collect::<Vec<_>>(),
        }),
        None => json!({
            "present": false,
            "packages": 0,
            "entries": 0,
            "type_specs": 0,
            "global_strings": 0,
            "types": [],
        }),
    };

    let flutter = raydo_jni::flutter::detect(&base_path).ok().flatten();
    let flutter_json = match &flutter {
        Some(info) => json!({
            "detected": true,
            "engine_abis": info.engine_abis,
            "snapshot_abis": info.snapshot_abis,
            "has_flutter_assets": info.has_flutter_assets,
        }),
        None => json!({"detected": false}),
    };

    let merged_abis: Vec<String> = native_abis_set.into_iter().collect();
    let selected_abi = abi_policy
        .select(&merged_abis)
        .or_else(|| string_abis_first(merged_abis.clone(), raydo_apk::HOST_ABI));
    let mut provided_selected_libs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some(ref abi) = selected_abi {
        if let Some(libs) = apk.native_libs.get(abi) {
            for l in libs {
                provided_selected_libs.insert(l.name.rsplit('/').next().unwrap_or(&l.name).to_string());
            }
        }
        for (_, split_apk, _) in &opened_splits {
            if let Some(libs) = split_apk.native_libs.get(abi) {
                for l in libs {
                    provided_selected_libs.insert(l.name.rsplit('/').next().unwrap_or(&l.name).to_string());
                }
            }
        }
    }
    let _ = provided_host_libs;
    let (native_lib_abi, native_lib_warnings) = match selected_abi.clone() {
        Some(abi) => {
            let mut warnings = raydo_apk::missing_native_libs(&apk, &abi);
            for (_, split_apk, _) in &opened_splits {
                warnings.extend(raydo_apk::missing_native_libs(split_apk, &abi));
            }
            if !opened_splits.is_empty() {
                warnings.retain(|w| !provided_selected_libs.contains(&w.lib));
            }
            let json: Vec<Value> = warnings
                .iter()
                .map(|w| {
                    json!({
                        "code": w.code,
                        "lib": w.lib,
                        "abi": w.abi,
                        "source": w.source,
                        "referenced_by": w.referenced_by,
                    })
                })
                .collect();
            (Some(abi), json)
        }
        None => (None, Vec::new()),
    };
    let run_abi = selected_abi
        .clone()
        .unwrap_or_else(|| raydo_apk::HOST_ABI.to_string());
    let run_translated = run_abi == raydo_apk::ARM64_ABI;

    let mut result = json!({
        "apk_path": apk.source,
        "abi": run_abi,
        "translated": run_translated,
        "supported_abis": abi_policy.supported_abis(),
        "flutter": flutter_json,
        "native_lib_check": {
            "abi": native_lib_abi,
            "warnings": native_lib_warnings,
            "platform_libs_ignored": raydo_apk::SYSTEM_LIBS.len(),
        },
        "apk_size_bytes": total_size,
        "zip_entries": total_entries,
        "package": manifest.package,
        "version_code": manifest.version_code,
        "version_code_major": manifest.version_code_major,
        "version_name": manifest.version_name,
        "min_sdk": manifest.min_sdk,
        "target_sdk": manifest.target_sdk,
        "max_sdk": manifest.max_sdk,
        "compile_sdk": manifest.compile_sdk,
        "label": label,
        "application": {
            "name": manifest.application.name,
            "debuggable": manifest.application.debuggable,
            "allow_backup": manifest.application.allow_backup,
            "extract_native_libs": manifest.application.extract_native_libs,
            "theme": manifest.application.theme,
            "process": manifest.application.process,
        },
        "launcher_activity": launcher,
        "permissions": manifest.uses_permissions.iter().map(|p| json!({
            "name": p.name,
            "max_sdk": p.max_sdk,
        })).collect::<Vec<_>>(),
        "uses_features": manifest.uses_features.iter().map(|f| json!({
            "name": f.name,
            "required": f.required,
            "version": f.version,
        })).collect::<Vec<_>>(),
        "components": components,
        "dex_files": dex_files,
        "native_abis": merged_abis,
        "native_libs": native_libs,
        "assets": assets,
        "signing": apk.signing,
        "resources": resource_summary,
    });
    if !split_summaries.is_empty() || !selected_splits.is_empty() || !skipped_splits.is_empty() {
        result["splits"] = json!(split_summaries);
        result["isolated_splits"] = json!(manifest.isolated_splits);
        if !selected_splits.is_empty() {
            result["selected_splits"] = json!(selected_splits);
        }
        if !skipped_splits.is_empty() {
            result["skipped_splits"] = json!(skipped_splits);
        }
    }
    Ok(result)
}

fn components_json(
    components: &[Component],
    res: Option<&ResourceTable>,
    split_name: Option<&str>,
) -> Vec<Value> {
    components
        .iter()
        .map(|c| {
            let label = c.label.clone().or_else(|| {
                c.label_ref
                    .and_then(|id| res.and_then(|r| r.resolve_string(id)))
            });
            let mut item = json!({
                "kind": kind_name(c.kind),
                "name": c.name,
                "exported": c.exported,
                "enabled": c.enabled,
                "launch_mode": c.launch_mode,
                "process": c.process,
                "permission": c.permission,
                "label": label,
                "target_activity": c.target_activity,
                "intent_filters": c.intent_filters.iter().map(|f| json!({
                    "actions": f.actions,
                    "categories": f.categories,
                    "data": f.data.iter().map(|d| json!({
                        "scheme": d.scheme,
                        "host": d.host,
                        "port": d.port,
                        "path": d.path,
                        "path_prefix": d.path_prefix,
                        "path_pattern": d.path_pattern,
                        "mime_type": d.mime_type,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            });
            if let Some(split) = split_name.or(c.split_name.as_deref()) {
                item["split_name"] = json!(split);
            }
            item
        })
        .collect()
}

/// The ABI the native-library cross-check runs against: `preferred` when the
/// APK ships it (the ABI Raydo will execute), else the APK's first sorted ABI.
fn string_abis_first(abis: Vec<String>, preferred: &str) -> Option<String> {
    if abis.iter().any(|abi| abi == preferred) {
        return Some(preferred.to_string());
    }
    abis.into_iter().next()
}

fn kind_name(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Activity => "activity",
        ComponentKind::ActivityAlias => "activity_alias",
        ComponentKind::Service => "service",
        ComponentKind::Receiver => "receiver",
        ComponentKind::Provider => "provider",
    }
}

/// Peak resident set size in KiB (Linux `/proc/self/status` `VmHWM`).
fn peak_rss_kb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            if let Some(kb) = rest.split_whitespace().next() {
                return kb.parse().unwrap_or(0);
            }
        }
    }
    0
}

pub(crate) fn new_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("req_{:x}_{:x}", std::process::id(), nanos)
}

fn load_dex_images(path: &PathBuf) -> Result<Vec<Vec<u8>>, String> {
    if path.is_dir() {
        let mut out = Vec::new();
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| format!("read dir {path:?}: {e}"))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "dex").unwrap_or(false))
            .collect();
        entries.sort();
        for p in entries {
            out.push(std::fs::read(&p).map_err(|e| format!("read {p:?}: {e}"))?);
        }
        if out.is_empty() {
            return Err(format!("no .dex files in {path:?}"));
        }
        return Ok(out);
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some("apk") | Some("zip") => {
            let apk = Apk::open(path).map_err(|e| format!("open apk: {e}"))?;
            let mut out = Vec::new();
            for d in &apk.dex_files {
                if let Some(b) = apk.dex_bytes(&d.name) {
                    out.push(b.to_vec());
                }
            }
            if out.is_empty() {
                return Err("apk contains no dex".to_string());
            }
            Ok(out)
        }
        _ => {
            let b = std::fs::read(path).map_err(|e| format!("read {path:?}: {e}"))?;
            Ok(vec![b])
        }
    }
}

fn run_dex(args: RunDexArgs) -> ExitCode {
    let request_id = new_request_id();
    let started = Instant::now();

    let corelib = match raydo_vm::CoreLib::parse(&args.corelib) {
        Some(c) => c,
        None => {
            return run_error(
                &request_id,
                args.json,
                "VM_INTERNAL",
                &format!(
                    "unknown --corelib value {:?} (expected bootstrap|real)",
                    args.corelib
                ),
                None,
                started,
            )
        }
    };

    let options = VmOptions {
        heap_max_bytes: std::env::var("RAYDO_HEAP_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256 * 1024 * 1024),
        gc_stress: std::env::var_os("RAYDO_GC_STRESS").is_some(),
        corelib,
        boot_dir: args.boot_dir.clone(),
        trace_natives: args.trace_natives || args.trace_natives_file.is_some(),
    };

    let images = match load_dex_images(&args.path) {
        Ok(i) => i,
        Err(msg) => return run_error(&request_id, args.json, "VM_INTERNAL", &msg, None, started),
    };
    let image_read_ms = started.elapsed().as_millis();

    let vm_started = Instant::now();
    let mut vm = match Vm::new(options) {
        Ok(v) => v,
        Err(e) => {
            return run_error(
                &request_id,
                args.json,
                e.code(),
                &e.to_string(),
                None,
                started,
            )
        }
    };
    let vm_new_ms = vm_started.elapsed().as_millis();
    for img in images {
        match raydo_dex::DexFile::parse(img) {
            Ok(dex) => {
                vm.add_dex(dex);
            }
            Err(e) => {
                return run_error(
                    &request_id,
                    args.json,
                    "DEX_LOAD_ERROR",
                    &format!("{e}"),
                    None,
                    started,
                )
            }
        }
    }

    let startup_ms = started.elapsed().as_millis();
    let run_started = Instant::now();
    let outcome = vm.run(&args.main, &args.args);
    let run_ms = run_started.elapsed().as_millis();
    let wall_ms = started.elapsed().as_millis();
    let m = &outcome.metrics;

    if let Some(path) = &args.trace_natives_file {
        if let Some(tr) = &vm.native_trace {
            let _ = std::fs::write(path, tr.to_tsv());
        }
    }
    if args.trace_natives && args.trace_natives_file.is_none() {
        if let Some(tr) = &vm.native_trace {
            eprint!("{}", tr.to_tsv());
        }
    }

    if !args.json {
        use std::io::Write;
        let _ = std::io::stdout().write_all(outcome.stdout.as_bytes());
        let _ = std::io::stderr().write_all(outcome.stderr.as_bytes());
        return ExitCode::from(outcome.exit_code.clamp(0, 255) as u8);
    }

    let result = json!({
        "exit_code": outcome.exit_code,
        "stdout": outcome.stdout,
        "stderr": outcome.stderr,
        "uncaught_exception": outcome.uncaught.as_ref().map(|u| json!({
            "class": u.class,
            "message": u.message,
            "stack": u.stack,
        })),
    });

    if outcome.exit_code == 70 && outcome.uncaught.is_none() {
        // Prefer the typed error so host ceilings and future codes surface
        // verbatim (`HOST_MEMORY_LIMIT`, `TIMEOUT`) instead of `VM_INTERNAL`.
        let (code, message) = match &outcome.vm_error {
            Some(e) => (e.code().to_string(), e.to_string()),
            None => parse_vm_error(&outcome.stderr),
        };
        let details = outcome.vm_error.as_ref().and_then(vm_error_details);
        return run_error(&request_id, true, &code, &message, details, started);
    }

    let envelope = json!({
        "request_id": request_id,
        "ok": true,
        "status": "pass",
        "backend": "raydo-native",
        "fidelity": "native-runtime",
        "capabilities_used": ["dex.run"],
        "error": Value::Null,
        "result": result,
        "metrics": {
            "wall_ms": wall_ms,
            "startup_ms": startup_ms,
            "image_read_ms": image_read_ms,
            "vm_new_ms": vm_new_ms,
            "dex_parse_ms": startup_ms.saturating_sub(image_read_ms + vm_new_ms),
            "run_ms": run_ms,
            "peak_rss_kb": peak_rss_kb(),
            "instructions": m.instructions,
            "invokes": m.invokes,
            "allocations": m.allocations,
            "gc_count": m.gc_count,
            "gc_ms": m.gc_ms,
            "heap_peak_bytes": m.heap_peak_bytes,
            "classes_loaded": m.classes_loaded,
            "clinit_count": m.clinit_count,
            "natives_registered": vm.natives.len(),
        },
    });
    print_json(&envelope);
    ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
}

fn parse_vm_error(stderr: &str) -> (String, String) {
    let line = stderr.lines().next().unwrap_or("");
    let body = line.strip_prefix("raydo-vm error: ").unwrap_or(line);
    if let Some(rest) = body.strip_prefix("UNSUPPORTED_JAVA_API") {
        return (
            "UNSUPPORTED_JAVA_API".to_string(),
            rest.trim_start_matches([':', ' ']).trim().to_string(),
        );
    }
    if let Some(rest) = body.strip_prefix("UNSUPPORTED_BYTECODE") {
        return (
            "UNSUPPORTED_BYTECODE".to_string(),
            rest.trim_start_matches([':', ' ']).trim().to_string(),
        );
    }
    ("VM_INTERNAL".to_string(), body.to_string())
}

fn run_error(
    request_id: &str,
    json: bool,
    code: &str,
    message: &str,
    details: Option<Value>,
    started: Instant,
) -> ExitCode {
    if json {
        let status = if code.starts_with("UNSUPPORTED") {
            "unsupported"
        } else {
            "error"
        };
        let envelope = json!({
            "request_id": request_id,
            "ok": false,
            "status": status,
            "backend": "raydo-native",
            "fidelity": "native-runtime",
            "capabilities_used": ["dex.run"],
            "error": { "code": code, "message": message, "details": details },
            "result": Value::Null,
            "metrics": { "wall_ms": started.elapsed().as_millis() },
        });
        print_json(&envelope);
    } else {
        eprintln!("raydo-vm error: {code}: {message}");
    }
    ExitCode::from(70u8)
}

#[allow(dead_code)]
fn vm_error_details(e: &VmError) -> Option<Value> {
    match e {
        VmError::UnsupportedApi { api, at } => Some(json!({"api": api, "at": at})),
        VmError::UnsupportedBytecode { opcode, at } => Some(json!({"opcode": opcode, "at": at})),
        _ => None,
    }
}

pub(crate) fn print_json<T: Serialize>(envelope: &T) {
    let value = prepare_reply(envelope);
    match serde_json::to_string_pretty(&value) {
        Ok(s) => println!("{s}"),
        Err(e) => eprintln!("error: failed to serialize JSON envelope: {e}"),
    }
}

fn cli_cache_root() -> PathBuf {
    std::env::var_os("RAYDO_ARTIFACTS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".cache/raydo"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("raydo"))
}

fn safe_reply_id(id: &str) -> String {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "cli".to_string()
    } else {
        safe
    }
}

fn reply_artifacts_dir(value: &Value, session: &str) -> PathBuf {
    let result = value.get("result");
    if let Some(dir) = result
        .and_then(|result| result.get("artifacts_dir"))
        .and_then(Value::as_str)
    {
        return PathBuf::from(dir);
    }
    if let Some(tree_path) = result
        .and_then(|result| result.get("tree_path"))
        .and_then(Value::as_str)
    {
        let path = std::path::Path::new(tree_path);
        if let Some(tree_dir) = path.parent() {
            if tree_dir.file_name().and_then(|name| name.to_str()) == Some("tree") {
                if let Some(artifacts) = tree_dir.parent() {
                    return artifacts.to_path_buf();
                }
            }
        }
        if let Some(parent) = path.parent() {
            return parent.to_path_buf();
        }
    }
    cli_cache_root()
        .join("sessions")
        .join(safe_reply_id(session))
}

fn write_inspect_full_result(result: &Value) -> std::io::Result<PathBuf> {
    let dir = cli_cache_root().join("inspect");
    std::fs::create_dir_all(&dir)?;
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let package = result
        .get("package")
        .and_then(Value::as_str)
        .unwrap_or("apk");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "{}-{}-{nanos}.json",
        safe_reply_id(package),
        std::process::id()
    ));
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(result).map_err(std::io::Error::other)?,
    )?;
    Ok(path)
}

fn bounded_inspect_result(result: Value) -> Value {
    let pretty_len = serde_json::to_string_pretty(&result)
        .map(|text| text.len())
        .unwrap_or(0);
    if pretty_len <= raydo_protocol::reply::MAX_REPLY_BYTES {
        return result;
    }
    let mut summary = raydo_protocol::reply::inspect_summary(&result)
        .map(Value::Object)
        .unwrap_or_else(|| json!({}));
    if let Some(object) = summary.as_object_mut() {
        object.insert("reply_capped".into(), json!(true));
        object.insert(
            "cap_bytes".into(),
            json!(raydo_protocol::reply::MAX_REPLY_BYTES),
        );
        object.insert(
            "note".into(),
            json!(
                "the full inspect result exceeded the reply cap; the scalar summary is inline and the full JSON is at full_result_path"
            ),
        );
    }
    match write_inspect_full_result(&result) {
        Ok(path) => summary["full_result_path"] = json!(path.display().to_string()),
        Err(error) => summary["full_result_error"] = json!(error.to_string()),
    }
    summary
}

/// REL3C: the CLI's `--json` output uses exactly the MCP reply rule.
///
/// A tree-bearing reply is compacted to the visible `text`/`content_desc` nodes
/// in reading order, paged with `cursor` when long, and the full tree is
/// written under the per-session artifacts directory named by `tree_path`. The
/// hard cap is the same [`raydo_protocol::reply::MAX_REPLY_BYTES`] used by every
/// MCP tool; the CLI has no separate "print everything" mode because an agent
/// reading `--json` is the consumer that overflows. A caller that needs the
/// whole tree reads the path; a caller that needs the whole verdict reads
/// `verdict.json`.
fn prepare_reply<T: Serialize>(envelope: &T) -> Value {
    let mut value = match serde_json::to_value(envelope) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("error: failed to serialize JSON envelope: {e}");
            return Value::Null;
        }
    };
    let session = value
        .get("session_id")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/result/session_id").and_then(Value::as_str))
        .unwrap_or("cli");
    let safe = safe_reply_id(session);
    let artifacts_dir = reply_artifacts_dir(&value, session);
    let full = value
        .pointer("/result/full_tree")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cursor = value
        .pointer("/result/cursor")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let max_nodes = Some(
        value
            .pointer("/result/max_nodes")
            .and_then(Value::as_u64)
            .map(|max| max.max(1) as usize)
            .unwrap_or(2000),
    );
    let opts = raydo_protocol::reply::TreeShapeOptions {
        cursor,
        full,
        artifacts_dir: Some(artifacts_dir),
        session: Some(safe),
        max_nodes,
        ..raydo_protocol::reply::TreeShapeOptions::default()
    };
    raydo_protocol::reply::shape_result_tree(&mut value, None, &opts);
    raydo_protocol::reply::enforce_cap_pretty(&mut value, raydo_protocol::reply::MAX_REPLY_BYTES);
    raydo_protocol::reply::strip_internal_reply_markers(&mut value);
    value
}

fn print_text(result: &Value) {
    let s = |key: &str| {
        result
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let n = |key: &str| {
        result
            .get(key)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "null".to_string())
    };

    println!("APK: {}", s("apk_path"));
    println!(
        "  size: {} bytes, {} zip entries",
        result
            .get("apk_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        result
            .get("zip_entries")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    );
    println!(
        "  package: {} versionCode={} versionName={}",
        s("package"),
        n("version_code"),
        n("version_name"),
    );
    println!("  sdk: min={} target={}", n("min_sdk"), n("target_sdk"),);
    let label = s("label");
    if !label.is_empty() {
        println!("  label: {label}");
    }
    let launcher = s("launcher_activity");
    if !launcher.is_empty() {
        println!("  launcher activity: {launcher}");
    }
    if let Some(splits) = result.get("splits").and_then(Value::as_array) {
        if !splits.is_empty() {
            let names: Vec<&str> = splits
                .iter()
                .filter_map(|sp| sp.get("name").and_then(Value::as_str))
                .collect();
            println!("  splits ({}): {}", splits.len(), names.join(", "));
        }
    }
    if result
        .pointer("/flutter/detected")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let abis = result
            .pointer("/flutter/engine_abis")
            .map(|v| v.to_string())
            .unwrap_or_default();
        println!("  flutter: yes (engine abis {abis})");
    }

    if let Some(perms) = result.get("permissions").and_then(Value::as_array) {
        if !perms.is_empty() {
            let names: Vec<String> = perms
                .iter()
                .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_string))
                .collect();
            println!("  permissions: {}", names.join(", "));
        }
    }

    if let Some(components) = result.get("components").and_then(Value::as_object) {
        let counts: Vec<String> = components
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_array().map_or(0, Vec::len)))
            .collect();
        println!("  components: {}", counts.join(" "));
    }

    if let Some(dex) = result.get("dex_files").and_then(Value::as_array) {
        let list: Vec<String> = dex
            .iter()
            .map(|d| {
                format!(
                    "{} ({} bytes)",
                    d.get("name").and_then(Value::as_str).unwrap_or(""),
                    d.get("size").and_then(Value::as_u64).unwrap_or(0)
                )
            })
            .collect();
        println!("  dex: {}", list.join(", "));
    }

    if let Some(native) = result.get("native_libs").and_then(Value::as_array) {
        let list: Vec<String> = native
            .iter()
            .map(|l| {
                format!(
                    "{}/{} ({} bytes)",
                    l.get("abi").and_then(Value::as_str).unwrap_or(""),
                    l.get("name").and_then(Value::as_str).unwrap_or(""),
                    l.get("size").and_then(Value::as_u64).unwrap_or(0)
                )
            })
            .collect();
        if !list.is_empty() {
            println!("  native libs: {}", list.join(", "));
        }
    }

    // FB2: the references the APK does not satisfy. Empty on a healthy APK, so
    // the line only appears when there is something to act on.
    if let Some(check) = result.get("native_lib_check") {
        let abi = check.get("abi").and_then(Value::as_str).unwrap_or("");
        let warnings = check
            .get("warnings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if warnings.is_empty() {
            println!("  native lib check ({abi}): all referenced libraries present");
        } else {
            for w in &warnings {
                println!(
                    "  warning: NATIVE_LIB_MISSING {} for abi {abi} ({}: {}); the app asks for it and the APK does not ship it",
                    w.get("lib").and_then(Value::as_str).unwrap_or(""),
                    w.get("source").and_then(Value::as_str).unwrap_or(""),
                    w.get("referenced_by")
                        .and_then(Value::as_array)
                        .map(|arr| arr
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default(),
                );
            }
        }
    }

    if let Some(signing) = result.get("signing") {
        println!(
            "  signing: v1={} v2={} v3={} ({})",
            signing.get("v1").and_then(Value::as_bool).unwrap_or(false),
            signing.get("v2").and_then(Value::as_bool).unwrap_or(false),
            signing.get("v3").and_then(Value::as_bool).unwrap_or(false),
            signing.get("note").and_then(Value::as_str).unwrap_or(""),
        );
    }

    if let Some(res) = result.get("resources") {
        if res.get("present").and_then(Value::as_bool).unwrap_or(false) {
            let types: Vec<String> = res
                .get("types")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|t| {
                            format!(
                                "{}({})",
                                t.get("name").and_then(Value::as_str).unwrap_or(""),
                                t.get("entries").and_then(Value::as_u64).unwrap_or(0)
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            println!(
                "  resources: {} package(s), {} entries; types: {}",
                res.get("packages").and_then(Value::as_u64).unwrap_or(0),
                res.get("entries").and_then(Value::as_u64).unwrap_or(0),
                types.join(", "),
            );
        } else {
            println!("  resources: none");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hyphen_leading_text_and_content_desc_parse_as_values() {
        let cli = Cli::try_parse_from([
            "raydo",
            "session",
            "tap",
            "--text",
            "-a 0.0.0.0 -p 14423",
            "--content-desc",
            "-d label",
        ])
        .expect("hyphen-leading selector values parse");
        let Command::Session {
            command: session::SessionCommand::Tap(args),
        } = cli.command
        else {
            panic!("expected session tap");
        };
        assert_eq!(args.label.as_deref(), Some("-a 0.0.0.0 -p 14423"));
        assert_eq!(args.content_desc.as_deref(), Some("-d label"));

        let cli = Cli::try_parse_from(["raydo", "tap", "--text", "-a 0.0.0.0"]).unwrap();
        let Command::Tap(args) = cli.command else {
            panic!("expected tap");
        };
        assert_eq!(args.label.as_deref(), Some("-a 0.0.0.0"));

        let cli = Cli::try_parse_from(["raydo", "session", "text", "--text", "-a 0.0.0.0"])
            .expect("hyphen-leading text flag parses");
        let Command::Session {
            command: session::SessionCommand::Text(args),
        } = cli.command
        else {
            panic!("expected session text");
        };
        assert_eq!(args.text_flag.as_deref(), Some("-a 0.0.0.0"));
    }

    #[test]
    fn reply_artifacts_dir_stays_in_the_session_directory_not_the_caller_cwd() {
        let with_artifacts = json!({
            "result": {
                "artifacts_dir": "/run/user/1000/raydo/art-sessions/sess-1",
                "tree_path": "/run/user/1000/raydo/art-sessions/sess-1/tree/4.json"
            }
        });
        assert_eq!(
            reply_artifacts_dir(&with_artifacts, "sess-1"),
            PathBuf::from("/run/user/1000/raydo/art-sessions/sess-1")
        );
        let tree_only = json!({
            "result": {"tree_path": "/run/user/1000/raydo/art-sessions/sess-2/tree/7.json"}
        });
        assert_eq!(
            reply_artifacts_dir(&tree_only, "sess-2"),
            PathBuf::from("/run/user/1000/raydo/art-sessions/sess-2")
        );
        let fallback = reply_artifacts_dir(&json!({"result": {}}), "sess-3");
        assert!(!fallback.starts_with(std::env::current_dir().unwrap().join("out")));
        assert!(fallback.ends_with("sessions/sess-3"));
    }

    #[test]
    fn prepare_reply_strips_internal_tree_markers() {
        let envelope = json!({
            "ok": true,
            "status": "pass",
            "result": {
                "session_id": "s_cli",
                "tree_shaped": true,
                "tree_compact": true,
                "tree_cursor": 0,
                "tree_complete": true
            }
        });
        let value = prepare_reply(&envelope);
        assert!(value.pointer("/result/tree_shaped").is_none());
        assert!(value.pointer("/result/tree_compact").is_none());
        assert!(value.pointer("/result/tree_cursor").is_none());
        assert_eq!(value.pointer("/result/tree_complete"), Some(&json!(true)));
    }
}

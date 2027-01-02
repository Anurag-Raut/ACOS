//! `raydo verify <scenario.yaml> [--apk ...]` — the scenario runner entry point.
//!
//! Default backend is the native Raydo runtime (static manifest + M2 attach
//! boot); every capability it does not yet have is reported as `unsupported`.
//! Passing `--reference <dir>` selects the ART reference replay backend, which
//! serves the checked-in `art-reference` evidence so the assertion logic and
//! false-pass prevention can be exercised on this host.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use raydo_protocol::artifacts::RunMarker;
use raydo_protocol::commands::VerifyRequest;
use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError, RequestBase,
};
use raydo_verify::native::NativeBackend;
use raydo_verify::reference::ReferenceBackend;
use raydo_verify::Backend;

use crate::engine::{Engine, EngineBackend, Mode};

impl VerifyArgs {
    /// The engine this invocation runs: `--engine` when given, else the engine
    /// the rest of the invocation implies (`--reference` replays recorded ART
    /// evidence with the `rust-vm` side; everything else takes the build
    /// default).
    ///
    /// One place answers this, so `--help`, the `engine.json` `explicit` field
    /// and the engine that actually runs cannot disagree.
    #[must_use]
    pub fn engine_name(&self) -> &str {
        match self.engine.as_deref() {
            Some(name) => name,
            None if self.reference.is_some() => {
                raydo_protocol::commands::VerifyEngine::RustVm.as_str()
            }
            None => raydo_protocol::commands::DEFAULT_VERIFY_ENGINE_NAME,
        }
    }

    /// Whether the caller chose the engine (rather than it being implied).
    ///
    /// `--reference` without `--engine` implies the replay engine; the run is
    /// then **not** explicit, which is what `engine.json` reports.
    #[must_use]
    pub fn engine_explicit(&self) -> bool {
        self.engine.is_some()
    }
}

/// Arguments for `raydo verify`.
#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    /// Scenario YAML file to run (positional).
    pub scenario: Option<PathBuf>,

    /// Scenario YAML file to run (equivalent to the positional argument).
    #[arg(long = "scenario", value_name = "FILE")]
    pub scenario_flag: Option<PathBuf>,

    /// APK to run (overrides the scenario `app` field); may also be a `.apks`/`.xapk`/`.apkm` archive or APK directory.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Split APK to install alongside the base APK (repeatable; overrides scenario `splits`).
    #[arg(long = "split", value_name = "APK")]
    pub splits: Vec<PathBuf>,

    /// Artifacts output directory (default: `out/<scenario stem>`).
    #[arg(long)]
    pub artifacts: Option<PathBuf>,

    /// ART reference directory; selects the reference-replay backend.
    #[arg(long)]
    pub reference: Option<PathBuf>,

    /// Minimum fidelity a pass must reach (for example `native-runtime`).
    #[arg(long = "required-fidelity")]
    pub required_fidelity: Option<String>,

    /// Deterministic `NAME=VALUE` flag recorded in the reproducer (repeatable).
    ///
    /// Example: `--flag engine=art`. Flags are metadata: they are copied into
    /// `repro.json` and replayed by `repro.sh`. `--flag --native` is rejected
    /// (`INVALID_ARGUMENT`) because it is an option, not a `NAME=VALUE` flag —
    /// use `--native` itself for that, and `--engine art` to pick the engine.
    #[arg(long = "flag", value_name = "NAME=VALUE")]
    pub flags: Vec<String>,

    /// Enable the APK's native libraries (`lib/<host-abi>/`) under confinement.
    ///
    /// Equivalent to `raydo launch --native`: the confinement is entered before
    /// the session worker (and therefore before guest code) starts, and the
    /// loader fails closed when it is unavailable.
    #[arg(long)]
    pub native: bool,

    /// Execution engine: `art` (default) or `rust-vm`. No fallback: `art`
    /// fails loudly when ART is unavailable, and never silently runs the Rust VM
    /// instead.
    ///
    /// The default comes from one constant
    /// (`raydo_protocol::commands::DEFAULT_VERIFY_ENGINE`) — the same one the MCP
    /// `engine` schema advertises — so `--help` can never disagree with
    /// behaviour: `--reference` replays recorded ART evidence rather than
    /// running live ART, so it selects the `rust-vm` side when `--engine` is
    /// omitted (an explicit `--engine art --reference` is still refused).
    ///
    /// [default: art]
    #[arg(long, value_name = "ENGINE")]
    pub engine: Option<String>,

    /// P12: framework animation scales for the ART session (`on`/`off`).
    ///
    /// `off` sets Android's three animation scales to 0 for functional checks
    /// (standard CI practice); it is never for animation/transition testing.
    /// Overrides a scenario's top-level `animations`. Launch-time only; the
    /// Rust VM has no framework animators and refuses `off`.
    #[arg(long, value_name = "on|off")]
    pub animations: Option<String>,

    /// W7b: app-window inset model for the ART session (`carve`/`report`).
    ///
    /// Overrides a scenario's top-level `insets`, which overrides
    /// `RAYDO_WM_INSETS`. The build default is `report` (AOSP edge-to-edge,
    /// ADR-0026 decision 6); `carve` selects the pre-W7 shim for baselines
    /// captured against the carved frame. Launch-time only; the Rust VM has
    /// no window insets.
    #[arg(long, value_name = "carve|report")]
    pub insets: Option<String>,

    /// Treat this run as an untrusted APK.
    ///
    /// Untrusted is an explicit opt-in and is allowed by product policy
    /// (`docs/SANDBOX_CERTIFICATION.md` §8.8), because the sandbox is
    /// CERTIFIED-WITH-LIMITS (§8.6, limits in §8.7). In this mode tree-only and
    /// log-only assertions fail closed with `INSUFFICIENT_HOST_EVIDENCE`;
    /// host-observed region/screenshot assertions and host-injected input still
    /// run. `RAYDO_ALLOW_UNTRUSTED_FOR_TESTS=1` is accepted but redundant.
    /// Equivalent to a scenario `trust: untrusted`.
    #[arg(long)]
    pub untrusted: bool,

    /// Replace artifacts left by another run in the same `--artifacts` directory.
    ///
    /// Off by default. A non-empty directory written by another run is refused
    /// with `INVALID_ARGUMENT` naming the previous run id, so two runs can never
    /// interleave steps/frames in one directory (a stale frame is exactly the
    /// evidence an agent must never ship). `--overwrite` is the explicit consent
    /// to discard the existing evidence first.
    #[arg(long)]
    pub overwrite: bool,

    /// Artifact retention for this run: `all`, `referenced` (default) or
    /// `none-on-pass`.
    ///
    /// A **non-pass** run (`fail`, `timeout`, `error`, `unsupported`, `crash`,
    /// `blocked`) always keeps every artifact: it is the diagnosis. A **pass**
    /// keeps everything its verdict/report declares plus the first and last
    /// frame, and drops the intermediate frames and the mirrored raw captures
    /// that nothing references. Overrides `RAYDO_KEEP_ARTIFACTS`.
    #[arg(long = "keep-artifacts", value_name = "all|referenced|none-on-pass")]
    pub keep_artifacts: Option<String>,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run the `verify` command.
pub fn run(args: VerifyArgs) -> ExitCode {
    let request_id = new_request_id();
    let Some(scenario) = args.scenario.clone().or_else(|| args.scenario_flag.clone()) else {
        eprintln!("error: a scenario file is required (positional or `--scenario <file>`)");
        return ExitCode::FAILURE;
    };
    let artifacts = args
        .artifacts
        .clone()
        .unwrap_or_else(|| default_artifacts(&scenario));
    // The default directory (`out/<scenario stem>`) belongs to the scenario, not
    // to one run: the inspect -> verify -> fix -> rerun loop replaces the previous
    // run there (recorded as `overwrote_run_id` / `artifacts_overwrote_run`, never
    // an interleave). A directory the caller names explicitly keeps the refusal
    // and needs `--overwrite`.
    let overwrite = args.overwrite || args.artifacts.is_none();

    let apk_override = args
        .apk
        .as_ref()
        .map(|path| raydo_protocol::provenance::absolute(path))
        .map(|path| path.display().to_string());
    let parsed_scenario = match raydo_protocol::scenario::Scenario::load_with_apk(
        &scenario,
        apk_override.as_deref(),
    ) {
        Ok(scenario) => scenario,
        Err(validation) => {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                ProtocolError::new(
                    ErrorCode::InvalidScenario,
                    format!(
                        "{} is not a valid scenario: {} error(s)",
                        scenario.display(),
                        validation.errors.len()
                    ),
                )
                .with_hint(
                    "Fix every path in `details.errors`; do not weaken runtime validation to accept it.",
                )
                .with_details(serde_json::json!({
                    "scenario": scenario.display().to_string(),
                    "errors": validation.errors,
                    "warnings": validation.warnings,
                })),
                Metrics::wall_ms(0),
            );
            return finish(
                &crate::trust::stamp_envelope(&envelope, None),
                &args,
                &artifacts,
            );
        }
    };

    // F10: `--flag` values are deterministic NAME=VALUE metadata recorded in
    // the reproducer, not options. A malformed one is a structured
    // INVALID_ARGUMENT (the run never starts), never a clap usage error that
    // hides which flag was wrong.
    for (index, flag) in args.flags.iter().enumerate() {
        if let Err(reason) = raydo_protocol::commands::validate_reproducer_flag(flag) {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    format!("invalid argument `--flag` (`{flag}`): {reason}"),
                )
                .with_hint(
                    "Use NAME=VALUE (`--flag engine=art`); flags are recorded in the reproducer.",
                )
                .with_details(serde_json::json!({
                    "field": "flags",
                    "index": index,
                    "value": flag,
                    "reason": reason,
                })),
                Metrics::wall_ms(0),
            );
            return finish_run(&envelope, &args, &artifacts, None);
        }
    }

    let trust = match crate::trust::resolve(args.untrusted, &scenario) {
        Ok(trust) => trust,
        Err(detail) => {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                ProtocolError::new(ErrorCode::InvalidScenario, detail),
                Metrics::wall_ms(0),
            );
            // The run was never classified; the envelope still carries the
            // certification record (`trust: unresolved`).
            return finish_run(&envelope, &args, &artifacts, None);
        }
    };
    // Product policy (docs/SANDBOX_CERTIFICATION.md §8.8): untrusted is opt-in
    // and allowed while `CERTIFICATION` says the sandbox is certified with
    // limits. The historical test override is accepted and redundant. Only a
    // future downgrade (`Certification::NotCertified`) produces
    // `UNTRUSTED_APK_NOT_CERTIFIED` again.
    if let Some(refusal) = crate::trust::untrusted_gate(trust, crate::trust::CERTIFICATION) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            refusal,
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    // ARTGC: artifact retention is a launch-time choice like `animations` and
    // `insets`. Flag > `RAYDO_KEEP_ARTIFACTS` > default (`referenced`). A bogus
    // flag is rejected here, not silently ignored; a bogus environment value
    // falls back to the default and the run records that in its verdict.
    if let Some(value) = args.keep_artifacts.as_deref() {
        match raydo_verify::retention::KeepArtifacts::parse(value) {
            Some(mode) => {
                std::env::set_var(raydo_verify::retention::KEEP_ARTIFACTS_ENV, mode.as_str())
            }
            None => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!("unknown --keep-artifacts value {value:?}"),
                    )
                    .with_hint("Use one of: all, referenced (default), none-on-pass. A non-pass run always keeps all of its artifacts.")
                    .with_details(serde_json::json!({"field": "keep_artifacts", "value": value})),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    }

    let Some(engine) = Engine::parse(args.engine_name()) else {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("unknown --engine value {:?}", args.engine_name()),
            )
            .with_hint(format!(
                "Use `--engine {}` (default) or `--engine {}`. There is no silent fallback between engines.",
                raydo_protocol::commands::DEFAULT_VERIFY_ENGINE_NAME,
                raydo_protocol::commands::VerifyEngine::RustVm.as_str(),
            ))
            .with_details(
                serde_json::json!({"field": "engine", "value": args.engine_name()}),
            ),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    };
    if engine == Engine::Art && args.reference.is_some() {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--engine art cannot be combined with --reference",
            )
            .with_hint("`--reference` replays recorded ART evidence; it is not live ART execution. Run them separately.")
            .with_details(serde_json::json!({"field": "engine", "value": "art"})),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }
    if engine == Engine::Art && crate::native_launch::native_requested(args.native) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--engine art cannot be combined with --native",
            )
            .with_hint("`--native` selects the Rust loader inside the Raydo runtime; ART has its own process. Run them separately.")
            .with_details(serde_json::json!({"field": "engine", "value": "art"})),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    let required_fidelity = match args.required_fidelity.as_deref() {
        None => None,
        Some(value) => match parse_fidelity(value) {
            Some(fidelity) => Some(fidelity),
            None => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!("unknown --required-fidelity value {value:?}"),
                    )
                    .with_hint("Use one of: static-analysis, jvm-reference, native-runtime, art-reference, physical-device, simulated.")
                    .with_details(serde_json::json!({"field": "required_fidelity", "value": value})),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        },
    };

    let animations: &'static str = match args
        .animations
        .as_deref()
        .or(parsed_scenario.animations.as_deref())
    {
        None => "on",
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "on" => "on",
            "off" => "off",
            other => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!("animations must be \"on\" or \"off\" (got {other:?})"),
                    )
                    .with_hint("`animations: off` sets Android's three animation scales to 0 for functional checks; it is not for animation testing."),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        },
    };
    if engine == Engine::RustVm && animations == "off" {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "animations:off is an ART-engine setting",
            )
            .with_hint("The Rust VM has no Android framework animators to scale. Use `--engine art` for a real framework session."),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    // W7b: the inset model is a self-contained per-scenario choice. CLI >
    // scenario > environment > build default, and the resolved value is
    // installed in the process environment before the ART session starts so
    // the guest, the WMS shim and the verifier's frame metadata all agree.
    // Without this, a `carve` scenario would inherit the `report` default and
    // its negative assertion could pass for the wrong model (a false pass).
    let requested_insets = args.insets.clone().or(parsed_scenario.insets.clone());
    let insets_owned: String = match requested_insets {
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "carve" => "carve".to_string(),
            "report" => "report".to_string(),
            other => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!("insets must be \"carve\" or \"report\" (got {other:?})"),
                    )
                    .with_hint("`insets: report` is AOSP's full-display window with reported system-bar insets; `insets: carve` is the pre-W7 application-area frame."),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        },
        None => std::env::var(raydo_services::wms::INSETS_ENV)
            .unwrap_or_else(|_| raydo_services::wms::DEFAULT_INSETS_MODE.as_str().to_string()),
    };
    std::env::set_var(raydo_services::wms::INSETS_ENV, &insets_owned);

    let scenario_doc = raydo_protocol::scenario::Scenario::load(&scenario).ok();
    let scenario_theme = scenario_doc
        .as_ref()
        .and_then(|scenario| scenario.theme.clone());
    let theme: &'static str = match scenario_theme.as_deref() {
        None => "light",
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "light" => "light",
            "dark" => "dark",
            other => {
                let envelope = Envelope::failure(
                    request_id.clone(),
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!("theme must be \"light\" or \"dark\" (got {other:?})"),
                    ),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        },
    };
    if engine == Engine::RustVm && scenario_theme.is_some() {
        let envelope = Envelope::failure(
            request_id.clone(),
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                format!("theme:{theme} is an ART-engine setting"),
            )
            .with_hint("The Rust VM has no Android UI mode. Use `--engine art` for a real framework session."),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }
    let dark_theme_requested = scenario_doc.as_ref().is_some_and(|scenario| {
        scenario
            .theme
            .as_deref()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("dark"))
            || scenario.steps.iter().any(|step| {
                matches!(
                    step.set_theme,
                    Some(raydo_protocol::scenario::ThemeSetup {
                        theme: raydo_protocol::scenario::Theme::Dark
                    })
                ) || step.service_ctl.as_ref().is_some_and(|ctl| {
                    ctl.module == "ui"
                        && ctl.op == "set_theme"
                        && ctl
                            .args
                            .as_ref()
                            .and_then(|args| args.get("theme"))
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|value| value.trim().eq_ignore_ascii_case("dark"))
                })
            })
    });

    // ADR-0029 item 4: the scenario's `services:` block is applied at launch,
    // through the same validated spec path the launch request uses. A module
    // the engine cannot attach is a refusal here, before a guest exists.
    let scenario_services: Vec<serde_json::Value> = parsed_scenario
        .services
        .iter()
        .map(|service| {
            serde_json::json!({
                "id": service.id,
                "profile": service.profile,
                "config": service.config,
            })
        })
        .collect();
    let mut validated_services = Vec::new();
    for service in &scenario_services {
        match raydo_services::module::ModuleSpec::from_json(service) {
            Ok(spec) => validated_services.push(spec.to_json()),
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(ErrorCode::InvalidScenario, error.to_string())
                        .with_hint("Fix the scenario `services:` entry; the profile must be one of off, stub, scripted, real, microg.")
                        .with_details(serde_json::json!({"field": "services", "value": service})),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    }
    if !validated_services.is_empty() && engine == Engine::RustVm {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "services: a scenario `services:` block needs the ART engine",
            )
            .with_hint("The Rust VM has no service table to attach modules to. Run `--engine art`; the verdict then lists the attached modules and their fidelity.")
            .with_details(serde_json::json!({"field": "services", "capability": "service.modules"})),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    let resolve_path = args.apk.clone().unwrap_or_else(|| scenario.clone());
    let resolved_apk_input = match resolve_apk(&resolve_path, &scenario) {
        Ok(apk) => apk,
        Err(code) => {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                code,
                Metrics::wall_ms(0),
            );
            return finish_run(&envelope, &args, &artifacts, Some(trust));
        }
    };
    let raw_splits: Vec<PathBuf> = if !args.splits.is_empty() {
        args.splits.clone()
    } else if let Some(declared) = &parsed_scenario.splits {
        let base_dir = scenario
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf);
        declared
            .iter()
            .map(|raw| {
                let p = PathBuf::from(raw.trim());
                if p.is_absolute() {
                    p
                } else if let Some(base) = &base_dir {
                    let cand = base.join(&p);
                    if cand.exists() { cand } else { p }
                } else {
                    p
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    if !resolved_apk_input.exists() {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::ApkIo,
                format!("APK not found: {}", resolved_apk_input.display()),
            )
            .with_hint("Pass `--apk <path>` or fix the scenario `app` field.")
            .with_details(serde_json::json!({"apk": resolved_apk_input.display().to_string()})),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }
    for split in &raw_splits {
        if !split.exists() {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                ProtocolError::new(
                    ErrorCode::ApkIo,
                    format!("split APK not found: {}", split.display()),
                )
                .with_hint("Pass valid `--split <path>` values or fix the scenario `splits` field.")
                .with_details(serde_json::json!({"split": split.display().to_string()})),
                Metrics::wall_ms(0),
            );
            return finish_run(&envelope, &args, &artifacts, Some(trust));
        }
    }

    struct VerifyExtractDir(PathBuf);
    impl Drop for VerifyExtractDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let mut _verify_extract_guard: Option<VerifyExtractDir> = None;
    let (resolved_apk, resolved_splits, resolved_split_report) = if raw_splits.is_empty()
        && resolved_apk_input.is_file()
        && !raydo_apk::is_archive_path(&resolved_apk_input)
    {
        (resolved_apk_input.clone(), Vec::new(), None)
    } else {
        let mut inputs = Vec::with_capacity(1 + raw_splits.len());
        inputs.push(resolved_apk_input.clone());
        inputs.extend(raw_splits.iter().cloned());
        let needs_extract = inputs.iter().any(|p| raydo_apk::is_archive_path(p));
        let extract_dir = if needs_extract {
            let root = std::env::var_os("RAYDO_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    artifacts
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                })
                .unwrap_or_else(std::env::temp_dir);
            let dir = root.join(format!(
                ".raydo-cli-verify-splits-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(
                        ErrorCode::ApkIo,
                        format!("cannot create split extraction directory: {e}"),
                    ),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
            Some(VerifyExtractDir(dir))
        } else {
            None
        };
        let density_dpi = match parsed_scenario.display {
            raydo_protocol::identity::DisplaySpec::Offscreen { density_dpi, .. } => density_dpi,
            raydo_protocol::identity::DisplaySpec::None => 420,
        };
        let locale = parsed_scenario
            .steps
            .iter()
            .find_map(|s| s.set_locale.as_ref().map(|l| l.locale.clone()))
            .unwrap_or_else(|| "en".to_string());
        let abi_policy = crate::root::abi_policy();
        let selector = raydo_apk::SplitSelector::from_policy(&abi_policy, density_dpi, locale);
        match raydo_apk::resolve_package_inputs(
            &inputs,
            &selector,
            extract_dir.as_ref().map(|d| d.0.as_path()),
        ) {
            Ok(resolved) => {
                _verify_extract_guard = extract_dir;
                let report = serde_json::json!({
                    "base": resolved.apks.base.display().to_string(),
                    "selected": resolved.apks.selected,
                    "skipped": resolved.apks.skipped,
                });
                (
                    resolved.apks.base,
                    resolved.apks.splits,
                    Some(report),
                )
            }
            Err(err) => {
                let code = ErrorCode::from_str_opt(err.code()).unwrap_or(ErrorCode::Internal);
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(code, err.message().to_string()),
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    };
    if !resolved_splits.is_empty() && engine == Engine::RustVm {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "split APKs require the ART engine (--engine art)",
            ),
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    let request = VerifyRequest {
        base: RequestBase::new(request_id.clone()),
        apk: args
            .apk
            .as_ref()
            .map(|path| path.display().to_string()),
        splits: if !args.splits.is_empty() {
            Some(
                args.splits
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
            )
        } else {
            None
        },
        scenario: scenario.display().to_string(),
        artifacts: artifacts.display().to_string(),
        overwrite,
        reference: args
            .reference
            .as_ref()
            .map(|path| path.display().to_string()),
        required_fidelity,
        engine: match engine {
            Engine::Art => raydo_protocol::VerifyEngine::Art,
            Engine::RustVm => raydo_protocol::VerifyEngine::RustVm,
        },
        flags: args.flags.clone(),
        animations: args.animations.clone(),
        native: args.native,
    };

    let extra_apks = if engine == Engine::Art {
        match resolve_extra_apks(&scenario, &parsed_scenario) {
            Ok(paths) => paths,
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    error,
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    } else {
        Vec::new()
    };
    let idle_kill_seconds = if engine == Engine::Art {
        match resolve_idle_kill_seconds(&scenario, &parsed_scenario) {
            Ok(value) => value,
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    error,
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    } else {
        None
    };
    let app_files = if engine == Engine::Art {
        match resolve_launch_app_files(&scenario, &parsed_scenario) {
            Ok(value) => value,
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    error,
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    } else {
        Vec::new()
    };
    let launch_intent = if engine == Engine::Art {
        match resolve_launch_intent(&scenario, &parsed_scenario, |activity| {
            raydo_verify::manifest::load_manifest_with_splits_and_policy(
                &resolved_apk,
                &resolved_splits,
                &crate::root::abi_policy(),
            )
            .ok()?
            .non_launcher_component(activity)
        }) {
            Ok(intent) => {
                if intent.unsupported_extra().is_some() {
                    raydo_protocol::LaunchIntent::default()
                } else {
                    intent
                }
            }
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::StaticAnalysis,
                    error,
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        }
    } else {
        raydo_protocol::LaunchIntent::default()
    };

    let started_at = raydo_verify::clock::rfc3339_from_unix_ms(
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
    );
    let marker = RunMarker::new(
        request_id.clone(),
        started_at,
        scenario.display().to_string(),
        args.apk
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
    );
    if let Err(error) = raydo_protocol::artifacts::claim_run_dir(&artifacts, &marker, overwrite) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::StaticAnalysis,
            error,
            Metrics::wall_ms(0),
        );
        return finish(
            &crate::trust::stamp_envelope(&envelope, None),
            &args,
            &artifacts,
        );
    }

    let native = args.reference.is_none() && crate::native_launch::native_requested(args.native);
    if native {
        // The verifier must still be able to write its evidence directory, so
        // that path is added to the confinement's writable root explicitly.
        if let Err(error) = crate::native_launch::confine_native_launch_with_writable(
            &resolved_apk,
            Some(&artifacts),
            Some(&scenario),
        ) {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::StaticAnalysis,
                ProtocolError::new(
                    ErrorCode::from_str_opt(error.code).unwrap_or(ErrorCode::UnsupportedBackend),
                    error.message,
                )
                .with_details(serde_json::json!({"capability": "native-loader"})),
                Metrics::wall_ms(0),
            );
            return finish_run(&envelope, &args, &artifacts, Some(trust));
        }
    }

    // Guest boot to its ready line happens before the executor's clock starts,
    // so it is recorded here and charged separately from the `launch` step.
    let mut session_boot_ms: Option<u64> = None;
    let mut session_animations: Option<&'static str> = None;
    let mut session_insets: Option<&'static str> = None;
    let mut session_theme: Option<&'static str> = None;
    // MPROC1: the extra packages this run installed (empty for a single-app
    // scenario), echoed in the verdict so the evidence names the package set.
    let mut session_extra_apks: Vec<PathBuf> = Vec::new();
    // H13b: the boot image the guest booted and whether its cache hit.
    let mut session_boot_image: Option<serde_json::Value> = None;
    // NET4: the id this run's session is addressed by. The relay session is
    // `raydo-<id>`, so a run's network is reachable by `raydo_net` like a serve
    // session's — the id is published in the engine report instead of dying with
    // the process.
    let mut session_id: Option<String> = None;
    let mut deferred_art_meta: Option<
        Arc<std::sync::Mutex<crate::engine::art::DeferredArtMeta>>,
    > = None;
    struct VerifyLiveGuard {
        registry: crate::live_registry::LiveRegistry,
        session_id: Arc<std::sync::Mutex<Option<String>>>,
    }
    impl Drop for VerifyLiveGuard {
        fn drop(&mut self) {
            if let Ok(guard) = self.session_id.lock() {
                if let Some(id) = guard.as_deref() {
                    self.registry.remove(id);
                }
            }
        }
    }
    let verify_live_session_id = Arc::new(std::sync::Mutex::new(None));
    let verify_live_registry = crate::live_registry::LiveRegistry::from_env();
    let verify_live_guard = VerifyLiveGuard {
        registry: verify_live_registry.clone(),
        session_id: Arc::clone(&verify_live_session_id),
    };
    let backend: EngineBackend = match engine {
        // The default route is forwarded verbatim: engine selection does not
        // change Rust VM behaviour.
        Engine::RustVm => {
            let native_backend: Box<dyn Backend> = match &args.reference {
                Some(dir) => Box::new(ReferenceBackend::new(dir)),
                None => Box::new(NativeBackend::new().with_native(native)),
            };
            EngineBackend::native(native_backend)
        }
        Engine::Art => {
            // ZPROD3: a `verify` run uses the same engine path as `raydo serve`.
            // With `RAYDO_ART_ZYGOTE=on` that means a persistent-zygote child
            // (`start_with_zygote`); with the flag off the host is disabled and
            // this is exactly `start_with_options`. One host per run: its `Drop`
            // closes the keeper, so a verify run never leaves a zygote behind.
            let zygote = Arc::new(crate::engine::zygote_host::ZygoteHost::for_artifacts(
                &artifacts,
            ));
            // METRO3b: when a scenario starts a host dev server before its first
            // `launch`, defer spawning the ART guest until `launch` runs so the
            // relay's host-port opt-in and Metro itself are already up before
            // the debug app executes `Application.onCreate`.
            let publish_verify_live = |registry: &crate::live_registry::LiveRegistry,
                                       sid_slot: &Arc<std::sync::Mutex<Option<String>>>,
                                       session: &mut crate::engine::art::ArtSession| {
                let (client_name, client_version) = registry.client();
                let id = session.session_id().to_string();
                if let Ok(mut guard) = sid_slot.lock() {
                    *guard = Some(id.clone());
                }
                let tree_path = registry.tree_snapshot_path(&id, std::process::id());
                let entry = crate::live_registry::LiveEntry {
                    session_id: id,
                    daemon_pid: std::process::id(),
                    launcher_pid: session.launcher_pid(),
                    launch_token: None,
                    started_ms: crate::live_registry::now_ms(),
                    client_name: client_name.to_string(),
                    client_version: client_version.to_string(),
                    project_dir: registry.project_dir().to_string(),
                    apk: session.apk_path().display().to_string(),
                    package: session.package().to_string(),
                    app_label: session.app_label().map(str::to_string),
                    device_name: None,
                    watch_only: true,
                    serve_socket: None,
                    activity: session.activity().map(str::to_string),
                    display: session.display_size(),
                    stream_socket: session
                        .stream_socket()
                        .map(|path| path.display().to_string()),
                    has_home: session.has_home(),
                    artifacts_dir: None,
                    tree_snapshot: Some(tree_path.display().to_string()),
                };
                if let Err(error) = registry.write(&entry) {
                    eprintln!(
                        "raydo verify: live view: cannot publish watch-only entry to {}: {error}",
                        registry.dir().display()
                    );
                } else {
                    session.set_tree_snapshot_path(tree_path);
                }
            };
            if scenario_starts_dev_server_before_launch(&parsed_scenario) {
                let registry = verify_live_registry.clone();
                let sid_slot = Arc::clone(&verify_live_session_id);
                let on_started = Box::new(move |session: &mut crate::engine::art::ArtSession| {
                    publish_verify_live(&registry, &sid_slot, session);
                }) as Box<dyn FnOnce(&mut crate::engine::art::ArtSession) + Send>;
                let (deferred, meta) = crate::engine::art::DeferredArtSession::new(
                    crate::engine::art::DeferredArtStart {
                        apk: resolved_apk.clone(),
                        split_apks: resolved_splits.clone(),
                        extra_apks,
                        artifacts: artifacts.clone(),
                        animations: animations.to_string(),
                        insets: insets_owned.clone(),
                        theme: theme.to_string(),
                        display_override: None,
                        idle_kill_seconds,
                        zygote: Some(zygote),
                        session_id: None,
                        services: validated_services.clone(),
                        intent: launch_intent,
                        app_files: app_files.clone(),
                        on_started: Some(on_started),
                        rn_debug_http_host: debug_http_host_of(&parsed_scenario),
                    },
                );
                deferred_art_meta = Some(meta);
                EngineBackend::session(Box::new(deferred))
            } else {
                match crate::engine::art::ArtSession::start_with_splits_session_and_rn(
                    &resolved_apk,
                    &resolved_splits,
                    &extra_apks,
                    &std::collections::BTreeMap::new(),
                    &artifacts,
                    animations,
                    &insets_owned,
                    theme,
                    None,
                    idle_kill_seconds,
                    Some(zygote),
                    None,
                    &validated_services,
                    &launch_intent,
                    None,
                    None,
                    &app_files,
                    None,
                    false,
                ) {
                    Ok(mut session) => {
                        session_id = Some(session.session_id().to_string());
                        session_boot_ms = Some(session.session_start_ms());
                        session_animations = Some(session.animations());
                        session_insets = Some(session.insets());
                        session_theme = Some(session.theme());
                        session_extra_apks = session.extra_apks().to_vec();
                        session_boot_image = session.boot_image().cloned();
                        publish_verify_live(
                            &verify_live_registry,
                            &verify_live_session_id,
                            &mut session,
                        );
                        EngineBackend::session(Box::new(session))
                    }
                    Err(error) => {
                        let mut protocol = error.to_protocol_error();
                        // W46: a session that refused to start still leaves its own
                        // record (full disk, seccomp, panic). Put those facts in the
                        // envelope instead of only a detail string.
                        crate::failure::attach_session_exit(&mut protocol, &artifacts);
                        let envelope = Envelope::failure(
                            request_id,
                            ProtocolBackend::RaydoNative,
                            Fidelity::StaticAnalysis,
                            protocol,
                            Metrics::wall_ms(0),
                        );
                        return finish_run(&envelope, &args, &artifacts, Some(trust));
                    }
                }
            }
        }
    };
    let engine_label = backend.engine();
    let mode = backend.mode().unwrap_or(Mode::Live);
    let session_caps = backend.session_capabilities();
    // ADR-0029 item 4: the attached set as the *launcher* reported it, captured
    // before the session is torn down (the rows are the verdict's evidence).
    let session_modules = backend.modules();
    // ADR-0029: the rows a verdict cites must be the session's *final* module
    // state (every delivered fix is recorded in them), so keep the live handle
    // and read it after the teardown asked the launcher once more.
    let mut live_module_rows = backend.module_rows();
    let mut guarded = crate::trust::TrustGuard::new(Box::new(backend), trust);
    let resolved_inputs = raydo_verify::ResolvedInputs {
        apk: resolved_apk,
        splits: resolved_splits,
        split_report: resolved_split_report,
    };
    let mut envelope =
        raydo_verify::verify_with_resolved(&request, &mut guarded, resolved_inputs);
    // W46: tear the session down *before* annotating, so the launcher's own
    // `session-exit.json` exists when the verdict artifacts are written. The
    // record is evidence for a pass as well as for a failure (a clean run ends
    // with guest_exit=0), and a caller that keeps only the artifacts keeps it.
    drop(guarded);
    drop(verify_live_guard);
    if let Some(meta) = deferred_art_meta.and_then(|m| m.lock().ok().map(|g| {
        (
            g.session_id.clone(),
            g.session_boot_ms,
            g.session_animations,
            g.session_insets,
            g.session_theme,
            g.session_extra_apks.clone(),
            g.session_boot_image.clone(),
            g.module_rows.clone(),
        )
    })) {
        session_id = meta.0;
        session_boot_ms = meta.1;
        session_animations = meta.2;
        session_insets = meta.3;
        session_theme = meta.4;
        session_extra_apks = meta.5;
        session_boot_image = meta.6;
        if meta.7.is_some() {
            live_module_rows = meta.7;
        }
    }
    if trust == crate::trust::Trust::Trusted {
        if let Err(error) = merge_final_logd(&artifacts) {
            eprintln!(
                "raydo verify: persisted log merge failed ({}): {}",
                error.reason, error.detail
            );
        }
    }
    let session_modules = live_module_rows
        .and_then(|rows| rows.lock().ok().map(|rows| rows.clone()))
        .filter(|rows| !rows.is_empty())
        .unwrap_or(session_modules);
    annotate(
        &mut envelope,
        &args,
        engine_label,
        mode,
        session_caps.as_ref(),
        trust,
        &artifacts,
        session_boot_ms,
        session_animations,
        session_insets,
        session_theme,
        &session_extra_apks,
        session_boot_image,
        &session_modules,
        dark_theme_requested,
        session_id.clone(),
    );
    finish_run(&envelope, &args, &artifacts, Some(trust))
}

/// METRO3b: true when the scenario starts a host dev server before its first
/// `launch` step. Used to defer ART session boot until `launch` runs.
fn scenario_starts_dev_server_before_launch(parsed: &raydo_protocol::scenario::Scenario) -> bool {
    for step in &parsed.steps {
        if let Some(dev) = &step.dev_server {
            if dev.op == raydo_protocol::scenario::DevServerOp::Start {
                return true;
            }
        }
        if step.launch.is_some() {
            return false;
        }
    }
    false
}

/// The **latest** explicit request before the first step that can boot the
/// guest (`start 8081 -> stop -> start 19000 -> launch` points at 19000).
fn debug_http_host_of(scenario: &raydo_protocol::scenario::Scenario) -> Option<String> {
    let mut requested = None;
    for step in &scenario.steps {
        if step.may_boot_guest() {
            break;
        }
        if let Some(dev) = &step.dev_server {
            if dev.op == raydo_protocol::scenario::DevServerOp::Start && dev.debug_http_host == Some(true) {
                requested = Some(format!("localhost:{}", dev.port.unwrap_or(8081)));
            }
        }
    }
    requested
}

/// The verifier reads the guest's log **between steps**, so the entries the
/// guest wrote after its last flush (the lookup a tap started, and for a guest
/// that died the assertion text that says why) never reached `logs/logcat.txt`.
/// The launcher keeps the whole sink in `art-frames/logd-final.jsonl` at exit;
/// append what the artifact is missing (entries with a `seq` past its last one).
/// Guest-asserted, so the caller only runs this for a trusted run.
#[derive(Debug)]
pub(crate) struct LogdMergeError {
    pub reason: &'static str,
    pub detail: String,
}

pub(crate) fn merge_final_logd(artifacts: &Path) -> Result<(), LogdMergeError> {
    let dump = artifacts.join("art-frames").join("logd-final.jsonl");
    let text = match crate::failure::read_confined_string(&dump) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(LogdMergeError {
                reason: "dump_unreadable",
                detail: format!(
                    "persisted log dump {} cannot be read: {error}",
                    dump.display()
                ),
            })
        }
    };
    let mut entries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry = serde_json::from_str::<serde_json::Value>(line).map_err(|error| {
            LogdMergeError {
                reason: "dump_invalid",
                detail: format!(
                    "persisted log dump {} line {} is not valid JSON: {error}",
                    dump.display(),
                    index + 1
                ),
            }
        })?;
        if !entry.is_object() {
            return Err(LogdMergeError {
                reason: "dump_invalid",
                detail: format!(
                    "persisted log dump {} line {} is not a JSON object",
                    dump.display(),
                    index + 1
                ),
            });
        }
        entries.push(entry);
    }
    let logcat = artifacts.join(raydo_protocol::artifacts::logcat_file_name());
    let mut current = match crate::failure::read_confined_string(&logcat) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if entries.is_empty() {
                return Ok(());
            }
            "--------- beginning of main\n".to_string()
        }
        Err(error) => {
            return Err(LogdMergeError {
                reason: "logcat_unreadable",
                detail: format!(
                    "persisted logcat {} cannot be read: {error}",
                    logcat.display()
                ),
            })
        }
    };
    let last_seq = current
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let stamp = crate::failure::read_session_exit(artifacts)
        .and_then(|v| v.get("utc_ms").and_then(|m| m.as_u64()))
        .unwrap_or(0);
    let mut added = 0usize;
    for entry in entries {
        let seq = entry.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        if seq <= last_seq {
            continue;
        }
        let level = match entry.get("prio").and_then(|v| v.as_i64()).unwrap_or(4) {
            2 => 'V',
            3 => 'D',
            5 => 'W',
            6 | 7 => 'E',
            _ => 'I',
        };
        let captured = entry.get("ts_ms").and_then(|v| v.as_u64()).unwrap_or(0);
        current.push_str(&format!(
            "{:>6}  {:>5}  {} {}: {}\n",
            if captured > 0 { captured } else { stamp },
            seq,
            level,
            entry.get("tag").and_then(|v| v.as_str()).unwrap_or(""),
            entry.get("message").and_then(|v| v.as_str()).unwrap_or("")
        ));
        added += 1;
    }
    if added > 0 {
        crate::failure::write_confined_file(&logcat, current.as_bytes()).map_err(|error| {
            LogdMergeError {
                reason: "logcat_unwritable",
                detail: format!(
                    "cannot append persisted log entries to {}: {error}",
                    logcat.display()
                ),
            }
        })?;
    }
    Ok(())
}

/// Build the `fidelity` notes for every module row in the launcher report.
/// An attached `stub`/`scripted` module with a report label (for example
/// `gms:scripted(fcm)`) names that label and `spoofed_signature:false`; other
/// rows keep their existing notes.
fn module_fidelity_notes(session_modules: &[serde_json::Value]) -> Vec<String> {
    session_modules
        .iter()
        .filter_map(|module| {
            let id = module.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let profile = module.get("profile").and_then(|v| v.as_str()).unwrap_or("off");
            let state = module.get("state").and_then(|v| v.as_str()).unwrap_or("off");
            if state == "attached" && matches!(profile, "stub" | "scripted") {
                let label = module
                    .pointer("/details/label")
                    .and_then(|v| v.as_str());
                let spoofed_false = module
                    .pointer("/details/spoofed_signature")
                    .and_then(|v| v.as_bool())
                    == Some(false);
                let label_part = match (label, spoofed_false) {
                    (Some(label), true) => {
                        format!("; label `{label}`, spoofed_signature:false")
                    }
                    (Some(label), false) => format!("; label `{label}`"),
                    (None, _) => String::new(),
                };
                Some(format!(
                    "fidelity: module `{id}` is attached at `{profile}`{label_part} (not `real`); every result that depends on it is that fidelity, not a real implementation"
                ))
            } else if state == "attached" && profile == "real" {
                let fidelity_detail = module
                    .pointer("/details/fidelity")
                    .and_then(|v| v.as_str())
                    .filter(|s| *s != "real");
                fidelity_detail.map(|detail| {
                    let reason = module
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or(detail);
                    format!("fidelity: module `{id}` is attached at `{detail}` ({reason})")
                })
            } else if state != "attached" {
                Some(format!(
                    "fidelity: module `{id}` is off ({}); behaviour that needs it is unsupported, never a pass",
                    module
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("no reason reported")
                ))
            } else {
                None
            }
        })
        .collect()
}

fn gms_module_attached(session_modules: &[serde_json::Value]) -> bool {
    session_modules.iter().any(|module| {
        module.get("id").and_then(|v| v.as_str()) == Some("gms")
            && module.get("state").and_then(|v| v.as_str()) == Some("attached")
    })
}

/// Drop the absent-`gms_probed` evidence when the synthetic `gms` module is
/// attached: the installed package is not an absence.
fn verdict_gms_probed(
    session_modules: &[serde_json::Value],
    probed: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    if gms_module_attached(session_modules) {
        return None;
    }
    probed
}

/// Put the engine choice and mode into the JSON verdict, enforce that preview is
/// never a pass, and write the annotated verdict next to the verifier's one.
pub(crate) fn annotate(
    envelope: &mut Envelope,
    args: &VerifyArgs,
    engine: Option<Engine>,
    mode: Mode,
    caps: Option<&crate::engine::SessionCapabilities>,
    trust: crate::trust::Trust,
    artifacts: &Path,
    session_boot_ms: Option<u64>,
    session_animations: Option<&'static str>,
    session_insets: Option<&'static str>,
    session_theme: Option<&'static str>,
    session_extra_apks: &[PathBuf],
    session_boot_image: Option<serde_json::Value>,
    session_modules: &[serde_json::Value],
    dark_requested: bool,
    session_id: Option<String>,
) {
    let engine = engine.unwrap_or(Engine::RustVm);
    // ARTGC: the engine writes `art-frames/live-session.json` and
    // `session-exit.json` at shutdown, after the verifier's retention pass. If
    // this run pruned captures, reconcile those late records so nothing in the
    // artifacts directory names a file that is not there.
    let pruned_captures = raydo_verify::retention::finalize(artifacts);
    let Some(result) = envelope.result().cloned() else {
        return;
    };
    let Some(mut verdict) = result.get("verdict").cloned() else {
        return;
    };
    let unsupported_steps: Vec<serde_json::Value> = verdict
        .get("steps")
        .and_then(|steps| steps.as_array())
        .map(|steps| {
            steps
                .iter()
                .enumerate()
                .filter(|(_, step)| {
                    step.get("status").and_then(|s| s.as_str()) == Some("unsupported")
                })
                .map(|(index, step)| {
                    let capability = step
                        .pointer("/error/details/capability")
                        .and_then(|c| c.as_str())
                        .unwrap_or("unknown");
                    serde_json::json!({
                        "index": index,
                        "step": step.get("step").and_then(|k| k.as_str()).unwrap_or(""),
                        "capability": capability,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let retention_path = artifacts.join(raydo_verify::retention::RETENTION_JSON);
    let mut evidence = serde_json::json!({
        "artifacts": artifacts.display().to_string(),
        "verdict": artifacts.join(raydo_protocol::artifacts::VERDICT_JSON).display().to_string(),
        "engine_report": artifacts.join("engine.json").display().to_string(),
    });
    if retention_path.is_file() {
        evidence["retention"] = serde_json::json!(retention_path.display().to_string());
    }
    if pruned_captures > 0 {
        evidence["pruned_session_captures"] = serde_json::json!(pruned_captures);
    }
    let provenance = crate::provenance::run_evidence(trust);
    // W46: the session's own exit record belongs in the verdict artifacts, not
    // only in the engine's frames directory. A future death is then classified
    // from the verdict a caller already keeps.
    let session_exit = crate::failure::read_session_exit(artifacts);
    let session_exit_summary = session_exit
        .as_ref()
        .map(|doc| crate::failure::session_exit_summary(doc, artifacts));
    let mut timing = step_timing(&verdict, session_boot_ms);
    timing["boot_image"] = session_boot_image.unwrap_or(serde_json::Value::Null);
    let engine_block = serde_json::json!({
        "engine": engine.as_str(),
        "mode": mode.as_str(),
        "trust": trust.as_str(),
        "evidence_provenance": provenance["evidence_provenance"].clone(),
        "unsupported_steps": unsupported_steps,
        "evidence": evidence,
        "timing": timing,
        "session_exit": session_exit_summary,
        // NET4: the addressable id (`raydo_net` resolves `raydo-<id>`).
        "session_id": session_id,
        "commands": caps.map(|caps| serde_json::json!({
            "supported": caps.names(),
            "missing": caps.missing(),
        })),
        // `explicit` means "the caller picked the engine", not "the engine is
        // not the build default": `--reference` without `--engine` selects the
        // replay engine by implication, so that run is not explicit.
        "explicit": args.engine_explicit() || mode == Mode::Preview,
        "modules": session_modules,
        "animations": session_animations.unwrap_or("on"),
        "theme": session_theme.unwrap_or("light"),
        "insets": session_insets
            .unwrap_or(raydo_services::wms::DEFAULT_INSETS_MODE.as_str()),
        "extra_apks": session_extra_apks
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    });
    // FB4: a run owns its artifacts directory. When `--overwrite` replaced a
    // previous run's evidence, say so in the verdict itself (the marker records
    // the id too), so "what was here before" is never silent.
    if let Some(previous) = raydo_protocol::artifacts::read_run_marker(artifacts)
        .and_then(|marker| marker.overwrote_run_id)
    {
        if let Some(object) = verdict.as_object_mut() {
            object.insert(
                "artifacts_overwrote_run".to_string(),
                serde_json::json!(previous),
            );
            if let Some(notes) = object.get_mut("notes").and_then(|v| v.as_array_mut()) {
                notes.push(serde_json::json!(format!(
                    "artifacts: --overwrite replaced the evidence of run {previous}"
                )));
            }
        }
    }
    // ADR-0029 item 4/5: the attached modules are evidence, so they are written
    // into `verdict.json` exactly as the launcher reported them. A run that
    // relied on `stub`/`scripted` says so in `notes`, so a reader can never
    // mistake a stand-in for a real implementation.
    let module_notes = module_fidelity_notes(session_modules);
    if let Some(object) = verdict.as_object_mut() {
        if !session_modules.is_empty() {
            object.insert("modules".to_string(), serde_json::json!(session_modules));
        }
        if !module_notes.is_empty() {
            let notes = object
                .entry("notes".to_string())
                .or_insert_with(|| serde_json::json!([]));
            if let Some(list) = notes.as_array_mut() {
                for note in &module_notes {
                    list.push(serde_json::json!(note));
                }
            }
        }
        // S3: the Google Play services probes Raydo answered "absent" are
        // evidence too: a flow that failed because the app wanted GMS is
        // explained here, and a flow that passed is not a claim GMS was there.
        if let Some(mut gms) =
            verdict_gms_probed(session_modules, crate::failure::read_gms_probed(artifacts))
        {
            let note = gms
                .as_object_mut()
                .and_then(|block| block.remove("note"))
                .and_then(|note| note.as_str().map(str::to_string));
            object.insert("gms_probed".to_string(), gms);
            if let Some(note) = note {
                let notes = object
                    .entry("notes".to_string())
                    .or_insert_with(|| serde_json::json!([]));
                if let Some(list) = notes.as_array_mut() {
                    list.push(serde_json::json!(note));
                }
            }
        }
        object.insert("engine".to_string(), engine_block["engine"].clone());
        object.insert("mode".to_string(), engine_block["mode"].clone());
        object.insert(
            "unsupported_steps".to_string(),
            engine_block["unsupported_steps"].clone(),
        );
        object.insert("evidence".to_string(), engine_block["evidence"].clone());
        object.insert("animations".to_string(), engine_block["animations"].clone());
        object.insert("theme".to_string(), engine_block["theme"].clone());
        object.insert("insets".to_string(), engine_block["insets"].clone());
        object.insert("extra_apks".to_string(), engine_block["extra_apks"].clone());
        let webview_attached = session_modules.iter().any(|module| {
            module.get("id").and_then(|v| v.as_str()) == Some("webview")
                && module.get("state").and_then(|v| v.as_str()) == Some("attached")
        });
        if webview_attached && (dark_requested || session_theme == Some("dark")) {
            object.insert(
                "webview_css_color_scheme".to_string(),
                serde_json::json!("unchanged"),
            );
            object.insert(
                "fidelity_note".to_string(),
                serde_json::json!(
                    "WebView CSS prefers-color-scheme is not changed by Raydo theme control: the host-shared Chromium broker has no theme channel; pages using prefers-color-scheme keep the broker default. Android framework resources (-night) and uiMode are changed."
                ),
            );
        }
        if let Some(summary) = &session_exit_summary {
            object.insert("session_exit".to_string(), summary.clone());
        }
    }
    // PROVENANCE: the verifier writes the input block (absolute paths, digests,
    // engine, fidelity, warnings); here it is restated with the engine that
    // **actually** ran and copied into the envelope `result`, so the same facts
    // are in `verdict.json`, the JSON reply and the human summary line. A pass
    // that names neither its scenario nor its APK is not evidence.
    let provenance = verdict_provenance(&mut verdict, engine);
    crate::provenance::annotate_verdict(&mut verdict, trust);

    let preview_downgrade = mode == Mode::Preview && crate::engine::preview_downgrade(&mut verdict);
    // Evidence files: the annotated verdict (engine/mode fields are additive) and
    // a compact engine report. A write that fails for lack of host space is a
    // structured, retryable HOST_DISK_FULL — never a silent pass and never a
    // panic with an empty stderr (W43: nine such runs in the ENOSPC window).
    let mut write_error: Option<(std::io::Error, PathBuf)> = None;
    if let Err(error) = std::fs::create_dir_all(artifacts) {
        write_error = Some((error, artifacts.to_path_buf()));
    }
    if write_error.is_none() {
        let verdict_path = artifacts.join(raydo_protocol::artifacts::VERDICT_JSON);
        match serde_json::to_string_pretty(&verdict) {
            Ok(text) => {
                if let Err(error) = crate::failure::write_artifact(&verdict_path, text.as_bytes()) {
                    write_error = Some((error, verdict_path));
                }
            }
            Err(error) => {
                write_error = Some((
                    std::io::Error::other(format!("serialize verdict: {error}")),
                    verdict_path,
                ));
            }
        }
    }
    if write_error.is_none() {
        let engine_path = artifacts.join("engine.json");
        let body = serde_json::json!({
            "request_id": envelope.request_id(),
            "engine": engine_block,
            "verdict_status": verdict.get("verdict"),
            "provenance_rule": provenance["rule"].clone(),
        });
        match serde_json::to_string_pretty(&body) {
            Ok(text) => {
                if let Err(error) = crate::failure::write_artifact(&engine_path, text.as_bytes()) {
                    write_error = Some((error, engine_path));
                }
            }
            Err(error) => {
                write_error = Some((
                    std::io::Error::other(format!("serialize engine report: {error}")),
                    engine_path,
                ));
            }
        }
    }
    if write_error.is_none() {
        crate::provenance::annotate_step_artifacts(&verdict, artifacts, trust);
    }
    let mut annotated_result = result;
    annotated_result["verdict"] = verdict;
    // PROVENANCE: the same block as `verdict.json`, in the envelope `result`,
    // so `jq .result.provenance` answers "which scenario and APK was this?"
    // without opening the artifacts directory.
    annotated_result["provenance"] = provenance;
    if let Some((error, path)) = write_error {
        let protocol = crate::failure::write_failure(&error, &path);
        *envelope = Envelope::failure(
            envelope.request_id().to_string(),
            envelope.backend(),
            envelope.fidelity(),
            protocol,
            envelope.metrics(),
        )
        .with_value_result(annotated_result);
    } else if preview_downgrade {
        let failure = Envelope::failure(
            new_request_id(),
            envelope.backend(),
            envelope.fidelity(),
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "preview output (mode: preview) is not a real verification",
            )
            .with_details(serde_json::json!({"capability": "mode.live", "mode": "preview"})),
            envelope.metrics(),
        );
        *envelope = failure.with_value_result(annotated_result);
    } else {
        *envelope = envelope.clone().with_value_result(annotated_result);
    }
}

/// Restate the verifier's provenance block with the engine that actually ran.
///
/// The verifier writes the block (it knows the input digests and the warnings);
/// the CLI knows which engine the backend turned out to be, so the engine and
/// fidelity are refreshed here — the verdict names the engine that ran, never
/// the one that was asked for. If a verdict somehow arrives without a block
/// (a backend that skipped the verifier), one is rebuilt from the verdict's own
/// `app`/`scenario` identities rather than leaving the reply without
/// provenance.
fn verdict_provenance(verdict: &mut serde_json::Value, engine: Engine) -> serde_json::Value {
    let fidelity = verdict
        .get("fidelity")
        .cloned()
        .and_then(|value| serde_json::from_value::<Fidelity>(value).ok())
        .unwrap_or(Fidelity::StaticAnalysis);
    let mut block = match verdict.get("provenance").cloned().filter(|value| value.is_object()) {
        Some(block) => block,
        None => {
            let apk = verdict
                .pointer("/app/path")
                .and_then(|value| value.as_str())
                .map(PathBuf::from)
                .unwrap_or_default();
            let scenario = verdict
                .pointer("/scenario/path")
                .and_then(|value| value.as_str())
                .map(PathBuf::from);
            raydo_protocol::provenance::block(
                &apk,
                scenario.as_deref(),
                engine.as_str(),
                fidelity,
            )
        }
    };
    if let Some(object) = block.as_object_mut() {
        object.insert("engine".to_string(), serde_json::json!(engine.as_str()));
        object.insert(
            "fidelity".to_string(),
            serde_json::json!(verdict
                .get("fidelity")
                .and_then(|value| value.as_str())
                .unwrap_or(fidelity.as_str())),
        );
    }
    if let Some(object) = verdict.as_object_mut() {
        object.insert("provenance".to_string(), block.clone());
    }
    block
}

/// Per-step cost accounting for the engine report.
///
/// The verdict already carries `steps[].duration_ms` for every executed step.
/// What it cannot carry is the cost that happens outside a step: the guest boot
/// before the executor's clock starts (`session_start_ms`) and the part of the
/// verdict's own wall time that no step was charged with (the `assert_log`
/// wait-for-log poll, which runs before the step timer starts, and evidence
/// writes). Both are named here so a cost table has no unexplained residual.
fn step_timing(verdict: &serde_json::Value, session_boot_ms: Option<u64>) -> serde_json::Value {
    let steps: Vec<serde_json::Value> = verdict
        .get("steps")
        .and_then(|steps| steps.as_array())
        .map(|steps| {
            steps
                .iter()
                .map(|step| {
                    serde_json::json!({
                        "index": step.get("index"),
                        "step": step.get("step"),
                        "status": step.get("status"),
                        "wall_ms": step.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let attributed: u64 = steps
        .iter()
        .map(|step| step.get("wall_ms").and_then(|v| v.as_u64()).unwrap_or(0))
        .sum();
    let wall_ms = verdict
        .pointer("/resources/wall_ms")
        .and_then(|v| v.as_u64());
    serde_json::json!({
        "unit": "ms",
        "steps": steps,
        "attributed_ms": attributed,
        "verdict_wall_ms": wall_ms,
        "unattributed_ms": wall_ms.map(|wall| wall.saturating_sub(attributed)),
        "session_start_ms": session_boot_ms,
        "note": "session_start_ms is the guest boot before the executor clock; \
                 unattributed_ms is verdict wall that no step timer covered \
                 (wait-for-log polling before a step starts, evidence writes)",
    })
}

fn finish_run(
    envelope: &Envelope,
    args: &VerifyArgs,
    artifacts: &Path,
    trust: Option<crate::trust::Trust>,
) -> ExitCode {
    finish(
        &crate::trust::stamp_envelope(envelope, trust),
        args,
        artifacts,
    )
}

fn finish(envelope: &Envelope, args: &VerifyArgs, artifacts: &Path) -> ExitCode {
    if args.json {
        print_json(envelope);
    } else {
        print_summary(envelope, artifacts);
    }
    if !envelope.status().is_pass() {
        // Always name the failure on stderr too: a caller that captures only
        // stderr must still see the code (W43: rc 101 with empty stderr).
        if let Some(error) = envelope.error() {
            eprintln!(
                "verify: {} ({}): {} [class={}, retryable={}]",
                error.code, error.class, error.message, error.class, error.retryable
            );
        }
    }
    if envelope.status().is_pass() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_summary(envelope: &Envelope, artifacts: &Path) {
    println!(
        "verify: {} (ok={}, backend={}, fidelity={})",
        envelope.status(),
        envelope.ok(),
        envelope.backend(),
        envelope.fidelity()
    );
    if let Some(verdict) = envelope.result().and_then(|result| result.get("verdict")) {
        let engine = verdict
            .get("engine")
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let mode = verdict.get("mode").and_then(|v| v.as_str()).unwrap_or("-");
        println!("  engine: {engine} (mode: {mode})");
        if let Some(modules) = verdict.get("modules").and_then(|v| v.as_array()) {
            let attached: Vec<String> = modules
                .iter()
                .filter(|module| module.get("state").and_then(|v| v.as_str()) == Some("attached"))
                .map(|module| {
                    format!(
                        "{}:{}",
                        module.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                        module.get("profile").and_then(|v| v.as_str()).unwrap_or("")
                    )
                })
                .collect();
            let off: Vec<&str> = modules
                .iter()
                .filter(|module| module.get("state").and_then(|v| v.as_str()) != Some("attached"))
                .filter_map(|module| module.get("id").and_then(|v| v.as_str()))
                .collect();
            if !attached.is_empty() || !off.is_empty() {
                println!(
                    "  services: {} attached{}",
                    attached.join(", "),
                    if off.is_empty() {
                        String::new()
                    } else {
                        format!("; off: {}", off.join(", "))
                    }
                );
            }
        }
        // PROVENANCE: the human summary names the scenario and the APK it
        // judged, with the 12-character digests. Before this line, a mistyped
        // scenario path could run an older scenario against a stale APK and
        // print `verify: pass` with no way to tell which files were used
        // (feedback 2026-11-14).
        if let Some(block) = envelope
            .result()
            .and_then(|result| result.get("provenance"))
            .or_else(|| verdict.get("provenance"))
        {
            println!(
                "  provenance: {}",
                raydo_protocol::provenance::summary_line(block)
            );
        }
        if let Some(steps) = verdict.get("unsupported_steps").and_then(|v| v.as_array()) {
            for step in steps {
                println!(
                    "  unsupported: {} [{}]",
                    step.get("capability")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown"),
                    step.get("step").and_then(|v| v.as_str()).unwrap_or("")
                );
            }
        }
    }
    if let Some(error) = envelope.error() {
        println!("  error: {}: {}", error.code, error.message);
    }
    println!("  artifacts: {}", artifacts.display());
    if let Some(result) = envelope.result() {
        if let Some(steps) = result
            .get("verdict")
            .and_then(|verdict| verdict.get("steps"))
            .and_then(|steps| steps.as_array())
        {
            println!("  steps: {}", steps.len());
        }
    }
}

fn default_artifacts(scenario: &Path) -> PathBuf {
    let stem = scenario
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("scenario");
    PathBuf::from("out").join(stem)
}

fn parse_fidelity(value: &str) -> Option<Fidelity> {
    serde_json::from_value(serde_json::Value::String(value.to_string())).ok()
}

fn new_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("req_{:x}_{:x}", std::process::id(), nanos)
}

fn print_json<T: serde::Serialize>(value: &T) {
    crate::print_json(value);
}

/// Resolve the APK the same way `verify` does: `--apk` wins, otherwise the
/// scenario's `app` field relative to the scenario file (or the cwd).
pub fn resolve_apk(path: &Path, scenario: &Path) -> Result<PathBuf, ProtocolError> {
    let scenario_text = std::fs::read_to_string(scenario).map_err(|error| {
        ProtocolError::new(
            ErrorCode::InvalidScenario,
            format!("cannot read scenario {}: {error}", scenario.display()),
        )
    })?;
    let app = scenario_text
        .lines()
        .find_map(|line| line.trim().strip_prefix("app:"))
        .map(|value| {
            value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string()
        });
    if path != scenario {
        return Ok(path.to_path_buf());
    }
    let Some(app) = app else {
        return Err(ProtocolError::new(
            ErrorCode::InvalidScenario,
            format!("scenario {} has no `app:` field", scenario.display()),
        ));
    };
    let app = PathBuf::from(app);
    if app.is_absolute() {
        return Ok(app);
    }
    let candidate = scenario
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join(&app))
        .unwrap_or_else(|| app.clone());
    Ok(if candidate.exists() { candidate } else { app })
}

/// MPROC1: a scenario's `extra_apks`, resolved the way `app:` is (absolute, else
/// relative to the scenario file, else as written).
///
/// A listed path that does not exist is a structured failure before any guest
/// starts: a run must never silently install fewer packages than the scenario
/// declares, because every later assertion would then measure a different
/// device than the one the scenario describes.
pub fn resolve_extra_apks(
    scenario: &Path,
    parsed: &raydo_protocol::scenario::Scenario,
) -> Result<Vec<PathBuf>, ProtocolError> {
    let declared = parsed.extra_apks.clone().unwrap_or_default();
    let base = scenario
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let mut out = Vec::with_capacity(declared.len());
    for raw in declared {
        let path = PathBuf::from(raw.trim());
        let resolved = if path.is_absolute() {
            path
        } else if let Some(base) = &base {
            let candidate = base.join(&path);
            if candidate.exists() {
                candidate
            } else {
                path
            }
        } else {
            path
        };
        if !resolved.is_file() {
            return Err(ProtocolError::new(
                ErrorCode::ApkIo,
                format!(
                    "scenario {} lists extra_apks: {} which is not a file",
                    scenario.display(),
                    resolved.display()
                ),
            ));
        }
        out.push(resolved);
    }
    Ok(out)
}

/// MPROC7: a scenario's launch-step `idle_kill_seconds` (the launcher option).
///
/// The value belongs to the *launch* step but must reach the launcher before it
/// starts (the launcher owns the idle timer), so the scenario is read before the
/// session is created. A scenario with several launch steps that disagree is a
/// scenario error: one launcher has one idle rule.
/// LAUNCHEXTRAS: the launch `Intent` the scenario's first `launch` step
/// declares (action, data URI, typed extras), resolved before the session
/// starts because the launcher owns the first launch.
///
/// One rule: every `launch` step that declares Intent fields must declare the
/// same Intent. A session is one guest process whose first launch already
/// received an Intent; a step that asked for a different one would be the
/// WVFAIR silent drop again, so it is an `INVALID_SCENARIO` before any guest
/// exists.
pub fn resolve_launch_intent(
    scenario: &Path,
    parsed: &raydo_protocol::scenario::Scenario,
    non_launcher_component: impl Fn(&str) -> Option<String>,
) -> Result<raydo_protocol::LaunchIntent, ProtocolError> {
    let launches: Vec<_> = parsed
        .steps
        .iter()
        .filter_map(|step| step.launch.as_ref())
        .map(|launch| raydo_protocol::LaunchIntent {
            action: launch.intent_action.clone(),
            data: launch.data.clone(),
            extras: launch.extras.clone(),
            component: launch.activity.as_deref().and_then(&non_launcher_component),
            ..Default::default()
        })
        .collect();
    let names_a_screen = launches.iter().any(|launch| launch.component.is_some());
    let mut value = raydo_protocol::LaunchIntent::default();
    for (index, declared) in launches.into_iter().enumerate() {
        if declared.is_empty() && !names_a_screen {
            continue;
        }
        if value.is_empty() && (index == 0 || !names_a_screen) {
            value = declared;
        } else if value != declared {
            return Err(ProtocolError::new(
                ErrorCode::InvalidScenario,
                format!(
                    "scenario {} declares two different launch Intents ({} vs {}); one session is                      one guest whose first launch already received its Intent",
                    scenario.display(),
                    serde_json::to_string(&value).unwrap_or_default(),
                    serde_json::to_string(&declared).unwrap_or_default()
                ),
            ));
        }
    }
    Ok(value)
}

pub fn resolve_launch_app_files(
    scenario: &Path,
    parsed: &raydo_protocol::scenario::Scenario,
) -> Result<Vec<raydo_protocol::AppFile>, ProtocolError> {
    let mut declared: Option<Vec<raydo_protocol::AppFile>> = None;
    for step in &parsed.steps {
        let Some(launch) = &step.launch else { continue };
        if launch.app_files.is_empty() {
            continue;
        }
        if let Some(previous) = &declared {
            if previous != &launch.app_files {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidScenario,
                    format!(
                        "scenario {} declares two different launch.app_files lists; one session is \
                         one guest whose app data is seeded once",
                        scenario.display()
                    ),
                ));
            }
        } else {
            declared = Some(launch.app_files.clone());
        }
    }
    let Some(files) = declared else {
        return Ok(Vec::new());
    };
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|path| path.canonicalize().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut roots = vec![cwd];
    if let Some(extra) = std::env::var_os("RAYDO_ALLOWED_ROOTS") {
        for path in std::env::split_paths(&extra) {
            if let Ok(canonical) = path.canonicalize() {
                roots.push(canonical);
            }
        }
    }
    let base = scenario
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let mut out = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        if let Err(reason) = raydo_protocol::AppDataPath::parse(&file.path) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidScenario,
                format!("scenario {} launch.app_files[{index}]: {reason}", scenario.display()),
            ));
        }
        let raw = PathBuf::from(file.host_path.trim());
        let candidate = if raw.is_absolute() {
            raw
        } else if let Some(base) = &base {
            let sibling = base.join(&raw);
            if sibling.exists() {
                sibling
            } else {
                raw
            }
        } else {
            raw
        };
        let candidate = candidate
            .canonicalize()
            .unwrap_or(candidate);
        let raw_host = candidate.display().to_string();
        match crate::engine::app_files::resolve_spec(&file.path, &raw_host, &roots) {
            Ok(spec) => out.push(spec),
            Err(reason) => {
                return Err(ProtocolError::new(
                    ErrorCode::UnsafePath,
                    format!(
                        "scenario {} launch.app_files[{index}] `{}`: {reason}",
                        scenario.display(),
                        file.path
                    ),
                ))
            }
        }
    }
    Ok(out)
}

pub fn resolve_idle_kill_seconds(
    scenario: &Path,
    parsed: &raydo_protocol::scenario::Scenario,
) -> Result<Option<u64>, ProtocolError> {
    let mut value: Option<u64> = None;
    for step in &parsed.steps {
        let Some(launch) = &step.launch else { continue };
        let Some(secs) = launch.idle_kill_seconds else {
            continue;
        };
        if let Some(previous) = value {
            if previous != secs {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidScenario,
                    format!(
                        "scenario {} sets launch.idle_kill_seconds to {previous} and {secs}; one \
                         launcher has one idle rule",
                        scenario.display()
                    ),
                ));
            }
        }
        value = Some(secs);
    }
    Ok(value)
}

#[cfg(test)]
mod gms_evidence_tests {
    use super::{module_fidelity_notes, verdict_gms_probed};
    use raydo_services::module::{ModuleSpec, SessionModules};
    use serde_json::{json, Value};

    fn session_with(spec: &str) -> SessionModules {
        let mut session = SessionModules::new();
        session
            .attach(&[ModuleSpec::parse(spec).expect("valid module spec")])
            .expect("module attaches");
        session
    }

    fn row_for(session: &SessionModules, id: &str) -> Value {
        session
            .verdict_modules()
            .into_iter()
            .find(|row| row.get("id").and_then(|v| v.as_str()) == Some(id))
            .unwrap_or_else(|| panic!("{id} row present"))
    }

    #[test]
    fn gms_scripted_label_and_stub_label_come_from_the_attached_report() {
        for (spec, label) in [
            ("gms:scripted", "gms:scripted(fcm)"),
            ("gms:stub", "gms:stub(fcm)"),
        ] {
            let session = session_with(spec);
            let row = row_for(&session, "gms");
            let notes = module_fidelity_notes(&[row]);
            assert_eq!(notes.len(), 1, "{spec}");
            assert!(notes[0].contains(label), "{spec}: {}", notes[0]);
            assert!(
                notes[0].contains("spoofed_signature:false"),
                "{spec}: {}",
                notes[0]
            );
            assert!(notes[0].contains("(not `real`)"), "{spec}: {}", notes[0]);
        }
    }

    #[test]
    fn gms_stub_label_on_a_real_attached_report_matches_the_report_details() {
        let session = session_with("gms:stub");
        let row = row_for(&session, "gms");
        assert_eq!(row["state"], "attached");
        assert_eq!(row["profile"], "stub");
        assert_eq!(row.pointer("/details/label").and_then(Value::as_str), Some("gms:stub(fcm)"));
        assert_eq!(
            row.pointer("/details/spoofed_signature").and_then(Value::as_bool),
            Some(false)
        );
        let notes = module_fidelity_notes(&[row]);
        assert!(notes[0].contains("gms:stub(fcm)"));
        assert!(notes[0].contains("spoofed_signature:false"));
    }

    #[test]
    fn gms_off_note_has_no_attached_label() {
        let session = session_with("gms:off");
        let row = row_for(&session, "gms");
        assert_eq!(row["state"], "off");
        let notes = module_fidelity_notes(&[row]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("fidelity: module `gms` is off ("));
        assert!(!notes[0].contains("gms:stub(fcm)"));
        assert!(!notes[0].contains("gms:scripted(fcm)"));
        assert!(!notes[0].contains("gms:off(fcm)"));
        assert!(!notes[0].contains("spoofed_signature"));
    }

    #[test]
    fn unrelated_module_notes_are_preserved() {
        let rows = vec![
            json!({
                "id": "feedback.vibrator",
                "profile": "stub",
                "state": "attached",
                "details": null
            }),
            json!({
                "id": "system.jobs",
                "profile": "scripted",
                "state": "attached",
                "details": {"pushes": 1}
            }),
            json!({
                "id": "location",
                "profile": "real",
                "state": "attached",
                "reason": "software fallback",
                "details": {"fidelity": "software"}
            }),
            json!({
                "id": "sensors",
                "profile": "off",
                "state": "off",
                "reason": "module is off; attach it"
            }),
        ];
        let notes = module_fidelity_notes(&rows);
        assert_eq!(
            notes,
            vec![
                "fidelity: module `feedback.vibrator` is attached at `stub` (not `real`); every result that depends on it is that fidelity, not a real implementation".to_string(),
                "fidelity: module `system.jobs` is attached at `scripted` (not `real`); every result that depends on it is that fidelity, not a real implementation".to_string(),
                "fidelity: module `location` is attached at `software` (software fallback)".to_string(),
                "fidelity: module `sensors` is off (module is off; attach it); behaviour that needs it is unsupported, never a pass".to_string(),
            ]
        );
    }

    #[test]
    fn attached_synthetic_gms_never_attaches_an_absence_claim() {
        let probed = Some(json!({
            "total": 2,
            "packages": {"com.google.android.gms": 2},
            "answered": "absent",
            "note": "gms_probed: the app probed Google Play services"
        }));
        for spec in ["gms:scripted", "gms:stub"] {
            let session = session_with(spec);
            let row = row_for(&session, "gms");
            assert_eq!(verdict_gms_probed(&[row], probed.clone()), None, "{spec}");
        }
        let absent = vec![json!({
            "id": "gms",
            "profile": "off",
            "state": "off",
            "reason": "module is off"
        })];
        assert_eq!(verdict_gms_probed(&absent, probed.clone()), probed);
        let unrelated = vec![json!({
            "id": "sensors",
            "profile": "scripted",
            "state": "attached"
        })];
        assert_eq!(verdict_gms_probed(&unrelated, probed.clone()), probed);
        assert_eq!(verdict_gms_probed(&unrelated, None), None);
    }
}

#[cfg(test)]
mod final_logd_merge_tests {
    use super::merge_final_logd;

    /// REFAPPE2E: entries the verifier never flushed (the guest's last words, here
    /// a fatal assertion) reach `logs/logcat.txt`; entries it already has do not
    /// repeat, and without a dump the file is untouched.
    #[test]
    fn merge_appends_only_the_missing_tail() {
        let dir = std::env::temp_dir().join(format!("merge-logd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let logcat = dir.join("logs/logcat.txt");
        let head = "--------- beginning of main\n  1000      1  I t: one\n  1000      2  I t: two\n";
        std::fs::write(&logcat, head).unwrap();
        merge_final_logd(&dir).unwrap(); // no dump: untouched
        assert_eq!(std::fs::read_to_string(&logcat).unwrap(), head);
        std::fs::write(
            dir.join("art-frames/session-exit.json"),
            "{\"utc_ms\":9999}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("art-frames/logd-final.jsonl"),
            concat!(
                "{\"seq\":1,\"prio\":4,\"tag\":\"t\",\"message\":\"one\",\"ts_ms\":1000}\n",
                "{\"seq\":2,\"prio\":4,\"tag\":\"t\",\"message\":\"two\",\"ts_ms\":1001}\n",
                "{\"seq\":3,\"prio\":7,\"tag\":\"x\",\"message\":\"assertion failed: boom\",\"ts_ms\":1234}\n",
                "{\"seq\":4,\"prio\":4,\"tag\":\"x\",\"message\":\"unstamped tail\"}\n"
            ),
        )
        .unwrap();
        merge_final_logd(&dir).unwrap();
        merge_final_logd(&dir).unwrap(); // idempotent
        let text = std::fs::read_to_string(&logcat).unwrap();
        assert_eq!(text.matches("one").count(), 1);
        assert_eq!(text.matches("assertion failed: boom").count(), 1);
        assert!(text.contains("  1234      3  E x: assertion failed: boom"));
        assert!(text.contains("  9999      4  I x: unstamped tail"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_dump_is_an_error_not_a_silent_skip() {
        let dir = std::env::temp_dir().join(format!("merge-logd-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("art-frames/logd-final.jsonl"),
            concat!(
                "{\"seq\":1,\"prio\":4,\"tag\":\"t\",\"message\":\"one\"}\n",
                "not json at all\n"
            ),
        )
        .unwrap();
        let error = merge_final_logd(&dir).err().expect("malformed dump must error");
        assert_eq!(error.reason, "dump_invalid");
        assert!(!dir.join("logs/logcat.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_steps_must_name_one_screen() {
        let intent = |body: &str| {
            let base = "version: 1\nname: d\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\nsteps:\n";
            let parsed = raydo_protocol::scenario::Scenario::from_yaml_str_unvalidated(&format!("{base}{body}")).unwrap();
            super::resolve_launch_intent(std::path::Path::new("d.yaml"), &parsed, |activity| {
                (activity != "a/.Main").then(|| activity.to_string())
            })
        };
        let main = "  - launch: {activity: a/.Main}\n";
        let other = "  - launch: {activity: a/.Other}\n";
        assert!(intent(main).unwrap().is_empty());
        assert_eq!(intent(&format!("{other}{other}")).unwrap().component.as_deref(), Some("a/.Other"));
        for mixed in [format!("{main}{other}"), format!("{other}{main}")] {
            assert_eq!(intent(&mixed).unwrap_err().code, raydo_protocol::ErrorCode::InvalidScenario);
        }
    }

    #[test]
    fn metro5_debug_http_host_comes_from_a_pre_launch_start() {
        let base = "version: 1\nname: d\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\nneeds_env: [metro]\nexpectation_reason: metro\nsteps:\n";
        let parse = |body: &str| {
            raydo_protocol::scenario::Scenario::from_yaml_str_unvalidated(&format!("{base}{body}")).unwrap()
        };
        let with = parse("  - dev_server: {op: start, project: p, port: 19000, debug_http_host: true}\n  - launch: {activity: a/.Main}\n");
        assert_eq!(super::debug_http_host_of(&with).as_deref(), Some("localhost:19000"));
        let without = parse("  - dev_server: {op: start, project: p, port: 8081}\n  - launch: {activity: a/.Main}\n");
        assert_eq!(super::debug_http_host_of(&without), None, "opt-in only");
        let after = parse("  - launch: {activity: a/.Main}\n  - dev_server: {op: start, project: p, port: 8081, debug_http_host: true}\n");
        assert_eq!(super::debug_http_host_of(&after), None);
        let restarted = parse("  - dev_server: {op: start, project: p, port: 8081, debug_http_host: true}\n  - dev_server: {op: stop}\n  - dev_server: {op: start, project: p, port: 19000, debug_http_host: true}\n  - launch: {activity: a/.Main}\n");
        assert_eq!(super::debug_http_host_of(&restarted).as_deref(), Some("localhost:19000"), "the latest request wins");
        let key_first = parse("  - key: {key: menu}\n  - dev_server: {op: start, project: p, port: 8081, debug_http_host: true}\n");
        assert_eq!(super::debug_http_host_of(&key_first), None, "a key step already booted the guest");
    }

    #[test]
    fn detects_dev_server_start_before_launch() {
        let dir = std::env::temp_dir().join(format!("dev-server-before-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let base = concat!(
            "version: 1\n",
            "name: test\n",
            "description: test deferred art start\n",
            "app: a.apk\n",
            "engine: art\n",
            "fallback: report-and-escalate\n",
            "api_level: 34\n",
            "isolation: process\n",
            "display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\n",
            "capabilities: [lifecycle]\n",
            "needs_env: [metro]\n",
            "expectation_reason: needs metro\n",
            "budgets: {memory_mib: 512, wall_ms: 60000}\n",
            "steps:\n",
        );

        let before = dir.join("before.yaml");
        std::fs::write(
            &before,
            format!(
                "{base}  - dev_server: {{op: start, project: p, port: 8081}}\n  - launch: {{activity: a/.Main}}\n"
            ),
        )
        .unwrap();
        let before_scenario =
            raydo_protocol::scenario::Scenario::load(&before).expect("valid before scenario");
        assert!(super::scenario_starts_dev_server_before_launch(&before_scenario));

        let after = dir.join("after.yaml");
        std::fs::write(
            &after,
            format!(
                "{base}  - launch: {{activity: a/.Main}}\n  - dev_server: {{op: start, project: p, port: 8081}}\n"
            ),
        )
        .unwrap();
        let after_scenario =
            raydo_protocol::scenario::Scenario::load(&after).expect("valid after scenario");
        assert!(!super::scenario_starts_dev_server_before_launch(&after_scenario));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

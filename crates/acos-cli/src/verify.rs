//! `acos verify <scenario.yaml> [--apk ...]` — the scenario runner entry point.
//!
//! Default backend is the native ACOS runtime (static manifest + M2 attach
//! boot); every capability it does not yet have is reported as `unsupported`.
//! Passing `--reference <dir>` selects the ART reference replay backend, which
//! serves the checked-in `art-reference` evidence so the assertion logic and
//! false-pass prevention can be exercised on this host.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use acos_protocol::artifacts::RunMarker;
use acos_protocol::commands::VerifyRequest;
use acos_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError, RequestBase,
};
use acos_verify::native::NativeBackend;
use acos_verify::reference::ReferenceBackend;
use acos_verify::Backend;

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
                acos_protocol::commands::VerifyEngine::RustVm.as_str()
            }
            None => acos_protocol::commands::DEFAULT_VERIFY_ENGINE_NAME,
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

/// Arguments for `acos verify`.
#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    /// Scenario YAML file to run (positional).
    pub scenario: Option<PathBuf>,

    /// Scenario YAML file to run (equivalent to the positional argument).
    #[arg(long = "scenario", value_name = "FILE")]
    pub scenario_flag: Option<PathBuf>,

    /// APK to run (overrides the scenario `app` field).
    #[arg(long)]
    pub apk: Option<PathBuf>,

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
    /// Equivalent to `acos launch --native`: the confinement is entered before
    /// the session worker (and therefore before guest code) starts, and the
    /// loader fails closed when it is unavailable.
    #[arg(long)]
    pub native: bool,

    /// Execution engine: `art` (default) or `rust-vm`. No fallback: `art`
    /// fails loudly when ART is unavailable, and never silently runs the Rust VM
    /// instead.
    ///
    /// The default comes from one constant
    /// (`acos_protocol::commands::DEFAULT_VERIFY_ENGINE`) — the same one the MCP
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
    /// `ACOS_WM_INSETS`. The build default is `report` (AOSP edge-to-edge,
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
    /// run. `ACOS_ALLOW_UNTRUSTED_FOR_TESTS=1` is accepted but redundant.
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
    /// that nothing references. Overrides `ACOS_KEEP_ARTIFACTS`.
    #[arg(long = "keep-artifacts", value_name = "all|referenced|none-on-pass")]
    pub keep_artifacts: Option<String>,

    /// Emit the standard ACOS JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,

    /// Expose this verification run to T3 Code's Device panel in watch-only mode.
    #[arg(long)]
    pub adb: bool,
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

    // A run owns its artifacts directory (FB4). Claim it **before** any session,
    // step or frame is written: a directory another run owns is refused with a
    // structured INVALID_ARGUMENT naming that run (`--overwrite` is the explicit
    // opt-in to replace it). This is one funnel for every front door: the CLI,
    // `acos serve`'s delegated tools and MCP `acos_verify` (which spawns this
    // command).
    let started_at = acos_verify::clock::rfc3339_from_unix_ms(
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
    if let Err(error) = acos_protocol::artifacts::claim_run_dir(&artifacts, &marker, overwrite) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::AcosNative,
            Fidelity::StaticAnalysis,
            error,
            Metrics::wall_ms(0),
        );
        // `finish_run` must not try to write into the directory it just refused,
        // so report through the same printer with the claimed path only.
        return finish(
            &crate::trust::stamp_envelope(&envelope, None),
            &args,
            &artifacts,
        );
    }

    // F10: `--flag` values are deterministic NAME=VALUE metadata recorded in
    // the reproducer, not options. A malformed one is a structured
    // INVALID_ARGUMENT (the run never starts), never a clap usage error that
    // hides which flag was wrong.
    for (index, flag) in args.flags.iter().enumerate() {
        if let Err(reason) = acos_protocol::commands::validate_reproducer_flag(flag) {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::AcosNative,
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
                ProtocolBackend::AcosNative,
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
            ProtocolBackend::AcosNative,
            Fidelity::StaticAnalysis,
            refusal,
            Metrics::wall_ms(0),
        );
        return finish_run(&envelope, &args, &artifacts, Some(trust));
    }

    // ARTGC: artifact retention is a launch-time choice like `animations` and
    // `insets`. Flag > `ACOS_KEEP_ARTIFACTS` > default (`referenced`). A bogus
    // flag is rejected here, not silently ignored; a bogus environment value
    // falls back to the default and the run records that in its verdict.
    if let Some(value) = args.keep_artifacts.as_deref() {
        match acos_verify::retention::KeepArtifacts::parse(value) {
            Some(mode) => {
                std::env::set_var(acos_verify::retention::KEEP_ARTIFACTS_ENV, mode.as_str())
            }
            None => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::AcosNative,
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
            ProtocolBackend::AcosNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("unknown --engine value {:?}", args.engine_name()),
            )
            .with_hint(format!(
                "Use `--engine {}` (default) or `--engine {}`. There is no silent fallback between engines.",
                acos_protocol::commands::DEFAULT_VERIFY_ENGINE_NAME,
                acos_protocol::commands::VerifyEngine::RustVm.as_str(),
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
            ProtocolBackend::AcosNative,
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
            ProtocolBackend::AcosNative,
            Fidelity::StaticAnalysis,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--engine art cannot be combined with --native",
            )
            .with_hint("`--native` selects the Rust loader inside the ACOS runtime; ART has its own process. Run them separately.")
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
                    ProtocolBackend::AcosNative,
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

    // P12: the session animation choice (CLI overrides the scenario). The
    // scenario is parsed here too because the CLI's `scenario` is still a path;
    // the verifier parses it again for its own validation.
    let scenario_animations = acos_protocol::scenario::Scenario::load(&scenario)
        .ok()
        .and_then(|scenario| scenario.animations);
    let animations: &'static str = match args
        .animations
        .as_deref()
        .or(scenario_animations.as_deref())
    {
        None => "on",
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "on" => "on",
            "off" => "off",
            other => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::AcosNative,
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
            ProtocolBackend::AcosNative,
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
    let scenario_insets = acos_protocol::scenario::Scenario::load(&scenario)
        .ok()
        .and_then(|scenario| scenario.insets);
    let requested_insets = args.insets.clone().or(scenario_insets);
    let insets_owned: String = match requested_insets {
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "carve" => "carve".to_string(),
            "report" => "report".to_string(),
            other => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::AcosNative,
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
        None => std::env::var(acos_services::wms::INSETS_ENV)
            .unwrap_or_else(|_| acos_services::wms::DEFAULT_INSETS_MODE.as_str().to_string()),
    };
    std::env::set_var(acos_services::wms::INSETS_ENV, &insets_owned);

    // ADR-0029 item 4: the scenario's `services:` block is applied at launch,
    // through the same validated spec path the launch request uses. A module
    // the engine cannot attach is a refusal here, before a guest exists.
    let scenario_services: Vec<serde_json::Value> =
        acos_protocol::scenario::Scenario::load(&scenario)
            .ok()
            .map(|scenario| {
                scenario
                    .services
                    .iter()
                    .map(|service| {
                        serde_json::json!({
                            "id": service.id,
                            "profile": service.profile,
                            "config": service.config,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
    let mut validated_services = Vec::new();
    for service in &scenario_services {
        match acos_services::module::ModuleSpec::from_json(service) {
            Ok(spec) => validated_services.push(spec.to_json()),
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::AcosNative,
                    Fidelity::StaticAnalysis,
                    ProtocolError::new(ErrorCode::InvalidScenario, error.to_string())
                        .with_hint("Fix the scenario `services:` entry; the profile must be one of off, stub, scripted, real.")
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
            ProtocolBackend::AcosNative,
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

    let request = VerifyRequest {
        base: RequestBase::new(request_id.clone()),
        apk: args.apk.as_ref().map(|path| path.display().to_string()),
        scenario: scenario.display().to_string(),
        artifacts: artifacts.display().to_string(),
        overwrite,
        reference: args
            .reference
            .as_ref()
            .map(|path| path.display().to_string()),
        required_fidelity,
        engine: match engine {
            Engine::Art => acos_protocol::VerifyEngine::Art,
            Engine::RustVm => acos_protocol::VerifyEngine::RustVm,
        },
        flags: args.flags.clone(),
        animations: args.animations.clone(),
        native: args.native,
    };

    let native = args.reference.is_none() && crate::native_launch::native_requested(args.native);
    if native {
        let path = args.apk.clone().unwrap_or_else(|| scenario.clone());
        let apk = match crate::verify::resolve_apk(&path, &scenario) {
            Ok(apk) => apk,
            Err(code) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::AcosNative,
                    Fidelity::StaticAnalysis,
                    code,
                    Metrics::wall_ms(0),
                );
                return finish_run(&envelope, &args, &artifacts, Some(trust));
            }
        };
        // The verifier must still be able to write its evidence directory, so
        // that path is added to the confinement's writable root explicitly.
        if let Err(error) = crate::native_launch::confine_native_launch_with_writable(
            &apk,
            Some(&artifacts),
            Some(&scenario),
        ) {
            let envelope = Envelope::failure(
                request_id,
                ProtocolBackend::AcosNative,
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
    // MPROC1: the extra packages this run installed (empty for a single-app
    // scenario), echoed in the verdict so the evidence names the package set.
    let mut session_extra_apks: Vec<PathBuf> = Vec::new();
    // H13b: the boot image the guest booted and whether its cache hit.
    let mut session_boot_image: Option<serde_json::Value> = None;
    // NET4: the id this run's session is addressed by. The relay session is
    // `acos-<id>`, so a run's network is reachable by `acos_net` like a serve
    // session's — the id is published in the engine report instead of dying with
    // the process.
    let mut session_id: Option<String> = None;
    let mut deferred_art_meta: Option<
        Arc<std::sync::Mutex<crate::engine::art::DeferredArtMeta>>,
    > = None;
    let mut verify_adb_ctx: Option<VerifyAdbContext> = None;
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
            let path = args.apk.clone().unwrap_or_else(|| scenario.clone());
            let apk = match resolve_apk(&path, &scenario) {
                Ok(apk) => apk,
                Err(code) => {
                    let envelope = Envelope::failure(
                        request_id,
                        ProtocolBackend::AcosNative,
                        Fidelity::StaticAnalysis,
                        code,
                        Metrics::wall_ms(0),
                    );
                    return finish_run(&envelope, &args, &artifacts, Some(trust));
                }
            };
            // MPROC1: the scenario's `extra_apks` (or none). A path that does
            // not resolve is a structured `APK_IO`/`INVALID_SCENARIO` failure
            // before any guest starts, never a silently smaller package set.
            let extra_apks = match resolve_extra_apks(&scenario) {
                Ok(paths) => paths,
                Err(error) => {
                    let envelope = Envelope::failure(
                        request_id,
                        ProtocolBackend::AcosNative,
                        Fidelity::StaticAnalysis,
                        error,
                        Metrics::wall_ms(0),
                    );
                    return finish_run(&envelope, &args, &artifacts, Some(trust));
                }
            };
            // MPROC7: the scenario's launch-time idle kill, for the same reason:
            // the launcher owns the timer, so it must be known before the guest
            // starts.
            let idle_kill_seconds = match resolve_idle_kill_seconds(&scenario) {
                Ok(value) => value,
                Err(error) => {
                    let envelope = Envelope::failure(
                        request_id,
                        ProtocolBackend::AcosNative,
                        Fidelity::StaticAnalysis,
                        error,
                        Metrics::wall_ms(0),
                    );
                    return finish_run(&envelope, &args, &artifacts, Some(trust));
                }
            };
            // LAUNCHEXTRAS: the launch Intent is resolved before the guest, for
            // the same reason as the idle kill: the launcher owns the first
            // launch, so a scenario's `intent_action`/`data`/`extras` must be
            // known before it starts. A `Parcelable` extra starts no guest with
            // an incomplete Intent; the launch step refuses it by name (its
            // status stays `unsupported`, which is what the scenario declares).
            let launch_intent = match resolve_launch_intent(&scenario) {
                Ok(intent) => {
                    if intent.unsupported_extra().is_some() {
                        acos_protocol::LaunchIntent::default()
                    } else {
                        intent
                    }
                }
                Err(error) => {
                    let envelope = Envelope::failure(
                        request_id,
                        ProtocolBackend::AcosNative,
                        Fidelity::StaticAnalysis,
                        error,
                        Metrics::wall_ms(0),
                    );
                    return finish_run(&envelope, &args, &artifacts, Some(trust));
                }
            };
            // ZPROD3: a `verify` run uses the same engine path as `acos serve`.
            // With `ACOS_ART_ZYGOTE=on` that means a persistent-zygote child
            // (`start_with_zygote`); with the flag off the host is disabled and
            // this is exactly `start_with_options`. One host per run: its `Drop`
            // closes the keeper, so a verify run never leaves a zygote behind.
            let zygote = Arc::new(crate::engine::zygote_host::ZygoteHost::for_artifacts(
                &artifacts,
            ));
            let adb_enabled =
                args.adb || std::env::var("ACOS_ADB").as_deref() == Ok("1");
            // METRO3b: when a scenario starts a host dev server before its first
            // `launch`, defer spawning the ART guest until `launch` runs so the
            // relay's host-port opt-in and Metro itself are already up before
            // the debug app executes `Application.onCreate`.
            let (session_box, cached_intent): (
                Box<dyn crate::engine::SessionBackend>,
                acos_protocol::LaunchIntent,
            ) = if scenario_starts_dev_server_before_launch(&scenario) {
                let (deferred, meta) = crate::engine::art::DeferredArtSession::new(
                    crate::engine::art::DeferredArtStart {
                        apk,
                        extra_apks,
                        artifacts: artifacts.clone(),
                        animations: animations.to_string(),
                        insets: insets_owned.clone(),
                        idle_kill_seconds,
                        zygote: Some(zygote),
                        session_id: None,
                        services: validated_services.clone(),
                        intent: launch_intent.clone(),
                    },
                );
                deferred_art_meta = Some(meta);
                (Box::new(deferred), launch_intent)
            } else {
                match crate::engine::art::ArtSession::start_with_apks_and_session(
                    &apk,
                    &extra_apks,
                    &artifacts,
                    animations,
                    &insets_owned,
                    idle_kill_seconds,
                    Some(zygote),
                    // NET4: one-shot runs are named by an id too (the engine
                    // generates `verify-<pid>`): the relay session is `acos-<id>`,
                    // so this run's network is addressable exactly like a serve
                    // session's, and the id is reported in `engine.json`.
                    None,
                    &validated_services,
                    &launch_intent,
                ) {
                    Ok(session) => {
                        session_id = Some(session.session_id().to_string());
                        session_boot_ms = Some(session.session_start_ms());
                        session_animations = Some(session.animations());
                        session_insets = Some(session.insets());
                        session_extra_apks = session.extra_apks().to_vec();
                        session_boot_image = session.boot_image().cloned();
                        (Box::new(session), launch_intent)
                    }
                    Err(error) => {
                        let mut protocol = error.to_protocol_error();
                        // W46: a session that refused to start still leaves its own
                        // record (full disk, seccomp, panic). Put those facts in the
                        // envelope instead of only a detail string.
                        crate::failure::attach_session_exit(&mut protocol, &artifacts);
                        let envelope = Envelope::failure(
                            request_id,
                            ProtocolBackend::AcosNative,
                            Fidelity::StaticAnalysis,
                            protocol,
                            Metrics::wall_ms(0),
                        );
                        return finish_run(&envelope, &args, &artifacts, Some(trust));
                    }
                }
            };
            if adb_enabled {
                let sid = session_id
                    .clone()
                    .unwrap_or_else(|| format!("verify-{}", std::process::id()));
                let (wrapped, ctx) = wrap_verify_session_for_adb(session_box, cached_intent, &sid);
                verify_adb_ctx = Some(ctx);
                EngineBackend::session(wrapped)
            } else {
                EngineBackend::session(session_box)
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
    let mut envelope = acos_verify::verify(&request, &mut guarded);
    // W46: tear the session down *before* annotating, so the launcher's own
    // `session-exit.json` exists when the verdict artifacts are written. The
    // record is evidence for a pass as well as for a failure (a clean run ends
    // with guest_exit=0), and a caller that keeps only the artifacts keeps it.
    drop(guarded);
    let (device_panel_info, ignored_panel_events) = if let Some(ctx) = verify_adb_ctx.take() {
        let info = Some(ctx.device_panel_info.clone());
        let events = ctx.finish();
        (info, events)
    } else {
        (None, Vec::new())
    };
    if let Some(meta) = deferred_art_meta.and_then(|m| m.lock().ok().map(|g| {
        (
            g.session_id.clone(),
            g.session_boot_ms,
            g.session_animations,
            g.session_insets,
            g.session_extra_apks.clone(),
            g.session_boot_image.clone(),
            g.module_rows.clone(),
        )
    })) {
        session_id = meta.0;
        session_boot_ms = meta.1;
        session_animations = meta.2;
        session_insets = meta.3;
        session_extra_apks = meta.4;
        session_boot_image = meta.5;
        if meta.6.is_some() {
            live_module_rows = meta.6;
        }
    }
    if trust == crate::trust::Trust::Trusted {
        merge_final_logd(&artifacts);
    }
    if !ignored_panel_events.is_empty() {
        append_ignored_panel_events(&artifacts, &ignored_panel_events, session_id.as_deref());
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
        &session_extra_apks,
        session_boot_image,
        &session_modules,
        session_id.clone(),
    );
    if device_panel_info.is_some() || !ignored_panel_events.is_empty() {
        record_verify_panel_artifacts(
            &mut envelope,
            &artifacts,
            device_panel_info.as_ref(),
            &ignored_panel_events,
        );
    }
    finish_run(&envelope, &args, &artifacts, Some(trust))
}

/// METRO3b: true when the scenario starts a host dev server before its first
/// `launch` step. Used to defer ART session boot until `launch` runs.
fn scenario_starts_dev_server_before_launch(scenario_path: &Path) -> bool {
    let Ok(parsed) = acos_protocol::scenario::Scenario::load(scenario_path) else {
        return false;
    };
    for step in &parsed.steps {
        if let Some(dev) = &step.dev_server {
            if dev.op == acos_protocol::scenario::DevServerOp::Start {
                return true;
            }
        }
        if step.launch.is_some() {
            return false;
        }
    }
    false
}

/// The verifier reads the guest's log **between steps**, so the entries the
/// guest wrote after its last flush (the lookup a tap started, and for a guest
/// that died the assertion text that says why) never reached `logs/logcat.txt`.
/// The launcher keeps the whole sink in `art-frames/logd-final.jsonl` at exit;
/// append what the artifact is missing (entries with a `seq` past its last one).
/// Guest-asserted, so the caller only runs this for a trusted run.
pub(crate) fn merge_final_logd(artifacts: &Path) {
    let dump = artifacts.join("art-frames").join("logd-final.jsonl");
    let Ok(text) = std::fs::read_to_string(&dump) else {
        return;
    };
    let logcat = artifacts.join(acos_protocol::artifacts::logcat_file_name());
    let Ok(mut current) = std::fs::read_to_string(&logcat) else {
        return;
    };
    let last_seq = current
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let stamp = std::fs::read_to_string(artifacts.join("art-frames").join("session-exit.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("utc_ms").and_then(|m| m.as_u64()))
        .unwrap_or(0);
    let mut added = 0usize;
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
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
        let _ = std::fs::write(&logcat, current);
    }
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
    session_extra_apks: &[PathBuf],
    session_boot_image: Option<serde_json::Value>,
    session_modules: &[serde_json::Value],
    session_id: Option<String>,
) {
    let engine = engine.unwrap_or(Engine::RustVm);
    // ARTGC: the engine writes `art-frames/live-session.json` and
    // `session-exit.json` at shutdown, after the verifier's retention pass. If
    // this run pruned captures, reconcile those late records so nothing in the
    // artifacts directory names a file that is not there.
    let pruned_captures = acos_verify::retention::finalize(artifacts);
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
    let retention_path = artifacts.join(acos_verify::retention::RETENTION_JSON);
    let mut evidence = serde_json::json!({
        "artifacts": artifacts.display().to_string(),
        "verdict": artifacts.join(acos_protocol::artifacts::VERDICT_JSON).display().to_string(),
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
        // NET4: the addressable id (`acos_net` resolves `acos-<id>`).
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
        "insets": session_insets
            .unwrap_or(acos_services::wms::DEFAULT_INSETS_MODE.as_str()),
        "extra_apks": session_extra_apks
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    });
    // FB4: a run owns its artifacts directory. When `--overwrite` replaced a
    // previous run's evidence, say so in the verdict itself (the marker records
    // the id too), so "what was here before" is never silent.
    if let Some(previous) = acos_protocol::artifacts::read_run_marker(artifacts)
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
    let module_notes: Vec<String> = session_modules
        .iter()
        .filter_map(|module| {
            let id = module.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let profile = module.get("profile").and_then(|v| v.as_str()).unwrap_or("off");
            let state = module.get("state").and_then(|v| v.as_str()).unwrap_or("off");
            if state == "attached" && matches!(profile, "stub" | "scripted") {
                Some(format!(
                    "fidelity: module `{id}` is attached at `{profile}` (not `real`); every result that depends on it is that fidelity, not a real implementation"
                ))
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
        .collect();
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
        object.insert("engine".to_string(), engine_block["engine"].clone());
        object.insert("mode".to_string(), engine_block["mode"].clone());
        object.insert(
            "unsupported_steps".to_string(),
            engine_block["unsupported_steps"].clone(),
        );
        object.insert("evidence".to_string(), engine_block["evidence"].clone());
        object.insert("animations".to_string(), engine_block["animations"].clone());
        object.insert("insets".to_string(), engine_block["insets"].clone());
        object.insert("extra_apks".to_string(), engine_block["extra_apks"].clone());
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
        let verdict_path = artifacts.join(acos_protocol::artifacts::VERDICT_JSON);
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
            acos_protocol::provenance::block(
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
                acos_protocol::provenance::summary_line(block)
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
pub fn resolve_extra_apks(scenario: &Path) -> Result<Vec<PathBuf>, ProtocolError> {
    let declared = acos_protocol::scenario::Scenario::load(scenario)
        .map_err(|validation| {
            let detail = validation
                .errors
                .first()
                .map(|error| format!("{}: {}", error.path, error.message))
                .unwrap_or_else(|| "invalid scenario".to_string());
            ProtocolError::new(
                ErrorCode::InvalidScenario,
                format!("cannot read scenario {}: {detail}", scenario.display()),
            )
        })?
        .extra_apks
        .unwrap_or_default();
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
) -> Result<acos_protocol::LaunchIntent, ProtocolError> {
    let parsed = acos_protocol::scenario::Scenario::load(scenario).map_err(|validation| {
        let detail = validation
            .errors
            .first()
            .map(|error| format!("{}: {}", error.path, error.message))
            .unwrap_or_else(|| "invalid scenario".to_string());
        ProtocolError::new(
            ErrorCode::InvalidScenario,
            format!("cannot read scenario {}: {detail}", scenario.display()),
        )
    })?;
    let mut value = acos_protocol::LaunchIntent::default();
    for step in &parsed.steps {
        let Some(launch) = &step.launch else { continue };
        let declared = acos_protocol::LaunchIntent {
            action: launch.intent_action.clone(),
            data: launch.data.clone(),
            extras: launch.extras.clone(),
        };
        if declared.is_empty() {
            continue;
        }
        if value.is_empty() {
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

pub fn resolve_idle_kill_seconds(scenario: &Path) -> Result<Option<u64>, ProtocolError> {
    let parsed = acos_protocol::scenario::Scenario::load(scenario).map_err(|validation| {
        let detail = validation
            .errors
            .first()
            .map(|error| format!("{}: {}", error.path, error.message))
            .unwrap_or_else(|| "invalid scenario".to_string());
        ProtocolError::new(
            ErrorCode::InvalidScenario,
            format!("cannot read scenario {}: {detail}", scenario.display()),
        )
    })?;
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

struct VerifyAdbState {
    snapshot: std::sync::RwLock<Option<crate::adb::AdbSessionSnapshot>>,
    stream_socket: std::sync::Mutex<Option<PathBuf>>,
    ignored_events: std::sync::Mutex<Vec<serde_json::Value>>,
    pending_live_ignored: std::sync::Mutex<Vec<(String, Option<i64>, Option<i64>, String)>>,
    closed: std::sync::atomic::AtomicBool,
}

impl VerifyAdbState {
    fn refresh_from(&self, session: &dyn crate::engine::SessionBackend) {
        if let Ok(snap) = session.adb_snapshot() {
            if let Ok(mut w) = self.snapshot.write() {
                *w = Some(snap);
            }
        }
        if let Some(sock) = session.adb_stream_socket() {
            if let Ok(mut w) = self.stream_socket.lock() {
                *w = Some(sock);
            }
        }
    }

    fn flush_live_ignored(&self, session: &mut dyn crate::engine::SessionBackend) {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let pending: Vec<(String, Option<i64>, Option<i64>, String)> = {
            let mut guard = self
                .pending_live_ignored
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for (action, x, y, message) in pending {
            session.adb_panel_ignored(&action, x, y, &message);
        }
    }
}

struct VerifyAdbContext {
    manager: crate::adb::AdbManager,
    state: Arc<VerifyAdbState>,
    device_panel_info: serde_json::Value,
}

impl VerifyAdbContext {
    fn finish(self) -> Vec<serde_json::Value> {
        self.state
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        self.manager.shutdown_all();
        self.state
            .ignored_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

struct VerifySessionHolder {
    inner: Arc<std::sync::Mutex<Box<dyn crate::engine::SessionBackend>>>,
    state: Arc<VerifyAdbState>,
    cached_launch_intent: Option<acos_protocol::LaunchIntent>,
    last_bound_settle: Option<serde_json::Value>,
}

impl VerifySessionHolder {
    fn with_session<T>(
        &mut self,
        f: impl FnOnce(&mut dyn crate::engine::SessionBackend) -> T,
    ) -> T {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.state.flush_live_ignored(&mut **guard);
        let out = f(&mut **guard);
        self.state.refresh_from(&**guard);
        self.state.flush_live_ignored(&mut **guard);
        self.last_bound_settle = guard.bound_settle().cloned();
        out
    }
}

impl crate::engine::SessionBackend for VerifySessionHolder {
    fn engine(&self) -> Engine {
        Engine::Art
    }

    fn mode(&self) -> Mode {
        Mode::Live
    }

    fn capabilities(&self) -> crate::engine::SessionCapabilities {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capabilities()
    }

    fn modules(&self) -> Vec<serde_json::Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .modules()
    }

    fn service_op(
        &mut self,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, acos_verify::BackendError> {
        self.with_session(|s| s.service_op(request))
    }

    fn module_rows_handle(
        &self,
    ) -> Option<Arc<std::sync::Mutex<Vec<serde_json::Value>>>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .module_rows_handle()
    }

    fn launch_intent(&self) -> Option<&acos_protocol::LaunchIntent> {
        self.cached_launch_intent.as_ref()
    }

    fn launch(
        &mut self,
        apk: &Path,
    ) -> Result<acos_verify::LaunchOutcome, acos_verify::BackendError> {
        self.with_session(|s| s.launch(apk))
    }

    fn tree(&mut self) -> Result<acos_protocol::ui::UiTree, acos_verify::BackendError> {
        self.with_session(|s| s.tree())
    }

    fn fresh_input_tree(&mut self) -> Result<acos_protocol::ui::UiTree, acos_verify::BackendError> {
        self.with_session(|s| s.fresh_input_tree())
    }

    fn screenshot(
        &mut self,
    ) -> Result<crate::engine::FrameEvidence, acos_verify::BackendError> {
        self.with_session(|s| s.screenshot())
    }

    fn frame(
        &mut self,
    ) -> Result<crate::engine::ObservedFrame, acos_verify::BackendError> {
        self.with_session(|s| s.frame())
    }

    fn last_frame(&self) -> Option<crate::engine::ObservedFrame> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_frame()
    }

    fn last_input_delivery(&self) -> Option<acos_verify::backend::InputDelivery> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_input_delivery()
    }

    fn bound_tree(&self) -> Option<acos_protocol::ui::UiTree> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bound_tree()
    }

    fn attach_input_target(&mut self, target: serde_json::Value) {
        self.with_session(|s| s.attach_input_target(target))
    }

    fn set_settle_timeout(&mut self, timeout_ms: Option<u64>) {
        self.with_session(|s| s.set_settle_timeout(timeout_ms))
    }

    fn set_input_settle_mode(&mut self, fast: bool) {
        self.with_session(|s| s.set_input_settle_mode(fast))
    }

    fn set_input_content_settle(&mut self, content: bool) {
        self.with_session(|s| s.set_input_content_settle(content))
    }

    fn set_observation_settle(&mut self, mode: acos_verify::settle::ObservationSettle) {
        self.with_session(|s| s.set_observation_settle(mode))
    }

    fn input_settle_mode(&self) -> &'static str {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .input_settle_mode()
    }

    fn set_launch_settle_mode(&mut self, mode: &'static str) {
        self.with_session(|s| s.set_launch_settle_mode(mode))
    }

    fn bound_settle(&self) -> Option<&serde_json::Value> {
        self.last_bound_settle.as_ref()
    }

    fn input_settle_timeout(&self) -> Option<serde_json::Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .input_settle_timeout()
    }

    fn tree_settle_timeout(&self) -> Option<serde_json::Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tree_settle_timeout()
    }

    fn tree_settle_record(&self) -> Option<serde_json::Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tree_settle_record()
    }

    fn last_frame_seq(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_frame_seq()
    }

    fn capture(
        &mut self,
    ) -> Result<crate::engine::ObservedFrame, acos_verify::BackendError> {
        self.with_session(|s| s.capture())
    }

    fn begin_input(&mut self) {
        self.with_session(|s| s.begin_input())
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.tap(x, y))
    }

    fn tap_in_window(
        &mut self,
        window: &str,
        x: i32,
        y: i32,
    ) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.tap_in_window(window, x, y))
    }

    fn tap_text(&mut self, text: &str) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.tap_text(text))
    }

    fn type_text(&mut self, text: &str) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.type_text(text))
    }

    fn display_size(&self) -> Option<(u32, u32)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display_size()
    }

    fn swipe(
        &mut self,
        from: (f32, f32),
        to: (f32, f32),
        duration_ms: u64,
        fling: bool,
    ) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.swipe(from, to, duration_ms, fling))
    }

    fn scroll_until(
        &mut self,
        selector: &acos_protocol::Selector,
        from: (f32, f32),
        to: (f32, f32),
        duration_ms: u64,
        attempts: usize,
    ) -> Result<crate::engine::ScrollUntilReport, acos_verify::BackendError> {
        self.with_session(|s| s.scroll_until(selector, from, to, duration_ms, attempts))
    }

    fn last_crash(&self) -> Option<acos_verify::backend::CrashRecord> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_crash()
    }

    fn logs_since(
        &mut self,
        since: u64,
    ) -> Result<Vec<acos_verify::LogRecord>, acos_verify::BackendError> {
        self.with_session(|s| s.logs_since(since))
    }

    fn key(&mut self, key: &str) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.key(key))
    }

    fn rotate(&mut self, rotation: u8) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.rotate(rotation))
    }

    fn reset(&mut self) -> Result<(), acos_verify::BackendError> {
        self.with_session(|s| s.reset())
    }

    fn close(&mut self) -> Result<(), acos_verify::BackendError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.state.flush_live_ignored(&mut **guard);
        self.state
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        guard.close()
    }

    fn teardown(&mut self) -> Result<crate::engine::TeardownReport, acos_verify::BackendError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.state.flush_live_ignored(&mut **guard);
        self.state
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        guard.teardown()
    }

    fn adb_snapshot(&self) -> Result<crate::adb::AdbSessionSnapshot, String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adb_snapshot()
    }

    fn adb_stream_socket(&self) -> Option<PathBuf> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adb_stream_socket()
    }

    fn adb_dump_tree(&mut self) -> Result<(acos_protocol::ui::UiTree, u8), String> {
        self.with_session(|s| s.adb_dump_tree())
    }

    fn adb_screenshot_png(&mut self) -> Result<Vec<u8>, String> {
        self.with_session(|s| s.adb_screenshot_png())
    }

    fn adb_raw_screenshot(&mut self, out_path: &Path, format: &str) -> Result<(u32, u32, u8), String> {
        self.with_session(|s| s.adb_raw_screenshot(out_path, format))
    }

    fn adb_panel_ignored(&mut self, action: &str, x: Option<i64>, y: Option<i64>, message: &str) {
        self.with_session(|s| s.adb_panel_ignored(action, x, y, message))
    }
}

struct VerifyAdbTarget {
    session: Arc<std::sync::Mutex<Box<dyn crate::engine::SessionBackend>>>,
    state: Arc<VerifyAdbState>,
}

impl crate::adb::AdbSessionOps for VerifyAdbTarget {
    fn snapshot(&self) -> Result<crate::adb::AdbSessionSnapshot, String> {
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("guest exited".to_string());
        }
        self.state
            .snapshot
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "session starting".to_string())
    }

    fn rotate(&self, _rotation: u8) -> Result<(), String> {
        self.on_panel_input_ignored("rotate", None, None, "panel input ignored: verify run");
        Err("panel input ignored: verify run".to_string())
    }

    fn dump_tree(&self) -> Result<(acos_protocol::ui::UiTree, u8), String> {
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("guest exited".to_string());
        }
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.adb_dump_tree()
    }

    fn screenshot_png(&self) -> Result<Vec<u8>, String> {
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("guest exited".to_string());
        }
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.adb_screenshot_png()
    }

    fn raw_screenshot(&self, out_path: &Path, format: &str) -> Result<(u32, u32, u8), String> {
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("guest exited".to_string());
        }
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.adb_raw_screenshot(out_path, format)
    }

    fn panel_touch(
        &self,
        _action: i32,
        _down_time: i64,
        _event_time: i64,
        _pointers: &[(i32, f32, f32)],
    ) -> Result<(), String> {
        Err("panel input ignored: verify run".to_string())
    }

    fn panel_key(
        &self,
        _code: i32,
        _event_type: &str,
        _meta_state: i32,
        _device_id: i32,
    ) -> Result<(), String> {
        Err("panel input ignored: verify run".to_string())
    }

    fn panel_text(&self, _text: &str) -> Result<(), String> {
        Err("panel input ignored: verify run".to_string())
    }

    fn stream_socket(&self) -> Option<PathBuf> {
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        self.state
            .stream_socket
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    fn is_verify_run(&self) -> bool {
        true
    }

    fn on_panel_input_ignored(&self, kind: &str, x: Option<i64>, y: Option<i64>, detail: &str) {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut ev = serde_json::json!({
            "ts_ms": ts_ms,
            "kind": "action",
            "cmd": kind,
            "source": "panel",
            "status": "VERIFY_WATCH_ONLY",
            "message": detail,
        });
        if let (Some(x), Some(y)) = (x, y) {
            ev["x"] = serde_json::json!(x);
            ev["y"] = serde_json::json!(y);
        }
        if let Ok(mut guard) = self.state.ignored_events.lock() {
            guard.push(ev);
        }
        if self.state.closed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        if let Ok(mut session) = self.session.try_lock() {
            self.state.flush_live_ignored(&mut **session);
            session.adb_panel_ignored(kind, x, y, detail);
        } else if let Ok(mut pending) = self.state.pending_live_ignored.lock() {
            pending.push((kind.to_string(), x, y, detail.to_string()));
        }
    }
}

fn wrap_verify_session_for_adb(
    session: Box<dyn crate::engine::SessionBackend>,
    intent: acos_protocol::LaunchIntent,
    session_id: &str,
) -> (Box<dyn crate::engine::SessionBackend>, VerifyAdbContext) {
    let state = Arc::new(VerifyAdbState {
        snapshot: std::sync::RwLock::new(None),
        stream_socket: std::sync::Mutex::new(None),
        ignored_events: std::sync::Mutex::new(Vec::new()),
        pending_live_ignored: std::sync::Mutex::new(Vec::new()),
        closed: std::sync::atomic::AtomicBool::new(false),
    });
    state.refresh_from(&*session);
    let inner = Arc::new(std::sync::Mutex::new(session));
    let target: Arc<dyn crate::adb::AdbSessionOps> = Arc::new(VerifyAdbTarget {
        session: Arc::clone(&inner),
        state: Arc::clone(&state),
    });
    let manager = crate::adb::AdbManager::from_env();
    let device_panel_info = manager.register(session_id, target);
    let holder = VerifySessionHolder {
        inner,
        state: Arc::clone(&state),
        cached_launch_intent: Some(intent),
        last_bound_settle: None,
    };
    let ctx = VerifyAdbContext {
        manager,
        state,
        device_panel_info,
    };
    (Box::new(holder), ctx)
}

fn append_ignored_panel_events(
    artifacts: &Path,
    ignored_events: &[serde_json::Value],
    session_id: Option<&str>,
) {
    use acos_protocol::events::{Event, EventBody, LogLevel};
    let events_path = artifacts.join(acos_protocol::artifacts::EVENTS_JSONL);
    let mut existing = std::fs::read_to_string(&events_path).unwrap_or_default();
    let mut next_seq = existing
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|v| v.get("seq").and_then(serde_json::Value::as_u64))
        .max()
        .unwrap_or(0)
        + 1;
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    for entry in ignored_events {
        let ts_ms = entry
            .get("ts_ms")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let cmd = entry
            .get("cmd")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("panel");
        let base_msg = entry
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("panel input ignored: verify run");
        let msg = if let (Some(x), Some(y)) = (
            entry.get("x").and_then(serde_json::Value::as_i64),
            entry.get("y").and_then(serde_json::Value::as_i64),
        ) {
            format!("{base_msg} ({cmd} at {x},{y})")
        } else {
            format!("{base_msg} ({cmd})")
        };
        let mut ev = Event::new(
            next_seq,
            ts_ms,
            EventBody::Log {
                tag: "acos.panel".to_string(),
                level: LogLevel::Warn,
                message: msg,
            },
        );
        if let Some(sid) = session_id {
            ev = ev.with_session_id(sid);
        }
        if let Ok(line) = serde_json::to_string(&ev) {
            existing.push_str(&line);
            existing.push('\n');
            next_seq += 1;
        }
    }
    let _ = crate::failure::write_artifact(&events_path, existing.as_bytes());
}

fn record_verify_panel_artifacts(
    envelope: &mut Envelope,
    artifacts: &Path,
    device_panel_info: Option<&serde_json::Value>,
    ignored_events: &[serde_json::Value],
) {
    let engine_path = artifacts.join("engine.json");
    if let Ok(text) = std::fs::read_to_string(&engine_path) {
        if let Ok(mut body) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(engine_obj) = body.get_mut("engine").and_then(|v| v.as_object_mut()) {
                engine_obj.insert(
                    "device_panel".to_string(),
                    serde_json::json!({
                        "watch_only": true,
                        "registration": device_panel_info,
                        "ignored_inputs": ignored_events,
                    }),
                );
            }
            if let Ok(updated) = serde_json::to_string_pretty(&body) {
                let _ = crate::failure::write_artifact(&engine_path, updated.as_bytes());
            }
        }
    }
    if ignored_events.is_empty() {
        return;
    }
    let Some(mut result) = envelope.result().cloned() else {
        return;
    };
    let Some(mut verdict) = result.get("verdict").cloned() else {
        return;
    };
    if let Some(obj) = verdict.as_object_mut() {
        obj.insert(
            "panel_events".to_string(),
            serde_json::json!(ignored_events),
        );
        let notes = obj
            .entry("notes".to_string())
            .or_insert_with(|| serde_json::json!([]));
        if let Some(list) = notes.as_array_mut() {
            list.push(serde_json::json!(format!(
                "device_panel: watch-only mode dropped {} panel input event(s) (panel input ignored: verify run)",
                ignored_events.len()
            )));
        }
    }
    let verdict_path = artifacts.join(acos_protocol::artifacts::VERDICT_JSON);
    if let Ok(text) = serde_json::to_string_pretty(&verdict) {
        let _ = crate::failure::write_artifact(&verdict_path, text.as_bytes());
    }
    result["verdict"] = verdict;
    *envelope = envelope.clone().with_value_result(result);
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
        merge_final_logd(&dir); // no dump: untouched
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
        merge_final_logd(&dir);
        merge_final_logd(&dir); // idempotent
        let text = std::fs::read_to_string(&logcat).unwrap();
        assert_eq!(text.matches("one").count(), 1);
        assert_eq!(text.matches("assertion failed: boom").count(), 1);
        assert!(text.contains("  1234      3  E x: assertion failed: boom"));
        assert!(text.contains("  9999      4  I x: unstamped tail"));
        let _ = std::fs::remove_dir_all(&dir);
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
        acos_protocol::scenario::Scenario::load(&before).expect("valid before scenario");
        assert!(super::scenario_starts_dev_server_before_launch(&before));

        let after = dir.join("after.yaml");
        std::fs::write(
            &after,
            format!(
                "{base}  - launch: {{activity: a/.Main}}\n  - dev_server: {{op: start, project: p, port: 8081}}\n"
            ),
        )
        .unwrap();
        acos_protocol::scenario::Scenario::load(&after).expect("valid after scenario");
        assert!(!super::scenario_starts_dev_server_before_launch(&after));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

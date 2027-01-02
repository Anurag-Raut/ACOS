//! `raydo launch <apk>` — boot an app and report the honest launch stage ladder.
//!
//! The command creates an in-process [`AgentSession`] (worker thread owns the
//! `Vm`), boots the real framework bytecode as far as it goes, and prints the
//! ladder: `apk_parsed → process_booted → bind_application →
//! application_on_create → client_transaction → activity_on_create → on_resume
//! → first_frame`. Every rung is `ok` only when the real framework completed it;
//! the first rung that did not completes with a structured blocker.
//!
//! There is no daemon: the session ends when the command exits. Use the MCP
//! server (`raydo-mcp`) when a session must persist across tool calls.

use std::path::PathBuf;
use std::process::ExitCode;

use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};
use raydo_runtime::session::{
    AgentSession, LaunchReport, SessionError, SessionOptions, StageStatus,
};
use serde_json::{json, Value};

use crate::engine::Engine;
use crate::new_request_id;

/// Arguments for `raydo launch`.
#[derive(Debug, clap::Args)]
pub struct LaunchArgs {
    /// APK(s) to launch: one `.apk`, `base.apk split1.apk ...`, a `.apks`/`.xapk`/`.apkm` archive, or an APK directory.
    #[arg(required = true, value_name = "APK")]
    pub apks: Vec<PathBuf>,

    /// Wall-clock ceiling for the VM watchdog, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,

    /// Enable native code from the APK's `lib/<abi>/` under confinement.
    ///
    /// Off by default until the ADR-0018 security review passes. Also enabled
    /// by `RAYDO_NATIVE=1`. Fails closed (`CONFINEMENT_UNAVAILABLE`) when the
    /// process cannot enter the sandbox, and `UNSUPPORTED_ABI` when the APK has
    /// native code only for a non-host ABI.
    #[arg(long)]
    pub native: bool,

    /// Force the Flutter product path. Auto-detected from the APK layout
    /// (`libflutter.so` / `flutter_assets`) when omitted.
    #[arg(long)]
    pub flutter: bool,

    /// Force the React Native product path. Auto-detected from the APK layout
    /// (`libreactnative*`/`libhermes.so` + `assets/index.android.bundle`) when
    /// omitted.
    #[arg(long)]
    pub rn: bool,

    /// Execution engine. `art` runs the APK's **own** launcher Activity on
    /// Google ART — the same path a plain Android app takes, including the
    /// APK's `lib/<abi>/` native libraries — so a React Native / Flutter APK
    /// boots its own `MainApplication`/`ReactHost`/Hermes instead of the frozen
    /// Rust VM's hand-written drivers. Omitted keeps today's routing: the
    /// daemon default, with RN/Flutter APKs on the native-child route.
    #[arg(long)]
    pub engine: Option<String>,

    /// Keep the session alive in the `raydo serve` daemon after launching, so
    /// separate `raydo observe/tap/logs` invocations see the same live session.
    #[arg(long)]
    pub keep: bool,

    /// Session id to launch into, so several apps stay live at the same time.
    /// Give the same id to `raydo observe`, `raydo tap` and the other session
    /// commands. Needs a daemon session (`--engine art` or `--keep`).
    #[arg(long, value_name = "ID", default_value = "s_cli")]
    pub session: String,

    #[arg(long, help = "Restart the task of a live session with this id and APK (app data preserved).")]
    pub replace: bool,

    /// Optional agent label for the session (the MCP `raydo_launch {label}`).
    /// `raydo session list` / `raydo_status` print it, so a parked session is
    /// recognisable without remembering its id.
    #[arg(long)]
    pub label: Option<String>,

    /// Optional display name for the session in `raydo view` (requires a
    /// daemon-backed ART session via `--engine art` or `--keep`). Defaults to
    /// `<app label or package> · <session_id>`. Control characters, newlines,
    /// and `=` are stripped and the name is capped at 64 characters.
    #[arg(long = "device-name", value_name = "NAME")]
    pub device_name: Option<String>,

    /// Override the display density (dpi) the client sees. `--density 400`
    /// lays Raydo out at 1080x2400 @ 400 dpi (the moto g35 under test) instead
    /// of the API-34 emulator's 420 dpi, so geometry can be compared on the
    /// same display configuration.
    #[arg(long)]
    pub density: Option<u32>,

    /// Override the logical display size, `WIDTHxHEIGHT` (e.g. `1080x2400`).
    #[arg(long)]
    pub display: Option<String>,

    /// Reference mode: run with the test phone's exact display parameters
    /// (`1080x2400 @ 400 dpi`, 108 px status bar, gesture navigation).
    #[arg(long)]
    pub reference: bool,

    /// W7: app-window inset model. `carve` (default) is the pre-W7 shim whose
    /// app frame is the display application area and whose reported insets are
    /// therefore zero. `report` gives the app the full-display window frame and
    /// reports status/navigation/system-gesture insets, which DecorView (non-
    /// edge-to-edge apps) or the app's own padding (edge-to-edge apps) then
    /// consumes. `--engine art` forwards it to the ART guest and its WMS peer.
    #[arg(long, value_name = "carve|report")]
    pub insets: Option<String>,

    /// MPROC1: install this APK into the session beside the launched one
    /// (repeatable). Each extra package gets its own uid and its own guest
    /// paths, and is reachable through `PackageManager` /
    /// `createPackageContext` — the way a second app exists on the device.
    ///
    /// ART only: the frozen Rust VM loads exactly one APK and refuses rather
    /// than pretending a second package is installed.
    #[arg(long = "extra-apk", value_name = "APK")]
    pub extra_apk: Vec<PathBuf>,
    /// ADR-0029 item 4: attach a service module for this session.
    ///
    /// Spelling `id[:profile][,config]` (`feedback.vibrator:stub`,
    /// `feedback.vibrator:scripted,{"x":1}`); repeatable, applied in order,
    /// `core` is always attached first. Requires a session host, so it needs
    /// `--keep` or `--engine art` (the in-process Rust VM has no service table
    /// to attach to and refuses instead of pretending).
    #[arg(long = "service", value_name = "id[:profile][,config]")]
    pub service: Vec<String>,

    /// P12: framework animation scales for an ART session (`on`/`off`).
    ///
    /// `off` sets Android's three animation scales to 0 for functional checks
    /// (standard CI practice); it is not for animation/transition testing.
    /// Launch-time only, and ART-only: the in-process Rust VM has no framework
    /// animators, so it refuses `off` rather than pretending.
    #[arg(long, value_name = "on|off")]
    pub animations: Option<String>,

    /// LAUNCHEXTRAS: the Intent action the launched Activity must receive
    /// (`Intent.setAction`). ART only: the real host-built `LaunchActivityItem`
    /// Intent carries it, so `getIntent().getAction()` is this value.
    #[arg(long = "intent-action", value_name = "ACTION")]
    pub intent_action: Option<String>,

    /// LAUNCHEXTRAS: the Intent data URI (`Intent.setData(Uri.parse(...))`).
    /// ART only, same host-built Intent.
    #[arg(long = "data", value_name = "URI")]
    pub data: Option<String>,

    /// LAUNCHEXTRAS: one typed extra, `KEY=VALUE` (repeatable). `VALUE` is a
    /// JSON scalar/array (`42`, `true`, `0.5`, `["a","b"]`) or the explicit
    /// `{"type":"long","value":7}` form; a bare word is a string. ART only.
    #[arg(long = "extra", value_name = "KEY=VALUE")]
    pub extra: Vec<String>,

    /// MPROC7: how long a lazily spawned secondary ART process may sit idle
    /// (no started activity, no started/bound service, no visible window)
    /// before the launcher kills it; the next intent respawns it. `0` disables
    /// the idle kill. Launch-time only, ART sessions only.
    #[arg(long, value_name = "SECS")]
    pub idle_kill_seconds: Option<u64>,

    #[arg(long, value_name = "light|dark")]
    pub theme: Option<String>,

    /// After the first frame, wait this many seconds, then answer with the
    /// screen as it is at the end. Fail with APP_CRASHED if the app process dies
    /// in the window. Off by default (no added time).
    #[arg(long, value_name = "SECONDS")]
    pub stable_for: Option<u64>,
}

/// Build the display override for `raydo launch` from its flags.
///
/// `--reference` selects the full phone configuration; `--density` /
/// `--display` change one axis while keeping the API-34 reference geometry.
struct DisplayArgError {
    message: String,
    field: &'static str,
    value: serde_json::Value,
}

fn display_override_from_args(
    args: &LaunchArgs,
) -> Result<Option<raydo_runtime::DisplayOverride>, DisplayArgError> {
    let display_error = |message: String| DisplayArgError {
        message,
        field: "display",
        value: json!(args.display),
    };
    let parsed_display = match args.display.as_deref() {
        Some(spec) => Some(
            raydo_runtime::DisplayOverride::parse_result(spec).map_err(display_error)?,
        ),
        None => None,
    };
    let validated_density = match args.density {
        Some(d) => {
            let density_error = |message: String| DisplayArgError {
                message,
                field: "density",
                value: json!(args.density),
            };
            let density = i32::try_from(d)
                .map_err(|_| density_error(format!("density {d} is out of range")))?;
            if !(72..=1000).contains(&density) {
                return Err(density_error(format!(
                    "density must be 72..=1000, got {density}"
                )));
            }
            Some(density)
        }
        None => None,
    };
    if args.reference {
        return Ok(Some(raydo_runtime::DisplayOverride::phone()));
    }
    if validated_density.is_none() && parsed_display.is_none() {
        return Ok(None);
    }
    let mut o = match parsed_display {
        Some(o) => o,
        None => raydo_runtime::DisplayOverride {
            width: 1080,
            height: 2400,
            density_dpi: 420,
            status_bar_top: 128,
            nav_bar_bottom: 63,
        },
    };
    if let Some(density) = validated_density {
        o.density_dpi = density;
    }
    if let Err(message) = o.validate() {
        if args.density.is_some() {
            return Err(DisplayArgError {
                message,
                field: "density",
                value: json!(args.density),
            });
        }
        return Err(display_error(message));
    }
    Ok(Some(o))
}

fn reject_display(request_id: &str, args: &LaunchArgs, error: DisplayArgError) -> ExitCode {
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        ProtocolError::new(ErrorCode::InvalidArgument, format!("display: {}", error.message))
            .with_hint(
                "Use `--display WIDTHxHEIGHT` or `--display WIDTHxHEIGHT@DPI[/STATUS[/NAV]]`, \
                 for example `--display 1125x2436@420`.",
            )
            .with_details(json!({"field": error.field, "value": error.value})),
        Metrics::wall_ms(0),
    );
    finish_daemon(&envelope, args.json)
}

/// Structurally detect a Flutter APK (engine `.so` and/or `flutter_assets`).
pub fn detect_flutter(apk: &std::path::Path) -> bool {
    matches!(raydo_jni::flutter::detect(apk), Ok(Some(_)))
}

/// Structurally detect a React Native APK (RN/Hermes `.so` + JS bundle).
pub fn detect_react_native(apk: &std::path::Path) -> bool {
    matches!(raydo_jni::react_native::detect(apk), Ok(Some(_)))
}

/// Run `raydo launch`.
pub fn run(args: LaunchArgs) -> ExitCode {
    let request_id = new_request_id();
    let display = match display_override_from_args(&args) {
        Ok(display) => display,
        Err(error) => return reject_display(&request_id, &args, error),
    };
    raydo_runtime::set_display_override(display);
    // W7: the inset selector is an environment contract for the WMS shim and
    // the ART guest; `--insets` is the CLI spelling. Validate here so a typo
    // never silently falls back to `carve`.
    if let Some(value) = args.insets.as_deref() {
        if raydo_services::wms::parse_insets_mode(value).is_none() {
            eprintln!("launch: --insets must be \"carve\" or \"report\" (got {value:?})");
            return ExitCode::FAILURE;
        }
        std::env::set_var("RAYDO_WM_INSETS", value);
    }
    // The engine is explicit and never inferred from the engine the last
    // command used. `art` means: run the APK's own launcher Activity on Google
    // ART, exactly like a plain Android app (the APK's `lib/<abi>/` native
    // closure included). That is a *different* launch from the frozen Rust VM's
    // RN/Flutter drivers, so the RN/Flutter product-path flags do not apply.
    let engine = match args.engine.as_deref() {
        None => None,
        Some(value) => match Engine::parse(value) {
            Some(engine) => Some(engine),
            None => return reject_engine(&request_id, &args, value),
        },
    };
    let primary_apk = &args.apks[0];
    let has_splits = args.apks.len() > 1
        || primary_apk.is_dir()
        || raydo_apk::is_archive_path(primary_apk);
    if has_splits && engine == Some(Engine::RustVm) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "split APKs and split archives require `--engine art`",
            )
            .with_hint("Use `--engine art` (or omit `--engine`) to launch split APKs on real ART."),
            Metrics::wall_ms(0),
        );
        return finish_daemon(&envelope, args.json);
    }
    let engine = if has_splits && engine.is_none() {
        Some(Engine::Art)
    } else {
        engine
    };
    let art = engine == Some(Engine::Art);
    if art && crate::native_launch::native_requested(args.native) {
        return reject_engine_conflict(&request_id, &args);
    }
    // MPROC1: `--extra-apk` installs packages into an ART session. The Rust VM
    // runs one APK and has no package manager, so it refuses instead of
    // accepting the flag and installing nothing.
    if !args.extra_apk.is_empty() && !art {
        eprintln!(
            "launch: --extra-apk installs packages into an ART session; add \n\
             `--engine art` (the Rust VM runs one APK and would silently install nothing)."
        );
        return ExitCode::FAILURE;
    }
    // LAUNCHEXTRAS: the Intent fields are a session-start property of the real
    // ART launch (the host builds the LaunchActivityItem Intent). The in-process
    // Rust VM has no such transaction, so it refuses instead of accepting the
    // flags and launching with its own captured Intent.
    if (!args.extra.is_empty() || args.intent_action.is_some() || args.data.is_some())
        && !(args.keep || art)
    {
        eprintln!(
            "launch: --intent-action/--data/--extra are carried by the ART session-start \
             Intent; add `--engine art` (the in-process Rust VM would launch with its own \
             Intent and silently drop them)."
        );
        return ExitCode::FAILURE;
    }
    if args.device_name.is_some() && !(args.keep || art) {
        eprintln!(
            "launch: --device-name labels a live ART session for `raydo view`; add \
             `--engine art` (or `--keep`) — the in-process Rust VM does not publish a live \
             view session."
        );
        return ExitCode::FAILURE;
    }
    // A Flutter APK can only be driven by the confined child, so it always
    // routes through the daemon even without `--keep`: the session must outlive
    // this process for `raydo observe`/`tap` to address it. `--engine art` also
    // needs the daemon: the ART guest is its own process, not this one.
    let flutter = !art && !has_splits && (args.flutter || detect_flutter(primary_apk));
    let rn = !art && !has_splits && (args.rn || detect_react_native(primary_apk));
    // ADR-0029 item 4: validate every `--service` spec before a session exists,
    // and refuse when this route has no service table to attach to.
    let mut services = Vec::new();
    for spec in &args.service {
        match raydo_services::module::ModuleSpec::parse(spec) {
            Ok(parsed) => services.push(parsed.to_json()),
            Err(error) => {
                let envelope = Envelope::failure(
                    request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::NativeRuntime,
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
                        .with_hint(
                            "Use `--service id[:profile][,config]`, e.g.                              `--service feedback.vibrator:stub`.",
                        )
                        .with_details(json!({"field": "service", "value": spec})),
                    Metrics::wall_ms(0),
                );
                return finish_daemon(&envelope, args.json);
            }
        }
    }
    if !services.is_empty() && !(args.keep || flutter || rn || art) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                "--service requires a session host",
            )
            .with_hint(
                "The bare `raydo launch` runs the in-process Rust VM, which has no service table.                  Add `--engine art` (or `--keep`) so the module is attached to a real session;                  the reply then reports the attached set and the verdict names its fidelity.",
            )
            .with_details(json!({
                "field": "service",
                "capability": "service.modules",
                "requested": services,
            })),
            Metrics::wall_ms(0),
        );
        return finish_daemon(&envelope, args.json);
    }
    if let Some(value) = args.animations.as_deref() {
        if !value.eq_ignore_ascii_case("on") && !value.eq_ignore_ascii_case("off") {
            eprintln!("launch: animations must be \"on\" or \"off\" (got {value:?})");
            return ExitCode::FAILURE;
        }
        if value.eq_ignore_ascii_case("off") && !(args.keep || flutter || rn || art) {
            eprintln!(
                "launch: animations:off is an ART-session setting; `raydo launch` without \
                 --keep/--engine art/--flutter/--rn runs the in-process Rust VM, which has \
                 no framework animators. Use `raydo launch --keep --animations off` or \
                 `raydo verify --engine art`."
            );
            return ExitCode::FAILURE;
        }
    }
    if args.session != "s_cli" && !(args.keep || flutter || rn || art) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--session names a live daemon session",
            )
            .with_hint("Add `--engine art` or `--keep` so the launch goes through the session daemon.")
            .with_details(json!({"field": "session", "value": args.session})),
            Metrics::wall_ms(0),
        );
        return finish_daemon(&envelope, args.json);
    }
    if args.replace && !(args.keep || flutter || rn || art) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--replace restarts a live daemon session",
            )
            .with_hint("Add `--engine art` or `--keep` so the launch goes through the session daemon.")
            .with_details(json!({"field": "replace", "value": true})),
            Metrics::wall_ms(0),
        );
        return finish_daemon(&envelope, args.json);
    }
    if let Some(value) = args.theme.as_deref() {
        if !value.eq_ignore_ascii_case("light") && !value.eq_ignore_ascii_case("dark") {
            eprintln!("launch: theme must be \"light\" or \"dark\" (got {value:?})");
            return ExitCode::FAILURE;
        }
        if !(args.keep || art) || engine == Some(Engine::RustVm) {
            eprintln!(
                "launch: theme is an ART-session setting; add --engine art (or --keep) so \
                 the session achieves a real Android UI mode."
            );
            return ExitCode::FAILURE;
        }
    }
    if args.stable_for.is_some() && !(args.keep || flutter || rn || art) {
        let envelope = Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "--stable-for needs the ART session host",
            )
            .with_hint("Add `--engine art` (or `--keep`) so the guest process can be watched.")
            .with_details(json!({"field": "stable_for", "value": args.stable_for})),
            Metrics::wall_ms(0),
        );
        return finish_daemon(&envelope, args.json);
    }
    if args.keep || flutter || rn || art {
        // The ABI gate (UNSUPPORTED_ABI, ADR-0018 W59-A) must run here too: the
        // daemon route's own backends report an ABI miss as WRONG_ABI. Only the
        // parse-and-check runs in this process; confinement is never entered
        // here, so the daemon spawn is still the first execution.
        if !art && crate::native_launch::native_requested(args.native) {
            if let Err(err) = crate::native_launch::check_apk(primary_apk) {
                return reject_native_gate(&request_id, &args, &err);
            }
        }
        return run_keep(&args, &request_id, flutter, rn, engine, &services);
    }
    if crate::native_launch::native_requested(args.native) {
        if let Err(err) = gate_native(primary_apk) {
            return reject_native_gate(&request_id, &args, &err);
        }
    }
    let native = crate::native_launch::native_requested(args.native);
    let session = AgentSession::start(SessionOptions {
        wall_secs: args.timeout,
        native,
        ..SessionOptions::default()
    });
    let session_id = session.id().to_string();
    let result = session.launch(primary_apk);
    session.close();

    match result {
        Ok(report) => {
            let envelope = launch_envelope(&request_id, &session_id, &report, primary_apk);
            finish(&envelope, &args, &report);
            if envelope.status().is_pass() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            let envelope = session_error_envelope(&request_id, &err);
            if args.json {
                crate::print_json(&envelope);
            } else {
                eprintln!("launch: {}: {}", err.code, err.message);
            }
            ExitCode::FAILURE
        }
    }
}

/// Launch through the `raydo serve` daemon and leave the session running.
fn run_keep(
    args: &LaunchArgs,
    request_id: &str,
    flutter: bool,
    rn: bool,
    engine: Option<Engine>,
    services: &[serde_json::Value],
) -> ExitCode {
    let display = match display_override_from_args(args) {
        Ok(display) => display,
        Err(error) => return reject_display(request_id, args, error),
    };
    let native = crate::native_launch::native_requested(args.native) || flutter || rn;
    let mut client = match crate::serve::ensure_daemon() {
        Ok(client) => client,
        Err(e) => {
            let envelope = daemon_failure(request_id, e);
            return finish_daemon(&envelope, args.json);
        }
    };
    let daemon_pid = client.daemon_identity().pid();
    let daemon_socket = client.socket_path().to_path_buf();
    // The daemon's path check rejects `..`, so send a canonical absolute path.
    let apk = std::fs::canonicalize(&args.apks[0]).unwrap_or_else(|_| args.apks[0].clone());
    let mut daemon_args = json!({
        "base": {"request_id": request_id, "session_id": args.session},
        "apk": apk.display().to_string(),
        "native": native,
        "flutter": flutter,
        "rn": rn,
        "display": display.map(|o| o.spec()),
        "insets": args.insets.clone(),
        "animations": args.animations.clone(),
        "extra_apks": args
            .extra_apk
            .iter()
            .map(|path| json!(path.display().to_string()))
            .collect::<Vec<_>>(),
        "timeout_ms": args.timeout.saturating_mul(1000),
        "services": services,
        "label": args.label.clone(),
    });
    // Optional wire fields are *omitted*, never sent as JSON null: the daemon's
    // argument validation treats a present-but-null `idle_kill_seconds` as an
    // invalid integer (`null` is not a JSON `None` on the wire), so sending the
    // key unconditionally made every `raydo launch --keep` fail with
    // INVALID_ARGUMENT (GL1 kept-session tests, 2026-11-17). One rule: a field
    // whose Rust value is `None` is absent from the request.
    if args.apks.len() > 1 {
        let splits: Vec<Value> = args.apks[1..]
            .iter()
            .map(|p| {
                let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
                json!(canon.display().to_string())
            })
            .collect();
        daemon_args["splits"] = json!(splits);
    }
    if let Some(seconds) = args.idle_kill_seconds {
        daemon_args["idle_kill_seconds"] = json!(seconds);
    }
    if let Some(theme) = args.theme.as_deref() {
        daemon_args["theme"] = json!(theme);
    }
    if let Some(device_name) = args.device_name.as_deref() {
        daemon_args["device_name"] = json!(device_name);
    }
    if args.replace {
        daemon_args["replace"] = json!(true);
    }
    if let Some(seconds) = args.stable_for {
        daemon_args["stable_for_ms"] = json!(seconds.saturating_mul(1000));
    }
    // LAUNCHEXTRAS: the same three fields the MCP tool takes, and only the ones
    // the caller set (like every other optional wire field above).
    if let Some(action) = args.intent_action.as_deref() {
        daemon_args["intent_action"] = json!(action);
    }
    if let Some(data) = args.data.as_deref() {
        daemon_args["data"] = json!(data);
    }
    if !args.extra.is_empty() {
        let mut extras = serde_json::Map::new();
        for raw in &args.extra {
            match crate::engine::serve::parse_extra_argument(raw) {
                Ok((key, value)) => match serde_json::to_value(value) {
                    Ok(value) => {
                        extras.insert(key, value);
                    }
                    Err(error) => {
                        eprintln!("launch: --extra {key}: {error}");
                        return ExitCode::FAILURE;
                    }
                },
                Err(error) => {
                    eprintln!("launch: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        daemon_args["extras"] = serde_json::Value::Object(extras);
    }
    // The engine is forwarded verbatim: the daemon must answer with the engine
    // that actually ran and must never fall back to another one.
    if let Some(engine) = engine {
        daemon_args["engine"] = json!(engine.as_str());
    }
    let mut envelope = match client.call("raydo_launch", &daemon_args) {
        Ok(envelope) => envelope,
        Err(e) => daemon_failure(request_id, format!("session daemon: {e}")),
    };
    if let Some(result) = envelope.result_mut() {
        if let Some(object) = result.as_object_mut() {
            object.insert("kept".into(), json!(true));
            object.insert("daemon_pid".into(), json!(daemon_pid));
            object.insert(
                "socket".into(),
                json!(daemon_socket.display().to_string()),
            );
        }
    }
    finish_daemon(&envelope, args.json)
}

/// Reject an `--engine` value this build does not have (no aliases, no guesses).
fn reject_engine(request_id: &str, args: &LaunchArgs, value: &str) -> ExitCode {
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("unknown --engine value {value:?}"),
        )
        .with_hint(
            "Use `--engine art` (the APK's own Activity on Google ART) or `--engine rust-vm` \
             (the frozen Rust VM). There is no silent fallback between engines.",
        )
        .with_details(json!({"field": "engine", "value": value})),
        Metrics::wall_ms(0),
    );
    finish_daemon(&envelope, args.json)
}

/// `--engine art` runs the APK's own process; it cannot be combined with the
/// Rust loader's `--native` selection.
fn reject_engine_conflict(request_id: &str, args: &LaunchArgs) -> ExitCode {
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            "--engine art cannot be combined with --native",
        )
        .with_hint(
            "`--native` selects the Rust loader inside the Raydo runtime; ART has its own process \
             and loads the APK's libraries itself. Run them separately.",
        )
        .with_details(json!({"field": "engine", "value": "art"})),
        Metrics::wall_ms(0),
    );
    finish_daemon(&envelope, args.json)
}

fn daemon_failure(request_id: &str, message: String) -> Envelope {
    Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        ProtocolError::new(ErrorCode::Internal, message).with_hint(
            "The session daemon could not be started or answered with a broken response. \
             Check RAYDO_NO_DAEMON / the daemon log; this is a harness failure, not app behaviour.",
        ),
        Metrics::wall_ms(0),
    )
}

fn finish_daemon(envelope: &Envelope, json: bool) -> ExitCode {
    if json {
        crate::print_json(envelope);
    } else if let Some(result) = envelope.result() {
        print_daemon_launch(result);
    } else if let Some(error) = envelope.error() {
        eprintln!("launch: {}: {}", error.code, error.message);
    }
    if envelope.status().is_pass() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_daemon_launch(result: &Value) {
    let reached = result
        .get("reached_stage")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let classes = result
        .get("classes_loaded")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let wall = result.get("wall_ms").and_then(Value::as_u64).unwrap_or(0);
    println!("launch: reached {reached} (classes={classes}, wall={wall}ms)");
    if let Some(block) = result.get("provenance") {
        println!(
            "  provenance: {}",
            raydo_protocol::provenance::summary_line(block)
        );
    } else if let Some(apk) = result.get("apk").and_then(Value::as_str) {
        // Older daemons do not report provenance; name the APK they do report
        // rather than printing nothing about the input.
        println!("  apk: {apk} (no digest reported by this daemon)");
    }
    if let Some(package) = result.get("package").and_then(Value::as_str) {
        println!("  package: {package}");
    }
    if let Some(stages) = result.get("stages").and_then(Value::as_array) {
        for stage in stages {
            let name = stage.get("stage").and_then(Value::as_str).unwrap_or("");
            let status = stage.get("status").and_then(Value::as_str).unwrap_or("");
            println!("  [{status:>11}] {name}");
            if let Some(blocker) = stage.get("blocker") {
                let code = blocker.get("code").and_then(Value::as_str).unwrap_or("");
                let message = blocker.get("message").and_then(Value::as_str).unwrap_or("");
                println!("      {code}: {}", first_line(message));
            }
        }
    }
}

/// Report a native-gate rejection (`UNSUPPORTED_ABI`, `CONFINEMENT_UNAVAILABLE`,
/// ...) as the launch envelope and fail.
fn reject_native_gate(request_id: &str, args: &LaunchArgs, err: &SessionError) -> ExitCode {
    let envelope = session_error_envelope(request_id, err);
    if args.json {
        crate::print_json(&envelope);
    } else {
        eprintln!("launch: {}: {}", err.code, err.message);
    }
    ExitCode::FAILURE
}

/// ABI-check the APK and, when it ships host-ABI native code, confine the
/// process before the session worker is spawned.
fn gate_native(apk: &std::path::Path) -> Result<(), SessionError> {
    let (_apk, has_native) = crate::native_launch::check_apk(apk)?;
    if has_native {
        crate::native_launch::confine_native_launch(apk)?;
    }
    Ok(())
}

fn finish(envelope: &Envelope, args: &LaunchArgs, report: &LaunchReport) {
    if args.json {
        crate::print_json(envelope);
    } else {
        print_text(envelope, report);
    }
}

fn print_text(envelope: &Envelope, report: &LaunchReport) {
    println!(
        "launch: reached {} (classes={}, wall={}ms)",
        report.reached_stage, report.classes_loaded, report.wall_ms
    );
    // PROVENANCE: a launch reply names the APK it booted and its digest. An
    // agent that sees only `reached first_frame` cannot tell a stale build from
    // the one it just made; the digest can.
    if let Some(block) = envelope
        .result()
        .and_then(|result| result.get("provenance"))
    {
        println!(
            "  provenance: {}",
            raydo_protocol::provenance::summary_line(block)
        );
    }
    if let Some(package) = &report.package {
        println!("  package: {package}");
    }
    for stage in &report.stages {
        let mark = match stage.status {
            StageStatus::Ok => "ok",
            StageStatus::Blocked => "blocked",
            StageStatus::NotReached => "not-reached",
        };
        println!("  [{mark:>11}] {}", stage.name);
        if let Some(blocker) = &stage.blocker {
            println!("      {}: {}", blocker.code, first_line(&blocker.message));
        }
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// Build the `launch` envelope from a completed ladder.
///
/// The reply carries a `provenance` block (absolute APK path + digest, engine,
/// fidelity) next to the ladder: which bytes booted is part of the evidence.
pub fn launch_envelope(
    request_id: &str,
    session_id: &str,
    report: &LaunchReport,
    apk: &std::path::Path,
) -> Envelope {
    let mut result = ladder_json(report);
    result["provenance"] = raydo_protocol::provenance::block(
        apk,
        None,
        Engine::RustVm.as_str(),
        Fidelity::NativeRuntime,
    );
    let mut metrics = Metrics::wall_ms(report.wall_ms);
    if report.peak_rss_bytes > 0 {
        metrics = metrics.with_peak_rss_bytes(report.peak_rss_bytes);
    }
    metrics.classes_loaded = Some(report.classes_loaded as u64);

    let envelope = match &report.root_blocker {
        None => Envelope::pass(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            metrics,
        ),
        Some(blocker) => {
            let code = error_code(&blocker.code);
            let mut error = ProtocolError::new(code, blocker.message.clone())
                .with_details(blocker_details(blocker, report));
            if code == ErrorCode::UnsupportedBackend {
                error = error.with_hint(
                    "The app process ran but no completed frame exists yet. Do not treat this as a pass; \
                     re-run `raydo observe` after the render/handoff path publishes a frame.",
                );
            }
            Envelope::failure(
                request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::NativeRuntime,
                error,
                metrics,
            )
        }
    };
    envelope
        .with_session_id(session_id)
        .with_value_result(result)
        .with_capabilities(["apk.inspect", "lifecycle"])
}

/// Map any [`SessionError`] onto a protocol envelope.
pub fn session_error_envelope(request_id: &str, err: &SessionError) -> Envelope {
    let code = error_code(err.code);
    let mut error = ProtocolError::new(code, err.message.clone());
    if let Some(hint) = raydo_runtime::session::session_error_hint(err.code, &err.details) {
        error = error.with_hint(hint);
    } else if ErrorCode::from_str_opt(&err.code).is_none() {
        error = error.with_hint(format!(
            "The runtime reported `{}`, which is not in the registered taxonomy. Register it \
             in raydo_protocol::ErrorCode; until then this is a named harness gap, not app behaviour.",
            err.code
        ));
    }
    if !err.details.is_empty() {
        error = error.with_details(details_json(&err.details));
    }
    Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        error,
        Metrics::wall_ms(0),
    )
}

/// Resolve a session error-code string to a protocol [`ErrorCode`].
///
/// Unknown strings become `INTERNAL` (a harness defect) rather than being
/// silently reinterpreted.
pub fn error_code(code: &str) -> ErrorCode {
    ErrorCode::from_str_opt(code).unwrap_or(ErrorCode::Internal)
}

/// Build the `result` ladder JSON shared by the CLI and the MCP session tools.
pub fn ladder_json(report: &LaunchReport) -> Value {
    let stages: Vec<Value> = report
        .stages
        .iter()
        .map(|stage| {
            let status = match stage.status {
                StageStatus::Ok => "ok",
                StageStatus::Blocked => "blocked",
                StageStatus::NotReached => "not_reached",
            };
            json!({
                "stage": stage.name,
                "ok": stage.status == StageStatus::Ok,
                "status": status,
                // FB5: `ms` is present on every rung. This ladder evaluates its
                // rungs from one lifecycle report at the end of the launch, so
                // `ok` rungs carry the launch wall time as their observation
                // time and unproven rungs carry `null` — `ms_basis` says so.
                "ms": if stage.status == StageStatus::Ok { Some(report.wall_ms) } else { None },
                "blocker": stage.blocker.as_ref().map(|b| json!({
                    "code": b.code,
                    "message": b.message,
                    "details": details_json(&b.details),
                })),
            })
        })
        .collect();
    json!({
        "stages": stages,
        "reached_stage": report.reached_stage,
        "package": report.package,
        "activity": report.activity,
        "classes_loaded": report.classes_loaded,
        "events": report.events,
        "wall_ms": report.wall_ms,
        "total_ms": report.wall_ms,
        "ms_basis": "observed_at_end",
        "peak_rss_bytes": report.peak_rss_bytes,
    })
}

fn blocker_details(blocker: &raydo_runtime::session::StageBlocker, report: &LaunchReport) -> Value {
    let mut map = details_json(&blocker.details);
    if let Value::Object(ref mut object) = map {
        object.insert("reached_stage".to_string(), json!(report.reached_stage));
        object.insert("classes_loaded".to_string(), json!(report.classes_loaded));
    }
    map
}

/// `Vec<(String, String)>` details to a JSON object.
pub fn details_json(details: &[(String, String)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in details {
        map.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

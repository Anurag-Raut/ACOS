//! `raydo test`: run a project's own instrumented tests.
//!
//! [`run_instrumentation`] is the seam for every caller that needs
//! `am instrument`: this command, the MCP tool `raydo_test` (through the CLI)
//! and an adb endpoint. It installs both APKs in a new Session, runs the test
//! APK's runner through the stock framework and returns the [`Report`].

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_art::instrument::{RAW_LOG, REPORT_FILE};
use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};
use raydo_services::instrumentation::{Report, RunOutcome, TestStatus};
use raydo_services::shell::{ShellRunner, ShellRunnerHandle, ShellSession};
use raydo_verify::BackendError;
use serde_json::json;

use crate::adb::{AdbBackend, Device};
use crate::engine::serve::{GuestView, LogBatch};
use crate::new_request_id;

static RUN_LOCK: Mutex<()> = Mutex::new(());

struct LiveState {
    session: Arc<dyn ShellSession>,
    device: Option<Arc<Device>>,
}

/// Serves shell commands of an instrumented run in this process.
struct LiveRunner {
    session_id: String,
    out: PathBuf,
    shell_dir: PathBuf,
    state: Mutex<Option<LiveState>>,
}

impl LiveRunner {
    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = state.take() {
            if let Some(device) = state.device {
                device.close();
            }
        }
    }
}

impl std::fmt::Debug for LiveRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveRunner")
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl ShellRunner for LiveRunner {
    fn attach(&self, session: Arc<dyn ShellSession>) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(LiveState { session, device: None });
    }

    fn run_shell(&self, command: &str, io: &mut dyn raydo_services::shell::ShellIo) -> io::Result<u8> {
        let string_error = |error: String| io::Error::new(io::ErrorKind::Other, error);
        let device = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(state) = state.as_mut() else {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "the test has no live session",
                ));
            };
            if state.device.is_none() {
                let guest = state.session.guest().map_err(string_error)?;
                let backend = Arc::new(LiveBackend {
                    session: Arc::clone(&state.session),
                    token: guest.token,
                });
                let device = Device::standalone(
                    backend,
                    self.shell_dir.clone(),
                    self.session_id.clone(),
                )
                .map_err(string_error)?;
                state.device = Some(device);
            }
            Arc::clone(state.device.as_ref().expect("device is created above"))
        };
        let result = crate::adb::run_shell_command(&device, command, io);
        for line in device.take_unknown_shell_commands() {
            let record = json!({
                "kind": "UNSUPPORTED_SHELL_COMMAND",
                "descriptor": "shell",
                "code": 127,
                "method": line.split_whitespace().next().unwrap_or(""),
                "command": line,
                "error": "NOT_FOUND",
                "message": format!("raydo: `{line}` is not supported by an Raydo session"),
            });
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.out.join("unsupported.jsonl"))
            {
                use std::io::Write as _;
                let _ = writeln!(file, "{record}");
            }
            eprintln!("raydo: UNSUPPORTED_SHELL_COMMAND {record}");
        }
        result
    }
}

struct LiveBackend {
    session: Arc<dyn ShellSession>,
    token: String,
}

impl AdbBackend for LiveBackend {
    fn guest_view(&self, _id: &str) -> Option<GuestView> {
        let guest = self.session.guest().ok()?;
        Some(GuestView {
            package: guest.package,
            apks: guest.apks,
            splits: guest.splits,
            natural: guest.natural,
            display: guest.display,
            rotation: guest.rotation,
            density: guest.density,
            animations: guest.animations,
            token: guest.token,
        })
    }

    fn app_pid(&self, _id: &str, package: &str) -> Option<u32> {
        self.session.app_pid(package)
    }

    fn service_op(&self, _id: &str, request: serde_json::Value) -> Result<serde_json::Value, String> {
        self.session.service_op(request)
    }

    fn ctl(
        &self,
        _id: &str,
        module: &str,
        op: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.session.ctl(module, op, args)
    }

    fn data_dir(&self, _id: &str) -> Result<PathBuf, String> {
        self.session.data_dir()
    }

    fn has_data(&self, _id: &str) -> bool {
        true
    }

    fn park_guest(&self, _id: &str) -> Result<Option<(String, LogBatch)>, String> {
        Err("the instrumented test process cannot be restarted from a shell".into())
    }

    fn failed_launch_log(&self, _id: &str) -> Option<(String, LogBatch)> {
        None
    }

    fn parked_args(&self, _id: &str) -> serde_json::Value {
        json!({})
    }

    fn adb_launch(
        &self,
        _id: &str,
        _apk: &Path,
        _splits: &[PathBuf],
        _others: &[PathBuf],
        _other_splits: &std::collections::BTreeMap<String, Vec<PathBuf>>,
        _intent: &raydo_protocol::LaunchIntent,
        _options: serde_json::Value,
    ) -> Result<(), String> {
        Err("an instrumented test process cannot start another app from a shell".into())
    }

    fn adb_logs(
        &self,
        _id: &str,
        token: &str,
        since: u64,
    ) -> Option<(String, Result<LogBatch, String>)> {
        let current = self.token.clone();
        let since = if token == current { since } else { 0 };
        let batch = self.session.logs(since).map(|batch| {
            let entries = batch
                .entries
                .into_iter()
                .map(|entry| raydo_art::LogEntry {
                    prio: entry.prio,
                    tag: entry.tag,
                    message: entry.message,
                    ts_ms: entry.ts_ms,
                    pid: entry.pid,
                })
                .collect();
            (entries, batch.total)
        });
        Some((current, batch))
    }

    fn panel_touch(
        &self,
        _id: &str,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        target: Option<(f32, f32)>,
        gesture: Option<&str>,
    ) -> Result<(), String> {
        self.session
            .panel_touch(action, down_time, event_time, pointers, target, gesture)
    }

    fn panel_key(
        &self,
        _id: &str,
        code: i32,
        event_type: &str,
        meta_state: i32,
        device_id: i32,
        event_time: Option<i64>,
    ) -> Result<(), String> {
        self.session
            .panel_key(code, event_type, meta_state, device_id, event_time)
    }

    fn panel_text(&self, _id: &str, text: &str) -> Result<(), String> {
        self.session.panel_text(text)
    }

    fn set_density(&self, _id: &str, density_dpi: u32) -> Result<(), String> {
        self.session.set_density(density_dpi)
    }

    fn screenshot_png(&self, _id: &str) -> Result<Vec<u8>, String> {
        self.session.screenshot_png()
    }

    fn tree(
        &self,
        _id: &str,
        settle: &str,
        pixels: bool,
    ) -> Result<(raydo_protocol::ui::UiTree, u8, String), String> {
        let tree = self.session.tree(settle, pixels)?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let frame = raydo_protocol::FrameMeta::new(
            tree.frame_seq,
            raydo_verify::clock::rfc3339_from_unix_ms(now_ms),
            "art",
            tree.width,
            tree.height,
            tree.density,
            tree.md5,
            true,
        );
        let ui = crate::engine::ui_tree_from_json(&tree.package, frame, &tree.tree)
            .map_err(|error| error.to_protocol_error().message)?;
        Ok((ui, tree.rotation, tree.package))
    }

    fn instrument(
        &self,
        _request: &InstrumentationRequest,
    ) -> Result<Report, BackendError> {
        Err(BackendError::Unsupported {
            capability: "engine.instrument".into(),
            detail: "nested instrumentation runs are not supported".into(),
        })
    }
}

/// Arguments for `raydo test`.
#[derive(Debug, clap::Args)]
pub struct TestArgs {
    /// The app under test. Omit it for a test APK that instruments itself (a
    /// library module).
    #[arg(long, value_name = "APK")]
    pub app: Option<PathBuf>,

    /// The test APK (`app-debug-androidTest.apk`).
    #[arg(long, value_name = "APK")]
    pub test: PathBuf,

    /// The runner: `package/class` or a class. Default: the only
    /// `<instrumentation>` of the test APK.
    #[arg(long, value_name = "COMPONENT")]
    pub runner: Option<String>,

    /// A runner argument, as `am instrument -e KEY VALUE` (repeatable), for
    /// example `-e class com.example.FooTest#bar`.
    #[arg(short = 'e', value_names = ["KEY", "VALUE"], num_args = 2, action = clap::ArgAction::Append)]
    pub extra: Vec<String>,

    /// Time limit for the run, in seconds. A run that reaches it is a failure.
    #[arg(long, default_value_t = 600)]
    pub timeout: u64,

    /// Artifacts output directory (default: `out/test-<test APK name>`).
    #[arg(long, value_name = "DIR")]
    pub artifacts: Option<PathBuf>,

    /// Android's three animation scales. `off` is
    /// `am instrument --no-window-animation` (Gradle `animationsDisabled`).
    #[arg(long, value_name = "on|off", default_value = "on")]
    pub animations: String,

    /// Install this APK in the same Session (repeatable).
    #[arg(long = "extra-apk", value_name = "APK")]
    pub extra_apk: Vec<PathBuf>,

    /// Attach a service module, `id[:profile][,config]` (repeatable).
    #[arg(long = "service", value_name = "id[:profile][,config]")]
    pub service: Vec<String>,

    /// Print only the text of `am instrument -w -r`.
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,

    /// Print the standard Raydo JSON envelope.
    #[arg(long)]
    pub json: bool,
}

/// One `am instrument` request.
#[derive(Debug, Clone)]
pub struct InstrumentationRequest {
    /// `None` runs a test APK that instruments itself.
    pub app: Option<PathBuf>,
    pub test: PathBuf,
    /// `package/class`, a package, a runner class, or `None` for the only one.
    pub runner: Option<String>,
    pub args: Vec<(String, String)>,
    pub timeout_secs: u64,
    pub artifacts: PathBuf,
    pub animations: String,
    pub extra_apks: Vec<PathBuf>,
    pub services: Vec<String>,
}

/// Run `am instrument -w` in a new Session and return its report.
///
/// The report also carries a refused request, a crash and a time limit. The
/// raw text grows in `<artifacts>/am-instrument.txt` while the run lasts, so a
/// caller can stream it.
pub fn run_instrumentation(request: &InstrumentationRequest) -> Result<Report, BackendError> {
    let harness = |detail: String| BackendError::Error {
        code: ErrorCode::Internal,
        detail,
    };
    for apk in request.app.iter().chain([&request.test]).chain(&request.extra_apks) {
        if !apk.is_file() {
            return Err(BackendError::Failed {
                code: ErrorCode::ApkIo,
                detail: format!("APK not found: {}", apk.display()),
            });
        }
    }
    if let Err(denied) = crate::engine::host_mem::check_host() {
        return Err(BackendError::Protocol {
            code: ErrorCode::HostMemoryLow,
            detail: denied.describe(),
            hint: Some(ErrorCode::HostMemoryLow.hint().to_string()),
            details: Some(denied.details()),
        });
    }
    let animations = raydo_art::launch::Animations::parse(&request.animations).map_err(
        |detail| BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail,
        },
    )?;
    let services = request
        .services
        .iter()
        .map(|spec| {
            raydo_services::module::ModuleSpec::parse(spec)
                .map(|spec| spec.to_json())
                .map_err(|error| BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail: error.to_string(),
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root = raydo_art::ArtRoot::resolve(None, None).map_err(art_error)?;
    root.validate_framework_overlay().map_err(art_error)?;
    let out = &request.artifacts;
    std::fs::create_dir_all(out)
        .map_err(|error| harness(format!("cannot create {}: {error}", out.display())))?;
    let report_path = out.join(REPORT_FILE);
    match std::fs::remove_file(&report_path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(harness(format!(
                "cannot remove the old {}: {error}",
                report_path.display()
            )))
        }
        _ => {}
    }

    let _run = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let session_id = format!("test-{}", std::process::id());
    let data = raydo_art::session_data::SessionData::create(&session_id)
        .map_err(|error| harness(format!("cannot create the app data: {error}")))?;
    let runner = Arc::new(LiveRunner {
        session_id: session_id.clone(),
        out: out.clone(),
        shell_dir: data.path().join(".shell"),
        state: Mutex::new(None),
    });
    let runner_handle: ShellRunnerHandle = Arc::clone(&runner) as Arc<dyn ShellRunner>;

    let env_keys = [
        raydo_art::launch::ENV_APP_DATA_DIR,
        "RAYDOLAUNCH_THEME",
        "RAYDO_WM_INSETS",
        "RAYDOLAUNCH_IDLE_KILL_SECS",
        raydo_art::spike_net::SESSION_ID_ENV,
        "RAYDOLAUNCH_INTERACTIVE",
    ];
    let saved: Vec<(String, Option<std::ffi::OsString>)> = env_keys
        .iter()
        .map(|key| ((*key).to_string(), std::env::var_os(key)))
        .collect();
    std::env::set_var(raydo_art::launch::ENV_APP_DATA_DIR, data.path());
    if std::env::var_os("RAYDOLAUNCH_THEME").is_none() {
        std::env::set_var("RAYDOLAUNCH_THEME", "light");
    }
    if std::env::var_os("RAYDO_WM_INSETS").is_none() {
        std::env::set_var(
            "RAYDO_WM_INSETS",
            raydo_services::wms::DEFAULT_INSETS_MODE.as_str(),
        );
    }
    if std::env::var_os("RAYDOLAUNCH_IDLE_KILL_SECS").is_none() {
        std::env::set_var("RAYDOLAUNCH_IDLE_KILL_SECS", "30");
    }
    std::env::set_var(raydo_art::spike_net::SESSION_ID_ENV, &session_id);
    std::env::remove_var("RAYDOLAUNCH_INTERACTIVE");

    let launch = raydo_art::launch::LaunchOpts {
        timeout: Duration::from_secs(request.timeout_secs),
        animations,
        theme: "light".to_string(),
        services,
        extra_apks: request.extra_apks.clone(),
        shell_runner: Some(runner_handle),
        ..Default::default()
    };
    let opts = raydo_art::instrument::InstrumentOpts {
        app: request.app.clone(),
        test: request.test.clone(),
        runner: request.runner.clone(),
        args: request.args.clone(),
        out: out.clone(),
        launch,
    };
    let result = raydo_art::instrument::instrument(&root, &opts);
    runner.finish();
    for (key, old) in saved {
        match old {
            Some(value) => std::env::set_var(&key, value),
            None => std::env::remove_var(&key),
        }
    }
    result.map_err(art_error)
}

fn art_error(error: raydo_art::Error) -> BackendError {
    match error {
        raydo_art::Error::Io(error) => BackendError::Error {
            code: ErrorCode::Internal,
            detail: format!("art launcher: {error}"),
        },
        other => BackendError::Unsupported {
            capability: "engine.art.launch".into(),
            detail: other.to_string(),
        },
    }
}

/// The error code of a run that did not pass.
fn failure_code(report: &Report) -> ErrorCode {
    match report.outcome {
        RunOutcome::Finished => ErrorCode::AssertionFailed,
        RunOutcome::Crashed => ErrorCode::AppCrashed,
        RunOutcome::TimedOut => ErrorCode::Timeout,
        RunOutcome::NotStarted => report
            .reason
            .as_deref()
            .and_then(|reason| reason.split_once(": "))
            .and_then(|(code, _)| ErrorCode::from_str_opt(code))
            .unwrap_or(ErrorCode::InvalidArgument),
    }
}

/// The envelope of one report. Only `report.passed` gives `ok: true`.
fn envelope(request_id: &str, report: &Report, artifacts: &Path, wall_ms: u64) -> Envelope {
    let metrics = Metrics::wall_ms(wall_ms);
    let (backend, fidelity) = (ProtocolBackend::RaydoNative, Fidelity::NativeRuntime);
    let counts = json!({
        "total": report.tests.len(),
        "passed": report.count(TestStatus::Passed),
        "failed": report.count(TestStatus::Failed),
        "error": report.count(TestStatus::Error),
        "ignored": report.count(TestStatus::Ignored),
        "assumption_failed": report.count(TestStatus::AssumptionFailed),
        "listed": report.count(TestStatus::Listed),
        "no_result": report.count(TestStatus::NoResult),
    });
    let result = json!({
        "component": report.component,
        "target_package": report.target_package,
        "outcome": report.outcome,
        "code": report.code,
        "expected": report.expected,
        "counts": counts,
        "tests": report.tests,
        "raw": report.raw,
        "raw_path": artifacts.join(RAW_LOG).display().to_string(),
        "report_path": artifacts.join(REPORT_FILE).display().to_string(),
    });
    let envelope = if report.passed {
        Envelope::pass(request_id, backend, fidelity, metrics)
    } else {
        let message = report.reason.clone().unwrap_or_else(|| "not a pass".into());
        let error = ProtocolError::new(failure_code(report), message)
            .with_hint(
                "Read `result.tests` for the stack of each failing test. A crash, a time limit, \
                 zero tests or a missing result is never a pass.",
            )
            .with_details(json!({ "outcome": report.outcome, "counts": counts }));
        Envelope::failure(request_id, backend, fidelity, error, metrics)
    };
    envelope.with_value_result(result)
}

/// Run `raydo test`.
pub fn run(args: TestArgs) -> ExitCode {
    let request_id = new_request_id();
    let started = Instant::now();
    let stem = args.test.file_stem().unwrap_or_default().to_string_lossy();
    let artifacts = args
        .artifacts
        .clone()
        .unwrap_or_else(|| PathBuf::from("out").join(format!("test-{stem}")));
    let request = InstrumentationRequest {
        app: args.app,
        test: args.test,
        runner: args.runner,
        args: args
            .extra
            .chunks_exact(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect(),
        timeout_secs: args.timeout.max(1),
        artifacts,
        animations: args.animations,
        extra_apks: args.extra_apk,
        services: args.service,
    };
    let outcome = run_instrumentation(&request);
    let wall_ms = started.elapsed().as_millis() as u64;
    let envelope = match &outcome {
        Ok(report) => envelope(&request_id, report, &request.artifacts, wall_ms),
        Err(error) => Envelope::failure(
            &request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            backend_error(error),
            Metrics::wall_ms(wall_ms),
        ),
    };
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&envelope).unwrap_or_default()
        );
    } else if let Ok(report) = &outcome {
        if args.raw {
            print!("{}", report.raw);
        } else {
            print_summary(report, &request.artifacts);
        }
    }
    if let Some(error) = envelope.error() {
        eprintln!("test: {}: {}", error.code, error.message);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn backend_error(error: &BackendError) -> ProtocolError {
    match error {
        BackendError::Protocol {
            code,
            detail,
            hint,
            details,
        } => {
            let mut out = ProtocolError::new(*code, detail.clone());
            if let Some(hint) = hint {
                out = out.with_hint(hint.clone());
            }
            if let Some(details) = details {
                out = out.with_details(details.clone());
            }
            out
        }
        BackendError::Failed { code, detail } | BackendError::Error { code, detail } => {
            ProtocolError::new(*code, detail.clone())
        }
        other => ProtocolError::new(ErrorCode::UnsupportedBackend, other.to_string()),
    }
}

fn print_summary(report: &Report, artifacts: &Path) {
    for test in &report.tests {
        let status = match test.status {
            TestStatus::Passed => "PASS",
            TestStatus::Failed => "FAIL",
            TestStatus::Error => "ERROR",
            TestStatus::Ignored => "IGNORED",
            TestStatus::AssumptionFailed => "ASSUMPTION",
            TestStatus::Listed => "LISTED",
            TestStatus::NoResult => "NO RESULT",
        };
        println!("{status:<10} {}#{}", test.class, test.method);
        if let Some(stack) = &test.stack {
            for line in stack.trim_end().lines() {
                println!("    {line}");
            }
        }
    }
    println!(
        "{}: {} of {} tests passed ({}), raw text: {}",
        if report.passed { "PASS" } else { "NOT A PASS" },
        report.count(TestStatus::Passed),
        report.expected.unwrap_or(report.tests.len()),
        report.component,
        artifacts.join(RAW_LOG).display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_services::instrumentation::{Plan, TextBundle, WatcherEvent};

    fn report(outcome: RunOutcome, code: i32) -> Report {
        report_with(outcome, code, &[])
    }

    fn report_with(outcome: RunOutcome, code: i32, args: &[(String, String)]) -> Report {
        let status = |code| WatcherEvent::Status {
            code,
            results: TextBundle::from([
                ("class".into(), "A".into()),
                ("test".into(), "a".into()),
                ("numtests".into(), "1".into()),
            ]),
        };
        let plan = Plan {
            package: "p.test".into(),
            class: "R".into(),
            target_package: "p".into(),
        };
        let finished = WatcherEvent::Finished {
            code: -1,
            results: TextBundle::new(),
        };
        Report::new(&plan, outcome, &[status(1), status(code), finished], args)
    }

    #[test]
    fn a_listed_test_is_not_ok() {
        let args = [("log".to_string(), "true".to_string())];
        let report = report_with(RunOutcome::Finished, 0, &args);
        let envelope = envelope("r", &report, Path::new("out"), 1);
        envelope.validate().expect("a valid envelope");
        let error = envelope.error().expect("not a pass");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        assert!(error.message.starts_with("listed, not run"), "{}", error.message);
    }

    #[test]
    fn only_a_complete_green_run_is_ok() {
        let out = Path::new("out");
        let code = |outcome, test| {
            let envelope = envelope("r", &report(outcome, test), out, 1);
            envelope.validate().expect("a valid envelope");
            envelope.error().map(|error| error.code)
        };
        assert_eq!(code(RunOutcome::Finished, 0), None);
        assert_eq!(
            code(RunOutcome::Finished, -2),
            Some(ErrorCode::AssertionFailed)
        );
        assert_eq!(code(RunOutcome::Crashed, 0), Some(ErrorCode::AppCrashed));
        assert_eq!(code(RunOutcome::TimedOut, 0), Some(ErrorCode::Timeout));
    }
}

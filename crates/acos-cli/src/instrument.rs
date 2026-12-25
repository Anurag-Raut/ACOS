//! `acos test`: run a project's own instrumented tests.
//!
//! [`run_instrumentation`] is the seam for every caller that needs
//! `am instrument`: this command, the MCP tool `acos_test` (through the CLI)
//! and an adb endpoint. It installs both APKs in a new Session, runs the test
//! APK's runner through the stock framework and returns the [`Report`].

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use acos_art::instrument::{RAW_LOG, REPORT_FILE};
use acos_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};
use acos_services::instrumentation::{Report, RunOutcome, TestStatus};
use acos_verify::BackendError;
use serde_json::json;

use crate::new_request_id;

/// Arguments for `acos test`.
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

    /// Print the standard ACOS JSON envelope.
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
    let binary = crate::engine::art::resolve_binary()?;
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
    let log_path = out.join("acos-art.log");
    let log = std::fs::File::create(&log_path)
        .map_err(|error| harness(format!("cannot create {}: {error}", log_path.display())))?;

    let mut command = Command::new(&binary);
    command
        .arg("instrument")
        .arg("--test")
        .arg(&request.test)
        .arg("--out")
        .arg(out)
        .arg("--timeout")
        .arg(request.timeout_secs.to_string())
        .arg("--animations")
        .arg(&request.animations)
        .arg("--json")
        .env(
            acos_art::spike_net::SESSION_ID_ENV,
            format!("test-{}", std::process::id()),
        )
        .env_remove("ACOSLAUNCH_INTERACTIVE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .process_group(0);
    if let Some(app) = &request.app {
        command.arg("--app").arg(app);
    }
    if let Some(runner) = &request.runner {
        command.arg("--runner").arg(runner);
    }
    for (key, value) in &request.args {
        command.arg("--instrument-arg").arg(format!("{key}={value}"));
    }
    for apk in &request.extra_apks {
        command.arg("--extra-apk").arg(apk);
    }
    for service in &request.services {
        command.arg("--service").arg(service);
    }
    unsafe {
        command.pre_exec(|| {
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0,
                0,
                0,
            );
            Ok(())
        });
    }
    let status = command.status().map_err(|error| BackendError::Unsupported {
        capability: "engine.art.binary".into(),
        detail: format!("cannot start {}: {error}", binary.display()),
    })?;
    let report = std::fs::read(&report_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Report>(&bytes).ok());
    report.ok_or_else(|| {
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let last = log.lines().rev().find(|line| !line.trim().is_empty());
        harness(format!(
            "the launcher ended ({status}) without a report: {} (log: {})",
            last.unwrap_or("no output"),
            log_path.display()
        ))
    })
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
    let (backend, fidelity) = (ProtocolBackend::AcosNative, Fidelity::NativeRuntime);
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

/// Run `acos test`.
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
            ProtocolBackend::AcosNative,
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
    use acos_services::instrumentation::{Plan, TextBundle, WatcherEvent};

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

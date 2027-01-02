//! `am instrument` for Raydo: install an app and its test APK in one Session and
//! run the test APK's own runner through the stock framework.
//!
//! [`instrument`] is the one entry point. The CLI (`raydo test`), MCP
//! (`raydo_test`) and an adb endpoint (`am instrument`) all need only its
//! [`Report`]: `raw` is the text of `am instrument -w -r`, `pretty` the text
//! without `-r`, `tests` the parsed records. While the run lasts, the raw text
//! also grows in [`RAW_LOG`].

use std::path::PathBuf;

use raydo_services::instrumentation::{Instrumentation, Plan, Report, RunOutcome, StartError};
use raydo_services::pms::{compare_signatures, SIGNATURE_FIRST_NOT_SIGNED};

use crate::launch::{InstrumentationLaunch, LaunchOpts};
use crate::{ArtRoot, Error, Outcome, Result};

/// The live `am instrument -w -r` text in the output directory.
pub const RAW_LOG: &str = "am-instrument.txt";
/// The [`Report`] as JSON in the output directory.
pub const REPORT_FILE: &str = "instrumentation.json";

/// One instrumentation request.
#[derive(Debug, Clone)]
pub struct InstrumentOpts {
    /// The app under test. `None` is a test APK that instruments itself.
    pub app: Option<PathBuf>,
    /// The test APK.
    pub test: PathBuf,
    /// `package/class`, a package, or a runner class. `None` takes the only
    /// instrumentation of the test APK.
    pub runner: Option<String>,
    /// The `-e KEY VALUE` pairs.
    pub args: Vec<(String, String)>,
    /// The output directory.
    pub out: PathBuf,
    /// Geometry, time limit, animations, services and extra APKs. The
    /// instrumentation fields and the APK are filled in here.
    pub launch: LaunchOpts,
}

/// Run one instrumentation request and return its complete report.
///
/// A refused request, a crash and a time limit are reports with
/// `passed: false`, not errors. `Err` is a broken host or a file that is not an
/// APK.
pub fn instrument(root: &ArtRoot, opts: &InstrumentOpts) -> Result<Report> {
    std::fs::create_dir_all(&opts.out)?;
    let report = run(root, opts)?;
    let json = serde_json::to_vec_pretty(&report)
        .map_err(|error| Error::Layout(format!("{REPORT_FILE}: {error}")))?;
    std::fs::write(opts.out.join(REPORT_FILE), json)?;
    std::fs::write(opts.out.join(RAW_LOG), &report.raw)?;
    Ok(report)
}

fn run(root: &ArtRoot, opts: &InstrumentOpts) -> Result<Report> {
    let app = opts.app.as_ref().unwrap_or(&opts.test);
    let plan = match resolve(app, &opts.test, opts.runner.as_deref())? {
        Ok(plan) => plan,
        Err(error) => {
            let requested = opts.runner.as_deref().unwrap_or("");
            return Ok(Report::not_started(requested, "", &error));
        }
    };
    let log = std::fs::File::create(opts.out.join(RAW_LOG))?;
    let run = Instrumentation::new(Some(log));
    let mut launch = opts.launch.clone();
    launch.apk = app.clone();
    launch.until = "instrumentation".into();
    launch.out = Some(opts.out.clone());
    if plan.package != plan.target_package {
        launch.extra_apks.insert(0, opts.test.clone());
    }
    launch.instrumentation = Some(InstrumentationLaunch {
        component: plan.component(),
        args: opts.args.clone(),
        run: run.clone(),
    });
    let result = crate::launch::launch(root, &launch)?;
    if run.finished() {
        return Ok(Report::new(&plan, RunOutcome::Finished, &run.events(), &opts.args));
    }
    let code = result.code.clone().unwrap_or_default();
    if result.outcome == Outcome::Timeout {
        return Ok(Report::new(&plan, RunOutcome::TimedOut, &run.events(), &opts.args));
    }
    if result.outcome == Outcome::Unsupported && !result.application_created {
        let detail = result.notes.last().cloned().unwrap_or_default();
        let error = StartError::command(format!("{code}: {detail}"));
        return Ok(Report::not_started(
            &plan.component(),
            &plan.target_package,
            &error,
        ));
    }
    run.process_died();
    let mut report = Report::new(&plan, RunOutcome::Crashed, &run.events(), &opts.args);
    if let Some(reason) = report.reason.as_mut() {
        reason.push_str(&format!(" ({code})"));
    }
    Ok(report)
}

/// Resolve the request against the two APKs. The outer error is a bad file, the
/// inner one the refusal `am instrument` prints.
fn resolve(
    app: &std::path::Path,
    test: &std::path::Path,
    runner: Option<&str>,
) -> Result<std::result::Result<Plan, StartError>> {
    let open = |path: &std::path::Path| {
        let apk = raydo_services::apk_facts::open_shared(path)
            .map_err(|error| Error::Layout(format!("open {}: {error}", path.display())))?;
        let manifest = apk
            .manifest()
            .map_err(|error| Error::Layout(format!("manifest of {}: {error}", path.display())))?;
        Ok::<_, Error>((manifest, apk.signing_certificates.clone()))
    };
    let (app_manifest, app_signers) = open(app)?;
    let (test_manifest, test_signers) = open(test)?;
    let signatures = compare_signatures(&app_signers, &test_signers);
    Ok(Plan::resolve(
        &app_manifest,
        &test_manifest,
        runner,
        signatures >= 0 || signatures == SIGNATURE_FIRST_NOT_SIGNED,
    ))
}

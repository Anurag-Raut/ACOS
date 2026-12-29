//! `am`: start, stop and broadcast.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use acos_protocol::{ExtraValue, LaunchIntent};
use acos_services::ams::{
    IntentFacts, ShellStartError, START_DELIVERED_TO_TOP, START_TASK_TO_FRONT,
};
use acos_services::instrumentation::{Plan, Report, RunOutcome, StartError};
use acos_services::pms::{compare_signatures, SIGNATURE_FIRST_NOT_SIGNED};
use serde_json::{json, Value};

use super::package::Package;
use super::shell::{Output, Shell};
use super::Device;
use crate::engine::serve::NO_APP;
use crate::instrument::InstrumentationRequest;

const ACTION_MAIN: &str = "android.intent.action.MAIN";
const CATEGORY_LAUNCHER: &str = "android.intent.category.LAUNCHER";
const FLAG_RECEIVER_FROM_SHELL: i32 = 0x0040_0000;
const INSTRUMENT_TIMEOUT_SECS: u64 = 600;

static INSTRUMENT_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn am(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["instrument", rest @ ..] => instrument(shell, rest),
        ["start" | "start-activity", rest @ ..] => start(shell, rest),
        ["force-stop", rest @ ..] => force_stop(shell, rest),
        ["broadcast", rest @ ..] => broadcast(shell, rest),
        ["watch-uids", rest @ ..] => watch_uids(shell, rest),
        ["observe-foreground-process"] => observe_foreground_process(shell),
        ["make-uid-idle", rest @ ..] => make_uid_idle(shell, rest),
        ["memory-factor", rest @ ..] => memory_factor(shell, rest),
        ["kill-all"] => service_am_op(shell, json!({"op": "shell_kill_all"})).map(|_| Output::default()).into(),
        ["get-current-user"] => Output::ok("0\n"),
        _ => Output::code(
            255,
            format!("acos: `am {}` is not supported by an ACOS session", args.join(" ")),
        ),
    }
}

/// `ComponentName.flattenToShortString`.
pub(super) fn component(package: &str, class: &str) -> String {
    match class.strip_prefix(package) {
        Some(short) if short.starts_with('.') => format!("{package}/{short}"),
        _ => format!("{package}/{class}"),
    }
}


#[derive(Debug, Default)]
struct Parsed {
    intent: LaunchIntent,
    wait: bool,
    stop: bool,
    debug: bool,
}

/// `Intent.parseCommandArgs`, for the fields a Session can deliver. An option it
/// cannot deliver is an error that names it.
fn parse_intent(args: &[&str]) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let mut intent = LaunchIntent::default();
    let mut has_info = false;
    let mut args = args.iter().copied();
    let mut bare = None;
    while let Some(option) = args.next() {
        let mut next = || {
            args.next()
                .ok_or_else(|| format!("Error: Argument expected after \"{option}\""))
        };
        has_info |= matches!(option, "-a" | "-d" | "-t" | "-c" | "-n" | "-p");
        match option {
            "-a" => intent.action = Some(next()?.to_string()),
            "-d" => intent.data = Some(next()?.to_string()),
            "-t" => intent.mime_type = Some(next()?.to_string()),
            "-c" => {
                let category = next()?.to_string();
                if !intent.categories.contains(&category) {
                    intent.categories.push(category);
                }
            }
            "-n" => intent.component = Some(full_component(next()?)?),
            "-p" => intent.package = Some(next()?.to_string()),
            "-f" => {
                let value = next()?;
                intent.flags = decode(value)
                    .and_then(|flags| i32::try_from(flags).ok().or(u32::try_from(flags).ok().map(|f| f as i32)))
                    .ok_or_else(|| format!("Error: bad flags {value}"))?;
            }
            "-W" => parsed.wait = true,
            "-S" => parsed.stop = true,
            "-D" => parsed.debug = true,
            "--user" => match next()? {
                "0" | "current" | "cur" | "all" => {}
                user => return Err(format!("Error: user {user} does not exist")),
            },
            "-e" | "--es" | "--ei" | "--el" | "--ef" | "--ed" | "--ez" | "--esa" => {
                let (key, value) = (next()?, next()?);
                intent.extras.insert(key.to_string(), extra(option, value)?);
            }
            _ => {
                if let Some(flag) = named_flag(option) {
                    intent.flags |= flag;
                } else if option.starts_with('-') {
                    return Err(format!("Error: Unknown option: {option}"));
                } else {
                    bare = Some(option);
                    break;
                }
            }
        }
    }
    if let Some(target) = bare {
        has_info = true;
        if target.contains(':') {
            if target.starts_with("intent:") || target.starts_with("android-app:") {
                return Err("Error: ACOS does not parse an intent: or android-app: URI".into());
            }
            intent.data.get_or_insert_with(|| target.to_string());
            intent.action.get_or_insert_with(|| "android.intent.action.VIEW".into());
        } else {
            if target.contains('/') {
                intent.component = Some(full_component(target)?);
            } else {
                intent.package.get_or_insert_with(|| target.to_string());
            }
            if intent.action.is_none() {
                intent.action = Some(ACTION_MAIN.into());
                if intent.categories.is_empty() {
                    intent.categories.push(CATEGORY_LAUNCHER.into());
                }
            }
        }
        if let Some(extra) = args.next() {
            return Err(format!("Error: unexpected argument {extra}"));
        }
    }
    if !has_info {
        return Err("Error: No intent supplied".into());
    }
    parsed.intent = intent;
    Ok(parsed)
}

/// `ComponentName.unflattenFromString`, with the full class name.
fn full_component(text: &str) -> Result<String, String> {
    match text.split_once('/') {
        Some((package, class)) if !package.is_empty() && !class.is_empty() => {
            let prefix = if class.starts_with('.') { package } else { "" };
            Ok(format!("{package}/{prefix}{class}"))
        }
        _ => Err(format!("Error: Bad component name: {text}")),
    }
}

/// `Integer.decode` / `Long.decode`.
fn decode(text: &str) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    let hex = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X"));
    let value = match hex {
        Some(hex) => i64::from_str_radix(hex, 16).ok()?,
        None => digits.parse().ok()?,
    };
    Some(if negative { -value } else { value })
}

fn extra(option: &str, value: &str) -> Result<ExtraValue, String> {
    let bad = || format!("Error: bad value {value} for {option}");
    Ok(match option {
        "-e" | "--es" => ExtraValue::String(value.to_string()),
        "--ei" => ExtraValue::Int(
            decode(value).and_then(|v| i32::try_from(v).ok()).ok_or_else(bad)?,
        ),
        "--el" => ExtraValue::Long(value.parse().map_err(|_| bad())?),
        "--ef" => ExtraValue::Float(value.parse().map_err(|_| bad())?),
        "--ed" => ExtraValue::Double(value.parse().map_err(|_| bad())?),
        "--esa" => ExtraValue::StringArray(split_escaped(value)),
        _ => ExtraValue::Boolean(match value.to_ascii_lowercase().as_str() {
            "true" | "t" => true,
            "false" | "f" => false,
            number => decode(number).ok_or_else(|| format!("Error: Invalid boolean value: {value}"))? != 0,
        }),
    })
}

/// Split on commas that no backslash precedes. The backslash stays, as in AOSP.
fn split_escaped(value: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut previous = ' ';
    for c in value.chars() {
        if c == ',' && previous != '\\' {
            parts.push(String::new());
        } else {
            parts.last_mut().expect("one part").push(c);
        }
        previous = c;
    }
    parts
}

fn named_flag(option: &str) -> Option<i32> {
    Some(match option {
        "--activity-clear-top" => 0x0400_0000,
        "--activity-clear-task" => 0x0000_8000,
        "--activity-single-top" => 0x2000_0000,
        "--activity-multiple-task" => 0x0800_0000,
        "--activity-no-animation" => 0x0001_0000,
        "--activity-reset-task-if-needed" => 0x0020_0000,
        "--include-stopped-packages" => 0x0000_0020,
        "--receiver-foreground" => 0x1000_0000,
        "--receiver-registered-only" => 0x4000_0000,
        "--receiver-include-background" => 0x0100_0000,
        _ => return None,
    })
}

/// `Intent.toString`.
fn describe(intent: &LaunchIntent) -> String {
    let mut parts = Vec::new();
    if let Some(action) = &intent.action {
        parts.push(format!("act={action}"));
    }
    if !intent.categories.is_empty() {
        parts.push(format!("cat=[{}]", intent.categories.join(",")));
    }
    if let Some(data) = &intent.data {
        parts.push(format!("dat={}", safe_uri(data)));
    }
    if let Some(mime_type) = &intent.mime_type {
        parts.push(format!("typ={mime_type}"));
    }
    if intent.flags != 0 {
        parts.push(format!("flg=0x{:x}", intent.flags));
    }
    if let Some(package) = &intent.package {
        parts.push(format!("pkg={package}"));
    }
    if let Some((package, class)) = intent.component_parts() {
        parts.push(format!("cmp={}", component(package, class)));
    }
    if !intent.extras.is_empty() {
        parts.push("(has extras)".into());
    }
    format!("Intent {{ {} }}", parts.join(" "))
}

/// `Uri.toSafeString`: a web address without its path, a phone or mail address
/// without its digits and letters.
fn safe_uri(uri: &str) -> String {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return uri.to_string();
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "ftp" | "rtsp" => {
            let host = rest.trim_start_matches("//").split(['/', '?', '#']).next();
            format!("{scheme}://{}/...", host.unwrap_or_default())
        }
        "tel" | "sip" | "sms" | "smsto" | "mailto" => {
            let masked = |c: char| if matches!(c, '-' | '@' | '.') { c } else { 'x' };
            format!("{scheme}:{}", rest.chars().map(masked).collect::<String>())
        }
        _ => uri.to_string(),
    }
}


fn start(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let parsed = match parse_intent(args) {
        Ok(parsed) => parsed,
        Err(error) => return Output::fail(error),
    };
    let mut out = Output::default();
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let result = start_intent(shell, &parsed, &mut out);
    if let Err(error) = result {
        out.code = 1;
        let stream = if parsed.wait { &mut out.stdout } else { &mut out.stderr };
        stream.extend_from_slice(format!("{error}\n").as_bytes());
    }
    out
}

/// What a start did, for the caller's report.
enum Started {
    Cold,
    Live(i64),
}

fn start_intent(shell: &Shell<'_>, parsed: &Parsed, out: &mut Output) -> Result<(), String> {
    let device = shell.device;
    let mut intent = parsed.intent.clone();
    let db = device.manifests()?;
    let resolved = db.resolve_shell_activity(&IntentFacts::from(&intent));
    if parsed.stop {
        let package = match &resolved {
            Ok(activity) => Some(activity.package.clone()),
            Err(_) => intent.package.clone(),
        };
        if let Some(package) = package {
            let _ = writeln!(Text(&mut out.stdout), "Stopping: {package}");
            force_stop_package(device, &package)?;
        }
    }
    let _ = writeln!(Text(&mut out.stdout), "Starting: {}", describe(&intent));
    let activity = resolved.map_err(|refused| start_error(&intent, refused))?;
    intent.component = Some(format!("{}/{}", activity.package, activity.class));

    let begun = Instant::now();
    let started = launch_or_deliver(shell, &activity.package, &intent, out, parsed.debug, parsed.wait)?;
    let millis = begun.elapsed().as_millis();
    let report = if parsed.wait { &mut out.stdout } else { &mut out.stderr };
    let state = match started {
        Started::Cold => "COLD",
        Started::Live(result) if result == i64::from(START_DELIVERED_TO_TOP) => {
            report.extend_from_slice(
                b"Warning: Activity not started, intent has been delivered to currently running \
                  top-most instance.\n",
            );
            "UNKNOWN (0)"
        }
        Started::Live(result) if result == i64::from(START_TASK_TO_FRONT) => {
            report.extend_from_slice(
                b"Warning: Activity not started, its current task has been brought to the \
                  front\n",
            );
            "HOT"
        }
        Started::Live(_) => "WARM",
    };
    if parsed.wait {
        let _ = write!(
            Text(&mut out.stdout),
            "Status: ok\nLaunchState: {state}\nActivity: {}\nTotalTime: {millis}\n\
             WaitTime: {millis}\nComplete\n",
            component(&activity.package, &activity.class),
        );
    }
    Ok(())
}

struct Text<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for Text<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

fn start_error(intent: &LaunchIntent, refused: ShellStartError) -> String {
    let denied = |package: &str, class: &str, why: String| {
        format!(
            "Exception occurred while executing 'start':\njava.lang.SecurityException: Permission \
             Denial: starting {} (component {}) from uid=2000 {why}",
            describe(intent),
            component(package, class)
        )
    };
    match refused {
        ShellStartError::NoSuchClass { package, class } => format!(
            "Error type 3\nError: Activity class {{{package}/{class}}} does not exist."
        ),
        ShellStartError::Unresolved => {
            format!("Error: Activity not started, unable to resolve {}", describe(intent))
        }
        ShellStartError::NotExported { package, class } => {
            denied(&package, &class, "not exported from its uid".into())
        }
        ShellStartError::NeedsPermission { package, class, permission } => {
            denied(&package, &class, format!("requires {permission}"))
        }
    }
}

/// Start `intent` in the running guest when it has `package`, else in a new
/// guest that has every installed package.
fn launch_or_deliver(
    shell: &Shell<'_>,
    package: &str,
    intent: &LaunchIntent,
    out: &mut Output,
    wait_for_debugger: bool,
    wait: bool,
) -> Result<Started, String> {
    let device = shell.device;
    let engine = &shell.engine;
    let id = shell.session_id();
    let (apk, splits, others, other_splits) = {
        let state = device.state();
        let primary = state
            .packages
            .iter()
            .find(|known| known.name == package)
            .ok_or("the package was removed")?;
        let apk = primary.apk.clone();
        let splits = primary.split_paths();
        let mut others = Vec::new();
        let mut other_splits: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for known in state.packages.iter().filter(|known| known.name != package) {
            others.push(known.apk.clone());
            let sp = known.split_paths();
            if !sp.is_empty() {
                other_splits.insert(known.name.clone(), sp);
            }
        }
        (apk, splits, others, other_splits)
    };
    if let Some(guest) = engine.guest_view(&id) {
        let matches_live =
            guest.apks.contains(&apk) && (guest.package != package || guest.splits == splits);
        if matches_live {
            if !wait_for_debugger {
                let reply =
                    engine.ctl(&id, "intents", "start_activity", json!({"intent": intent}))?;
                return Ok(Started::Live(reply["start_result"].as_i64().unwrap_or(0)));
            }
            // ActivityManager.setDebugApp force-stops a running app before a
            // debug start, so the new process starts and waits for the debugger.
        } else {
            let _ = writeln!(
                Text(&mut out.stderr),
                "Warning: the session restarts with {package} installed; {} was stopped",
                guest.package
            );
        }
    }
    device.stop_guest()?;
    engine.data_dir(&id)?;
    let mut options = launch_options(device, engine.parked_args(&id), out);
    if wait_for_debugger {
        options["wait_for_debugger"] = json!(true);
    }
    let ports = device.state().reverse.clone();
    let generation = device
        .begin_launch()
        .map_err(|error| format!("Error: Activity not started: {error}"))?;
    if wait {
        if let Err(error) =
            engine.adb_launch(&id, &apk, &splits, &others, &other_splits, intent, options)
        {
            if let Some((token, log)) = engine.failed_launch_log(&id) {
                device.state().log.archive(&token, log);
            }
            let message = format!("Error: Activity not started: {error}");
            device.finish_launch(generation, Some(message.clone()));
            return Err(message);
        }
        for port in ports {
            if let Err(error) = super::reverse::open(engine, &id, port) {
                let _ = writeln!(Text(&mut out.stderr), "Warning: reverse tcp:{port}: {error}");
            }
        }
        device.finish_launch(generation, None);
        return Ok(Started::Cold);
    }
    let launch_device = Arc::clone(device);
    let launch_engine = Arc::clone(engine);
    let intent = intent.clone();
    let spawned = std::thread::Builder::new()
        .name("acos-adb-launch".into())
        .spawn(move || {
            match launch_engine.adb_launch(
                &id,
                &apk,
                &splits,
                &others,
                &other_splits,
                &intent,
                options,
            ) {
                Ok(()) => {
                    for port in ports {
                        if let Err(error) = super::reverse::open(&launch_engine, &id, port) {
                            eprintln!("acos serve: adb: reverse tcp:{port}: {error}");
                        }
                    }
                    launch_device.finish_launch(generation, None);
                }
                Err(error) => {
                    if let Some((token, log)) = launch_engine.failed_launch_log(&id) {
                        launch_device.state().log.archive(&token, log);
                    }
                    launch_device.finish_launch(
                        generation,
                        Some(format!("Error: Activity not started: {error}")),
                    );
                }
            }
        });
    if let Err(error) = spawned {
        let message = format!("Error: Activity not started: {error}");
        device.finish_launch(generation, Some(message.clone()));
        return Err(message);
    }
    Ok(Started::Cold)
}

/// The last guest's launch options plus what adb changed since: granted
/// permissions, the animation scale, and a network when an app asks for one.
fn launch_options(device: &Device, mut options: Value, out: &mut Output) -> Value {
    use acos_services::modules::{network, permissions};
    let state = device.state();
    if let Some(animations) = state.animations {
        options["animations"] = json!(animations);
    }
    let mut services = options["services"].as_array().cloned().unwrap_or_default();
    let named = |services: &[Value], id: &str| {
        services.iter().position(|spec| spec["id"].as_str() == Some(id))
    };
    if state.packages.iter().any(|package| package.requests("android.permission.INTERNET"))
        && named(&services, network::MODULE_ID).is_none()
    {
        if acos_netd::pasta::resolved_path().is_some() {
            services.push(json!({"id": network::MODULE_ID, "profile": "real"}));
        } else {
            out.stderr.extend_from_slice(
                b"Warning: the app has no network, because `pasta` is not installed on the Host\n",
            );
        }
    }
    let granted: BTreeMap<&str, bool> = state
        .packages
        .iter()
        .flat_map(|package| {
            let revoked = package.revoked.iter().map(|name| (name.as_str(), false));
            revoked.chain(package.granted.iter().map(|name| (name.as_str(), true)))
        })
        .collect();
    if !granted.is_empty() {
        let at = named(&services, permissions::MODULE_ID).unwrap_or_else(|| {
            services.push(json!({"id": permissions::MODULE_ID, "profile": "real", "config": {}}));
            services.len() - 1
        });
        let mut names: Vec<String> = services[at]["config"]["grant"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        names.retain(|name| !granted.contains_key(name.as_str()));
        names.extend(granted.iter().filter(|(_, on)| **on).map(|(name, _)| name.to_string()));
        services[at]["config"]["grant"] = json!(names);
    }
    options["services"] = json!(services);
    options
}

#[derive(Debug, PartialEq, Eq)]
struct InstrumentCommand {
    wait: bool,
    raw: bool,
    animations: String,
    args: Vec<(String, String)>,
    component: String,
}

struct InstrumentTarget {
    app: Option<PathBuf>,
    test: PathBuf,
    runner: String,
}

/// Parse the options `am instrument` takes and map them to one instrumentation
/// request. Options that change only the output or cannot be honoured are
/// refused with their own text.
fn parse_instrument(args: &[&str]) -> Result<InstrumentCommand, String> {
    let mut wait = false;
    let mut raw = false;
    let mut no_window_animation = false;
    let mut extras = Vec::new();
    let mut component = None;
    let mut args = args.iter().copied();
    while let Some(option) = args.next() {
        let mut next = || {
            args.next()
                .ok_or_else(|| format!("Error: Argument expected after \"{option}\""))
        };
        match option {
            "-w" => wait = true,
            "-r" => raw = true,
            "-e" => {
                let key = next()?;
                let value = next()?;
                extras.push((key.to_string(), value.to_string()));
            }
            "--no-window-animation" | "--no_window_animation" => no_window_animation = true,
            "--no-hidden-api-checks"
            | "--no-test-api-access"
            | "--no-isolated-storage"
            | "--no-restart"
            | "--always-check-signature" => {}
            "--user" => match next()? {
                "0" | "current" | "cur" => {}
                "all" => return Err("Error: Can't start instrumentation with user 'all'".into()),
                user => return Err(format!("Error: user {user} does not exist")),
            },
            "--abi" => {
                let abi = next()?;
                if !crate::root::abi_policy().supports(abi) {
                    return Err(format!(
                        "INSTRUMENTATION_FAILED: Unsupported instruction set {abi}"
                    ));
                }
            }
            "-m" | "-f" => {
                return Err(format!(
                    "acos: `am instrument {option}` (protobuf output) is not supported by an \
                     ACOS session"
                ))
            }
            "-p" => {
                return Err(
                    "acos: `am instrument -p` (profiling output) is not supported by an ACOS \
                     session"
                        .into(),
                )
            }
            "--instrument-sdk-sandbox" => {
                return Err(
                    "acos: `am instrument --instrument-sdk-sandbox` is not supported by an ACOS \
                     session"
                        .into(),
                )
            }
            option if option.starts_with('-') => {
                return Err(format!("Error: Unknown option: {option}"))
            }
            other => {
                if component.is_some() {
                    return Err(format!("Error: unexpected argument {other}"));
                }
                component = Some(other.to_string());
            }
        }
    }
    let component = component.ok_or_else(|| "Error: Argument expected".to_string())?;
    Ok(InstrumentCommand {
        wait,
        raw,
        animations: if no_window_animation { "off" } else { "on" }.to_string(),
        args: extras,
        component,
    })
}

/// Match a component against the installed packages and resolve it as
/// `ActivityManagerService.startInstrumentation` would. A refusal is a
/// `NotStarted` report so its text matches the platform.
fn resolve_target(packages: &[Package], requested: &str) -> Result<InstrumentTarget, Report> {
    let (component, test_name) = match requested.split_once('/') {
        Some((package, class)) if !package.is_empty() && !class.is_empty() => {
            let class = if class.starts_with('.') {
                format!("{package}{class}")
            } else {
                class.to_string()
            };
            (format!("{package}/{class}"), package.to_string())
        }
        Some(_) => {
            let error = StartError::command(format!("Bad component name: {requested}"));
            return Err(Report::not_started(requested, "", &error));
        }
        None => {
            let found: Vec<String> = packages
                .iter()
                .filter(|package| package.name == requested)
                .flat_map(|package| {
                    package
                        .manifest
                        .instrumentations
                        .iter()
                        .map(move |i| format!("{}/{}", package.name, i.name))
                })
                .collect();
            match found.as_slice() {
                [] => {
                    let error =
                        StartError::command(format!("No instrumentation found for: {requested}"));
                    return Err(Report::not_started(requested, "", &error));
                }
                [only] => (only.clone(), requested.to_string()),
                many => {
                    let error = StartError::command(format!(
                        "Found multiple instrumentations: {}",
                        many.join(", ")
                    ));
                    return Err(Report::not_started(requested, "", &error));
                }
            }
        }
    };
    let Some(test) = packages.iter().find(|package| package.name == test_name) else {
        let error = StartError::start(
            component.clone(),
            format!("Unable to find instrumentation info for: ComponentInfo{{{component}}}"),
        );
        return Err(Report::not_started(&component, "", &error));
    };
    let class = component
        .split_once('/')
        .map(|(_, class)| class)
        .unwrap_or_default();
    let target_name = test
        .manifest
        .instrumentations
        .iter()
        .find(|declared| declared.name == class)
        .map(|declared| declared.target_package.as_str())
        .unwrap_or_default();
    let app = packages.iter().find(|package| package.name == target_name);
    let fallback = acos_apk::Manifest::default();
    let app_manifest = app.map(|package| &package.manifest).unwrap_or(&fallback);
    let signatures = compare_signatures(
        app.unwrap_or(test).signatures(),
        test.signatures(),
    );
    let same_signer = signatures >= 0 || signatures == SIGNATURE_FIRST_NOT_SIGNED;
    let plan = match Plan::resolve(app_manifest, &test.manifest, Some(&component), same_signer) {
        Ok(plan) => plan,
        Err(error) => return Err(Report::not_started(&component, target_name, &error)),
    };
    Ok(InstrumentTarget {
        app: app.map(|package| package.apk.clone()),
        test: test.apk.clone(),
        runner: plan.component(),
    })
}

/// Format one report as `am instrument -w [-r]`: `raw` text under `-r`, the
/// pretty stream otherwise. A refused start exits 1 with its platform message;
/// a completed run, including failed tests, keeps the command's stock exit 0.
fn report_output(report: &Report, raw: bool) -> Output {
    let text = if raw { &report.raw } else { &report.pretty };
    let mut out = Output {
        stdout: text.as_bytes().to_vec(),
        ..Output::default()
    };
    match report.outcome {
        RunOutcome::NotStarted => {
            out.code = 1;
            let line = report
                .raw
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("onError: commandError=true message="))
                .or(report.reason.as_deref())
                .unwrap_or("instrumentation did not start");
            out.stderr = format!("Error: {line}\n").into_bytes();
        }
        RunOutcome::TimedOut => out.code = 1,
        RunOutcome::Finished | RunOutcome::Crashed => {}
    }
    out
}

/// Run one `services` operation for an `am` shell command, turning an error
/// envelope into the command's error string.
fn service_am_op(shell: &Shell<'_>, request: Value) -> Result<Value, String> {
    let id = shell.session_id();
    let reply = shell.engine.service_op(&id, request)?;
    if reply.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("am command failed")
            .to_string());
    }
    Ok(reply)
}

/// `ProcessStateEnum` name as `ActivityManager.procStateToString` prints it.
fn proc_state_token(state: i32) -> &'static str {
    match state {
        0 => "PER ",
        1 => "PERU",
        2 => "TOP ",
        3 => "BTOP",
        4 => "FGS ",
        5 => "BFGS",
        6 => "IMPF",
        7 => "IMPB",
        8 => "TRNB",
        9 => "BKUP",
        10 => "SVC ",
        11 => "RCVR",
        12 => "TPSL",
        13 => "HVY ",
        14 => "HOME",
        15 => "LAST",
        16 => "CAC ",
        17 => "CACC",
        18 => "CRE ",
        19 => "CEM ",
        20 => "NONE",
        _ => "??",
    }
}

/// One uid change event rendered as the lines `am watch-uids` prints for it.
fn uid_event_text(event: &Value, mask: i32) -> String {
    let uid = event["uid"].as_i64().unwrap_or(0);
    let change = event["change"].as_i64().unwrap_or(0) as i32;
    let proc_state = event["proc_state"].as_i64().unwrap_or(20) as i32;
    let capability = event["capability"].as_i64().unwrap_or(0) as i32;
    let seq = event["seq"].as_i64().unwrap_or(0);
    let mut out = String::new();
    if change & (1 << 1) != 0 {
        let _ = writeln!(out, "{uid} idle");
    } else if change & (1 << 2) != 0 {
        let _ = writeln!(out, "{uid} active");
    }
    if change & (1 << 3) != 0 {
        let _ = writeln!(out, "{uid} cached");
    } else if change & (1 << 4) != 0 {
        let _ = writeln!(out, "{uid} uncached");
    }
    if change & 1 != 0 {
        let _ = writeln!(out, "{uid} gone");
    } else if change & i32::MIN != 0 {
        let _ = writeln!(
            out,
            "{uid} procstate {} seq {seq} capability {}",
            proc_state_token(proc_state),
            capability & mask
        );
    }
    out
}

const WATCH_HEADER: &str = "Watching uid states...  available commands:\n(q)uit: finish watching\n";

/// `am watch-uids [--oom UID] [--mask MASK]`: stream uid observer changes from
/// the session until `q`, `quit` or end of input.
fn watch_uids(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut mask = 15i32;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--oom" => {
                if index + 1 >= args.len() {
                    return Output::code(255, "Error: Argument expected after \"--oom\"");
                }
                if args[index + 1].parse::<i32>().is_err() {
                    return Output::code(255, format!("Error: Invalid int: {}", args[index + 1]));
                }
                index += 2;
            }
            "--mask" => {
                if index + 1 >= args.len() {
                    return Output::code(255, "Error: Argument expected after \"--mask\"");
                }
                match args[index + 1].parse::<i32>() {
                    Ok(value) => mask = value,
                    Err(_) => {
                        return Output::code(
                            255,
                            format!("Error: Invalid int: {}", args[index + 1]),
                        );
                    }
                }
                index += 2;
            }
            other => return Output::code(255, format!("Error: Unknown option: {other}")),
        }
    }
    if shell.piped {
        return Output::fail("acos: `am watch-uids` cannot be piped");
    }
    if shell.io.stdout(WATCH_HEADER.as_bytes()).is_err() {
        return Output::default();
    }
    let mut cursor = match service_am_op(shell, json!({"op": "shell_uid_events"})) {
        Ok(reply) => reply["cursor"].as_u64(),
        Err(error) => return Output::fail(format!("Error: {error}")),
    };
    let mut input: Vec<u8> = Vec::new();
    loop {
        if shell.io.is_closed() {
            break;
        }
        if shell.io.stdin_ready() {
            match shell.io.read_stdin() {
                Ok(Some(chunk)) => {
                    input.extend_from_slice(&chunk);
                    let mut quit = false;
                    while let Some(position) = input.iter().position(|byte| *byte == b'\n') {
                        let bytes: Vec<u8> = input.drain(..=position).collect();
                        let line = String::from_utf8_lossy(&bytes[..position])
                            .trim_end_matches('\r')
                            .to_string();
                        if line == "q" || line == "quit" {
                            quit = true;
                            break;
                        }
                        let mut text = String::new();
                        let mut add_newline = true;
                        if line.is_empty() {
                            add_newline = false;
                        } else {
                            let _ = writeln!(text, "Invalid command: {line}");
                        }
                        if add_newline {
                            text.push('\n');
                        }
                        text.push_str(WATCH_HEADER);
                        if shell.io.stdout(text.as_bytes()).is_err() {
                            quit = true;
                            break;
                        }
                    }
                    if quit {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        let request = match cursor {
            Some(value) => json!({"op": "shell_uid_events", "since": value}),
            None => json!({"op": "shell_uid_events"}),
        };
        let reply = match service_am_op(shell, request) {
            Ok(reply) => reply,
            Err(_) => break,
        };
        cursor = reply["cursor"].as_u64().or(cursor);
        let mut text = String::new();
        if let Some(events) = reply["events"].as_array() {
            for event in events {
                text.push_str(&uid_event_text(event, mask));
            }
        }
        if !text.is_empty() && shell.io.stdout(text.as_bytes()).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Output::default()
}

/// `am observe-foreground-process`: print each new top process until `q`,
/// `quit` or end of input.
fn observe_foreground_process(shell: &mut Shell<'_>) -> Output {
    if shell.piped {
        return Output::fail("acos: `am observe-foreground-process` cannot be piped");
    }
    let mut initialized = false;
    let mut last_top: Option<i32> = None;
    let mut input: Vec<u8> = Vec::new();
    loop {
        if shell.io.is_closed() {
            break;
        }
        if shell.io.stdin_ready() {
            match shell.io.read_stdin() {
                Ok(Some(chunk)) => {
                    input.extend_from_slice(&chunk);
                    let mut quit = false;
                    while let Some(position) = input.iter().position(|byte| *byte == b'\n') {
                        let bytes: Vec<u8> = input.drain(..=position).collect();
                        let line = String::from_utf8_lossy(&bytes[..position])
                            .trim_end_matches('\r')
                            .to_string();
                        if line == "q" || line == "quit" {
                            quit = true;
                            break;
                        }
                        if !line.is_empty() {
                            let text = format!("Invalid command: {line}\n\n");
                            if shell.io.stdout(text.as_bytes()).is_err() {
                                quit = true;
                                break;
                            }
                        }
                    }
                    if quit {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        let reply = match service_am_op(shell, json!({"op": "shell_foreground_state"})) {
            Ok(reply) => reply,
            Err(_) => break,
        };
        let processes = reply["processes"].as_array().cloned().unwrap_or_default();
        let top = processes
            .iter()
            .find(|process| process["top"].as_bool() == Some(true))
            .and_then(|process| process["pid"].as_i64())
            .and_then(|pid| i32::try_from(pid).ok());
        if !initialized {
            initialized = true;
            last_top = top;
        } else if top != last_top {
            last_top = top;
            if let Some(pid) = top {
                let state = processes
                    .iter()
                    .find(|process| process["pid"].as_i64() == Some(i64::from(pid)))
                    .and_then(|process| process["state"].as_i64())
                    .unwrap_or(-1);
                let line = if state == 2 {
                    format!("New foreground process: {pid}\n")
                } else {
                    "No top app found\n".to_string()
                };
                if shell.io.stdout(line.as_bytes()).is_err() {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Output::default()
}

/// Parse `UserHandle.parseUserArg`. Negative values mean all/current users.
fn parse_user_arg(word: &str) -> Result<i32, String> {
    match word {
        "all" => Ok(-1),
        "current" | "cur" => Ok(-2),
        other => other
            .parse::<i32>()
            .map_err(|_| format!("Error: Invalid user: {other}")),
    }
}

/// `am make-uid-idle [--user USER] PACKAGE`.
fn make_uid_idle(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut user = -1i32;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--user" => {
                let Some(value) = args.get(index + 1) else {
                    return Output::code(255, "Error: Argument expected after \"--user\"");
                };
                match parse_user_arg(value) {
                    Ok(parsed) => user = parsed,
                    Err(error) => return Output::code(255, error),
                }
                index += 2;
            }
            option if option.starts_with('-') => {
                return Output::code(255, format!("Error: Unknown option: {option}"));
            }
            package => {
                if index + 1 != args.len() {
                    return Output::code(255, "Error: make-uid-idle takes one package");
                }
                let reply = service_am_op(
                    shell,
                    json!({"op": "shell_make_uid_idle", "package": package, "user": user}),
                );
                return match reply {
                    Ok(_) => Output::default(),
                    Err(error) => Output::fail(format!("Error: {error}")),
                };
            }
        }
    }
    Output::code(255, "Error: make-uid-idle needs a package")
}

/// `am memory-factor set LEVEL|show|reset`.
fn memory_factor(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["set", level] => {
            let known = matches!(*level, "NORMAL" | "MODERATE" | "LOW" | "CRITICAL")
                || level
                    .parse::<i32>()
                    .is_ok_and(|value| (0..=3).contains(&value));
            if !known {
                return Output::code(255, format!("Error: Unknown level option: {level}"));
            }
            let _ = service_am_op(
                shell,
                json!({"op": "shell_memory_factor", "factor": level}),
            );
            Output::default()
        }
        ["show"] => {
            let reply = service_am_op(shell, json!({"op": "shell_memory_factor_show"}));
            match reply {
                Ok(reply) => {
                    let name = reply["factor"].as_str().unwrap_or("<UNKNOWN>");
                    Output::ok(format!("{name}\n"))
                }
                Err(error) => Output::fail(format!("Error: {error}")),
            }
        }
        ["reset"] => {
            let _ = service_am_op(shell, json!({"op": "shell_memory_factor_reset"}));
            Output::default()
        }
        _ => Output::code(
            255,
            format!("Error: unknown command '{}'", args.first().copied().unwrap_or("")),
        ),
    }
}

/// `am instrument`: use the one `acos test` seam, resolving the test and target
/// APKs from the device's package store.
fn instrument(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let command = match parse_instrument(args) {
        Ok(command) => command,
        Err(error) => return Output::fail(error),
    };
    if !command.wait {
        return Output::fail(
            "acos: `am instrument` needs -w; an ACOS session cannot run a detached instrumentation",
        );
    }
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let resolved = {
        let state = device.state();
        resolve_target(&state.packages, &command.component)
    };
    let target = match resolved {
        Ok(target) => target,
        Err(report) => return report_output(&report, command.raw),
    };
    if let Err(error) = device.stop_guest() {
        return Output::fail(error);
    }
    let seq = INSTRUMENT_SEQ.fetch_add(1, Ordering::Relaxed);
    let artifacts = device
        .dir
        .join("tmp")
        .join(format!("instrument-{}-{seq}", std::process::id()));
    let request = InstrumentationRequest {
        app: target.app,
        test: target.test,
        runner: Some(target.runner),
        args: command.args,
        timeout_secs: INSTRUMENT_TIMEOUT_SECS,
        artifacts,
        animations: command.animations,
        extra_apks: Vec::new(),
        services: Vec::new(),
    };
    match shell.engine.instrument(&request) {
        Ok(report) => report_output(&report, command.raw),
        Err(error) => Output::fail(format!("Error: {error}")),
    }
}

fn force_stop(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let package = match args {
        ["--user", "0" | "all" | "current" | "cur", package] | [package] => package,
        _ => return Output::fail("Error: force-stop needs one package"),
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let stopped = force_stop_package(device, package);
    if stopped.is_ok() {
        device.clear_launch_error();
    }
    stopped.map(|()| Output::default()).into()
}

/// Stop `package`: the primary package ends its guest, and another package in
/// the running guest is force-stopped in place.
fn force_stop_package(device: &Device, package: &str) -> Result<(), String> {
    let engine = device.backend()?;
    let id = device.session_id();
    let Some(guest) = engine.guest_view(&id) else {
        return Ok(());
    };
    if !device.runs(package)? {
        return Ok(());
    }
    if guest.package == package {
        device.stop_guest()?;
        return Ok(());
    }
    let reply = engine.service_op(
        &id,
        json!({"op": "force_stop", "package": package}),
    )?;
    if reply.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
        return Err(reply
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("force-stop failed")
            .to_string());
    }
    Ok(())
}

fn broadcast(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut intent = match parse_intent(args) {
        Ok(Parsed { intent, wait: false, stop: false, debug: false }) => intent,
        Ok(_) => return Output::fail("Error: Unknown option for broadcast"),
        Err(error) => return Output::fail(error),
    };
    intent.flags |= FLAG_RECEIVER_FROM_SHELL;
    let mut out = Output::ok(format!("Broadcasting: {}\n", describe(&intent)));
    let sent =
        shell.engine.ctl(&shell.session_id(), "intents", "broadcast", json!({"intent": intent}));
    let reply = match sent {
        Ok(reply) => reply,
        Err(error) => {
            let error = if error == NO_APP {
                "no app is running, and ACOS does not start one for a broadcast".to_string()
            } else {
                error
            };
            return Output { stdout: out.stdout, ..Output::fail(format!("Error: {error}")) };
        }
    };
    let (matched, queued) =
        (reply["matched"].as_i64().unwrap_or(0), reply["queued"].as_i64().unwrap_or(0));
    out.stdout.extend_from_slice(b"Broadcast completed: result=0\n");
    let mut notes = vec![format!(
        "acos: {queued} of {matched} matching receivers get the broadcast; a receiver's result \
         code is not reported"
    )];
    for skipped in reply["skipped"].as_array().into_iter().flatten() {
        notes.push(format!("acos: skipped {}", skipped.as_str().unwrap_or_default()));
    }
    out.stderr = (notes.join("\n") + "\n").into_bytes();
    out
}


fn launcher_intent(package: &str) -> LaunchIntent {
    LaunchIntent {
        action: Some(ACTION_MAIN.into()),
        categories: vec![CATEGORY_LAUNCHER.into()],
        package: Some(package.to_string()),
        ..LaunchIntent::default()
    }
}

/// `monkey -p <package> [-c <category>] 1`, which tools use to open an app.
pub(super) fn monkey(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let package = match args {
        ["-p", package, "1"]
        | ["-p", package, "-c", CATEGORY_LAUNCHER, "1"]
        | ["-c", CATEGORY_LAUNCHER, "-p", package, "1"] => package,
        _ => {
            return Output::code(
                255,
                "acos: monkey supports only `monkey -p <package> [-c \
                 android.intent.category.LAUNCHER] 1`",
            )
        }
    };
    let parsed = Parsed { intent: launcher_intent(package), wait: true, stop: false, debug: false };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Output::default();
    match start_intent(shell, &parsed, &mut out) {
        Ok(()) => Output { stderr: out.stderr, ..Output::ok("Events injected: 1\n") },
        Err(error) => {
            Output::code(252, format!("{error}\n** No activities found to run, monkey aborted."))
        }
    }
}

/// `cmd package resolve-activity --brief <intent>`.
pub(super) fn resolve_activity(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let brief: Vec<&str> = args.iter().copied().filter(|arg| *arg != "--brief").collect();
    if brief.len() == args.len() {
        return Output::code(255, "acos: resolve-activity supports only its `--brief` form");
    }
    let intent = match parse_intent(&brief) {
        Ok(parsed) => parsed.intent,
        Err(error) => return Output::fail(error),
    };
    match shell.device.manifests() {
        Ok(db) => match db.resolve_shell_activity(&IntentFacts::from(&intent)) {
            Ok(activity) => Output::ok(format!(
                "priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\n{}\n",
                component(&activity.package, &activity.class)
            )),
            Err(_) => Output::ok("No activity found\n"),
        },
        Err(error) => Output::fail(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acos_services::instrumentation::{TextBundle, WatcherEvent};

    #[test]
    fn intent_options_reach_the_launch_intent_with_their_types() {
        let parsed = parse_intent(&[
            "-W", "-n", "dev.x/.Main", "-a", "A", "-d", "https://h/p?q=1", "--es", "s", "v", "--ei",
            "i", "0x10", "--ez", "z", "t", "--esa", "l", "a,b\\,c", "-f", "0x20000000",
        ])
        .expect("parses");
        let intent = parsed.intent;
        assert!(parsed.wait && !parsed.stop);
        assert_eq!(intent.component.as_deref(), Some("dev.x/dev.x.Main"));
        assert_eq!(intent.extras["i"], ExtraValue::Int(16));
        assert_eq!(intent.extras["z"], ExtraValue::Boolean(true));
        assert_eq!(
            intent.extras["l"],
            ExtraValue::StringArray(vec!["a".into(), "b\\,c".into()])
        );
        assert_eq!(
            describe(&intent),
            "Intent { act=A dat=https://h/... flg=0x20000000 cmp=dev.x/.Main (has extras) }"
        );
    }

    #[test]
    fn a_bare_target_is_a_package_a_component_or_a_link() {
        let intent = |target| parse_intent(&[target]).expect("parses").intent;
        assert_eq!(intent("dev.x"), launcher_intent("dev.x"));
        assert_eq!(intent("dev.x/.M").component.as_deref(), Some("dev.x/dev.x.M"));
        assert_eq!(intent("acos://a").action.as_deref(), Some("android.intent.action.VIEW"));
    }

    #[test]
    fn an_intent_acos_cannot_deliver_is_refused_by_name() {
        for args in [&["--ecn", "k", "a/b"][..], &["-n", "nope"], &["-a"], &["-W"], &["--display", "1"]]
        {
            assert!(parse_intent(args).is_err(), "{args:?}");
        }
        assert!(parse_intent(&["-n", "a/b", "--ez", "k", "maybe"]).is_err());
    }

    #[test]
    fn instrument_options_map_to_one_request() {
        let parsed = parse_instrument(&[
            "-w",
            "-r",
            "-e",
            "class",
            "p.A#b",
            "-e",
            "stacktrace",
            "true",
            "--no_window_animation",
            "--user",
            "current",
            "--abi",
            "x86_64",
            "p.test/p.test.Runner",
        ])
        .expect("parses");
        assert_eq!(
            parsed,
            InstrumentCommand {
                wait: true,
                raw: true,
                animations: "off".into(),
                args: vec![
                    ("class".into(), "p.A#b".into()),
                    ("stacktrace".into(), "true".into()),
                ],
                component: "p.test/p.test.Runner".into(),
            }
        );
        let dashed = parse_instrument(&["-w", "--no-window-animation", "p.test"]).expect("parses");
        assert_eq!(dashed.animations, "off");
        let plain = parse_instrument(&["-w", "p.test"]).expect("parses");
        assert_eq!((plain.animations.as_str(), plain.raw), ("on", false));
    }

    #[test]
    fn instrument_refuses_options_it_cannot_honour() {
        let refused = |args: &[&str]| parse_instrument(args).expect_err("refused");
        assert_eq!(refused(&["-w", "-m", "p.test"]).contains("protobuf"), true);
        assert_eq!(refused(&["-w", "-f", "p.test"]).contains("protobuf"), true);
        assert_eq!(refused(&["-w", "-p", "x", "p.test"]).contains("profiling"), true);
        assert_eq!(
            refused(&["-w", "--instrument-sdk-sandbox", "p.test"]).contains("sandbox"),
            true
        );
        assert_eq!(refused(&["-w", "--bogus", "p.test"]), "Error: Unknown option: --bogus");
        assert_eq!(
            refused(&["-w", "--user", "all", "p.test"]),
            "Error: Can't start instrumentation with user 'all'"
        );
        assert!(refused(&["-w", "--abi", "armeabi-v7a", "p.test"]).contains("Unsupported instruction set"));
        assert_eq!(refused(&["-w", "-e", "k"]), "Error: Argument expected after \"-e\"");
        assert!(refused(&["-w"]).contains("Argument expected"));
    }

    fn text_report(outcome: RunOutcome, events: &[WatcherEvent]) -> Report {
        Report::new(
            &Plan {
                package: "p.test".into(),
                class: "p.test.Runner".into(),
                target_package: "p.app".into(),
            },
            outcome,
            events,
            &[],
        )
    }

    fn text_status(code: i32, test: &str, numtests: &str) -> WatcherEvent {
        WatcherEvent::Status {
            code,
            results: TextBundle::from([
                ("class".to_string(), "p.ATest".to_string()),
                ("numtests".to_string(), numtests.to_string()),
                ("test".to_string(), test.to_string()),
            ]),
        }
    }

    fn finished(stream: &str) -> WatcherEvent {
        WatcherEvent::Finished {
            code: -1,
            results: TextBundle::from([(
                "stream".to_string(),
                stream.to_string(),
            )]),
        }
    }

    #[test]
    fn instrument_output_is_the_exact_am_protocol_in_raw_and_pretty_modes() {
        let ok = "\nOK (1 test)\n";
        let pass = text_report(
            RunOutcome::Finished,
            &[
                text_status(1, "a", "1"),
                text_status(0, "a", "1"),
                finished(ok),
            ],
        );
        let prefix = "INSTRUMENTATION_STATUS: class=p.ATest\n\
                      INSTRUMENTATION_STATUS: numtests=1\n\
                      INSTRUMENTATION_STATUS: test=a\n";
        let raw = format!(
            "{prefix}INSTRUMENTATION_STATUS_CODE: 1\n\
             {prefix}INSTRUMENTATION_STATUS_CODE: 0\n\
             INSTRUMENTATION_RESULT: stream=\nOK (1 test)\n\n\
             INSTRUMENTATION_CODE: -1\n"
        );
        let pretty = format!(
            "{prefix}INSTRUMENTATION_STATUS_CODE: 1\n\
             {prefix}INSTRUMENTATION_STATUS_CODE: 0\n\
             \nOK (1 test)\n\n"
        );
        let out = report_output(&pass, true);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), raw);
        assert_eq!(out.code, 0);
        assert!(out.stderr.is_empty());
        let out = report_output(&pass, false);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), pretty);

        let fail = text_report(
            RunOutcome::Finished,
            &[
                text_status(1, "a", "1"),
                text_status(-2, "a", "1"),
                WatcherEvent::Finished {
                    code: -1,
                    results: TextBundle::from([(
                        "stream".to_string(),
                        "\nTests run: 1,  Failures: 1\n".to_string(),
                    )]),
                },
            ],
        );
        let out = report_output(&fail, true);
        assert!(String::from_utf8(out.stdout).unwrap().contains(
            "INSTRUMENTATION_STATUS_CODE: -2\n\
             INSTRUMENTATION_RESULT: stream=\nTests run: 1,  Failures: 1\n\n\
             INSTRUMENTATION_CODE: -1\n"
        ));
        assert_eq!((out.code, out.stderr.len()), (0, 0));

        for (start, end) in [(1, -3), (1, -4)] {
            let report = text_report(
                RunOutcome::Finished,
                &[
                    text_status(start, "a", "1"),
                    text_status(end, "a", "1"),
                    finished(ok),
                ],
            );
            let out = report_output(&report, true);
            let raw = String::from_utf8(out.stdout).unwrap();
            assert!(raw.contains(&format!("INSTRUMENTATION_STATUS_CODE: {end}\n")));
            assert!(raw.ends_with(
                "INSTRUMENTATION_RESULT: stream=\nOK (1 test)\n\nINSTRUMENTATION_CODE: -1\n"
            ));
            assert_eq!(out.code, 0);
        }

        let crash = text_report(
            RunOutcome::Crashed,
            &[
                text_status(1, "a", "1"),
                WatcherEvent::Finished {
                    code: 0,
                    results: TextBundle::from([(
                        "shortMsg".to_string(),
                        "Process crashed.".to_string(),
                    )]),
                },
            ],
        );
        let out = report_output(&crash, true);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!(
                "{prefix}INSTRUMENTATION_STATUS_CODE: 1\n\
                 INSTRUMENTATION_RESULT: shortMsg=Process crashed.\n\
                 INSTRUMENTATION_CODE: 0\n"
            )
        );
        assert_eq!(out.code, 0);

        let empty = text_report(
            RunOutcome::Finished,
            &[WatcherEvent::Finished {
                code: -1,
                results: TextBundle::from([(
                    "stream".to_string(),
                    "\nNo tests found.\n".to_string(),
                )]),
            }],
        );
        let out = report_output(&empty, false);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "\nNo tests found.\n\n"
        );
        assert_eq!(out.code, 0);
    }

    #[test]
    fn a_refused_start_keeps_the_platform_text_and_exits_nonzero() {
        let command = StartError::command("No instrumentation found for: p.test".into());
        let report = Report::not_started("p.test", "", &command);
        let out = report_output(&report, true);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "onError: commandError=true message=No instrumentation found for: p.test\n"
        );
        assert_eq!(out.code, 1);
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "Error: No instrumentation found for: p.test\n"
        );
        let out = report_output(&report, false);
        assert!(out.stdout.is_empty());

        let start = StartError::start(
            "p.test/p.test.Runner".into(),
            "Unable to find instrumentation info for: ComponentInfo{p.test/p.test.Runner}"
                .into(),
        );
        let report = Report::not_started("p.test/p.test.Runner", "", &start);
        let out = report_output(&report, true);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "INSTRUMENTATION_STATUS: Error=Unable to find instrumentation info for: \
             ComponentInfo{p.test/p.test.Runner}\n\
             INSTRUMENTATION_STATUS: id=ActivityManagerService\n\
             INSTRUMENTATION_STATUS_CODE: -1\n\
             onError: commandError=true message=INSTRUMENTATION_FAILED: p.test/p.test.Runner\n"
        );
        assert_eq!(out.code, 1);
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "Error: INSTRUMENTATION_FAILED: p.test/p.test.Runner\n"
        );
    }
}

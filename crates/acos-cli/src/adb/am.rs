//! `am`: start, stop and broadcast.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use acos_protocol::{ExtraValue, LaunchIntent};
use acos_services::ams::{
    IntentFacts, ShellStartError, START_DELIVERED_TO_TOP, START_TASK_TO_FRONT,
};
use serde_json::{json, Value};

use super::shell::{Output, Shell};
use super::Device;
use crate::engine::serve::NO_APP;

const ACTION_MAIN: &str = "android.intent.action.MAIN";
const CATEGORY_LAUNCHER: &str = "android.intent.category.LAUNCHER";
const FLAG_RECEIVER_FROM_SHELL: i32 = 0x0040_0000;

pub(super) fn am(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["start" | "start-activity", rest @ ..] => start(shell, rest),
        ["force-stop", rest @ ..] => force_stop(shell, rest),
        ["broadcast", rest @ ..] => broadcast(shell, rest),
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
    let started = launch_or_deliver(shell, &activity.package, &intent, out)?;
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
) -> Result<Started, String> {
    let device = shell.device;
    let engine = &shell.engine;
    let id = shell.session_id();
    let (apk, others) = {
        let state = device.state();
        let apk = state
            .packages
            .iter()
            .find(|known| known.name == package)
            .map(|known| known.apk.clone())
            .ok_or("the package was removed")?;
        let others: Vec<PathBuf> = state
            .packages
            .iter()
            .filter(|known| known.name != package)
            .map(|known| known.apk.clone())
            .collect();
        (apk, others)
    };
    if let Some(guest) = engine.guest_view(&id) {
        if guest.apks.contains(&apk) {
            let reply = engine.with_guest(&id, |session| {
                session.ctl("intents", "start_activity", json!({"intent": intent}))
            })?;
            return Ok(Started::Live(reply["start_result"].as_i64().unwrap_or(0)));
        }
        let _ = writeln!(
            Text(&mut out.stderr),
            "Warning: the session restarts with {package} installed; {} was stopped",
            guest.package
        );
    }
    device.stop_guest()?;
    engine.adb_data_dir(&id)?;
    let options = launch_options(device, engine.parked_args(&id), out);
    if let Err(error) = engine.adb_launch(&id, &apk, &others, intent, options) {
        if let Some((token, log)) = engine.failed_launch_log(&id) {
            device.state().log.archive(&token, log);
        }
        return Err(format!("Error: Activity not started: {error}"));
    }
    let ports = device.state().reverse.clone();
    for port in ports {
        if let Err(error) = super::reverse::open(engine, &id, port) {
            let _ = writeln!(Text(&mut out.stderr), "Warning: reverse tcp:{port}: {error}");
        }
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
        if on_path("pasta") {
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

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}


fn force_stop(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let package = match args {
        ["--user", "0" | "all" | "current" | "cur", package] | [package] => package,
        _ => return Output::fail("Error: force-stop needs one package"),
    };
    let device = shell.device;
    let _ops = device.ops.lock().unwrap_or_else(|e| e.into_inner());
    force_stop_package(device, package).map(|()| Output::default()).into()
}

/// Stop the guest when it runs `package`. The packages of one Session run in one
/// guest, so they stop together.
fn force_stop_package(device: &Device, package: &str) -> Result<(), String> {
    if device.runs(package)? {
        device.stop_guest()?;
    }
    Ok(())
}

fn broadcast(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut intent = match parse_intent(args) {
        Ok(Parsed { intent, wait: false, stop: false }) => intent,
        Ok(_) => return Output::fail("Error: Unknown option for broadcast"),
        Err(error) => return Output::fail(error),
    };
    intent.flags |= FLAG_RECEIVER_FROM_SHELL;
    let mut out = Output::ok(format!("Broadcasting: {}\n", describe(&intent)));
    let sent = shell.engine.with_guest(&shell.session_id(), |session| {
        session.ctl("intents", "broadcast", json!({"intent": intent}))
    });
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
    let parsed = Parsed { intent: launcher_intent(package), wait: true, stop: false };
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
}

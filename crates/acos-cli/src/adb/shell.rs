//! `adb shell`: the command line, the command table and the small commands.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use acos_services::shell::ShellIo;

use super::wire::Stream;
use super::{am, files, logcat, package, AdbBackend, Device};
use crate::engine::serve::{GuestView, NO_APP};

/// What one command printed.
#[derive(Default)]
pub(super) struct Output {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) code: u8,
}

impl Output {
    pub(super) fn ok(text: impl Into<Vec<u8>>) -> Self {
        Self { stdout: text.into(), ..Self::default() }
    }

    /// Exit 1 with one line on standard error.
    pub(super) fn fail(message: impl std::fmt::Display) -> Self {
        Self::code(1, message)
    }

    pub(super) fn code(code: u8, message: impl std::fmt::Display) -> Self {
        Self { stderr: format!("{message}\n").into_bytes(), code, ..Self::default() }
    }

    /// Exit 1 with one line on standard output, as `pm` reports a failure.
    pub(super) fn fail_stdout(message: impl std::fmt::Display) -> Self {
        Self { stdout: format!("{message}\n").into_bytes(), code: 1, ..Self::default() }
    }

    pub(super) fn exit(code: u8) -> Self {
        Self { code, ..Self::default() }
    }
}

impl From<Result<Output, String>> for Output {
    fn from(result: Result<Output, String>) -> Self {
        result.unwrap_or_else(Output::fail)
    }
}

/// One running `adb shell` command line.
pub(super) struct Shell<'a> {
    pub(super) device: &'a Arc<Device>,
    pub(super) engine: Arc<dyn AdbBackend>,
    /// For a command that reads standard input or prints while it runs.
    pub(super) io: &'a mut dyn ShellIo,
    /// The output goes to a filter, so the command must end and must not write to
    /// `io` itself.
    pub(super) piped: bool,
    /// `export ANDROID_LOG_TAGS=...`, which `adb logcat` sends first.
    pub(super) log_tags: String,
}

impl Shell<'_> {
    pub(super) fn session_id(&self) -> String {
        self.device.session_id()
    }

    pub(super) fn guest(&self) -> Result<GuestView, String> {
        self.engine
            .guest_view(&self.session_id())
            .ok_or_else(|| NO_APP.to_string())
    }
}

type Handler = fn(&mut Shell<'_>, &[&str]) -> Output;

/// Every `adb shell` command. This is the one place to add a command; a
/// subcommand (`am instrument`) is added in the `match` of its command. The
/// handler gets the words after the command name. It returns its output, or
/// writes to `Shell::io` while it runs when `Shell::piped` is false.
pub(super) const COMMANDS: &[(&str, Handler)] = &[
    ("am", am::am),
    ("appops", appops),
    ("cat", files::cat),
    ("cmd", cmd),
    ("content", content),
    ("device_config", device_config),
    ("cp", files::cp),
    ("date", date),
    ("dumpsys", dumpsys),
    ("echo", echo),
    ("export", export),
    ("file", files::file),
    ("getprop", getprop),
    ("id", |_, _| Output::ok("uid=2000(shell) gid=2000(shell) groups=2000(shell)\n")),
    ("input", input),
    ("logcat", logcat::logcat),
    ("ls", files::ls),
    ("mkdir", files::mkdir),
    ("monkey", am::monkey),
    ("pidof", pidof),
    ("pm", package::pm),
    ("rm", files::rm),
    ("run-as", files::run_as),
    ("screencap", screencap),
    ("settings", settings),
    ("svc", svc),
    ("true", |_, _| Output::default()),
    ("false", |_, _| Output::exit(1)),
    ("uiautomator", uiautomator),
    ("whoami", |_, _| Output::ok("shell\n")),
    ("wm", wm),
];

/// The exit code of a command this shell does not have (`sh`'s own code).
const NOT_FOUND: u8 = 127;

fn unsupported(command: &str, args: &[&str]) -> Output {
    let line = std::iter::once(command)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    Output::code(NOT_FOUND, format!("acos: `{line}` is not supported by an ACOS session"))
}

/// Run a whole command line and return its exit code.
pub(super) fn run(line: &str, device: &Arc<Device>, io: &mut Stream) -> io::Result<u8> {
    run_shell_command(device, line, io)
}

/// Run one command line against the device's backend.
pub(crate) fn run_shell_command(
    device: &Arc<Device>,
    line: &str,
    io: &mut dyn ShellIo,
) -> io::Result<u8> {
    let engine = match device.backend() {
        Ok(engine) => engine,
        Err(error) => {
            io.stderr(format!("acos: {error}\n").as_bytes())?;
            return Ok(1);
        }
    };
    let list = match parse(line) {
        Ok(list) => list,
        Err(error) => {
            io.stderr(format!("acos: {error}\n").as_bytes())?;
            return Ok(NOT_FOUND);
        }
    };
    let mut shell =
        Shell { device, engine, io, piped: false, log_tags: String::new() };
    let mut code = 0;
    for step in &list {
        if (step.join == Join::And && code != 0) || (step.join == Join::Or && code == 0) {
            continue;
        }
        code = run_pipeline(&step.commands, &mut shell)?;
    }
    Ok(code)
}

/// Run `command | filter | ...`. The exit code is the last command's, as in `sh`.
fn run_pipeline(commands: &[Command], shell: &mut Shell<'_>) -> io::Result<u8> {
    let (first, filters) = commands.split_first().expect("parse returns no empty pipeline");
    shell.piped = !filters.is_empty() || first.quiet_stdout;
    let mut output = run_one(&first.words, shell);
    first.redirect(&mut output);
    shell.io.stderr(&output.stderr)?;
    for filter in filters {
        output = match filter.words.split_first() {
            Some((name, args)) if name == "grep" => grep(args, &output.stdout),
            _ => Output::code(
                NOT_FOUND,
                format!("acos: a pipe supports only `grep`, not `{}`", filter.words.join(" ")),
            ),
        };
        filter.redirect(&mut output);
        shell.io.stderr(&output.stderr)?;
    }
    shell.io.stdout(&output.stdout)?;
    Ok(output.code)
}

fn run_one(words: &[String], shell: &mut Shell<'_>) -> Output {
    let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
    if words.first() == Some(&"exec") {
        words.remove(0);
    }
    let Some((name, args)) = words.split_first() else {
        return Output::fail("acos: an interactive shell is not supported; pass a command");
    };
    let name = name.strip_prefix("/system/bin/").unwrap_or(name);
    let exempt = matches!(
        name,
        "am" | "pm"
            | "cmd"
            | "logcat"
            | "getprop"
            | "date"
            | "echo"
            | "export"
            | "id"
            | "whoami"
            | "true"
            | "false"
            | "cat"
            | "file"
            | "ls"
            | "cp"
            | "mkdir"
            | "rm"
    );
    if !exempt {
        if let Some(error) = shell.device.launch_error() {
            return Output::fail(error);
        }
    }
    match COMMANDS.iter().find(|(command, _)| *command == name) {
        Some((_, handler)) => handler(shell, args),
        None => {
            let line = std::iter::once(name)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            shell.device.record_unknown_shell_command(&line);
            unsupported(name, args)
        }
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    Always,
    And,
    Or,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Command {
    words: Vec<String>,
    quiet_stdout: bool,
    quiet_stderr: bool,
    merge_stderr: bool,
}

impl Command {
    fn redirect(&self, output: &mut Output) {
        if self.merge_stderr {
            let stderr = std::mem::take(&mut output.stderr);
            output.stdout.extend_from_slice(&stderr);
        }
        if self.quiet_stderr {
            output.stderr.clear();
        }
        if self.quiet_stdout {
            output.stdout.clear();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    join: Join,
    commands: Vec<Command>,
}

/// Split a command line into steps (`;`, `&&`, `||`) of pipelines of words.
///
/// Quotes, backslashes and redirects to `/dev/null` work as in `sh`. A construct
/// that needs a real shell (`$`, background jobs, other redirects) is an error,
/// never a literal word. A glob stays literal, as when nothing matches it; the
/// file commands refuse one.
fn parse(line: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    let mut step = Step { join: Join::Always, commands: vec![Command::default()] };
    let mut word: Option<String> = None;
    let mut chars = line.chars().peekable();
    let refuse = |what: &str| Err(format!("{what} is not supported in `{line}`"));
    fn end_word(word: &mut Option<String>, step: &mut Step) {
        if let Some(word) = word.take() {
            step.commands.last_mut().expect("a step has a command").words.push(word);
        }
    }
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let word = word.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return refuse("an unterminated quote"),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => {
                            word.extend(chars.next());
                        }
                        Some('$' | '`') => return refuse("an expansion"),
                        Some(c) => word.push(c),
                        None => return refuse("an unterminated quote"),
                    }
                }
            }
            '\\' => word.get_or_insert_with(String::new).extend(chars.next()),
            '$' | '`' => return refuse("an expansion"),
            '(' | ')' | '<' => return refuse(&format!("`{c}`")),
            '>' => {
                let mut target = match word.as_deref() {
                    Some("1" | "2") => word.take().unwrap_or_default(),
                    _ => String::new(),
                };
                end_word(&mut word, &mut step);
                target.push('>');
                while chars.next_if_eq(&' ').is_some() {}
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !";|".contains(*c)) {
                    target.push(c);
                }
                let command = step.commands.last_mut().expect("a step has a command");
                match target.as_str() {
                    ">/dev/null" | "1>/dev/null" => command.quiet_stdout = true,
                    "2>/dev/null" => command.quiet_stderr = true,
                    "2>&1" => command.merge_stderr = true,
                    _ => return refuse("this redirect"),
                }
            }
            ';' | '\n' => {
                end_word(&mut word, &mut step);
                steps.push(std::mem::replace(
                    &mut step,
                    Step { join: Join::Always, commands: vec![Command::default()] },
                ));
            }
            '&' if chars.next_if_eq(&'&').is_some() => {
                end_word(&mut word, &mut step);
                steps.push(std::mem::replace(
                    &mut step,
                    Step { join: Join::And, commands: vec![Command::default()] },
                ));
            }
            '&' => return refuse("a background job"),
            '|' if chars.next_if_eq(&'|').is_some() => {
                end_word(&mut word, &mut step);
                steps.push(std::mem::replace(
                    &mut step,
                    Step { join: Join::Or, commands: vec![Command::default()] },
                ));
            }
            '|' => {
                end_word(&mut word, &mut step);
                step.commands.push(Command::default());
            }
            c if c.is_whitespace() => end_word(&mut word, &mut step),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    end_word(&mut word, &mut step);
    steps.push(step);
    if steps.len() > 1 {
        steps.retain(|step| step.commands != [Command::default()]);
    }
    if steps.iter().any(|step| {
        step.commands.len() > 1 && step.commands.iter().any(|command| command.words.is_empty())
    }) {
        return refuse("an empty pipe");
    }
    Ok(steps)
}

/// `grep [-iFEvcoq] pattern` for literal patterns; with `-E`, `a|b` alternatives.
fn grep(args: &[String], input: &[u8]) -> Output {
    let mut flags = String::new();
    let mut patterns: Vec<&str> = Vec::new();
    for arg in args {
        match arg.strip_prefix('-') {
            Some(letters) if patterns.is_empty() && !letters.is_empty() => flags.push_str(letters),
            _ => patterns.push(arg),
        }
    }
    let ([pattern], true) = (patterns.as_slice(), flags.chars().all(|c| "iFEvcq".contains(c)))
    else {
        return Output::code(2, "acos: grep supports `grep [-iFEvcq] <pattern>`");
    };
    let has = |flag: char| flags.contains(flag);
    let alternatives: Vec<String> = if has('E') {
        pattern.split('|').map(str::to_string).collect()
    } else {
        pattern.split("\\|").map(str::to_string).collect()
    };
    if !has('F') && alternatives.iter().any(|p| p.contains(['*', '[', ']', '^', '$', '+', '\\'])) {
        return Output::code(
            2,
            format!("acos: grep supports literal patterns only, not `{pattern}`"),
        );
    }
    let fold = |text: &str| if has('i') { text.to_lowercase() } else { text.to_string() };
    let alternatives: Vec<String> = alternatives.iter().map(|p| fold(p)).collect();
    let text = String::from_utf8_lossy(input);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| {
            let line = fold(line);
            alternatives.iter().any(|p| line.contains(p.as_str())) != has('v')
        })
        .collect();
    let code = u8::from(lines.is_empty());
    let stdout = if has('q') {
        String::new()
    } else if has('c') {
        format!("{}\n", lines.len())
    } else {
        lines.iter().map(|line| format!("{line}\n")).collect()
    };
    Output { stdout: stdout.into_bytes(), code, ..Output::default() }
}


fn echo(_: &mut Shell<'_>, args: &[&str]) -> Output {
    match args.split_first() {
        Some((&"-n", rest)) => Output::ok(rest.join(" ")),
        _ => Output::ok(format!("{}\n", args.join(" "))),
    }
}

fn export(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        [assignment] => match assignment.split_once('=') {
            Some(("ANDROID_LOG_TAGS", tags)) => {
                shell.log_tags = tags.trim_matches(['"', '\'']).to_string();
                Output::default()
            }
            _ => unsupported("export", args),
        },
        _ => unsupported("export", args),
    }
}

fn date(_: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["+%s"] => Output::ok(format!("{}\n", logcat::now_ms() / 1000)),
        ["+%s%3N"] => Output::ok(format!("{}\n", logcat::now_ms())),
        _ => unsupported("date", args),
    }
}

fn properties(shell: &Shell<'_>) -> BTreeMap<String, String> {
    let policy = crate::root::abi_policy();
    let props = acos_art::props::Props::for_launch_with_policy(&policy)
        .unwrap_or_else(|_| acos_art::props::Props::android34());
    let mut table: BTreeMap<String, String> =
        props.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
    let serial = &shell.device.slot.serial;
    for (key, value) in [
        ("sys.boot_completed", "1"),
        ("dev.bootcomplete", "1"),
        ("init.svc.bootanim", "stopped"),
        ("init.svc.adbd", "running"),
        ("ro.serialno", serial),
        ("ro.boot.serialno", serial),
    ] {
        table.insert(key.to_string(), value.to_string());
    }
    if let Ok(guest) = shell.guest() {
        table.insert("ro.sf.lcd_density".into(), guest.density.to_string());
    }
    table
}

fn getprop(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        [] => Output::ok(properties(shell).iter().fold(String::new(), |mut out, (key, value)| {
            let _ = writeln!(out, "[{key}]: [{value}]");
            out
        })),
        [key] | [key, _] if !key.starts_with('-') => {
            let value = properties(shell).remove(*key);
            let default = args.get(1).copied().unwrap_or("");
            Output::ok(format!("{}\n", value.as_deref().unwrap_or(default)))
        }
        _ => unsupported("getprop", args),
    }
}

/// `cmd <service> ...`: only the services whose own command exists here.
fn cmd(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["package", rest @ ..] => package::pm(shell, rest),
        ["activity", rest @ ..] => am::am(shell, rest),
        ["window", rest @ ..] => wm(shell, rest),
        ["settings", rest @ ..] => settings(shell, rest),
        ["appops", rest @ ..] => appops(shell, rest),
        ["deviceidle", rest @ ..] => deviceidle(shell, rest),
        ["input", rest @ ..] => input(shell, rest),
        ["uimode", "night", rest @ ..] => night_mode(shell, rest),
        ["battery", rest @ ..] => battery(shell, rest),
        ["thermalservice", rest @ ..] => thermalservice(shell, rest),
        ["device_config", rest @ ..] => device_config(shell, rest),
        ["time_detector", rest @ ..] => time_detector(shell, rest),
        ["alarm", rest @ ..] => alarm(shell, rest),
        _ => unsupported("cmd", args),
    }
}

/// Run a `services` control request whose successful answer prints nothing.
fn service_command(shell: &mut Shell<'_>, request: serde_json::Value) -> Output {
    let id = shell.session_id();
    match shell.engine.service_op(&id, request) {
        Ok(reply) if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(false) => {
            Output::default()
        }
        Ok(reply) => Output::fail(
            reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("command failed"),
        ),
        Err(error) => Output::fail(error),
    }
}

fn battery(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let request = match args {
        ["unplug"] => json!({"op": "shell_battery", "action": "unplug"}),
        ["reset"] => json!({"op": "shell_battery", "action": "reset"}),
        ["set", "ac", value] => match *value {
            "0" => json!({"op": "shell_battery", "action": "set_ac", "value": 0}),
            "1" => json!({"op": "shell_battery", "action": "set_ac", "value": 1}),
            _ => return Output::fail(format!("Error: invalid ac state {value}")),
        },
        ["set", "level", value] => match value.parse::<i32>() {
            Ok(level) if (0..=100).contains(&level) => {
                json!({"op": "shell_battery", "action": "set_level", "value": level})
            }
            _ => return Output::fail(format!("Error: invalid battery level {value}")),
        },
        _ => return unsupported("cmd battery", args),
    };
    service_command(shell, request)
}

fn thermalservice(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let status = match args {
        ["override-status", value] => match value.parse::<i32>() {
            Ok(status) if (0..=6).contains(&status) => status,
            _ => return Output::fail(format!("Error: invalid thermal status {value}")),
        },
        ["reset"] => 0,
        _ => return unsupported("cmd thermalservice", args),
    };
    service_command(shell, json!({"op": "shell_thermal", "status": status}))
}

fn service_value(shell: &mut Shell<'_>, request: serde_json::Value) -> Result<Value, String> {
    let id = shell.session_id();
    let reply = shell.engine.service_op(&id, request)?;
    if reply.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("command failed")
            .to_string());
    }
    Ok(reply.get("value").cloned().unwrap_or(Value::Null))
}

fn device_config(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let request = match args {
        ["get_sync_disabled_for_tests"] => {
            return service_value(
                shell,
                json!({"op": "shell_device_config", "verb": "get_sync_disabled_for_tests"}),
            )
            .map(|value| Output::ok(format!("{}\n", value.as_str().unwrap_or(""))))
            .unwrap_or_else(Output::fail);
        }
        ["set_sync_disabled_for_tests", mode] => json!({
            "op": "shell_device_config", "verb": "set_sync_disabled_for_tests", "value": mode,
        }),
        ["list", namespace] => {
            return service_value(
                shell,
                json!({"op": "shell_device_config", "verb": "list", "namespace": namespace}),
            )
            .map(|value| Output::ok(value.as_str().unwrap_or("").to_string()))
            .unwrap_or_else(Output::fail);
        }
        ["get", namespace, key] => {
            return service_value(
                shell,
                json!({
                    "op": "shell_device_config", "verb": "get", "namespace": namespace, "key": key,
                }),
            )
            .map(|value| Output::ok(format!("{}\n", value.as_str().unwrap_or("null"))))
            .unwrap_or_else(Output::fail);
        }
        ["put", namespace, key, value] | ["put", namespace, key, value, _] => json!({
            "op": "shell_device_config", "verb": "put", "namespace": namespace,
            "key": key, "value": value,
        }),
        ["delete", namespace, key] => json!({
            "op": "shell_device_config", "verb": "delete", "namespace": namespace, "key": key,
        }),
        _ => return unsupported("cmd device_config", args),
    };
    service_command(shell, request)
}

fn deviceidle(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args.split_first() {
        Some((&"whitelist", rest)) => {
            let mut changes: Vec<(bool, Vec<&str>)> = Vec::new();
            for word in rest {
                let (remove, package) = match word.strip_prefix('+') {
                    Some(package) => (false, package),
                    None => match word.strip_prefix('-') {
                        Some(package) => (true, package),
                        None => return Output::fail(format!("Error: bad whitelist entry {word}")),
                    },
                };
                if package.is_empty() {
                    continue;
                }
                match changes.last_mut() {
                    Some((existing_remove, packages)) if *existing_remove == remove => {
                        packages.push(package);
                    }
                    _ => changes.push((remove, vec![package])),
                }
            }
            for (remove, packages) in changes {
                let output = service_command(
                    shell,
                    json!({
                        "op": "shell_deviceidle", "action": "whitelist",
                        "packages": packages, "remove": remove,
                    }),
                );
                if output.code != 0 {
                    return output;
                }
            }
            Output::default()
        }
        Some((&"tempwhitelist", rest)) => {
            let mut index = 0;
            let mut remove = false;
            let mut duration_ms: Option<u64> = None;
            let mut packages: Vec<&str> = Vec::new();
            while index < rest.len() {
                match rest[index] {
                    "-r" => {
                        remove = true;
                        index += 1;
                    }
                    "-u" | "--user" => {
                        if index + 1 >= rest.len() {
                            return Output::fail("Error: missing user id");
                        }
                        index += 2;
                    }
                    "-d" | "--duration" => {
                        let Some(value) = rest.get(index + 1) else {
                            return Output::fail("Error: missing duration");
                        };
                        match value.parse::<u64>() {
                            Ok(parsed) => duration_ms = Some(parsed),
                            Err(_) => return Output::fail(format!("Error: bad duration {value}")),
                        }
                        index += 2;
                    }
                    option if option.starts_with('-') => {
                        return Output::fail(format!("Error: unknown option {option}"));
                    }
                    package => {
                        packages.push(package);
                        index += 1;
                    }
                }
            }
            if packages.is_empty() {
                return Output::fail("Error: package name not specified");
            }
            let mut request = json!({
                "op": "shell_deviceidle", "action": "tempwhitelist",
                "packages": packages, "remove": remove,
            });
            if let Some(duration_ms) = duration_ms {
                request["duration_ms"] = json!(duration_ms);
            }
            service_command(shell, request)
        }
        _ => unsupported("cmd deviceidle", args),
    }
}

fn time_detector(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let Some((&action, rest)) = args.split_first() else {
        return unsupported("cmd time_detector", args);
    };
    let mut request = json!({"op": "shell_time_detector", "action": action});
    let mut index = 0;
    while index + 1 < rest.len() {
        let flag = rest[index];
        let value = rest[index + 1];
        let field = match flag {
            "--elapsed_realtime" => "elapsed_realtime",
            "--unix_epoch_time" => "unix_epoch_time",
            "--uncertainty_millis" => "uncertainty_millis",
            "--user_should_confirm_time" => "user_should_confirm_time",
            _ => return Output::fail(format!("Error: unknown option {flag}")),
        };
        let parsed = if field == "user_should_confirm_time" {
            match value {
                "true" => json!(true),
                "false" => json!(false),
                _ => return Output::fail(format!("Error: bad boolean {value}")),
            }
        } else {
            match value.parse::<i64>() {
                Ok(number) => json!(number),
                Err(_) => return Output::fail(format!("Error: bad number {value}")),
            }
        };
        request[field] = parsed;
        index += 2;
    }
    if index != rest.len() {
        return Output::fail("Error: missing option value");
    }
    match action {
        "get_network_time" | "is_auto_detection_enabled" | "get_time_state" => {
            service_value(shell, request)
                .map(|value| Output::ok(format!("{}\n", value.as_str().unwrap_or("null"))))
                .unwrap_or_else(Output::fail)
        }
        "set_auto_detection_enabled" => {
            let Some(value) = rest.first() else {
                return Output::fail("Error: missing boolean");
            };
            let parsed = match *value {
                "true" => true,
                "false" => false,
                _ => return Output::fail(format!("Error: bad boolean {value}")),
            };
            service_command(
                shell,
                json!({"op": "shell_time_detector", "action": action, "value": parsed}),
            )
        }
        _ => service_command(shell, request),
    }
}

fn alarm(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["set-time", value] => match value.parse::<i64>() {
            Ok(millis) => {
                service_command(shell, json!({"op": "shell_alarm_set_time", "value": millis}))
            }
            Err(_) => Output::fail(format!("Error: bad time {value}")),
        },
        _ => unsupported("cmd alarm", args),
    }
}

fn appops(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let parse_user = |word: &str| -> Option<i32> {
        match word {
            "all" => Some(-1),
            "current" | "cur" => Some(-2),
            other => other.parse::<i32>().ok(),
        }
    };
    let parse_op = |word: &str| -> Option<i32> {
        acos_services::declared::appops_op_code(word)
    };
    let run = |shell: &mut Shell<'_>, request: serde_json::Value| -> Result<serde_json::Value, String> {
        let id = shell.session_id();
        let reply = shell.engine.service_op(&id, request)?;
        if reply.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
            return Err(reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("appops failed")
                .to_string());
        }
        Ok(reply)
    };
    match args.split_first() {
        Some((&"set", rest)) => {
            let mut i = 0;
            let mut user = -2;
            let mut uid_mode = false;
            while i < rest.len() {
                match rest[i] {
                    "--user" if i + 1 < rest.len() => {
                        let Some(parsed) = parse_user(rest[i + 1]) else {
                            return Output::fail(format!("Error: bad user {}", rest[i + 1]));
                        };
                        user = parsed;
                        i += 2;
                    }
                    "--uid" => {
                        uid_mode = true;
                        i += 1;
                    }
                    _ => break,
                }
            }
            let rest = &rest[i..];
            let (target, op_word, mode_word) = match rest {
                [target, op, mode] => (*target, *op, *mode),
                _ => return Output::fail("Error: Package name not specified."),
            };
            let Some(op) = parse_op(op_word) else {
                return Output::fail(format!("Error: Unknown operation string: {op_word}"));
            };
            let Some(mode) = acos_services::declared::appops_mode_code(mode_word) else {
                return Output::fail(format!("Error: Bad mode: {mode_word}"));
            };
            if user != -2 && user != 0 {
                return Output::fail(format!("Error: bad user {user}"));
            }
            run(
                shell,
                json!({
                    "op": "shell_appops", "action": "set", "target": target,
                    "uid_mode": uid_mode, "code": op, "mode": mode,
                }),
            )
            .map(|_| Output::default())
            .unwrap_or_else(Output::fail)
        }
        Some((&"get", rest)) => {
            let mut i = 0;
            let mut user = -2;
            while i < rest.len() {
                match rest[i] {
                    "--user" if i + 1 < rest.len() => {
                        let Some(parsed) = parse_user(rest[i + 1]) else {
                            return Output::fail(format!("Error: bad user {}", rest[i + 1]));
                        };
                        user = parsed;
                        i += 2;
                    }
                    "--attribution" | "--attributionTag" if i + 1 < rest.len() => i += 2,
                    _ => break,
                }
            }
            let rest = &rest[i..];
            let (target, op) = match rest {
                [target] => (*target, None),
                [target, op_word] => {
                    let Some(op) = parse_op(op_word) else {
                        return Output::fail(format!("Error: Unknown operation string: {op_word}"));
                    };
                    (*target, Some(op))
                }
                _ => return Output::fail("Error: Package name not specified."),
            };
            if user != -2 && user != 0 {
                return Output::fail(format!("Error: bad user {user}"));
            }
            let reply = match run(
                shell,
                json!({
                    "op": "shell_appops", "action": "get", "target": target, "code": op,
                }),
            ) {
                Ok(reply) => reply,
                Err(error) => return Output::fail(error),
            };
            let ops = reply["ops"].as_array().cloned().unwrap_or_default();
            if ops.is_empty() {
                let mut text = "No operations.\n".to_string();
                if let Some(op) = op {
                    if let Some(default) = acos_services::declared::appops_default_mode(op) {
                        text.push_str(&format!(
                            "Default mode: {}\n",
                            acos_services::declared::appops_mode_name(default)
                        ));
                    }
                }
                return Output::ok(text);
            }
            let mut text = String::new();
            for package_ops in ops {
                if package_ops["package"].is_null() {
                    text.push_str("Uid mode: ");
                }
                for entry in package_ops["entries"].as_array().into_iter().flatten() {
                    let op = entry["op"].as_i64().unwrap_or(0) as i32;
                    let mode = entry["mode"].as_i64().unwrap_or(0) as i32;
                    text.push_str(&format!(
                        "{}: {}\n",
                        acos_services::declared::appops_op_name(op),
                        acos_services::declared::appops_mode_name(mode)
                    ));
                }
            }
            Output::ok(text)
        }
        Some((&"query-op", rest)) => {
            let mut i = 0;
            let mut user = -2;
            while i < rest.len() {
                if rest[i] == "--user" && i + 1 < rest.len() {
                    let Some(parsed) = parse_user(rest[i + 1]) else {
                        return Output::fail(format!("Error: bad user {}", rest[i + 1]));
                    };
                    user = parsed;
                    i += 2;
                } else {
                    break;
                }
            }
            let rest = &rest[i..];
            let (op_word, mode) = match rest {
                [op_word] => (*op_word, acos_services::declared::MODE_IGNORED),
                [op_word, mode_word] => {
                    let Some(mode) = acos_services::declared::appops_mode_code(mode_word) else {
                        return Output::fail(format!("Error: Bad mode: {mode_word}"));
                    };
                    (*op_word, mode)
                }
                _ => return Output::fail("Error: Operation not specified."),
            };
            let Some(op) = parse_op(op_word) else {
                return Output::fail(format!("Error: Unknown operation string: {op_word}"));
            };
            if user != -2 && user != 0 {
                return Output::fail(format!("Error: bad user {user}"));
            }
            let reply = match run(
                shell,
                json!({ "op": "shell_appops", "action": "query-op", "code": op }),
            ) {
                Ok(reply) => reply,
                Err(error) => return Output::fail(error),
            };
            let mut text = String::new();
            let mut matched = false;
            for package_ops in reply["ops"].as_array().into_iter().flatten() {
                let has_match = package_ops["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|entry| {
                        entry["op"].as_i64() == Some(i64::from(op))
                            && entry["mode"].as_i64() == Some(i64::from(mode))
                    });
                if has_match {
                    matched = true;
                    if let Some(package) = package_ops["package"].as_str() {
                        text.push_str(package);
                        text.push('\n');
                    }
                }
            }
            if !matched {
                return Output::ok("No operations.\n".to_string());
            }
            Output::ok(text)
        }
        Some((&"reset", rest)) => {
            let mut i = 0;
            let mut user = -2;
            let mut package = None;
            while i < rest.len() {
                if rest[i] == "--user" && i + 1 < rest.len() {
                    let Some(parsed) = parse_user(rest[i + 1]) else {
                        return Output::fail(format!("Error: bad user {}", rest[i + 1]));
                    };
                    user = parsed;
                    i += 2;
                } else if package.is_none() {
                    package = Some(rest[i]);
                    i += 1;
                } else {
                    return Output::fail(format!("Error: Unsupported argument: {}", rest[i]));
                }
            }
            if run(
                shell,
                json!({
                    "op": "shell_appops", "action": "reset", "user": user, "package": package,
                }),
            )
            .is_err()
            {
                return Output::fail("Error: reset failed");
            }
            let mut text = "Reset all modes for: ".to_string();
            if user == -1 {
                text.push_str("all users");
            } else {
                text.push_str(&format!("user {}", user.max(0)));
            }
            text.push_str(", ");
            match package {
                Some(package) => {
                    text.push_str(&format!("package {package}\n"));
                }
                None => text.push_str("all packages\n"),
            }
            Output::ok(text)
        }
        _ => unsupported("appops", args),
    }
}

fn night_mode(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    if args.is_empty() {
        let id = shell.session_id();
        return match shell
            .engine
            .service_op(&id, json!({"op": "shell_uimode_night"}))
        {
            Ok(reply) if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(false) => {
                let value = reply
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("no");
                Output::ok(format!("Night mode: {value}\n"))
            }
            Ok(reply) => Output::fail(
                reply
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("command failed"),
            ),
            Err(error) => Output::fail(error),
        };
    }
    let (label, theme) = match args {
        ["yes"] => ("yes", "dark"),
        ["no"] => ("no", "light"),
        _ => return unsupported("cmd uimode night", args),
    };
    shell
        .engine
        .ctl(&shell.session_id(), "ui", "set_theme", json!({"theme": theme}))
        .map(|_| Output::ok(format!("Night mode: {label}\n")))
        .into()
}

fn pidof(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let names: Vec<&str> = args.iter().copied().filter(|arg| *arg != "-s").collect();
    let [name] = names.as_slice() else {
        return unsupported("pidof", args);
    };
    match shell.engine.app_pid(&shell.session_id(), name) {
        Some(pid) => Output::ok(format!("{pid}\n")),
        None => Output::exit(1),
    }
}


const TOUCH_DOWN: i32 = 0;
const TOUCH_UP: i32 = 1;
const TOUCH_MOVE: i32 = 2;
const KEYCODE_POWER: i32 = 26;
const KEYCODE_SLEEP: i32 = 223;
const KEYCODE_WAKEUP: i32 = 224;
const MAX_SWIPE_MS: u64 = 60_000;

fn input(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    const SOURCES: &[&str] = &["touchscreen", "keyboard", "dpad", "stylus", "mouse"];
    let args = match args.split_first() {
        Some((source, rest)) if SOURCES.contains(source) => rest,
        _ => args,
    };
    let numbers = |words: &[&str]| -> Option<Vec<f32>> {
        words
            .iter()
            .map(|word| word.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect()
    };
    match args {
        ["tap", x, y] => match numbers(&[x, y]) {
            Some(at) => touch(shell, (at[0], at[1]), (at[0], at[1]), 0),
            None => Output::fail("Error: Invalid arguments for command: tap"),
        },
        ["swipe", points @ ..] if matches!(points.len(), 4 | 5) => {
            let duration = points.get(4).map_or(Ok(300), |ms| ms.parse::<u64>());
            match (numbers(&points[..4]), duration) {
                (Some(p), Ok(ms)) if ms <= MAX_SWIPE_MS => {
                    touch(shell, (p[0], p[1]), (p[2], p[3]), ms.max(1))
                }
                _ => Output::fail("Error: Invalid arguments for command: swipe"),
            }
        }
        ["text", words @ ..] if !words.is_empty() => {
            let text = words.join(" ").replace("%s", " ");
            shell
                .engine
                .panel_text(&shell.session_id(), &text)
                .map(|()| Output::default())
                .into()
        }
        ["keyevent", "--longpress", keys @ ..] if !keys.is_empty() => {
            keyevent(shell, keys, true)
        }
        ["keyevent", keys @ ..] if !keys.is_empty() && !keys[0].starts_with('-') => {
            keyevent(shell, keys, false)
        }
        _ => unsupported("input", args),
    }
}

/// One finger down, along a line for `duration_ms`, and up. The guest must take
/// every event; one that no window takes is an error.
fn touch(shell: &Shell<'_>, from: (f32, f32), to: (f32, f32), duration_ms: u64) -> Output {
    use acos_services::input_channel::monotonic_nanos;
    let id = shell.session_id();
    let down = monotonic_nanos();
    let mut send = |action, time, at: (f32, f32)| {
        shell.engine.panel_touch(&id, action, down, time, &[(0, at.0, at.1)], None, None)
    };
    let result = (|| {
        send(TOUCH_DOWN, down, from)?;
        let total = duration_ms as f32 * 1e6;
        while duration_ms > 0 {
            std::thread::sleep(Duration::from_millis(duration_ms.min(16)));
            let now = monotonic_nanos();
            let part = (now - down) as f32 / total;
            if part >= 1.0 {
                break;
            }
            let at = (from.0 + (to.0 - from.0) * part, from.1 + (to.1 - from.1) * part);
            if let Err(error) = send(TOUCH_MOVE, now, at) {
                let _ = send(TOUCH_UP, monotonic_nanos(), at);
                return Err(error);
            }
        }
        if duration_ms > 0 {
            send(TOUCH_MOVE, monotonic_nanos(), to)?;
        }
        send(TOUCH_UP, monotonic_nanos(), to)
    })();
    result.map(|()| Output::default()).into()
}

fn keyevent(shell: &Shell<'_>, keys: &[&str], longpress: bool) -> Output {
    let mut codes = Vec::new();
    for key in keys {
        match keycode(key) {
            Some(KEYCODE_POWER | KEYCODE_SLEEP) => {
                return Output::fail("acos: the display of an ACOS session cannot be turned off")
            }
            Some(code) => codes.push(code),
            None => return Output::fail(format!("Error: Unknown keycode: {key}")),
        }
    }
    let id = shell.session_id();
    let event_type = if longpress { "longpress" } else { "press" };
    let result = (|| {
        for code in codes {
            if code != KEYCODE_WAKEUP {
                shell.engine.panel_key(&id, code, event_type, 0, 0, None)?;
            }
        }
        Ok::<(), String>(())
    })();
    result.map(|()| Output::default()).into()
}

/// A decimal key code, `KEYCODE_BACK` or `BACK`.
fn keycode(name: &str) -> Option<i32> {
    if let Ok(code) = name.parse::<i32>() {
        return (1..=1000).contains(&code).then_some(code);
    }
    let label = name.strip_prefix("KEYCODE_").unwrap_or(name);
    acos_services::keychars::keycode(label).or(match label {
        "CALL" => Some(5),
        "ENDCALL" => Some(6),
        "VOLUME_UP" => Some(24),
        "VOLUME_DOWN" => Some(25),
        "POWER" => Some(KEYCODE_POWER),
        "CAMERA" => Some(27),
        "MEDIA_PLAY_PAUSE" => Some(85),
        "MEDIA_STOP" => Some(86),
        "MEDIA_NEXT" => Some(87),
        "MEDIA_PREVIOUS" => Some(88),
        "MEDIA_PLAY" => Some(126),
        "MEDIA_PAUSE" => Some(127),
        "VOLUME_MUTE" => Some(164),
        "APP_SWITCH" => Some(187),
        "SLEEP" => Some(KEYCODE_SLEEP),
        "WAKEUP" => Some(KEYCODE_WAKEUP),
        _ => None,
    })
}


/// `svc power stayon`: write `Settings.Global.STAY_ON_WHILE_PLUGGED_IN`.
fn content(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let Some((&verb, rest)) = args.split_first() else {
        return Output::fail("content: missing subcommand (query|update)");
    };
    if !matches!(verb, "query" | "update") {
        return unsupported("content", args);
    }
    let mut uri: Option<&str> = None;
    let mut projection: Option<Vec<String>> = None;
    let mut selection: Option<&str> = None;
    let mut binds: Vec<[String; 2]> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--uri" if i + 1 < rest.len() => {
                uri = Some(rest[i + 1]);
                i += 2;
            }
            "--projection" if i + 1 < rest.len() => {
                projection = Some(
                    rest[i + 1]
                        .split(':')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect(),
                );
                i += 2;
            }
            "--where" if i + 1 < rest.len() => {
                selection = Some(rest[i + 1]);
                i += 2;
            }
            "--bind" if i + 1 < rest.len() => {
                let raw = rest[i + 1];
                let mut parts = raw.splitn(3, ':');
                if let (Some(col), Some(_ty), Some(val)) = (parts.next(), parts.next(), parts.next())
                {
                    binds.push([col.to_string(), val.to_string()]);
                }
                i += 2;
            }
            "--user" | "--sort" if i + 1 < rest.len() => {
                i += 2;
            }
            _ => i += 1,
        }
    }
    let Some(uri) = uri else {
        return Output::fail("content: --uri is required");
    };
    let id = shell.session_id();
    let mut req = json!({
        "op": "shell_content",
        "verb": verb,
        "uri": uri,
        "binds": binds,
    });
    if let Some(proj) = projection {
        req["projection"] = json!(proj);
    }
    if let Some(sel) = selection {
        req["where"] = json!(sel);
    }
    match shell.engine.service_op(&id, req) {
        Ok(reply) if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(false) => {
            let text = reply
                .get("value")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            Output::ok(text)
        }
        Ok(reply) => Output::fail(
            reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("content command failed"),
        ),
        Err(error) => Output::fail(error),
    }
}

fn svc(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let value = match args {
        ["power", "stayon", "true"] => "7",
        ["power", "stayon", "false"] => "0",
        ["power", "stayon", "ac"] => "1",
        ["power", "stayon", "usb"] => "2",
        ["power", "stayon", "wireless"] => "4",
        ["wifi", "enable"] => {
            return service_command(shell, json!({"op": "shell_wifi", "enabled": true}))
        }
        ["wifi", "disable"] => {
            return service_command(shell, json!({"op": "shell_wifi", "enabled": false}))
        }
        _ => return unsupported("svc", args),
    };
    service_command(
        shell,
        json!({
            "op": "shell_settings", "verb": "put", "namespace": "global",
            "key": "stay_on_while_plugged_in", "value": value,
        }),
    )
}

fn wm(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let set_density = |shell: &Shell<'_>, density: u32| {
        shell.engine.set_density(&shell.session_id(), density)
    };
    let result = match args {
        ["size"] | ["size", "-d", "0"] | ["size", "--display", "0"] => shell.guest().map(|guest| {
            Output::ok(format!("Physical size: {}x{}\n", guest.natural.0, guest.natural.1))
        }),
        ["density"] | ["density", "-d", "0"] | ["density", "--display", "0"] => shell.guest().map(|guest| {
            let physical = shell.device.state().density_before(&guest.token);
            Output::ok(match physical {
                Some(physical) if physical != guest.density => {
                    format!("Physical density: {physical}\nOverride density: {}\n", guest.density)
                }
                _ => format!("Physical density: {}\n", guest.density),
            })
        }),
        ["density", "reset"] => shell.guest().and_then(|guest| {
            let physical = shell.device.state().density_before(&guest.token);
            match physical {
                Some(physical) => set_density(shell, physical).map(|()| Output::default()),
                None => Ok(Output::default()),
            }
        }),
        ["density", value] => match value.parse::<u32>() {
            Ok(density) => shell.guest().and_then(|guest| {
                set_density(shell, density)?;
                let mut state = shell.device.state();
                if state.density_before(&guest.token).is_none() {
                    state.density = Some((guest.token, guest.density));
                }
                Ok(Output::default())
            }),
            Err(_) => Err(format!("Error: bad number {value}")),
        },
        ["dismiss-keyguard"] => Ok(Output::default()),
        ["size", ..] => Err("acos: the display size is fixed when a session starts; use \
                             `acos_launch {display}`"
            .into()),
        ["get-ignore-orientation-request"]
        | ["get-ignore-orientation-request", "-d", "0"]
        | ["get-ignore-orientation-request", "--display", "0"] => {
            Ok(Output::ok("ignoreOrientationRequest false for displayId=0\n"))
        }
        ["set-ignore-orientation-request", value]
        | ["set-ignore-orientation-request", "-d", "0", value]
        | ["set-ignore-orientation-request", "--display", "0", value] => match *value {
            "false" | "0" => Ok(Output::default()),
            "true" | "1" => Err(
                "acos: ignore-orientation-request=true is not supported on this display".into(),
            ),
            _ => Err(format!("Error: bad boolean {value}")),
        },
        ["dismiss-keyguard"] => Ok(Output::default()),
        _ => return unsupported("wm", args),
    };
    result.into()
}

const ANIMATION_SCALES: [&str; 3] = [
    "animator_duration_scale",
    "window_animation_scale",
    "transition_animation_scale",
];

fn settings(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut filtered = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    while let Some(&arg) = iter.next() {
        if arg == "--user" {
            let _ = iter.next();
            continue;
        }
        filtered.push(arg);
    }
    let args: &[&str] = &filtered;
    let (verb, namespace, key, value) = match args {
        ["get", namespace, key] => ("get", *namespace, *key, None),
        ["put", namespace, key, value] => ("put", *namespace, *key, Some(*value)),
        ["delete", namespace, key] => ("delete", *namespace, *key, None),
        ["list", namespace] => ("list", *namespace, "", None),
        _ => return unsupported("settings", args),
    };
    if namespace == "global" && ANIMATION_SCALES.contains(&key) {
        return animation_scale(shell, value);
    }
    let id = shell.session_id();
    let result = (|| {
        let mut ask = |verb: &str, namespace: &str, key: &str, value: Option<&str>| {
            shell
                .engine
                .service_op(
                    &id,
                    json!({
                        "op": "shell_settings", "verb": verb, "namespace": namespace,
                        "key": key, "value": value,
                    }),
                )
                .map(|reply| reply["value"].as_str().map(str::to_string))
        };
        let answer = ask(verb, namespace, key, value)?;
        let rotation = (namespace, key, value) == ("system", "user_rotation", value)
            && ask("get", "system", "accelerometer_rotation", None)?.as_deref() != Some("1");
        match value.and_then(|value| value.parse::<u16>().ok()) {
            Some(quarter @ 0..=3) if rotation => {
                shell.engine.ctl(&id, "ui", "rotate", json!({"rotation": quarter * 90}))?;
            }
            _ => {}
        }
        Ok(answer)
    })();
    result
        .map(|answer| match (verb, answer) {
            ("get", answer) => Output::ok(format!("{}\n", answer.as_deref().unwrap_or("null"))),
            (_, answer) => Output::ok(answer.unwrap_or_default()),
        })
        .into()
}

/// The three animation scales. A Session has one switch for all of them, read
/// when its app process starts.
fn animation_scale(shell: &Shell<'_>, value: Option<&str>) -> Output {
    let live = shell.guest().ok().map(|guest| guest.animations);
    let Some(value) = value else {
        let current = live.or(shell.device.state().animations).unwrap_or("on");
        return Output::ok(if current == "off" { "0.0\n" } else { "1.0\n" });
    };
    let wanted = match value.parse::<f32>() {
        Ok(scale) if scale == 0.0 => "off",
        Ok(scale) if scale == 1.0 => "on",
        _ => return Output::fail("acos: an animation scale is 0 or 1 in an ACOS session"),
    };
    shell.device.state().animations = Some(wanted);
    let mut output = Output::default();
    if live.is_some_and(|live| live != wanted) {
        output.stderr = b"Warning: the running app keeps its animation scale; the new one \
                          applies at the next app start\n"
            .to_vec();
    }
    output
}


fn screencap(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let path = match args {
        ["-p"] => None,
        ["-p", path] => Some(*path),
        [path] if path.ends_with(".png") => Some(*path),
        _ => return Output::fail("acos: screencap supports `-p` and a `.png` path"),
    };
    let png = shell.engine.screenshot_png(&shell.session_id());
    match (png, path) {
        (Ok(png), None) => Output::ok(png),
        (Ok(png), Some(path)) => {
            files::write(shell, path, &png).map(|()| Output::default()).into()
        }
        (Err(error), _) => Output::fail(error),
    }
}

fn uiautomator(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let path = match args {
        ["dump"] | ["dump", "--compressed"] => "/sdcard/window_dump.xml",
        ["dump", path] | ["dump", "--compressed", path] => path,
        _ => return unsupported("uiautomator", args),
    };
    let dump = shell.engine.tree(&shell.session_id(), "fast", false);
    let (tree, rotation, package) = match dump {
        Ok(dump) => dump,
        Err(error) => return Output::fail(format!("ERROR: {error}")),
    };
    let xml = hierarchy_xml(&tree, rotation, &package);
    if path == "/dev/tty" {
        return Output::ok(format!("{xml}UI hierchary dumped to: /dev/tty\n"));
    }
    files::write(shell, path, xml.as_bytes())
        .map(|()| Output::ok(format!("UI hierchary dumped to: {path}\n")))
        .into()
}

/// The session's tree in `AccessibilityNodeInfoDumper`'s format.
fn hierarchy_xml(tree: &acos_protocol::ui::UiTree, rotation: u8, package: &str) -> String {
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>");
    let _ = write!(out, "<hierarchy rotation=\"{rotation}\">");
    for (index, node) in tree.nodes.iter().enumerate() {
        node_xml(&mut out, node, index, package);
    }
    out.push_str("</hierarchy>");
    out
}

fn node_xml(out: &mut String, node: &acos_protocol::ui::UiNode, index: usize, package: &str) {
    const CHECKABLE: &[&str] =
        &["CheckBox", "Switch", "RadioButton", "ToggleButton", "CheckedTextView"];
    let kind = node.class.rsplit('.').next().unwrap_or_default();
    let checkable = node.checked || CHECKABLE.iter().any(|name| kind.contains(name));
    let bounds = node.visible_bounds.unwrap_or(node.bounds);
    let package = if node.package.is_empty() { package } else { &node.package };
    let _ = write!(
        out,
        "<node index=\"{index}\" text=\"{}\" resource-id=\"{}\" class=\"{}\" package=\"{}\" \
         content-desc=\"{}\" checkable=\"{checkable}\" checked=\"{}\" clickable=\"{}\" \
         enabled=\"{}\" focusable=\"{}\" focused=\"{}\" scrollable=\"{}\" \
         long-clickable=\"false\" password=\"{}\" selected=\"{}\" \
         bounds=\"[{},{}][{},{}]\"",
        escape(&node.text),
        escape(&node.resource_id),
        escape(&node.class),
        escape(package),
        escape(&node.content_desc),
        node.checked,
        node.clickable,
        node.enabled,
        node.focused || node.clickable || kind.contains("EditText"),
        node.focused,
        node.scrollable,
        node.password,
        node.selected,
        bounds.left(),
        bounds.top(),
        bounds.right(),
        bounds.bottom(),
    );
    if node.children.is_empty() {
        out.push_str(" />");
        return;
    }
    out.push('>');
    for (index, child) in node.children.iter().enumerate() {
        node_xml(out, child, index, package);
    }
    out.push_str("</node>");
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#9;"),
            c if c.is_control() => out.push('.'),
            c => out.push(c),
        }
    }
    out
}

/// The parts of `dumpsys` that common tools parse, from the live session.
fn dumpsys(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    match args {
        ["deviceidle", rest @ ..] => deviceidle(shell, rest),
        ["user"] => Output::ok(dump_users()),
        ["package", name] => package::dump(shell, name),
        ["activity"] | ["activity", "activities" | "a" | "top" | "recents"] => {
            activity_stack(shell).map(|stack| Output::ok(dump_activities(&stack))).into()
        }
        ["activity", "--proto", "broadcasts"] => Output {
            stdout: broadcasts_proto(),
            code: 0,
            ..Output::default()
        },
        ["window"] | ["window", "windows" | "w" | "displays" | "d"] => shell
            .guest()
            .and_then(|guest| {
                activity_stack(shell).map(|stack| Output::ok(dump_window(&guest, &stack)))
            })
            .into(),
        _ => unsupported("dumpsys", args),
    }
}

/// `ActivityManagerServiceDumpBroadcastsProto`: field 3 repeated
/// `BroadcastQueueProto`, whose field 1 `queueName` is the modern queue.
fn broadcasts_proto() -> Vec<u8> {
    vec![0x1a, 0x08, 0x0a, 0x06, b'm', b'o', b'd', b'e', b'r', b'n']
}

/// `dumpsys user` in the format Bedstead parses: the single system user and
/// one full-system user type.
fn dump_users() -> String {
    "Users:\n  UserInfo{0:ACOS:4c13} serialNo=0\n    isPrimary=true\n    \
     isAdmin=true\n    isSuperAdmin=false\n    \
     Type: android.os.usertype.full.SYSTEM\n    State: RUNNING_UNLOCKED\n    \
     Has profile owner: false\n\n\
     User types (1 types):\n    \
     android.os.usertype.full.SYSTEM\n        \
     mName: android.os.usertype.full.SYSTEM\n        mBaseType: FULL|SYSTEM\n        \
     mEnabled: true\n        mMaxAllowed: -1\n        mMaxAllowedPerParent: -1\n\n"
        .to_string()
}

type Stack = Vec<(i64, Vec<String>)>;

/// Every task's live components, front task and top activity first.
fn activity_stack(shell: &Shell<'_>) -> Result<Stack, String> {
    let reply = shell
        .engine
        .service_op(&shell.session_id(), json!({"op": "activity_stack"}))?;
    let rows = |value: &Value| value.as_array().cloned().unwrap_or_default();
    Ok(rows(&reply["tasks"])
        .iter()
        .map(|task| {
            let activities = rows(&task["activities"])
                .iter()
                .filter_map(|pair| Some(am::component(pair[0].as_str()?, pair[1].as_str()?)))
                .collect();
            (task["id"].as_i64().unwrap_or(0), activities)
        })
        .collect())
}

fn dump_activities(stack: &Stack) -> String {
    let mut out = String::from(
        "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\n\
         Display #0 (activities from top to bottom):\n",
    );
    for (id, activities) in stack {
        let _ = writeln!(out, "  * Task{{0 #{id} type=standard}}");
        for (index, component) in activities.iter().enumerate() {
            let _ = writeln!(
                out,
                "    * Hist  #{}: ActivityRecord{{0 u0 {component} t{id}}}",
                activities.len() - 1 - index
            );
        }
    }
    if let Some((id, top)) = stack.first().and_then(|(id, all)| Some((id, all.first()?))) {
        let record = format!("ActivityRecord{{0 u0 {top} t{id}}}");
        let _ = writeln!(out, "  topResumedActivity={record}\n  ResumedActivity: {record}");
    }
    out
}

fn dump_window(guest: &GuestView, stack: &Stack) -> String {
    let (w, h) = guest.natural;
    let (cw, ch) = guest.display;
    let mut out = format!(
        "WINDOW MANAGER DISPLAY CONTENTS (dumpsys window displays)\n  \
         Display: mDisplayId=0\n    \
         init={w}x{h} {density}dpi cur={cw}x{ch} app={cw}x{ch}\n    \
         mCurrentRotation=ROTATION_{}\n",
        u16::from(guest.rotation) * 90,
        density = guest.density,
    );
    match stack.first().and_then(|(id, all)| Some((id, all.first()?))) {
        Some((id, top)) => {
            let _ = writeln!(
                out,
                "  mCurrentFocus=Window{{0 u0 {top}}}\n  \
                 mFocusedApp=ActivityRecord{{0 u0 {top} t{id}}}"
            );
        }
        None => out.push_str("  mCurrentFocus=null\n  mFocusedApp=null\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<Vec<String>> {
        parse(line)
            .expect("parses")
            .into_iter()
            .flat_map(|step| step.commands.into_iter().map(|command| command.words))
            .collect()
    }

    #[test]
    fn a_command_line_splits_like_sh() {
        assert_eq!(
            words(r#"am start -d 'a b;c' "x\"y" z\ w"#),
            [["am", "start", "-d", "a b;c", "x\"y", "z w"]]
        );
        let steps = parse("a && b || c; d | grep x 2>/dev/null").expect("parses");
        assert_eq!(
            steps.iter().map(|step| step.join).collect::<Vec<_>>(),
            [Join::Always, Join::And, Join::Or, Join::Always]
        );
        assert_eq!(steps[3].commands.len(), 2);
        assert!(steps[3].commands[1].quiet_stderr);
        assert_eq!(words("echo ''"), [["echo", ""]]);
    }

    #[test]
    fn a_line_that_needs_a_real_shell_is_refused() {
        for line in
            ["echo $HOME", "a & b", "cat < x", "a > /sdcard/x", "echo 'x", "a |", "`id`"]
        {
            assert!(parse(line).is_err(), "{line}");
        }
    }

    #[test]
    fn grep_filters_literal_lines_and_refuses_regular_expressions() {
        let run = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let output = grep(&args, b"mCurrentFocus=x\nmFocusedApp=y\nother\n");
            (String::from_utf8(output.stdout).expect("text"), output.code)
        };
        assert_eq!(
            run(&["-E", "mCurrentFocus|mFocusedApp"]),
            ("mCurrentFocus=x\nmFocusedApp=y\n".to_string(), 0)
        );
        assert_eq!(run(&["nothing"]), (String::new(), 1));
        assert_eq!(run(&["^other$"]), (String::new(), 2));
    }

    #[test]
    fn dumpsys_activity_broadcasts_proto_has_the_queue_field() {
        let bytes = broadcasts_proto();
        // field 3 (wire type 2) = 0x1a, length 8; queueName field 1 = 0x0a.
        assert_eq!(&bytes[..2], &[0x1a, 0x08]);
        assert_eq!(&bytes[2..4], &[0x0a, 0x06]);
        assert_eq!(&bytes[4..], b"modern");
    }

    #[test]
    fn keycodes_accept_names_and_numbers() {
        assert_eq!(keycode("KEYCODE_BACK"), Some(4));
        assert_eq!(keycode("66"), Some(66));
        assert_eq!(keycode("KEYCODE_NOPE"), None);
    }
}

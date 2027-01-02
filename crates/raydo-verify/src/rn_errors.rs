//! METRO4: React Native dev-loop errors as data.
//!
//! React Native reports a JS error through a handful of exact shapes (all from
//! `react-native@0.81.4`, `ReactAndroid/src/main/java/com/facebook/react`):
//!
//! - `DevSupportManagerBase.logJSException`: tag `ReactNative`,
//!   `Exception in native call from JS` + a `JavascriptException` whose message
//!   is `JSStackTrace.format`: `<message>, stack:\n<fn>@<line>:<col>\n...`
//!   (`fn@N.js:line:col` for a RAM bundle).
//! - `ExceptionsManagerModule.reportException` (soft): the same format on tag
//!   `ReactNative` without the exception wrapper.
//! - `console.error` / LogBox: tag `ReactNativeJS`, an `Error.stack`-style text
//!   (`TypeError: msg\n    at fn (url:line:col)` / Hermes `fn@url:line:col`),
//!   with React's `This error is located at:` component stack.
//! - The bundle fetch (`DevSupportManagerBase.fetchSplitBundleAndCreateBundleLoader`
//!   / `BundleDownloader`): `Unable to download JS bundle` + a
//!   `DebugServerException`. Either Metro answered with a build error (its JSON
//!   names `filename:lineNumber:column`, so it is a **source-level**
//!   `SyntaxError`/`TransformError`) or it never answered (`Could not connect to
//!   development server.` / `catalyst_reload_error` + `Caused by:
//!   java.net.ConnectException ... ECONNREFUSED`), which is `bundle_unreachable`.
//! - A structured redbox payload (`{message, stack:[{file, lineNumber, column,
//!   methodName}], name, componentStack, id}`) printed as JSON.
//! - **Dev builds, an uncaught or `console.error`-ed `Error` object.** In
//!   `__DEV__`, `ExceptionsManager.reportException` never calls the native
//!   `ExceptionsManager`: it hands the error to LogBox and to
//!   `console.error(e)`, whose polyfill (`@react-native/js-polyfills/console.js`
//!   `formatError`) prints `[Name: message]` on `E ReactNativeJS`, or
//!   `{ [Name: message] componentStack: ..., isComponentError: true }` when the
//!   error has enumerable properties (render errors). No stack is logged: the
//!   symbolicated frames exist only in the LogBox dialog ([`parse_logbox`]).
//!
//! The parser is pure, runs only over log records an agent or verdict asks
//! about, and returns nothing for an app that never logged on a React Native
//! tag — a non-RN or release app pays nothing and is never labelled.

use std::sync::OnceLock;

use raydo_protocol::rn::{BundleUnreachable, JsError, JsFrame, RnDevState};
use raydo_protocol::ui::{UiNode, UiTree};
use regex::Regex;

use crate::backend::LogRecord;
use raydo_protocol::LogLevel;

/// The most log lines one record keeps as `log_tail`.
const LOG_TAIL_LINES: usize = 40;

/// The catalyst_reload_error string (`res/devsupport/values/strings.xml`).
const CATALYST_RELOAD_ERROR: &str = "Failed to load bundle. Try restarting the bundler";

/// Parse a run's (or a slice's) log records into the dev-loop state: the
/// **last** JS error and the **last** bundle-fetch failure.
#[must_use]
pub fn parse_logs(records: &[LogRecord]) -> RnDevState {
    parse_logs_ordered(records).0
}

/// [`parse_logs`] plus which of the two came **last** (`true` = the bundle
/// failure is the most recent dev-loop event).
#[must_use]
pub fn parse_logs_ordered(records: &[LogRecord]) -> (RnDevState, bool) {
    let parsed = parse_logs_located(records);
    (parsed.state, parsed.unreachable_last)
}

/// The dev-loop state of a slice of log records, with where its error is.
#[derive(Debug, Default)]
pub struct ParsedLogs {
    /// The last JS error and the last bundle-fetch failure.
    pub state: RnDevState,
    /// The bundle failure is the most recent dev-loop event.
    pub unreachable_last: bool,
    /// Index (in the parsed slice) of the first record of `state.js_error`: which
    /// occurrence of the error this is.
    pub js_error_at: Option<usize>,
    /// Index of the **last** record of the latest dev-loop event, of either
    /// kind: the event is only known, as what it is, once all of its records are.
    latest_at: Option<usize>,
    /// The screen about to be merged may have been sampled before the latest
    /// logged event ([`ParsedLogs::screen_sampled_after`]).
    screen_may_be_older: bool,
    /// [`merge_screen`] found the screen and such a newer log event disagreeing
    /// about which came last: only a later screen read can say, and nothing may
    /// pass on this slice.
    pub order_unknown: bool,
}

impl ParsedLogs {
    /// The screen about to be merged was sampled when only the first `seen`
    /// records of the parsed slice had been fetched. An event with any record
    /// after them may be newer than the screen, so the screen cannot supersede
    /// it.
    pub fn screen_sampled_after(&mut self, seen: usize) {
        self.screen_may_be_older = self.latest_at.is_some_and(|at| at >= seen);
    }
}

/// [`parse_logs_ordered`] plus the record the latest JS error starts at.
#[must_use]
pub fn parse_logs_located(records: &[LogRecord]) -> ParsedLogs {
    let mut parsed = ParsedLogs::default();
    for block in blocks(records) {
        match classify(&block) {
            Some(Event::Js(error)) => {
                parsed.state.js_error = Some(error);
                parsed.js_error_at = Some(block.first);
                parsed.latest_at = Some(block.last);
                parsed.unreachable_last = false;
            }
            Some(Event::Unreachable(failure)) => {
                parsed.state.bundle_unreachable = Some(failure);
                parsed.latest_at = Some(block.last);
                parsed.unreachable_last = true;
            }
            None => {}
        }
    }
    parsed
}

/// The Metro port `error` may be symbolicated against.
///
/// The error comes from the guest's own log, so it never authorizes a host
/// request by itself: the port is one the host named for the session
/// (`configured`: `debug_http_host`) or opened to it (`opened`: the `hostport`
/// opt-ins). A frame's bundle URL only **selects** among those, from the error's
/// own frames (a later log line naming another server has no say). A frame that
/// still needs mapping and names no server may use the configured port only: an
/// opened port does not say which Metro served that bundle. `Err` says why no
/// request may be made.
pub fn authorized_metro_port(
    error: &JsError,
    configured: Option<u16>,
    opened: &[u16],
) -> Result<u16, String> {
    let mut named: Option<u16> = None;
    for frame in error.frames.iter().filter(|frame| frame.line.is_some()) {
        let Some(url) = frame.file.as_deref().filter(|file| file.contains("://")) else {
            continue;
        };
        let port = loopback_port(url).ok_or_else(|| {
            "metro not asked: a frame's bundle URL is not a dev server on localhost".to_string()
        })?;
        if named.replace(port).is_some_and(|other| other != port) {
            return Err("metro not asked: the frames name different dev-server ports".to_string());
        }
    }
    // A frame that still needs mapping and says nothing about its server.
    let unnamed = error.frames.iter().any(|frame| {
        frame.line.is_some()
            && !is_source_frame(frame)
            && !frame.file.as_deref().is_some_and(|file| file.contains("://"))
    });
    match named {
        Some(port) if configured != Some(port) && !opened.contains(&port) => Err(format!(
            "metro not asked: port {port} is not this session's dev server (open it with `raydo_net {{action: hostport, port: {port}}}`)"
        )),
        // one request goes to one port, so it must be right for every frame
        Some(port) if unnamed && configured != Some(port) => Err(format!(
            "metro not asked: some frames name no dev server, and port {port} is not the session's configured `debug_http_host`"
        )),
        Some(port) => Ok(port),
        None => configured.ok_or_else(|| {
            "metro not asked: the frames name no dev server and the session has no configured `debug_http_host`"
                .to_string()
        }),
    }
}

/// `http://localhost:8081/index.bundle` -> `8081`: only plain HTTP on the
/// loopback names a session's dev server.
fn loopback_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = authority.rsplit_once(':')?;
    matches!(host, "localhost" | "127.0.0.1")
        .then(|| port.parse().ok())
        .flatten()
}

/// Whether the assertion's verdict depends on symbolication, so a wait has to
/// map the latest error before it judges it.
#[must_use]
pub fn needs_mapping(assertion: &raydo_protocol::scenario::JsErrorAssertion) -> bool {
    assertion.file.is_some() || assertion.symbolicated.is_some()
}

/// Whether an `assert_js_error` wait can stop on this slice. `state` is the one
/// the step would judge: already symbolicated when [`needs_mapping`].
///
/// It stops when the whole assertion holds (the same [`check`] the step
/// applies), or on a bundle failure for a JS-error assertion (a distinct
/// terminal verdict). `none: true` and `bundle_unreachable: true` wait until
/// they hold. Anything else keeps waiting: a later error may satisfy it.
#[must_use]
pub fn wait_settled(
    assertion: &raydo_protocol::scenario::JsErrorAssertion,
    state: &RnDevState,
    unreachable_last: bool,
) -> bool {
    match check(assertion, state, unreachable_last) {
        JsCheck::Pass(_) => true,
        JsCheck::Unreachable(_) => {
            assertion.none != Some(true) && assertion.bundle_unreachable != Some(true)
        }
        JsCheck::Fail(_) => false,
    }
}

/// The outcome of an `assert_js_error` check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsCheck {
    /// The assertion holds.
    Pass(String),
    /// A JS-error constraint did not hold (`ASSERTION_FAILED`).
    Fail(String),
    /// The bundle never loaded, so there is no JS error to judge (`BUNDLE_UNREACHABLE`).
    Unreachable(String),
}

/// Judge `assertion` against the dev-loop state in scope.
///
/// `unreachable_last` says whether the bundle failure is more recent than the
/// JS error (a JS error from before a failed reload is not "on screen").
#[must_use]
pub fn check(
    assertion: &raydo_protocol::scenario::JsErrorAssertion,
    state: &RnDevState,
    unreachable_last: bool,
) -> JsCheck {
    if assertion.none == Some(true) {
        return match (&state.js_error, &state.bundle_unreachable) {
            (None, None) => JsCheck::Pass("no JS error and no bundle failure in scope".to_string()),
            (_, Some(failure)) if unreachable_last || state.js_error.is_none() => JsCheck::Unreachable(format!(
                "the bundle could not be fetched ({}); the app shows the bundle error, not a cleared screen",
                failure.error
            )),
            (Some(error), _) => JsCheck::Fail(format!(
                "a JS error is still reported: {}: {}",
                error.name, error.message
            )),
            (None, Some(_)) => unreachable!("covered above"),
        };
    }
    if assertion.bundle_unreachable == Some(true) {
        return match &state.bundle_unreachable {
            Some(failure) if unreachable_last || state.js_error.is_none() => JsCheck::Pass(format!(
                "bundle unreachable: {} ({})",
                failure.url.as_deref().unwrap_or("<no url>"),
                failure.error
            )),
            Some(_) => JsCheck::Fail(
                "the bundle failure is older than the latest JS error (the bundle loaded and then threw)".to_string(),
            ),
            None => JsCheck::Fail("no bundle-fetch failure was reported".to_string()),
        };
    }
    if let Some(failure) = &state.bundle_unreachable {
        if unreachable_last || state.js_error.is_none() {
            return JsCheck::Unreachable(format!(
                "no JS ran: the bundle could not be fetched from {} ({})",
                failure.url.as_deref().unwrap_or("the dev server"),
                failure.error
            ));
        }
    }
    let Some(error) = &state.js_error else {
        return JsCheck::Fail("no JS error was reported in scope".to_string());
    };
    let mut problems = Vec::new();
    if let Some(name) = &assertion.name {
        if &error.name != name {
            problems.push(format!("name is `{}`, expected `{name}`", error.name));
        }
    }
    if let Some(message) = &assertion.message {
        if !error.message.contains(message.as_str()) {
            problems.push(format!(
                "message `{}` does not contain `{message}`",
                error.message
            ));
        }
    }
    if let Some(file) = &assertion.file {
        let hit = error.frames.iter().any(|frame| {
            frame
                .file
                .as_deref()
                .is_some_and(|f| f.ends_with(file.as_str()))
                && assertion.line.is_none_or(|line| frame.line == Some(line))
        });
        if !hit {
            let seen: Vec<String> = error
                .frames
                .iter()
                .map(|frame| {
                    format!(
                        "{}:{}",
                        frame.file.as_deref().unwrap_or("?"),
                        frame.line.map_or("?".to_string(), |l| l.to_string())
                    )
                })
                .collect();
            problems.push(format!(
                "no frame at `{file}{}` (frames: [{}]{})",
                assertion.line.map(|l| format!(":{l}")).unwrap_or_default(),
                seen.join(", "),
                if error.symbolicated {
                    String::new()
                } else {
                    format!(
                        "; not symbolicated: {}",
                        error.symbolication_reason.as_deref().unwrap_or("unknown")
                    )
                }
            ));
        }
    }
    if let Some(symbolicated) = assertion.symbolicated {
        if error.symbolicated != symbolicated {
            problems.push(format!(
                "symbolicated is {}, expected {symbolicated} ({})",
                error.symbolicated,
                error.symbolication_reason.as_deref().unwrap_or("")
            ));
        }
    }
    if problems.is_empty() {
        JsCheck::Pass(format!("{}: {}", error.name, error.message))
    } else {
        JsCheck::Fail(problems.join("; "))
    }
}

/// One UI node as the redbox parser needs it: `(resource_id, text)`, in tree order.
pub type UiText<'a> = (&'a str, &'a str);

/// The redbox's own view ids (`res/devsupport/layout/redbox_*.xml`).
fn has_id(resource_id: &str, id: &str) -> bool {
    resource_id == id || resource_id.ends_with(&format!(":id/{id}")) || resource_id.ends_with(&format!("/{id}"))
}

/// Parse the redbox dialog itself from the UI tree, in tree order.
///
/// Only React Native's `RedBoxContentView` counts: it is recognised by its own
/// view ids (`rn_redbox_stack`, `catalyst_redbox_title`,
/// `rn_redbox_dismiss_button` + `rn_redbox_reload_button`), never by labels —
/// an app screen with an "Error: ..." text and its own Dismiss/Reload buttons
/// is not a redbox. The title is `catalyst_redbox_title`; every frame is an
/// `rn_frame_method` row followed by its `rn_frame_file` row
/// (`StackTraceHelper.formatFrameSource`: `file[:line[:column]]`).
#[must_use]
pub fn parse_ui(nodes: &[UiText<'_>]) -> RnDevState {
    let mut state = RnDevState::default();
    let any = |id: &str| nodes.iter().any(|(rid, _)| has_id(rid, id));
    let redbox = any("rn_redbox_stack")
        || any("catalyst_redbox_title")
        || (any("rn_redbox_dismiss_button") && any("rn_redbox_reload_button"));
    if !redbox {
        return state;
    }
    let texts: Vec<String> = nodes
        .iter()
        .map(|(_, text)| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .collect();
    let own_title = nodes
        .iter()
        .find(|(rid, _)| has_id(rid, "catalyst_redbox_title"))
        .map(|(_, text)| text.trim().to_string());
    // The redbox's own title says what it is. A JS exception (`TypeError: ...`)
    // ran in a loaded bundle, whatever its message says; otherwise the texts are
    // read for the native loader's own diagnosis. Another text that merely looks
    // like an error never outranks that diagnosis.
    if !own_title.as_deref().is_some_and(is_js_title) {
        if let Some(error) = unreachable_from_text(&texts.join("\n")) {
            state.bundle_unreachable = Some(error);
            return state;
        }
    }
    let title = own_title
        .or_else(|| texts.iter().find(|text| split_name(text).is_some()).cloned());
    let Some(title) = title else {
        return state;
    };
    let first_line = title.lines().next().unwrap_or("").trim().to_string();
    let (name, message) = split_name(&first_line).unwrap_or(("Error".to_string(), first_line));
    let mut frames = Vec::new();
    let mut pending_fn: Option<String> = None;
    for (rid, text) in nodes {
        if has_id(rid, "rn_frame_method") {
            pending_fn = Some(text.trim().to_string()).filter(|t| !t.is_empty());
        } else if has_id(rid, "rn_frame_file") {
            let mut parts: Vec<&str> = text.trim().rsplitn(3, ':').collect();
            parts.reverse();
            let (file, line, column) = match parts.as_slice() {
                [file, line, col] if line.parse::<u32>().is_ok() => {
                    (file.to_string(), line.parse().ok(), col.parse().ok())
                }
                [file, line] if line.parse::<u32>().is_ok() => (file.to_string(), line.parse().ok(), None),
                _ => (text.trim().to_string(), None, None),
            };
            frames.push(JsFrame {
                file: Some(file).filter(|f| !f.is_empty()),
                line,
                column,
                function: pending_fn.take(),
            });
        }
    }
    let symbolicated = frames_are_source(&frames);
    state.js_error = Some(JsError {
        name,
        message,
        frames,
        component_stack: None,
        kind: "fatal".to_string(),
        source: "ui".to_string(),
        log_tail: texts.into_iter().take(LOG_TAIL_LINES).collect(),
        symbolicated,
        symbolication_reason: (!symbolicated).then(|| "not symbolicated yet".to_string()),
    });
    state
}

/// Add what the screen shows to the dev-loop state read from the log: React
/// Native's native redbox ([`parse_ui`]) and its LogBox dialog
/// ([`parse_logbox`]). `true`: the screen added something.
///
/// The log stays primary. The native redbox fills only what the log did not
/// say, except that a bundle-failure redbox on screen is the latest event. The
/// LogBox dialog adds frames and the error's kind to the logged error **with the
/// same message**; it never replaces a different one, and adds nothing when
/// `history` holds that message more than once: the dialog does not say which
/// occurrence it shows (LogBox keeps its selection, and folds a repeat into the
/// earlier entry with the earlier stack). With no logged
/// error in scope, the dialog on screen is the error, and its name (which
/// LogBox does not show) is taken from a line of `history` with the same
/// message, logged after the last bundle failure there, or left empty.
///
/// A JS error on screen with no loader redbox supersedes a logged bundle failure
/// and every error logged before it, but only when the screen was sampled after
/// that failure was logged ([`ParsedLogs::screen_sampled_after`]). A loader
/// redbox on screen likewise outranks a logged JS error. When the screen may
/// predate the log event it disagrees with, [`ParsedLogs::order_unknown`] is
/// set: `unreachable_last` then proves nothing either way.
pub fn merge_screen(parsed: &mut ParsedLogs, tree: &UiTree, history: &[LogRecord]) -> bool {
    let nodes: Vec<UiText<'_>> = tree
        .all_nodes()
        .into_iter()
        .filter(|node| node.visible)
        .map(|node| (node.resource_id.as_str(), node.text.as_str()))
        .collect();
    let redbox = parse_ui(&nodes);
    let dialog = parse_logbox(tree);
    let mut added = false;
    // A JS error on screen and no loader redbox: JavaScript ran after the
    // logged bundle failure, so that failure is history. So is a logged error
    // older than it, even with the same message: its frames may be from the
    // bundle before the reload.
    if parsed.unreachable_last
        && redbox.bundle_unreachable.is_none()
        && (dialog.is_some() || redbox.js_error.is_some())
    {
        if parsed.screen_may_be_older {
            parsed.order_unknown = true;
        } else {
            parsed.state.js_error = None;
            parsed.js_error_at = None;
            parsed.unreachable_last = false;
            added = true;
        }
    }
    if parsed.state.js_error.is_none() && redbox.js_error.is_some() {
        parsed.state.js_error = redbox.js_error;
        added = true;
    }
    // A loader redbox on screen is the current state: it outranks an older
    // logged JS error even before the loader's own line arrives. A logged
    // failure that is already the latest event keeps its fuller record.
    if let Some(shown) = redbox.bundle_unreachable {
        // the same doubt the other way round: a JS error logged since the screen
        // was sampled may mean this loader redbox is already gone
        if parsed.screen_may_be_older && !parsed.unreachable_last && parsed.js_error_at.is_some() {
            parsed.order_unknown = true;
        }
        if parsed.state.bundle_unreachable.is_none() || !parsed.unreachable_last {
            parsed.state.bundle_unreachable = Some(shown);
            parsed.unreachable_last = true;
            added = true;
        }
    }
    let Some(mut dialog) = dialog else {
        return added;
    };
    match parsed.state.js_error.as_mut() {
        Some(logged) => {
            if !same_error(logged, &dialog) {
                return added;
            }
            let occurrences = blocks(history)
                .iter()
                .filter(|block| {
                    matches!(classify(block), Some(Event::Js(other)) if same_error(&other, &dialog))
                })
                .count();
            if occurrences > 1 {
                if logged.frames.is_empty() {
                    logged.symbolication_reason = Some(format!(
                        "LogBox shows this message but it was logged {occurrences} times: its frames may be an earlier occurrence's"
                    ));
                }
                return added;
            }
            if logged.frames.is_empty() {
                logged.frames = dialog.frames;
                logged.symbolicated = dialog.symbolicated;
                logged.symbolication_reason = dialog.symbolication_reason;
            }
            // `console.error` and an uncaught throw log the same line; only
            // the dialog says which one this was.
            if dialog.kind != "soft" {
                logged.kind = dialog.kind;
            }
        }
        None => {
            // an error logged before a bundle failure is not the one a dialog
            // shows after it, even with the same message
            let since = blocks(history)
                .iter()
                .rfind(|block| matches!(classify(block), Some(Event::Unreachable(_))))
                .map_or(0, |failure| failure.last + 1);
            if let Some(name) = history[since..]
                .iter()
                .rev()
                .filter(|record| record.level == LogLevel::Error && record.tag == JS_TAG)
                .filter_map(|record| console_error_object(&record.message))
                .find(|logged| same_error(logged, &dialog))
                .map(|logged| logged.name)
            {
                dialog.name = name;
            }
            parsed.state.js_error = Some(dialog);
        }
    }
    true
}

/// Whether a logged error and the one LogBox shows are the same: the same
/// message (LogBox may cut a long one, or keep the `Name:` prefix). A Metro
/// transform error's dialog shows only the part after the file name, which the
/// logged message contains.
fn same_error(logged: &JsError, dialog: &JsError) -> bool {
    let shown = dialog.message.as_str();
    let shown = shown
        .strip_prefix(&format!("{}: ", logged.name))
        .unwrap_or(shown);
    if shown.is_empty() || logged.message.is_empty() {
        return false;
    }
    if let Some(cut) = shown.strip_suffix(LOGBOX_SEE_MORE) {
        let cut = cut.trim_end();
        return !cut.is_empty() && logged.message.starts_with(cut);
    }
    shown == logged.message || (dialog.kind == "transform" && logged.message.contains(shown))
}

/// The tag React Native's JS `console` writes to.
const JS_TAG: &str = "ReactNativeJS";

/// The root views LogBox's surface is made of (legacy and New Architecture).
const RN_ROOT_CLASSES: [&str; 2] = [
    "com.facebook.react.ReactRootView",
    "com.facebook.react.runtime.ReactSurfaceView",
];

const LOGBOX_SEE_MORE: &str = "... See More";
const LOGBOX_NOT_SYMBOLICATED: &str = "This call stack is not symbolicated.";

/// Parse React Native's LogBox error dialog (`Libraries/LogBox/UI`, RN 0.81).
///
/// LogBox is drawn by JS, so its views carry no resource ids. It is recognised
/// by structure no app screen has: `LogBoxDialog` is its own dialog window
/// (`TYPE_APPLICATION`) whose `android:id/content` holds a React Native root
/// view **directly** (an app's `<Modal>` holds a `DialogRootViewGroup`, and its
/// screens live in the activity window). Inside that root the inspector's texts
/// come in a fixed order: the header (`Log N of M` / `Failed to compile`), the
/// title, the message; and its footer closes it. Text alone never counts. A
/// `Console Warning` dialog is not a JS error.
#[must_use]
pub fn parse_logbox(tree: &UiTree) -> Option<JsError> {
    tree.all_nodes()
        .into_iter()
        .filter(|node| {
            node.visible
                && node.window_type == "TYPE_APPLICATION"
                && node.resource_id == "android:id/content"
        })
        .flat_map(|content| content.children.iter())
        .filter(|root| root.visible && RN_ROOT_CLASSES.contains(&root.class.as_str()))
        .find_map(logbox_inspector)
}

/// The inspector under one LogBox root view.
fn logbox_inspector(root: &UiNode) -> Option<JsError> {
    fn collect<'a>(node: &'a UiNode, out: &mut Vec<&'a str>) {
        let text = node.text.trim();
        if node.visible && !text.is_empty() {
            out.push(text);
        }
        for child in &node.children {
            collect(child, out);
        }
    }
    let mut texts = Vec::new();
    collect(root, &mut texts);
    let [header, title, message, rest @ ..] = texts.as_slice() else {
        return None;
    };
    static COUNTER: OnceLock<Regex> = OnceLock::new();
    let syntax = *header == "Failed to compile";
    if !syntax && !re(&COUNTER, r"^Log \d+ of \d+$").is_match(header) {
        return None;
    }
    let kind = match (syntax, *title) {
        (true, "Syntax Error" | "Metro Error") => "transform",
        // a Metro error LogBox files as `fatal`: numbered and dismissible
        (false, "Metro Error") => "transform",
        (false, "Uncaught Error" | "Render Error") => "fatal",
        (false, "Console Error") => "soft",
        _ => return None,
    };
    let footer = if syntax {
        rest.contains(&"This error cannot be dismissed.")
    } else {
        rest.ends_with(&["Dismiss", "Minimize"])
    };
    if !footer {
        return None;
    }
    let message = strip_engine(message.lines().next().unwrap_or("").trim());
    // A render error's title does not say whether a boundary caught it.
    let (name, message) = match split_name(&message) {
        Some((name, stripped)) if message.starts_with(&format!("{name}: ")) => (name, stripped),
        _ => (
            if syntax {
                "SyntaxError".to_string()
            } else {
                String::new()
            },
            message,
        ),
    };
    let not_symbolicated = rest
        .iter()
        .any(|text| text.starts_with(LOGBOX_NOT_SYMBOLICATED));
    let frames = if not_symbolicated {
        Vec::new()
    } else {
        logbox_frames(rest)
    };
    let symbolicated = frames_are_source(&frames);
    let reason = if symbolicated {
        "react native logbox"
    } else if not_symbolicated {
        "LogBox has not symbolicated the call stack"
    } else if frames.is_empty() {
        "the LogBox dialog shows no source frame"
    } else {
        "the LogBox dialog shows bundle positions"
    };
    Some(JsError {
        name,
        message,
        frames,
        component_stack: None,
        kind: kind.to_string(),
        source: "ui".to_string(),
        log_tail: texts
            .iter()
            .take(LOG_TAIL_LINES)
            .map(|text| (*text).to_string())
            .collect(),
        symbolicated,
        symbolication_reason: Some(reason.to_string()),
    })
}

/// The frames of the dialog's `Call Stack` section (method, then
/// `File.js:line[:column]`), or the `Source` code frame's `File.js (line:column)`
/// when there is no call stack. LogBox prints columns 1-based; [`JsFrame`] keeps
/// React Native's 0-based ones.
fn logbox_frames(texts: &[&str]) -> Vec<JsFrame> {
    static STACK: OnceLock<Regex> = OnceLock::new();
    static CODE: OnceLock<Regex> = OnceLock::new();
    static FOOTER: OnceLock<Regex> = OnceLock::new();
    let frame = |captures: regex::Captures<'_>, function: Option<String>| JsFrame {
        file: Some(captures["file"].to_string()),
        line: captures["line"].parse().ok(),
        column: captures
            .name("col")
            .and_then(|col| col.as_str().parse::<u32>().ok())
            .map(|col| col.saturating_sub(1)),
        function,
    };
    let footer = re(
        &FOOTER,
        r"^(?:See (?:all )?\d+ (?:more|collapsed) frames?|Collapse (?:all )?\d+ frames?|Showing all frames|No frames to show|Dismiss)$",
    );
    if let Some(start) = texts.iter().position(|text| *text == "Call Stack") {
        let location = re(&STACK, r"^(?P<file>[^:()]+):(?P<line>\d+)(?::(?P<col>\d+))?$");
        let mut frames = Vec::new();
        let mut function: Option<&str> = None;
        for text in texts[start + 1..]
            .iter()
            .take_while(|text| !footer.is_match(text))
        {
            match location.captures(text) {
                Some(captures) => {
                    frames.push(frame(captures, function.take().map(str::to_string)));
                }
                None => function = Some(text),
            }
        }
        return frames;
    }
    let Some(start) = texts
        .iter()
        .position(|text| *text == "Source" || *text == "Sources")
    else {
        return Vec::new();
    };
    let location = re(&CODE, r"^(?P<file>[^:()]+) \((?P<line>\d+):(?P<col>\d+)\)$");
    texts[start + 1..]
        .iter()
        .find_map(|text| location.captures(text))
        .map(|captures| vec![frame(captures, None)])
        .unwrap_or_default()
}

/// The line `console.error` prints for an `Error` object: `[Name: message]`, or
/// `{ [Name: message] key: value, ... }` when it has enumerable properties. Two
/// things React Native itself adds are read too: React DevTools appends a fake
/// `Stack` error to `console.error` calls made inside components, and a thrown
/// non-`Error` value becomes a `SyntheticError`, printed as
/// `{ [value] name: '' }`.
///
/// The message is printed unescaped, so `[A: x], [B: y]` (two values) cannot be
/// told from one error whose message holds brackets, and neither can be
/// dropped: a record that **starts** with a printed error is an error, with a
/// best-effort name and message. An error quoted inside other text, an array
/// (`[ ... ]`) or a plain object holding an error does not start with one.
fn console_error_object(text: &str) -> Option<JsError> {
    let record = without_devtools_stack(text);
    let (name, message, component_stack) = whole_error_object(record)
        .or_else(|| leading_error(record).map(|(name, message)| (name, message, None)))?;
    Some(stackless_error(text, name, message, component_stack))
}

/// The record without the fake `Stack` error React DevTools appends to it.
fn without_devtools_stack(text: &str) -> &str {
    static DEVTOOLS_STACK: OnceLock<Regex> = OnceLock::new();
    let record = text.trim_end();
    let appended = re(
        &DEVTOOLS_STACK,
        r"(?s), \{ \[Stack(?::[^\]]*)?\]\s+name: 'Stack'.*\}$",
    );
    appended
        .find(record)
        .map_or(record, |found| &record[..found.start()])
}

fn stackless_error(
    text: &str,
    name: String,
    message: String,
    component_stack: Option<String>,
) -> JsError {
    JsError {
        name,
        message,
        frames: Vec::new(),
        component_stack,
        kind: "soft".to_string(),
        source: "log".to_string(),
        log_tail: tail(text),
        symbolicated: false,
        symbolication_reason: Some("React Native logged the error without a stack".to_string()),
    }
}

/// The last resort for an `E ReactNativeJS` record that opens like a printed
/// error but whose name no other parser knows (`error.name` is free text: `A`,
/// `Failure`): it counts, with a best-effort name and message, so `none: true`
/// cannot pass over it. The name must touch the bracket and be followed by
/// `: `. A name that is more than a dotted identifier (spaces, punctuation)
/// counts only when the record also closes like one object. The console's own
/// `[Function: name]` is not an error.
fn unrecognized_error_record(text: &str) -> Option<JsError> {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let record = without_devtools_stack(text);
    let c = re(
        &HEAD,
        r#"^(?:\{ )?\[(?P<name>[^\s\[\]'"][^\[\]\n]*?): (?P<msg>[^\n]*)"#,
    )
    .captures(record)?;
    let name = &c["name"];
    let identifier = !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_alphanumeric() || "_$.".contains(c));
    if name == "Function" || (!identifier && !record.ends_with([']', '}'])) {
        return None;
    }
    // `{ [A: x] code: 1 }`: where the properties start, the message ends before
    let object = object_parts(record).filter(|(_, properties)| properties.is_some());
    let head_message = object.and_then(|(head, _)| head.strip_prefix(name)?.strip_prefix(": "));
    let message = strip_engine(match head_message {
        Some(message) => message.lines().next().unwrap_or("").trim(),
        None => c["msg"].trim_end_matches([']', '}', ' ']),
    });
    let component_stack = record
        .starts_with('{')
        .then(|| inspected_component_stack(record))
        .flatten();
    Some(stackless_error(text, name.to_string(), message, component_stack))
}

/// The bracketed head of a record that is one printed object, and its
/// enumerable properties: `[head]`, or `{ [head] key: value }`.
fn object_parts(record: &str) -> Option<(&str, Option<&str>)> {
    static PROPERTY: OnceLock<Regex> = OnceLock::new();
    let Some(rest) = record.strip_prefix("{ [") else {
        return Some((record.strip_prefix('[')?.strip_suffix(']')?, None));
    };
    let rest = rest.strip_suffix('}')?;
    let separator = re(&PROPERTY, r"\]\s+(?:[A-Za-z_$][\w$]*|'[^'\n]*'): ").find(rest)?;
    Some((&rest[..separator.start()], Some(&rest[separator.start() + 1..])))
}

/// `(name, message, component stack)` of a record that is one error object.
fn whole_error_object(record: &str) -> Option<(String, String, Option<String>)> {
    static UNNAMED: OnceLock<Regex> = OnceLock::new();
    let (head, properties) = object_parts(record)?;
    let unnamed = properties.is_some_and(|properties| {
        re(&UNNAMED, r"(?:^|,)\s*name: ''\s*(?:,|$)").is_match(properties)
    });
    let (name, message) = match split_name(head) {
        Some(named) => named,
        None if unnamed => (
            String::new(),
            head.lines().next().unwrap_or("").trim().to_string(),
        ),
        None => return None,
    };
    Some((name, message, properties.and_then(inspected_component_stack)))
}

/// The `Name: message` a record starts with when it opens like a printed error
/// but is not one as a whole (more text after it, or no readable properties).
fn leading_error(record: &str) -> Option<(String, String)> {
    let rest = record
        .strip_prefix("{ [")
        .or_else(|| record.strip_prefix('['))?;
    let first = rest.lines().next()?.trim_end_matches([']', '}', ' ']);
    split_name(first)
}

/// `componentStack: '\n    in App ...'` as the console's inspector prints it (a
/// quoted, escaped string).
fn inspected_component_stack(properties: &str) -> Option<String> {
    let start = properties.find("componentStack: '")? + "componentStack: '".len();
    let body = &properties[start..];
    let body = &body[..body.find('\'')?];
    let lines: Vec<&str> = body
        .split("\\n")
        .map(str::trim)
        .filter(|line| line.starts_with("in ") || line.starts_with("at "))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A redbox title that names a thrown JS error. The dev loader's own
/// `DebugServerException` is the fetch failing, not app JS.
fn is_js_title(title: &str) -> bool {
    split_name(title.lines().next().unwrap_or("").trim())
        .is_some_and(|(name, _)| name != "DebugServerException")
}

/// One message (or a run of continuation lines on the same tag).
struct Block {
    /// Index of its first record.
    first: usize,
    /// Index of its last record.
    last: usize,
    tag: String,
    level: LogLevel,
    text: String,
}

enum Event {
    Js(JsError),
    Unreachable(BundleUnreachable),
}

fn is_rn_tag(tag: &str) -> bool {
    tag.starts_with("ReactNative") || tag == "AndroidRuntime" || tag.starts_with("unknown:")
}

/// Group records into messages: a record that is a continuation of the
/// previous one (same tag, starts with whitespace / `at ` / `Caused by:` / a
/// `fn@line:col` frame) is joined to it, so a logcat that split a throwable
/// across records parses like one that did not.
fn blocks(records: &[LogRecord]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if !is_rn_tag(&record.tag) {
            continue;
        }
        // A new JS error header always starts a block, even indented: it must
        // never be glued onto the previous (say, Info) message and dropped
        // with it. Indented frames below it still attach to it.
        let header = split_name(record.message.lines().next().unwrap_or("").trim()).is_some();
        let continuation = !header && out.last().is_some_and(|last: &Block| {
            last.tag == record.tag
                && last.level == record.level
                && (record.message.starts_with(char::is_whitespace)
                    || record.message.starts_with("Caused by:")
                    || record.message.starts_with("at ")
                    || frame_line(&record.message).is_some()
                    || record.message.starts_with("This error is located at")
                    || (last.text.ends_with(", stack:")))
        });
        if continuation {
            if let Some(last) = out.last_mut() {
                last.text.push('\n');
                last.text.push_str(&record.message);
                last.last = index;
                continue;
            }
        }
        out.push(Block {
            first: index,
            last: index,
            tag: record.tag.clone(),
            level: record.level,
            text: record.message.clone(),
        });
    }
    out
}

fn classify(block: &Block) -> Option<Event> {
    if !matches!(block.level, LogLevel::Error) {
        return None;
    }
    let text = block.text.as_str();
    if block.tag == "AndroidRuntime" && !text.contains("JavascriptException") {
        return None;
    }
    // `bundle_unreachable` is the **native** loader's diagnosis (DevSupport,
    // BundleDownloader, CatalystInstance on `ReactNative*` native tags). A JS
    // exception whose message happens to say "Unable to load script" is a JS
    // error, not a missing bundle.
    let js_exception = block.tag.starts_with("ReactNativeJS")
        || text.contains("JavascriptException")
        || text.contains(", stack:");
    if !js_exception {
        // A Metro build error quotes the failing source, which may hold the
        // loader's wording: its own source location decides first.
        if let Some(error) = transform_error(text) {
            return Some(Event::Js(error));
        }
        if let Some(failure) = unreachable_from_text(text) {
            return Some(Event::Unreachable(failure));
        }
    }
    if block.tag == JS_TAG {
        if let Some(error) = console_error_object(text) {
            return Some(Event::Js(error));
        }
    }
    if let Some(error) = transform_error(text) {
        return Some(Event::Js(error));
    }
    if let Some(error) = json_payload(text) {
        return Some(Event::Js(error));
    }
    if let Some(error) = js_stack_trace_format(text) {
        return Some(Event::Js(error));
    }
    if block.tag.starts_with("ReactNativeJS") {
        if let Some(error) = error_stack_text(text) {
            return Some(Event::Js(error));
        }
    }
    if block.tag == JS_TAG {
        if let Some(error) = unrecognized_error_record(text) {
            return Some(Event::Js(error));
        }
    }
    None
}

fn tail(text: &str) -> Vec<String> {
    text.lines()
        .take(LOG_TAIL_LINES)
        .map(str::to_string)
        .collect()
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

static URL: OnceLock<Regex> = OnceLock::new();
static CAUSE: OnceLock<Regex> = OnceLock::new();
static ERRNO: OnceLock<Regex> = OnceLock::new();
static FRAME_AT: OnceLock<Regex> = OnceLock::new();
static FRAME_AT_BARE: OnceLock<Regex> = OnceLock::new();
static FRAME_AT_SIGN: OnceLock<Regex> = OnceLock::new();
static NAME: OnceLock<Regex> = OnceLock::new();
static TRANSFORM_AT: OnceLock<Regex> = OnceLock::new();
static ENGINE_SUFFIX: OnceLock<Regex> = OnceLock::new();

/// `bundle_unreachable`: RN never got a bundle (no answer from Metro).
fn unreachable_from_text(text: &str) -> Option<BundleUnreachable> {
    let unreachable = text.contains("Could not connect to development server")
        || text.contains("Unable to load script")
        || text.contains(CATALYST_RELOAD_ERROR)
        || text.contains("catalyst_reload_error")
        || (text.contains("Unable to download JS bundle")
            && (text.contains("ConnectException")
                || text.contains("ECONNREFUSED")
                || text.contains("UnknownHostException")
                || text.contains("SocketTimeoutException")));
    if !unreachable {
        return None;
    }
    let url = re(&URL, r#"https?://[^\s"'<>]+"#)
        .find_iter(text)
        .map(|m| m.as_str().trim_end_matches(['.', ',', ')']).to_string())
        .find(|url| url.contains(".bundle") || url.contains("/status"))
        .or_else(|| {
            re(&URL, r#"https?://[^\s"'<>]+"#)
                .find(text)
                .map(|m| m.as_str().trim_end_matches(['.', ',', ')']).to_string())
        });
    let errno = re(&ERRNO, r"(E[A-Z]{3,}[A-Z]*) \(([^)]*)\)")
        .captures_iter(text)
        .last()
        .map(|c| format!("{} ({})", &c[1], &c[2]));
    let cause = re(&CAUSE, r"(?m)^\s*Caused by: [\w.$]+(?:: (.*))?$")
        .captures_iter(text)
        .last()
        .and_then(|c| c.get(1).map(|m| m.as_str().trim().to_string()))
        .filter(|cause| !cause.is_empty());
    let error = errno
        .or(cause)
        .or_else(|| {
            text.lines()
                .find(|line| {
                    line.contains("Could not connect")
                        || line.contains("Unable to load script")
                        || line.contains("Failed to load bundle")
                })
                .map(|line| line.trim().to_string())
        })
        .unwrap_or_else(|| "the bundle could not be fetched".to_string());
    Some(BundleUnreachable {
        url,
        error,
        log_tail: tail(text),
    })
}

/// A Metro build error the app received (`DebugServerException.parse`: the
/// message ends with `\n  at <file>:<line>:<column>`): already source-level.
fn transform_error(text: &str) -> Option<JsError> {
    if !text.contains("DebugServerException") && !text.contains("Unable to download JS bundle") {
        return None;
    }
    let start = text
        .find("DebugServerException: ")
        .map(|i| i + "DebugServerException: ".len())
        .unwrap_or(0);
    let body = &text[start..];
    let captures = re(&TRANSFORM_AT, r"(?m)^\s+at ([^\s:]+):(\d+):(\d+)\s*$").captures(body)?;
    let first = body.lines().next().unwrap_or("").trim();
    let (name, message) =
        split_name(first).unwrap_or(("SyntaxError".to_string(), first.to_string()));
    let frame = JsFrame {
        file: Some(captures[1].to_string()),
        line: captures[2].parse().ok(),
        column: captures[3].parse().ok(),
        function: None,
    };
    Some(JsError {
        name,
        message,
        frames: vec![frame],
        component_stack: None,
        kind: "transform".to_string(),
        source: "log".to_string(),
        log_tail: tail(text),
        symbolicated: true,
        symbolication_reason: Some("metro transform error".to_string()),
    })
}

/// A structured redbox payload printed as JSON.
fn json_payload(text: &str) -> Option<JsError> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let message = value.get("message")?.as_str()?;
    let stack = value.get("stack")?.as_array()?;
    let frames: Vec<JsFrame> = stack
        .iter()
        .map(|frame| JsFrame {
            file: frame
                .get("file")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            line: frame
                .get("lineNumber")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            column: frame
                .get("column")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            function: frame
                .get("methodName")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        })
        .collect();
    let (name, message) = match value.get("name").and_then(|v| v.as_str()) {
        Some(name) => (
            name.to_string(),
            strip_engine(
                message
                    .strip_prefix(&format!("{name}: "))
                    .unwrap_or(message),
            ),
        ),
        None => split_name(message).unwrap_or(("Error".to_string(), strip_engine(message))),
    };
    let fatal = value
        .get("isFatal")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    Some(unsymbolicated(JsError {
        name,
        message,
        frames,
        component_stack: value
            .get("componentStack")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        kind: if fatal { "fatal" } else { "soft" }.to_string(),
        source: "log".to_string(),
        log_tail: tail(text),
        symbolicated: false,
        symbolication_reason: None,
    }))
}

/// `JSStackTrace.format`: `<message>, stack:\n<fn>@[<N.js>:]<line>[:<col>]`.
fn js_stack_trace_format(text: &str) -> Option<JsError> {
    let marker = stack_delimiter(text)?;
    let head = &text[..marker];
    let fatal = text.contains("JavascriptException");
    let message_start = head
        .rfind("JavascriptException: ")
        .map(|i| i + "JavascriptException: ".len())
        .or_else(|| head.rfind('\n').map(|i| i + 1))
        .unwrap_or(0);
    let raw = head[message_start..].trim();
    let mut frames = Vec::new();
    for line in text[marker + ", stack:".len()..].lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match frame_line(line) {
            Some(frame) => frames.push(frame),
            None => break,
        }
    }
    let (name, message) = split_name(raw).unwrap_or(("Error".to_string(), strip_engine(raw)));
    Some(unsymbolicated(JsError {
        name,
        message,
        frames,
        component_stack: component_stack(text),
        kind: if fatal { "fatal" } else { "soft" }.to_string(),
        source: "log".to_string(),
        log_tail: tail(text),
        symbolicated: false,
        symbolication_reason: None,
    }))
}

/// Where `, stack:` introduces the frames: the first one that ends its line and
/// is followed by a frame (or by nothing). The message before it may hold the
/// same words. Without such a one, the first occurrence.
fn stack_delimiter(text: &str) -> Option<usize> {
    const DELIMITER: &str = ", stack:";
    text.match_indices(DELIMITER)
        .map(|(at, _)| at)
        .find(|at| {
            let rest = &text[at + DELIMITER.len()..];
            let (same_line, below) = rest.split_once('\n').unwrap_or((rest, ""));
            same_line.trim().is_empty()
                && below
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .is_none_or(|line| frame_line(line).is_some())
        })
        .or_else(|| text.find(DELIMITER))
}

/// An `Error.stack`-style text on `ReactNativeJS` (`console.error`, LogBox).
fn error_stack_text(text: &str) -> Option<JsError> {
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    let (name, message) = split_name(first)?;
    let mut frames = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("This error is located at") {
            break;
        }
        if let Some(frame) = frame_line(trimmed) {
            frames.push(frame);
        }
    }
    Some(unsymbolicated(JsError {
        name,
        message,
        frames,
        component_stack: component_stack(text),
        kind: "soft".to_string(),
        source: "log".to_string(),
        log_tail: tail(text),
        symbolicated: false,
        symbolication_reason: None,
    }))
}

/// One frame line in any of the shapes RN / Hermes / V8 print.
fn frame_line(line: &str) -> Option<JsFrame> {
    let line = line.trim();
    let location = |loc: &str| -> Option<(Option<String>, u32, Option<u32>)> {
        // `address at <url>:<line>:<col>` is Hermes' bytecode form.
        let loc = loc.strip_prefix("address at ").unwrap_or(loc);
        let mut parts = loc.rsplitn(3, ':');
        let last = parts.next()?;
        let middle = parts.next();
        let rest = parts.next();
        match (middle, rest) {
            (Some(line), Some(file)) => Some((
                Some(file.to_string()),
                line.parse().ok()?,
                Some(last.parse().ok()?),
            )),
            (Some(line), None) => Some((None, line.parse().ok()?, last.parse().ok())),
            _ => None,
        }
    };
    if let Some(c) = re(&FRAME_AT, r"^at (?P<fn>.+?) \((?P<loc>.+)\)$").captures(line) {
        let (file, l, col) = location(&c["loc"])?;
        return Some(JsFrame {
            file,
            line: Some(l),
            column: col,
            function: Some(c["fn"].to_string()),
        });
    }
    if let Some(c) = re(&FRAME_AT_BARE, r"^at (?P<loc>\S+:\d+:\d+)$").captures(line) {
        let (file, l, col) = location(&c["loc"])?;
        return Some(JsFrame {
            file,
            line: Some(l),
            column: col,
            function: None,
        });
    }
    if let Some(c) = re(
        &FRAME_AT_SIGN,
        r"^(?P<fn>[^@\s]*)@(?P<loc>\S*?-?\d+(?::\d+)?)$",
    )
    .captures(line)
    {
        let loc = &c["loc"];
        let function = Some(c["fn"].to_string()).filter(|f| !f.is_empty());
        // `fn@-1` / `fn@12:34` (JSStackTrace.format: no file) / `fn@1.js:12:34` / `fn@url:12:34`
        let mut parts: Vec<&str> = loc.rsplitn(3, ':').collect();
        parts.reverse();
        let (file, line_no, column) = match parts.as_slice() {
            [line] => (None, line.parse::<i64>().ok()?, None),
            [a, b] if a.ends_with(".js") => (Some(a.to_string()), b.parse::<i64>().ok()?, None),
            [line, col] => (None, line.parse::<i64>().ok()?, col.parse::<u32>().ok()),
            [file, line, col] => (
                Some(file.to_string()),
                line.parse::<i64>().ok()?,
                col.parse::<u32>().ok(),
            ),
            _ => return None,
        };
        return Some(JsFrame {
            file,
            line: u32::try_from(line_no).ok(),
            column,
            function,
        });
    }
    None
}

fn component_stack(text: &str) -> Option<String> {
    let start = text.find("This error is located at:")?;
    let body: Vec<&str> = text[start + "This error is located at:".len()..]
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("in ") || line.starts_with("at "))
        .collect();
    (!body.is_empty()).then(|| body.join("\n"))
}

/// `TypeError: msg` -> (`TypeError`, `msg`), with RN's engine suffix stripped.
fn split_name(text: &str) -> Option<(String, String)> {
    let c = re(&NAME, r"^(?P<name>[A-Za-z_$][\w$]*(?:Error|Exception)|Error|Invariant Violation)(?:: (?P<msg>[\s\S]*))?$")
        .captures(text)?;
    let name = c["name"].to_string();
    let message = c.name("msg").map(|m| m.as_str()).unwrap_or("");
    Some((
        name,
        strip_engine(message.lines().next().unwrap_or("").trim()),
    ))
}

fn strip_engine(message: &str) -> String {
    re(&ENGINE_SUFFIX, r", js engine: \w+$")
        .replace(message.trim(), "")
        .to_string()
}

/// `JSStackTrace.kt`'s generated frame ids — a RAM-bundle module (`1.js`), a
/// segment (`seg-1.js`) or a RAM segment module (`seg-1_2.js`). They name a
/// position in *generated* code, never a source file an agent can edit.
#[must_use]
pub fn is_generated_frame_id(file: &str) -> bool {
    static GENERATED: OnceLock<Regex> = OnceLock::new();
    re(&GENERATED, r"^(?:seg-\d+(?:_\d+)?|\d+)\.js$").is_match(file)
}

/// A frame is a **source** position when it has a line and its file is a real
/// source path: not a bundle URL, not a generated frame id.
#[must_use]
pub fn is_source_frame(frame: &JsFrame) -> bool {
    frame.line.is_some()
        && frame.file.as_deref().is_some_and(|file| {
            !file.is_empty()
                && !file.contains(".bundle")
                && !is_http_url(file)
                && !is_generated_frame_id(file)
        })
}

/// An `http://` / `https://` URL — not a source file such as `httpClient.ts`.
fn is_http_url(file: &str) -> bool {
    file.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn frames_are_source(frames: &[JsFrame]) -> bool {
    !frames.is_empty() && frames.iter().all(is_source_frame)
}

fn unsymbolicated(mut error: JsError) -> JsError {
    error.symbolicated = frames_are_source(&error.frames);
    error.symbolication_reason = Some(if error.symbolicated {
        "already source positions".to_string()
    } else if error.frames.is_empty() {
        "no frames".to_string()
    } else {
        "not symbolicated: no Metro host or source map configured".to_string()
    });
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_protocol::frame::FrameMeta;
    use raydo_protocol::ui::Bounds;

    fn rec(seq: u64, level: LogLevel, tag: &str, message: &str) -> LogRecord {
        LogRecord {
            seq,
            timestamp_ms: seq,
            level,
            tag: tag.to_string(),
            message: message.to_string(),
        }
    }

    #[test]
    fn fatal_type_error_from_javascript_exception() {
        let logs = vec![
            rec(1, LogLevel::Info, "ActivityManager", "Start proc"),
            rec(
                2,
                LogLevel::Error,
                "ReactNative",
                "Exception in native call from JS\ncom.facebook.react.common.JavascriptException: TypeError: undefined is not a function, js engine: hermes, stack:\nonPress@1:483920\nanonymous@1:120\n_performTransitionSideEffects@-1\n\tat com.facebook.react.modules.core.ExceptionsManagerModule.reportException(ExceptionsManagerModule.kt:52)",
            ),
        ];
        let state = parse_logs(&logs);
        let error = state.js_error.expect("js error");
        assert_eq!(error.name, "TypeError");
        assert_eq!(error.message, "undefined is not a function");
        assert_eq!(error.kind, "fatal");
        assert_eq!(error.frames.len(), 3);
        assert_eq!(error.frames[0].function.as_deref(), Some("onPress"));
        assert_eq!(error.frames[0].line, Some(1));
        assert_eq!(error.frames[0].column, Some(483920));
        assert_eq!(error.frames[2].line, None, "-1 is RN's 'no line'");
        assert!(!error.symbolicated);
        assert!(state.bundle_unreachable.is_none());
    }

    #[test]
    fn split_records_parse_like_one_throwable() {
        let logs = vec![
            rec(
                1,
                LogLevel::Error,
                "ReactNative",
                "TypeError: Cannot read property 'x' of undefined, stack:",
            ),
            rec(
                2,
                LogLevel::Error,
                "ReactNative",
                "render@http://localhost:8081/index.bundle?platform=android&dev=true:1234:56",
            ),
            rec(
                3,
                LogLevel::Error,
                "ReactNative",
                "App@http://localhost:8081/index.bundle?platform=android&dev=true:1300:7",
            ),
        ];
        let error = parse_logs(&logs).js_error.expect("js error");
        assert_eq!(error.kind, "soft");
        assert_eq!(error.frames.len(), 2);
        assert_eq!(
            error.frames[0].file.as_deref(),
            Some("http://localhost:8081/index.bundle?platform=android&dev=true")
        );
        assert_eq!(error.frames[0].line, Some(1234));
        assert_eq!(error.frames[0].column, Some(56));
    }

    #[test]
    fn console_error_with_component_stack() {
        let logs = vec![rec(
            1,
            LogLevel::Error,
            "ReactNativeJS",
            "ReferenceError: Property 'missing' doesn't exist\n    at Counter (http://localhost:8081/index.bundle?platform=android:2000:12)\n    at anonymous (address at http://localhost:8081/index.bundle?platform=android:1:900)\n\nThis error is located at:\n    in Counter\n    in RCTView (created by View)\n    in App",
        )];
        let error = parse_logs(&logs).js_error.expect("js error");
        assert_eq!(error.name, "ReferenceError");
        assert_eq!(error.message, "Property 'missing' doesn't exist");
        assert_eq!(error.frames.len(), 2);
        assert_eq!(error.frames[0].function.as_deref(), Some("Counter"));
        assert_eq!(error.frames[1].line, Some(1));
        assert_eq!(error.frames[1].column, Some(900));
        assert_eq!(
            error.component_stack.as_deref(),
            Some("in Counter\nin RCTView (created by View)\nin App")
        );
    }

    #[test]
    fn metro_syntax_error_is_a_source_level_js_error_not_unreachable() {
        let logs = vec![rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Unable to download JS bundle\ncom.facebook.react.common.DebugServerException: SyntaxError: /tmp/project/App.js: Unexpected token (26:4)\n\n  24 |   return (\n> 26 |     <<View>\n  at App.js:26:4\n\tat com.facebook.react.devsupport.BundleDownloader.processBundleResult(BundleDownloader.kt:250)",
        )];
        let state = parse_logs(&logs);
        assert!(state.bundle_unreachable.is_none());
        let error = state.js_error.expect("transform error");
        assert_eq!(error.name, "SyntaxError");
        assert!(
            error.message.contains("Unexpected token"),
            "{}",
            error.message
        );
        assert_eq!(error.kind, "transform");
        assert_eq!(error.frames[0].file.as_deref(), Some("App.js"));
        assert_eq!(error.frames[0].line, Some(26));
        assert_eq!(error.frames[0].column, Some(4));
        assert!(error.symbolicated);
    }

    #[test]
    fn connection_refused_is_bundle_unreachable_with_url_and_errno() {
        let logs = vec![rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Unable to download JS bundle\ncom.facebook.react.common.DebugServerException: Could not connect to development server.\n\nTry the following to fix the issue:\n\u{2022} Ensure that Metro is running\nURL: http://localhost:8081/index.bundle?platform=android&dev=true&minify=false&app=rnhello\n\tat com.facebook.react.common.DebugServerException.makeGeneric(DebugServerException.kt:70)\nCaused by: java.net.ConnectException: Failed to connect to localhost/127.0.0.1:8081\nCaused by: java.net.ConnectException: failed to connect to localhost/127.0.0.1 (port 8081) after 5000ms: isConnected failed: ECONNREFUSED (Connection refused)",
        )];
        let state = parse_logs(&logs);
        assert!(
            state.js_error.is_none(),
            "an unreachable bundle is not a JS error"
        );
        let failure = state.bundle_unreachable.expect("unreachable");
        assert_eq!(
            failure.url.as_deref(),
            Some("http://localhost:8081/index.bundle?platform=android&dev=true&minify=false&app=rnhello")
        );
        assert_eq!(failure.error, "ECONNREFUSED (Connection refused)");
    }

    #[test]
    fn catalyst_reload_error_and_unable_to_load_script_are_unreachable() {
        for text in [
            "Exception in native call\njava.lang.RuntimeException: Failed to load bundle. Try restarting the bundler or reconnecting your device.\nCaused by: java.net.SocketTimeoutException: timeout",
            "Exception in native call\njava.lang.RuntimeException: Unable to load script. Make sure you're either running Metro (run 'npx react-native start') or that your bundle 'index.android.bundle' is packaged correctly for release.",
        ] {
            let state = parse_logs(&[rec(1, LogLevel::Error, "ReactNative", text)]);
            assert!(state.bundle_unreachable.is_some(), "{text}");
            assert!(state.js_error.is_none());
        }
    }

    #[test]
    fn json_redbox_payload() {
        let logs = vec![rec(
            1,
            LogLevel::Error,
            "ReactNativeJS",
            r#"redbox {"message":"TypeError: x is not a function","name":"TypeError","componentStack":"\n    in App","id":3,"isFatal":true,"stack":[{"file":"http://localhost:8081/index.bundle?platform=android","lineNumber":10,"column":4,"methodName":"onPress"}]}"#,
        )];
        let error = parse_logs(&logs).js_error.expect("json");
        assert_eq!(error.name, "TypeError");
        assert_eq!(error.message, "x is not a function");
        assert_eq!(error.component_stack.as_deref(), Some("in App"));
        assert_eq!(error.frames[0].function.as_deref(), Some("onPress"));
        assert_eq!(error.frames[0].line, Some(10));
    }

    #[test]
    fn a_non_rn_app_and_warnings_yield_nothing() {
        let logs = vec![
            rec(
                1,
                LogLevel::Error,
                "MyApp",
                "TypeError: nope, stack:\nf@1:2",
            ),
            rec(2, LogLevel::Warn, "ReactNativeJS", "Error: just a warning"),
            rec(
                3,
                LogLevel::Error,
                "AndroidRuntime",
                "FATAL EXCEPTION: main\njava.lang.IllegalStateException: boom",
            ),
        ];
        assert!(parse_logs(&logs).is_empty());
    }

    /// The guest's log never authorizes a host request: only a configured or
    /// opened port is asked, and the error's own frames select it.
    #[test]
    fn only_a_session_authorized_port_is_symbolicated_against() {
        let error = |files: &[Option<&str>]| {
            let mut error = parse_logs(&[rec(
                1,
                LogLevel::Error,
                "ReactNative",
                "Error: x, stack:\nf@http://localhost:19000/index.bundle?platform=android:1:2",
            )])
            .js_error
            .expect("an error");
            error.frames = files
                .iter()
                .map(|file| JsFrame {
                    file: file.map(str::to_string),
                    line: Some(1),
                    column: Some(2),
                    function: None,
                })
                .collect();
            error
        };
        let a = "http://localhost:8081/index.bundle?platform=android";
        let on_a = error(&[Some(a)]);
        assert_eq!(authorized_metro_port(&on_a, Some(8081), &[]), Ok(8081));
        assert_eq!(authorized_metro_port(&on_a, None, &[19000, 8081]), Ok(8081));
        // nothing configured, or only another port: no request
        for (configured, opened) in [(None, vec![]), (Some(19000), vec![3000])] {
            let refused = authorized_metro_port(&on_a, configured, &opened).unwrap_err();
            assert!(refused.contains("port 8081 is not this session's dev server"), "{refused}");
        }
        // another origin, whatever is open
        for file in [
            "http://evil.example:8081/index.bundle",
            "http://10.0.2.2:8081/index.bundle",
            "http://localhost.evil.example:8081/index.bundle",
            "http://localhost:8081@evil.example/index.bundle",
            "https://localhost:8081/index.bundle",
            "http://localhost/index.bundle",
        ] {
            let refused = authorized_metro_port(&error(&[Some(file)]), Some(8081), &[8081]);
            assert!(refused.unwrap_err().contains("not a dev server on localhost"), "{file}");
        }
        let two = error(&[Some(a), Some("http://localhost:3000/index.bundle")]);
        assert!(authorized_metro_port(&two, Some(8081), &[3000]).is_err());
        // no server named: only the configured port, never an opened one
        let bare = error(&[None, Some("index.bundle")]);
        assert_eq!(authorized_metro_port(&bare, Some(8081), &[3000]), Ok(8081));
        for opened in [vec![], vec![3000], vec![3000, 8081]] {
            let refused = authorized_metro_port(&bare, None, &opened).unwrap_err();
            assert!(refused.contains("no configured `debug_http_host`"), "{refused}");
        }
        // named and unnamed together: the named port must be the configured one
        let mixed = error(&[Some(a), Some("index.bundle")]);
        assert_eq!(authorized_metro_port(&mixed, Some(8081), &[]), Ok(8081));
        for configured in [None, Some(3000)] {
            let refused = authorized_metro_port(&mixed, configured, &[8081]).unwrap_err();
            assert!(refused.contains("some frames name no dev server"), "{refused}");
        }
        // a frame that is already a source position needs no server
        let with_source = error(&[Some(a), Some("App.js")]);
        assert_eq!(authorized_metro_port(&with_source, None, &[8081]), Ok(8081));
    }

    /// Some other widget's error-shaped text is not the redbox's title.
    #[test]
    fn an_unrelated_error_text_does_not_hide_a_loader_failure() {
        let p = "dev.raydo.app:id/";
        let stack = format!("{p}rn_redbox_stack");
        let state = parse_ui(&[
            ("dev.raydo.app:id/banner", "TypeError: previous request failed"),
            (stack.as_str(), ""),
            ("", "Could not connect to development server."),
        ]);
        assert!(state.js_error.is_none(), "{:?}", state.js_error);
        assert!(state.bundle_unreachable.is_some());
        // the redbox's own JS title still wins over words in its message
        let title = format!("{p}catalyst_redbox_title");
        let state = parse_ui(&[(title.as_str(), "TypeError: Unable to load script from cache")]);
        assert!(state.bundle_unreachable.is_none());
        assert_eq!(state.js_error.expect("a JS error").name, "TypeError");
    }

    #[test]
    fn the_last_error_wins() {
        let logs = vec![
            rec(
                1,
                LogLevel::Error,
                "ReactNative",
                "Error: first, stack:\na@1:1",
            ),
            rec(2, LogLevel::Info, "ReactNativeJS", "Running \"rnhello\""),
            rec(
                3,
                LogLevel::Error,
                "ReactNative",
                "RangeError: second, stack:\nb@1:2",
            ),
        ];
        let error = parse_logs(&logs).js_error.unwrap();
        assert_eq!(error.name, "RangeError");
        assert_eq!(error.message, "second");
    }

    #[test]
    fn redbox_ui_requires_the_redbox_views() {
        let p = "dev.acos.fixtures.rnhello:id/";
        let ids: Vec<(String, &str)> = vec![
            (format!("{p}catalyst_redbox_title"), "TypeError: undefined is not a function"),
            (format!("{p}rn_frame_method"), "onPress"),
            (format!("{p}rn_frame_file"), "App.js:26:4"),
            (format!("{p}rn_frame_method"), "dispatch"),
            (format!("{p}rn_frame_file"), "index.bundle:1:900"),
            (format!("{p}rn_redbox_dismiss_button"), "Dismiss"),
            (format!("{p}rn_redbox_reload_button"), "Reload"),
        ];
        let nodes: Vec<UiText<'_>> = ids.iter().map(|(rid, text)| (rid.as_str(), *text)).collect();
        let error = parse_ui(&nodes).js_error.expect("ui error");
        assert_eq!(error.source, "ui");
        assert_eq!(error.name, "TypeError");
        assert_eq!(error.frames.len(), 2);
        assert_eq!(error.frames[0].function.as_deref(), Some("onPress"));
        assert_eq!(error.frames[0].file.as_deref(), Some("App.js"));
        assert_eq!(error.frames[0].line, Some(26));
        assert!(!error.symbolicated, "a bundle frame is not a source position");

        let unreachable = parse_ui(&[
            ("android:id/rn_redbox_stack", ""),
            ("", "Could not connect to development server."),
        ]);
        assert!(unreachable.bundle_unreachable.is_some());
    }

    #[test]
    fn an_app_screen_with_error_text_and_dismiss_reload_buttons_is_not_a_redbox() {
        let nodes: Vec<UiText<'_>> = vec![
            ("com.example:id/title", "TypeError: could not save your draft"),
            ("com.example:id/dismiss", "Dismiss"),
            ("com.example:id/reload", "Reload"),
            ("com.example:id/msg", "Could not connect to development server"),
        ];
        assert!(parse_ui(&nodes).is_empty());
        assert!(parse_ui(&[("", "Hello Raydo")]).is_empty());
    }

    #[test]
    fn an_indented_error_after_an_info_line_is_its_own_block() {
        let logs = vec![
            rec(1, LogLevel::Info, "ReactNativeJS", "Running \"rnhello\""),
            rec(2, LogLevel::Error, "ReactNativeJS", "  TypeError: boom"),
            rec(3, LogLevel::Error, "ReactNativeJS", "    at onPress (http://localhost:8081/index.bundle?platform=android:10:2)"),
        ];
        let error = parse_logs(&logs).js_error.expect("the error is not swallowed by the Info block");
        assert_eq!(error.name, "TypeError");
        assert_eq!(error.frames.len(), 1, "the indented frame still attaches to its error");
    }

    #[test]
    fn a_js_exception_saying_unable_to_load_script_is_a_js_error() {
        let js = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNativeJS",
            "TypeError: Unable to load script from cache\n    at load (http://localhost:8081/index.bundle?platform=android:5:1)",
        )]);
        assert!(js.bundle_unreachable.is_none());
        assert_eq!(js.js_error.unwrap().name, "TypeError");
        let wrapped = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Exception in native call from JS\ncom.facebook.react.common.JavascriptException: Error: Unable to load script, stack:\nf@1:2",
        )]);
        assert!(wrapped.bundle_unreachable.is_none());
        assert!(wrapped.js_error.is_some());
        // the native loader's own diagnosis stays bundle_unreachable
        let native = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "java.lang.RuntimeException: Unable to load script. Make sure you're either running Metro or that your bundle is packaged correctly.",
        )]);
        assert!(native.bundle_unreachable.is_some());
        assert!(native.js_error.is_none());
    }

    #[test]
    fn a_js_redbox_title_outranks_the_loader_wording() {
        let redbox = |title: &str| {
            parse_ui(&[
                ("a:id/catalyst_redbox_title", title),
                ("a:id/rn_frame_method", "load"),
                ("a:id/rn_frame_file", "App.js:5:1"),
            ])
        };
        let js = redbox("TypeError: Unable to load script from cache");
        assert!(js.bundle_unreachable.is_none(), "{js:?}");
        assert_eq!(js.js_error.unwrap().name, "TypeError");
        for loader in [
            "Unable to load script. Make sure you're either running Metro or that your bundle is packaged correctly.",
            "DebugServerException: Could not connect to development server.",
            "Could not connect to development server.",
        ] {
            let state = redbox(loader);
            assert!(state.bundle_unreachable.is_some(), "{loader}");
            assert!(state.js_error.is_none(), "{loader}");
        }
    }

    #[test]
    fn only_a_real_http_url_is_not_a_source_file() {
        let frame = |file: &str| JsFrame {
            file: Some(file.into()),
            line: Some(18),
            column: Some(1),
            function: None,
        };
        for file in ["httpClient.ts", "http.js", "src/httpsAgent.js", "https/index.ts"] {
            assert!(is_source_frame(&frame(file)), "{file}");
        }
        for file in ["http://localhost:8081/App.js", "https://example.invalid/x.js", "HTTP://h/x.js"] {
            assert!(!is_source_frame(&frame(file)), "{file}");
        }
    }

    #[test]
    fn the_parsed_error_names_the_record_it_starts_at() {
        let logs = vec![
            rec(10, LogLevel::Error, "ReactNative", "Error: one, stack:\nf@1:2"),
            rec(11, LogLevel::Info, "ActivityManager", "noise"),
            rec(12, LogLevel::Error, "ReactNative", "Error: two, stack:"),
            rec(13, LogLevel::Error, "ReactNative", "f@1:3"),
        ];
        let parsed = parse_logs_located(&logs);
        assert_eq!(parsed.state.js_error.unwrap().message, "two");
        assert_eq!(parsed.js_error_at, Some(2));
        assert_eq!(parse_logs_located(&[]).js_error_at, None);
    }

    #[test]
    fn generated_frame_ids_are_not_source_files() {
        for id in ["1.js", "123.js", "seg-1.js", "seg-1_2.js"] {
            assert!(is_generated_frame_id(id), "{id}");
        }
        for file in ["App.js", "src/1.js", "seg-a.js", "index.js"] {
            assert!(!is_generated_frame_id(file), "{file}");
        }
        let error = parse_logs(&[rec(1, LogLevel::Error, "ReactNative", "Error: x, stack:\nf@1.js:10:2\ng@seg-1_2.js:3:4")])
            .js_error
            .unwrap();
        assert_eq!(error.frames[0].file.as_deref(), Some("1.js"));
        assert!(!error.symbolicated, "generated ids are not source positions");
    }

    /// `{key: value, ...}` (flat flow mapping) -> the assertion.
    fn assertion(flow: &str) -> raydo_protocol::scenario::JsErrorAssertion {
        let mut map = serde_json::Map::new();
        for pair in flow.trim_matches(|c| c == '{' || c == '}').split(", ") {
            let (key, value) = pair.split_once(": ").expect("key: value");
            let value = match value {
                "true" => serde_json::Value::Bool(true),
                "false" => serde_json::Value::Bool(false),
                v => v
                    .parse::<u64>()
                    .map_or_else(|_| serde_json::json!(v), |n| serde_json::json!(n)),
            };
            map.insert(key.to_string(), value);
        }
        serde_json::from_value(serde_json::Value::Object(map)).expect("assertion")
    }

    fn state_with_error() -> RnDevState {
        parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Unable to download JS bundle\ncom.facebook.react.common.DebugServerException: SyntaxError: /p/App.js: Unexpected token (26:4)\n  at App.js:26:4",
        )])
    }

    #[test]
    fn assert_js_error_positive_and_negative() {
        let state = state_with_error();
        let ok = assertion("{name: SyntaxError, message: Unexpected token, file: App.js, line: 26, symbolicated: true}");
        assert!(matches!(check(&ok, &state, false), JsCheck::Pass(_)));
        for (yaml, needle) in [
            ("{name: TypeError}", "name is `SyntaxError`"),
            ("{message: missing}", "does not contain"),
            ("{file: App.js, line: 27}", "no frame at `App.js:27`"),
            ("{file: Other.js}", "no frame at `Other.js`"),
            ("{none: true}", "still reported"),
            ("{bundle_unreachable: true}", "no bundle-fetch failure"),
        ] {
            match check(&assertion(yaml), &state, false) {
                JsCheck::Fail(message) => assert!(message.contains(needle), "{yaml}: {message}"),
                other => panic!("{yaml}: {other:?}"),
            }
        }
        assert!(matches!(
            check(&assertion("{name: TypeError}"), &RnDevState::default(), false),
            JsCheck::Fail(m) if m.contains("no JS error")
        ));
    }

    #[test]
    fn the_wait_follows_the_requested_constraints() {
        let type_error = parse_logs(&[rec(1, LogLevel::Error, "ReactNative", "TypeError: early, stack:\nf@1:2")]);
        // an earlier TypeError does not end a wait for a SyntaxError
        assert!(!wait_settled(&assertion("{name: SyntaxError}"), &type_error, false));
        assert!(wait_settled(&assertion("{name: TypeError}"), &type_error, false));
        // a matching name alone does not end a wait for a source frame
        let file = assertion("{name: TypeError, file: App.js}");
        assert!(needs_mapping(&file));
        assert!(!wait_settled(&file, &type_error, false));
        let mapped_to = |path: &str| {
            let mut state = type_error.clone();
            let error = state.js_error.as_mut().unwrap();
            error.frames[0].file = Some(path.into());
            error.symbolicated = true;
            state
        };
        assert!(!wait_settled(&file, &mapped_to("Other.js"), false));
        assert!(wait_settled(&file, &mapped_to("App.js"), false));
        assert!(!wait_settled(&assertion("{name: TypeError, file: App.js, line: 99}"), &mapped_to("App.js"), false));
        assert!(!wait_settled(&assertion("{name: SyntaxError, file: App.js}"), &mapped_to("App.js"), false));
        // `symbolicated: false` is judged like the step judges it
        let raw = assertion("{symbolicated: false}");
        assert!(needs_mapping(&raw));
        assert!(wait_settled(&raw, &type_error, false));
        assert!(!wait_settled(&raw, &mapped_to("App.js"), false));
        assert!(!needs_mapping(&assertion("{name: TypeError}")));
        assert!(!wait_settled(&assertion("{none: true}"), &type_error, false));
        assert!(wait_settled(&assertion("{none: true}"), &RnDevState::default(), false));
        assert!(!wait_settled(&assertion("{bundle_unreachable: true}"), &type_error, false));
        // already source-level and wrong: keep waiting
        assert!(!wait_settled(&assertion("{file: Other.js}"), &state_with_error(), false));
    }

    #[test]
    fn assert_js_error_none_and_unreachable() {
        assert!(matches!(
            check(&assertion("{none: true}"), &RnDevState::default(), false),
            JsCheck::Pass(_)
        ));
        let unreachable = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Could not connect to development server.\nURL: http://localhost:8081/index.bundle?platform=android",
        )]);
        // a JS-error assertion on an unreachable bundle is BUNDLE_UNREACHABLE, not a fail
        assert!(matches!(
            check(&assertion("{name: TypeError}"), &unreachable, true),
            JsCheck::Unreachable(_)
        ));
        assert!(matches!(
            check(&assertion("{none: true}"), &unreachable, true),
            JsCheck::Unreachable(_)
        ));
        assert!(matches!(
            check(&assertion("{bundle_unreachable: true}"), &unreachable, true),
            JsCheck::Pass(m) if m.contains("http://localhost:8081/index.bundle")
        ));
        // a JS error *after* a bundle failure (Metro came back, the code threw)
        let mut both = unreachable.clone();
        both.js_error = state_with_error().js_error;
        assert!(matches!(
            check(&assertion("{name: SyntaxError}"), &both, false),
            JsCheck::Pass(_)
        ));
    }

    // ---- RN 0.81 dev: `console.error(errorObject)` and LogBox --------------

    /// The line the live RN 0.81.4 run logged for an uncaught error.
    const LIVE_LINE: &str =
        "[ReferenceError: Property 'acosMissingFunction' doesn't exist]";
    const LIVE_MESSAGE: &str = "Property 'acosMissingFunction' doesn't exist";

    fn js(level: LogLevel, message: &str) -> Vec<LogRecord> {
        vec![rec(1, level, "ReactNativeJS", message)]
    }

    #[test]
    fn the_bracketed_console_error_line_is_a_js_error() {
        let error = parse_logs(&js(LogLevel::Error, LIVE_LINE))
            .js_error
            .expect("js error");
        assert_eq!(error.name, "ReferenceError");
        assert_eq!(error.message, LIVE_MESSAGE);
        // the line cannot tell an uncaught throw from `console.error(e)`
        assert_eq!(error.kind, "soft");
        assert_eq!(error.source, "log");
        assert!(error.frames.is_empty());
        assert!(!error.symbolicated);
        for line in ["[Error]", "[TypeError: Cannot read [0] of x]", "[SyntaxError: JSON Parse error: Unexpected token: ]]"] {
            assert!(parse_logs(&js(LogLevel::Error, line)).js_error.is_some(), "{line}");
        }
        // brackets are not escaped inside the message
        for (line, message) in [
            ("[SyntaxError: unexpected ] before []", "unexpected ] before ["),
            ("[SyntaxError: expected [ after ] in [a, b]]", "expected [ after ] in [a, b]"),
            ("{ [SyntaxError: unexpected ] before [] code: 1 }", "unexpected ] before ["),
        ] {
            let error = parse_logs(&js(LogLevel::Error, line)).js_error.expect(line);
            assert_eq!(error.message, message, "{line}");
        }
    }

    #[test]
    fn a_render_error_object_keeps_its_component_stack() {
        let line = "{ [TypeError: boom]\n  componentStack: '\\n    in Broken (at App.js:3)\\n    in App',\n  isComponentError: true }";
        let error = parse_logs(&js(LogLevel::Error, line)).js_error.expect("js error");
        assert_eq!((error.name.as_str(), error.message.as_str()), ("TypeError", "boom"));
        assert_eq!(error.component_stack.as_deref(), Some("in Broken (at App.js:3)\nin App"));
        let short = parse_logs(&js(LogLevel::Error, "{ [Error: x] code: 1 }")).js_error.expect("js error");
        assert_eq!(short.message, "x");
    }

    /// Both lines are from live RN 0.81.4 runs.
    #[test]
    fn react_natives_own_additions_to_the_line_are_read() {
        // `console.error(new RangeError('acosSoft'))` inside a component
        let soft = parse_logs(&js(LogLevel::Error, "[RangeError: acosSoft], { [Stack] name: 'Stack' }"))
            .js_error
            .expect("js error");
        assert_eq!((soft.name.as_str(), soft.message.as_str()), ("RangeError", "acosSoft"));
        // `throw 'acosThrownString'`
        let thrown = parse_logs(&js(LogLevel::Error, "{ [acosThrownString] name: '' }"))
            .js_error
            .expect("js error");
        assert_eq!((thrown.name.as_str(), thrown.message.as_str()), ("", "acosThrownString"));
        for line in [
            "[1, 2], { [Stack] name: 'Stack' }",
            "'text', { [Stack] name: 'Stack' }",
            "{ [text] name: 'x' }",
            "{ [text] label: '' }",
            "{ name: '' }",
        ] {
            assert!(parse_logs(&js(LogLevel::Error, line)).is_empty(), "{line}");
        }
    }

    #[test]
    fn error_like_text_is_not_a_console_error_object() {
        for level in [LogLevel::Verbose, LogLevel::Debug, LogLevel::Info, LogLevel::Warn] {
            assert!(parse_logs(&js(level, LIVE_LINE)).is_empty(), "{level:?}");
        }
        for tag in ["ReactNative", "unknown:ReactNative", "MyApp", "ReactNativeJNI", "AndroidRuntime"] {
            let logs = vec![rec(1, LogLevel::Error, tag, LIVE_LINE)];
            assert!(parse_logs(&logs).is_empty(), "{tag}");
        }
        for line in [
            "request failed: [TypeError: x]",
            " [TypeError: x] ",
            "[ [Error: a] ]",
            "[ 'TypeError: x' ]",
            "{ error: [TypeError: x] }",
            "'failed', [TypeError: x]",
            "[object Object]",
            "[Error handling] done",
            "[1, 2, 3]",
            "[MyTag] TypeError: x",
        ] {
            assert!(parse_logs(&js(LogLevel::Error, line)).is_empty(), "{line}");
        }
    }

    /// A record that starts with a printed error is never dropped, however its
    /// brackets read: `none: true` must not pass over it.
    #[test]
    fn an_ambiguous_bracketed_error_record_is_still_an_error() {
        let none = assertion("{none: true}");
        for (line, name, message) in [
            ("[SyntaxError: unexpected ] before [value]", "SyntaxError", "unexpected ] before [value"),
            ("{ [SyntaxError: unexpected ] before [value] componentStack: '\\n    in App', isComponentError: true }", "SyntaxError", "unexpected ] before [value"),
            ("{ [unexpected ] before [value] name: '' }", "", "unexpected ] before [value"),
            ("[TypeError: x] retrying", "TypeError", "x] retrying"),
            ("[TypeError: x], 'while saving'", "TypeError", "x], 'while saving'"),
            ("[TypeError: x] and [y]", "TypeError", "x] and [y"),
            ("[TypeError: x] and [y [z]]", "TypeError", "x] and [y [z]"),
            ("[Error: a], [Error: b]", "Error", "a], [Error: b"),
            ("{ [TypeError: x] }", "TypeError", "x"),
        ] {
            let state = parse_logs(&js(LogLevel::Error, line));
            let error = state.js_error.clone().unwrap_or_else(|| panic!("dropped: {line}"));
            assert_eq!((error.name.as_str(), error.message.as_str()), (name, message), "{line}");
            assert!(matches!(check(&none, &state, false), JsCheck::Fail(_)), "{line}");
        }
    }

    /// `error.name` is free text: a record that opens like a printed error is
    /// one even when no parser knows the name.
    #[test]
    fn a_bracketed_record_with_an_unknown_name_is_still_an_error() {
        let none = assertion("{none: true}");
        for (line, name, message) in [
            ("[A: x], [B: y]", "A", "x], [B: y"),
            ("[A: x]", "A", "x"),
            ("[A: x], { [Stack] name: 'Stack' }", "A", "x"),
            ("{ [A: x] code: 1 }", "A", "x"),
            ("{ [My Failure: boom] code: 1, 'k y': 2 }", "My Failure", "boom"),
            ("{ [A: x] and [y] code: 1 }", "A", "x] and [y"),
            // no readable property boundary: the best-effort message
            ("{ [A: x] code }", "A", "x] code"),
            ("[Failure: boom] while saving", "Failure", "boom] while saving"),
            ("[app.Failure: boom]", "app.Failure", "boom"),
            ("[My Failure: boom]", "My Failure", "boom"),
            ("[Auth/Error (v2): boom]", "Auth/Error (v2)", "boom"),
        ] {
            let state = parse_logs(&js(LogLevel::Error, line));
            let error = state.js_error.clone().unwrap_or_else(|| panic!("dropped: {line}"));
            assert_eq!((error.name.as_str(), error.message.as_str()), (name, message), "{line}");
            assert!(matches!(check(&none, &state, false), JsCheck::Fail(_)), "{line}");
        }
        // an enumerable property is never part of the message
        let state = parse_logs(&js(LogLevel::Error, "{ [A: x] code: 1 }"));
        let property = assertion("{message: code: 1}");
        assert!(matches!(check(&property, &state, false), JsCheck::Fail(_)));
        // only an error-level `ReactNativeJS` record, and never other text
        assert!(parse_logs(&js(LogLevel::Warn, "[A: x]")).is_empty());
        assert!(parse_logs(&[rec(1, LogLevel::Error, "ReactNative", "[A: x]")]).is_empty());
        for line in [
            "plain text",
            "failed: [A: x]",
            "[A] x: y",
            "[ A: x ]",
            "[Function: onPress]",
            "[sync step: failed] retrying",
            "[12:00:01] boot: ok",
        ] {
            assert!(parse_logs(&js(LogLevel::Error, line)).is_empty(), "{line}");
        }
    }

    #[test]
    fn the_stack_delimiter_follows_the_message() {
        let error = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "TypeError: diagnostic, stack: unavailable, stack:\nonPress@2:7\nrun@3:1",
        )])
        .js_error
        .expect("js error");
        assert_eq!(error.message, "diagnostic, stack: unavailable");
        assert_eq!(error.frames.len(), 2);
        assert_eq!(error.frames[0].line, Some(2));
    }

    #[test]
    fn a_build_error_quoting_loader_wording_is_not_unreachable() {
        let state = parse_logs(&[rec(
            1,
            LogLevel::Error,
            "ReactNative",
            "Unable to download JS bundle\ncom.facebook.react.common.DebugServerException: SyntaxError: /p/App.js: Unexpected token\n  1 | const hint = 'Unable to load script'\n\n  at /p/App.js:1:36",
        )]);
        assert!(state.bundle_unreachable.is_none(), "{state:?}");
        let error = state.js_error.expect("build error");
        assert_eq!((error.kind.as_str(), error.frames[0].line), ("transform", Some(1)));
    }

    /// JavaScript on screen after a logged bundle failure is the current state;
    /// a loader redbox on screen still is the loader's.
    #[test]
    fn a_visible_js_error_outranks_an_older_loader_failure() {
        let failed = || {
            rec(2, LogLevel::Error, "ReactNative", "Unable to load script. Make sure Metro is running")
        };
        let named = assertion("{name: ReferenceError}");
        let older = rec(1, LogLevel::Error, JS_TAG, "[RangeError: before the reload]");
        for logs in [vec![failed()], vec![older, failed()]] {
            let mut parsed = parse_logs_located(&logs);
            assert!(parsed.unreachable_last);
            assert!(merge_screen(&mut parsed, &live_dialog(), &logs));
            assert!(!parsed.unreachable_last);
            let error = parsed.state.js_error.as_ref().expect("the dialog's error");
            assert!(error.message.contains("acosMissingFunction"), "{}", error.message);
            assert_eq!(parsed.js_error_at, None);
            assert!(
                matches!(check(&assertion("{none: true}"), &parsed.state, false), JsCheck::Fail(_))
            );
            assert!(!matches!(
                check(&named, &parsed.state, parsed.unreachable_last),
                JsCheck::Unreachable(_)
            ));
        }
        let mut redbox_title = node("android.widget.TextView", "TYPE_APPLICATION", Vec::new());
        redbox_title.resource_id = "app:id/catalyst_redbox_title".into();
        redbox_title.text = "Unable to load script. Make sure Metro is running".into();
        let mut tree = live_dialog();
        tree.nodes.push(redbox_title);
        let logs = vec![failed()];
        let mut parsed = parse_logs_located(&logs);
        merge_screen(&mut parsed, &tree, &logs);
        assert!(parsed.unreachable_last, "the loader redbox is still up");
    }

    /// The same message before and after a failed reload: the fresh dialog's
    /// frames are the error's, never the logged ones from before.
    #[test]
    fn a_fresh_redbox_replaces_the_frames_logged_before_a_loader_failure() {
        let old = rec(1, LogLevel::Error, "ReactNative", "TypeError: boom, stack:\nonPress@Old.js:3:1");
        let failed =
            rec(2, LogLevel::Error, "ReactNative", "Unable to load script. Make sure Metro is running");
        let logbox = window(
            "TYPE_APPLICATION",
            ROOT,
            &["Log 1 of 1", "Uncaught Error", "boom", "Call Stack", "onPress", "New.js:7:1", "Dismiss", "Minimize"],
        );
        let p = "dev.raydo.app:id/";
        let mut redbox = window(
            "TYPE_APPLICATION",
            "android.widget.LinearLayout",
            &["TypeError: boom", "onPress", "New.js:7:1"],
        );
        let rows = &mut redbox.nodes[0].children[0].children[0].children;
        rows[0].resource_id = format!("{p}catalyst_redbox_title");
        rows[1].resource_id = format!("{p}rn_frame_method");
        rows[2].resource_id = format!("{p}rn_frame_file");
        let new = assertion("{file: New.js, line: 7}");
        let stale = assertion("{file: Old.js}");
        for screen in [&logbox, &redbox] {
            let logs = vec![old.clone(), failed.clone()];
            let mut parsed = parse_logs_located(&logs);
            assert!(merge_screen(&mut parsed, screen, &logs));
            assert_eq!(parsed.js_error_at, None);
            let judged = |wanted| check(wanted, &parsed.state, parsed.unreachable_last);
            assert!(matches!(judged(&new), JsCheck::Pass(_)), "{:?}", parsed.state.js_error);
            assert!(matches!(judged(&stale), JsCheck::Fail(_)));
            // with no failure in between, the logged frames stay
            let logs = vec![old.clone()];
            let mut parsed = parse_logs_located(&logs);
            merge_screen(&mut parsed, screen, &logs);
            let error = parsed.state.js_error.expect("logged");
            assert_eq!(error.frames[0].file.as_deref(), Some("Old.js"));
            assert_eq!(parsed.js_error_at, Some(0));
        }
    }

    /// A screen sampled before an event was fetched cannot supersede it.
    #[test]
    fn a_screen_that_may_be_older_never_hides_a_newer_log_event() {
        let thrown = rec(1, LogLevel::Error, JS_TAG, LIVE_LINE);
        let failed =
            rec(2, LogLevel::Error, "ReactNative", "Unable to load script. Make sure Metro is running");
        let logs = vec![thrown.clone(), failed.clone()];
        for (seen, unordered) in [(0, true), (1, true), (2, false)] {
            let mut parsed = parse_logs_located(&logs);
            parsed.screen_sampled_after(seen);
            merge_screen(&mut parsed, &live_dialog(), &logs);
            assert_eq!(parsed.order_unknown, unordered, "{seen}");
            assert_eq!(parsed.unreachable_last, unordered, "{seen}");
        }
        // and a loader redbox that a newer JS line may have replaced
        let mut loader = node("android.widget.TextView", "TYPE_APPLICATION", Vec::new());
        loader.resource_id = "app:id/catalyst_redbox_title".into();
        loader.text = "Unable to load script. Make sure Metro is running".into();
        let mut tree = live_dialog();
        tree.nodes = vec![loader];
        let logs = vec![failed, thrown];
        for (seen, unordered) in [(1, true), (2, false)] {
            let mut parsed = parse_logs_located(&logs);
            parsed.screen_sampled_after(seen);
            merge_screen(&mut parsed, &tree, &logs);
            assert_eq!(parsed.order_unknown, unordered, "{seen}");
        }
    }

    /// An event whose records straddle the screen read is as new as its last
    /// one: only the whole block says what it is.
    #[test]
    fn an_event_completed_after_the_screen_read_is_not_superseded() {
        let thrown = rec(1, LogLevel::Error, JS_TAG, LIVE_LINE);
        let head = rec(2, LogLevel::Error, "ReactNative", "Unable to download JS bundle");
        let cause = rec(3, LogLevel::Error, "ReactNative", "Caused by: java.net.ConnectException: ECONNREFUSED");
        assert!(parse_logs(std::slice::from_ref(&head)).is_empty(), "no failure by itself");
        let logs = vec![thrown, head, cause];
        for (seen, unordered) in [(2, true), (3, false)] {
            let mut parsed = parse_logs_located(&logs);
            parsed.screen_sampled_after(seen);
            merge_screen(&mut parsed, &live_dialog(), &logs);
            assert_eq!(parsed.order_unknown, unordered, "{seen}");
            assert_eq!(parsed.unreachable_last, unordered, "{seen}");
        }
        // the other way round: a JS error still being logged, under a loader redbox
        let logs = vec![
            rec(1, LogLevel::Error, "ReactNative", "Unable to load script. Make sure Metro is running"),
            rec(2, LogLevel::Error, "ReactNative", "TypeError: boom, stack:"),
            rec(3, LogLevel::Error, "ReactNative", "onPress@2:7"),
        ];
        let mut loader = node("android.widget.TextView", "TYPE_APPLICATION", Vec::new());
        loader.resource_id = "app:id/catalyst_redbox_title".into();
        loader.text = "Unable to load script. Make sure Metro is running".into();
        let mut tree = live_dialog();
        tree.nodes = vec![loader];
        for (seen, unordered) in [(2, true), (3, false)] {
            let mut parsed = parse_logs_located(&logs);
            assert_eq!(parsed.js_error_at, Some(1), "the occurrence is its first record");
            parsed.screen_sampled_after(seen);
            merge_screen(&mut parsed, &tree, &logs);
            assert_eq!(parsed.order_unknown, unordered, "{seen}");
        }
    }

    /// An error logged before a bundle failure does not name the dialog shown
    /// after it, whether or not the step's scope holds that failure.
    #[test]
    fn a_dialog_after_a_loader_failure_takes_no_name_from_before_it() {
        let old = rec(1, LogLevel::Error, JS_TAG, "[RangeError: Property 'acosMissingFunction' doesn't exist]");
        let failed =
            rec(2, LogLevel::Error, "ReactNative", "Unable to load script. Make sure Metro is running");
        let logs = vec![old.clone(), failed.clone()];
        for scope in [&logs[..], &logs[2..]] {
            let mut parsed = parse_logs_located(scope);
            assert!(merge_screen(&mut parsed, &live_dialog(), &logs));
            let error = parsed.state.js_error.expect("the dialog's error");
            assert_eq!((error.name.as_str(), error.source.as_str()), ("", "ui"), "{}", scope.len());
        }
        // a line logged after the failure still names it
        let logs = vec![old, failed, rec(3, LogLevel::Error, JS_TAG, LIVE_LINE)];
        let mut parsed = ParsedLogs::default();
        merge_screen(&mut parsed, &live_dialog(), &logs);
        assert_eq!(parsed.state.js_error.expect("js error").name, "ReferenceError");
    }

    #[test]
    fn hidden_logbox_content_is_not_evidence() {
        fn hide(node: &mut UiNode, text: &str) {
            if node.text == text {
                node.visible = false;
            }
            node.children.iter_mut().for_each(|child| hide(child, text));
        }
        for hidden in ["Dismiss", "Minimize", "Uncaught Error"] {
            let mut tree = live_dialog();
            tree.nodes.iter_mut().for_each(|node| hide(node, hidden));
            assert_eq!(parse_logbox(&tree), None, "{hidden}");
        }
        assert!(parse_logbox(&live_dialog()).is_some());
    }

    const TEXT: &str = "com.facebook.react.views.text.ReactTextView";
    const GROUP: &str = "com.facebook.react.views.view.ReactViewGroup";
    const ROOT: &str = "com.facebook.react.ReactRootView";

    fn node(class: &str, window_type: &str, children: Vec<UiNode>) -> UiNode {
        let mut node = UiNode::new("n", class, Bounds::new(0, 0, 100, 100));
        node.window_type = window_type.to_string();
        node.children = children;
        node
    }

    /// A window as the live tree has it: `android:id/content > root > texts`.
    fn window(window_type: &str, root: &str, texts: &[&str]) -> UiTree {
        let texts = texts
            .iter()
            .map(|text| node(TEXT, window_type, vec![]).with_text(*text))
            .collect();
        let inspector = node(GROUP, window_type, texts);
        let root = node(root, window_type, vec![inspector]);
        let content = node("android.widget.FrameLayout", window_type, vec![root])
            .with_resource_id("android:id/content");
        let frame = FrameMeta::new(1, "2026-11-28T00:00:00.000Z", "t", 1080, 2400, 420, "h", true);
        UiTree::new(frame, "dev.acos.fixtures.rnhello", vec![content])
    }

    /// The texts of the live run's LogBox, in document order.
    const LIVE_DIALOG: &[&str] = &[
        "Log 1 of 1",
        "Uncaught Error",
        LIVE_MESSAGE,
        "Source",
        "\u{200e}> 32 |    onPress: () => acosMissingFunction(),",
        "App.js (32:24)",
        "Call Stack",
        "React.createElement$argument_1.onPress",
        "App.js:32:24",
        "See 16 more frames",
        "Dismiss",
        "Minimize",
    ];

    fn live_dialog() -> UiTree {
        window("TYPE_APPLICATION", ROOT, LIVE_DIALOG)
    }

    #[test]
    fn the_logbox_dialog_gives_message_kind_and_symbolicated_frame() {
        for root in RN_ROOT_CLASSES {
            let error = parse_logbox(&window("TYPE_APPLICATION", root, LIVE_DIALOG)).expect(root);
            assert_eq!(error.name, "", "LogBox does not show the name");
            assert_eq!(error.message, LIVE_MESSAGE);
            assert_eq!(error.kind, "fatal");
            assert!(error.symbolicated);
            assert_eq!(
                error.frames,
                vec![JsFrame {
                    file: Some("App.js".to_string()),
                    line: Some(32),
                    column: Some(23),
                    function: Some("React.createElement$argument_1.onPress".to_string()),
                }]
            );
        }
    }

    #[test]
    fn logbox_variants() {
        let dialog = |texts: &[&str]| parse_logbox(&window("TYPE_APPLICATION", ROOT, texts));
        let unsymbolicated = dialog(&[
            "Log 1 of 2",
            "Uncaught Error",
            "boom",
            "Call Stack",
            "Source Map",
            "This call stack is not symbolicated. Some features are unavailable such as viewing the function name or tapping to open files.",
            "onPress",
            "index.bundle:1200:30",
            "Dismiss",
            "Minimize",
        ])
        .expect("dialog");
        assert!(unsymbolicated.frames.is_empty() && !unsymbolicated.symbolicated);
        let soft = dialog(&["Log 1 of 1", "Console Error", "TypeError: x", "Dismiss", "Minimize"]).expect("soft");
        assert_eq!((soft.kind.as_str(), soft.name.as_str(), soft.message.as_str()), ("soft", "TypeError", "x"));
        let syntax = dialog(&[
            "Failed to compile",
            "Syntax Error",
            "Unexpected token",
            "Source",
            "> 3 | const = 1;",
            "App.js (3:7)",
            "This error cannot be dismissed.",
        ])
        .expect("syntax");
        assert_eq!((syntax.kind.as_str(), syntax.name.as_str()), ("transform", "SyntaxError"));
        assert_eq!((syntax.frames[0].line, syntax.frames[0].column), (Some(3), Some(6)));
        assert!(dialog(&["Log 1 of 1", "Console Warning", "careful", "Dismiss", "Minimize"]).is_none());
    }

    #[test]
    fn app_screens_that_look_like_logbox_are_not_logbox() {
        // the activity window, the same texts, even an RN root
        assert!(parse_logbox(&window("TYPE_BASE_APPLICATION", ROOT, LIVE_DIALOG)).is_none());
        // an app <Modal>: a dialog window, but no RN root directly in content
        let modal = "com.facebook.react.views.modal.ReactModalHostView$DialogRootViewGroup";
        assert!(parse_logbox(&window("TYPE_APPLICATION", modal, LIVE_DIALOG)).is_none());
        assert!(parse_logbox(&window("TYPE_APPLICATION", "android.widget.LinearLayout", LIVE_DIALOG)).is_none());
        // an RN root in a dialog without the inspector's fixed parts
        for texts in [
            &["Uncaught Error", LIVE_MESSAGE, "Dismiss", "Minimize"][..],
            &["Log 1 of 1", "Something failed", LIVE_MESSAGE, "Dismiss", "Minimize"],
            &["Log 1 of 1", "Uncaught Error", LIVE_MESSAGE],
            &["My app", "Log 1 of 1", "Uncaught Error", LIVE_MESSAGE, "Dismiss", "Minimize"],
        ] {
            assert!(parse_logbox(&window("TYPE_APPLICATION", ROOT, texts)).is_none(), "{texts:?}");
        }
        let mut hidden = live_dialog();
        hidden.nodes[0].children[0].visible = false;
        assert!(parse_logbox(&hidden).is_none());
    }

    #[test]
    fn the_dialog_completes_the_logged_error_with_the_same_message() {
        let logs = js(LogLevel::Error, LIVE_LINE);
        let mut parsed = parse_logs_located(&logs);
        assert!(merge_screen(&mut parsed, &live_dialog(), &logs));
        let error = parsed.state.js_error.expect("js error");
        assert_eq!(error.name, "ReferenceError");
        assert_eq!(error.kind, "fatal");
        assert_eq!(error.source, "log");
        assert!(error.symbolicated);
        assert_eq!(error.frames[0].line, Some(32));
        assert_eq!(parsed.js_error_at, Some(0));

        // another error in the log is neither replaced nor given these frames
        let logs = js(LogLevel::Error, "[TypeError: something else]");
        let mut parsed = parse_logs_located(&logs);
        assert!(!merge_screen(&mut parsed, &live_dialog(), &logs));
        let error = parsed.state.js_error.expect("js error");
        assert_eq!(error.message, "something else");
        assert!(error.frames.is_empty());
    }

    #[test]
    fn a_dialog_without_a_logged_error_in_scope_takes_its_name_from_history() {
        let mut parsed = ParsedLogs::default();
        assert!(merge_screen(&mut parsed, &live_dialog(), &js(LogLevel::Error, LIVE_LINE)));
        let error = parsed.state.js_error.expect("js error");
        assert_eq!((error.name.as_str(), error.source.as_str()), ("ReferenceError", "ui"));

        // never logged (`throw 'text'`), or only at another level: no invented name
        let mut parsed = ParsedLogs::default();
        merge_screen(&mut parsed, &live_dialog(), &js(LogLevel::Info, LIVE_LINE));
        assert_eq!(parsed.state.js_error.expect("js error").name, "");
    }

    /// Two throws of one message, from different files, both logged without a
    /// stack: the dialog may still show the first.
    #[test]
    fn dialog_frames_are_not_given_to_one_of_two_same_message_errors() {
        let logs = vec![
            rec(1, LogLevel::Error, "ReactNativeJS", "[Error: same]"),
            rec(2, LogLevel::Error, "ReactNativeJS", "[Error: same]"),
        ];
        let first = window(
            "TYPE_APPLICATION",
            ROOT,
            &["Log 1 of 2", "Uncaught Error", "same", "Call Stack", "onPress", "First.js:3:1", "Dismiss", "Minimize"],
        );
        // scoped to the second occurrence, or over the whole run
        for scope in [&logs[1..], &logs[..]] {
            let mut parsed = parse_logs_located(scope);
            assert!(!merge_screen(&mut parsed, &first, &logs));
            let error = parsed.state.js_error.expect("js error");
            assert!(error.frames.is_empty() && !error.symbolicated, "{error:?}");
            assert_eq!(error.kind, "soft");
            assert!(error.symbolication_reason.unwrap().contains("logged 2 times"));
        }
        // logged once, the dialog is this occurrence
        let mut parsed = parse_logs_located(&logs[..1]);
        assert!(merge_screen(&mut parsed, &first, &logs[..1]));
        assert_eq!(parsed.state.js_error.unwrap().frames[0].file.as_deref(), Some("First.js"));
    }

    #[test]
    fn a_loader_redbox_on_screen_outranks_an_older_logged_error() {
        let p = "dev.raydo.app:id/";
        let mut screen = window("TYPE_APPLICATION", "android.widget.LinearLayout", &["Could not connect to development server."]);
        screen.nodes[0].resource_id = format!("{p}rn_redbox_stack");
        screen.nodes[0].text = String::new();
        let logs = js(LogLevel::Error, "[TypeError: old]");
        let mut parsed = parse_logs_located(&logs);
        assert!(merge_screen(&mut parsed, &screen, &logs));
        assert!(parsed.unreachable_last);
        let wanted: raydo_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"bundle_unreachable": true})).unwrap();
        assert!(matches!(check(&wanted, &parsed.state, parsed.unreachable_last), JsCheck::Pass(_)));
        let stale: raydo_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"name": "TypeError"})).unwrap();
        assert!(matches!(
            check(&stale, &parsed.state, parsed.unreachable_last),
            JsCheck::Unreachable(_)
        ));
        // with no loader redbox, a later JS line supersedes an older loader line
        let logs = vec![
            rec(1, LogLevel::Error, "ReactNative", "Exception\njava.lang.RuntimeException: Unable to load script."),
            rec(2, LogLevel::Error, "ReactNativeJS", "[TypeError: newer]"),
        ];
        let mut parsed = parse_logs_located(&logs);
        merge_screen(&mut parsed, &window("TYPE_BASE_APPLICATION", ROOT, &["Hello"]), &logs);
        assert!(!parsed.unreachable_last);
    }

    #[test]
    fn a_numbered_metro_error_dialog_is_an_error() {
        let texts = [
            "Log 1 of 1",
            "Metro Error",
            "Unable to resolve module ./missing",
            "Source",
            "> 3 | import x from './missing';",
            "App.js (3:15)",
            "Dismiss",
            "Minimize",
        ];
        let dialog = window("TYPE_APPLICATION", ROOT, &texts);
        let error = parse_logbox(&dialog).expect("a Metro error");
        assert_eq!(error.kind, "transform");
        assert_eq!(error.frames[0].file.as_deref(), Some("App.js"));
        // on screen only, it fails `none: true`
        let mut parsed = ParsedLogs::default();
        assert!(merge_screen(&mut parsed, &dialog, &[]));
        let none: raydo_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"none": true})).unwrap();
        assert!(matches!(check(&none, &parsed.state, false), JsCheck::Fail(_)));
        // the footer and header shapes still gate it
        assert!(parse_logbox(&window("TYPE_APPLICATION", ROOT, &texts[..6])).is_none());
    }

    #[test]
    fn a_cut_logbox_message_still_matches_its_log_line() {
        let long = "x".repeat(400);
        let logs = js(LogLevel::Error, &format!("[Error: {long}]"));
        let shown = format!("{}... See More", &long[..300]);
        let tree = window(
            "TYPE_APPLICATION",
            ROOT,
            &["Log 1 of 1", "Uncaught Error", &shown, "Dismiss", "Minimize"],
        );
        let mut parsed = parse_logs_located(&logs);
        assert!(merge_screen(&mut parsed, &tree, &logs));
        let error = parsed.state.js_error.expect("js error");
        assert_eq!((error.message.len(), error.kind.as_str()), (400, "fatal"));
    }
}

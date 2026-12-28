//! `am instrument` for one Session: the run state, the
//! `IInstrumentationWatcher` and `IUiAutomationConnection` nodes, input
//! injection for the instrumented process, and the report.
//!
//! The stock framework runs the tests. This module supplies only what
//! `system_server` and the `am` process supply on a device. A Session without
//! an [`Instrumentation`] has none of these nodes and keeps its old answers.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acos_parcel::{BinderId, Parcel};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, ServiceObject};
use crate::input_channel::{
    KeyEvent, MotionEvent, Pointer, PointerCoords, PointerProperties, Transform,
    ACTION_CANCEL, ACTION_DOWN, ACTION_MOVE, ACTION_UP, MAX_AXES, MAX_POINTERS,
};
use crate::window_session::input_dispatch::InputHost;
use crate::value::{Bundle, DynamicValue, Value};

/// `android.app.IInstrumentationWatcher`.
pub const WATCHER_DESCRIPTOR: &str = "android.app.IInstrumentationWatcher";

/// `Activity.RESULT_OK`: the code a runner that completed reports.
pub const RESULT_OK: i32 = -1;
/// `Activity.RESULT_CANCELED`: the code of a process that died.
pub const RESULT_CANCELED: i32 = 0;

/// `InputEventInjectionSync.NONE`.
pub const INJECT_ASYNC: i32 = 0;
/// `InputEventInjectionSync.WAIT_FOR_RESULT`.
pub const INJECT_WAIT_FOR_RESULT: i32 = 1;
/// `InputEventInjectionSync.WAIT_FOR_FINISHED`.
pub const INJECT_WAIT_FOR_FINISHED: i32 = 2;
/// `InputManagerService.INJECTION_TIMEOUT_MILLIS`.
pub const INJECTION_TIMEOUT: Duration = Duration::from_secs(30);

const SOURCE_CLASS_POINTER: i32 = 0x2;
const ACTION_POINTER_DOWN: i32 = 5;
const ACTION_POINTER_UP: i32 = 6;
const MAX_SAMPLES: i32 = u16::MAX as i32;
const PARCEL_TOKEN_MOTION_EVENT: i32 = 1;
const PARCEL_TOKEN_KEY_EVENT: i32 = 2;

/// A result bundle as `am` prints it: sorted keys, `String.valueOf` values.
pub type TextBundle = BTreeMap<String, String>;

/// One callback the `am` process would have received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum WatcherEvent {
    /// `instrumentationStatus`.
    Status { code: i32, results: TextBundle },
    /// `instrumentationFinished`.
    Finished { code: i32, results: TextBundle },
}

impl WatcherEvent {
    /// The lines `am instrument` prints. `raw` is the `-r` switch.
    #[must_use]
    pub fn text(&self, raw: bool) -> String {
        let (prefix, code_name, code, results, finished) = match self {
            Self::Status { code, results } => {
                ("INSTRUMENTATION_STATUS", "INSTRUMENTATION_STATUS_CODE", code, results, false)
            }
            Self::Finished { code, results } => {
                ("INSTRUMENTATION_RESULT", "INSTRUMENTATION_CODE", code, results, true)
            }
        };
        if let Some(stream) = results.get("stream").filter(|_| !raw) {
            return if finished { format!("{stream}\n") } else { stream.clone() };
        }
        let mut out = String::new();
        for (key, value) in results {
            out.push_str(&format!("{prefix}: {key}={value}\n"));
        }
        out.push_str(&format!("{code_name}: {code}\n"));
        out
    }
}

/// How the run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// The runner called `Instrumentation.finish`.
    Finished,
    /// The process died before it finished.
    Crashed,
    /// The time limit ended the run.
    TimedOut,
    /// `startInstrumentation` refused the request.
    NotStarted,
}

/// The result of one test method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    Failed,
    Error,
    Ignored,
    AssumptionFailed,
    /// The runner only listed the test and did not run it.
    Listed,
    /// The test started and never reported a result.
    NoResult,
}

/// One test method.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRecord {
    pub class: String,
    pub method: String,
    pub status: TestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

/// The complete answer of one instrumentation run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// `package/class` of the runner.
    pub component: String,
    /// The package under test.
    pub target_package: String,
    pub outcome: RunOutcome,
    /// The session result code, when one exists.
    pub code: Option<i32>,
    /// The number of tests the runner announced.
    pub expected: Option<usize>,
    pub tests: Vec<TestRecord>,
    /// `true` only for a complete run with at least one pass and no failure.
    pub passed: bool,
    /// Why `passed` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The text of `am instrument -w -r`.
    pub raw: String,
    /// The text of `am instrument -w`.
    pub pretty: String,
}

impl Report {
    /// The number of tests with `status`.
    #[must_use]
    pub fn count(&self, status: TestStatus) -> usize {
        self.tests.iter().filter(|t| t.status == status).count()
    }

    /// Build the report from the watcher's events. `args` are the `-e` pairs of the
    /// request: with a [`listing_argument`] a success of the runner is only a name.
    #[must_use]
    pub fn new(
        plan: &Plan,
        outcome: RunOutcome,
        events: &[WatcherEvent],
        args: &[(String, String)],
    ) -> Self {
        let (mut tests, expected) = test_records(events);
        let listing = listing_argument(args);
        if listing.is_some() {
            for test in tests.iter_mut().filter(|test| test.status == TestStatus::Passed) {
                test.status = TestStatus::Listed;
            }
        }
        let code = events.iter().rev().find_map(|event| match event {
            WatcherEvent::Finished { code, .. } => Some(*code),
            WatcherEvent::Status { .. } => None,
        });
        let mut report = Self {
            component: plan.component(),
            target_package: plan.target_package.clone(),
            outcome,
            code,
            expected,
            tests,
            passed: false,
            reason: None,
            raw: events.iter().map(|event| event.text(true)).collect(),
            pretty: events.iter().map(|event| event.text(false)).collect(),
        };
        report.reason = report.failure_reason(events).or_else(|| {
            listing.map(|argument| {
                format!(
                    "listed, not run: with `-e {argument} true` the runner names {} tests and \
                     runs none",
                    report.tests.len()
                )
            })
        });
        report.passed = report.reason.is_none();
        report
    }

    /// The report of a request that `startInstrumentation` refuses.
    #[must_use]
    pub fn not_started(component: &str, target_package: &str, error: &StartError) -> Self {
        let raw = error.text(true);
        Self {
            component: component.to_string(),
            target_package: target_package.to_string(),
            outcome: RunOutcome::NotStarted,
            code: None,
            expected: None,
            tests: Vec::new(),
            passed: false,
            reason: Some(error.message.clone()),
            raw,
            pretty: error.text(false),
        }
    }

    fn failure_reason(&self, events: &[WatcherEvent]) -> Option<String> {
        let bad = self.count(TestStatus::Failed) + self.count(TestStatus::Error);
        let missing = self.count(TestStatus::NoResult);
        let short_message = events.iter().rev().find_map(|event| match event {
            WatcherEvent::Finished { results, .. } => results.get("shortMsg").cloned(),
            WatcherEvent::Status { .. } => None,
        });
        match self.outcome {
            RunOutcome::Crashed => {
                return Some(format!(
                    "the instrumented process died before the run finished: {}",
                    short_message.as_deref().unwrap_or("Process crashed.")
                ))
            }
            RunOutcome::TimedOut => {
                return Some("the time limit ended the run before the runner finished".into())
            }
            RunOutcome::NotStarted => return Some("the instrumentation did not start".into()),
            RunOutcome::Finished => {}
        }
        if self.code != Some(RESULT_OK) {
            return Some(format!(
                "the runner finished with code {} instead of {RESULT_OK}: {}",
                self.code.map_or_else(|| "<none>".into(), |c| c.to_string()),
                short_message.as_deref().unwrap_or("no message")
            ));
        }
        if bad > 0 {
            return Some(format!("{bad} of {} tests failed", self.tests.len()));
        }
        if missing > 0 {
            return Some(format!("{missing} tests started and reported no result"));
        }
        if self.tests.is_empty() {
            return Some("the run has zero tests".into());
        }
        match self.expected {
            None => return Some("the runner did not announce the number of tests".into()),
            Some(expected) if self.tests.len() < expected => {
                return Some(format!(
                    "expected {expected} tests, received {}",
                    self.tests.len()
                ))
            }
            Some(_) => {}
        }
        if self.count(TestStatus::Passed) + self.count(TestStatus::Listed) == 0 {
            return Some("no test passed: every test was ignored or not applicable".into());
        }
        None
    }
}

/// The runner argument that makes `AndroidJUnitRunner` report each test as a
/// success without a run, when `args` turn one on.
///
/// `TestRequestBuilder.addFromRunnerArgs` calls `setSkipExecution` for these two.
/// The other arguments of `RunnerArgs` select tests, and then `numtests` counts only
/// the selected tests, or they stop the result callbacks, which is never a pass.
fn listing_argument(args: &[(String, String)]) -> Option<&'static str> {
    ["log", "listTestsForOrchestrator"].into_iter().find(|name| {
        args.iter()
            .rev()
            .find(|(key, _)| key == name)
            .is_some_and(|(_, value)| value.eq_ignore_ascii_case("true"))
    })
}

/// Turn the status callbacks into one record per test, plus `numtests`.
///
/// Code 1 opens a record. A terminal code closes the last open record of the
/// same method. A terminal code without a start is still a record. A failure that
/// does not name its test is an error, with the bundle as its text.
fn test_records(events: &[WatcherEvent]) -> (Vec<TestRecord>, Option<usize>) {
    let mut tests: Vec<TestRecord> = Vec::new();
    let mut expected = None;
    for event in events {
        let WatcherEvent::Status { code, results } = event else {
            continue;
        };
        if let Some(count) = results.get("numtests").and_then(|n| n.parse::<usize>().ok()) {
            expected = Some(expected.unwrap_or(0).max(count));
        }
        let (Some(class), Some(method)) = (results.get("class"), results.get("test")) else {
            if matches!(code, -1 | -2) {
                let name = |key: &str| {
                    results.get(key).cloned().unwrap_or_else(|| format!("(no {key})"))
                };
                let bundle = || format!("status {code} without a test name: {results:?}");
                tests.push(TestRecord {
                    class: name("class"),
                    method: name("test"),
                    status: TestStatus::Error,
                    stack: Some(results.get("stack").cloned().unwrap_or_else(bundle)),
                });
            }
            continue;
        };
        let status = match code {
            1 => TestStatus::NoResult,
            0 => TestStatus::Passed,
            -1 => TestStatus::Error,
            -2 => TestStatus::Failed,
            -3 => TestStatus::Ignored,
            -4 => TestStatus::AssumptionFailed,
            _ => continue,
        };
        let stack = results.get("stack").cloned();
        let open = tests.iter_mut().rev().find(|t| {
            t.status == TestStatus::NoResult && t.class == *class && t.method == *method
        });
        match open {
            Some(record) if status != TestStatus::NoResult => {
                record.status = status;
                record.stack = stack;
            }
            _ => tests.push(TestRecord {
                class: class.clone(),
                method: method.clone(),
                status,
                stack,
            }),
        }
    }
    (tests, expected)
}

/// A refused start, with the text `am instrument` prints for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartError {
    /// The system's reason.
    pub message: String,
    /// The component `am` names, when the request reached the activity manager.
    component: Option<String>,
}

impl StartError {
    /// An error of the command itself, before the activity manager is asked.
    #[must_use]
    pub fn command(message: String) -> Self {
        Self {
            message,
            component: None,
        }
    }

    /// A refusal from the activity manager for one component.
    #[must_use]
    pub fn start(component: String, message: String) -> Self {
        Self {
            message,
            component: Some(component),
        }
    }

    fn text(&self, raw: bool) -> String {
        let error_line = |message: &str| {
            if raw {
                format!("onError: commandError=true message={message}\n")
            } else {
                String::new()
            }
        };
        match &self.component {
            None => error_line(&self.message),
            Some(component) => {
                let status = WatcherEvent::Status {
                    code: -1,
                    results: TextBundle::from([
                        ("Error".to_string(), self.message.clone()),
                        ("id".to_string(), "ActivityManagerService".to_string()),
                    ]),
                };
                status.text(raw) + &error_line(&format!("INSTRUMENTATION_FAILED: {component}"))
            }
        }
    }
}

/// A resolved `startInstrumentation` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The package that declares the runner.
    pub package: String,
    /// The fully qualified runner class.
    pub class: String,
    pub target_package: String,
}

impl Plan {
    /// `package/class`.
    #[must_use]
    pub fn component(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }

    /// Resolve a request against the manifests of the app and the test APK,
    /// with the checks and texts of `Instrument.parseComponentName` and
    /// `ActivityManagerService.startInstrumentation`.
    ///
    /// `requested` is `package/class`, a package, or a runner class. `None`
    /// takes the only instrumentation the test APK declares.
    pub fn resolve(
        app: &acos_apk::Manifest,
        test: &acos_apk::Manifest,
        requested: Option<&str>,
        same_signer: bool,
    ) -> std::result::Result<Self, StartError> {
        let wanted = requested.unwrap_or(&test.package);
        let (package, class) = match wanted.split_once('/') {
            Some((package, class)) if !package.is_empty() && !class.is_empty() => {
                let class = if class.starts_with('.') {
                    format!("{package}{class}")
                } else {
                    class.to_string()
                };
                (package.to_string(), class)
            }
            Some(_) => return Err(StartError::command(format!("Bad component name: {wanted}"))),
            None => {
                let found: Vec<_> = test
                    .instrumentations
                    .iter()
                    .filter(|i| wanted == test.package || wanted == i.name)
                    .collect();
                match found.as_slice() {
                    [] => {
                        return Err(StartError::command(format!(
                            "No instrumentation found for: {wanted}"
                        )))
                    }
                    [one] => (test.package.clone(), one.name.clone()),
                    many => {
                        let names: Vec<_> = many
                            .iter()
                            .map(|i| format!("{}/{}", test.package, i.name))
                            .collect();
                        return Err(StartError::command(format!(
                            "Found multiple instrumentations: {}",
                            names.join(", ")
                        )));
                    }
                }
            }
        };
        let component = format!("{package}/{class}");
        let refuse = |message: String| StartError {
            message,
            component: Some(component.clone()),
        };
        let Some(declared) = test
            .instrumentations
            .iter()
            .find(|i| test.package == package && i.name == class)
        else {
            return Err(refuse(format!(
                "Unable to find instrumentation info for: ComponentInfo{{{component}}}"
            )));
        };
        let target = &declared.target_package;
        if *target != app.package {
            return Err(refuse(format!(
                "Unable to find instrumentation target package: {target}"
            )));
        }
        if !same_signer {
            return Err(refuse(format!(
                "Permission Denial: starting instrumentation ComponentInfo{{{component}}} from \
                 pid=0, uid=0 not allowed because package {package} does not have a signature \
                 matching the target {target}"
            )));
        }
        Ok(Self {
            package,
            class,
            target_package: target.clone(),
        })
    }
}

#[derive(Debug, Default)]
struct RunState {
    events: Vec<WatcherEvent>,
    current: TextBundle,
    finished: bool,
    log: Option<std::fs::File>,
}

/// The shared state of one run. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Instrumentation {
    state: Arc<Mutex<RunState>>,
}

impl Instrumentation {
    /// A run that appends each `am instrument -r` block to `log`.
    #[must_use]
    pub fn new(log: Option<std::fs::File>) -> Self {
        Self {
            state: Arc::new(Mutex::new(RunState {
                log,
                ..RunState::default()
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `true` after `instrumentationFinished`.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.lock().finished
    }

    /// Every callback so far.
    #[must_use]
    pub fn events(&self) -> Vec<WatcherEvent> {
        self.lock().events.clone()
    }

    fn push(state: &mut RunState, event: WatcherEvent) {
        if let Some(log) = state.log.as_mut() {
            if let Err(error) = log.write_all(event.text(true).as_bytes()) {
                eprintln!("acos-services: cannot write the instrumentation log: {error}");
                state.log = None;
            }
        }
        state.events.push(event);
    }

    /// `instrumentationStatus` from the app.
    pub fn status(&self, code: i32, results: TextBundle) {
        let mut state = self.lock();
        if !state.finished {
            Self::push(&mut state, WatcherEvent::Status { code, results });
        }
    }

    /// `addInstrumentationResults`: results that the final bundle includes.
    pub fn add_results(&self, results: TextBundle) {
        self.lock().current.extend(results);
    }

    /// `finishInstrumentationLocked`: only the first finish counts.
    pub fn finish(&self, code: i32, results: TextBundle) {
        let mut state = self.lock();
        if state.finished {
            return;
        }
        let mut merged = std::mem::take(&mut state.current);
        merged.extend(results);
        state.finished = true;
        Self::push(&mut state, WatcherEvent::Finished { code, results: merged });
    }

    /// The process died: AOSP finishes the run for it. Returns `true` when the
    /// runner had not finished.
    pub fn process_died(&self) -> bool {
        let crashed = !self.finished();
        self.finish(
            RESULT_CANCELED,
            TextBundle::from([("shortMsg".to_string(), "Process crashed.".to_string())]),
        );
        crashed
    }

    /// `IActivityManager.finishInstrumentation` / `addInstrumentationResults`.
    /// `data` is positioned after the interface token.
    pub fn activity_manager_call(&self, finish: bool, data: &mut Parcel) -> Result<()> {
        data.read_strong_binder()?;
        let code = if finish { data.read_int32()? } else { 0 };
        let results = read_text_bundle(data)?;
        if finish {
            self.finish(code, results);
        } else {
            self.add_results(results);
        }
        Ok(())
    }

    /// The `IInstrumentationWatcher` node of this run.
    #[must_use]
    pub fn watcher(&self) -> Box<dyn ServiceObject> {
        Box::new(Watcher { run: self.clone() })
    }
}

/// `String.valueOf` of a bundle value.
fn java_text(value: &Value) -> String {
    fn list<T: std::fmt::Debug>(items: &Option<Vec<T>>) -> String {
        format!("{items:?}")
    }
    match value {
        Value::Str(text) | Value::Str8(text) => text.clone().unwrap_or_else(|| "null".into()),
        Value::Int(v) => v.to_string(),
        Value::Short(v) => v.to_string(),
        Value::Long(v) => v.to_string(),
        Value::Float(v) => format!("{v:?}"),
        Value::Double(v) => format!("{v:?}"),
        Value::Bool(v) => v.to_string(),
        Value::Byte(v) => v.to_string(),
        Value::Dynamic(DynamicValue::Null) | Value::Unit => "null".into(),
        Value::StringArray(items) => list(items),
        Value::IntArray(items) => list(items),
        other => format!("{other:?}"),
    }
}

/// A `writeTypedObject` `Bundle` as text values. A null bundle is empty.
fn read_text_bundle(data: &mut Parcel) -> Result<TextBundle> {
    if data.read_int32()? == 0 {
        return Ok(TextBundle::new());
    }
    let bundle = crate::parcelable::read_bundle(data)?.unwrap_or_else(Bundle::new);
    Ok(bundle
        .entries
        .iter()
        .map(|(key, value)| (key.clone(), java_text(value)))
        .collect())
}

struct Watcher {
    run: Instrumentation,
}

impl ServiceObject for Watcher {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        _interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if code != 1 {
            return Ok(false);
        }
        if data.read_int32()? != 0 {
            data.read_string16()?;
            data.read_string16()?;
        }
        let status = data.read_int32()?;
        let results = read_text_bundle(data)?;
        self.run.status(status, results);
        reply.reset();
        write_no_exception(reply);
        Ok(true)
    }
}

/// One decoded `IInputManager.injectInputEvent[ToTarget]` request.
#[derive(Debug, Clone, PartialEq)]
pub struct InjectRequest {
    event: InjectedEvent,
    /// `InputEventInjectionSync`.
    pub mode: i32,
    /// The uid that must own the target window, `-1` for any.
    pub target_uid: i32,
}

#[derive(Debug, Clone, PartialEq)]
enum InjectedEvent {
    Key(KeyEvent),
    /// The historical samples, then the current one, in display space.
    Motion(Vec<MotionEvent>),
}

impl InjectRequest {
    /// Decode the request after the interface token.
    pub fn read(data: &mut Parcel, to_target: bool) -> Result<Self> {
        let interface = "android.hardware.input.IInputManager";
        let event = read_injected_event(data, interface, "injectInputEvent")?;
        let bad = |detail: &str| ServiceError::BadRequest {
            interface: interface.into(),
            method: "injectInputEvent".into(),
            detail: detail.into(),
        };
        let mode = data.read_int32()?;
        if !(INJECT_ASYNC..=INJECT_WAIT_FOR_FINISHED).contains(&mode) {
            return Err(bad("mode is invalid"));
        }
        let target_uid = if to_target { data.read_int32()? } else { -1 };
        Ok(Self {
            event,
            mode,
            target_uid,
        })
    }

    /// The `(key_code, action)` of a key event, or `None` for a motion event.
    pub fn key_action(&self) -> Option<(i32, i32)> {
        match &self.event {
            InjectedEvent::Key(event) => Some((event.key_code, event.action)),
            InjectedEvent::Motion(_) => None,
        }
    }

    /// Decode `IUiAutomationConnection.injectInputEvent(InputEvent, boolean
    /// sync, boolean waitForAnimations)`: a typed `InputEvent` followed by two
    /// booleans.
    pub fn read_automation(data: &mut Parcel) -> Result<Self> {
        let interface = "android.app.IUiAutomationConnection";
        let event = read_injected_event(data, interface, "injectInputEvent")?;
        let sync = data.read_bool()?;
        let _wait_for_animations = data.read_bool()?;
        Ok(Self {
            event,
            mode: if sync {
                INJECT_WAIT_FOR_FINISHED
            } else {
                INJECT_ASYNC
            },
            target_uid: -1,
        })
    }
}

fn read_injected_event(data: &mut Parcel, interface: &str, method: &str) -> Result<InjectedEvent> {
    let bad = |detail: &str| ServiceError::BadRequest {
        interface: interface.into(),
        method: method.into(),
        detail: detail.into(),
    };
    if data.read_int32()? == 0 {
        return Err(bad("event must not be null"));
    }
    match data.read_int32()? {
        PARCEL_TOKEN_KEY_EVENT => Ok(InjectedEvent::Key(read_key(data)?)),
        PARCEL_TOKEN_MOTION_EVENT => Ok(InjectedEvent::Motion(
            read_motion(data)?.ok_or_else(|| bad("bad MotionEvent"))?,
        )),
        _ => Err(bad("unknown InputEvent token")),
    }
}

fn read_hmac(data: &mut Parcel) -> Result<[u8; 32]> {
    let bytes = data.read_byte_array()?.unwrap_or_default();
    let mut hmac = [0u8; 32];
    if bytes.len() == hmac.len() {
        hmac.copy_from_slice(&bytes);
    }
    Ok(hmac)
}

/// `KeyEvent.writeToParcel` after the token.
fn read_key(data: &mut Parcel) -> Result<KeyEvent> {
    let event_id = data.read_int32()?;
    let device_id = data.read_int32()?;
    let source = data.read_int32()?;
    let display_id = data.read_int32()?;
    let hmac = read_hmac(data)?;
    let action = data.read_int32()?;
    let key_code = data.read_int32()?;
    let repeat_count = data.read_int32()?;
    let meta_state = data.read_int32()?;
    let scan_code = data.read_int32()?;
    let flags = data.read_int32()?;
    let down_time = data.read_int64()?;
    let event_time = data.read_int64()?;
    data.read_string16()?;
    let mut event = KeyEvent::new(event_id, action, key_code, down_time, event_time);
    event.device_id = device_id;
    event.source = source;
    event.display_id = display_id;
    event.flags = flags;
    event.scan_code = scan_code;
    event.meta_state = meta_state;
    event.repeat_count = repeat_count;
    event.hmac = hmac;
    Ok(event)
}

fn read_transform(data: &mut Parcel) -> Result<Transform> {
    Ok(Transform {
        dsdx: data.read_float()?,
        dtdx: data.read_float()?,
        tx: data.read_float()?,
        dtdy: data.read_float()?,
        dsdy: data.read_float()?,
        ty: data.read_float()?,
    })
}

/// `MotionEvent::writeToParcel` after the token. Returns one event per sample
/// with the coordinates in display space. `None` is a malformed event.
fn read_motion(data: &mut Parcel) -> Result<Option<Vec<MotionEvent>>> {
    let pointer_count = data.read_int32()?;
    let sample_count = data.read_int32()?;
    if !(1..=MAX_POINTERS as i32).contains(&pointer_count)
        || !(1..=MAX_SAMPLES).contains(&sample_count)
    {
        return Ok(None);
    }
    let event_id = data.read_int32()?;
    let device_id = data.read_int32()?;
    let source = data.read_int32()?;
    let display_id = data.read_int32()?;
    let hmac = read_hmac(data)?;
    let action = data.read_int32()?;
    let mut base = MotionEvent::touch(event_id, action, 0, 0, 0.0, 0.0);
    base.device_id = device_id;
    base.source = source;
    base.display_id = display_id;
    base.hmac = hmac;
    base.action_button = data.read_int32()?;
    base.flags = data.read_int32()?;
    base.edge_flags = data.read_int32()?;
    base.meta_state = data.read_int32()?;
    base.button_state = data.read_int32()?;
    base.classification = data.read_byte()? as u8;
    let transform = read_transform(data)?;
    base.x_precision = data.read_float()?;
    base.y_precision = data.read_float()?;
    base.x_cursor_position = data.read_float()?;
    base.y_cursor_position = data.read_float()?;
    read_transform(data)?;
    base.transform = Transform::identity();
    base.raw_transform = Transform::identity();
    base.down_time = data.read_int64()?;
    let mut properties = Vec::with_capacity(pointer_count as usize);
    for _ in 0..pointer_count {
        properties.push(PointerProperties {
            id: data.read_int32()?,
            tool_type: data.read_int32()?,
        });
    }
    let mut samples = Vec::new();
    for _ in 0..sample_count {
        let mut event = base.clone();
        event.event_time = data.read_int64()?;
        event.pointers.clear();
        for properties in &properties {
            let Some(coords) = read_coords(data, &transform)? else {
                return Ok(None);
            };
            event.pointers.push(Pointer {
                properties: *properties,
                coords,
            });
        }
        samples.push(event);
    }
    Ok(Some(samples))
}

/// `PointerCoords::writeToParcel`, moved to display space with `transform`.
fn read_coords(data: &mut Parcel, transform: &Transform) -> Result<Option<PointerCoords>> {
    let parcel_bits = data.read_int64()? as u64;
    let count = parcel_bits.count_ones() as usize;
    if count > MAX_AXES {
        return Ok(None);
    }
    let mut bits = 0u64;
    let mut values = [0.0f32; MAX_AXES];
    let mut index = 0usize;
    for axis in 0..64u32 {
        if parcel_bits & (0x8000_0000_0000_0000u64 >> axis) == 0 {
            continue;
        }
        let value = data.read_float()?;
        if axis as usize >= MAX_AXES {
            return Ok(None);
        }
        bits |= 1u64 << axis;
        values[index] = value;
        index += 1;
    }
    let mut coords = PointerCoords {
        bits,
        values,
        is_resampled: data.read_bool()?,
    };
    if bits & 0b11 == 0b11 {
        let (x, y) = (coords.values[0], coords.values[1]);
        coords.values[0] = transform.dsdx * x + transform.dtdx * y + transform.tx;
        coords.values[1] = transform.dtdy * x + transform.dsdy * y + transform.ty;
    }
    Ok(Some(coords))
}

/// The answer to an injection at the time it is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Injected {
    /// The reply is known now.
    Done(bool),
    /// The caller waits until the window finishes sequence `seq`.
    Pending { token: BinderId, seq: u32 },
}

/// The input half of a run: publishes the events that tests inject.
#[derive(Debug)]
pub struct Injector {
    input: InputHost,
    /// The window that took the current gesture's `ACTION_DOWN`.
    touched: Option<(BinderId, (i32, i32))>,
    last_key_down: Option<(BinderId, KeyEvent, std::time::Instant)>,
}

impl Injector {
    /// An injector that publishes through the Session's input dispatcher.
    #[must_use]
    pub fn new(input: InputHost) -> Self {
        Self {
            input,
            touched: None,
            last_key_down: None,
        }
    }

    /// The window that must receive `request`, and its display origin.
    ///
    /// A gesture stays on the window that took `ACTION_DOWN`. A key goes to
    /// the focused window. AOSP answers `false` when there is no target.
    pub fn target(&mut self, request: &InjectRequest) -> Option<(BinderId, (i32, i32))> {
        let focused = |input: &InputHost| {
            input
                .focused_token()
                .filter(|token| input.is_live(*token))
                .map(|token| (token, (0, 0)))
        };
        let InjectedEvent::Motion(samples) = &request.event else {
            return focused(&self.input);
        };
        let first = &samples[0];
        if first.source & SOURCE_CLASS_POINTER == 0 {
            return focused(&self.input);
        }
        let action = first.action & 0xff;
        if matches!(
            action,
            ACTION_UP | ACTION_MOVE | ACTION_CANCEL | ACTION_POINTER_DOWN | ACTION_POINTER_UP
        ) {
            return self.touched;
        }
        let found = self
            .input
            .touch_target(first.x(0), first.y(0))
            .map(|target| (target.token, target.origin));
        if action == ACTION_DOWN {
            self.touched = found;
        }
        found
    }

    /// `true` when `token` is ready to receive an injected key event.
    #[must_use]
    pub fn target_ready(&self, token: BinderId) -> bool {
        self.input.token_ready(token)
    }

    /// Publish `request` on `token` and say when its caller may continue.
    pub fn publish(
        &mut self,
        request: &InjectRequest,
        (token, origin): (BinderId, (i32, i32)),
    ) -> Injected {
        const META_META_MASK: i32 = 0x0007_0000;
        const KEYCODE_BACK: i32 = 4;
        const KEYCODE_ENTER: i32 = 66;
        const KEYCODE_DEL: i32 = 67;
        const KEYCODE_ESCAPE: i32 = 111;
        const KEYCODE_VIDEO_APP_1: i32 = 289;
        const KEYCODE_DEMO_APP_4: i32 = 304;
        const KEY_ACTION_DOWN: i32 = 0;
        const KEY_ACTION_UP: i32 = 1;
        const FLAG_LONG_PRESS: i32 = 0x80;
        const LONG_PRESS_NS: i64 = 500_000_000;

        if let InjectedEvent::Key(event) = &request.event {
            if (KEYCODE_VIDEO_APP_1..=KEYCODE_DEMO_APP_4).contains(&event.key_code) {
                return Injected::Done(true);
            }
            if (event.meta_state & META_META_MASK) != 0 {
                if event.key_code == KEYCODE_ENTER {
                    return Injected::Done(true);
                }
                if matches!(event.key_code, KEYCODE_DEL | KEYCODE_ESCAPE) {
                    if event.action == KEY_ACTION_DOWN && event.repeat_count == 0 {
                        let mut down = *event;
                        down.key_code = KEYCODE_BACK;
                        down.meta_state = 0;
                        let mut up = down;
                        up.action = KEY_ACTION_UP;
                        let published = {
                            let mut dispatch = self
                                .input
                                .state()
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let _ = dispatch.publish_key_event(token, down);
                            dispatch.publish_key_event(token, up)
                        };
                        return match published {
                            Ok(gesture) => match gesture.dispatches.last() {
                                Some(last) if request.mode == INJECT_WAIT_FOR_FINISHED => {
                                    Injected::Pending {
                                        token,
                                        seq: last.seq,
                                    }
                                }
                                _ => Injected::Done(true),
                            },
                            Err(_) => Injected::Done(false),
                        };
                    }
                    return Injected::Done(true);
                }
            }
        }

        let synthetic_long_press = if let InjectedEvent::Key(event) = &request.event {
            if event.action == KEY_ACTION_DOWN {
                if event.repeat_count == 0 {
                    self.last_key_down = Some((token, *event, std::time::Instant::now()));
                } else {
                    self.last_key_down = None;
                }
                None
            } else if event.action == KEY_ACTION_UP {
                let held = self.last_key_down.take();
                held.and_then(|(down_token, down, down_at)| {
                    let event_elapsed = event.event_time.saturating_sub(down.event_time);
                    let wall_elapsed = down_at.elapsed().as_nanos() as i64;
                    if down_token == token
                        && down.key_code == event.key_code
                        && (event_elapsed >= LONG_PRESS_NS || wall_elapsed >= LONG_PRESS_NS)
                    {
                        let mut repeat = down;
                        repeat.repeat_count = 1;
                        repeat.flags |= FLAG_LONG_PRESS;
                        repeat.event_time = down.event_time.saturating_add(LONG_PRESS_NS);
                        Some(repeat)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        } else {
            None
        };

        let watchers = match &request.event {
            InjectedEvent::Motion(samples)
                if !samples.is_empty() && (samples[0].action & 0xff) == ACTION_DOWN =>
            {
                self.input
                    .outside_touch_targets(samples[0].x(0), samples[0].y(0), token)
            }
            _ => Vec::new(),
        };
        let published = {
            let mut dispatch = self
                .input
                .state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match &request.event {
                InjectedEvent::Key(event) => {
                    if let Some(repeat) = synthetic_long_press {
                        let _ = dispatch.publish_key_event(token, repeat);
                    }
                    let mut ev = *event;
                    if ev.action == KEY_ACTION_DOWN && ev.repeat_count == 1 {
                        ev.flags |= FLAG_LONG_PRESS;
                    }
                    dispatch.publish_key_event(token, ev)
                }
                InjectedEvent::Motion(samples) => {
                    for (watcher_token, watcher_origin) in watchers {
                        let mut outside = samples[0].clone();
                        outside.action = crate::input_channel::ACTION_OUTSIDE;
                        outside.transform.tx = -watcher_origin.0 as f32;
                        outside.transform.ty = -watcher_origin.1 as f32;
                        let _ = dispatch.inject_motion_series(watcher_token, &[outside]);
                    }
                    let events: Vec<_> = samples
                        .iter()
                        .map(|sample| {
                            let mut event = sample.clone();
                            event.transform.tx = -origin.0 as f32;
                            event.transform.ty = -origin.1 as f32;
                            event
                        })
                        .collect();
                    dispatch.inject_motion_series(token, &events)
                }
            }
        };
        if let InjectedEvent::Motion(samples) = &request.event {
            if matches!(samples[0].action & 0xff, ACTION_UP | ACTION_CANCEL) {
                self.touched = None;
            }
        }
        match published {
            Ok(gesture) => match gesture.dispatches.last() {
                Some(last) if request.mode == INJECT_WAIT_FOR_FINISHED => Injected::Pending {
                    token,
                    seq: last.seq,
                },
                _ => Injected::Done(true),
            },
            Err(error) => {
                eprintln!("acos-services: injected input was not published: {error}");
                Injected::Done(false)
            }
        }
    }

    /// `true` when the window finished sequence `seq`, or the window is gone.
    pub fn is_finished(&self, token: BinderId, seq: u32) -> bool {
        let _ = crate::ime::service_pending_keys();
        let mut dispatch = self
            .input
            .state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = dispatch.drain_acks(token);
        !dispatch.is_pending(token, seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_motion_event_is_read_in_display_space_with_its_history() {
        let mut data = Parcel::new();
        data.write_int32(1);
        data.write_int32(PARCEL_TOKEN_MOTION_EVENT);
        for value in [1, 2, 9, 0, 0x1002, 0] {
            data.write_int32(value);
        }
        data.write_byte_array(None).unwrap();
        for value in [2, 0, 0, 0, 0, 0] {
            data.write_int32(value);
        }
        data.write_byte(0);
        for value in [1.0, 0.0, 100.0, 0.0, 1.0, 200.0] {
            data.write_float(value);
        }
        for value in [1.0, 1.0, f32::NAN, f32::NAN] {
            data.write_float(value);
        }
        for value in [1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            data.write_float(value);
        }
        data.write_int64(10);
        data.write_int32(0);
        data.write_int32(1);
        for (time, x, y) in [(11, 5.0, 6.0), (12, 7.0, 8.0)] {
            data.write_int64(time);
            data.write_int64(0xe000_0000_0000_0000_u64 as i64);
            for value in [x, y, 1.0] {
                data.write_float(value);
            }
            data.write_bool(false);
        }
        data.write_int32(INJECT_WAIT_FOR_FINISHED);
        data.write_int32(10_123);
        data.set_data_position(0);

        let request = InjectRequest::read(&mut data, true).expect("decode");
        assert_eq!(
            (request.mode, request.target_uid),
            (INJECT_WAIT_FOR_FINISHED, 10_123)
        );
        let InjectedEvent::Motion(samples) = &request.event else {
            panic!("not a motion event");
        };
        let read: Vec<_> = samples
            .iter()
            .map(|s| (s.event_time, s.down_time, s.action, s.x(0), s.y(0)))
            .collect();
        assert_eq!(read, [(11, 10, 2, 105.0, 206.0), (12, 10, 2, 107.0, 208.0)]);
    }

    fn test_status(code: i32, keys: &[(&str, &str)]) -> WatcherEvent {
        WatcherEvent::Status {
            code,
            results: keys
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }

    fn finished_report(statuses: &[WatcherEvent], args: &[(&str, &str)]) -> Report {
        let mut events = statuses.to_vec();
        events.push(WatcherEvent::Finished {
            code: RESULT_OK,
            results: TextBundle::new(),
        });
        let args: Vec<(String, String)> = args
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        let plan = Plan {
            package: "p.test".into(),
            class: "R".into(),
            target_package: "p".into(),
        };
        Report::new(&plan, RunOutcome::Finished, &events, &args)
    }

    const NAMED: [(&str, &str); 3] = [("class", "A"), ("test", "a"), ("numtests", "1")];

    #[test]
    fn a_runner_that_only_lists_the_tests_is_never_a_pass() {
        let green = [test_status(1, &NAMED), test_status(0, &NAMED)];
        for args in [
            &[("log", "true")][..],
            &[("log", "TRUE")],
            &[("log", "false"), ("log", "true")],
            &[("listTestsForOrchestrator", "true")],
        ] {
            let report = finished_report(&green, args);
            assert!(!report.passed, "{args:?}");
            assert_eq!(report.tests[0].status, TestStatus::Listed);
            assert_eq!(report.count(TestStatus::Passed), 0);
            assert!(report.reason.unwrap().starts_with("listed, not run"));
        }
        for args in [&[][..], &[("log", "false")], &[("log", "1")], &[("numShards", "2")]] {
            let report = finished_report(&green, args);
            assert!(report.passed, "{args:?}: {:?}", report.reason);
            assert_eq!(report.tests[0].status, TestStatus::Passed);
        }
    }

    #[test]
    fn a_failure_status_without_a_test_name_is_an_error() {
        let green = [test_status(1, &NAMED), test_status(0, &NAMED)];
        for code in [-1, -2] {
            for keys in [
                &[("stack", "boom")][..],
                &[("class", "A"), ("stack", "boom")],
                &[("test", "a")],
            ] {
                let mut events = green.to_vec();
                events.push(test_status(code, keys));
                let report = finished_report(&events, &[]);
                assert!(!report.passed, "{code} {keys:?}");
                assert_eq!(report.count(TestStatus::Error), 1);
                assert!(report.tests[1].stack.is_some());
            }
        }
        let mut events = green.to_vec();
        events.push(test_status(0, &[("stream", ".")]));
        events.push(test_status(2, &[("metric", "1")]));
        assert!(finished_report(&events, &[]).passed);
    }
}

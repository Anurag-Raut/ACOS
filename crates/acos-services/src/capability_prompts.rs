//! v0.6.1: On-demand capability prompts for both interactive humans (`acos view`)
//! and agents (MCP / CLI).
//!
//! ACOS keeps optional modules `off` by default (ADR-0029) so idle memory and
//! boot latency stay unaffected, except launch auto-attach of
//! `system.permissions` and `webview` when the APK needs them (ADR-0029
//! amendment 2026-12-16). When an app hits a missing capability — an
//! unhandled `android.settings.*` intent, an unattached binder service
//! tombstone, or a captured external intent (such as a Google Play Store link)
//! — this broker records a structured, bounded [`CapabilityPrompt`] describing
//! what the app asked for and the exact explicit options to turn it on (or why
//! it is intentionally outside ACOS's scope).
//!
//! Apart from that launch auto-attach, modules are never auto-attached by
//! prompts: every enable action is an explicit user click or agent tool call,
//! preserving zero-false-pass guarantees. An explicit `off` spec always wins
//! over auto-attach.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{json, Value};

use crate::ams::IntentFacts;
use crate::intents::CapturedIntent;
use crate::module::{AttachMode, Profile};

/// Maximum prompts retained in a session's ring buffer.
pub const MAX_PROMPTS: usize = 32;
/// Maximum failed intents retained for one-click / agent replay after attach.
pub const MAX_SAVED_INTENTS: usize = 16;
/// Deduplication window for identical binder tombstone hits (ms).
const TOMBSTONE_DEDUP_MS: u64 = 3_000;

/// What triggered a [`CapabilityPrompt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptTrigger {
    /// An `android.settings.*` intent failed with `START_NOT_FOUND` while
    /// `system.settings` was not installed/attached.
    IntentNotFound,
    /// A binder transaction hit an unattached module's tombstone.
    ServiceTombstone,
    /// An implicit external intent (`VIEW`, `SEND`, `PICK`, `GET_CONTENT`) was
    /// captured by [`crate::intents::IntentState`].
    IntentCaptured,
    /// The app probed Google Play services / the Play Store / the GSF and ACOS
    /// answered "absent", exactly as a phone without GMS would
    /// (`docs/PLAY_SERVICES_PLAN.md`, slice S3). Info only: no module fakes it.
    GmsProbed,
}

impl PromptTrigger {
    /// Wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntentNotFound => "intent_not_found",
            Self::ServiceTombstone => "service_tombstone",
            Self::IntentCaptured => "intent_captured",
            Self::GmsProbed => "gms_probed",
        }
    }
}

/// How an option can be acted upon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOptionKind {
    /// Can be enabled immediately on the live session with no restart.
    HotAttach,
    /// Requires relaunching the session with the named module(s).
    RelaunchRequired,
    /// Informational / non-mutating (e.g. copy captured URL or `--extra-apk` hint).
    InfoOnly,
    /// Interactive file/photo upload fulfilling a captured picker intent via
    /// `content://com.acos.picker/...`.
    FilePicker,
    /// Cancel a captured picker intent (`RESULT_CANCELED`).
    CancelPicker,
}

impl PromptOptionKind {
    /// Wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HotAttach => "hot_attach",
            Self::RelaunchRequired => "relaunch_required",
            Self::InfoOnly => "info_only",
            Self::FilePicker => "file_picker",
            Self::CancelPicker => "cancel_picker",
        }
    }
}

/// One module attach step inside a [`PromptOption`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleAttachSpec {
    /// Module id (e.g. `"system.settings"`, `"accessibility"`).
    pub id: String,
    /// Profile name (e.g. `"real"`, `"scripted"`).
    pub profile: String,
}

impl ModuleAttachSpec {
    /// Serialize for MCP/CLI/live-view wire JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "profile": self.profile,
        })
    }
}

/// Optional follow-up module control call (e.g. `accessibility.enable`).
#[derive(Debug, Clone, PartialEq)]
pub struct ControlSpec {
    /// Module id.
    pub module: String,
    /// Module control op name.
    pub op: String,
    /// Control arguments JSON.
    pub args: Value,
}

impl ControlSpec {
    /// Serialize for MCP/CLI/live-view wire JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "module": self.module,
            "op": self.op,
            "args": self.args,
        })
    }
}

/// One explicit action presented to a human or agent.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptOption {
    /// Stable option id (e.g. `"enable_and_open_settings"`).
    pub id: String,
    /// Button / menu label for interactive UI.
    pub label: String,
    /// Whether this can run live, needs a relaunch, or is info-only.
    pub kind: PromptOptionKind,
    /// Modules to attach in order.
    pub modules: Vec<ModuleAttachSpec>,
    /// Optional module control op to run after attach.
    pub control: Option<ControlSpec>,
    /// Saved intent id to replay after attaching modules.
    pub replay_intent: Option<u64>,
    /// Optional URL (for captured `VIEW` intents).
    pub url: Option<String>,
    /// Captured intent sequence number (for `FilePicker` / `CancelPicker`).
    pub capture_seq: Option<u64>,
    /// Optional MIME filter hint for `<input type="file" accept="...">`.
    pub accept: Option<String>,
}

impl PromptOption {
    /// Serialize for MCP/CLI/live-view wire JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("label".into(), json!(self.label));
        obj.insert("kind".into(), json!(self.kind.as_str()));
        if !self.modules.is_empty() {
            obj.insert(
                "modules".into(),
                json!(self.modules.iter().map(ModuleAttachSpec::to_json).collect::<Vec<_>>()),
            );
        }
        if let Some(control) = &self.control {
            obj.insert("control".into(), control.to_json());
        }
        if let Some(replay_id) = self.replay_intent {
            obj.insert("replay_intent".into(), json!(replay_id));
        }
        if let Some(url) = &self.url {
            obj.insert("url".into(), json!(url));
        }
        if let Some(seq) = self.capture_seq {
            obj.insert("capture_seq".into(), json!(seq));
        }
        if let Some(accept) = &self.accept {
            obj.insert("accept".into(), json!(accept));
        }
        Value::Object(obj)
    }
}

/// One capability-miss or external-intent prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityPrompt {
    /// Monotonic 1-based sequence number per session.
    pub seq: u64,
    /// Host wall clock timestamp (ms since epoch).
    pub utc_ms: u64,
    /// Why this prompt was emitted.
    pub trigger: PromptTrigger,
    /// Exact intent action / service name / captured URI the app requested.
    pub request: String,
    /// Short headline for interactive display.
    pub title: String,
    /// Plain explanation naming what is off and how to enable or test it.
    pub message: String,
    /// Explicit actions available to the human or agent.
    pub options: Vec<PromptOption>,
}

impl CapabilityPrompt {
    /// Serialize for MCP/CLI/live-view wire JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "utc_ms": self.utc_ms,
            "trigger": self.trigger.as_str(),
            "request": self.request,
            "title": self.title,
            "message": self.message,
            "options": self.options.iter().map(PromptOption::to_json).collect::<Vec<_>>(),
        })
    }
}

/// A failed `startActivity` intent saved so it can be replayed once the needed
/// module (`system.settings`) is hot-attached.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedIntent {
    /// Monotonic 1-based saved intent id.
    pub id: u64,
    /// Original parsed intent facts.
    pub intent: IntentFacts,
    /// Original `startFlags`.
    pub flags: i32,
    /// Original `resultTo` binder token.
    pub result_to: u64,
    /// Original `requestCode`.
    pub request_code: i32,
    /// Original `resultWho`.
    pub result_who: Option<String>,
    /// Original calling process tag.
    pub caller_tag: Option<u32>,
}

/// Every `android.settings.*` action handled by `system.settings:real`.
pub const SETTINGS_ACTIONS: &[&str] = &[
    "android.settings.SETTINGS",
    "android.settings.WIFI_SETTINGS",
    "android.settings.APPLICATION_DETAILS_SETTINGS",
    "android.settings.ACCESSIBILITY_SETTINGS",
    "android.settings.action.MANAGE_OVERLAY_PERMISSION",
    "android.settings.APP_NOTIFICATION_SETTINGS",
    "android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION",
    "android.settings.MANAGE_ALL_FILES_ACCESS_PERMISSION",
    "android.settings.MANAGE_DEFAULT_APPS_SETTINGS",
    "android.settings.INPUT_METHOD_SETTINGS",
];

/// Whether `com.android.settings` (`system.settings:real`) handles `action`.
#[must_use]
pub fn settings_action_supported(action: &str) -> bool {
    SETTINGS_ACTIONS.contains(&action)
}

/// Short human-readable title for a supported `android.settings.*` action.
#[must_use]
pub fn settings_action_title(action: &str) -> &'static str {
    match action {
        "android.settings.ACCESSIBILITY_SETTINGS" => "Accessibility Settings",
        "android.settings.WIFI_SETTINGS" => "Wi-Fi Settings",
        "android.settings.APPLICATION_DETAILS_SETTINGS" => "App Info Settings",
        "android.settings.action.MANAGE_OVERLAY_PERMISSION" => "Display Over Other Apps",
        "android.settings.APP_NOTIFICATION_SETTINGS" => "App Notification Settings",
        "android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION" => "All Files Access",
        "android.settings.MANAGE_ALL_FILES_ACCESS_PERMISSION" => "All Files Access",
        "android.settings.MANAGE_DEFAULT_APPS_SETTINGS" => "Default Apps Settings",
        "android.settings.INPUT_METHOD_SETTINGS" => "Input Method Settings",
        _ => "System Settings",
    }
}

/// Extract the target Android package name from a Play Store or `market://` URI.
///
/// Recognizes:
/// - `https://play.google.com/store/apps/details?id=com.ichi2.anki`
/// - `http://play.google.com/store/apps/details?id=com.ichi2.anki&...`
/// - `market://details?id=com.ichi2.anki`
#[must_use]
pub fn parse_store_package(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let is_store = trimmed.starts_with("market://details")
        || trimmed.starts_with("https://play.google.com/store/apps/details")
        || trimmed.starts_with("http://play.google.com/store/apps/details");
    if !is_store {
        return None;
    }
    let query = trimmed.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if key == "id" && !value.is_empty() && is_valid_package_id(value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn is_valid_package_id(value: &str) -> bool {
    value.contains('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

/// The packages whose absence ACOS answers honestly and counts as a probe: Google
/// Play services, the Play Store and the Google Services Framework.
pub const GMS_PACKAGES: [&str; 3] = [
    "com.google.android.gms",
    "com.android.vending",
    "com.google.android.gsf",
];

/// Action prefixes of the GMS / Play Store service surface (FCM and instance-ID
/// registration, GMS client services, Play billing, Play Core).
pub const GMS_ACTION_PREFIXES: [&str; 6] = [
    "com.google.android.gms.",
    "com.google.android.c2dm.",
    "com.google.android.gsf.",
    "com.google.iid.",
    "com.android.vending.",
    "com.google.android.finsky.",
];

/// Most distinct package or action names one session's probe log keeps.
const MAX_GMS_KEYS: usize = 64;

/// Whether `package` is one of [`GMS_PACKAGES`].
#[must_use]
pub fn is_gms_package(package: &str) -> bool {
    GMS_PACKAGES.contains(&package)
}

/// Whether `action` belongs to the GMS / Play Store service surface.
#[must_use]
pub fn is_gms_action(action: &str) -> bool {
    GMS_ACTION_PREFIXES.iter().any(|p| action.starts_with(p))
}

/// Whether a `ContentProvider` authority belongs to GMS or the GSF
/// (`com.google.android.gsf.gservices`, `com.google.android.gms.*`).
#[must_use]
pub fn is_gms_authority(authority: &str) -> bool {
    authority.starts_with("com.google.android.gms.")
        || authority.starts_with("com.google.android.gsf.")
}

/// Counts of the Google Play services probes ACOS answered "absent"
/// (`gms_probed`). Bounded: at most [`MAX_GMS_KEYS`] distinct names per map.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GmsProbeLog {
    /// Total probes answered absent.
    pub total: u64,
    /// Probes by GMS package (`com.google.android.gms`, ...).
    pub packages: BTreeMap<String, u64>,
    /// Probes by GMS action (`com.google.android.c2dm.intent.REGISTER`, ...).
    pub actions: BTreeMap<String, u64>,
    /// Probes by Android API (`getPackageInfo`, `bindService`, ...).
    pub apis: BTreeMap<String, u64>,
}

impl GmsProbeLog {
    fn bump(map: &mut BTreeMap<String, u64>, key: &str) {
        if let Some(count) = map.get_mut(key) {
            *count += 1;
        } else if map.len() < MAX_GMS_KEYS {
            map.insert(key.to_string(), 1);
        }
    }

    /// Wire JSON (`{total, packages, actions, apis, answered}`), or `None` when
    /// nothing was probed so a normal session carries no extra field.
    #[must_use]
    pub fn to_json(&self) -> Option<Value> {
        (self.total > 0).then(|| {
            json!({
                "total": self.total,
                "packages": self.packages,
                "actions": self.actions,
                "apis": self.apis,
                "answered": "absent",
            })
        })
    }

    /// One verdict note naming what the app asked about.
    #[must_use]
    pub fn verdict_note(&self) -> Option<String> {
        if self.total == 0 {
            return None;
        }
        let names = |map: &BTreeMap<String, u64>| {
            map.iter()
                .map(|(k, v)| format!("{k} x{v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut what = Vec::new();
        if !self.packages.is_empty() {
            what.push(format!("packages [{}]", names(&self.packages)));
        }
        if !self.actions.is_empty() {
            what.push(format!("actions [{}]", names(&self.actions)));
        }
        Some(format!(
            "gms_probed: the app probed Google Play services {} time(s) ({}); ACOS answered \"absent\", as a phone without GMS would. Nothing was faked: a flow that hard-requires GMS shows its own error path.",
            self.total,
            what.join("; "),
        ))
    }
}

/// Per-session bounded buffer of capability prompts and replayable intents.
#[derive(Debug, Default)]
pub struct CapabilityPromptState {
    next_seq: u64,
    next_intent_id: u64,
    prompts: VecDeque<CapabilityPrompt>,
    saved_intents: VecDeque<SavedIntent>,
    gms: GmsProbeLog,
    gms_prompted: bool,
}

impl CapabilityPromptState {
    /// Create an empty state (zero allocations until a prompt is recorded).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The latest prompt sequence number (0 if none recorded yet).
    #[must_use]
    pub fn cursor(&self) -> u64 {
        self.next_seq
    }

    /// Prompts recorded strictly after `after_seq`, oldest first.
    #[must_use]
    pub fn since(&self, after_seq: u64) -> Vec<CapabilityPrompt> {
        self.prompts
            .iter()
            .filter(|p| p.seq > after_seq)
            .cloned()
            .collect()
    }

    /// Up to `limit` most recent prompts, oldest first.
    #[must_use]
    pub fn recent(&self, limit: usize) -> Vec<CapabilityPrompt> {
        if limit == 0 || self.prompts.is_empty() {
            return Vec::new();
        }
        let skip = self.prompts.len().saturating_sub(limit);
        self.prompts.iter().skip(skip).cloned().collect()
    }

    /// The Google Play services probes answered "absent" so far.
    #[must_use]
    pub fn gms_probes(&self) -> &GmsProbeLog {
        &self.gms
    }

    /// Record one probe of a GMS package (`getPackageInfo`, `checkSignatures`,
    /// ...) that ACOS answered "not installed". The first probe of a session
    /// raises one `info_only` prompt; later probes only update the counters
    /// (`services status` and the verdict carry them), so a chatty library
    /// cannot flood the prompt buffer.
    pub fn record_gms_package_probe(
        &mut self,
        api: &str,
        package: &str,
        now_ms: u64,
    ) -> Option<CapabilityPrompt> {
        if !is_gms_package(package) {
            return None;
        }
        self.gms.total += 1;
        GmsProbeLog::bump(&mut self.gms.packages, package);
        GmsProbeLog::bump(&mut self.gms.apis, api);
        self.gms_prompt_once(api, package, now_ms)
    }

    /// Record a content-provider authority lookup of GMS / GSF that found nothing.
    pub fn record_gms_authority_probe(
        &mut self,
        authority: &str,
        now_ms: u64,
    ) -> Option<CapabilityPrompt> {
        if !is_gms_authority(authority) {
            return None;
        }
        self.gms.total += 1;
        let package = if authority.starts_with("com.google.android.gsf.") {
            "com.google.android.gsf"
        } else {
            "com.google.android.gms"
        };
        GmsProbeLog::bump(&mut self.gms.packages, package);
        GmsProbeLog::bump(&mut self.gms.apis, "resolveContentProvider");
        self.gms_prompt_once("resolveContentProvider", authority, now_ms)
    }

    /// Record an intent (service bind/start/stop, service/receiver/activity
    /// query, activity launch) aimed at GMS that matched nothing. Counted when
    /// the intent names a GMS package (`setPackage` / component) or carries a
    /// GMS action.
    ///
    /// `installed` says whether a package is installed in the session: a GMS
    /// package that **is** installed (an `--extra-apk` microG, say) was not
    /// answered "absent", so that probe is not counted.
    pub fn record_gms_intent_probe(
        &mut self,
        intent: &IntentFacts,
        now_ms: u64,
        installed: impl Fn(&str) -> bool,
    ) -> Option<CapabilityPrompt> {
        let package = intent
            .component
            .as_ref()
            .map(|(package, _)| package.as_str())
            .or(intent.package.as_deref())
            .filter(|p| is_gms_package(p));
        if package.is_some_and(&installed) {
            return None;
        }
        let action = intent.action.as_deref().filter(|a| is_gms_action(a));
        if package.is_none() && action.is_none() {
            return None;
        }
        self.gms.total += 1;
        if let Some(package) = package {
            GmsProbeLog::bump(&mut self.gms.packages, package);
        }
        if let Some(action) = action {
            GmsProbeLog::bump(&mut self.gms.actions, action);
        }
        let request = action.or(package).unwrap_or_default().to_string();
        self.gms_prompt_once("intent", &request, now_ms)
    }

    fn gms_prompt_once(
        &mut self,
        api: &str,
        request: &str,
        now_ms: u64,
    ) -> Option<CapabilityPrompt> {
        if self.gms_prompted {
            return None;
        }
        self.gms_prompted = true;
        self.next_seq += 1;
        let prompt = CapabilityPrompt {
            seq: self.next_seq,
            utc_ms: now_ms,
            trigger: PromptTrigger::GmsProbed,
            request: format!("{api} {request}"),
            title: "Google Play services probed (absent)".into(),
            message: "App probed Google Play services; ACOS answered absent, as a phone without GMS would. \
                      Nothing was faked, and absence is the default. ACOS also has an optional scripted `gms` \
                      module (`stub`/`scripted`) for FCM token and push tests; it is not real Google Play \
                      services and never spoofs signatures. An app that hard-requires GMS still shows its own \
                      error path. Counts are in `services status` (`gms_probed`) and the verdict notes."
                .into(),
            options: vec![PromptOption {
                id: "none_required".into(),
                label: "No action needed: absent is the honest answer".into(),
                kind: PromptOptionKind::InfoOnly,
                modules: Vec::new(),
                control: None,
                replay_intent: None,
                url: None,
                capture_seq: None,
                accept: None,
            }],
        };
        Some(self.push_prompt(prompt))
    }

    /// Look up a saved intent by id for replay.
    #[must_use]
    pub fn saved_intent(&self, intent_id: u64) -> Option<SavedIntent> {
        self.saved_intents
            .iter()
            .find(|s| s.id == intent_id)
            .cloned()
    }

    fn push_prompt(&mut self, prompt: CapabilityPrompt) -> CapabilityPrompt {
        while self.prompts.len() >= MAX_PROMPTS {
            self.prompts.pop_front();
        }
        self.prompts.push_back(prompt.clone());
        prompt
    }

    fn save_intent(
        &mut self,
        intent: &IntentFacts,
        flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        caller_tag: Option<u32>,
    ) -> u64 {
        self.next_intent_id += 1;
        let id = self.next_intent_id;
        while self.saved_intents.len() >= MAX_SAVED_INTENTS {
            self.saved_intents.pop_front();
        }
        self.saved_intents.push_back(SavedIntent {
            id,
            intent: intent.clone(),
            flags,
            result_to,
            request_code,
            result_who,
            caller_tag,
        });
        id
    }

    /// Record an unhandled `android.settings.*` intent that `system.settings`
    /// can satisfy once attached.
    #[allow(clippy::too_many_arguments)]
    pub fn record_settings_intent_miss(
        &mut self,
        intent: &IntentFacts,
        flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        caller_tag: Option<u32>,
        installed_a11y_services: &[String],
        now_ms: u64,
    ) -> CapabilityPrompt {
        let action = intent
            .action
            .as_deref()
            .unwrap_or("android.settings.SETTINGS");
        let intent_id = self.save_intent(
            intent,
            flags,
            result_to,
            request_code,
            result_who,
            caller_tag,
        );
        let screen = settings_action_title(action);
        let is_a11y = action == "android.settings.ACCESSIBILITY_SETTINGS";

        let mut options = Vec::new();
        if is_a11y {
            options.push(PromptOption {
                id: "enable_and_open_settings".into(),
                label: "Turn on & Open Settings".into(),
                kind: PromptOptionKind::HotAttach,
                modules: vec![
                    ModuleAttachSpec {
                        id: crate::modules::settings::MODULE_ID.into(),
                        profile: Profile::Real.as_str().into(),
                    },
                    ModuleAttachSpec {
                        id: crate::modules::accessibility::MODULE_ID.into(),
                        profile: Profile::Real.as_str().into(),
                    },
                ],
                control: None,
                replay_intent: Some(intent_id),
                url: None,
                capture_seq: None,
                accept: None,
            });
            if !installed_a11y_services.is_empty() {
                options.push(PromptOption {
                    id: "enable_accessibility_direct".into(),
                    label: "Enable Accessibility directly".into(),
                    kind: PromptOptionKind::HotAttach,
                    modules: vec![ModuleAttachSpec {
                        id: crate::modules::accessibility::MODULE_ID.into(),
                        profile: Profile::Real.as_str().into(),
                    }],
                    control: Some(ControlSpec {
                        module: crate::modules::accessibility::MODULE_ID.into(),
                        op: "enable".into(),
                        args: json!({ "services": installed_a11y_services }),
                    }),
                    replay_intent: None,
                    url: None,
                    capture_seq: None,
                    accept: None,
                });
            }
        } else {
            options.push(PromptOption {
                id: "enable_and_open_settings".into(),
                label: "Turn on & Open Settings".into(),
                kind: PromptOptionKind::HotAttach,
                modules: vec![ModuleAttachSpec {
                    id: crate::modules::settings::MODULE_ID.into(),
                    profile: Profile::Real.as_str().into(),
                }],
                control: None,
                replay_intent: Some(intent_id),
                url: None,
                capture_seq: None,
                accept: None,
            });
        }

        let message = if is_a11y {
            format!(
                "App requested {action}. Turn on `system.settings` and `accessibility` to open {screen} and toggle accessibility services."
            )
        } else {
            format!(
                "App requested {action}. Turn on `system.settings` to open {screen}."
            )
        };

        self.next_seq += 1;
        let prompt = CapabilityPrompt {
            seq: self.next_seq,
            utc_ms: now_ms,
            trigger: PromptTrigger::IntentNotFound,
            request: action.to_string(),
            title: format!("{screen} is turned off"),
            message,
            options,
        };
        self.push_prompt(prompt)
    }

    /// Record a hit on an unattached module's binder tombstone, deduplicating
    /// rapid repeats for the same module within [`TOMBSTONE_DEDUP_MS`].
    pub fn record_tombstone_hit(
        &mut self,
        service: &str,
        module_id: &str,
        attach_mode: AttachMode,
        default_profile: Profile,
        now_ms: u64,
    ) -> Option<CapabilityPrompt> {
        let request = format!("{service} ({module_id})");
        if let Some(last) = self.prompts.iter().rev().find(|p| {
            p.trigger == PromptTrigger::ServiceTombstone && p.request == request
        }) {
            if now_ms.saturating_sub(last.utc_ms) < TOMBSTONE_DEDUP_MS {
                return None;
            }
        }

        let kind = match attach_mode {
            AttachMode::Hot => PromptOptionKind::HotAttach,
            AttachMode::AtLaunch => PromptOptionKind::RelaunchRequired,
        };
        let label = match attach_mode {
            AttachMode::Hot => format!("Turn on {module_id}"),
            AttachMode::AtLaunch => format!("Requires relaunch with --service {module_id}:{}", default_profile.as_str()),
        };
        let message = match attach_mode {
            AttachMode::Hot => format!(
                "App called Android service `{service}`, which is off. Turn on `{module_id}` ({}) to enable it live.",
                default_profile.as_str()
            ),
            AttachMode::AtLaunch => format!(
                "App called Android service `{service}`, which is off. Relaunch with `--service {module_id}:{}` to enable it.",
                default_profile.as_str()
            ),
        };

        self.next_seq += 1;
        let prompt = CapabilityPrompt {
            seq: self.next_seq,
            utc_ms: now_ms,
            trigger: PromptTrigger::ServiceTombstone,
            request,
            title: format!("Module `{module_id}` is turned off"),
            message,
            options: vec![PromptOption {
                id: format!("attach_{}", module_id.replace('.', "_")),
                label,
                kind,
                modules: vec![ModuleAttachSpec {
                    id: module_id.to_string(),
                    profile: default_profile.as_str().to_string(),
                }],
                control: None,
                replay_intent: None,
                url: None,
                capture_seq: None,
                accept: None,
            }],
        };
        Some(self.push_prompt(prompt))
    }

    /// Record a picker action ACOS cannot serve, so the agent and human see a
    /// clear refusal instead of a generic missing activity.
    pub fn record_unsupported_picker(&mut self, action: &str, now_ms: u64) -> CapabilityPrompt {
        self.next_seq += 1;
        let prompt = CapabilityPrompt {
            seq: self.next_seq,
            utc_ms: now_ms,
            trigger: PromptTrigger::IntentNotFound,
            request: action.to_string(),
            title: "Directory tree picker unsupported".into(),
            message: format!(
                "App requested {action}. ACOS has no DocumentsUI directory tree provider and does not return a tree URI; use ACTION_OPEN_DOCUMENT, ACTION_CREATE_DOCUMENT, GET_CONTENT, PICK or PICK_IMAGES with pick_file for single files."
            ),
            options: vec![PromptOption {
                id: "use_file_picker".into(),
                label: "Use a single-file picker instead".into(),
                kind: PromptOptionKind::InfoOnly,
                modules: Vec::new(),
                control: None,
                replay_intent: None,
                url: None,
                capture_seq: None,
                accept: None,
            }],
        };
        self.push_prompt(prompt)
    }

    /// Record an external intent captured by [`crate::intents::IntentState`].
    pub fn record_captured_intent(&mut self, record: &CapturedIntent) -> CapabilityPrompt {
        let data = record.data.as_deref().unwrap_or("");
        // A plain `startActivity` has no result recipient, so neither choosing
        // a file nor cancelling could ever reach the app.
        let (title, message, options) = if record.is_picker() && record.for_result {
            let accept = record.picker_accept_hint();
            let mime_desc = accept.as_deref().unwrap_or("*/*");
            let eff_action = record.effective_action();
            let title = if record.is_create_document() {
                "Save Document requested".to_string()
            } else {
                "File / Photo Picker requested".to_string()
            };
            let message = format!(
                "App requested `{eff_action}` (type `{mime_desc}`). Choose a host file to return as `content://com.acos.picker/...`, or cancel the picker."
            );
            (
                title,
                message,
                vec![
                    PromptOption {
                        id: "pick_file".into(),
                        label: "Choose file…".into(),
                        kind: PromptOptionKind::FilePicker,
                        modules: Vec::new(),
                        control: None,
                        replay_intent: None,
                        url: None,
                        capture_seq: Some(record.seq),
                        accept,
                    },
                    PromptOption {
                        id: "cancel_picker".into(),
                        label: "Cancel picker".into(),
                        kind: PromptOptionKind::CancelPicker,
                        modules: Vec::new(),
                        control: None,
                        replay_intent: None,
                        url: None,
                        capture_seq: Some(record.seq),
                        accept: None,
                    },
                ],
            )
        } else if let Some(pkg) = parse_store_package(data) {
            (
                format!("Store link captured ({pkg})"),
                format!(
                    "App tried to open Google Play for `{pkg}`. ACOS has no Play Store — relaunch with `--extra-apk <{pkg}.apk>` to test with it installed."
                ),
                vec![PromptOption {
                    id: "copy_url".into(),
                    label: "Copy store URL".into(),
                    kind: PromptOptionKind::InfoOnly,
                    modules: Vec::new(),
                    control: None,
                    replay_intent: None,
                    url: Some(data.to_string()),
                    capture_seq: None,
                    accept: None,
                }],
            )
        } else {
            let target_desc = if !data.is_empty() {
                data.to_string()
            } else if let Some(mime) = record.mime_type.as_deref() {
                mime.to_string()
            } else {
                "(no data)".to_string()
            };
            let mut opts = Vec::new();
            if !data.is_empty() {
                opts.push(PromptOption {
                    id: "copy_url".into(),
                    label: "Copy URI".into(),
                    kind: PromptOptionKind::InfoOnly,
                    modules: Vec::new(),
                    control: None,
                    replay_intent: None,
                    url: Some(data.to_string()),
                    capture_seq: None,
                    accept: None,
                });
            }
            (
                "External intent captured".into(),
                format!(
                    "Captured {} for `{target_desc}` (no external handler installed in this session).",
                    record.action
                ),
                opts,
            )
        };

        let request = if data.is_empty() {
            record.effective_action().to_string()
        } else {
            format!("{} {data}", record.effective_action())
        };

        self.next_seq += 1;
        let prompt = CapabilityPrompt {
            seq: self.next_seq,
            utc_ms: record.utc_ms,
            trigger: PromptTrigger::IntentCaptured,
            request,
            title,
            message,
            options,
        };
        self.push_prompt(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn unsupported_tree_picker_prompt_names_the_refusal() {
        let mut state = CapabilityPromptState::new();
        let prompt = state.record_unsupported_picker(
            crate::intents::ACTION_OPEN_DOCUMENT_TREE,
            2_000,
        );
        assert_eq!(prompt.trigger, PromptTrigger::IntentNotFound);
        assert_eq!(prompt.request, crate::intents::ACTION_OPEN_DOCUMENT_TREE);
        assert_eq!(prompt.title, "Directory tree picker unsupported");
        assert!(prompt.message.contains("DocumentsUI"));
        assert!(prompt.message.contains("ACTION_OPEN_DOCUMENT"));
        assert_eq!(prompt.options.len(), 1);
        assert_eq!(prompt.options[0].kind, PromptOptionKind::InfoOnly);
    }

    #[test]
    fn parses_play_store_and_market_uris() {
        assert_eq!(
            parse_store_package("https://play.google.com/store/apps/details?id=com.ichi2.anki"),
            Some("com.ichi2.anki".into())
        );
        assert_eq!(
            parse_store_package("market://details?id=com.ichi2.anki&referrer=refapp"),
            Some("com.ichi2.anki".into())
        );
        assert_eq!(
            parse_store_package("https://example.com/?id=com.ichi2.anki"),
            None
        );
        assert_eq!(
            parse_store_package("https://play.google.com/store/apps/details?id=notapackage"),
            None
        );
    }

    #[test]
    fn accessibility_settings_miss_emits_two_hot_options_and_saves_intent() {
        let mut state = CapabilityPromptState::new();
        let intent = IntentFacts {
            action: Some("android.settings.ACCESSIBILITY_SETTINGS".into()),
            ..IntentFacts::default()
        };
        let prompt = state.record_settings_intent_miss(
            &intent,
            0,
            0,
            -1,
            None,
            Some(0),
            &["com.refapp/.RefAppAccessibilityService".into()],
            1_000,
        );
        assert_eq!(prompt.seq, 1);
        assert_eq!(prompt.trigger, PromptTrigger::IntentNotFound);
        assert_eq!(prompt.options.len(), 2);
        assert_eq!(prompt.options[0].id, "enable_and_open_settings");
        assert_eq!(prompt.options[0].kind, PromptOptionKind::HotAttach);
        assert_eq!(prompt.options[0].replay_intent, Some(1));
        assert_eq!(prompt.options[1].id, "enable_accessibility_direct");
        assert!(state.saved_intent(1).is_some());
        assert_eq!(state.since(0).len(), 1);
        assert!(state.since(1).is_empty());
    }

    #[test]
    fn tombstone_hits_deduplicate_within_window() {
        let mut state = CapabilityPromptState::new();
        let first = state.record_tombstone_hit(
            "location",
            "location",
            AttachMode::Hot,
            Profile::Scripted,
            1_000,
        );
        assert!(first.is_some());
        let dup = state.record_tombstone_hit(
            "location",
            "location",
            AttachMode::Hot,
            Profile::Scripted,
            2_500,
        );
        assert!(dup.is_none());
        let later = state.record_tombstone_hit(
            "location",
            "location",
            AttachMode::Hot,
            Profile::Scripted,
            4_500,
        );
        assert!(later.is_some());
        assert_eq!(state.cursor(), 2);
    }

    #[test]
    fn gms_probes_are_recognised_counted_and_prompt_once() {
        assert!(is_gms_package("com.google.android.gms"));
        assert!(is_gms_package("com.android.vending"));
        assert!(is_gms_package("com.google.android.gsf"));
        assert!(!is_gms_package("com.google.android.apps.maps"));
        assert!(is_gms_action("com.google.android.c2dm.intent.REGISTER"));
        assert!(is_gms_action("com.google.iid.TOKEN_REQUEST"));
        assert!(!is_gms_action("android.intent.action.VIEW"));
        assert!(is_gms_authority("com.google.android.gsf.gservices"));
        assert!(!is_gms_authority("com.example.provider"));

        let mut state = CapabilityPromptState::new();
        assert!(state.gms_probes().to_json().is_none(), "no probe, no field");
        assert!(state
            .record_gms_package_probe("getPackageInfo", "com.example", 1)
            .is_none());
        let first = state
            .record_gms_package_probe("getPackageInfo", "com.google.android.gms", 10)
            .expect("the first probe raises a prompt");
        assert_eq!(first.trigger, PromptTrigger::GmsProbed);
        assert_eq!(first.trigger.as_str(), "gms_probed");
        assert_eq!(first.options.len(), 1);
        assert_eq!(first.options[0].id, "none_required");
        assert_eq!(first.options[0].kind, PromptOptionKind::InfoOnly);
        assert!(first.options[0].modules.is_empty());
        assert!(first.message.contains("answered absent"));
        assert!(first.message.contains("absence is the default"));
        assert!(first.message.contains("optional scripted `gms` module"));
        assert!(first.message.contains("not real Google Play services"));
        assert!(first.message.contains("never spoofs signatures"));
        assert!(state
            .record_gms_package_probe("checkSignatures", "com.android.vending", 20)
            .is_none());
        assert!(state.record_gms_authority_probe("com.google.android.gsf.gservices", 30).is_none());
        let log = state.gms_probes();
        assert_eq!(log.total, 3);
        assert_eq!(log.packages.len(), 3);
        assert_eq!(log.apis.get("getPackageInfo"), Some(&1));
        let json = log.to_json().expect("probed");
        assert_eq!(json["answered"], "absent");
        assert_eq!(json["total"], 3);
        assert_eq!(state.recent(8).len(), 1);
    }

    #[test]
    fn gms_prompt_counts_once_and_stays_informational_without_auto_attach() {
        let mut state = CapabilityPromptState::new();
        let first = state
            .record_gms_package_probe("getPackageInfo", "com.google.android.gms", 10)
            .expect("first probe raises one prompt");
        assert_eq!(first.trigger, PromptTrigger::GmsProbed);
        assert_eq!(first.options.len(), 1);
        assert_eq!(first.options[0].id, "none_required");
        assert_eq!(first.options[0].kind, PromptOptionKind::InfoOnly);
        assert!(first.options[0].modules.is_empty());
        assert!(first.options[0].control.is_none());
        assert!(first.message.contains("absence is the default"));
        assert!(first.message.contains("never spoofs signatures"));
        assert!(state
            .record_gms_package_probe("queryIntentServices", "com.android.vending", 20)
            .is_none());
        assert!(state
            .record_gms_authority_probe("com.google.android.gsf.gservices", 30)
            .is_none());
        let intent = IntentFacts {
            action: Some("com.google.android.c2dm.intent.REGISTER".into()),
            package: Some("com.google.android.gms".into()),
            ..IntentFacts::default()
        };
        assert!(state.record_gms_intent_probe(&intent, 40, |_| false).is_none());
        assert_eq!(state.recent(MAX_PROMPTS).len(), 1);
        assert_eq!(state.cursor(), 1);
        assert_eq!(state.gms_probes().total, 4);
        assert_eq!(state.gms_probes().packages.len(), 3);
        assert_eq!(state.gms_probes().actions.len(), 1);
        assert_eq!(state.gms_probes().apis.len(), 3);
    }

    #[test]
    fn an_installed_gms_package_is_not_an_absent_probe() {
        let mut state = CapabilityPromptState::new();
        let intent = IntentFacts {
            action: Some("com.google.android.c2dm.intent.REGISTER".into()),
            package: Some("com.google.android.gms".into()),
            ..IntentFacts::default()
        };
        // The package is installed (a microG `--extra-apk`): nothing was answered absent.
        assert!(state
            .record_gms_intent_probe(&intent, 1, |p| p == "com.google.android.gms")
            .is_none());
        assert_eq!(state.gms_probes().total, 0);
        assert!(state.record_gms_intent_probe(&intent, 2, |_| false).is_some());
        assert_eq!(state.gms_probes().total, 1);
    }

    #[test]
    fn captured_store_intent_names_package_and_extra_apk_hint() {
        let mut state = CapabilityPromptState::new();
        let captured = CapturedIntent {
            seq: 1,
            utc_ms: 5_000,
            action: "android.intent.action.VIEW".into(),
            wrapped_action: None,
            data: Some("https://play.google.com/store/apps/details?id=com.ichi2.anki".into()),
            mime_type: None,
            wrapped_mime_type: None,
            categories: Vec::new(),
            extras: BTreeMap::new(),
            component: "com.acos.capture/.Capture".into(),
            flags: 0,
            request_code: -1,
            for_result: false,
            scripted_result: None,
            origin: Default::default(),
            requester_gone: false,
            answered: false,
        };
        let prompt = state.record_captured_intent(&captured);
        assert_eq!(prompt.trigger, PromptTrigger::IntentCaptured);
        assert!(prompt.title.contains("com.ichi2.anki"));
        assert!(prompt.message.contains("--extra-apk"));
        assert_eq!(prompt.options[0].kind, PromptOptionKind::InfoOnly);
        assert_eq!(
            prompt.options[0].url.as_deref(),
            Some("https://play.google.com/store/apps/details?id=com.ichi2.anki")
        );
    }

    #[test]
    fn gms_prompt_stays_once_per_session_after_ring_buffer_eviction() {
        let mut state = CapabilityPromptState::new();
        let first = state
            .record_gms_package_probe("getPackageInfo", "com.google.android.gms", 10)
            .expect("first GMS probe emits a prompt");
        assert_eq!(first.trigger, PromptTrigger::GmsProbed);

        for i in 0..40u64 {
            let service = format!("svc_{i}");
            let module = format!("mod_{i}");
            state.record_tombstone_hit(
                &service,
                &module,
                AttachMode::Hot,
                Profile::Scripted,
                1_000 + i,
            );
        }
        assert!(!state
            .recent(MAX_PROMPTS)
            .iter()
            .any(|p| p.trigger == PromptTrigger::GmsProbed));

        let second = state.record_gms_package_probe("checkSignatures", "com.android.vending", 2_000);
        assert!(second.is_none());
        assert_eq!(state.gms_probes().total, 2);
        assert_eq!(state.gms_probes().packages.get("com.android.vending"), Some(&1));
        assert_eq!(state.gms_probes().apis.get("checkSignatures"), Some(&1));
    }

    #[test]
    fn captured_picker_intent_emits_file_picker_and_cancel_options() {
        let mut state = CapabilityPromptState::new();
        let captured = CapturedIntent {
            seq: 3,
            utc_ms: 9_000,
            action: "android.intent.action.OPEN_DOCUMENT".into(),
            wrapped_action: None,
            data: None,
            mime_type: Some("image/*".into()),
            wrapped_mime_type: None,
            categories: vec!["android.intent.category.OPENABLE".into()],
            extras: BTreeMap::new(),
            component: "com.acos.capture/.Capture".into(),
            flags: 0,
            request_code: 42,
            for_result: true,
            scripted_result: None,
            origin: Default::default(),
            requester_gone: false,
            answered: false,
        };
        let prompt = state.record_captured_intent(&captured);
        assert_eq!(prompt.trigger, PromptTrigger::IntentCaptured);
        assert_eq!(prompt.title, "File / Photo Picker requested");
        assert_eq!(prompt.options.len(), 2);
        assert_eq!(prompt.options[0].kind, PromptOptionKind::FilePicker);
        assert_eq!(prompt.options[0].capture_seq, Some(3));
        assert_eq!(prompt.options[0].accept.as_deref(), Some("image/*"));
        assert_eq!(prompt.options[1].kind, PromptOptionKind::CancelPicker);
        assert_eq!(prompt.options[1].capture_seq, Some(3));

        let no_result = CapturedIntent {
            seq: 4,
            request_code: -1,
            for_result: false,
            ..captured
        };
        let prompt = state.record_captured_intent(&no_result);
        assert_eq!(prompt.title, "External intent captured");
        assert!(
            !prompt.options.iter().any(|o| matches!(
                o.kind,
                PromptOptionKind::FilePicker | PromptOptionKind::CancelPicker
            )),
            "a start without a result must not offer picker actions"
        );
    }

    #[test]
    fn default_apps_settings_action_is_supported() {
        assert!(settings_action_supported(
            "android.settings.MANAGE_DEFAULT_APPS_SETTINGS"
        ));
        assert_eq!(
            settings_action_title("android.settings.MANAGE_DEFAULT_APPS_SETTINGS"),
            "Default Apps Settings"
        );
        assert!(!settings_action_supported(
            "android.settings.LOCATION_SOURCE_SETTINGS"
        ));
    }

    #[test]
    fn input_method_settings_action_is_supported() {
        assert!(settings_action_supported(
            "android.settings.INPUT_METHOD_SETTINGS"
        ));
        assert_eq!(
            settings_action_title("android.settings.INPUT_METHOD_SETTINGS"),
            "Input Method Settings"
        );
    }
}

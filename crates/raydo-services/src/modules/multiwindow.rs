//! `multiwindow` — real multi-window task geometry and configuration transitions
//! (ADR-0029 module; `docs/MULTIWINDOW_PLAN.md` slice 1).
//!
//! # Profiles
//!
//! * `off` (default: detached) keeps `WINDOWING_MODE_FULLSCREEN` on every task
//!   and refuses every `multiwindow` control op (no fake split).
//! * `real` mutates the session's live [`crate::wms::WmsState`] task bounds and
//!   enqueues a [`crate::host::GuestCommand::Window`] on [`ServiceHost`]'s
//!   guest-command outbox (ADR-0029, 2026-11-18 amendment — option A). The
//!   launcher loop drains the outbox, writes `WINDOW ...` to the owning guest
//!   process, waits for a fresh probe sample, and returns the settled UI tree in
//!   the same control reply.
//!
//! There is **no `stub`/`scripted` profile**: a scripted split would be a fake
//! success, which ADR-0029 item 3 forbids.

use raydo_wm::{
    RectI, SplitPosition, TaskRecord, DEFAULT_TASK_ID, WINDOWING_MODE_FREEFORM,
    WINDOWING_MODE_FULLSCREEN, WINDOWING_MODE_MULTI_WINDOW, WINDOWING_MODE_PINNED,
};
use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{GuestCommand, ServiceHost};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass,
};

/// The module id (`raydo_launch {"services": [{"id": "multiwindow"}]}`).
pub const MODULE_ID: &str = "multiwindow";

/// Minimum allowed split ratio (fraction of the split axis).
pub const MIN_SPLIT_RATIO: f64 = 0.2;
/// Maximum allowed split ratio (fraction of the split axis).
pub const MAX_SPLIT_RATIO: f64 = 0.8;

const CONTROL_OPS: [ControlOp; 10] = [
    ControlOp {
        name: "enter_split",
        args: "{top: \"<pkg>/.<Activity>\", bottom: \"<pkg>/.<Activity>\", orientation?: \"horizontal\"|\"vertical\" (default \"horizontal\"), ratio?: 0.2..=0.8 (default 0.5)} — two-activity split: `top` keeps its task in the first pane, `bottom` is launched adjacent into a second task in the other pane, both RESUMED, `top` focused and top-resumed; or {position?: \"top\"|\"bottom\"|\"left\"|\"right\" (default \"top\"), ratio?, task?: i32} for the single-task split. A `resizeableActivity=false` activity is refused with UNSUPPORTED_ACTIVITY_NOT_RESIZABLE",
    },
    ControlOp {
        name: "resize",
        args: "{ratio: 0.2..=0.8, position?: \"top\"|\"bottom\"|\"left\"|\"right\", task?: i32} — move the divider: in a two-activity split both tasks get new bounds and their activity override Configuration; in a single-task split the active pane is resized",
    },
    ControlOp {
        name: "enter_freeform",
        args: "{bounds: [l, t, r, b], task_id?: i32, activity?: \"<pkg>/.<Activity>\"} — put the current activity's task in WINDOWING_MODE_FREEFORM (5) at `bounds` (display px, inside the display frame, at least 220dp per side); screenWidthDp/screenHeightDp come from the task appBounds and smallestScreenWidthDp is recomputed as their minimum. Refused while a split or freeform is active, for a `resizeableActivity=false` activity or alias (UNSUPPORTED_ACTIVITY_NOT_RESIZABLE), and for empty, inverted, too small or off-display bounds (SERVICE_BAD_REQUEST)",
    },
    ControlOp {
        name: "move_resize",
        args: "{bounds: [l, t, r, b], task_id?: i32} — move and/or resize the active freeform task to `bounds` (same validation as enter_freeform) and deliver the new activity override Configuration; refused when no freeform task is active",
    },
    ControlOp {
        name: "exit",
        args: "{task?: i32} (or empty) — clear task bounds, restore WINDOWING_MODE_FULLSCREEN and deliver the full-screen activity override Configuration; a two-activity split keeps `top` full-screen and finishes the `bottom` activity; a freeform task returns to the full display",
    },
    ControlOp {
        name: "enter_pip",
        args: "none — pin the foreground activity in WINDOWING_MODE_PINNED (2) at the stock PiP default bounds using its stored PictureInPictureParams (or stock defaults), pause it with autoEnteringPip=true and queue the mode-2 window update; refused while a split or freeform is active, when the activity manifest lacks supportsPictureInPicture, or when nothing is resumed",
    },
    ControlOp {
        name: "expand_pip",
        args: "none — expand the pinned task back to fullscreen: clear its bounds, raise and focus it, resume its activity with ResumeActivity and deliver the mode-1 window update; refused when nothing is pinned",
    },
    ControlOp {
        name: "close_pip",
        args: "none — close the pinned task: clear its bounds and menu, finish its activity as stock does and deliver the finish command; refused when nothing is pinned",
    },
    ControlOp {
        name: "pip_action",
        args: "{index: i32} (0-based) — fire the enabled RemoteAction at `index` from the pinned activity's PictureInPictureParams through its PendingIntent, dismiss the menu and report the delivery result; refused when nothing is pinned, the index is out of range, the action is disabled or the sender is missing or cancelled",
    },
    ControlOp {
        name: "status",
        args: "none — current multi-window state (`fullscreen`, `single_task`, `two_activity`, `freeform` or `pinned`), every pane's task bounds, activity, resumed and focused flags, freeform bounds with width/height/smallest dp, the pinned PiP snapshot (task, bounds, params, menu state) only while pinned, and transition count",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "real multi-window task bounds and windowing-mode transitions on the live WMS \
                  (two-activity split with multi-resume and per-task configuration, single-task \
                  split, freeform task bounds with move/resize, resize and exit, and stock PiP \
                  controls enter/expand/close/action via the ServiceHost guest-command outbox; \
                  `off` keeps fullscreen and refuses control ops, no stub/scripted profile)",
        services: &[],
        replaces: &[],
        process_initializers: &[],
        features: &["android.software.picture_in_picture"],
        providers: &[],
        broadcasts: &[],
        windows: &["TYPE_APPLICATION"],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        // `stub`/`scripted` are deliberately absent (a fake split would be a fake success).
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ActiveSplit {
    task_id: i32,
    position: SplitPosition,
    ratio: f32,
    record: TaskRecord,
}

pub const SPLIT_SECONDARY_TASK_ID: i32 = DEFAULT_TASK_ID + 1;

pub const ROLLBACK_ENTER_SPLIT_OP: &str = "_rollback_enter_split";

pub const COMMIT_ROLLBACK_ENTER_SPLIT_OP: &str = "_commit_rollback_enter_split";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitOrientation {
    Horizontal,
    Vertical,
}

impl SplitOrientation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Pane {
    task_id: i32,
    activity: String,
    record: TaskRecord,
}

#[derive(Debug, Clone, PartialEq)]
struct PairedSplit {
    orientation: SplitOrientation,
    ratio: f32,
    process: u32,
    top: Pane,
    bottom: Pane,
}

#[derive(Debug, Clone, PartialEq)]
struct ActiveFreeform {
    task_id: i32,
    activity: Option<String>,
    record: TaskRecord,
    process: u32,
}

/// The `multiwindow` module.
#[derive(Debug)]
pub struct MultiwindowModule {
    profile: Profile,
    active: Option<ActiveSplit>,
    paired: Option<PairedSplit>,
    freeform: Option<ActiveFreeform>,
    transitions: u64,
    atms: Option<std::sync::Weak<std::sync::Mutex<crate::atms::AtmsState>>>,
}

impl MultiwindowModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            active: None,
            paired: None,
            freeform: None,
            transitions: 0,
            atms: None,
        }
    }

    /// The manifest (registry and tests).
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for MultiwindowModule {
    fn default() -> Self {
        Self::new()
    }
}

fn rect_json(rect: RectI) -> Value {
    json!([rect.left, rect.top, rect.right, rect.bottom])
}

fn parse_ratio(args: &Value, default: Option<f64>, method: &str) -> Result<f32> {
    let raw = match args.get("ratio") {
        None | Some(Value::Null) => match default {
            Some(d) => d,
            None => {
                return Err(ServiceError::BadRequest {
                    interface: MODULE_ID.to_string(),
                    method: method.to_string(),
                    detail: "missing required numeric `ratio` (0.2..=0.8)".to_string(),
                });
            }
        },
        Some(value) => value.as_f64().ok_or_else(|| ServiceError::BadRequest {
            interface: MODULE_ID.to_string(),
            method: method.to_string(),
            detail: format!("`ratio` must be a number in {MIN_SPLIT_RATIO}..={MAX_SPLIT_RATIO}, got {value}"),
        })?,
    };
    if !raw.is_finite() || !(MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&raw) {
        return Err(ServiceError::BadRequest {
            interface: MODULE_ID.to_string(),
            method: method.to_string(),
            detail: format!(
                "`ratio` {raw} is out of range ({MIN_SPLIT_RATIO}..={MAX_SPLIT_RATIO})"
            ),
        });
    }
    Ok(raw as f32)
}

fn parse_position(args: &Value, default: SplitPosition, method: &str) -> Result<SplitPosition> {
    match args.get("position") {
        None | Some(Value::Null) => Ok(default),
        Some(value) => {
            let text = value.as_str().ok_or_else(|| ServiceError::BadRequest {
                interface: MODULE_ID.to_string(),
                method: method.to_string(),
                detail: format!(
                    "`position` must be one of top, bottom, left, right; got {value}"
                ),
            })?;
            SplitPosition::parse(text).ok_or_else(|| ServiceError::BadRequest {
                interface: MODULE_ID.to_string(),
                method: method.to_string(),
                detail: format!(
                    "unknown `position` {text:?}; expected top, bottom, left or right"
                ),
            })
        }
    }
}

fn parse_task_id(args: &Value, default: i32, method: &str) -> Result<i32> {
    match args.get("task") {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| ServiceError::BadRequest {
                interface: MODULE_ID.to_string(),
                method: method.to_string(),
                detail: format!("`task` must be a 32-bit integer, got {value}"),
            }),
    }
}

/// Resolve the guest process tag that currently owns the foreground task
/// (`0` = primary process).
fn resolve_process_tag(host: &ServiceHost) -> u32 {
    host.atms()
        .and_then(|atms| {
            let guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .top_process
                .as_ref()
                .map(|top| top.load(std::sync::atomic::Ordering::Relaxed))
        })
        .unwrap_or(0)
}

fn parse_orientation(args: &Value) -> Result<SplitOrientation> {
    match args.get("orientation") {
        None | Some(Value::Null) => Ok(SplitOrientation::Horizontal),
        Some(Value::String(text)) if text == "horizontal" => Ok(SplitOrientation::Horizontal),
        Some(Value::String(text)) if text == "vertical" => Ok(SplitOrientation::Vertical),
        Some(other) => Err(ServiceError::BadRequest {
            interface: MODULE_ID.to_string(),
            method: "enter_split".to_string(),
            detail: format!("`orientation` must be \"horizontal\" or \"vertical\", got {other}"),
        }),
    }
}

fn component_arg(args: &Value, key: &str) -> Result<String> {
    match args.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        other => Err(ServiceError::BadRequest {
            interface: MODULE_ID.to_string(),
            method: "enter_split".to_string(),
            detail: format!(
                "two-activity split needs `{key}` as a component string (\"<pkg>/.<Activity>\"), got {}",
                other.map_or_else(|| "nothing".to_string(), Value::to_string)
            ),
        }),
    }
}

fn resolve_component(spec: &str, primary: &str) -> (String, String) {
    let qualify = |package: &str, class: &str| {
        if let Some(rest) = class.strip_prefix('.') {
            format!("{package}.{rest}")
        } else if class.contains('.') {
            class.to_string()
        } else {
            format!("{package}.{class}")
        }
    };
    match spec.split_once('/') {
        Some((package, class)) => (package.to_string(), qualify(package, class)),
        None => (primary.to_string(), qualify(primary, spec)),
    }
}

fn paired_rects(
    display: &raydo_wm::DisplaySpec,
    orientation: SplitOrientation,
    ratio: f32,
) -> (RectI, RectI) {
    match orientation {
        SplitOrientation::Horizontal => {
            let first = display.split_rect(SplitPosition::Top, ratio);
            let second = RectI::new(
                display.frame.left,
                first.bottom,
                display.frame.right,
                display.frame.bottom,
            );
            (first, second)
        }
        SplitOrientation::Vertical => {
            let first = display.split_rect(SplitPosition::Left, ratio);
            let second = RectI::new(
                first.right,
                display.frame.top,
                display.frame.right,
                display.frame.bottom,
            );
            (first, second)
        }
    }
}

fn live_activity_owner(
    host: &ServiceHost,
    class: &str,
) -> Option<(u32, crate::atms::ActivityLifecycle)> {
    let atms = host.atms()?;
    let guard = atms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .activities
        .iter()
        .rev()
        .find(|record| {
            record.token != crate::atms::FIXTURE_ACTIVITY_TOKEN
                && record.activity == class
                && !record.finished
                && !matches!(
                    record.lifecycle,
                    crate::atms::ActivityLifecycle::Uncreated
                        | crate::atms::ActivityLifecycle::Destroyed
                )
        })
        .map(|record| (crate::atms::process_tag_of(record.token), record.lifecycle))
}

fn activity_resumed(host: &ServiceHost, class: &str) -> bool {
    live_activity_owner(host, class)
        .is_some_and(|(_, lifecycle)| lifecycle == crate::atms::ActivityLifecycle::Resumed)
}

fn untargeted_window_activity(host: &ServiceHost) -> Option<(String, String)> {
    let atms = host.atms()?;
    let guard = atms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tag = guard
        .top_process
        .as_ref()
        .map_or(0, |top| top.load(std::sync::atomic::Ordering::Relaxed));
    let current = guard.tops.get(&tag).and_then(|token| {
        let record = guard
            .activities
            .iter()
            .find(|record| record.token == *token && !record.finished)?;
        if !record.activity.contains('.') {
            return None;
        }
        let package = guard
            .processes
            .iter()
            .find(|process| process.tag == tag)
            .map(|process| process.package_name.clone())
            .or_else(|| guard.primary_package().map(str::to_string))?;
        Some((package, record.activity.clone()))
    });
    current.or_else(|| guard.primary_activity.clone())
}

fn require_resizeable(host: &ServiceHost, package: &str, class: &str) -> Result<()> {
    let Some(atms) = host.atms() else {
        return Ok(());
    };
    let resizeable = atms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ams
        .manifests
        .is_resizeable_activity(package, class);
    if resizeable {
        Ok(())
    } else {
        Err(ServiceError::ActivityNotResizable {
            activity: format!("{package}/{class}"),
            detail: "the manifest declares android:resizeableActivity=\"false\", so the \
                     activity task supervisor never puts it in split screen; it stays full-screen"
                .to_string(),
        })
    }
}

fn pane_json(
    pane: &Pane,
    display: &raydo_wm::DisplaySpec,
    focused: Option<i32>,
    resumed: bool,
) -> Value {
    json!({
        "task_id": pane.task_id,
        "activity": pane.activity,
        "windowing_mode": pane.record.windowing_mode,
        "in_multi_window_mode": pane.record.is_multi_window(),
        "bounds": rect_json(pane.record.bounds),
        "app_bounds": rect_json(pane.record.app_bounds),
        "width_dp": display.px_to_dp(pane.record.app_bounds.width()),
        "height_dp": display.px_to_dp(pane.record.app_bounds.height()),
        "resumed": resumed,
        "focused": focused == Some(pane.task_id),
        "top_resumed": focused == Some(pane.task_id),
    })
}

fn paired_json(
    host: &ServiceHost,
    split: &PairedSplit,
    display: &raydo_wm::DisplaySpec,
    focused: Option<i32>,
    transitions: u64,
) -> Value {
    let focused_name = if focused == Some(split.bottom.task_id) {
        "bottom"
    } else {
        "top"
    };
    json!({
        "mode": "two_activity",
        "process": split.process,
        "orientation": split.orientation.as_str(),
        "ratio": split.ratio,
        "windowing_mode": WINDOWING_MODE_MULTI_WINDOW,
        "in_multi_window_mode": true,
        "focused": focused_name,
        "top": pane_json(&split.top, display, focused, activity_resumed(host, &split.top.activity)),
        "bottom": pane_json(
            &split.bottom,
            display,
            focused,
            activity_resumed(host, &split.bottom.activity),
        ),
        "transitions": transitions,
    })
}

const FREEFORM_ENTER_KEYS: [&str; 3] = ["bounds", "task_id", "activity"];
const FREEFORM_MOVE_KEYS: [&str; 2] = ["bounds", "task_id"];

fn bad_request(method: &str, detail: String) -> ServiceError {
    ServiceError::BadRequest {
        interface: MODULE_ID.to_string(),
        method: method.to_string(),
        detail,
    }
}

fn reject_unknown_keys(args: &Value, allowed: &[&str], method: &str) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) => {
            if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(bad_request(
                    method,
                    format!("unknown argument `{key}`; {method} takes {}", allowed.join(", ")),
                ));
            }
            Ok(())
        }
        other => Err(bad_request(
            method,
            format!("arguments must be an object, got {other}"),
        )),
    }
}

fn parse_bounds(args: &Value, method: &str) -> Result<RectI> {
    let Some(raw) = args.get("bounds").filter(|v| !v.is_null()) else {
        return Err(bad_request(
            method,
            "missing required `bounds` [left, top, right, bottom] in display px".to_string(),
        ));
    };
    let items = raw
        .as_array()
        .filter(|items| items.len() == 4)
        .ok_or_else(|| {
            bad_request(
                method,
                format!("`bounds` must be [left, top, right, bottom] (4 integers), got {raw}"),
            )
        })?;
    let mut edges = [0_i32; 4];
    for (slot, item) in edges.iter_mut().zip(items) {
        *slot = item
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| {
                bad_request(
                    method,
                    format!("`bounds` entries must be 32-bit integers, got {item}"),
                )
            })?;
    }
    Ok(RectI::new(edges[0], edges[1], edges[2], edges[3]))
}

fn parse_freeform_task(args: &Value, default: i32, method: &str) -> Result<i32> {
    match args.get("task_id") {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| {
                bad_request(method, format!("`task_id` must be a 32-bit integer, got {value}"))
            }),
    }
}

fn freeform_json(
    freeform: &ActiveFreeform,
    display: &raydo_wm::DisplaySpec,
    process: Option<u32>,
    transitions: u64,
) -> Value {
    let width_dp = display.px_to_dp(freeform.record.app_bounds.width());
    let height_dp = display.px_to_dp(freeform.record.app_bounds.height());
    let mut value = json!({
        "mode": "freeform",
        "task_id": freeform.task_id,
        "activity": freeform.activity,
        "windowing_mode": freeform.record.windowing_mode,
        "in_multi_window_mode": freeform.record.is_multi_window(),
        "bounds": rect_json(freeform.record.bounds),
        "app_bounds": rect_json(freeform.record.app_bounds),
        "width_dp": width_dp,
        "height_dp": height_dp,
        "smallest_width_dp": width_dp.min(height_dp),
        "transitions": transitions,
    });
    if let (Some(process), Some(obj)) = (process, value.as_object_mut()) {
        obj.insert("process".to_string(), json!(process));
    }
    value
}

fn no_wms_error(op: &str) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: MODULE_ID.to_string(),
        code: 0,
        method: format!(
            "{op}: requires a live WMS (ART engine); this host has no window manager"
        ),
    }
}

fn no_atms_error(op: &str) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: MODULE_ID.to_string(),
        code: 0,
        method: format!(
            "{op}: requires a live ActivityTaskManager; this host has no ATMS state"
        ),
    }
}

fn pip_pinned(host: &ServiceHost) -> bool {
    host.atms().is_some_and(|atms| {
        atms.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pip
            .pinned
            .is_some()
    })
}

impl MultiwindowModule {
    fn enter_pip(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &[], "enter_pip")?;
        if let Some(what) = self.split_or_freeform_active() {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: format!(
                    "{what} is active; call `exit` before entering picture-in-picture"
                ),
            });
        }
        if host.wms().is_none() {
            return Err(no_wms_error("enter_pip"));
        }
        let Some(atms) = host.atms() else {
            return Err(no_atms_error("enter_pip"));
        };
        let transition = {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.host_enter_picture_in_picture()?
        };
        self.transitions += 1;
        host.push_guest_command(GuestCommand::Window {
            task: transition.task_id,
            process: transition.process,
            rect: transition.bounds,
            app_bounds: transition.app_bounds,
            windowing_mode: transition.windowing_mode,
            activity: Some(transition.activity.clone()),
        });
        let snapshot = {
            let guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.picture_in_picture_snapshot()
        };
        let mut value = snapshot.unwrap_or_else(|| {
            json!({
                "mode": "pinned",
                "active": true,
                "task_id": transition.task_id,
                "activity": transition.activity,
                "process": transition.process,
                "windowing_mode": transition.windowing_mode,
                "in_picture_in_picture_mode": true,
                "bounds": rect_json(transition.bounds),
                "app_bounds": rect_json(transition.app_bounds),
            })
        });
        if let Some(obj) = value.as_object_mut() {
            obj.insert("entered".to_string(), json!(true));
            obj.insert("transitions".to_string(), json!(self.transitions));
        }
        Ok(value)
    }

    fn expand_pip(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &[], "expand_pip")?;
        if host.wms().is_none() {
            return Err(no_wms_error("expand_pip"));
        }
        let Some(atms) = host.atms() else {
            return Err(no_atms_error("expand_pip"));
        };
        let transition = {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.host_expand_picture_in_picture()?
        };
        self.transitions += 1;
        host.push_guest_command(GuestCommand::Window {
            task: transition.task_id,
            process: transition.process,
            rect: transition.bounds,
            app_bounds: transition.app_bounds,
            windowing_mode: transition.windowing_mode,
            activity: Some(transition.activity.clone()),
        });
        Ok(json!({
            "mode": "fullscreen",
            "expanded": true,
            "task_id": transition.task_id,
            "process": transition.process,
            "activity": transition.activity,
            "windowing_mode": transition.windowing_mode,
            "in_picture_in_picture_mode": false,
            "in_multi_window_mode": false,
            "bounds": rect_json(transition.bounds),
            "app_bounds": rect_json(transition.app_bounds),
            "transitions": self.transitions,
        }))
    }

    fn close_pip(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &[], "close_pip")?;
        if host.wms().is_none() {
            return Err(no_wms_error("close_pip"));
        }
        let Some(atms) = host.atms() else {
            return Err(no_atms_error("close_pip"));
        };
        let transition = {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.host_close_picture_in_picture()?
        };
        self.transitions += 1;
        host.push_guest_command(GuestCommand::FinishActivity {
            process: transition.process,
            activity: transition.activity.clone(),
        });
        Ok(json!({
            "mode": "fullscreen",
            "closed": true,
            "finished": true,
            "task_id": transition.task_id,
            "process": transition.process,
            "activity": transition.activity,
            "windowing_mode": transition.windowing_mode,
            "in_picture_in_picture_mode": false,
            "in_multi_window_mode": false,
            "bounds": rect_json(transition.bounds),
            "app_bounds": rect_json(transition.app_bounds),
            "transitions": self.transitions,
        }))
    }

    fn pip_action(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &["index"], "pip_action")?;
        let Some(raw) = args.get("index").and_then(Value::as_i64) else {
            return Err(bad_request(
                "pip_action",
                "missing required integer `index` (0-based remote action)".to_string(),
            ));
        };
        let Ok(index) = usize::try_from(raw) else {
            return Err(bad_request(
                "pip_action",
                format!("`index` must be a non-negative integer, got {raw}"),
            ));
        };
        let Some(atms) = host.atms() else {
            return Err(no_atms_error("pip_action"));
        };
        let action_count = {
            let guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(pinned) = guard.pip.pinned.as_ref() else {
                return Err(ServiceError::IllegalState {
                    component: MODULE_ID,
                    detail: "no task is pinned in picture-in-picture".to_string(),
                });
            };
            guard
                .pip
                .params
                .get(&pinned.token)
                .map_or(0, |params| params.actions.len())
        };
        if index >= action_count {
            return Err(bad_request(
                "pip_action",
                format!(
                    "`index` {index} is out of range; the pinned task has {action_count} remote action(s)"
                ),
            ));
        }
        let outcome = {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.host_pip_action(index)?
        };
        let snapshot = {
            let guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.picture_in_picture_snapshot()
        };
        let mut value = json!({
            "mode": "pinned",
            "action": outcome.index,
            "title": outcome.title,
            "fired": true,
            "start_result": outcome.start_result,
            "sender": outcome.sender,
            "menu_open": false,
        });
        if let (Some(snapshot), Some(obj)) = (snapshot, value.as_object_mut()) {
            obj.insert("pip".to_string(), snapshot);
        }
        Ok(value)
    }

    fn split_or_freeform_active(&self) -> Option<&'static str> {
        if self.paired.is_some() {
            Some("a two-activity split")
        } else if self.active.is_some() {
            Some("a single-task split")
        } else if self.freeform.is_some() {
            Some("a freeform task")
        } else {
            None
        }
    }

    fn freeform_target(&self, host: &ServiceHost, args: &Value) -> Result<Option<String>> {
        let current = untargeted_window_activity(host);
        let resolve = |pkg: &str, name: &str| {
            host.atms().map_or_else(
                || name.to_string(),
                |atms| {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .ams
                        .manifests
                        .resolve_activity_alias(pkg, name)
                },
            )
        };
        match args.get("activity").filter(|v| !v.is_null()) {
            Some(Value::String(spec)) if !spec.trim().is_empty() => {
                let primary = current.as_ref().map_or_else(
                    || {
                        host.atms()
                            .and_then(|atms| {
                                atms.lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .primary_package()
                                    .map(str::to_string)
                            })
                            .unwrap_or_default()
                    },
                    |(package, _)| package.clone(),
                );
                let (package, class) = resolve_component(spec.trim(), &primary);
                require_resizeable(host, &package, &class)?;
                let target = resolve(&package, &class);
                match current {
                    Some((cur_pkg, cur_class))
                        if cur_pkg == package && resolve(&cur_pkg, &cur_class) == target =>
                    {
                        Ok(Some(target))
                    }
                    Some((cur_pkg, cur_class)) => Err(bad_request(
                        "enter_freeform",
                        format!(
                            "`activity` names {package}/{class}, but freeform resizes the task of \
                             the current activity {cur_pkg}/{cur_class}; omit `activity` or bring \
                             it to the foreground first"
                        ),
                    )),
                    None => Ok(Some(target)),
                }
            }
            Some(other) => Err(bad_request(
                "enter_freeform",
                format!("`activity` must be a component string (\"<pkg>/.<Activity>\"), got {other}"),
            )),
            None => match current {
                Some((package, class)) => {
                    require_resizeable(host, &package, &class)?;
                    Ok(Some(resolve(&package, &class)))
                }
                None => Ok(None),
            },
        }
    }

    fn enter_freeform(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &FREEFORM_ENTER_KEYS, "enter_freeform")?;
        if let Some(what) = self.split_or_freeform_active() {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: format!(
                    "{what} is already active; call `exit` before entering freeform"
                ),
            });
        }
        let bounds = parse_bounds(args, "enter_freeform")?;
        let task_id = parse_freeform_task(args, DEFAULT_TASK_ID, "enter_freeform")?;
        let activity = self.freeform_target(host, args)?;
        let process = resolve_process_tag(host);
        if process != 0 {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: MODULE_ID.to_string(),
                code: 0,
                method: format!(
                    "enter_freeform: the foreground task belongs to secondary process {process}; \
                     freeform for a secondary process is not implemented"
                ),
            });
        }
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("enter_freeform"));
        };
        let (display, record) = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let display = guard.display();
            let bounds = display
                .validate_freeform_bounds(bounds)
                .map_err(|detail| bad_request("enter_freeform", detail))?;
            let record = guard.set_task_bounds(task_id, bounds, WINDOWING_MODE_FREEFORM);
            guard.set_focused_task(Some(task_id));
            (display, record)
        };
        host.push_guest_command(GuestCommand::Window {
            task: task_id,
            process,
            rect: record.bounds,
            app_bounds: record.app_bounds,
            windowing_mode: record.windowing_mode,
            activity: None,
        });
        let freeform = ActiveFreeform {
            task_id,
            activity,
            record,
            process,
        };
        self.transitions += 1;
        let reply = freeform_json(&freeform, &display, Some(process), self.transitions);
        self.freeform = Some(freeform);
        Ok(reply)
    }

    fn move_resize_freeform(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        reject_unknown_keys(args, &FREEFORM_MOVE_KEYS, "move_resize")?;
        let Some(mut freeform) = self.freeform.clone() else {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: match self.split_or_freeform_active() {
                    Some(what) => format!(
                        "{what} is active, not a freeform task; `move_resize` only moves a freeform \
                         task (use `resize` to move a split divider)"
                    ),
                    None => "no freeform task is active; call `enter_freeform` before `move_resize`"
                        .to_string(),
                },
            });
        };
        let bounds = parse_bounds(args, "move_resize")?;
        let task_id = parse_freeform_task(args, freeform.task_id, "move_resize")?;
        if task_id != freeform.task_id {
            return Err(bad_request(
                "move_resize",
                format!(
                    "task {task_id} is not the freeform task {}; only the active freeform task moves",
                    freeform.task_id
                ),
            ));
        }
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("move_resize"));
        };
        let display = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let display = guard.display();
            let bounds = display
                .validate_freeform_bounds(bounds)
                .map_err(|detail| bad_request("move_resize", detail))?;
            freeform.record = guard.set_task_bounds(task_id, bounds, WINDOWING_MODE_FREEFORM);
            display
        };
        let process = freeform.process;
        host.push_guest_command(GuestCommand::Window {
            task: task_id,
            process,
            rect: freeform.record.bounds,
            app_bounds: freeform.record.app_bounds,
            windowing_mode: freeform.record.windowing_mode,
            activity: None,
        });
        self.transitions += 1;
        let reply = freeform_json(&freeform, &display, Some(process), self.transitions);
        self.freeform = Some(freeform);
        Ok(reply)
    }

    fn exit_freeform(&mut self, host: &mut ServiceHost) -> Result<Value> {
        let Some(freeform) = self.freeform.clone() else {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: "no freeform task is active".to_string(),
            });
        };
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("exit"));
        };
        let display = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clear_task_bounds(freeform.task_id);
            guard.display()
        };
        let process = freeform.process;
        let app_bounds = display.window_frame();
        host.push_guest_command(GuestCommand::Window {
            task: freeform.task_id,
            process,
            rect: display.frame,
            app_bounds,
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: None,
        });
        self.freeform = None;
        self.transitions += 1;
        let width_dp = display.px_to_dp(app_bounds.width());
        let height_dp = display.px_to_dp(app_bounds.height());
        Ok(json!({
            "mode": "fullscreen",
            "exited": "freeform",
            "task_id": freeform.task_id,
            "process": process,
            "activity": freeform.activity,
            "windowing_mode": WINDOWING_MODE_FULLSCREEN,
            "in_multi_window_mode": false,
            "bounds": rect_json(display.frame),
            "app_bounds": rect_json(app_bounds),
            "width_dp": width_dp,
            "height_dp": height_dp,
            "smallest_width_dp": display
                .px_to_dp(display.frame.width())
                .min(display.px_to_dp(display.frame.height())),
            "transitions": self.transitions,
        }))
    }

    fn enter_paired(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        if self.freeform.is_some() {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: "a freeform task is active; call `exit` before entering a split".to_string(),
            });
        }
        if self.active.is_some() || self.paired.is_some() {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: "a split is already active; call `exit` before entering a new one"
                    .to_string(),
            });
        }
        let top_spec = component_arg(args, "top")?;
        let bottom_spec = component_arg(args, "bottom")?;
        let orientation = parse_orientation(args)?;
        let ratio = parse_ratio(args, Some(0.5), "enter_split")?;
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("enter_split"));
        };
        let primary = host
            .atms()
            .and_then(|atms| {
                let guard = atms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .primary_package()
                    .map(str::to_string)
                    .or_else(|| guard.primary_activity.as_ref().map(|(p, _)| p.clone()))
            })
            .unwrap_or_default();
        if primary.is_empty() && (!top_spec.contains('/') || !bottom_spec.contains('/')) {
            return Err(ServiceError::BadRequest {
                interface: MODULE_ID.to_string(),
                method: "enter_split".to_string(),
                detail: "the session has no primary package yet, so `top` and `bottom` must \
                         name their package (\"<pkg>/.<Activity>\")"
                    .to_string(),
            });
        }
        let (top_pkg, requested_top) = resolve_component(&top_spec, &primary);
        let (bottom_pkg, requested_bottom) = resolve_component(&bottom_spec, &primary);
        for package in [&top_pkg, &bottom_pkg] {
            if !primary.is_empty() && *package != primary {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: MODULE_ID.to_string(),
                    code: 0,
                    method: format!(
                        "enter_split: {package} is not the session's primary package {primary}; \
                         a two-activity split across processes is not implemented"
                    ),
                });
            }
        }
        let (top_class, bottom_class) = match host.atms() {
            Some(atms) => {
                let guard = atms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let manifests = &guard.ams.manifests;
                if let Some(record) = manifests.package(&top_pkg) {
                    for class in [&requested_top, &requested_bottom] {
                        let declared = record.activities.iter().any(|a| a.class == *class)
                            || manifests
                                .activity_aliases
                                .contains_key(&(top_pkg.clone(), class.clone()));
                        if !declared {
                            return Err(ServiceError::BadRequest {
                                interface: MODULE_ID.to_string(),
                                method: "enter_split".to_string(),
                                detail: format!(
                                    "{top_pkg} declares no activity {class} in its manifest"
                                ),
                            });
                        }
                    }
                }
                (
                    manifests.resolve_activity_alias(&top_pkg, &requested_top),
                    manifests.resolve_activity_alias(&bottom_pkg, &requested_bottom),
                )
            }
            None => (requested_top, requested_bottom),
        };
        if top_class == bottom_class {
            return Err(ServiceError::BadRequest {
                interface: MODULE_ID.to_string(),
                method: "enter_split".to_string(),
                detail: format!("`top` and `bottom` both name {top_class}; they must differ"),
            });
        }
        require_resizeable(host, &top_pkg, &top_class)?;
        require_resizeable(host, &bottom_pkg, &bottom_class)?;
        let Some((process, lifecycle)) = live_activity_owner(host, &top_class) else {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: format!(
                    "`top` {top_pkg}/{top_class} is not a live activity in this session; start it \
                     before pairing it with `bottom`"
                ),
            });
        };
        if lifecycle != crate::atms::ActivityLifecycle::Resumed {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: format!(
                    "`top` {top_pkg}/{top_class} is {lifecycle:?}, not resumed; bring it to the \
                     foreground before pairing it with `bottom`"
                ),
            });
        }
        let (display, top_record, bottom_record) = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let display = guard.display();
            let (top_rect, bottom_rect) = paired_rects(&display, orientation, ratio);
            guard.bind_task_activity(DEFAULT_TASK_ID, &top_class);
            guard.bind_task_activity(SPLIT_SECONDARY_TASK_ID, &bottom_class);
            let top_record =
                guard.set_task_bounds(DEFAULT_TASK_ID, top_rect, WINDOWING_MODE_MULTI_WINDOW);
            let bottom_record = guard.set_task_bounds(
                SPLIT_SECONDARY_TASK_ID,
                bottom_rect,
                WINDOWING_MODE_MULTI_WINDOW,
            );
            guard.set_focused_task(Some(DEFAULT_TASK_ID));
            (display, top_record, bottom_record)
        };
        host.push_guest_command(GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process,
            rect: top_record.bounds,
            app_bounds: top_record.app_bounds,
            windowing_mode: top_record.windowing_mode,
            activity: Some(top_class.clone()),
        });
        if let Some(atms) = host.atms() {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.set_activity_task(&top_class, DEFAULT_TASK_ID);
            guard.expect_guest_activity(&bottom_class, SPLIT_SECONDARY_TASK_ID);
        }
        host.push_guest_command(GuestCommand::LaunchAdjacent {
            task: SPLIT_SECONDARY_TASK_ID,
            process,
            activity: bottom_class.clone(),
            rect: bottom_record.bounds,
            app_bounds: bottom_record.app_bounds,
            windowing_mode: bottom_record.windowing_mode,
        });
        host.push_guest_command(GuestCommand::TopResumed {
            process,
            activity: top_class.clone(),
            on_top: true,
        });
        let split = PairedSplit {
            orientation,
            ratio,
            process,
            top: Pane {
                task_id: DEFAULT_TASK_ID,
                activity: top_class,
                record: top_record,
            },
            bottom: Pane {
                task_id: SPLIT_SECONDARY_TASK_ID,
                activity: bottom_class,
                record: bottom_record,
            },
        };
        self.transitions += 1;
        let reply = paired_json(host, &split, &display, Some(DEFAULT_TASK_ID), self.transitions);
        self.paired = Some(split);
        Ok(reply)
    }

    fn resize_paired(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        let Some(mut split) = self.paired.clone() else {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: "no two-activity split is active".to_string(),
            });
        };
        let ratio = parse_ratio(args, None, "resize")?;
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("resize"));
        };
        let (display, focused) = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let display = guard.display();
            let (top_rect, bottom_rect) = paired_rects(&display, split.orientation, ratio);
            split.top.record =
                guard.set_task_bounds(split.top.task_id, top_rect, WINDOWING_MODE_MULTI_WINDOW);
            split.bottom.record = guard.set_task_bounds(
                split.bottom.task_id,
                bottom_rect,
                WINDOWING_MODE_MULTI_WINDOW,
            );
            (display, guard.focused_task())
        };
        split.ratio = ratio;
        for pane in [&split.top, &split.bottom] {
            host.push_guest_command(GuestCommand::Window {
                task: pane.task_id,
                process: split.process,
                rect: pane.record.bounds,
                app_bounds: pane.record.app_bounds,
                windowing_mode: pane.record.windowing_mode,
                activity: Some(pane.activity.clone()),
            });
        }
        self.transitions += 1;
        let reply = paired_json(host, &split, &display, focused, self.transitions);
        self.paired = Some(split);
        Ok(reply)
    }

    fn exit_paired(&mut self, host: &mut ServiceHost) -> Result<Value> {
        let Some(split) = self.paired.clone() else {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: "no two-activity split is active".to_string(),
            });
        };
        let Some(wms) = host.wms() else {
            return Err(no_wms_error("exit"));
        };
        let (display, focused) = {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let focused = guard.focused_task();
            guard.clear_all_task_bounds();
            (guard.display(), focused)
        };
        self.queue_paired_restore(host, &split, display, focused);
        self.paired = None;
        self.transitions += 1;
        let app_bounds = display.window_frame();
        Ok(json!({
            "mode": "two_activity",
            "task_id": split.top.task_id,
            "process": split.process,
            "activity": split.top.activity,
            "finished": split.bottom.activity,
            "windowing_mode": WINDOWING_MODE_FULLSCREEN,
            "in_multi_window_mode": false,
            "bounds": rect_json(display.frame),
            "app_bounds": rect_json(app_bounds),
            "width_dp": display.px_to_dp(app_bounds.width()),
            "height_dp": display.px_to_dp(app_bounds.height()),
            "transitions": self.transitions,
        }))
    }

    fn rollback_paired(&mut self, host: &mut ServiceHost) -> Value {
        let Some(split) = self.paired.clone() else {
            return json!({"rolled_back": false});
        };
        let display = host.wms().map(|wms| {
            let mut guard = wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clear_all_task_bounds();
            guard.display()
        });
        match display {
            Some(display) => {
                self.queue_paired_restore(host, &split, display, Some(split.bottom.task_id));
                json!({
                    "rolled_back": false,
                    "restore_queued": true,
                    "top": split.top.activity,
                    "bottom": split.bottom.activity,
                })
            }
            None => self.commit_paired_rollback(host),
        }
    }

    fn commit_paired_rollback(&mut self, host: &mut ServiceHost) -> Value {
        let Some(split) = self.paired.take() else {
            return json!({"rolled_back": false});
        };
        if let Some(wms) = host.wms() {
            wms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_all_task_bounds();
        }
        if let Some(atms) = host.atms() {
            atms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_expected_guest_activities();
        }
        json!({
            "rolled_back": true,
            "top": split.top.activity,
            "bottom": split.bottom.activity,
        })
    }

    fn queue_paired_restore(
        &self,
        host: &mut ServiceHost,
        split: &PairedSplit,
        display: raydo_wm::DisplaySpec,
        focused: Option<i32>,
    ) {
        if let Some(atms) = host.atms() {
            atms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_expected_guest_activities();
        }
        host.push_guest_command(GuestCommand::Window {
            task: split.top.task_id,
            process: split.process,
            rect: display.frame,
            app_bounds: display.window_frame(),
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: Some(split.top.activity.clone()),
        });
        host.push_guest_command(GuestCommand::FinishActivity {
            process: split.process,
            activity: split.bottom.activity.clone(),
        });
        if focused == Some(split.bottom.task_id) {
            host.push_guest_command(GuestCommand::TopResumed {
                process: split.process,
                activity: split.top.activity.clone(),
                on_top: true,
            });
        }
    }
}

impl Module for MultiwindowModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        _config: &ModuleConfig,
    ) -> Result<()> {
        if !manifest_ref().supports(profile) {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "profile {profile} is not implemented: this module has `off` (fullscreen \
                     only, controls refused) and `real` (live WMS task bounds + guest override \
                     Configuration). A stub/scripted split would be a fake success, so there is none"
                ),
            });
        }
        self.profile = profile;
        self.active = None;
        self.paired = None;
        self.freeform = None;
        if let Some(atms) = host.atms() {
            self.atms = Some(std::sync::Arc::downgrade(&atms));
            atms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .supports_picture_in_picture = true;
        } else {
            self.atms = None;
        }
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        self.atms = None;
        let pinned = host.atms().and_then(|atms| {
            atms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pip
                .pinned
                .clone()
        });
        if let Some(atms) = host.atms() {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clear_picture_in_picture_state();
            guard.supports_picture_in_picture = false;
        }
        if let Some(pinned) = pinned {
            if let Some(wms) = host.wms() {
                let display = {
                    let guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.display()
                };
                host.push_guest_command(GuestCommand::Window {
                    task: pinned.task_id,
                    process: pinned.process_tag,
                    rect: display.frame,
                    app_bounds: display.window_frame(),
                    windowing_mode: WINDOWING_MODE_FULLSCREEN,
                    activity: Some(pinned.activity),
                });
            }
        }
        if let Some(split) = self.paired.take() {
            if let Some(wms) = host.wms() {
                let (display, focused) = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let focused = guard.focused_task();
                    guard.clear_all_task_bounds();
                    (guard.display(), focused)
                };
                self.queue_paired_restore(host, &split, display, focused);
            }
        }
        if let Some(freeform) = self.freeform.take() {
            if let Some(wms) = host.wms() {
                let display = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.clear_all_task_bounds();
                    guard.display()
                };
                host.push_guest_command(GuestCommand::Window {
                    task: freeform.task_id,
                    process: freeform.process,
                    rect: display.frame,
                    app_bounds: display.window_frame(),
                    windowing_mode: WINDOWING_MODE_FULLSCREEN,
                    activity: None,
                });
            }
        }
        if let Some(active) = self.active.take() {
            if let Some(wms) = host.wms() {
                let display = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.clear_all_task_bounds();
                    guard.display()
                };
                let process = resolve_process_tag(host);
                host.push_guest_command(GuestCommand::Window {
                    task: active.task_id,
                    process,
                    rect: display.frame,
                    app_bounds: display.window_frame(),
                    windowing_mode: WINDOWING_MODE_FULLSCREEN,
                    activity: None,
                });
            }
        }
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        if self.profile != Profile::Real {
            return Err(ServiceError::ModuleUnavailable {
                service: MODULE_ID.to_string(),
                interface: MODULE_ID.to_string(),
                module: MODULE_ID,
                attach: format!(
                    "raydo_launch {{\"services\": [{{\"id\": \"{MODULE_ID}\", \"profile\": \"real\"}}]}}"
                ),
            });
        }
        if pip_pinned(host)
            && matches!(
                op,
                "enter_split" | "resize" | "enter_freeform" | "move_resize" | "exit"
            )
        {
            return Err(ServiceError::IllegalState {
                component: MODULE_ID,
                detail: format!(
                    "a task is pinned in picture-in-picture; call `expand_pip` or `close_pip` \
                     before `{op}`"
                ),
            });
        }
        match op {
            "enter_pip" => self.enter_pip(host, args),
            "expand_pip" => self.expand_pip(host, args),
            "close_pip" => self.close_pip(host, args),
            "pip_action" => self.pip_action(host, args),
            "enter_freeform" => self.enter_freeform(host, args),
            "move_resize" => self.move_resize_freeform(host, args),
            "enter_split" => {
                if self.freeform.is_some() {
                    return Err(ServiceError::IllegalState {
                        component: MODULE_ID,
                        detail: "a freeform task is active; call `exit` before entering a split"
                            .to_string(),
                    });
                }
                if args.get("bottom").is_some_and(|v| !v.is_null()) {
                    return self.enter_paired(host, args);
                }
                if self.paired.is_some() {
                    return Err(ServiceError::IllegalState {
                        component: MODULE_ID,
                        detail: "a two-activity split is active; call `exit` before entering a \
                                 single-task split"
                            .to_string(),
                    });
                }
                if let Some((package, class)) = untargeted_window_activity(host) {
                    if let Some(spec) = args.get("top").and_then(Value::as_str) {
                        let (top_pkg, top_class) = resolve_component(spec, &package);
                        let resolve = |pkg: &str, name: &str| {
                            host.atms().map_or_else(
                                || name.to_string(),
                                |atms| {
                                    atms.lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .ams
                                        .manifests
                                        .resolve_activity_alias(pkg, name)
                                },
                            )
                        };
                        if top_pkg != package
                            || resolve(&top_pkg, &top_class) != resolve(&package, &class)
                        {
                            return Err(ServiceError::BadRequest {
                                interface: MODULE_ID.to_string(),
                                method: "enter_split".to_string(),
                                detail: format!(
                                    "`top` names {top_pkg}/{top_class}, but a single-task split \
                                     resizes the current activity {package}/{class}; omit `top` \
                                     or pass `bottom` for a two-activity split"
                                ),
                            });
                        }
                    }
                    require_resizeable(host, &package, &class)?;
                }
                let position = parse_position(args, SplitPosition::Top, "enter_split")?;
                let ratio = parse_ratio(args, Some(0.5), "enter_split")?;
                let task_id = parse_task_id(args, DEFAULT_TASK_ID, "enter_split")?;
                let Some(wms) = host.wms() else {
                    return Err(no_wms_error("enter_split"));
                };
                let (record, width_dp, height_dp) = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let display = guard.display();
                    let rect = display.split_rect(position, ratio);
                    let record =
                        guard.set_task_bounds(task_id, rect, WINDOWING_MODE_MULTI_WINDOW);
                    let w_dp = display.px_to_dp(record.app_bounds.width());
                    let h_dp = display.px_to_dp(record.app_bounds.height());
                    (record, w_dp, h_dp)
                };
                let process = resolve_process_tag(host);
                host.push_guest_command(GuestCommand::Window {
                    task: task_id,
                    process,
                    rect: record.bounds,
                    app_bounds: record.app_bounds,
                    windowing_mode: record.windowing_mode,
                    activity: None,
                });
                self.active = Some(ActiveSplit {
                    task_id,
                    position,
                    ratio,
                    record,
                });
                self.transitions += 1;
                Ok(json!({
                    "task_id": task_id,
                    "process": process,
                    "position": position.as_str(),
                    "ratio": ratio,
                    "windowing_mode": record.windowing_mode,
                    "in_multi_window_mode": record.is_multi_window(),
                    "bounds": rect_json(record.bounds),
                    "app_bounds": rect_json(record.app_bounds),
                    "width_dp": width_dp,
                    "height_dp": height_dp,
                    "transitions": self.transitions,
                }))
            }
            "resize" => {
                if self.freeform.is_some() {
                    return Err(ServiceError::IllegalState {
                        component: MODULE_ID,
                        detail: "a freeform task is active; `resize` moves a split divider, use \
                                 `move_resize` with new `bounds` for a freeform task"
                            .to_string(),
                    });
                }
                if self.paired.is_some() {
                    return self.resize_paired(host, args);
                }
                let Some(current) = self.active else {
                    return Err(ServiceError::IllegalState {
                        component: MODULE_ID,
                        detail: "multiwindow is not active; call `enter_split` before `resize`"
                            .to_string(),
                    });
                };
                let ratio = parse_ratio(args, None, "resize")?;
                let position = parse_position(args, current.position, "resize")?;
                let task_id = parse_task_id(args, current.task_id, "resize")?;
                let Some(wms) = host.wms() else {
                    return Err(no_wms_error("resize"));
                };
                let (record, width_dp, height_dp) = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let display = guard.display();
                    let rect = display.split_rect(position, ratio);
                    let record =
                        guard.set_task_bounds(task_id, rect, WINDOWING_MODE_MULTI_WINDOW);
                    let w_dp = display.px_to_dp(record.app_bounds.width());
                    let h_dp = display.px_to_dp(record.app_bounds.height());
                    (record, w_dp, h_dp)
                };
                let process = resolve_process_tag(host);
                host.push_guest_command(GuestCommand::Window {
                    task: task_id,
                    process,
                    rect: record.bounds,
                    app_bounds: record.app_bounds,
                    windowing_mode: record.windowing_mode,
                    activity: None,
                });
                self.active = Some(ActiveSplit {
                    task_id,
                    position,
                    ratio,
                    record,
                });
                self.transitions += 1;
                Ok(json!({
                    "task_id": task_id,
                    "process": process,
                    "position": position.as_str(),
                    "ratio": ratio,
                    "windowing_mode": record.windowing_mode,
                    "in_multi_window_mode": record.is_multi_window(),
                    "bounds": rect_json(record.bounds),
                    "app_bounds": rect_json(record.app_bounds),
                    "width_dp": width_dp,
                    "height_dp": height_dp,
                    "transitions": self.transitions,
                }))
            }
            "exit" => {
                if self.paired.is_some() {
                    return self.exit_paired(host);
                }
                if self.freeform.is_some() {
                    return self.exit_freeform(host);
                }
                let default_task = self.active.map(|a| a.task_id).unwrap_or(DEFAULT_TASK_ID);
                let task_id = parse_task_id(args, default_task, "exit")?;
                let Some(wms) = host.wms() else {
                    return Err(no_wms_error("exit"));
                };
                let (display, width_dp, height_dp) = {
                    let mut guard = wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.clear_task_bounds(task_id);
                    let display = guard.display();
                    let w_dp = display.px_to_dp(display.window_frame().width());
                    let h_dp = display.px_to_dp(display.window_frame().height());
                    (display, w_dp, h_dp)
                };
                let process = resolve_process_tag(host);
                let rect = display.frame;
                let app_bounds = display.window_frame();
                host.push_guest_command(GuestCommand::Window {
                    task: task_id,
                    process,
                    rect,
                    app_bounds,
                    windowing_mode: WINDOWING_MODE_FULLSCREEN,
                    activity: None,
                });
                self.active = None;
                self.transitions += 1;
                Ok(json!({
                    "task_id": task_id,
                    "process": process,
                    "windowing_mode": WINDOWING_MODE_FULLSCREEN,
                    "in_multi_window_mode": false,
                    "bounds": rect_json(rect),
                    "app_bounds": rect_json(app_bounds),
                    "width_dp": width_dp,
                    "height_dp": height_dp,
                    "transitions": self.transitions,
                }))
            }
            ROLLBACK_ENTER_SPLIT_OP => Ok(self.rollback_paired(host)),
            COMMIT_ROLLBACK_ENTER_SPLIT_OP => Ok(self.commit_paired_rollback(host)),
            "status" => {
                let wms = host.wms();
                let (focused, display) = wms
                    .as_ref()
                    .map(|wms| {
                        let guard = wms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (guard.focused_task(), Some(guard.display()))
                    })
                    .unwrap_or((None, None));
                let paired = match (&self.paired, display) {
                    (Some(split), Some(display)) => {
                        Some(paired_json(host, split, &display, focused, self.transitions))
                    }
                    _ => None,
                };
                let pip_snapshot = host.atms().and_then(|atms| {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .picture_in_picture_snapshot()
                });
                let tasks: Vec<Value> = wms
                    .as_ref()
                    .map(|wms| {
                        let guard = wms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard
                            .tasks()
                            .into_iter()
                            .map(|t| {
                                json!({
                                    "task_id": t.task_id,
                                    "windowing_mode": t.windowing_mode,
                                    "in_multi_window_mode": t.is_multi_window(),
                                    "bounds": rect_json(t.bounds),
                                    "app_bounds": rect_json(t.app_bounds),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let (Some(freeform), Some(display)) = (&self.freeform, display) {
                    let mut value = freeform_json(freeform, &display, None, self.transitions);
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert("module".to_string(), json!(MODULE_ID));
                        obj.insert("profile".to_string(), json!(self.profile.as_str()));
                        obj.insert("live_wms".to_string(), json!(true));
                        obj.insert("active".to_string(), json!(true));
                        obj.insert("split".to_string(), Value::Null);
                        obj.insert("tasks".to_string(), json!(tasks));
                    }
                    return Ok(value);
                }
                let mut value = json!({
                    "module": MODULE_ID,
                    "profile": self.profile.as_str(),
                    "live_wms": wms.is_some(),
                    "active": pip_snapshot.is_some() || self.active.is_some() || self.paired.is_some(),
                    "mode": if pip_snapshot.is_some() {
                        "pinned"
                    } else if self.paired.is_some() {
                        "two_activity"
                    } else if self.active.is_some() {
                        "single_task"
                    } else {
                        "fullscreen"
                    },
                    "split": paired,
                    "position": self.active.map(|a| a.position.as_str()),
                    "ratio": self.active.map(|a| a.ratio),
                    "windowing_mode": if pip_snapshot.is_some() {
                        WINDOWING_MODE_PINNED
                    } else if self.paired.is_some() {
                        WINDOWING_MODE_MULTI_WINDOW
                    } else {
                        self.active
                            .map(|a| a.record.windowing_mode)
                            .unwrap_or(WINDOWING_MODE_FULLSCREEN)
                    },
                    "bounds": if let Some(pip) = &pip_snapshot {
                        pip.get("bounds").cloned()
                    } else {
                        self.active.map(|a| rect_json(a.record.bounds))
                    },
                    "app_bounds": if let Some(pip) = &pip_snapshot {
                        pip.get("app_bounds").cloned()
                    } else {
                        self.active.map(|a| rect_json(a.record.app_bounds))
                    },
                    "transitions": self.transitions,
                    "tasks": tasks,
                });
                if let (Some(pip), Some(obj)) = (pip_snapshot, value.as_object_mut()) {
                    obj.insert("pip".to_string(), pip);
                }
                Ok(value)
            }
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module has {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile == Profile::Real {
            report.reason = Some(
                "real multi-window: WMS task bounds + activity override Configuration via \
                 ServiceHost guest-command outbox (two-activity split with multi-resume, \
                 single-task split, freeform, resize, move_resize, exit, and pinned \
                 picture-in-picture enter/expand/close/action)"
                    .to_string(),
            );
            let pip_snapshot = self.atms.as_ref().and_then(std::sync::Weak::upgrade).and_then(
                |atms| {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .picture_in_picture_snapshot()
                },
            );
            let mut details = json!({
                "active": pip_snapshot.is_some() || self.split_or_freeform_active().is_some(),
                "two_activity": self.paired.is_some(),
                "freeform": self.freeform.as_ref().map(|f| rect_json(f.record.bounds)),
                "position": self.active.map(|a| a.position.as_str()),
                "ratio": self
                    .paired
                    .as_ref()
                    .map(|p| p.ratio)
                    .or(self.active.map(|a| a.ratio)),
                "windowing_mode": if pip_snapshot.is_some() {
                    WINDOWING_MODE_PINNED
                } else if self.paired.is_some() {
                    WINDOWING_MODE_MULTI_WINDOW
                } else if self.freeform.is_some() {
                    WINDOWING_MODE_FREEFORM
                } else {
                    self.active
                        .map(|a| a.record.windowing_mode)
                        .unwrap_or(WINDOWING_MODE_FULLSCREEN)
                },
                "transitions": self.transitions,
            });
            if let (Some(pip), Some(obj)) = (pip_snapshot, details.as_object_mut()) {
                obj.insert("pip".to_string(), pip);
            }
            report.details = Some(details);
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiwindow_component_specs_resolve_against_the_primary_package() {
        let primary = "dev.raydo.app";
        assert_eq!(
            resolve_component("dev.raydo.app/.Main", primary),
            ("dev.raydo.app".to_string(), "dev.raydo.app.Main".to_string())
        );
        assert_eq!(
            resolve_component("other.pkg/x.y.Detail", primary),
            ("other.pkg".to_string(), "x.y.Detail".to_string())
        );
        assert_eq!(
            resolve_component(".Detail", primary),
            ("dev.raydo.app".to_string(), "dev.raydo.app.Detail".to_string())
        );
        assert_eq!(
            resolve_component("Detail", primary),
            ("dev.raydo.app".to_string(), "dev.raydo.app.Detail".to_string())
        );
        assert_eq!(
            resolve_component("dev.raydo.app.Detail", primary),
            ("dev.raydo.app".to_string(), "dev.raydo.app.Detail".to_string())
        );
    }

    #[test]
    fn multiwindow_paired_rects_share_the_divider_exactly() {
        let display = raydo_wm::DisplaySpec::reference_with_insets(raydo_wm::display::InsetsMode::Report);
        for ratio in [0.2_f32, 0.3, 0.5, 0.7, 0.8] {
            let (top, bottom) = paired_rects(&display, SplitOrientation::Horizontal, ratio);
            assert_eq!(top.top, display.frame.top);
            assert_eq!(top.bottom, bottom.top);
            assert_eq!(bottom.bottom, display.frame.bottom);
            let (left, right) = paired_rects(&display, SplitOrientation::Vertical, ratio);
            assert_eq!(left.right, right.left);
            assert_eq!(right.right, display.frame.right);
        }
        let (top, bottom) = paired_rects(&display, SplitOrientation::Horizontal, 0.7);
        assert_eq!(top, RectI::new(0, 0, 1080, 1680));
        assert_eq!(bottom, RectI::new(0, 1680, 1080, 2400));
    }

    #[test]
    fn multiwindow_orientation_and_component_args_are_validated() {
        assert_eq!(
            parse_orientation(&json!({})).unwrap(),
            SplitOrientation::Horizontal
        );
        assert_eq!(
            parse_orientation(&json!({"orientation": "vertical"})).unwrap(),
            SplitOrientation::Vertical
        );
        assert!(parse_orientation(&json!({"orientation": "diagonal"})).is_err());
        assert!(component_arg(&json!({"top": "  "}), "top").is_err());
        assert!(component_arg(&json!({"top": 3}), "top").is_err());
        assert_eq!(
            component_arg(&json!({"top": " .Main "}), "top").unwrap(),
            ".Main"
        );
    }
}

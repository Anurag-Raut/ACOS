//! Mini `ActivityTaskManager` / `ActivityManager`: process attach and the
//! activity lifecycle transaction stream.
//!
//! The recorded order this crate is checked against is
//! `fixtures/reference/hello-views/art-api34-x86_64/lifecycle-summary.txt`:
//!
//! ```text
//! onCreate → onStart → onResume
//! onPause → onStop → onSaveInstanceState → onDestroy
//! onCreate → onStart → onResume
//! ...
//! ```
//!
//! Raydo emits a typed [`LifecycleEvent`] stream (also converted to
//! [`raydo_protocol::Event`]) and a typed [`ClientTransaction`] stream. The
//! parcelable encoding of `ClientTransaction` is a documented V1 gap: the item
//! types are complete, the framework `ClientTransaction.writeToParcel` bytes are
//! not (it needs `LaunchActivityItem`/`ResumeActivityItem`/`TransactionExecutor`
//! parcelables from the VM). See `results/services/GAPS.md`.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_protocol::{Event, LifecycleState};
use raydo_wm::RectI;

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceObject, Wiring};
use crate::parcelable;
use crate::value::{Bundle, Parcelable, Value};

/// Activity lifecycle state (the mini-ATMS's authoritative model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityLifecycle {
    /// No activity record.
    Uncreated,
    /// `onCreate` ran.
    Created,
    /// `onStart` ran.
    Started,
    /// `onResume` ran.
    Resumed,
    /// `onPause` ran.
    Paused,
    /// `onStop` ran.
    Stopped,
    /// `onDestroy` ran.
    Destroyed,
}

impl ActivityLifecycle {
    /// Apply a transition, returning the new state or `None` when illegal.
    #[must_use]
    pub fn apply(self, transition: Transition) -> Option<Self> {
        use ActivityLifecycle::*;
        use Transition::*;
        match (self, transition) {
            (Uncreated, Create) | (Destroyed, Create) | (Destroyed, Relaunch) => Some(Created),
            // SYSUI2: an Activity can be started/resumed again from `Stopped`.
            // AOSP's `ActivityThread.handleResumeActivity` for a stopped record
            // runs `performRestartActivity` + the resume, and the caller of a
            // finished Activity is exactly that case: the host paused and
            // stopped it while the permission dialog was the top, then resumes
            // it with the `ActivityResultItem` (`deliver_result`), which the
            // guest reports back as `activityResumed`. Refusing
            // `Stopped -> Resume` dropped the caller's restart.
            (Created, Start) | (Paused, Start) | (Stopped, Start) => Some(Started),
            (Started, Resume) | (Paused, Resume) | (Stopped, Resume) => Some(Resumed),
            (Resumed, Pause) => Some(Paused),
            (Paused, Stop) | (Started, Stop) => Some(Stopped),
            (Stopped, Destroy) | (Paused, Destroy) | (Resumed, Destroy) | (Created, Destroy) => {
                Some(Destroyed)
            }
            // A config-change relaunch tears the activity down and creates it
            // again with the saved state in one transaction.
            (Resumed, Relaunch) | (Paused, Relaunch) | (Stopped, Relaunch) => Some(Created),
            _ => None,
        }
    }

    /// The protocol state for the `onCreate`/`onStart` events a launch emits.
    #[must_use]
    pub fn is_alive(self) -> bool {
        !matches!(self, Self::Uncreated | Self::Destroyed)
    }
}

/// A lifecycle transition request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// `onCreate`.
    Create,
    /// `onStart`.
    Start,
    /// `onResume`.
    Resume,
    /// `onPause`.
    Pause,
    /// `onStop`.
    Stop,
    /// `onDestroy`.
    Destroy,
    /// Config-change relaunch.
    Relaunch,
}

/// One `ClientTransaction` item (the typed item stream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientTransactionItem {
    /// `LaunchActivityItem`.
    LaunchActivity {
        /// Activity class name.
        activity: String,
    },
    /// `ResumeActivityItem`.
    ResumeActivity,
    /// `PauseActivityItem`.
    PauseActivity {
        /// `finished`.
        finished: bool,
        /// `mUserLeaving`: `onUserLeaveHint` runs in the paused activity.
        user_leaving: bool,
        /// `autoEnteringPip`: the framework marks the activity as in PiP before
        /// `onPause` runs.
        auto_entering_pip: bool,
    },
    /// `StopActivityItem`.
    StopActivity {
        /// `showWindow`.
        show_window: bool,
    },
    /// `DestroyActivityItem`.
    DestroyActivity {
        /// `finished`.
        finished: bool,
    },
    /// `RelaunchActivityItem` (config change).
    RelaunchActivity {
        /// The saved instance state carried across the relaunch.
        saved_clicks: u32,
    },
    /// `ActivityResultItem` callback only (no lifecycle resume).
    ActivityResult,
}

impl ClientTransactionItem {
    /// Stable integer code used by the curated parcel.
    #[must_use]
    pub fn code(&self) -> i32 {
        match self {
            Self::LaunchActivity { .. } => 1,
            Self::ResumeActivity => 2,
            Self::PauseActivity { .. } => 3,
            Self::StopActivity { .. } => 4,
            Self::DestroyActivity { .. } => 5,
            Self::RelaunchActivity { .. } => 6,
            Self::ActivityResult => 7,
        }
    }

    /// The framework parcelable one lifecycle item is written as.
    ///
    /// The item encodings live in [`crate::client_transaction`] (MPROC6): the
    /// host builds launch transactions and lifecycle transactions with the
    /// **same** item constructors, from the image's own `writeToParcel` order
    /// (this image's `StopActivityItem` has no `showWindow` on the wire, and its
    /// `PauseActivityItem` carries `mAutoEnteringPip`). `None` means Raydo has no
    /// decoded shape for the item on this path (a launch is built from the
    /// resolved intent + `ActivityInfo`, which only the launch encoder has), and
    /// nothing is written for it — the item is never invented.
    #[must_use]
    pub fn to_parcelable(&self) -> Option<Parcelable> {
        match self {
            // `PauseActivityItem(mFinished, mUserLeaving, mConfigChanges,
            // mDontReport, mAutoEnteringPip)`.
            Self::PauseActivity {
                finished,
                user_leaving,
                auto_entering_pip,
            } => Some(crate::client_transaction::pause_item(
                *finished,
                *user_leaving,
                0,
                false,
                *auto_entering_pip,
            )),
            // `StopActivityItem(configChanges)`.
            Self::StopActivity { .. } => Some(crate::client_transaction::stop_item(0)),
            // `ResumeActivityItem(procState, updateProcState, isForward,
            // shouldSendCompatFakeFocus)`; `PROCESS_STATE_TOP` is 2
            // (`ProcessList`), and the process state is genuinely re-evaluated.
            Self::ResumeActivity => Some(crate::client_transaction::resume_item(
                2, true, false, false,
            )),
            // `DestroyActivityItem(mFinished, mConfigChanges)`.
            Self::DestroyActivity { finished } => {
                Some(crate::client_transaction::destroy_item(*finished, 0))
            }
            Self::LaunchActivity { .. }
            | Self::RelaunchActivity { .. }
            | Self::ActivityResult => None,
        }
    }

    /// The lifecycle events this item executes in the app.
    #[must_use]
    pub fn events(&self) -> Vec<LifecycleState> {
        match self {
            Self::LaunchActivity { .. } => vec![LifecycleState::Created, LifecycleState::Started],
            Self::ResumeActivity => vec![LifecycleState::Resumed],
            Self::PauseActivity { .. } => vec![LifecycleState::Paused],
            Self::StopActivity { .. } => vec![LifecycleState::Stopped],
            Self::DestroyActivity { .. } => vec![LifecycleState::Destroyed],
            Self::RelaunchActivity { .. } => vec![LifecycleState::Recreated],
            Self::ActivityResult => Vec::new(),
        }
    }
}

/// A typed `android.app.servertransaction.ClientTransaction`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientTransaction {
    /// Items in execution order.
    pub items: Vec<ClientTransactionItem>,
}

impl ClientTransaction {
    /// Append an item.
    pub fn push(&mut self, item: ClientTransactionItem) {
        self.items.push(item);
    }

    /// Encode the curated `ClientTransaction` parcel (item codes only).
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        Parcelable::ordered(
            "android.app.servertransaction.ClientTransaction",
            vec![Value::IntArray(Some(
                self.items.iter().map(ClientTransactionItem::code).collect(),
            ))],
        )
    }

    /// The **framework wire shape** of a one-item lifecycle transaction.
    ///
    /// `ClientTransaction.writeToParcel` (image dex) writes the activity-token
    /// presence flag + binder, the named lifecycle request, and the
    /// **callbacks-presence** flag. A lifecycle-only transaction has no
    /// callbacks, so the framework writes `false` and then no list at all
    /// (`mActivityCallbacks` stays null in `ClientTransaction.obtain`; MPROC6
    /// answered MPROC5's open question with the image's bytecode and the
    /// real-Java differential, and MPROC5b measured the failure it caused: the
    /// old encoding wrote a binder behind a `false` token marker and a `-1`
    /// list count behind a `false` callbacks marker, so the guest read a null
    /// token — `proc-a-paused-or-stopped-under-b` FAIL in run0/run1). The item
    /// is the transaction's lifecycle request, which is exactly what
    /// `TransactionExecutor` runs on the app's main thread. The encoding itself
    /// is the one [`crate::client_transaction`] encoder (MPROC6), shared with
    /// the launch path.
    ///
    /// `None` when the item has no decoded shape (nothing is fabricated).
    #[must_use]
    pub fn lifecycle_parcelable(item: &ClientTransactionItem, token: u64) -> Option<Parcelable> {
        let item = item.to_parcelable()?;
        Some(crate::client_transaction::client_transaction(
            Some(raydo_parcel::BinderId(token)),
            Some(item),
            Vec::new(),
        ))
    }
}

/// Typed `AppBindData` for `IApplicationThread.bindApplication`.
///
/// The field names follow `ActivityThread$AppBindData`; the parcel encoding is a
/// gap (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BindApplicationData {
    /// `processName`.
    pub process_name: String,
    /// `appInfo.packageName`.
    pub package_name: String,
    /// `appInfo.sourceDir`.
    pub source_dir: String,
    /// `appInfo.dataDir`.
    pub data_dir: String,
    /// `appInfo.nativeLibraryDir`.
    pub native_library_dir: String,
    /// `appInfo.uid`.
    pub uid: i32,
    /// `instrumentationName` (null on the launch path).
    pub instrumentation_name: Option<String>,
    /// `appInfo.className` (the `Application` class).
    pub app_class: String,
    /// `providers` (none for hello-views).
    pub providers: Vec<String>,
    /// `isRestrictedBackupMode`.
    pub restricted_backup_mode: bool,
    /// `persistent`.
    pub persistent: bool,
}

/// The synthetic activity token used by the in-process launch flow.
pub const FIXTURE_ACTIVITY_TOKEN: u64 = 0xabc;

/// The **primary** process's tag: the session's own guest, started by the
/// launcher (`RAYDO_PROCESS_TAG` = 0). Its guest marshals its own launches and
/// mints its own activity tokens, so the host owes it only launches the guest
/// could not ask for itself (`LaunchOrigin::Host`, MERGEFIX2).
pub const PRIMARY_PROCESS_TAG: u32 = 0;

/// Bit 32 of a binder id: the peer's `JAVA_TAG` (`raydo-binder-peer`), i.e. a
/// binder object owned by the guest JVM. Activity tokens minted by the guest's
/// `ActivityThread` arrive with this bit set; host-minted binder ids do not.
const GUEST_JAVA_BINDER_TAG: u64 = 1 << 32;

/// API 34 `ActivityInfo.SCREEN_ORIENTATION_*` values.
pub const SCREEN_ORIENTATION_UNSET: i32 = -2;
/// Default when no orientation was requested.
pub const SCREEN_ORIENTATION_UNSPECIFIED: i32 = -1;
/// Fixed landscape.
pub const SCREEN_ORIENTATION_LANDSCAPE: i32 = 0;
/// Fixed portrait.
pub const SCREEN_ORIENTATION_PORTRAIT: i32 = 1;
/// User preference.
pub const SCREEN_ORIENTATION_USER: i32 = 2;
/// Activity behind this one.
pub const SCREEN_ORIENTATION_BEHIND: i32 = 3;
/// Sensor orientation.
pub const SCREEN_ORIENTATION_SENSOR: i32 = 4;
/// No sensor orientation.
pub const SCREEN_ORIENTATION_NOSENSOR: i32 = 5;
/// Sensor landscape.
pub const SCREEN_ORIENTATION_SENSOR_LANDSCAPE: i32 = 6;
/// Sensor portrait.
pub const SCREEN_ORIENTATION_SENSOR_PORTRAIT: i32 = 7;
/// Reverse landscape.
pub const SCREEN_ORIENTATION_REVERSE_LANDSCAPE: i32 = 8;
/// Reverse portrait.
pub const SCREEN_ORIENTATION_REVERSE_PORTRAIT: i32 = 9;
/// Full sensor orientation.
pub const SCREEN_ORIENTATION_FULL_SENSOR: i32 = 10;
/// User landscape.
pub const SCREEN_ORIENTATION_USER_LANDSCAPE: i32 = 11;
/// User portrait.
pub const SCREEN_ORIENTATION_USER_PORTRAIT: i32 = 12;
/// Full user orientation.
pub const SCREEN_ORIENTATION_FULL_USER: i32 = 13;
/// Locked to the current rotation.
pub const SCREEN_ORIENTATION_LOCKED: i32 = 14;

/// `Process.INVALID_UID`.
pub const INVALID_UID: i32 = -1;

/// Whether `requested_orientation` is a valid API 34 orientation constant.
///
/// `SCREEN_ORIENTATION_UNSET` (-2) is an internal sentinel, not an app request;
/// the accepted values are `-1..=14`.
#[must_use]
pub fn is_valid_requested_orientation(requested_orientation: i32) -> bool {
    (SCREEN_ORIENTATION_UNSPECIFIED..=SCREEN_ORIENTATION_LOCKED)
        .contains(&requested_orientation)
}

/// One resolved orientation target queued for a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrientationTarget {
    /// Process tag that owns the activity token.
    pub process_tag: u32,
    /// Activity token whose requested orientation changed.
    pub token: u64,
    /// The saved API 34 orientation constant.
    pub requested_orientation: i32,
    /// Resolved Surface rotation (`0..=3`).
    pub rotation: u8,
    /// Monotonic publication generation.
    pub generation: u64,
}

/// `config_pictureInPictureMinAspectRatio` / `config_pictureInPictureMaxAspectRatio`.
pub const PIP_MIN_ASPECT_RATIO: f32 = 0.418_410_04;
pub const PIP_MAX_ASPECT_RATIO: f32 = 2.39;
/// `config_pictureInPictureDefaultAspectRatio`.
pub const PIP_DEFAULT_ASPECT_RATIO: f32 = 1.777_778;
/// `config_pictureInPictureMaxNumberOfActions`.
pub const PIP_MAX_ACTIONS: usize = 3;

/// One `RemoteAction` from `PictureInPictureParams`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipAction {
    /// Action title.
    pub title: Option<String>,
    /// Action content description.
    pub description: Option<String>,
    /// `RemoteAction.isEnabled()`.
    pub enabled: bool,
    /// `RemoteAction.shouldShowIcon()`.
    pub should_show_icon: bool,
    /// The `PendingIntent` binder the action sends; `0` when absent.
    pub pending_intent: u64,
}

/// One `PictureInPictureParams` as the framework sent it, with the "set"
/// information preserved (so `copyOnlySet` merge semantics match stock).
#[derive(Debug, Clone, PartialEq)]
pub struct PipParams {
    /// `mAspectRatio` (`None` = not set).
    pub aspect_ratio: Option<(i32, i32)>,
    /// `mExpandedAspectRatio` (null explicitly clears on merge, like stock).
    pub expanded_aspect_ratio: Option<(i32, i32)>,
    /// `hasSetActions()`: a present empty list is distinct from null.
    pub actions_set: bool,
    /// User actions, truncated to `PIP_MAX_ACTIONS`.
    pub actions: Vec<PipAction>,
    /// `hasSetCloseAction()`.
    pub close_action_set: bool,
    /// Close action when set.
    pub close_action: Option<PipAction>,
    /// `hasSourceBoundsHint()`.
    pub source_rect_hint_set: bool,
    /// Source rect hint in display coordinates.
    pub source_rect_hint: Option<(i32, i32, i32, i32)>,
    /// `mAutoEnterEnabled` (`None` = not set).
    pub auto_enter_enabled: Option<bool>,
    /// `mSeamlessResizeEnabled` (`None` = not set; stock getter defaults true).
    pub seamless_resize_enabled: Option<bool>,
    /// `mTitle`.
    pub title: Option<String>,
    /// `mSubtitle`.
    pub subtitle: Option<String>,
    /// `mIsLaunchIntoPip`.
    pub launch_into_pip: Option<bool>,
}

impl PipParams {
    /// Default stock `PictureInPictureParams.Builder().build()`.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            aspect_ratio: None,
            expanded_aspect_ratio: None,
            actions_set: false,
            actions: Vec::new(),
            close_action_set: false,
            close_action: None,
            source_rect_hint_set: false,
            source_rect_hint: None,
            auto_enter_enabled: None,
            seamless_resize_enabled: None,
            title: None,
            subtitle: None,
            launch_into_pip: None,
        }
    }

    /// `PictureInPictureParams.copyOnlySet`: merge only the fields the caller
    /// set, and always replace the expanded aspect ratio (null unsets it).
    pub fn copy_only_set(&mut self, other: &Self) {
        if other.aspect_ratio.is_some() {
            self.aspect_ratio = other.aspect_ratio;
        }
        self.expanded_aspect_ratio = other.expanded_aspect_ratio;
        if other.actions_set {
            self.actions_set = true;
            self.actions = other.actions.clone();
        }
        if other.close_action_set {
            self.close_action_set = true;
            self.close_action = other.close_action.clone();
        }
        if other.source_rect_hint_set {
            self.source_rect_hint_set = true;
            self.source_rect_hint = other.source_rect_hint;
        }
        if other.auto_enter_enabled.is_some() {
            self.auto_enter_enabled = other.auto_enter_enabled;
        }
        if other.seamless_resize_enabled.is_some() {
            self.seamless_resize_enabled = other.seamless_resize_enabled;
        }
        if other.title.is_some() {
            self.title = other.title.clone();
        }
        if other.subtitle.is_some() {
            self.subtitle = other.subtitle.clone();
        }
        if other.launch_into_pip.is_some() {
            self.launch_into_pip = other.launch_into_pip;
        }
    }

    /// `hasSetAspectRatio`.
    #[must_use]
    pub fn has_set_aspect_ratio(&self) -> bool {
        self.aspect_ratio.is_some()
    }

    /// `getAspectRatioFloat`.
    #[must_use]
    pub fn aspect_ratio_float(&self) -> Option<f32> {
        self.aspect_ratio.map(|(n, d)| n as f32 / d as f32)
    }

    /// `isAutoEnterEnabled`.
    #[must_use]
    pub fn is_auto_enter_enabled(&self) -> bool {
        self.auto_enter_enabled.unwrap_or(false)
    }

    /// `isSeamlessResizeEnabled`.
    #[must_use]
    pub fn is_seamless_resize_enabled(&self) -> bool {
        self.seamless_resize_enabled.unwrap_or(true)
    }

    /// JSON view for `multiwindow status` and `observe`.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "has_set_aspect_ratio": self.has_set_aspect_ratio(),
            "aspect_ratio": self.aspect_ratio,
            "expanded_aspect_ratio": self.expanded_aspect_ratio,
            "has_set_actions": self.actions_set,
            "actions": self.actions.iter().map(|a| serde_json::json!({
                "title": a.title,
                "description": a.description,
                "enabled": a.enabled,
                "should_show_icon": a.should_show_icon,
            })).collect::<Vec<_>>(),
            "has_set_close_action": self.close_action_set,
            "close_action": self.close_action.as_ref().map(|a| serde_json::json!({
                "title": a.title,
                "description": a.description,
                "enabled": a.enabled,
                "should_show_icon": a.should_show_icon,
            })),
            "has_source_bounds_hint": self.source_rect_hint_set,
            "source_rect_hint": self.source_rect_hint.map(|(l,t,r,b)| [l,t,r,b]),
            "auto_enter_enabled": self.is_auto_enter_enabled(),
            "seamless_resize_enabled": self.is_seamless_resize_enabled(),
            "title": self.title,
            "subtitle": self.subtitle,
            "is_launch_into_pip": self.launch_into_pip.unwrap_or(false),
        })
    }
}

/// One pinned activity (PiP) record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPip {
    /// Activity token.
    pub token: u64,
    /// Activity class.
    pub activity: String,
    /// Owning process tag.
    pub process_tag: u32,
    /// Task id.
    pub task_id: i32,
    /// Pinned bounds `[left, top, right, bottom]` in display pixels.
    pub bounds: [i32; 4],
    /// Number of remote actions exposed by the current params.
    pub action_count: usize,
    /// Whether a close action is set.
    pub has_close_action: bool,
    /// Validated source rect hint in display pixels, if any
    /// (`PipBoundsAlgorithm.getValidSourceHintRect`).
    pub source_rect_hint: Option<[i32; 4]>,
}

/// PiP state on the session's `AtmsState`.
#[derive(Debug, Clone, Default)]
pub struct PipState {
    /// The one pinned PiP task, if any.
    pub pinned: Option<PinnedPip>,
    /// Per-activity picture-in-picture params (`copyOnlySet` merged).
    pub params: std::collections::BTreeMap<u64, PipParams>,
    /// Per-package aspect-ratio changes used by the 60/minute quota.
    pub aspect_ratio_events: Vec<(String, std::time::Instant)>,
    /// Whether the PiP menu is open on the pinned window.
    pub menu_open: bool,
    /// Host compositor layer handle of the visible PiP menu, when one was
    /// created (`None` until the menu opens, and in hosts without C1).
    pub menu_layer: Option<u64>,
    /// Guest commands queued by app-initiated PiP calls, drained by the
    /// launcher's live serve loop.
    pub commands: Arc<Mutex<std::collections::VecDeque<crate::host::GuestCommand>>>,
}

/// Result of an agent-driven PiP transition (enter, expand or close).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipControlTransition {
    /// Task whose bounds or windowing mode changed.
    pub task_id: i32,
    /// Owning guest process tag.
    pub process: u32,
    /// Activity class.
    pub activity: String,
    /// `WindowConfiguration.WINDOWING_MODE_*` after the transition.
    pub windowing_mode: i32,
    /// Task bounds in display pixels after the transition.
    pub bounds: RectI,
    /// Task app bounds in display pixels after the transition.
    pub app_bounds: RectI,
}

/// What a tap at a display point did to the pinned PiP window and its menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipMenuTap {
    /// The point is outside the pinned window and the menu was closed: deliver
    /// the touch to the app below as usual.
    NotHandled,
    /// The menu opened or closed with no item hit.
    Toggled {
        /// Menu state after the tap.
        open: bool,
    },
    /// The close button was hit.
    Close,
    /// The expand button was hit.
    Expand,
    /// A remote action slot was hit.
    Action {
        /// Zero-based action index.
        index: usize,
        /// Whether the action was enabled (`RemoteAction.isEnabled()`).
        enabled: bool,
    },
    /// The menu was open and the tap landed outside the pinned window; the
    /// tap dismissed the menu and did not reach an app.
    Dismissed,
}

/// What a swipe did to the pinned PiP window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipSwipeOutcome {
    /// The swipe neither started on the pinned window nor dismissed its menu.
    NotHandled,
    /// The swipe dismissed an open PiP menu.
    DismissedMenu,
    /// The swipe started on the pinned window and moved it (possibly snapped
    /// back to the same edge).
    Moved {
        /// Pinned task state after the drag.
        transition: PipControlTransition,
        /// Whether the snapped bounds differ from the bounds before the drag.
        changed: bool,
    },
}

/// Result of firing one PiP remote action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipActionFired {
    /// Zero-based action index.
    pub index: usize,
    /// Action title, if set.
    pub title: Option<String>,
    /// PendingIntent sender binder that was fired.
    pub sender: u64,
    /// Delivery result (`IActivityManager` start/service/broadcast answer).
    pub start_result: i32,
}

/// A content provider published by a guest process.
#[derive(Debug, Clone)]
pub struct GuestProvider {
    /// Authority key this entry answers.
    pub authority: String,
    /// Owning package.
    pub package: String,
    /// Provider class.
    pub class: String,
    /// Resolved provider process name.
    pub process_name: String,
    /// Published `IContentProvider` binder id.
    pub binder: u64,
    /// Full `ProviderInfo` payload from the published holder.
    pub info: Parcelable,
    /// Process tag that published the provider.
    pub publisher_tag: u32,
}

/// A caller blocked in `ActivityThread.acquireProvider` waiting for a provider
/// process to publish.
#[derive(Debug, Clone)]
pub struct PendingMimeTypeRequest {
    pub authority: String,
    pub uri: String,
    pub callback: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderWaiter {
    /// Requested authority.
    pub authority: String,
    /// Caller's `IApplicationThread` binder id.
    pub caller_thread: u64,
    /// Requested user id.
    pub user_id: i32,
}

/// MPROC5/SYSUI4: one `IApplicationThread` lifecycle call queued for a
/// specific process's app thread.
///
/// The encoded `args` are what the peer writes; the typed `item` and its
/// `token` are kept too, because AOSP withdraws a pause/stop that has been
/// superseded by the caller's result delivery **before** it is sent
/// (`ActivityRecord.sendResult` stores the result while the caller is not
/// resumed; `TaskFragment.resumeTopActivity` then resumes it with the result in
/// one transaction, so the server never pauses/stops an activity it is about
/// to resume).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingLifecycleCall {
    /// Process tag that owns the target `IApplicationThread`.
    pub tag: u32,
    /// Activity token the item targets.
    pub token: u64,
    /// The typed item (pause/stop/resume/result transaction).
    pub item: ClientTransactionItem,
    /// `IApplicationThread` method (always `scheduleTransaction` today).
    pub method: String,
    /// Encoded call arguments.
    pub args: Vec<Value>,
}

const WINDOWING_MODE_FULLSCREEN: i32 = 1;
const WINDOWING_MODE_PINNED: i32 = 2;
const WINDOWING_MODE_FREEFORM: i32 = 5;
const INVALID_WINDOWING_MODE: i32 = -1;
const LOCK_TASK_MODE_NONE: i32 = 0;
const LOCK_TASK_MODE_LOCKED: i32 = 1;
const LOCK_TASK_MODE_PINNED: i32 = 2;
const LOCK_TASK_LAUNCH_MODE_NEVER: i32 = 1;
const LOCK_TASK_LAUNCH_MODE_ALWAYS: i32 = 2;
const LOCK_TASK_LAUNCH_MODE_IF_ALLOWLISTED: i32 = 3;
const LOCK_TASK_AUTH_DONT_LOCK: i32 = 0;
const LOCK_TASK_AUTH_PINNABLE: i32 = 1;
const LOCK_TASK_AUTH_LAUNCHABLE: i32 = 2;
const LOCK_TASK_AUTH_ALLOWLISTED: i32 = 3;
const LOCK_TASK_AUTH_LAUNCHABLE_PRIV: i32 = 4;
const FULLSCREEN_MODE_REQUEST_EXIT: i32 = 0;
const FULLSCREEN_MODE_REQUEST_ENTER: i32 = 1;
const FULLSCREEN_RESULT_APPROVED: i32 = 0;
const FULLSCREEN_RESULT_FAILED_NOT_IN_FULLSCREEN_WITH_HISTORY: i32 = 1;
const FULLSCREEN_RESULT_FAILED_NOT_TOP_FOCUSED: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockTaskStartOutcome {
    Ignored,
    PinnedPrompt,
    Started,
}

/// One activity record.
#[derive(Debug, Clone)]
pub struct ActivityRecord {
    /// Window/activity token binder.
    pub token: u64,
    /// Activity class name.
    pub activity: String,
    /// Task id.
    pub task_id: i32,
    /// Display id.
    pub display_id: i32,
    /// Lifecycle state.
    pub lifecycle: ActivityLifecycle,
    /// `activityResumed` reported.
    pub resumed: bool,
    /// `activityIdle` reported (launch complete).
    pub idle: bool,
    /// `finish()` called.
    pub finished: bool,
    /// Saved instance state (`clicks`).
    pub saved_clicks: u32,
    /// MPROC7: the activity token that waits for this activity's result
    /// (`PendingLaunch.result_to`, i.e. the caller's activity token; `0` when
    /// nobody waits).
    pub result_to: u64,
    /// MPROC7: `startActivityForResult` request code (`-1`/`0` for a plain
    /// `startActivity`).
    pub request_code: i32,
    /// SYSUI1: the AIDL `resultWho` string (`Activity.requestPermissions`
    /// passes `"@android:requestPermissions:"`; a normal launch passes null).
    /// `Activity.dispatchActivityResult` routes a non-null who through the
    /// fragment/permission paths instead of `onActivityResult`.
    pub result_who: Option<String>,
    /// MPROC7: the result `finish(resultCode, data)` set (`RESULT_CANCELED` =
    /// `0` until the app sets one).
    pub result_code: i32,
    /// MPROC7: the result `Intent` (`finish`'s data; `None` when it passed
    /// `null`).
    pub result_data: Option<crate::ams::IntentFacts>,
    /// MPROC7: the result was taken from the record and queued to the caller's
    /// `IApplicationThread` (delivered once).
    pub result_delivered: bool,
    /// `IActivityClientController.onBackPressed` arrived for this token (ROT7).
    pub back_pressed: bool,
    /// `ActivityRecord.launchedFromUid` (`Process.INVALID_UID` when unknown).
    pub launched_from_uid: i32,
    /// `ActivityRecord.mShareIdentity` (`ActivityOptions.setShareIdentityEnabled`).
    pub share_identity: bool,
    /// `ActivityRecord.mShowWhenLocked`.
    pub show_when_locked: bool,
    /// `ActivityRecord.mTurnScreenOn`.
    pub turn_screen_on: bool,
    /// `ActivityRecord.mEnableRecentsScreenshot`.
    pub recents_screenshot_enabled: bool,
    /// `ActivityRecord.immersive`.
    pub immersive: bool,
    /// `ActivityRecord.occludesParent` (`convertFromTranslucent`/`convertToTranslucent`).
    pub occludes_parent: bool,
    /// `WindowConfiguration.WINDOWING_MODE_*` for this activity's task.
    pub windowing_mode: i32,
    /// `Task.mMultiWindowRestoreWindowingMode` (`-1` when no restore mode).
    pub restore_windowing_mode: i32,
    /// `ActivityRecord.requestedVrComponent`.
    pub requested_vr_component: Option<String>,
}

impl ActivityRecord {
    fn new(token: u64, activity: impl Into<String>) -> Self {
        Self {
            token,
            activity: activity.into(),
            task_id: 10,
            display_id: 0,
            lifecycle: ActivityLifecycle::Uncreated,
            resumed: false,
            idle: false,
            finished: false,
            saved_clicks: 0,
            result_to: 0,
            request_code: 0,
            result_who: None,
            result_code: 0,
            result_data: None,
            result_delivered: false,
            back_pressed: false,
            launched_from_uid: INVALID_UID,
            share_identity: false,
            show_when_locked: false,
            turn_screen_on: false,
            recents_screenshot_enabled: true,
            immersive: false,
            occludes_parent: true,
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            restore_windowing_mode: INVALID_WINDOWING_MODE,
            requested_vr_component: None,
        }
    }
}

/// Saved state an activity reported in `activityStopped`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedInstanceState {
    /// `mIcicle` (`Bundle` saved instance state).
    pub state: Option<Bundle>,
    /// `mPersistentState` (`PersistableBundle`).
    pub persistent_state: Option<Bundle>,
    /// Task description (`CharSequence` plain text).
    pub description: Option<String>,
}

/// One typed lifecycle event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleEvent {
    /// The protocol state.
    pub state: LifecycleState,
    /// Activity class name.
    pub activity: Option<String>,
}

/// The process record.
#[derive(Debug, Clone)]
pub struct ProcessRecord {
    /// MPROC4 step 3b: the app process's tag (`0` = the launched/primary
    /// process). One record per tag; a tag is what names a process here.
    pub tag: u32,
    /// The process's pid **in the host's pid namespace** — the number `ps`
    /// shows and the one the kernel reports through `SO_PEERCRED` on the guest's
    /// driver socket (BINDERPID). `0` means the pid is not known yet (a host
    /// test that never connects a guest); it is never a placeholder, because a
    /// placeholder is indistinguishable from a real pid to every caller of
    /// `Binder.getCallingPid()`.
    pub pid: i32,
    /// The pid in the PID namespace of the process: what `Process.myPid()`
    /// answers there. The two pids are equal without a nested namespace.
    pub guest_pid: i32,
    /// uid.
    pub uid: i32,
    /// Package name.
    pub package_name: String,
    pub process_name: String,
    /// `IApplicationThread` binder.
    pub app_thread: Option<u64>,
    /// `attachApplication` seq.
    pub attach_seq: i64,
    /// `finishAttachApplication` seen.
    pub attached: bool,
    /// Render thread tid.
    pub render_thread_tid: Option<i32>,
    /// MPROC5c: when this process last held the foreground (its spawn time for a
    /// process that never resumed). The idle kill measures from here.
    pub last_active: std::time::Instant,
}

/// One `PatternMatcher` element of an `IntentFilter` (scheme-specific part or
/// data path), reduced from the decoded parcelable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatternFacts {
    /// The pattern text (`mPattern`).
    pub pattern: Option<String>,
    /// `PatternMatcher.mType` (`PATTERN_LITERAL` = 0, `PATTERN_PREFIX` = 1,
    /// `PATTERN_SIMPLE_GLOB` = 2, `PATTERN_ADVANCED_GLOB` = 3).
    pub kind: i32,
}

/// One `IntentFilter$AuthorityEntry` element, reduced from the decoded
/// parcelable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthorityFacts {
    /// The host the entry was written for (`mOrigHost`).
    pub host: Option<String>,
    /// `mPort`, `-1` when the entry accepts any port.
    pub port: i32,
    /// `mWild` (`*.example.com`).
    pub wild: bool,
}

/// A dynamic receiver registration: `registerReceiver` /
/// `registerReceiverWithFeature` recorded exactly as the guest sent it.
///
/// The filter is reduced to its facts (the same order as
/// [`crate::parcelable`]'s `android.content.IntentFilter` spec) so the record
/// outlives the decoded parcel and can be inspected from tests and the event
/// stream. The receiver binder is kept as the numeric peer id, which is what
/// `unregisterReceiver` matches on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReceiverRegistration {
    /// The `IIntentReceiver` binder the guest registered.
    pub receiver: u64,
    /// `callerPackage` (arg 1 of both forms).
    pub package: String,
    /// `receiverId` (arg 3) on the WithFeature form; empty otherwise.
    pub receiver_id: String,
    /// Authenticated caller UID (`Binder.getCallingUid()`).
    pub uid: u32,
    /// Sender permission required by the registration.
    pub required_permission: Option<String>,
    /// `registerReceiver…` flags (arg 8 / arg 6): `RECEIVER_EXPORTED` etc.
    pub flags: i32,
    /// `IntentFilter.actions`.
    pub actions: Vec<String>,
    /// `IntentFilter.categories`.
    pub categories: Vec<String>,
    /// `IntentFilter.dataSchemes`.
    pub schemes: Vec<String>,
    /// `IntentFilter.mStaticDataTypes`.
    pub static_data_types: Vec<String>,
    /// `IntentFilter.mDataTypes`.
    pub data_types: Vec<String>,
    /// `IntentFilter.mMimeGroups`.
    pub mime_groups: Vec<String>,
    /// `IntentFilter.dataSchemeSpecificParts`.
    pub scheme_specific_parts: Vec<PatternFacts>,
    /// `IntentFilter.dataAuthorities`.
    pub authorities: Vec<AuthorityFacts>,
    /// `IntentFilter.dataPaths`.
    pub paths: Vec<PatternFacts>,
    /// `IntentFilter.priority`.
    pub priority: i32,
    /// `IntentFilter.hasStaticPartialTypes`.
    pub has_static_partial_types: bool,
    /// `IntentFilter.hasDynamicPartialTypes`.
    pub has_dynamic_partial_types: bool,
    /// `IntentFilter.autoVerify`.
    pub auto_verify: bool,
    /// `IntentFilter.mInstantAppVisibility`.
    pub instant_app_visibility: i32,
    /// `IntentFilter.mOrder`.
    pub order: i32,
}

/// U4: one host-provided process-death hook (ATMS state stays `Debug`).
#[derive(Clone)]
struct ProcessDeathHook(std::sync::Arc<dyn Fn(u32) + Send + Sync>);

impl std::fmt::Debug for ProcessDeathHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProcessDeathHook")
    }
}

/// One `IUidObserver` registration.
#[derive(Debug, Clone)]
struct UidObserverRegistration {
    observer: u64,
    which: i32,
    cutpoint: i32,
    uids: Option<Vec<i32>>,
    /// Last proc state reported to this registration, for cutpoint filtering.
    last_proc_states: std::collections::BTreeMap<i32, i32>,
}

/// One tracked `UidRecord`: the reported state and idle flag of a live uid.
#[derive(Debug, Clone)]
struct UidRecordState {
    set_proc_state: i32,
    set_capability: i32,
    idle: bool,
    set_idle: bool,
    proc_state_seq: i64,
}

impl UidRecordState {
    fn new() -> Self {
        Self {
            set_proc_state: 20,
            set_capability: 0,
            idle: true,
            set_idle: false,
            proc_state_seq: 0,
        }
    }
}

/// One raw uid change event, kept for shell observers such as `am watch-uids`.
#[derive(Debug, Clone)]
pub struct UidChangeEvent {
    pub id: u64,
    pub uid: i32,
    pub change: i32,
    pub proc_state: i32,
    pub capability: i32,
    pub seq: i64,
}

const UID_CHANGE_GONE: i32 = 1 << 0;
const UID_CHANGE_IDLE: i32 = 1 << 1;
const UID_CHANGE_ACTIVE: i32 = 1 << 2;
const UID_CHANGE_CACHED: i32 = 1 << 3;
const UID_CHANGE_UNCACHED: i32 = 1 << 4;
const UID_CHANGE_CAPABILITY: i32 = 1 << 5;
const UID_CHANGE_PROCSTATE: i32 = 1 << 31;
const UID_STATE_NONEXISTENT: i32 = 20;
const UID_STATE_RECEIVER: i32 = 11;
const UID_STATE_TRANSIENT_BACKGROUND: i32 = 8;

/// The mini-ATMS state machine.
#[derive(Debug)]
pub struct AtmsState {
    /// Process records, one per app process tag (MPROC4 step 3b).
    pub processes: Vec<ProcessRecord>,
    pub process_names: std::collections::BTreeMap<u32, String>,
    /// Activity records (V1: one).
    pub activities: Vec<ActivityRecord>,
    /// Saved state reported by `activityStopped`, keyed by activity token.
    pub saved_instance_states: std::collections::BTreeMap<u64, SavedInstanceState>,
    /// Typed event stream.
    pub events: Vec<LifecycleEvent>,
    /// Protocol event stream (with seq/timestamp).
    pub protocol_events: Vec<Event>,
    /// Transactions issued to `IApplicationThread`.
    pub transactions: Vec<ClientTransaction>,
    /// Pending `system -> app` calls as `(method, args)`.
    pub pending_app_thread_calls: Vec<(String, Vec<Value>)>,

    /// MPROC5: the top-of-task activity token of each process (`tag -> token`).
    ///
    /// A device keeps this in the task record (`Task.topRunningActivity`); one
    /// record per process is enough here because Raydo schedules one task per
    /// process, and it is what the cross-process pause/stop/resume rule reads.
    pub tops: std::collections::BTreeMap<u32, u64>,
    /// Tokens with a PauseActivityItem queued but no `activityPaused` report yet.
    pause_issued: std::collections::BTreeSet<u64>,
    /// MPROC5: lifecycle `ClientTransaction`s queued for a **specific**
    /// process's `IApplicationThread`. `AtmsService::call` encodes them into
    /// `PendingDelivery`s; the peer routes each to the process that owns the
    /// target binder. Kept typed as well as encoded so a superseded pause/stop
    /// can be withdrawn before it is sent (SYSUI4).
    pub pending_lifecycle_calls: Vec<PendingLifecycleCall>,
    /// Resumed activities that still need `IApplicationThread.scheduleEnterAnimationComplete`.
    pub pending_enter_animation_complete: Vec<(u32, u64)>,
    top_resumed: Option<u64>,
    pending_top_resumed: Vec<(u64, bool)>,
    /// Activities whose current resume has already armed the enter-animation delivery.
    enter_animation_reported: std::collections::BTreeSet<u64>,
    /// Resumed activities waiting for their first window draw.
    awaiting_enter_animation_draw: std::collections::BTreeSet<u64>,
    /// Current display rotation (`Surface.ROTATION_*`, `0..=3`).
    pub display_rotation: u8,
    /// User rotation preference (`0..=3`).
    pub user_rotation: u8,
    /// Whether sensor rotation is enabled (`Settings.System.ACCELEROMETER_ROTATION`).
    pub accelerometer_rotation: bool,
    /// Proposed sensor rotation, or `None` when no sensor proposal is available.
    pub sensor_rotation: Option<u8>,
    /// Requested orientation per activity token.
    pub activity_orientations: std::collections::BTreeMap<u64, i32>,
    /// Tokens whose current request came from an app call to the setter.
    explicit_orientation_requests: std::collections::BTreeSet<u64>,
    /// Last lifecycle-derived top plan `(token, request, rotation)`.
    orientation_top_plan: Option<(u64, i32, u8)>,
    /// Next orientation target generation.
    pub orientation_generation: u64,
    /// Orientation targets staged while the state lock is held.
    pub pending_orientation_targets: Vec<OrientationTarget>,
    /// Shared orientation queue, published after the state lock is dropped.
    pub orientation_targets: Arc<Mutex<std::collections::VecDeque<OrientationTarget>>>,
    /// MPROC5: the activity that was the session's top **before** the current
    /// one (`tag`, token). When the top finishes, stock resumes the activity
    /// below it in the task stack; Raydo keeps one task per process, so the
    /// record that just lost the top is the one below.
    pub previous_top: Option<(u32, u64)>,
    /// Token displaced by HOME whose next PauseActivity carries
    /// `user_leaving=true` (`onPictureInPictureRequested` + `onUserLeaveHint`).
    pub home_leave_target: Option<u64>,
    /// Token whose HOME user-leaving pause was sent. Its StopActivity waits for
    /// `activityPaused` and is skipped when it entered PiP there.
    pub home_leave_paused: Option<u64>,
    /// MPROC5: the session's foreground process tag, published to the launcher
    /// (`LiveHandles::top_process`) so the served probe tree/screenshot come
    /// from the process whose window is on top.
    pub top_process: Option<Arc<std::sync::atomic::AtomicU32>>,

    /// Pending `system -> app` calls to an arbitrary guest binder named by the
    /// transaction, as `(target binder, interface, method, args)` (ROT7).
    ///
    /// `IActivityClientController.onBackPressed` carries an
    /// `IRequestFinishCallback` the **server** is expected to call back; that
    /// callback binder is minted in the guest, so the reverse call goes through
    /// the same `CallResult::deliveries` path the `IApplicationThread`
    /// deliveries use (a `F_TXN` frame to the guest's Java binder).
    pub pending_reverse_calls: Vec<(u64, String, String, Vec<Value>)>,
    /// `LockTaskController.mLockTaskModeState` (`LOCK_TASK_MODE_*`).
    pub lock_task_mode: i32,
    /// `Task.mLockTaskUid` (`0` for a system-started lock task).
    pub lock_task_uid: i32,
    lock_task_effective_uid: i32,
    lock_task_token: Option<u64>,
    lock_task_task_id: Option<i32>,
    /// `LockTaskController.mLockTaskPackages` (user 0 allowlist).
    pub lock_task_packages: Vec<String>,
    /// `LockTaskController.mLockTaskFeatures` (user 0).
    pub lock_task_features: i32,
    unsupported: Vec<crate::host::UnsupportedNote>,
    /// Granted permissions (install-time manifest grants; the runtime table in
    /// [`crate::permissions`] wins for a permission it has an answer for).
    pub granted_permissions: Vec<String>,
    /// The one runtime-permission table, shared with the PMS and the
    /// `permissions` module (MODNOTIF2). `None` in a bare unit-test state, in
    /// which case a granted permission answers from `granted_permissions`.
    pub runtime_permissions:
        Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>>,
    /// Session URI permission grant table shared with `IUriGrantsManager`.
    pub uri_grants:
        Option<std::sync::Arc<std::sync::Mutex<crate::uri_grants::UriGrantStore>>>,
    /// SYSUI2: the result seam for a **system-UI app** (the notification
    /// shade). Published by the module that owns the app's records
    /// ([`crate::host::SystemUiResultSink`]); called from
    /// [`AtmsState::finish_activity`] with the result Intent the app set, and
    /// answers the content/action `PendingIntent` sender binders the system must
    /// fire — exactly what systemui's own controller does in its process. The
    /// module applies its own record changes; the sender table and the activity
    /// start stay here.
    pub system_ui_result_sink: crate::host::SystemUiResultSinkSlot,
    /// U4: host hook run when a process dies, before the activity below is
    /// resumed, so dead window input state is gone before the survivor relayouts.
    process_death_hook: Option<ProcessDeathHook>,
    /// Logical clock (ms) advanced per event; the VM supplies the real clock.
    clock_ms: u64,
    /// Next event seq.
    next_seq: u64,
    /// Controller binder.
    pub controller_binder: u64,
    /// Content-provider binder.
    pub provider_binder: u64,
    /// Guest-initiated activity/service/broadcast/provider state (W50-A).
    pub ams: crate::ams::AmsState,
    /// Dynamic receiver registrations (`registerReceiver[WithFeature]`), with
    /// the full decoded `IntentFilter` facts (W28).
    pub receiver_registrations: Vec<ReceiverRegistration>,
    /// The authorities backed by Rust providers (`settings`, …), with the
    /// reference counts `getContentProvider` maintains.
    pub provider_registry: crate::provider::ProviderRegistry,
    /// Providers published by guest processes, keyed by authority.
    pub guest_providers: std::collections::BTreeMap<String, GuestProvider>,
    /// Callers waiting for a provider process to publish.
    pub provider_waiters: Vec<ProviderWaiter>,
    /// Callers waiting for a provider process to publish for `getMimeTypeFilterAsync`.
    pub pending_mime_type_requests: Vec<PendingMimeTypeRequest>,
    /// Restart attempts for launching providers that crashed before publishing.
    provider_launch_restarts: std::collections::BTreeMap<String, u32>,
    /// Registered `IUidObserver` callbacks.
    uid_observers: Vec<UidObserverRegistration>,
    /// Tracked uid records, mirroring AOSP's active `UidRecord`s.
    uid_records: std::collections::BTreeMap<i32, UidRecordState>,
    /// Ordered raw uid change events for shell watchers.
    uid_event_log: Vec<UidChangeEvent>,
    /// Next event id.
    uid_event_next_id: u64,
    /// Pending `IUidObserver` oneway deliveries.
    pub(crate) pending_uid_deliveries: Vec<crate::host::PendingDelivery>,
    /// Manifest receivers whose owning package has no attached process yet.
    /// The process is started on demand and the receiver is delivered once
    /// the process attaches (`BroadcastQueue` cold start).
    deferred_manifest_receivers: Vec<crate::ams::PendingManifestReceiver>,
    /// Registered `IIntentReceiver` callbacks as host-held strong references.
    /// `registerReceiver` takes one, `unregisterReceiver` drops it, and the
    /// module detach / session teardown releases whatever is left
    /// (`crate::refs`): without it the guest's receiver node would be
    /// unrooted the moment the app's own reference goes away, and
    /// `performReceive` would answer `DEAD_OBJECT`.
    pub refs: crate::refs::GuestRefs,
    /// SYSUI3A: the session's **primary** package, named by the launcher (the
    /// only component that knows it). Stock AMS learns a process's name in
    /// `startProcessLocked`, before the fork, and `attachApplication` carries no
    /// package; Raydo's primary process is started by the launcher, so the
    /// launcher seeds it here. Without it the primary's `ProcessRecord` keeps an
    /// empty name, and an empty name cannot answer "what launch is pending for
    /// this process?" (`Peer::package_of` -> `pending_launch_for`), which is how
    /// a `startActivity` into the already-running primary was undeliverable.
    pub primary_package: Option<String>,
    /// Primary launcher `(package, class)` seeded by the host before boot, so
    /// adopting tag-0's initial guest activity token also registers it in AMS's
    /// task stack for later `NEW_TASK` / Launcher switches.
    pub primary_activity: Option<(String, String)>,
    /// Paused activities a clear-top start finished, destroyed when the next
    /// activity resumes.
    destroy_after_resume: Vec<u64>,
    /// Cancelled requests whose caller has not resumed yet.
    pending_results: Vec<crate::ams::ResultRoute>,
    /// Activity results waiting for their target activity to resume.
    stored_activity_results: Vec<crate::ams::PendingActivityResult>,
    pub expected_guest_activities: std::collections::VecDeque<(String, i32)>,
    /// Host-minted activity tokens (`raydo.launch` mint code 4) the guest has
    /// not reported back yet. Only these (and guest-tagged tokens or recorded
    /// launches) may be adopted; an arbitrary id still fails.
    pub host_minted_activity_tokens: std::collections::BTreeSet<u64>,
    /// Placeholder tokens of primary guest starts that auto-entered the previous
    /// activity into PiP. The guest reads this through the mint reply and
    /// schedules its own `PauseActivityItem(autoEnteringPip=true)`.
    pub auto_pip_pending: std::collections::BTreeSet<u64>,
    pub uimode: Option<std::sync::Arc<std::sync::Mutex<crate::declared::UiModeState>>>,
    /// The session's window manager, when installed. PiP reads the display
    /// geometry and applies pinned task bounds/layer order through it.
    pub wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
    /// Whether the device advertises `android.software.picture_in_picture`
    /// (`mSupportsPictureInPicture`); the `multiwindow` module toggles it at
    /// attach/detach.
    pub supports_picture_in_picture: bool,
    pub pip: PipState,
    pub gl_es_version: i32,
    pub task_descriptions: std::collections::BTreeMap<i32, Parcelable>,
}

impl AtmsState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            processes: Vec::new(),
            process_names: std::collections::BTreeMap::new(),
            activities: Vec::new(),
            saved_instance_states: std::collections::BTreeMap::new(),
            events: Vec::new(),
            protocol_events: Vec::new(),
            transactions: Vec::new(),
            pending_app_thread_calls: Vec::new(),
            tops: std::collections::BTreeMap::new(),
            pause_issued: std::collections::BTreeSet::new(),
            previous_top: None,
            home_leave_target: None,
            home_leave_paused: None,
            pending_lifecycle_calls: Vec::new(),
            pending_enter_animation_complete: Vec::new(),
            top_resumed: None,
            pending_top_resumed: Vec::new(),
            enter_animation_reported: std::collections::BTreeSet::new(),
            awaiting_enter_animation_draw: std::collections::BTreeSet::new(),
            display_rotation: 0,
            user_rotation: 0,
            accelerometer_rotation: true,
            sensor_rotation: None,
            activity_orientations: std::collections::BTreeMap::new(),
            explicit_orientation_requests: std::collections::BTreeSet::new(),
            orientation_top_plan: None,
            orientation_generation: 0,
            pending_orientation_targets: Vec::new(),
            orientation_targets: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            top_process: None,
            pending_reverse_calls: Vec::new(),
            lock_task_mode: LOCK_TASK_MODE_NONE,
            lock_task_uid: 0,
            lock_task_effective_uid: -1,
            lock_task_token: None,
            lock_task_task_id: None,
            lock_task_packages: Vec::new(),
            lock_task_features: 0,
            unsupported: Vec::new(),
            granted_permissions: vec!["android.permission.INTERNET".into()],
            runtime_permissions: None,
            uri_grants: None,
            system_ui_result_sink: crate::host::SystemUiResultSinkSlot::default(),
            process_death_hook: None,
            clock_ms: 1,
            next_seq: 1,
            controller_binder: 0,
            provider_binder: 0,
            ams: crate::ams::AmsState::new(),
            receiver_registrations: Vec::new(),
            provider_registry: crate::provider::ProviderRegistry::new(),
            guest_providers: std::collections::BTreeMap::new(),
            provider_waiters: Vec::new(),
            pending_mime_type_requests: Vec::new(),
            provider_launch_restarts: std::collections::BTreeMap::new(),
            uid_observers: Vec::new(),
            uid_records: std::collections::BTreeMap::new(),
            uid_event_log: Vec::new(),
            uid_event_next_id: 1,
            pending_uid_deliveries: Vec::new(),
            deferred_manifest_receivers: Vec::new(),
            refs: crate::refs::GuestRefs::new(),
            primary_package: None,
            primary_activity: None,
            destroy_after_resume: Vec::new(),
            pending_results: Vec::new(),
            stored_activity_results: Vec::new(),
            expected_guest_activities: std::collections::VecDeque::new(),
            host_minted_activity_tokens: std::collections::BTreeSet::new(),
            auto_pip_pending: std::collections::BTreeSet::new(),
            uimode: None,
            wms: None,
            supports_picture_in_picture: false,
            pip: PipState::default(),
            gl_es_version: 0x0003_0000,
            task_descriptions: std::collections::BTreeMap::new(),
        }
    }

    /// Record a host-minted activity token the guest requested for a local
    /// launch. The first callback for it adopts it like a guest tag.
    pub fn note_host_minted_activity_token(&mut self, token: u64) {
        if token != 0 {
            self.host_minted_activity_tokens.insert(token);
        }
    }

    /// Whether the primary guest's local launch for the start just recorded must
    /// pause the previous activity with `autoEnteringPip=true`. The host has
    /// already pinned it; the guest schedules the stock Pause item itself.
    pub fn take_local_launch_auto_pip(&mut self, tag: u32) -> bool {
        if tag != PRIMARY_PROCESS_TAG {
            return false;
        }
        let token = {
            let pending = &self.ams.pending_launches;
            let marked = &self.auto_pip_pending;
            pending
                .iter()
                .find(|launch| {
                    launch.origin == crate::ams::LaunchOrigin::Guest
                        && launch.caller_tag == Some(PRIMARY_PROCESS_TAG)
                        && marked.contains(&launch.token)
                })
                .map(|launch| launch.token)
        };
        token.is_some_and(|token| self.auto_pip_pending.remove(&token))
    }

    pub fn expect_guest_activity(&mut self, class: &str, task_id: i32) {
        self.expected_guest_activities
            .push_back((class.to_string(), task_id));
    }

    pub fn set_activity_task(&mut self, class: &str, task_id: i32) -> bool {
        let Some(record) = self.activities.iter_mut().rev().find(|record| {
            record.token != FIXTURE_ACTIVITY_TOKEN
                && record.activity == class
                && !record.finished
                && !matches!(
                    record.lifecycle,
                    ActivityLifecycle::Uncreated | ActivityLifecycle::Destroyed
                )
        }) else {
            return false;
        };
        record.task_id = task_id;
        true
    }

    #[must_use]
    pub fn task_for_token(&self, token: u64) -> i32 {
        self.activities
            .iter()
            .find(|record| record.token == token)
            .map_or(-1, |record| record.task_id)
    }

    pub fn clear_expected_guest_activities(&mut self) {
        self.expected_guest_activities.clear();
    }

    fn emit(&mut self, state: LifecycleState, activity: Option<&str>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let ts = self.clock_ms;
        self.clock_ms += 1;
        let activity = activity.map(str::to_string);
        self.events.push(LifecycleEvent {
            state,
            activity: activity.clone(),
        });
        self.protocol_events
            .push(Event::lifecycle(seq, ts, state, activity));
    }

    /// Append a guest log line to the protocol event stream.
    ///
    /// Diagnostics that arrive over binder (a WTF report, a dropped
    /// permission, ...) are user-visible app behaviour on a phone because
    /// logcat records them. In Raydo the same information has to reach the
    /// guest log through the event stream, otherwise it is silently lost.
    pub fn log_event(&mut self, tag: &str, level: raydo_protocol::LogLevel, message: String) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let ts = self.clock_ms;
        self.clock_ms += 1;
        self.protocol_events
            .push(Event::log(seq, ts, tag.to_string(), level, message));
    }

    /// Record a validated dynamic receiver registration.
    ///
    /// Stock `ActivityManagerService.registerReceiverWithFeature` looks the
    /// filter up against the sticky-broadcast store and answers the matching
    /// `Intent` (or `null`). A null receiver performs the query without
    /// creating a record.
    pub fn register_receiver(
        &mut self,
        registration: ReceiverRegistration,
    ) -> Result<Option<crate::ams::IntentFacts>> {
        let receiver = registration.receiver;
        let detail = describe_receiver(&registration);
        let sticky = self.ams.install_dynamic_receiver(
            receiver,
            &registration.package,
            registration.uid,
            registration.required_permission.clone(),
            filter_facts(&registration),
            registration.flags,
        )?;
        if receiver == 0 {
            return Ok(sticky);
        }
        if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
            eprintln!("RAYDOATMS receiver-registered {detail}");
        }
        self.receiver_registrations
            .retain(|r| r.receiver != receiver);
        self.receiver_registrations.push(registration);
        self.refs.hold(raydo_parcel::BinderId(receiver));
        self.log_event(
            "ActivityManagerReceiver",
            raydo_protocol::LogLevel::Debug,
            detail,
        );
        Ok(sticky)
    }

    /// Record an already accepted legacy registration without wire validation.
    pub fn register_accepted_receiver(&mut self, registration: ReceiverRegistration) {
        let receiver = registration.receiver;
        if receiver == 0 {
            return;
        }
        let detail = describe_receiver(&registration);
        if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
            eprintln!("RAYDOATMS receiver-registered {detail}");
        }
        self.ams.install_accepted_receiver(
            receiver,
            &registration.package,
            registration.uid,
            registration.required_permission.clone(),
            filter_facts(&registration),
            registration.flags,
        );
        self.receiver_registrations
            .retain(|r| r.receiver != receiver);
        self.receiver_registrations.push(registration);
        self.refs.hold(raydo_parcel::BinderId(receiver));
        self.log_event(
            "ActivityManagerReceiver",
            raydo_protocol::LogLevel::Debug,
            detail,
        );
    }

    /// Drop a dynamic receiver registration (`unregisterReceiver`). Returns
    /// whether a record existed; stock throws `IllegalArgumentException` for an
    /// unknown receiver, Raydo answers the void call either way (the guest's own
    /// `LoadedApk` bookkeeping is the authority on what it registered).
    pub fn unregister_receiver(&mut self, receiver: u64) -> bool {
        let before = self.receiver_registrations.len();
        self.receiver_registrations
            .retain(|r| r.receiver != receiver);
        self.ams.unregister_receiver(receiver);
        if receiver != 0 {
            self.refs.release(raydo_parcel::BinderId(receiver));
        }
        let removed = self.receiver_registrations.len() != before;
        if removed {
            self.log_event(
                "ActivityManagerReceiver",
                raydo_protocol::LogLevel::Debug,
                format!("unregisterReceiver receiver={receiver:#x}"),
            );
        }
        removed
    }

    /// Force-stop `package`: remove its runtime state and queue its process kill.
    pub fn force_stop_package(&mut self, package: &str) {
        if package.is_empty() {
            return;
        }
        let removed = self.ams.force_stop_package(package);
        let uid = self
            .runtime_permissions
            .as_ref()
            .and_then(|store| {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .uid_for_package(package)
            })
            .or_else(|| {
                self.processes
                    .iter()
                    .find(|process| process.package_name == package)
                    .and_then(|process| u32::try_from(process.uid).ok())
            });
        for receiver in removed {
            self.receiver_registrations
                .retain(|registration| registration.receiver != receiver);
            if receiver != 0 {
                self.refs.release(raydo_parcel::BinderId(receiver));
            }
        }
        let registrations: Vec<u64> = self
            .receiver_registrations
            .iter()
            .filter(|registration| {
                registration.package == package
                    || (uid.is_some()
                        && registration.package.is_empty()
                        && Some(registration.uid) == uid)
            })
            .map(|registration| registration.receiver)
            .collect();
        for receiver in registrations {
            self.unregister_receiver(receiver);
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request_force_stop_kill(package);
        }
    }

    /// Kill `package`'s background processes; the primary process keeps running.
    pub fn kill_background_processes(&mut self, package: &str) {
        if package.is_empty() {
            return;
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request_background_kill(package);
        }
    }

    /// The `IApplicationThread` of the attached process that runs `package`'s
    /// components — the process a device would instantiate a manifest
    /// `<receiver>` in (`ActivityManagerService.getProcessRecordLocked`).
    ///
    /// Three answers, in AOSP's precedence order for this host's data:
    ///
    /// 1. a process whose `ProcessRecord` names the package;
    /// 2. the process running one of the package's **activities** (the launch
    ///    record names the package, and its token names the process tag);
    /// 3. a session with exactly one attached process whose own record names no
    ///    package: that process is the session's app process (the ART
    ///    launcher's handshake does not always carry the package name, so this
    ///    is the only way to reach the app that is unambiguously the one).
    ///
    /// Anything else is `None`: no running process, and starting one is the
    /// launcher's decision, never this host's guess.
    #[must_use]
    pub fn attached_thread_for_package(&self, package: &str) -> Option<u64> {
        if let Some(thread) = self
            .processes
            .iter()
            .find(|p| p.attached && p.package_name == package)
            .and_then(|p| p.app_thread)
        {
            return Some(thread);
        }
        if let Some(thread) = self
            .ams
            .activities
            .iter()
            .filter(|activity| !activity.finished && activity.package == package)
            .find_map(|activity| {
                let tag = process_tag_of(activity.token);
                self.processes
                    .iter()
                    .find(|p| p.tag == tag && p.attached)
                    .and_then(|p| p.app_thread)
            })
        {
            return Some(thread);
        }
        let mut attached = self.processes.iter().filter(|p| p.attached);
        match (attached.next(), attached.next()) {
            (Some(process), None) if process.package_name.is_empty() => process.app_thread,
            _ => None,
        }
    }

    /// Record an attach and emit `process_started` (primary process).
    pub fn attach_application(&mut self, app_thread: u64, seq: i64, package: &str) {
        self.attach_application_for(0, app_thread, seq, package);
    }

    /// The record of process `tag`, if it has one.
    #[must_use]
    pub fn process(&self, tag: u32) -> Option<&ProcessRecord> {
        self.processes.iter().find(|p| p.tag == tag)
    }

    /// The mutable record of process `tag`.
    pub fn process_mut(&mut self, tag: u32) -> Option<&mut ProcessRecord> {
        self.processes.iter_mut().find(|p| p.tag == tag)
    }

    /// MPROC4 step 3b: a process exists because its guest connected with `tag`.
    ///
    /// `ActivityManagerService.startProcessLocked` creates the record when the
    /// zygote forks; the peer's handshake names the tag, the package and the pid
    /// the kernel reported, so this is the same event at the same point (before
    /// any attach). A record that already exists keeps its identity (a re-attach
    /// is not a new process), except that a pid/uid/package learned later fills
    /// in what the record did not know: `0`/empty always means "unknown here",
    /// never a value to keep over a real one.
    ///
    /// SYSUI2: the record can exist before the handshake that names the package
    /// (`attachApplication` carries no package argument, so the attach path
    /// creates the record with an empty name). The peer's connection handshake
    /// is the event that knows it, and a record with an empty package cannot
    /// answer "does this package already run?" (`Peer::package_of` -> the
    /// pending launch of an Activity started in the running process). A name
    /// the record already carries is the record's: a second seed never
    /// contradicts it.
    pub fn note_process_name(&mut self, tag: u32, name: &str) {
        self.process_names.insert(tag, name.to_string());
        if let Some(process) = self.processes.iter_mut().find(|p| p.tag == tag) {
            process.process_name = name.to_string();
        }
    }

    /// Register a caller waiting for a remote provider process to publish.
    pub fn add_provider_waiter(&mut self, authority: &str, caller_thread: u64, user_id: i32) {
        if caller_thread == 0 {
            return;
        }
        if self.provider_waiters.iter().any(|waiter| {
            waiter.authority == authority
                && waiter.caller_thread == caller_thread
                && waiter.user_id == user_id
        }) {
            return;
        }
        self.provider_waiters.push(ProviderWaiter {
            authority: authority.to_string(),
            caller_thread,
            user_id,
        });
    }

    /// Record providers from `publishContentProviders` and wake waiters.
    pub fn note_guest_provider_published(&mut self, publisher_tag: u32, holder: &Parcelable) {
        let Some(info) = holder
            .field(0)
            .and_then(Value::as_parcelable)
            .filter(|payload| !matches!(payload, Parcelable::Null))
        else {
            return;
        };
        let Some(binder) = holder
            .field(1)
            .and_then(Value::as_binder)
            .map(|binder| binder.0)
            .filter(|binder| *binder != 0)
        else {
            return;
        };
        let class = info
            .field(0)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let package = info
            .field(1)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let process_name = info
            .field(10)
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map_or_else(|| package.clone(), str::to_string);
        let authorities: Vec<String> = info
            .field(17)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .split(';')
            .filter(|authority| !authority.is_empty())
            .map(str::to_string)
            .collect();
        for authority in authorities {
            let entry = GuestProvider {
                authority: authority.clone(),
                package: package.clone(),
                class: class.clone(),
                process_name: process_name.clone(),
                binder,
                info: info.clone(),
                publisher_tag,
            };
            self.guest_providers.insert(authority.clone(), entry);
            self.provider_launch_restarts.remove(&authority);
            let mime_requests: Vec<PendingMimeTypeRequest> = self
                .pending_mime_type_requests
                .iter()
                .filter(|req| req.authority == authority)
                .cloned()
                .collect();
            self.pending_mime_type_requests
                .retain(|req| req.authority != authority);
            for req in mime_requests {
                self.pending_reverse_calls.push((
                    binder,
                    "android.content.IContentProvider".to_string(),
                    "getTypeAnonymousAsync".to_string(),
                    vec![
                        Value::Parcelable(Parcelable::ordered(
                            "android.net.Uri",
                            vec![Value::Int(1), Value::Str8(Some(req.uri))],
                        )),
                        Value::Parcelable(Parcelable::ordered(
                            "android.os.RemoteCallback",
                            vec![Value::Binder(Some(raydo_parcel::BinderId(req.callback)))],
                        )),
                    ],
                ));
            }
            let waiters: Vec<ProviderWaiter> = self
                .provider_waiters
                .iter()
                .filter(|waiter| waiter.authority == authority)
                .cloned()
                .collect();
            self.provider_waiters
                .retain(|waiter| waiter.authority != authority);
            if waiters.is_empty() {
                continue;
            }
            let Some(entry) = self.guest_providers.get(&authority) else {
                continue;
            };
            let payload = guest_provider_holder_parcelable(entry);
            for waiter in waiters {
                self.pending_reverse_calls.push((
                    waiter.caller_thread,
                    "android.app.IApplicationThread".to_string(),
                    "notifyContentProviderPublishStatus".to_string(),
                    vec![
                        Value::TypedObject(payload.clone()),
                        Value::Str(Some(authority.clone())),
                        Value::Int(waiter.user_id),
                        Value::Bool(true),
                    ],
                ));
            }
        }
    }

    pub fn process_started(&mut self, tag: u32, package: &str, uid: i32, pid: i32) {
        let mapped_name = self.process_names.get(&tag).cloned();
        if let Some(existing) = self.process_mut(tag) {
            if pid != 0 {
                existing.pid = pid;
                existing.guest_pid = pid;
            }
            if uid != 0 && existing.uid == 0 {
                existing.uid = uid;
            }
            if existing.package_name.is_empty() && !package.is_empty() {
                existing.package_name = package.to_string();
            }
            if existing.process_name.is_empty() {
                existing.process_name = mapped_name.unwrap_or_else(|| package.to_string());
            }
            return;
        }
        let process_name = self
            .process_names
            .get(&tag)
            .cloned()
            .unwrap_or_else(|| package.to_string());
        self.processes.push(ProcessRecord {
            tag,
            pid,
            guest_pid: pid,
            uid,
            package_name: package.to_string(),
            process_name,
            app_thread: None,
            attach_seq: 0,
            attached: false,
            render_thread_tid: None,
            last_active: std::time::Instant::now(),
        });
        self.emit(LifecycleState::ProcessStarted, None);
    }

    /// MPROC5c: a process is gone (idle kill, crash, disconnect).
    ///
    /// Stock `ActivityManagerService.removeProcessLocked` drops the
    /// `ProcessRecord`; the tag's records (top-of-task, its activities) go with
    /// it, so the process list stops reporting it and a later `startActivity`
    /// for its package is a spawn again.
    /// U4: install the host window-input cleanup run on process death.
    pub fn set_process_death_hook(
        &mut self,
        hook: std::sync::Arc<dyn Fn(u32) + Send + Sync>,
    ) {
        self.process_death_hook = Some(ProcessDeathHook(hook));
    }

    pub fn process_died(&mut self, tag: u32) {
        if let Some(hook) = &self.process_death_hook {
            (hook.0)(tag);
        }
        let dead_process = self
            .processes
            .iter()
            .find(|p| p.tag == tag)
            .map(|p| (p.app_thread, p.uid));
        if let Some((app_thread, uid)) = dead_process {
            let dead_receivers = self.ams.process_died(
                app_thread,
                u32::try_from(uid).ok().filter(|uid| *uid != 0),
            );
            for receiver in dead_receivers {
                self.receiver_registrations
                    .retain(|registration| registration.receiver != receiver);
                if receiver != 0 {
                    self.refs.release(raydo_parcel::BinderId(receiver));
                }
            }
        }
        let before = self.processes.len();
        let was_top = self.tops.contains_key(&tag)
            || self
                .top_process
                .as_ref()
                .is_some_and(|top| top.load(std::sync::atomic::Ordering::Relaxed) == tag);
        let dead_process = self
            .processes
            .iter()
            .find(|p| p.tag == tag)
            .map(|p| (p.package_name.clone(), p.process_name.clone()));
        let dead_process_name = dead_process
            .as_ref()
            .map(|(_, name)| name.clone())
            .filter(|name| !name.is_empty())
            .or_else(|| self.process_names.get(&tag).cloned())
            .unwrap_or_default();
        self.processes.retain(|p| p.tag != tag);
        let dead_providers: Vec<(String, u64)> = self
            .guest_providers
            .iter()
            .filter(|(_, provider)| provider.publisher_tag == tag)
            .map(|(authority, provider)| (authority.clone(), provider.binder))
            .collect();
        self.guest_providers
            .retain(|_, provider| provider.publisher_tag != tag);
        self.ams.remove_content_providers_matching(|authority, record| {
            dead_providers.iter().any(|(dead_auth, dead_binder)| {
                dead_auth == authority || (*dead_binder != 0 && record.binder == *dead_binder)
            }) || (record.binder != 0 && process_tag_of(record.binder) == tag)
        });
        let live_threads: Vec<u64> = self
            .processes
            .iter()
            .filter(|p| p.tag != tag)
            .filter_map(|p| p.app_thread.filter(|&t| t != 0))
            .collect();
        for (_, dead_binder) in &dead_providers {
            if *dead_binder == 0 {
                continue;
            }
            for thread in &live_threads {
                self.pending_reverse_calls.push((
                    *thread,
                    "android.app.IApplicationThread".to_string(),
                    "unstableProviderDied".to_string(),
                    vec![Value::Binder(Some(raydo_parcel::BinderId(*dead_binder)))],
                ));
            }
        }
        if !dead_process_name.is_empty() {
            let mut waiting_authorities: Vec<String> = self
                .provider_waiters
                .iter()
                .map(|w| w.authority.clone())
                .chain(
                    self.pending_mime_type_requests
                        .iter()
                        .map(|r| r.authority.clone()),
                )
                .collect();
            waiting_authorities.sort();
            waiting_authorities.dedup();
            let mut restarted_processes = std::collections::BTreeSet::new();
            for authority in waiting_authorities {
                let Some(declared) = self.ams.manifests.resolve_provider(&authority) else {
                    continue;
                };
                if declared.process_name != dead_process_name {
                    continue;
                }
                let attempts = self
                    .provider_launch_restarts
                    .entry(authority.clone())
                    .or_insert(0);
                if *attempts < 1 {
                    *attempts += 1;
                    if restarted_processes.insert(declared.process_name.clone()) {
                        self.ams.request_provider_process(
                            &declared.package,
                            &declared.class,
                            &declared.process_name,
                        );
                    }
                } else {
                    self.provider_launch_restarts.remove(&authority);
                    let failed_waiters: Vec<ProviderWaiter> = self
                        .provider_waiters
                        .iter()
                        .filter(|w| w.authority == authority)
                        .cloned()
                        .collect();
                    self.provider_waiters.retain(|w| w.authority != authority);
                    for waiter in failed_waiters {
                        self.pending_reverse_calls.push((
                            waiter.caller_thread,
                            "android.app.IApplicationThread".to_string(),
                            "notifyContentProviderPublishStatus".to_string(),
                            vec![
                                Value::TypedObject(Parcelable::Null),
                                Value::Str(Some(authority.clone())),
                                Value::Int(waiter.user_id),
                                Value::Bool(false),
                            ],
                        ));
                    }
                    let failed_mime: Vec<PendingMimeTypeRequest> = self
                        .pending_mime_type_requests
                        .iter()
                        .filter(|r| r.authority == authority)
                        .cloned()
                        .collect();
                    self.pending_mime_type_requests
                        .retain(|r| r.authority != authority);
                    for req in failed_mime {
                        self.pending_reverse_calls.push((
                            req.callback,
                            crate::a11y_bind::REMOTE_CALLBACK.to_string(),
                            "sendResult".to_string(),
                            vec![Value::Bundle(Some(crate::value::Bundle::new()))],
                        ));
                    }
                }
            }
        }
        self.tops.remove(&tag);
        self.activities.retain(|a| process_tag_of(a.token) != tag);
        let live_tokens: std::collections::BTreeSet<u64> =
            self.activities.iter().map(|a| a.token).collect();
        self.activity_orientations
            .retain(|token, _| live_tokens.contains(token));
        self.explicit_orientation_requests
            .retain(|token| live_tokens.contains(token));
        self.pending_orientation_targets
            .retain(|target| live_tokens.contains(&target.token));
        self.orientation_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|target| live_tokens.contains(&target.token));
        if self
            .orientation_top_plan
            .is_some_and(|(token, _, _)| !live_tokens.contains(&token))
        {
            self.orientation_top_plan = None;
        }
        // MPROC7: the launcher serves the **foreground process's** probe sample.
        // When the process it published dies (idle kill, crash), that tag has no
        // samples left, so a tree reply would wait forever on a stale sample
        // (`probe-floor`, `tree_age_ms` growing). Stock moves the foreground to
        // the activity below; here that is `previous_top`, else any surviving
        // top, else the primary process.
        let published = self
            .top_process
            .as_ref()
            .map(|top| top.load(std::sync::atomic::Ordering::Relaxed));
        if published == Some(tag) {
            let next = self
                .previous_top
                .filter(|(other, _)| *other != tag && self.process(*other).is_some())
                .map(|(other, _)| other)
                .or_else(|| self.tops.keys().copied().find(|other| *other != tag))
                .unwrap_or(0);
            if let Some(top) = &self.top_process {
                top.store(next, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if self.processes.len() != before {
            self.emit(LifecycleState::ProcessKilled, None);
        }
        // U4: when the top process dies, its activities leave the stack and
        // the activity below resumes, exactly as when the top finishes.
        if was_top {
            self.resume_below_after_process_death(tag);
        }
        // U4: process death is a lifecycle change. Recompute the top live
        // request and publish any restoration target now: the launcher calls
        // this directly when it reaps or idle-kills a secondary guest.
        self.recompute_orientation_for_top();
        let pending = std::mem::take(&mut self.pending_orientation_targets);
        if !pending.is_empty() {
            self.orientation_targets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(pending);
        }
    }

    /// The activities `tag` owns that stock AMS still counts
    /// (`WindowProcessController.hasActivities`): not finished or destroyed, and
    /// never the synthetic fixture record.
    fn process_live_activities(&self, tag: u32) -> impl Iterator<Item = &ActivityRecord> {
        self.activities.iter().filter(move |a| {
            a.token != FIXTURE_ACTIVITY_TOKEN
                && process_tag_of(a.token) == tag
                && !a.finished
                && a.lifecycle != ActivityLifecycle::Destroyed
        })
    }

    fn process_owner_uid(&self, process: &ProcessRecord) -> Option<u32> {
        if process.uid > 0 {
            return u32::try_from(process.uid).ok();
        }
        let store = self.runtime_permissions.as_ref()?;
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if process.package_name.is_empty() {
            return None;
        }
        store.uid_for_package(&process.package_name)
    }

    fn activity_uid(&self, token: u64) -> Option<u32> {
        let tag = process_tag_of(token);
        if let Some(process) = self.processes.iter().find(|p| p.tag == tag) {
            if let Some(uid) = self.process_owner_uid(process) {
                return Some(uid);
            }
        }
        let package = self.activity_package(token)?;
        let store = self.runtime_permissions.as_ref()?;
        store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .uid_for_package(&package)
    }

    /// `ActivityTaskManagerService.hasResumedActivity(uid)`: whether `uid`
    /// owns a live activity that is still resumed.
    #[must_use]
    pub fn has_resumed_activity(&self, uid: u32) -> bool {
        self.activities.iter().any(|a| {
            a.token != FIXTURE_ACTIVITY_TOKEN
                && !a.finished
                && a.lifecycle != ActivityLifecycle::Destroyed
                && (a.resumed || a.lifecycle == ActivityLifecycle::Resumed)
                && self.activity_uid(a.token) == Some(uid)
        })
    }

    /// `ActivityManager.getUidImportance(uid) == IMPORTANCE_FOREGROUND`: any
    /// live started or resumed activity owned by `uid`.
    #[must_use]
    pub fn is_uid_foreground(&self, uid: u32) -> bool {
        self.activities.iter().any(|a| {
            a.token != FIXTURE_ACTIVITY_TOKEN
                && !a.finished
                && matches!(
                    a.lifecycle,
                    ActivityLifecycle::Started | ActivityLifecycle::Resumed
                )
                && self.activity_uid(a.token) == Some(uid)
        })
    }

    /// The process hosting the resumed activity (`mService.getTopApp()`).
    fn top_process_tag(&self) -> Option<u32> {
        let resumed = |a: &&ActivityRecord| {
            a.token != FIXTURE_ACTIVITY_TOKEN
                && !a.finished
                && a.lifecycle == ActivityLifecycle::Resumed
        };
        let published = self
            .top_process
            .as_ref()
            .map(|top| top.load(std::sync::atomic::Ordering::Relaxed));
        if let Some(tag) = published {
            if self
                .activities
                .iter()
                .filter(resumed)
                .any(|a| process_tag_of(a.token) == tag)
            {
                return Some(tag);
            }
        }
        self.activities
            .iter()
            .filter(resumed)
            .last()
            .map(|a| process_tag_of(a.token))
    }

    /// Whether `uid` owns the process hosting the focused activity
    /// (`WindowManagerService.isUidFocused`).
    #[must_use]
    pub fn is_uid_focused(&self, uid: i32) -> bool {
        let Some(tag) = self.top_process_tag() else {
            return false;
        };
        self.process(tag).is_some_and(|process| process.uid == uid)
    }

    /// `ProcessList.fillInProcMemInfoLOSP` for `process`, or the
    /// default-constructed `RunningAppProcessInfo` when there is none.
    ///
    /// Raydo has no OOM adjuster, so the process state is derived from what the
    /// host does track: an activity that is started or resumed is `TOP`
    /// (AOSP: "all activities that are visible to the user"), a started or bound
    /// service of the package is `SERVICE`, anything else is cached
    /// (`CACHED_ACTIVITY` while it still has an activity, `CACHED_EMPTY`
    /// otherwise). `procStateToImportance` then gives 100, 300 and 400.
    fn running_app_process_info(&self, process: Option<&ProcessRecord>) -> Parcelable {
        // ActivityManager.RunningAppProcessInfo.FLAG_HAS_ACTIVITIES.
        const FLAG_HAS_ACTIVITIES: i32 = 1 << 2;
        // RunningAppProcessInfo.IMPORTANCE_*.
        const IMPORTANCE_FOREGROUND: i32 = 100;
        const IMPORTANCE_GONE: i32 = 1000;
        let class = "android.app.ActivityManager$RunningAppProcessInfo";
        let Some(process) = process else {
            return Parcelable::ordered(
                class,
                vec![
                    Value::Str(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::StringArray(None),
                    Value::StringArray(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(IMPORTANCE_FOREGROUND),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Parcelable(Parcelable::Null),
                    Value::Int(0),
                    Value::Int(6),
                    Value::Int(0),
                    Value::Long(0),
                ],
            );
        };
        let has_activities = self.process_live_activities(process.tag).next().is_some();
        let (process_state, _) = self.process_proc_state(process);
        let importance = match process_state {
            20 => IMPORTANCE_GONE,
            14..=19 => 400,
            13 => 350,
            12 => 325,
            10..=11 => 300,
            8..=9 => 230,
            6..=7 => 200,
            4..=5 => 125,
            _ => 100,
        };
        let flags = if has_activities { FLAG_HAS_ACTIVITIES } else { 0 };
        let focused = self.top_process_tag() == Some(process.tag);
        let package = process.package_name.clone();
        Parcelable::ordered(
            class,
            vec![
                Value::Str(Some(package.clone())),
                Value::Int(process.guest_pid),
                Value::Int(process.uid),
                Value::StringArray(Some(vec![Some(package)])),
                Value::StringArray(None),
                Value::Int(flags),
                Value::Int(0),
                Value::Int(importance),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Parcelable(Parcelable::Null),
                Value::Int(0),
                Value::Int(process_state),
                Value::Int(i32::from(focused)),
                Value::Long(0),
            ],
        )
    }

    /// AOSP `ActiveServices.getRunningServiceInfoLocked`: the caller's own
    /// running services unless it holds `REAL_GET_TASKS` (or `GET_TASKS` on a
    /// privileged uid) or `INTERACT_ACROSS_USERS_FULL`.
    pub fn running_services(&self, max_num: i32, calling_uid: u32) -> Vec<Value> {
        if max_num <= 0 {
            return Vec::new();
        }
        let uid_i32 = i32::try_from(calling_uid).unwrap_or(-1);
        let privileged = matches!(
            calling_uid % 100_000,
            0 | crate::permissions::SYSTEM_UID
        );
        let granted = |permission: &str| {
            privileged || self.check_permission_for_uid(permission, uid_i32) == 0
        };
        let can_interact_across_users =
            granted("android.permission.INTERACT_ACROSS_USERS_FULL");
        let allowed = granted("android.permission.REAL_GET_TASKS")
            || (granted("android.permission.GET_TASKS") && privileged);

        #[derive(Default)]
        struct Entry {
            package: String,
            class: String,
            started: bool,
            foreground: bool,
            client_count: u32,
            owner_tag: Option<u32>,
        }

        let mut entries: std::collections::BTreeMap<(String, String), Entry> =
            std::collections::BTreeMap::new();
        let entry = |package: &str, class: &str| Entry {
            package: package.to_string(),
            class: class.to_string(),
            ..Entry::default()
        };
        for service in self.ams.services.values() {
            if !service.started && service.bind_count == 0 {
                continue;
            }
            let item = entries
                .entry((service.package.clone(), service.class.clone()))
                .or_insert_with(|| entry(&service.package, &service.class));
            item.started |= service.started;
            item.client_count = item.client_count.max(service.bind_count);
        }
        for record in self.ams.host_services.starts.records() {
            if !record.start_requested && !record.foreground.active {
                continue;
            }
            let item = entries
                .entry((record.package.clone(), record.class.clone()))
                .or_insert_with(|| entry(&record.package, &record.class));
            item.started |= record.start_requested;
            item.foreground |= record.foreground.active;
            item.owner_tag = item.owner_tag.or(record.owner_tag);
        }
        for bound in &self.ams.host_services.services {
            let item = entries
                .entry((bound.package.clone(), bound.class.clone()))
                .or_insert_with(|| entry(&bound.package, &bound.class));
            let clients: std::collections::BTreeSet<u64> = bound
                .connections
                .iter()
                .map(|connection| connection.binder)
                .collect();
            item.client_count = item
                .client_count
                .max(u32::try_from(clients.len()).unwrap_or(u32::MAX));
            item.owner_tag = item.owner_tag.or(bound.owner_tag);
        }

        let mut out = Vec::new();
        for item in entries.into_values() {
            if out.len() >= max_num as usize {
                break;
            }
            let owner_uid = self
                .ams
                .manifests
                .package(&item.package)
                .map(|record| record.uid)
                .or_else(|| {
                    self.processes
                        .iter()
                        .find(|process| process.package_name == item.package)
                        .map(|process| process.uid)
                })
                .unwrap_or(-1);
            if !(can_interact_across_users
                || allowed
                || (uid_i32 >= 0 && owner_uid == uid_i32))
            {
                continue;
            }
            let process = item
                .owner_tag
                .and_then(|tag| self.processes.iter().find(|process| process.tag == tag))
                .or_else(|| {
                    self.processes
                        .iter()
                        .find(|process| process.package_name == item.package)
                });
            let pid = process.map_or(0, |process| process.guest_pid);
            let now = crate::misc::A11yState::uptime_ms();
            let flags = i32::from(item.started) | (i32::from(item.foreground) << 1);
            let component = Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(item.package.clone())),
                    Value::Str(Some(
                        crate::ams::declared_service_class(&item.class).to_string(),
                    )),
                ],
            );
            out.push(Value::Parcelable(Parcelable::ordered(
                "android.app.ActivityManager$RunningServiceInfo",
                vec![
                    Value::Parcelable(component),
                    Value::Int(pid),
                    Value::Int(owner_uid.max(0)),
                    Value::Str(Some(item.package)),
                    Value::Int(i32::from(item.foreground)),
                    Value::Long(now),
                    Value::Int(i32::from(item.started)),
                    Value::Int(i32::try_from(item.client_count).unwrap_or(i32::MAX)),
                    Value::Int(0),
                    Value::Long(now),
                    Value::Long(0),
                    Value::Int(flags),
                    Value::Str(None),
                    Value::Int(0),
                ],
            )));
        }
        out
    }

    /// MPROC5c: mark `tag` as having just held the foreground.
    pub fn mark_process_active(&mut self, tag: u32) {
        if let Some(record) = self.processes.iter_mut().find(|p| p.tag == tag) {
            record.last_active = std::time::Instant::now();
        }
    }

    /// MPROC5c: whether `tag` has anything that keeps its process alive: a
    /// started/resumed/paused activity of its own, a started or bound service
    /// of its package, or (measured by the launcher) a visible window.
    #[must_use]
    pub fn process_has_work(&self, tag: u32) -> bool {
        let running = self.activities.iter().any(|a| {
            process_tag_of(a.token) == tag
                && !a.finished
                // Only a *started* activity keeps a process alive (stock: a
                // paused/stopped one is a cached process candidate).
                && matches!(a.lifecycle, ActivityLifecycle::Started | ActivityLifecycle::Resumed)
        });
        if running {
            return true;
        }
        let package = self
            .processes
            .iter()
            .find(|p| p.tag == tag)
            .map(|p| p.package_name.as_str())
            .unwrap_or_default();
        self.ams.service_work_for_package(package)
    }

    /// MPROC5c: the processes the idle kill may take, with how long each has
    /// been idle.
    ///
    /// Only **lazily spawned** secondaries are candidates (`tag != 0`: the
    /// launched primary is the session's own process), and only while they hold
    /// nothing that needs a process — no started activity, no started/bound
    /// service. A process that has been idle for `idle` is returned.
    #[must_use]
    pub fn idle_processes(&self, idle: std::time::Duration) -> Vec<(u32, String, u64)> {
        let now = std::time::Instant::now();
        self.processes
            .iter()
            .filter(|p| p.tag != 0)
            .filter(|p| !self.process_has_work(p.tag))
            .filter_map(|p| {
                let idle_ms = now.duration_since(p.last_active).as_millis() as u64;
                (idle_ms >= idle.as_millis() as u64)
                    .then(|| (p.tag, p.package_name.clone(), idle_ms))
            })
            .collect()
    }

    /// MPROC5c: when the next idle process reaches `idle`, so the launcher's
    /// event loop can wake exactly then instead of polling.
    #[must_use]
    pub fn next_idle_deadline(&self, idle: std::time::Duration) -> Option<std::time::Instant> {
        self.processes
            .iter()
            .filter(|p| p.tag != 0)
            .filter(|p| !self.process_has_work(p.tag))
            .map(|p| p.last_active + idle)
            .min()
    }

    /// The process list a reply/verdict reports: one entry per process, in tag
    /// order (`tag`, package, uid, pid, `IApplicationThread` binder, attached).
    #[must_use]
    pub fn process_list(&self) -> Vec<(u32, String, i32, i32, Option<u64>, bool)> {
        let mut out: Vec<_> = self
            .processes
            .iter()
            .map(|p| {
                (
                    p.tag,
                    p.package_name.clone(),
                    p.uid,
                    p.pid,
                    p.app_thread,
                    p.attached,
                )
            })
            .collect();
        out.sort_by_key(|p| p.0);
        out
    }

    /// Record an attach for process `tag` and emit `process_started`.
    pub fn attach_application_for(&mut self, tag: u32, app_thread: u64, seq: i64, package: &str) {
        let package = if package.is_empty() {
            // `attachApplication` carries no package. The record can already name
            // it (the peer's handshake), and the **primary** process never
            // connects through a handshake at all: the launcher seeded its
            // package (`set_primary_package`), and stock AMS already knows the
            // process name at this point because `startProcessLocked` set it.
            self.process(tag)
                .map(|p| p.package_name.clone())
                .filter(|name| !name.is_empty())
                .or_else(|| (tag == 0).then(|| self.primary_package.clone()).flatten())
                .unwrap_or_default()
        } else {
            package.to_string()
        };
        if let Some(process) = self.processes.iter_mut().find(|p| p.tag == tag) {
            process.app_thread = Some(app_thread);
            process.attach_seq = seq;
            if !package.is_empty() {
                process.package_name = package;
            }
            self.emit(LifecycleState::ProcessStarted, None);
            return;
        }
        let process_name = self
            .process_names
            .get(&tag)
            .cloned()
            .unwrap_or_else(|| package.clone());
        self.processes.push(ProcessRecord {
            tag,
            // No `ProcessRecord` for this tag existed (the branch above), so
            // no pid was ever reported for it: unknown, never a placeholder.
            // `process_started` fills it in when the guest's connection names
            // its credential.
            pid: 0,
            guest_pid: 0,
            // UID: likewise unknown, never another app's uid. AOSP's
            // `ProcessRecord.uid` is the package's; the peer's handshake
            // (`Peer::record_process_started` -> `process_started`) is what
            // names it from the package manager, and `process_started` fills
            // an unknown (`0`) uid in place.
            uid: 0,
            package_name: package,
            process_name,
            app_thread: Some(app_thread),
            attach_seq: seq,
            attached: false,
            render_thread_tid: None,
            last_active: std::time::Instant::now(),
        });
        self.emit(LifecycleState::ProcessStarted, None);
    }

    /// `finishAttachApplication` (primary process).
    pub fn finish_attach_application(&mut self, seq: i64) -> Result<BindApplicationData> {
        self.finish_attach_application_for(0, seq)
    }

    /// `finishAttachApplication` for process `tag`.
    ///
    /// The primary process (tag 0) keeps the historical behaviour: the host
    /// synthesises the `bindApplication` + launch transaction it always did. A
    /// secondary process marshals its **own** `bindApplication` and
    /// `ClientTransaction` in the guest (the guest is this session's app side)
    /// and pushes them to the peer, so nothing is synthesised for it here — the
    /// peer delivers exactly what that process marshalled.
    pub fn finish_attach_application_for(
        &mut self,
        tag: u32,
        seq: i64,
    ) -> Result<BindApplicationData> {
        let data = {
            let Some(process) = self.processes.iter_mut().find(|p| p.tag == tag) else {
                return Err(ServiceError::IllegalState {
                    component: "atms",
                    detail: format!("finishAttachApplication for unknown process tag {tag}"),
                });
            };
            if process.attach_seq != seq {
                return Err(ServiceError::IllegalState {
                    component: "atms",
                    detail: format!("attach seq {seq} != {}", process.attach_seq),
                });
            }
            process.attached = true;
            BindApplicationData {
                process_name: process.package_name.clone(),
                package_name: process.package_name.clone(),
                source_dir: String::new(),
                data_dir: String::new(),
                native_library_dir: String::new(),
                uid: process.uid,
                instrumentation_name: None,
                app_class: String::new(),
                providers: Vec::new(),
                restricted_backup_mode: false,
                persistent: false,
            }
        };
        self.emit(LifecycleState::AppCreated, None);
        if tag != 0 {
            return Ok(data);
        }
        // Real Android schedules the launch transaction after the bind. Raydo
        // synthesises the same two-item transaction so the first
        // `activityResumed`/`activityIdle` callbacks have a live record.
        self.ensure_activity(
            FIXTURE_ACTIVITY_TOKEN,
            "dev.acos.fixtures.helloviews.MainActivity",
        );
        let mut transaction = ClientTransaction::default();
        transaction.push(ClientTransactionItem::LaunchActivity {
            activity: "dev.acos.fixtures.helloviews.MainActivity".into(),
        });
        transaction.push(ClientTransactionItem::ResumeActivity);
        self.schedule(FIXTURE_ACTIVITY_TOKEN, transaction)?;
        Ok(data)
    }

    /// Queue a `bindApplication` delivery request (encoded by the native layer).
    pub fn queue_bind_application(&mut self, data: &BindApplicationData) {
        self.pending_app_thread_calls.push((
            "bindApplication".into(),
            vec![
                Value::Str(Some(data.process_name.clone())),
                Value::TypedObject(Parcelable::ordered(
                    "android.content.pm.ApplicationInfo",
                    vec![Value::Str8(Some(data.package_name.clone()))],
                )),
                Value::Str(Some(data.package_name.clone())),
                Value::Str(Some(data.source_dir.clone())),
                Value::TypedObject(Parcelable::Null), // ProviderInfoList
                Value::TypedObject(Parcelable::Null), // instrumentationName
                Value::TypedObject(Parcelable::Null), // ProfilerInfo
                Value::Bundle(None),
                Value::Binder(None),
                Value::Binder(None),
                Value::Int(0),
                Value::Bool(false),
                Value::Bool(data.restricted_backup_mode),
                Value::Bool(data.persistent),
                Value::Bool(false),
                Value::TypedObject(Parcelable::Null), // Configuration
                Value::TypedObject(Parcelable::Null), // CompatibilityInfo
                Value::Map(None),
                Value::Bundle(None),
                Value::Str(Some(data.app_class.clone())),
                Value::TypedObject(Parcelable::Null), // AutofillOptions
                Value::TypedObject(Parcelable::Null), // ContentCaptureOptions
                Value::LongArray(None),
                Value::TypedObject(Parcelable::Null), // SharedMemory
                Value::Long(0),
                Value::Long(0),
            ],
        ));
    }

    /// Ensure an activity record exists, creating it in `Uncreated`.
    pub fn ensure_activity(&mut self, token: u64, activity: &str) -> &mut ActivityRecord {
        let index = if let Some(index) = self.activities.iter().position(|a| a.token == token) {
            index
        } else {
            let launch = self.ams.launch_facts_for(token).cloned();
            let mut record = ActivityRecord::new(token, activity);
            if let Some(facts) = launch {
                record.task_id = facts.task_id;
                record.launched_from_uid = facts.launched_from_uid;
                record.share_identity = facts.share_identity;
                if facts.result_to != 0 && facts.result_to != token {
                    record.result_to = facts.result_to;
                    record.request_code = facts.request_code;
                    record.result_who = facts.result_who.clone();
                }
            }
            self.activities.push(record);
            self.activities.len() - 1
        };
        self.seed_activity_orientation(token);
        &mut self.activities[index]
    }

    /// Apply a transition to the activity `token`, rejecting illegal moves.
    pub fn transition(&mut self, token: u64, transition: Transition) -> Result<ActivityLifecycle> {
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!("no activity for token {token:#x}"),
            });
        };
        let (next, name) =
            {
                let activity = &mut self.activities[index];
                let next = activity.lifecycle.apply(transition).ok_or_else(|| {
                    ServiceError::IllegalState {
                        component: "atms",
                        detail: format!(
                            "illegal transition {:?} from {:?}",
                            transition, activity.lifecycle
                        ),
                    }
                })?;
                activity.lifecycle = next;
                (next, activity.activity.clone())
            };
        match transition {
            Transition::Create => self.emit(LifecycleState::Created, Some(&name)),
            Transition::Start => self.emit(LifecycleState::Started, Some(&name)),
            Transition::Resume => {
                if let Some(a) = self.activities.iter_mut().find(|a| a.token == token) {
                    a.resumed = true;
                }
                self.clear_enter_animation_state(token);
                self.emit(LifecycleState::Resumed, Some(&name));
            }
            Transition::Pause => {
                if let Some(a) = self.activities.iter_mut().find(|a| a.token == token) {
                    a.resumed = false;
                }
                self.clear_enter_animation_state(token);
                self.emit(LifecycleState::Paused, Some(&name));
            }
            Transition::Stop => {
                self.clear_enter_animation_state(token);
                self.emit(LifecycleState::Stopped, Some(&name));
                self.emit(LifecycleState::SaveInstanceState, Some(&name));
            }
            Transition::Destroy => {
                if let Some(a) = self.activities.iter_mut().find(|a| a.token == token) {
                    a.finished = true;
                }
                self.clear_enter_animation_state(token);
                self.emit(LifecycleState::Destroyed, Some(&name));
            }
            Transition::Relaunch => {
                self.clear_enter_animation_state(token);
                self.emit(LifecycleState::Recreated, Some(&name));
            }
        }
        Ok(next)
    }

    /// Issue a `ClientTransaction` and emit the events it executes.
    pub fn schedule(&mut self, token: u64, transaction: ClientTransaction) -> Result<()> {
        if !self.activities.iter().any(|a| a.token == token) {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!("no activity for token {token:#x}"),
            });
        }
        for item in &transaction.items {
            match item {
                ClientTransactionItem::LaunchActivity { .. } => {
                    // The host records the transitions still owed. A record the
                    // guest has already reported live (`activityResumed` was the
                    // first callback for its own token, W38/MPROC5) has created
                    // and started itself: the launch item is then a replay of
                    // state the host already has, not a second Create.
                    match self.lifecycle_of(token) {
                        // A record the guest has already reported live
                        // (`activityResumed` was its first callback, W38) has
                        // created and started itself: the launch item is a
                        // replay of state the host already has.
                        Some(
                            ActivityLifecycle::Started
                            | ActivityLifecycle::Resumed
                            | ActivityLifecycle::Paused,
                        ) => {}
                        Some(ActivityLifecycle::Created) => {
                            self.transition(token, Transition::Start)?;
                        }
                        // Uncreated, Destroyed (a relaunch) or anything below
                        // the launch step: the record owes create + start.
                        _ => {
                            self.transition(token, Transition::Create)?;
                            self.transition(token, Transition::Start)?;
                        }
                    }
                }
                ClientTransactionItem::ResumeActivity => {
                    // A repeat resume is not a transition (the framework sends
                    // one per resume, and an adopted record may already be
                    // `Resumed` from the guest's own report).
                    if self.lifecycle_of(token) != Some(ActivityLifecycle::Resumed) {
                        self.transition(token, Transition::Resume)?;
                    }
                }
                ClientTransactionItem::PauseActivity { .. } => {
                    self.transition(token, Transition::Pause)?;
                }
                ClientTransactionItem::StopActivity { .. } => {
                    self.transition(token, Transition::Stop)?;
                }
                ClientTransactionItem::DestroyActivity { .. } => {
                    self.transition(token, Transition::Destroy)?;
                }
                ClientTransactionItem::RelaunchActivity { .. } => {
                    self.transition(token, Transition::Relaunch)?;
                }
                ClientTransactionItem::ActivityResult => {}
            }
        }
        self.transactions.push(transaction);
        Ok(())
    }

    /// Adopt a guest-minted activity token (W38).
    ///
    /// The guest's `ActivityThread` keys its `ActivityClientRecord` on the
    /// `IBinder` the launch `ClientTransaction` carried; that binder is created
    /// in the guest (`new Binder()`), so the host has never seen it. The first
    /// `IActivityClientController` callback for an unknown, non-zero token
    /// adopts it: the pending launch the host recorded for `startActivity` (if
    /// any) is bound to the real token, which replaces the host's placeholder
    /// token in `AmsState`'s task stack. The synthetic fixture record is dropped
    /// so the real activity is the only one this process owns.
    ///
    /// Returns whether the token is now known.
    fn adopt_activity(&mut self, token: u64) -> bool {
        if token == 0 {
            atms_trace("adopt-rejected token=0x0 (null token)".into());
            return false;
        }
        if !self.processes.iter().any(|p| p.attached) {
            atms_trace(format!(
                "adopt-rejected token={token:#x} (process not attached)"
            ));
            return false;
        }
        if self.activities.iter().any(|a| a.token == token) {
            return true;
        }
        // Only a token the peer tagged as a guest-owned Java binder
        // (`raydo-binder-peer`'s `JAVA_TAG`, bit 32) can be an activity token the
        // guest minted. The other adoption route is a launch this host recorded
        // and the guest is now materialising. Anything else stays an error: an
        // arbitrary number must never become an activity.
        let guest_binder = token & GUEST_JAVA_BINDER_TAG != 0;
        let host_minted = self.host_minted_activity_tokens.remove(&token);
        let mut adopted_task = None;
        let (name, placeholder) = match self.ams.adopt_launch_token(token) {
            Some((old, class)) => (class, Some(old)),
            None if guest_binder || host_minted => {
                let mut adopted_name = "activity".to_string();
                if process_tag_of(token) == PRIMARY_PROCESS_TAG
                    && !self
                        .activities
                        .iter()
                        .any(|a| {
                            // The synthetic fixture record is not a real activity.
                            a.token != FIXTURE_ACTIVITY_TOKEN
                                && self.activity_tag(a.token) == PRIMARY_PROCESS_TAG
                                && !a.finished
                        })
                {
                    if let Some((pkg, cls)) = self.primary_activity.clone() {
                        if !cls.is_empty() {
                            adopted_name = cls.clone();
                        }
                        self.ams.register_adopted_activity(token, &pkg, &cls);
                        adopted_task = self
                            .ams
                            .activities
                            .iter()
                            .rev()
                            .find(|a| a.token == token)
                            .map(|a| a.task_id);
                    }
                } else if process_tag_of(token) == PRIMARY_PROCESS_TAG {
                    if let Some((class, task_id)) = self.expected_guest_activities.pop_front() {
                        adopted_name = class;
                        adopted_task = Some(task_id);
                    }
                }
                (adopted_name, None)
            }
            None => {
                atms_trace(format!(
                    "adopt-rejected token={token:#x} (not guest-tagged or host-minted, no recorded launch)"
                ));
                return false;
            }
        };
        if let Some(old) = placeholder {
            self.activities.retain(|a| a.token != old);
            self.forget_activity_orientation(old);
        }
        self.activities
            .retain(|a| a.token != FIXTURE_ACTIVITY_TOKEN);
        self.forget_activity_orientation(FIXTURE_ACTIVITY_TOKEN);
        let mut adopted = ActivityRecord::new(token, name.clone());
        if let Some(task_id) = adopted_task {
            adopted.task_id = task_id;
        }
        if let Some(facts) = self.ams.launch_facts_for(token).cloned() {
            if adopted_task.is_none() {
                adopted.task_id = facts.task_id;
            }
            adopted.launched_from_uid = facts.launched_from_uid;
            adopted.share_identity = facts.share_identity;
            if facts.result_to != 0 && facts.result_to != token {
                adopted.result_to = facts.result_to;
                adopted.request_code = facts.request_code;
                adopted.result_who = facts.result_who.clone();
            }
        }
        self.activities.push(adopted);
        self.seed_activity_orientation(token);
        self.log_event(
            "ActivityManagerAdopt",
            raydo_protocol::LogLevel::Debug,
            format!("token={token:#x} activity={name}"),
        );
        // Also on the launcher's stderr: the adoption is the answer to W31's
        // `no activity for token 0x0`, so a live run must show it directly.
        eprintln!("raydo-services: ActivityManagerAdopt token={token:#x} activity={name}");
        atms_trace(format!(
            "adopted token={token:#x} activity={name} placeholder={placeholder:?} guest_tagged={guest_binder} host_minted={host_minted}"
        ));
        true
    }

    /// Clear result links that `FLAG_ACTIVITY_FORWARD_RESULT` moved off a
    /// source activity (`ActivityStarter` sets `sourceRecord.resultTo = null`).
    fn apply_result_clears(&mut self) {
        for token in self.ams.take_result_clears() {
            if let Some(record) = self.activities.iter_mut().find(|a| a.token == token) {
                record.result_to = 0;
            }
        }
    }

    /// Record the caller of a start before it runs.
    ///
    /// An activity that starts another from `onCreate` has reported no callback
    /// yet, so its task does not hold it: the start would have no source, and a
    /// clear would miss it. The start's `resultTo` names it.
    ///
    /// An adoption can use up a pending launch, so a start with a flag word Raydo
    /// refuses fails here, before it changes anything.
    fn adopt_start_caller(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<()> {
        let Some(positions) = crate::ams::start_activity_args(interface, &method.name) else {
            return Ok(());
        };
        let Some(intent_flags) = args
            .get(positions.intent)
            .and_then(crate::ams::intent_from_value)
            .map(|intent| intent.flags)
        else {
            return Ok(());
        };
        let start_flags = args.get(positions.flags).and_then(Value::as_int).unwrap_or(0);
        crate::ams::check_start_flags(start_flags, intent_flags)?;
        let caller = binder_u64(args.get(positions.result_to));
        if caller != 0 {
            self.adopt_activity(caller);
        }
        Ok(())
    }

    /// Index of the record for `token`, adopting a guest-minted token first.
    fn ensure_known(&mut self, token: u64) -> Result<usize> {
        if let Some(index) = self.activities.iter().position(|a| a.token == token) {
            return Ok(index);
        }
        if self.adopt_activity(token) {
            if let Some(index) = self.activities.iter().position(|a| a.token == token) {
                return Ok(index);
            }
        }
        Err(ServiceError::IllegalState {
            component: "atms",
            detail: format!("no activity for token {token:#x}"),
        })
    }

    /// Initialize the saved orientation of `token` from its manifest entry.
    fn seed_activity_orientation(&mut self, token: u64) {
        if token == 0 || self.activity_orientations.contains_key(&token) {
            return;
        }
        if let Some(orientation) = self
            .activity_component(token)
            .and_then(|(package, class)| {
                self.ams
                    .manifests
                    .activity_orientation_opt(&package, &class)
            })
        {
            self.activity_orientations.insert(token, orientation);
        }
    }

    /// Drop every orientation record for an activity that no longer exists.
    fn forget_activity_orientation(&mut self, token: u64) {
        self.activity_orientations.remove(&token);
        self.explicit_orientation_requests.remove(&token);
        self.discard_queued_orientation_for(token);
        if self
            .orientation_top_plan
            .is_some_and(|(planned, _, _)| planned == token)
        {
            self.orientation_top_plan = None;
        }
    }

    /// Drop queued orientation work for a released token (pending and shared).
    fn discard_queued_orientation_for(&mut self, token: u64) {
        self.pending_orientation_targets
            .retain(|target| target.token != token);
        self.orientation_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|target| target.token != token);
    }

    /// The saved request for `token`, else its manifest orientation, else
    /// `SCREEN_ORIENTATION_UNSPECIFIED`.
    fn current_requested_orientation(&self, token: u64) -> i32 {
        if let Some(orientation) = self.activity_orientations.get(&token) {
            return *orientation;
        }
        self.activity_component(token)
            .and_then(|(package, class)| {
                self.ams
                    .manifests
                    .activity_orientation_opt(&package, &class)
            })
            .unwrap_or(SCREEN_ORIENTATION_UNSPECIFIED)
    }

    /// The focused activity token among live records.
    fn focused_live_token(&self) -> Option<u64> {
        let is_live = |record: &ActivityRecord| {
            record.token != FIXTURE_ACTIVITY_TOKEN
                && !record.finished
                && record.lifecycle != ActivityLifecycle::Destroyed
        };
        if let Some(tag) = self.top_process_tag() {
            if let Some(token) = self.tops.get(&tag).copied() {
                if self
                    .activities
                    .iter()
                    .any(|record| record.token == token && is_live(record))
                {
                    return Some(token);
                }
            }
        }
        self.activities
            .iter()
            .rev()
            .find(|record| {
                is_live(record)
                    && (record.resumed || record.lifecycle == ActivityLifecycle::Resumed)
            })
            .map(|record| record.token)
    }

    /// The top activity's effective request, resolving `BEHIND` to the first
    /// eligible live activity below it.
    fn effective_requested_orientation(&self, token: u64) -> i32 {
        let requested = self.current_requested_orientation(token);
        if requested != SCREEN_ORIENTATION_BEHIND {
            return requested;
        }
        let mut below = false;
        for record in self.activities.iter().rev() {
            if record.token == token {
                below = true;
                continue;
            }
            if !below {
                continue;
            }
            let live = record.token != FIXTURE_ACTIVITY_TOKEN
                && !record.finished
                && record.lifecycle != ActivityLifecycle::Destroyed;
            if !live {
                continue;
            }
            let candidate = self.current_requested_orientation(record.token);
            if !matches!(
                candidate,
                SCREEN_ORIENTATION_BEHIND
                    | SCREEN_ORIENTATION_UNSPECIFIED
                    | SCREEN_ORIENTATION_UNSET
            ) {
                return candidate;
            }
        }
        SCREEN_ORIENTATION_UNSPECIFIED
    }

    /// The live activity whose request is effective now, including while a
    /// finishing top has not been replaced in `tops` yet.
    fn top_live_orientation_token(&self) -> Option<u64> {
        self.focused_live_token().or_else(|| {
            self.activities
                .iter()
                .rev()
                .find(|record| {
                    record.token != FIXTURE_ACTIVITY_TOKEN
                        && !record.finished
                        && record.lifecycle != ActivityLifecycle::Destroyed
                })
                .map(|record| record.token)
        })
    }

    /// Resolve an API 34 requested orientation against the current display and
    /// user rotation state. Mirrors AOSP `DisplayRotation.rotationForOrientation`
    /// without docks, lid, HDMI or VR overrides.
    #[must_use]
    pub fn resolve_orientation_rotation(&self, requested_orientation: i32) -> u8 {
        const PORTRAIT: u8 = 0;
        const LANDSCAPE: u8 = 1;
        const UPSIDE_DOWN: u8 = 2;
        const SEASCAPE: u8 = 3;

        let last = if self.display_rotation <= SEASCAPE {
            self.display_rotation
        } else {
            PORTRAIT
        };
        let user = if self.user_rotation <= SEASCAPE {
            self.user_rotation
        } else {
            PORTRAIT
        };
        let sensor = self
            .sensor_rotation
            .filter(|rotation| *rotation <= SEASCAPE)
            .unwrap_or(last);
        let free = self.accelerometer_rotation;
        let in_free_user_group = matches!(
            requested_orientation,
            SCREEN_ORIENTATION_USER
                | SCREEN_ORIENTATION_UNSPECIFIED
                | SCREEN_ORIENTATION_USER_LANDSCAPE
                | SCREEN_ORIENTATION_USER_PORTRAIT
                | SCREEN_ORIENTATION_FULL_USER
        );
        let in_sensor_group = matches!(
            requested_orientation,
            SCREEN_ORIENTATION_SENSOR
                | SCREEN_ORIENTATION_FULL_SENSOR
                | SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                | SCREEN_ORIENTATION_SENSOR_PORTRAIT
        );
        let preferred = if requested_orientation == SCREEN_ORIENTATION_LOCKED {
            Some(last)
        } else if (free && in_free_user_group) || in_sensor_group {
            let allow_180 = matches!(
                requested_orientation,
                SCREEN_ORIENTATION_FULL_SENSOR | SCREEN_ORIENTATION_FULL_USER
            );
            if sensor != UPSIDE_DOWN || allow_180 {
                Some(sensor)
            } else {
                Some(last)
            }
        } else if !free
            && !matches!(
                requested_orientation,
                SCREEN_ORIENTATION_NOSENSOR
                    | SCREEN_ORIENTATION_LANDSCAPE
                    | SCREEN_ORIENTATION_PORTRAIT
                    | SCREEN_ORIENTATION_REVERSE_LANDSCAPE
                    | SCREEN_ORIENTATION_REVERSE_PORTRAIT
            )
        {
            Some(user)
        } else {
            None
        };
        let is_any_portrait = |rotation: u8| rotation == PORTRAIT || rotation == UPSIDE_DOWN;
        let is_landscape = |rotation: u8| rotation == LANDSCAPE || rotation == SEASCAPE;
        match requested_orientation {
            SCREEN_ORIENTATION_PORTRAIT => preferred
                .filter(|rotation| is_any_portrait(*rotation))
                .unwrap_or(PORTRAIT),
            SCREEN_ORIENTATION_LANDSCAPE => preferred
                .filter(|rotation| is_landscape(*rotation))
                .unwrap_or(LANDSCAPE),
            SCREEN_ORIENTATION_REVERSE_PORTRAIT => preferred
                .filter(|rotation| is_any_portrait(*rotation))
                .unwrap_or(UPSIDE_DOWN),
            SCREEN_ORIENTATION_REVERSE_LANDSCAPE => preferred
                .filter(|rotation| is_landscape(*rotation))
                .unwrap_or(SEASCAPE),
            SCREEN_ORIENTATION_SENSOR_LANDSCAPE | SCREEN_ORIENTATION_USER_LANDSCAPE => {
                if let Some(rotation) = preferred.filter(|rotation| is_landscape(*rotation)) {
                    rotation
                } else if is_landscape(last) {
                    last
                } else {
                    LANDSCAPE
                }
            }
            SCREEN_ORIENTATION_SENSOR_PORTRAIT | SCREEN_ORIENTATION_USER_PORTRAIT => {
                if let Some(rotation) = preferred.filter(|rotation| is_any_portrait(*rotation)) {
                    rotation
                } else if is_any_portrait(last) {
                    last
                } else {
                    PORTRAIT
                }
            }
            _ => preferred.unwrap_or(PORTRAIT),
        }
    }

    /// Stage one resolved target while the caller holds the state lock.
    fn stage_orientation_target(&mut self, token: u64, requested_orientation: i32) {
        let rotation = self.resolve_orientation_rotation(requested_orientation);
        self.orientation_top_plan = Some((token, requested_orientation, rotation));
        self.stage_orientation_target_resolved(token, requested_orientation, rotation);
    }

    fn stage_orientation_target_resolved(
        &mut self,
        token: u64,
        requested_orientation: i32,
        rotation: u8,
    ) {
        self.orientation_generation = self.orientation_generation.saturating_add(1);
        let target = OrientationTarget {
            process_tag: process_tag_of(token),
            token,
            requested_orientation,
            rotation,
            generation: self.orientation_generation,
        };
        self.log_event(
            "ActivityRequestedOrientation",
            raydo_protocol::LogLevel::Debug,
            format!(
                "tag={} token={token:#x} requested={requested_orientation} rotation={rotation} generation={}",
                target.process_tag, target.generation
            ),
        );
        self.pending_orientation_targets.push(target);
    }

    /// Recompute the effective top live orientation after a lifecycle change.
    ///
    /// A non-default top request always produces a target so a relaunched or
    /// newly resumed guest can apply its configuration. When no explicit
    /// request applies, stage the AOSP-resolved rotation only if it differs
    /// from the current display rotation.
    fn recompute_orientation_for_top(&mut self) {
        let Some(token) = self.top_live_orientation_token() else {
            self.orientation_top_plan = None;
            return;
        };
        let requested = self.effective_requested_orientation(token);
        let fallback = matches!(
            requested,
            SCREEN_ORIENTATION_UNSPECIFIED | SCREEN_ORIENTATION_UNSET
        );
        let rotation = self.resolve_orientation_rotation(requested);
        let plan = (token, requested, rotation);
        let needed = !fallback || rotation != self.display_rotation % 4;
        if !needed || self.orientation_top_plan == Some(plan) {
            return;
        }
        self.orientation_top_plan = Some(plan);
        self.stage_orientation_target_resolved(token, requested, rotation);
    }

    /// `UiAutomationConnection.setRotation`: update the user rotation state
    /// (`Some(rotation)` locks rotation to it, `None` unfreezes) and stage the
    /// top live activity's resolved target into the shared launcher queue.
    pub fn apply_automation_rotation(&mut self, rotation: Option<u8>) {
        match rotation {
            Some(rotation) => {
                self.accelerometer_rotation = false;
                self.user_rotation = rotation % 4;
            }
            None => {
                self.accelerometer_rotation = true;
            }
        }
        self.recompute_orientation_for_top();
        let pending = std::mem::take(&mut self.pending_orientation_targets);
        if !pending.is_empty() {
            self.orientation_targets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(pending);
        }
    }

    /// `IActivityClientController.setRequestedOrientation(IBinder token, int)`.
    ///
    /// Validates the caller identity and the API 34 constant, saves the
    /// per-token request, and stages a resolved target only when the token is
    /// the focused live activity. A null, unknown, finished or destroyed token
    /// is ignored, as in `ActivityClientController.setRequestedOrientation`.
    pub fn set_requested_orientation(
        &mut self,
        token: u64,
        requested_orientation: i32,
        caller_uid: u32,
        caller_pid: i32,
    ) -> Result<()> {
        let Ok(index) = self.ensure_known(token) else {
            return Ok(());
        };
        let record = &self.activities[index];
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return Ok(());
        }
        if !self.token_accessible(token, caller_uid, caller_pid) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "caller uid {caller_uid} pid {caller_pid} cannot access activity token {token:#x}"
                ),
            ));
        }
        if !is_valid_requested_orientation(requested_orientation) {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!(
                    "invalid requested orientation {requested_orientation}; expected -1..=14"
                ),
            ));
        }
        self.activity_orientations
            .insert(token, requested_orientation);
        self.explicit_orientation_requests.insert(token);
        if self.focused_live_token() == Some(token) {
            let fallback = matches!(
                requested_orientation,
                SCREEN_ORIENTATION_UNSPECIFIED | SCREEN_ORIENTATION_UNSET
            );
            let rotation = self.resolve_orientation_rotation(requested_orientation);
            if !fallback
                || rotation != self.display_rotation % 4
                || self.orientation_top_plan != Some((token, requested_orientation, rotation))
            {
                self.stage_orientation_target(token, requested_orientation);
            }
        }
        Ok(())
    }

    /// `IActivityClientController.getRequestedOrientation(IBinder token)`.
    ///
    /// Returns `SCREEN_ORIENTATION_UNSPECIFIED` for a null, unknown, finished
    /// or destroyed token. A live record owned by a foreign caller is a
    /// security error.
    pub fn requested_orientation(
        &mut self,
        token: u64,
        caller_uid: u32,
        caller_pid: i32,
    ) -> Result<i32> {
        if token == 0 {
            return Ok(SCREEN_ORIENTATION_UNSPECIFIED);
        }
        let Ok(index) = self.ensure_known(token) else {
            return Ok(SCREEN_ORIENTATION_UNSPECIFIED);
        };
        let record = &self.activities[index];
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return Ok(SCREEN_ORIENTATION_UNSPECIFIED);
        }
        if !self.token_accessible(token, caller_uid, caller_pid) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "caller uid {caller_uid} pid {caller_pid} cannot access activity token {token:#x}"
                ),
            ));
        }
        Ok(self.current_requested_orientation(token))
    }

    fn live_activity_index(&mut self, token: u64) -> Option<usize> {
        if token == 0 {
            return None;
        }
        let index = self
            .activities
            .iter()
            .position(|a| a.token == token)
            .or_else(|| {
                if self.adopt_activity(token) {
                    self.activities.iter().position(|a| a.token == token)
                } else {
                    None
                }
            })?;
        let record = &self.activities[index];
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return None;
        }
        Some(index)
    }

    /// `IActivityClientController.setShowWhenLocked`.
    pub fn set_show_when_locked(&mut self, token: u64, show_when_locked: bool) {
        if let Some(index) = self.live_activity_index(token) {
            self.activities[index].show_when_locked = show_when_locked;
        }
    }

    /// `IActivityClientController.setTurnScreenOn`.
    pub fn set_turn_screen_on(&mut self, token: u64, turn_screen_on: bool) {
        if let Some(index) = self.live_activity_index(token) {
            self.activities[index].turn_screen_on = turn_screen_on;
        }
    }

    /// `IActivityClientController.setRecentsScreenshotEnabled`.
    pub fn set_recents_screenshot_enabled(&mut self, token: u64, enabled: bool) {
        if let Some(index) = self.live_activity_index(token) {
            self.activities[index].recents_screenshot_enabled = enabled;
        }
    }

    /// Resolve `IActivityClientController.getLaunchedFromUid(IBinder token)`.
    pub fn get_launched_from_uid(&mut self, token: u64, caller_uid: u32) -> i32 {
        let Some(index) = self.live_activity_index(token) else {
            return INVALID_UID;
        };
        let record = &self.activities[index];
        let internal = crate::permissions::app_id(caller_uid) == crate::permissions::SYSTEM_UID
            || self.ams.pms.as_ref().is_some_and(|pms| {
                pms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .has_uid_permission(caller_uid, "android.permission.INSTALL_PACKAGES")
            });
        let own = u32::try_from(record.launched_from_uid).ok() == Some(caller_uid);
        if internal || record.share_identity || own {
            record.launched_from_uid
        } else {
            INVALID_UID
        }
    }

    /// Resolve `IActivityClientController.getLaunchedFromPackage(IBinder token)`.
    pub fn get_launched_from_package(&mut self, token: u64, caller_uid: u32) -> Option<String> {
        let uid = self.get_launched_from_uid(token, caller_uid);
        if uid == INVALID_UID {
            return None;
        }
        self.ams.pms.as_ref().and_then(|pms| {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .packages_for_uid(uid)
                .into_iter()
                .next()
        })
    }

    /// Report `activityResumed`.
    ///
    /// The app reporting a resume is proof that `onCreate`/`onStart`/`onResume`
    /// already ran, so this is the writer that establishes the record's state
    /// when the host adopted the guest's own token (W38): an adopted record
    /// starts in `Uncreated`, and before MPROC5b the next honest report — the
    /// `activityStopped` a finishing activity sends — was rejected as
    /// `illegal transition Stop from Uncreated` (MPROC5b run0/run1).
    pub fn activity_resumed(&mut self, token: u64, resumed: bool) -> Result<()> {
        let index = self.ensure_known(token)?;
        self.pause_issued.remove(&token);
        if !resumed {
            self.activities[index].resumed = false;
            return Ok(());
        }
        self.saved_instance_states.remove(&token);
        match self.activities[index].lifecycle {
            ActivityLifecycle::Uncreated => {
                self.transition(token, Transition::Create)?;
                self.transition(token, Transition::Start)?;
            }
            ActivityLifecycle::Created => {
                self.transition(token, Transition::Start)?;
            }
            ActivityLifecycle::Resumed => {
                // A repeated report (the framework sends one per resume): the
                // record is already where it belongs.
                self.activities[index].resumed = true;
                if !self.activities[index].finished && !self.has_live_activity_above_in_task(token) {
                    self.top_of_task(token);
                }
                self.enqueue_pending_finishes();
                if !self.activities[index].finished {
                    self.after_activity_resumed(token);
                    self.arm_enter_animation_complete(token);
                }
                self.recompute_orientation_for_top();
                return Ok(());
            }
            _ => {}
        }
        self.transition(token, Transition::Resume)?;
        // A finishing activity (one cleared while its launch was still running)
        // can report a late resume; it never takes the top from its successor.
        if !self.activities[index].finished && !self.has_live_activity_above_in_task(token) {
            self.top_of_task(token);
        }
        // A launch that a task clear overtook is only destroyable now that its
        // real token is known.
        self.enqueue_pending_finishes();
        if !self.activities[index].finished {
            self.after_activity_resumed(token);
            self.arm_enter_animation_complete(token);
        }
        self.recompute_orientation_for_top();
        Ok(())
    }

    /// Arm the one enter-animation delivery for this resume.
    ///
    /// Without a window manager a resume delivers at once. With one, the
    /// delivery waits until the activity's window has finished its first draw.
    fn arm_enter_animation_complete(&mut self, token: u64) {
        if !self.enter_animation_reported.insert(token) {
            return;
        }
        let drawn = match &self.wms {
            Some(wms) => wms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .activity_window_drawn(token),
            None => true,
        };
        if drawn {
            self.queue_enter_animation_complete(token);
        } else {
            self.awaiting_enter_animation_draw.insert(token);
        }
    }

    fn clear_enter_animation_state(&mut self, token: u64) {
        self.enter_animation_reported.remove(&token);
        self.awaiting_enter_animation_draw.remove(&token);
        self.pending_enter_animation_complete
            .retain(|(_, pending)| *pending != token);
    }

    /// Report that the window owned by `token` finished its first draw.
    ///
    /// Returns the `scheduleEnterAnimationComplete` delivery when the activity
    /// was waiting for that draw.
    pub fn activity_drawn(&mut self, token: u64) -> Vec<PendingDelivery> {
        if !self.awaiting_enter_animation_draw.remove(&token) {
            return Vec::new();
        }
        let resumed = self.activities.iter().any(|activity| {
            activity.token == token
                && activity.lifecycle == ActivityLifecycle::Resumed
                && !activity.finished
        });
        if !resumed {
            return Vec::new();
        }
        let tag = self.activity_tag(token);
        encode_lifecycle_call(
            self,
            tag,
            "scheduleEnterAnimationComplete",
            vec![Value::Binder(Some(raydo_parcel::BinderId(token)))],
        )
        .into_iter()
        .collect()
    }

    fn queue_enter_animation_complete(&mut self, token: u64) {
        let tag = self.activity_tag(token);
        self.pending_enter_animation_complete.push((tag, token));
    }

    /// Publish a process tag as the session's foreground process.
    fn publish_top(&mut self, tag: u32) {
        if let Some(top) = &self.top_process {
            top.store(tag, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// MPROC5: ATMS's **per-process** top-of-task rule.
    ///
    /// `token` just became the resumed activity of its process, so it is that
    /// process's top. On a device `ActivityTaskSupervisor` then sends the
    /// previous top's `PauseActivityItem` followed by its
    /// `StopActivityItem` to **that activity's own** `IApplicationThread`; here
    /// the same two framework items are queued for the process that lost the
    /// top (encoded from the image's `writeToParcel` shapes, delivered by the
    /// existing `PendingDelivery` transport). No state transition is applied
    /// locally: stock AMS also waits for `activityPaused`/`activityStopped`
    /// before the record moves, and the app's callbacks are the evidence.
    fn top_of_task(&mut self, token: u64) {
        let tag = self.activity_tag(token);
        let launch_user_leaving = self
            .ams
            .launch_facts_for(token)
            .map_or(true, |facts| facts.intent.flags & crate::ams::NO_USER_ACTION == 0);
        let user_leaving = self
            .ams
            .take_resume_user_leaving(token)
            .unwrap_or(launch_user_leaving);
        let shade_overlay = self.is_shade_overlay(token);
        let resuming_task = self.token_task_id(token);
        let losers: Vec<(u32, u64)> = self
            .tops
            .iter()
            .filter(|(other, _)| **other != tag)
            .map(|(other, top)| (*other, *top))
            .collect();
        for (other_tag, other_token) in losers {
            let record = self
                .activities
                .iter()
                .find(|a| a.token == other_token)
                .cloned();
            let Some(record) = record else {
                self.tops.remove(&other_tag);
                continue;
            };
            if record.finished
                || self
                    .ams
                    .activities
                    .iter()
                    .any(|activity| activity.token == other_token && activity.finished)
            {
                // A host-forced finish (task clear or no-history) already
                // queued this activity's Pause(finished)+Destroy; it must not
                // also receive the ordinary Pause+Stop of a live top.
                self.tops.remove(&other_tag);
                continue;
            }
            // A pinned activity stays paused and visible above the fullscreen
            // task. Switching to Home must not pause or stop it a second time.
            if self.pip.pinned.as_ref().is_some_and(|p| p.token == other_token) {
                if self.home_leave_target == Some(other_token) {
                    self.home_leave_target = None;
                }
                self.tops.remove(&other_tag);
                continue;
            }
            if shade_overlay {
                self.tops.remove(&other_tag);
                self.previous_top = Some((other_tag, other_token));
                continue;
            }
            let home_leaving = self.home_leave_target == Some(other_token);
            if home_leaving {
                self.home_leave_target = None;
            }
            // `resumed` is the flag the app's own `activityResumed` set; a
            // record can be `Started` in this model while the app has already
            // reported the resume, and stock ATMS pauses exactly the activity
            // that is resumed on screen.
            let resumed = record.resumed || matches!(record.lifecycle, ActivityLifecycle::Resumed);
            // AOSP `Task.startActivityLocked` enables auto-PiP on a task switch
            // (a new task or another task brought to front), not on an ordinary
            // start of another activity in the same task.
            let task_switch = resuming_task.is_some()
                && self
                    .token_task_id(other_token)
                    .is_some_and(|task| Some(task) != resuming_task);
            let loser_index = self
                .activities
                .iter()
                .position(|a| a.token == other_token);
            let auto_enter = resumed
                && user_leaving
                && task_switch
                && loser_index.is_some_and(|index| self.can_auto_enter_pip(index, other_token));
            if auto_enter {
                let index = loser_index.expect("checked above");
                let params = self
                    .pip
                    .params
                    .get(&other_token)
                    .cloned()
                    .unwrap_or_else(PipParams::empty);
                if let Ok(true) =
                    self.pin_activity_in_picture_in_picture(index, other_token, &params, true, true)
                {
                    self.tops.remove(&other_tag);
                    continue;
                }
            }
            if resumed && !self.pause_issued.contains(&other_token) {
                self.queue_pause(other_tag, other_token, user_leaving);
            }
            if home_leaving && resumed {
                // Stock lets an activity enter PiP from `onUserLeaveHint`/
                // `onPictureInPictureRequested` before it stops: defer the stop
                // until `activityPaused` reports whether it entered PiP.
                self.home_leave_paused = Some(other_token);
            } else if matches!(
                record.lifecycle,
                ActivityLifecycle::Resumed | ActivityLifecycle::Started | ActivityLifecycle::Paused
            ) {
                self.queue_lifecycle(
                    other_tag,
                    other_token,
                    ClientTransactionItem::StopActivity { show_window: false },
                );
            }
            self.tops.remove(&other_tag);
            // The displaced top is the activity below the new one: the record a
            // finish of the new top returns to.
            self.previous_top = Some((other_tag, other_token));
        }
        self.tops.insert(tag, token);
        self.publish_top(tag);
        self.publish_top_activity_to_wms(token);
        self.update_top_resumed(token, shade_overlay);
        // MPROC5c: the foreground transition is what starts (and restarts) every
        // process's idle clock: the winner is active now, and the losers became
        // background now.
        self.mark_process_active(tag);
    }

    /// The `multiwindow` module reports the focus between split and freeform
    /// panes itself.
    fn update_top_resumed(&mut self, token: u64, shade_overlay: bool) {
        let fullscreen = self
            .token_task_id(token)
            .is_none_or(|task| self.pip_task_is_fullscreen(task));
        if shade_overlay || !fullscreen || self.top_resumed == Some(token) {
            return;
        }
        if let Some(previous) = self.top_resumed.replace(token) {
            self.pending_top_resumed.push((previous, false));
        }
        self.pending_top_resumed.push((token, true));
    }

    /// The process tag an activity token belongs to (peer binder id bits).
    fn activity_tag(&self, token: u64) -> u32 {
        self.activities
            .iter()
            .find(|a| a.token == token)
            .map(|_| process_tag_of(token))
            .unwrap_or_else(|| process_tag_of(token))
    }

    /// The task an activity token belongs to, from the task table or launch facts.
    fn token_task_id(&self, token: u64) -> Option<i32> {
        self.ams
            .activities
            .iter()
            .find(|a| a.token == token)
            .map(|a| a.task_id)
            .or_else(|| self.ams.launch_facts_for(token).map(|facts| facts.task_id))
            .or_else(|| {
                self.activities
                    .iter()
                    .find(|a| a.token == token)
                    .map(|a| a.task_id)
            })
    }

    /// Whether `token` is covered by a live activity above it in its task.
    fn has_live_activity_above_in_task(&self, token: u64) -> bool {
        let Some(task_id) = self.token_task_id(token) else {
            return false;
        };
        let Some(task) = self.ams.tasks.iter().find(|task| task.id == task_id) else {
            return false;
        };
        let Some(index) = task.activities.iter().position(|other| *other == token) else {
            return false;
        };
        task.activities[index + 1..].iter().any(|other| {
            *other != token
                && self
                    .ams
                    .activities
                    .iter()
                    .find(|activity| activity.token == *other)
                    .is_some_and(|activity| !activity.finished)
                && !self
                    .activities
                    .iter()
                    .find(|activity| activity.token == *other)
                    .is_some_and(|activity| {
                        activity.finished
                            || matches!(activity.lifecycle, ActivityLifecycle::Destroyed)
                    })
        })
    }

    fn publish_top_activity_to_wms(&mut self, token: u64) {
        if let Some(wms) = &self.wms {
            let mut wms = wms.lock().unwrap_or_else(|e| e.into_inner());
            wms.set_top_activity(Some(token));
            wms.set_activity_visible(token, true);
        }
    }

    fn set_activity_window_visible(&mut self, token: u64, visible: bool) {
        if let Some(wms) = &self.wms {
            wms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_activity_visible(token, visible);
        }
    }

    /// Whether the activity at `index` may auto-enter PiP when its task loses
    /// focus (`TaskFragment.startPausing` / `checkEnterPictureInPictureState`).
    fn can_auto_enter_pip(&self, index: usize, token: u64) -> bool {
        self.pip.pinned.is_none()
            && self.supports_picture_in_picture
            && self.activity_supports_picture_in_picture(index)
            && self.pip_task_is_fullscreen(self.activities[index].task_id)
            && self
                .pip
                .params
                .get(&token)
                .is_some_and(PipParams::is_auto_enter_enabled)
    }

    /// AOSP `Task.startActivityLocked` + `TaskFragment.startPausing`: a start
    /// into a **different task** marks the resumed foreground activity as a PiP
    /// candidate, and pausing it enters PiP when `autoEnterEnabled` is set and
    /// the launch does not carry `FLAG_ACTIVITY_NO_USER_ACTION`. Same-task
    /// starts keep the ordinary user-leaving pause instead.
    ///
    /// Returns true when the start belongs to the primary guest's own local
    /// launch: the host pins the old task now but the guest schedules the stock
    /// `PauseActivityItem(autoEnteringPip=true)` itself.
    fn auto_enter_pip_on_start(
        &mut self,
        old_token: u64,
        launch: &crate::ams::PendingLaunch,
    ) -> bool {
        if launch.intent.flags & crate::ams::NO_USER_ACTION != 0 {
            return false;
        }
        let Some(old_index) = self.activities.iter().position(|a| a.token == old_token) else {
            return false;
        };
        let record = &self.activities[old_index];
        let resumed = record.resumed || matches!(record.lifecycle, ActivityLifecycle::Resumed);
        if !resumed
            || record.finished
            || self
                .ams
                .activities
                .iter()
                .any(|a| a.token == old_token && a.finished)
        {
            return false;
        }
        if self.token_task_id(old_token) == Some(launch.task_id) {
            return false;
        }
        if !self.can_auto_enter_pip(old_index, old_token) {
            return false;
        }
        let local_primary = launch.origin == crate::ams::LaunchOrigin::Guest
            && launch.caller_tag == Some(PRIMARY_PROCESS_TAG)
            && self.primary_package.as_deref() == Some(launch.package.as_str());
        let params = self
            .pip
            .params
            .get(&old_token)
            .cloned()
            .unwrap_or_else(PipParams::empty);
        let pinned = self
            .pin_activity_in_picture_in_picture(
                old_index,
                old_token,
                &params,
                true,
                !local_primary,
            )
            .unwrap_or(false);
        if pinned && local_primary {
            self.auto_pip_pending.insert(launch.token);
        }
        local_primary && pinned
    }

    /// Whether `token` is the notification shade overlay rather than a
    /// full-screen activity.
    fn is_shade_overlay(&self, token: u64) -> bool {
        self.activity_component(token).is_some_and(|(package, class)| {
            package == crate::modules::notifications::SHADE_PACKAGE
                && class == crate::modules::notifications::SHADE_ACTIVITY
        })
    }

    /// Queue the lifecycle items a start left behind: the teardown of the
    /// activities it cleared ([`Self::enqueue_pending_finishes`]), then
    /// `ResumeActivityItem` for any existing stopped/paused tasks brought to
    /// front by `NEW_TASK` / `launch_home`.
    pub fn enqueue_pending_resumes(&mut self) {
        self.enqueue_pending_finishes();
        let resumes = self.ams.take_pending_resumes();
        for token in resumes {
            let tag = self.activity_tag(token);
            self.withdraw_pending_pause_stop(tag, token);
            let user_leaving = self.ams.resume_user_leaving(token).unwrap_or(true);
            self.pause_process_top_for(tag, token, user_leaving);
            self.queue_lifecycle(tag, token, ClientTransactionItem::ResumeActivity);
        }
    }

    /// Pause the top activity of process `tag` before the host resumes or creates
    /// `next` over it in the same process (`TaskFragment.startPausing`).
    ///
    /// [`Self::top_of_task`] does this for the top of another process. The guest
    /// stops the paused activity after `next` resumes: it reads the new order from
    /// [`Self::foreground_chain`]. A top that is not in a fullscreen task stays
    /// resumed beside `next`.
    pub fn pause_process_top_for(&mut self, tag: u32, next: u64, user_leaving: bool) {
        let resumed =
            |a: &ActivityRecord| a.resumed || a.lifecycle == ActivityLifecycle::Resumed;
        if self.activities.iter().any(|a| a.token == next && resumed(a)) {
            return;
        }
        let top = self.tops.get(&tag).copied().filter(|top| *top != next);
        let running = top.and_then(|top| self.activities.iter().find(|a| a.token == top));
        let Some((top, task)) = running
            .filter(|a| !a.finished && resumed(a))
            .map(|a| (a.token, a.task_id))
        else {
            return;
        };
        if self.pip_task_is_fullscreen(self.token_task_id(top).unwrap_or(task))
            && !self.pause_issued.contains(&top)
        {
            self.queue_pause(tag, top, user_leaving);
        }
    }

    fn queue_pause(&mut self, tag: u32, token: u64, user_leaving: bool) {
        self.pause_issued.insert(token);
        self.queue_lifecycle(
            tag,
            token,
            ClientTransactionItem::PauseActivity {
                finished: false,
                user_leaving,
                auto_entering_pip: false,
            },
        );
    }

    /// Pause the resumed tops of other processes that a launch to `next`
    /// covers, before the new activity is launched.
    pub fn pause_other_process_tops_for(&mut self, next: u64, user_leaving: bool) {
        if self.is_shade_overlay(next) {
            return;
        }
        let next_tag = process_tag_of(next);
        let losers: Vec<(u32, u64)> = self
            .tops
            .iter()
            .filter(|(tag, top)| **tag != next_tag && **top != next)
            .map(|(tag, top)| (*tag, *top))
            .collect();
        for (other_tag, other_token) in losers {
            if self
                .pip
                .pinned
                .as_ref()
                .is_some_and(|pinned| pinned.token == other_token)
                || self.pause_issued.contains(&other_token)
            {
                continue;
            }
            let Some(record) = self
                .activities
                .iter()
                .find(|a| a.token == other_token)
            else {
                continue;
            };
            if record.finished
                || self
                    .ams
                    .activities
                    .iter()
                    .any(|a| a.token == other_token && a.finished)
            {
                continue;
            }
            if record.resumed || matches!(record.lifecycle, ActivityLifecycle::Resumed) {
                self.queue_pause(other_tag, other_token, user_leaving);
            }
        }
    }

    /// The unfinished activities of process `tag`, top first and without a pinned
    /// one, when `token` is the top one or has finished. Empty when `token` is
    /// covered, such as an activity that resumes late under a newer launch.
    pub fn foreground_chain(&self, tag: u32, token: u64) -> Vec<u64> {
        let package = self
            .processes
            .iter()
            .find(|p| p.tag == tag)
            .map(|p| p.package_name.as_str());
        let chain: Vec<u64> = self
            .ams
            .tasks
            .iter()
            .rev()
            .flat_map(|task| task.activities.iter().rev())
            .copied()
            .filter(|token| self.pip.pinned.as_ref().is_none_or(|p| p.token != *token))
            .filter(|token| {
                self.ams.activities.iter().any(|a| {
                    a.token == *token
                        && !a.finished
                        && if self.activities.iter().any(|known| known.token == *token) {
                            process_tag_of(*token) == tag
                        } else {
                            Some(a.package.as_str()) == package
                        }
                })
            })
            .collect();
        let finished = !self
            .ams
            .activities
            .iter()
            .any(|a| a.token == token && !a.finished);
        if finished || chain.first() == Some(&token) {
            chain
        } else {
            Vec::new()
        }
    }

    /// Tear down the activities a `NEW_TASK | CLEAR_TASK` start cleared.
    ///
    /// Same items as [`Self::remove_task`], bottom to top: a resumed activity gets
    /// `PauseActivityItem(finished)` first, then each gets
    /// `DestroyActivityItem(finished)`. Nothing below is resumed and the
    /// orientation is not recomputed, because the launch that cleared the task
    /// supplies the next top; its `activityResumed` does both. Result links to or
    /// from a cleared activity are dropped, so its destroy cannot resume a caller
    /// over the new root.
    fn enqueue_pending_finishes(&mut self) {
        for token in self.ams.take_pending_finishes() {
            let tag = self.activity_tag(token);
            let Some(record) = self.activities.iter_mut().find(|a| a.token == token) else {
                self.log_event(
                    "ActivityManagerLifecycle",
                    raydo_protocol::LogLevel::Warn,
                    format!("tag={tag} token={token:#x} cleared from its task but never created"),
                );
                continue;
            };
            let destroyed = record.lifecycle == ActivityLifecycle::Destroyed;
            let resumed = record.resumed || record.lifecycle == ActivityLifecycle::Resumed;
            let after_resume = self.ams.cleared_by_top.remove(&token) && resumed;
            record.finished = true;
            record.result_to = 0;
            for other in &mut self.activities {
                if other.result_to == token {
                    other.result_to = 0;
                }
            }
            self.tops.retain(|_, top| *top != token);
            self.previous_top = self.previous_top.filter(|(_, top)| *top != token);
            self.discard_queued_orientation_for(token);
            if destroyed {
                continue;
            }
            self.withdraw_pending_pause_stop(tag, token);
            if resumed {
                self.queue_lifecycle(
                    tag,
                    token,
                    ClientTransactionItem::PauseActivity {
                        finished: true,
                        user_leaving: false,
                        auto_entering_pip: false,
                    },
                );
            }
            if after_resume {
                self.destroy_after_resume.push(token);
            } else {
                self.queue_lifecycle(
                    tag,
                    token,
                    ClientTransactionItem::DestroyActivity { finished: true },
                );
            }
            self.mark_process_active(tag);
        }
        for route in std::mem::take(&mut self.ams.cancelled_results) {
            let caller = route.result_to;
            self.pending_results.push(route);
            if self.activities.iter().any(|a| a.token == caller && a.resumed) {
                self.send_pending_results(caller);
            }
        }
    }

    /// The successor of a cleared activity resumed: destroy the activity
    /// (`ActivityTaskSupervisor.processStoppingAndFinishingActivities`) and hand
    /// `token` the cancelled results it still waits for.
    fn after_activity_resumed(&mut self, token: u64) {
        for cleared in std::mem::take(&mut self.destroy_after_resume) {
            self.queue_lifecycle(
                self.activity_tag(cleared),
                cleared,
                ClientTransactionItem::DestroyActivity { finished: true },
            );
        }
        self.send_pending_results(token);
        self.deliver_stored_activity_results(token);
    }

    /// Emit activity results queued for `token` through `Activity.createPendingResult`.
    fn deliver_stored_activity_results(&mut self, token: u64) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stored_activity_results)
            .into_iter()
            .partition(|item| item.target == token);
        self.stored_activity_results = waiting;
        for item in ready {
            if self.activity_result_ready(token) {
                self.emit_activity_result(item);
            } else if self
                .activities
                .iter()
                .any(|activity| activity.token == token && !activity.finished)
            {
                self.stored_activity_results.push(item);
            } else {
                self.log_event(
                    "ActivityManagerResult",
                    raydo_protocol::LogLevel::Warn,
                    format!("createPendingResult result for token={token:#x} dropped: activity is gone or finished"),
                );
            }
        }
    }

    fn activity_result_ready(&self, token: u64) -> bool {
        let Some(record) = self.activities.iter().find(|activity| activity.token == token) else {
            return false;
        };
        if record.finished {
            return false;
        }
        let resumed = record.resumed || record.lifecycle == ActivityLifecycle::Resumed;
        if !resumed {
            return false;
        }
        let tag = self.activity_tag(token);
        self.processes
            .iter()
            .any(|process| process.tag == tag && process.attached && process.app_thread.is_some())
    }

    fn package_of_token(&self, token: u64) -> Option<String> {
        self.activities
            .iter()
            .find(|activity| activity.token == token)
            .map(|activity| self.package_for_activity(activity))
    }

    /// Record the URI grants that `intent` carries for the app that receives it.
    fn grant_intent_uris(&self, intent: &crate::ams::IntentFacts, package: &str) {
        const GRANT_ACCESS: i32 = 0x3;
        const GRANT_FLAGS: i32 = GRANT_ACCESS | 0x40 | 0x80;
        if intent.flags & GRANT_ACCESS == 0 || package.is_empty() {
            return;
        }
        let Some(store) = self.uri_grants.as_ref() else {
            return;
        };
        let mut store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for uri in intent.grantable_uris() {
            store.grant(
                uri,
                package.to_string(),
                String::new(),
                0,
                intent.flags & GRANT_FLAGS,
            );
        }
    }

    /// Deliver one `createPendingResult` result to its target activity.
    fn emit_activity_result(&mut self, item: crate::ams::PendingActivityResult) {
        if let (Some(data), Some(package)) = (&item.data, self.package_of_token(item.target)) {
            self.grant_intent_uris(data, &package);
        }
        let data_intent = match item.data.as_ref() {
            Some(facts) => match crate::client_transaction::intent(facts) {
                Ok(intent) => Some(intent),
                Err(error) => {
                    self.log_event(
                        "ActivityManagerResult",
                        raydo_protocol::LogLevel::Warn,
                        format!("result data Intent could not be encoded: {error}"),
                    );
                    None
                }
            },
            None => None,
        };
        let info = crate::client_transaction::result_info(
            item.who.as_deref(),
            item.request_code,
            item.result_code,
            data_intent,
        );
        let result = crate::client_transaction::activity_result_item(vec![info]);
        let transaction = crate::client_transaction::client_transaction(
            Some(raydo_parcel::BinderId(item.target)),
            None,
            vec![result],
        );
        let tag = self.activity_tag(item.target);
        self.log_event(
            "ActivityManagerResult",
            raydo_protocol::LogLevel::Debug,
            format!(
                "tag={tag} token={:#x} ActivityResultItem(request={}, code={}, who={:?})",
                item.target, item.request_code, item.result_code, item.who
            ),
        );
        self.pending_lifecycle_calls.push(PendingLifecycleCall {
            tag,
            token: item.target,
            item: ClientTransactionItem::ActivityResult,
            method: "scheduleTransaction".into(),
            args: vec![Value::TypedObject(transaction)],
        });
    }

    /// Drain activity results the AMS queued from `createPendingResult` senders.
    pub fn flush_pending_activity_results(&mut self) {
        let incoming = std::mem::take(&mut self.ams.pending_activity_results);
        for item in incoming {
            self.deliver_or_store_activity_result(item);
        }
        let stored = std::mem::take(&mut self.stored_activity_results);
        for item in stored {
            self.deliver_or_store_activity_result(item);
        }
    }

    fn deliver_or_store_activity_result(&mut self, item: crate::ams::PendingActivityResult) {
        if self.activity_result_ready(item.target) {
            self.emit_activity_result(item);
        } else if self
            .activities
            .iter()
            .any(|activity| activity.token == item.target && !activity.finished)
        {
            self.stored_activity_results.push(item);
        } else {
            self.log_event(
                "ActivityManagerResult",
                raydo_protocol::LogLevel::Warn,
                format!(
                    "createPendingResult result for token={:#x} dropped: activity is gone or finished",
                    item.target
                ),
            );
        }
    }

    fn send_pending_results(&mut self, token: u64) {
        if let Some(item) = self.take_pending_results(token) {
            self.pending_lifecycle_calls.push(PendingLifecycleCall {
                tag: self.activity_tag(token),
                token,
                item: ClientTransactionItem::ResumeActivity,
                method: "scheduleTransaction".into(),
                args: vec![Value::TypedObject(crate::client_transaction::client_transaction(
                    Some(raydo_parcel::BinderId(token)),
                    None,
                    vec![item],
                ))],
            });
        }
    }

    /// The `ActivityResultItem` of the cancelled requests of `token`, if any.
    pub(crate) fn take_pending_results(&mut self, token: u64) -> Option<Parcelable> {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_results)
            .into_iter()
            .partition(|route| route.result_to == token);
        self.pending_results = waiting;
        if ready.is_empty() {
            return None;
        }
        Some(crate::client_transaction::activity_result_item(
            ready
                .iter()
                .map(|route| {
                    crate::client_transaction::result_info(
                        route.result_who.as_deref(),
                        route.request_code,
                        0,
                        None,
                    )
                })
                .collect(),
        ))
    }

    /// Queue one lifecycle item for process `tag`'s `IApplicationThread`.
    fn queue_lifecycle(&mut self, tag: u32, token: u64, item: ClientTransactionItem) {
        let Some(transaction) = ClientTransaction::lifecycle_parcelable(&item, token) else {
            self.log_event(
                "ActivityManagerLifecycle",
                raydo_protocol::LogLevel::Warn,
                format!("tag={tag} token={token:#x} item={item:?} has no decoded wire shape"),
            );
            return;
        };
        self.pending_lifecycle_calls.push(PendingLifecycleCall {
            tag,
            token,
            item: item.clone(),
            method: "scheduleTransaction".into(),
            args: vec![Value::TypedObject(transaction)],
        });
        self.log_event(
            "ActivityManagerLifecycle",
            raydo_protocol::LogLevel::Debug,
            format!("tag={tag} token={token:#x} item={item:?}"),
        );
    }

    /// MPROC5: the activity under a finished one resumes, across processes.
    ///
    /// Same-process resumes stay the app's own job (the framework's W38/ROT6
    /// watchers schedule `DestroyActivityItem` + `ResumeActivityItem`); when the
    /// activity below the finished one belongs to **another** process, the host
    /// is the only one that can reach it, so it queues one
    /// `ResumeActivityItem` for that process — the item stock ATMS sends.
    /// The activity that becomes top after `finished` leaves its task.
    fn next_below_finished(&self, finished: u64) -> Option<u64> {
        let finished_tag = self.activity_tag(finished);
        self.ams
            .tasks
            .iter()
            .rev()
            .filter_map(|t| t.activities.last().copied())
            .find(|t| *t != finished)
            // MPROC5: the primary launched Activity is not created by a
            // `startActivity` the host recorded, so it is not in `ams.tasks`;
            // the process that lost the top (and was just paused) is the
            // activity below, exactly what stock resumes.
            .or_else(|| {
                self.previous_top
                    .filter(|(tag, _)| *tag != finished_tag)
                    .map(|(_, token)| token)
            })
    }

    fn resume_below_after_finish(&mut self, finished: u64) {
        let finished_tag = self.activity_tag(finished);
        let next = self.next_below_finished(finished);
        let Some(next) = next else { return };
        let next_tag = self.activity_tag(next);
        let alive = self
            .activities
            .iter()
            .any(|a| a.token == next && !a.finished);
        if alive {
            // A result kept for `next` (a forwarded result whose original caller
            // was not below the finished activity) travels with this resume,
            // matching `TaskFragment.resumeTopActivity` sending stored results.
            let pending: Vec<u64> = self
                .activities
                .iter()
                .filter(|a| {
                    a.finished
                        && !a.result_delivered
                        && a.request_code >= 0
                        && a.result_to == next
                        && a.result_to != a.token
                })
                .map(|a| a.token)
                .collect();
            if !pending.is_empty() {
                for token in pending {
                    self.deliver_result(token);
                }
                return;
            }
        }
        if !alive {
            self.relaunch_dead_activity(next);
            return;
        }
        if next_tag == finished_tag {
            return;
        }
        let already_resumed = self.is_shade_overlay(finished)
            && self.activities.iter().any(|a| {
                a.token == next && (a.resumed || a.lifecycle == ActivityLifecycle::Resumed)
            });
        self.withdraw_pending_pause_stop(next_tag, next);
        if !already_resumed {
            self.queue_lifecycle(next_tag, next, ClientTransactionItem::ResumeActivity);
        }
        self.tops.insert(next_tag, next);
        self.publish_top(next_tag);
        self.publish_top_activity_to_wms(next);
        // MPROC5c: the finished process just went to the background, so its idle
        // clock starts now (the resumed one is active).
        self.mark_process_active(next_tag);
        self.mark_process_active(finished_tag);
        self.recompute_orientation_for_top();
    }

    /// Relaunch the previous activity of a task when its process has died.
    ///
    /// Stock ATMS keeps the task's `ActivityRecord` after a process death and
    /// starts its process again with the saved instance state when it returns
    /// to the top. Raydo drops the ATMS record on process death, so the launch
    /// facts and saved state kept in `AmsState`/`AtmsState` rebuild the launch.
    fn relaunch_dead_activity(&mut self, token: u64) {
        let tag = self.activity_tag(token);
        let Some(facts) = self.ams.launch_facts_for(token).cloned() else {
            self.log_event(
                "ActivityManagerLifecycle",
                raydo_protocol::LogLevel::Debug,
                format!("tag={tag} token={token:#x} dead activity has no launch facts; not relaunched"),
            );
            return;
        };
        if tag == PRIMARY_PROCESS_TAG {
            self.log_event(
                "ActivityManagerLifecycle",
                raydo_protocol::LogLevel::Warn,
                format!("tag={tag} token={token:#x} primary activity died; not relaunched"),
            );
            return;
        }
        let saved = self.saved_instance_states.get(&token).cloned().unwrap_or_default();
        let mut launch = facts;
        launch.token = token;
        launch.state = saved.state;
        launch.persistent_state = saved.persistent_state;
        self.ams
            .request_process(&launch.package, &launch.class, "relaunchActivity");
        self.ams.pending_launches.push(launch);
        self.previous_top = None;
        self.log_event(
            "ActivityManagerLifecycle",
            raydo_protocol::LogLevel::Info,
            format!("tag={tag} token={token:#x} relaunching activity after process death"),
        );
    }

    /// U4: when the top process dies, its activities are gone; resume the
    /// surviving activity below it across processes (stock task-stack top
    /// replacement). Same shape as [`Self::resume_below_after_finish`].
    fn resume_below_after_process_death(&mut self, dead_tag: u32) {
        let alive = |token: u64| {
            self.activities
                .iter()
                .any(|a| a.token == token && !a.finished && a.lifecycle != ActivityLifecycle::Destroyed)
        };
        let next = self
            .previous_top
            .filter(|(tag, token)| *tag != dead_tag && alive(*token))
            .or_else(|| {
                self.activities
                    .iter()
                    .rev()
                    .find(|a| {
                        process_tag_of(a.token) != dead_tag
                            && !a.finished
                            && a.lifecycle != ActivityLifecycle::Destroyed
                    })
                    .map(|a| (process_tag_of(a.token), a.token))
            });
        let Some((next_tag, next)) = next else {
            return;
        };
        self.previous_top = None;
        self.withdraw_pending_pause_stop(next_tag, next);
        self.queue_lifecycle(next_tag, next, ClientTransactionItem::ResumeActivity);
        self.tops.insert(next_tag, next);
        self.publish_top(next_tag);
        self.publish_top_activity_to_wms(next);
        self.mark_process_active(next_tag);
    }

    /// Report `activityIdle` (launch complete).
    pub fn activity_idle(&mut self, token: u64) -> Result<()> {
        let index = self.ensure_known(token)?;
        self.activities[index].idle = true;
        Ok(())
    }

    /// Report `activityPaused`.
    pub fn activity_paused(&mut self, token: u64) -> Result<()> {
        let index = self.ensure_known(token)?;
        self.pause_issued.remove(&token);
        // AOSP `ActivityRecord.activityPaused` ignores a report from an
        // activity that is no longer the pausing one (an app that starts and
        // immediately finishes, or a late callback after pause). The state is
        // already Paused or later, so there is nothing to transition.
        if let Some(record) = self.activities.iter().find(|a| a.token == token) {
            if matches!(
                record.lifecycle,
                ActivityLifecycle::Paused
                    | ActivityLifecycle::Stopped
                    | ActivityLifecycle::Destroyed
            ) {
                return Ok(());
            }
        }
        self.transition(token, Transition::Pause)?;
        if self.home_leave_paused == Some(token) {
            self.home_leave_paused = None;
            let pinned = self.pip.pinned.as_ref().is_some_and(|p| p.token == token);
            if !pinned && !self.activities[index].finished {
                let tag = self.activity_tag(token);
                self.queue_lifecycle(
                    tag,
                    token,
                    ClientTransactionItem::StopActivity { show_window: false },
                );
            }
        }
        if self.activities[index].finished {
            self.deliver_result(token);
        }
        Ok(())
    }

    /// Report `activityStopped` (with saved state).
    ///
    /// A stop for an activity that is already **destroyed** is a no-op, exactly
    /// as stock answers it: `ActivityTaskManagerService.activityStopped` looks
    /// the token up in the task manager's record map, which
    /// `onActivityDestroyed` has already cleared, so a late stop is ignored
    /// rather than an illegal transition. The guest produces that order itself:
    /// `ActivityThread.handleStopActivity` reports `activityStopped` from a
    /// posted `PendingTransactionActions.StopInfo` runnable, so a finishing
    /// activity's Stop report lands *after* its Destroy transaction's
    /// `activityDestroyed` (MPROC7 measured `illegal transition Stop from
    /// Destroyed` on proc-b's finish). AOSP's answer is the honest one; Raydo
    /// must not turn it into a structured error.
    pub fn activity_stopped(&mut self, token: u64, saved_clicks: Option<u32>) -> Result<()> {
        self.activity_stopped_with_state(token, SavedInstanceState::default(), saved_clicks)
    }

    /// Report `activityStopped` with the state bundle the app saved.
    pub fn activity_stopped_with_state(
        &mut self,
        token: u64,
        saved: SavedInstanceState,
        saved_clicks: Option<u32>,
    ) -> Result<()> {
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            self.log_event(
                "ActivityManagerStopped",
                raydo_protocol::LogLevel::Debug,
                format!("token={token:#x} unknown record; stop ignored (stock logs and returns)"),
            );
            return Ok(());
        };
        if self.activities[index].lifecycle == ActivityLifecycle::Destroyed {
            self.log_event(
                "ActivityManagerStopped",
                raydo_protocol::LogLevel::Debug,
                format!("token={token:#x} stop after destroy ignored (stock: record is gone)"),
            );
            return Ok(());
        }
        if !matches!(
            self.activities[index].lifecycle,
            ActivityLifecycle::Started | ActivityLifecycle::Paused
        ) {
            self.log_event(
                "ActivityManagerStopped",
                raydo_protocol::LogLevel::Debug,
                format!(
                    "token={token:#x} stop for {:?} ignored (stock: no longer stopping)",
                    self.activities[index].lifecycle
                ),
            );
            return Ok(());
        }
        if saved.state.is_some() {
            let entry = self.saved_instance_states.entry(token).or_default();
            entry.state = saved.state;
            if saved.description.is_some() {
                entry.description = saved.description;
            }
        }
        if saved.persistent_state.is_some() {
            self.saved_instance_states
                .entry(token)
                .or_default()
                .persistent_state = saved.persistent_state;
        }
        if let Some(clicks) = saved_clicks {
            self.save_instance_state(token, clicks);
        }
        self.transition(token, Transition::Stop).map(|_| ())
    }

    /// Report `activityDestroyed`.
    pub fn activity_destroyed(&mut self, token: u64) -> Result<()> {
        self.ensure_known(token)?;
        self.pause_issued.remove(&token);
        self.saved_instance_states.remove(&token);
        self.transition(token, Transition::Destroy)?;
        self.discard_queued_orientation_for(token);
        // MPROC7: the activity is gone; the result it set (if any) is final and
        // goes to the caller's own app thread.
        self.deliver_result(token);
        // While its task still waits for a launch, the activity below is not the
        // next top: the launched activity's `activityResumed` recomputes.
        let replaced = self.ams.activities.iter().any(|a| {
            a.token == token
                && self
                    .ams
                    .pending_launches
                    .iter()
                    .any(|l| l.task_id == a.task_id)
        });
        if !replaced {
            self.recompute_orientation_for_top();
        }
        Ok(())
    }

    /// `onSaveInstanceState` bookkeeping.
    pub fn save_instance_state(&mut self, token: u64, clicks: u32) {
        if let Some(activity) = self.activities.iter_mut().find(|a| a.token == token) {
            activity.saved_clicks = clicks;
        }
        self.emit(LifecycleState::SaveInstanceState, None);
    }

    /// `IActivityClientController.onBackPressed(token, callback)` — the server
    /// half of the framework's own back path (API 34).
    ///
    /// `Activity.onBackPressed()` does **not** finish anything itself: it calls
    /// `ActivityClient.onBackPressed(mToken, new RequestFinishCallback(this))`
    /// (one-way, code 62), and `ActivityClientController.onBackPressed` is the
    /// side that decides. AOSP resolves the `ActivityRecord` for the token and
    /// asks the client to finish it through the callback it was handed; the
    /// callback's `requestFinish()` posts `Activity.finishAfterTransition()`,
    /// i.e. `Activity.finish()` → `IActivityClientController.finishActivity`,
    /// whose `true` is what flips `Activity.mFinished`. Everything after that
    /// (`onPause` → `onSaveInstanceState`/`onStop` → `onDestroy`) is a
    /// `ClientTransaction` the server sends.
    ///
    /// So this records the back press and queues the reverse call to the
    /// client's `IRequestFinishCallback`; the finish itself arrives
    /// independently as `finishActivity`, and is never synthesised here.
    ///
    /// Returns the callback binder that was queued, for the trace/test.
    pub fn on_back_pressed(&mut self, token: u64, callback: u64) -> Result<u64> {
        let index = self.ensure_known(token)?;
        atms_trace(format!(
            "back-pressed token={token:#x} callback={callback:#x} activity={}",
            self.activities[index].activity
        ));
        if callback == 0 {
            // AOSP's controller dereferences the callback; a null one is a
            // client bug and must not be turned into a silent finish.
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityClientController".into(),
                method: "onBackPressed".into(),
                detail: format!("null IRequestFinishCallback for token {token:#x}"),
            });
        }
        self.activities[index].back_pressed = true;
        self.log_event(
            "ActivityBackPressed",
            raydo_protocol::LogLevel::Debug,
            format!(
                "token={token:#x} activity={} action=request-finish",
                self.activities[index].activity
            ),
        );
        self.pending_reverse_calls.push((
            callback,
            "android.app.IRequestFinishCallback".into(),
            "requestFinish".into(),
            Vec::new(),
        ));
        Ok(callback)
    }

    /// Apply a permission dialog's result Intent to the runtime table (SYSUI1).
    ///
    /// Only a result that carries both AOSP extras is a dialog answer; anything
    /// else (a normal activity's `setResult`) is left alone. `never_ask_again`
    /// is the Raydo system-app extra for "Don't ask again", which a real
    /// controller expresses with `updatePermissionFlags(FLAG_PERMISSION_USER_FIXED)`
    /// (see [`crate::permissions::EXTRA_REQUEST_PERMISSIONS_NEVER_ASK_AGAIN`]).
    fn apply_permission_dialog_result(&mut self, facts: &crate::ams::IntentFacts) {
        use crate::ams::Extra;
        let names = match facts.extras.get(crate::permissions::EXTRA_REQUEST_PERMISSIONS_NAMES) {
            Some(Extra::Strings(names)) => names.clone(),
            _ => return,
        };
        let results = match facts.extras.get(crate::permissions::EXTRA_REQUEST_PERMISSIONS_RESULTS) {
            Some(Extra::Ints(results)) => results.clone(),
            _ => return,
        };
        let never_ask_again = matches!(
            facts
                .extras
                .get(crate::permissions::EXTRA_REQUEST_PERMISSIONS_NEVER_ASK_AGAIN),
            Some(Extra::Bool(true))
        );
        if let Some(store) = self.runtime_permissions.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .apply_dialog_result(&names, &results, never_ask_again);
        }
        self.log_event(
            "ActivityManagerResult",
            raydo_protocol::LogLevel::Debug,
            format!(
                "permission dialog answered names={} results={results:?} never_ask_again={never_ask_again}",
                names.len()
            ),
        );
    }

    /// SYSUI2: apply the result a **system-UI app** answered.
    ///
    /// The module published the sink (see
    /// [`crate::host::SystemUiResultSink`]); it decides what the result means and
    /// mutates its own records, and answers the sender binders to fire. Firing
    /// them is this state's job: `IIntentSender.send` is the AMS path, and the
    /// started activity then follows the same launch/spawn route a guest
    /// `startActivity` takes.
    fn apply_system_ui_result(&mut self, token: u64, facts: &crate::ams::IntentFacts) {
        let Some(sink) = self.system_ui_result_sink.get() else {
            return;
        };
        let fires = sink(facts);
        if fires.is_empty() {
            return;
        }
        for fire in fires {
            let fill_in = match fire.fill_in.as_ref() {
                Some(facts) => crate::pending_intent::FillIn::Intent(facts),
                None => crate::pending_intent::FillIn::None,
            };
            let outcome = self
                .ams
                .send_pending_intent_with_fill_in(fire.sender, 0, fill_in);
            self.log_event(
                "NotificationShade",
                raydo_protocol::LogLevel::Info,
                format!(
                    "shade result token={token:#x} fired sender={}: {}",
                    fire.sender,
                    match &outcome {
                        Ok(evidence) => match &evidence.outcome {
                            Ok(status) => format!("start_result={status}"),
                            Err(error) => format!("error={error}"),
                        },
                        Err(error) => format!("error={error}"),
                    }
                ),
            );
        }
    }

    /// `finishActivity` (the app asked to finish), with the result the app set.
    ///
    /// `IClientController.finishActivity(IBinder token, int resultCode, Intent
    /// resultData, boolean finishTask)` carries the `setResult` answer; stock
    /// AMS keeps it on the record and delivers it to the caller
    /// (`resultTo`) once the activity is gone. Raydo records the same fields and
    /// [delivers](Self::deliver_result) them at destroy.
    pub fn finish_activity(
        &mut self,
        token: u64,
        result_code: i32,
        result_data: Option<crate::ams::IntentFacts>,
    ) -> Result<()> {
        if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
            eprintln!(
                "RAYDOATMS finish-request token={token:#x} known={:?} n={}",
                self.activities.iter().map(|a| a.token).collect::<Vec<_>>(),
                self.activities.len()
            );
        }
        let index = match self.ensure_known(token) {
            Ok(index) => index,
            Err(e) => {
                atms_trace(format!("finish-rejected token={token:#x} {e}"));
                return Err(e);
            }
        };
        // `ActivityRecord.finishIfPossible`: a second finish request (an app that
        // finishes itself after a start that already cleared its task) is a no-op.
        if self.activities[index].finished {
            return Ok(());
        }
        self.activities[index].finished = true;
        self.clear_enter_animation_state(token);
        self.activities[index].result_code = result_code;
        self.saved_instance_states.remove(&token);
        if result_data.is_some() {
            self.activities[index].result_data = result_data;
        }
        // U4: the finishing activity releases its queued orientation work, and
        // the effective top request is recomputed immediately.
        self.discard_queued_orientation_for(token);
        // SYSUI1: the permission dialog's answer. The controller system app sets
        // an `ACTION`-less result Intent carrying the AOSP extras
        // (`EXTRA_REQUEST_PERMISSIONS_NAMES` + `EXTRA_REQUEST_PERMISSIONS_RESULTS`)
        // exactly as `GrantPermissionsActivity` does; the host applies them to
        // the one runtime-permission table here, which is what a device's
        // `IPermissionManager.grantRuntimePermissions` call inside the
        // controller does.
        if let Some(facts) = self.activities[index].result_data.clone() {
            self.apply_permission_dialog_result(&facts);
            // SYSUI2: a result a **system-UI app** answered (the shade's row
            // tap). The module decides what the key means and which record
            // leaves the list; firing the sender is the system's own work, done
            // here with the sender table this state owns (no second path).
            self.apply_system_ui_result(token, &facts);
        }
        // Keep `AmsState`'s task stack in step: the finished Activity leaves the
        // task, so the record below it is the new top (what the guest's
        // destroy+resume transactions return to).
        self.ams.finish_activity(token);
        // MPROC7: the finished process's idle clock starts at the finish. Stock
        // refreshes it when the activity leaves the top; with a result delivery
        // the resume below is deferred to `deliver_result`, so this would
        // otherwise leave a stale `last_active` and make a just-finished process
        // an immediate idle-kill candidate.
        self.mark_process_active(self.activity_tag(token));
        // MPROC7: when the caller waits for a result, its resume travels with
        // that result (`ActivityResultItem` + `ResumeActivityItem`, stock ATMS's
        // shape), not as a second, earlier resume. AOSP only returns that
        // result to the caller when the caller is the activity the finished one
        // uncovers (`TaskFragment.resumeTopActivity`); if another activity sits
        // between them (Markor -> Settings -> permission dialog), the result
        // stays pending on the finished record and the activity directly below
        // resumes first.
        let result_to = self.activities[index].result_to;
        // AOSP `ActivityStarter.executeRequest`: only `startActivityForResult`
        // (`requestCode >= 0`) sets `resultTo`; a plain `startActivity` passes
        // the caller token with `requestCode == -1` and never receives a result.
        let owes_result = result_to != 0
            && result_to != token
            && self.activities[index].request_code >= 0;
        // AOSP `ActivityStarter` transfers the result target with
        // FORWARD_RESULT. When the result caller is not the activity directly
        // below, the below activity resumes now and the result stays pending
        // until that caller is next top (`ActivityRecord.sendResult`).
        let next_below = self.next_below_finished(token);
        let deferred_result = owes_result && next_below.is_some_and(|next| next != result_to);
        // A caller whose process died is restarted when its result route
        // returns to the top. `finishActivity` only marks the activity
        // finished; the caller relaunch waits for `activityDestroyed`.
        let dead_caller = result_to != 0
            && result_to != token
            && next_below == Some(result_to)
            && !self
                .activities
                .iter()
                .any(|a| a.token == result_to && !a.finished);
        if dead_caller {
            self.log_event(
                "ActivityManagerResult",
                raydo_protocol::LogLevel::Debug,
                format!(
                    "token={token:#x} finished code={result_code} -> dead result_to={result_to:#x} \
                     request={}",
                    self.activities[index].request_code
                ),
            );
        } else if owes_result && !deferred_result {
            self.log_event(
                "ActivityManagerResult",
                raydo_protocol::LogLevel::Debug,
                format!(
                    "token={token:#x} finished code={result_code} -> result_to={result_to:#x} \
                     request={}",
                    self.activities[index].request_code
                ),
            );
        } else {
            // MPROC5: when the activity below belongs to another process, the
            // host resumes it (the guest can only resume its own process's
            // records).
            self.resume_below_after_finish(token);
        }
        if let Some(next) = next_below {
            let alive = self
                .activities
                .iter()
                .any(|a| a.token == next && !a.finished && a.lifecycle != ActivityLifecycle::Destroyed);
            if alive {
                self.publish_top_activity_to_wms(next);
            }
        }
        self.set_activity_window_visible(token, false);
        self.recompute_orientation_for_top();
        Ok(())
    }

    /// `finishActivityAffinity`: finish `token` and the activities below it in
    /// its task with the same manifest task affinity, top to bottom.
    pub fn finish_activity_affinity(&mut self, token: u64) -> Result<bool> {
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return Ok(false);
        };
        if self.activities[index].finished {
            return Ok(true);
        }
        let Some((package, class)) = self.activity_component(token) else {
            return Ok(false);
        };
        let target_affinity = self
            .ams
            .manifests
            .activity_affinity(&package, &class)
            .map(str::to_string);
        let Some(task_id) = self.token_task_id(token) else {
            self.finish_activity(token, 0, None)?;
            return Ok(true);
        };
        let task_tokens: Vec<u64> = self
            .ams
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .map(|t| t.activities.clone())
            .unwrap_or_default();
        let mut to_finish = Vec::new();
        let mut started = false;
        for tkn in task_tokens.iter().rev() {
            if *tkn == token {
                started = true;
            }
            if !started {
                continue;
            }
            let same = match self.activity_component(*tkn) {
                Some((p, c)) => self
                    .ams
                    .manifests
                    .activity_affinity(&p, &c)
                    .map(str::to_string)
                    == target_affinity,
                None => false,
            };
            if !same {
                break;
            }
            to_finish.push(*tkn);
        }
        if !to_finish.contains(&token) {
            to_finish.push(token);
        }
        for tkn in to_finish {
            self.finish_activity(tkn, 0, None)?;
        }
        Ok(true)
    }

    fn activity_live(&self, token: u64) -> bool {
        if let Some(record) = self.activities.iter().find(|a| a.token == token) {
            !record.finished && record.lifecycle != ActivityLifecycle::Destroyed
        } else {
            self.ams
                .activities
                .iter()
                .any(|a| a.token == token && !a.finished)
        }
    }

    fn task_live_tokens(&self, task_id: i32) -> Vec<u64> {
        self.task_tokens(task_id)
            .into_iter()
            .filter(|token| self.activity_live(*token))
            .collect()
    }

    /// `IActivityClientController.shouldUpRecreateTask`.
    #[must_use]
    pub fn should_up_recreate_task(&self, token: u64, dest_affinity: Option<&str>) -> bool {
        if !self.activities.iter().any(|a| a.token == token) {
            return false;
        }
        let Some(task_id) = self.token_task_id(token) else {
            return false;
        };
        let Some(task) = self.ams.task_by_id(task_id) else {
            return false;
        };
        let Some(task_affinity) = task.root.as_ref().and_then(|root| root.affinity.as_deref())
        else {
            return true;
        };
        if dest_affinity != Some(task_affinity) {
            return true;
        }
        let is_root = self.task_live_tokens(task_id).first().copied() == Some(token);
        let is_document = task
            .base_intent
            .as_ref()
            .is_some_and(|intent| intent.flags & crate::ams::NEW_DOCUMENT == crate::ams::NEW_DOCUMENT);
        if !is_root || !is_document {
            return false;
        }
        let Some(position) = self.ams.tasks.iter().position(|t| t.id == task_id) else {
            return true;
        };
        if position == 0 {
            return true;
        }
        let prev_affinity = self.ams.tasks[position - 1]
            .root
            .as_ref()
            .and_then(|root| root.affinity.as_deref());
        prev_affinity != Some(task_affinity)
    }

    /// `IActivityClientController.moveActivityTaskToBack`.
    pub fn move_activity_task_to_back(&mut self, token: u64, non_root: bool) -> bool {
        let Some(task_id) = self.token_task_id(token) else {
            return false;
        };
        let live = self.task_live_tokens(task_id);
        if !live.contains(&token) {
            return false;
        }
        if !non_root && live.first().copied() != Some(token) {
            return false;
        }
        let Some(position) = self.ams.tasks.iter().position(|task| task.id == task_id) else {
            return false;
        };
        let was_foreground = self
            .focused_live_token()
            .is_some_and(|top| self.token_task_id(top) == Some(task_id));
        let task = self.ams.tasks.remove(position);
        self.ams.tasks.insert(0, task);
        if was_foreground {
            let next = self
                .ams
                .tasks
                .iter()
                .rev()
                .filter(|task| task.id != task_id)
                .find_map(|task| {
                    task.activities
                        .iter()
                        .rev()
                        .copied()
                        .find(|token| self.activity_live(*token))
                });
            if let Some(next) = next.filter(|next| *next != token) {
                self.ams.pending_resumes.push(next);
                self.enqueue_pending_resumes();
            }
        }
        true
    }

    /// `IActivityClientController.navigateUpTo`.
    pub fn navigate_up_to(
        &mut self,
        token: u64,
        dest_intent: Option<&crate::ams::IntentFacts>,
        result_code: i32,
        result_data: Option<&crate::ams::IntentFacts>,
    ) -> Result<bool> {
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return Ok(false);
        };
        let tag = process_tag_of(token);
        if self.activities[index].finished
            || self.activities[index].lifecycle == ActivityLifecycle::Destroyed
            || !self
                .processes
                .iter()
                .any(|process| process.tag == tag && process.attached)
        {
            return Ok(false);
        }
        let Some(task_id) = self.token_task_id(token) else {
            return Ok(false);
        };
        let Some(tokens) = self
            .ams
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| task.activities.clone())
        else {
            return Ok(false);
        };
        let live: Vec<u64> = tokens
            .into_iter()
            .filter(|token| self.activity_live(*token))
            .collect();
        let Some(position) = live.iter().position(|t| *t == token) else {
            return Ok(false);
        };
        let mut parent = position.checked_sub(1).map(|i| live[i]);
        let mut found_parent_in_task = false;
        if position > 0 {
            if let Some((dest_package, dest_class)) =
                dest_intent.and_then(|intent| intent.component.clone())
            {
                for candidate in live[..position].iter().rev() {
                    if self
                        .activity_component(*candidate)
                        .is_some_and(|(package, class)| {
                            package == dest_package && class == dest_class
                        })
                    {
                        parent = Some(*candidate);
                        found_parent_in_task = true;
                        break;
                    }
                }
            }
        }
        let stop = parent
            .and_then(|parent| live.iter().position(|t| *t == parent))
            .map_or(0, |index| index + 1);
        let mut to_finish = Vec::new();
        for position in (stop..=position).rev() {
            to_finish.push(live[position]);
        }
        let mut first = true;
        for tkn in to_finish {
            let code = if first { result_code } else { 0 };
            let data = if first { result_data.cloned() } else { None };
            self.finish_activity(tkn, code, data)?;
            first = false;
        }
        if found_parent_in_task {
            let Some(dest_intent) = dest_intent else {
                return Ok(false);
            };
            let result = self.start_activity_in_task(task_id, dest_intent)?;
            if result == crate::ams::START_SUCCESS {
                if let Some(parent) = parent {
                    self.finish_activity(parent, 0, None)?;
                }
            }
            return Ok((0..=99).contains(&result));
        }
        Ok(false)
    }

    /// `IActivityClientController.releaseActivityInstance`.
    pub fn release_activity_instance(&mut self, token: u64) -> bool {
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return false;
        };
        let tag = process_tag_of(token);
        let record = &self.activities[index];
        if record.finished
            || record.lifecycle != ActivityLifecycle::Stopped
            || self.token_task_id(token).is_none()
            || !self
                .processes
                .iter()
                .any(|process| process.tag == tag && process.attached)
        {
            return false;
        }
        if !self.pending_lifecycle_calls.iter().any(|call| {
            call.token == token
                && matches!(
                    call.item,
                    ClientTransactionItem::DestroyActivity { .. }
                )
        }) {
            self.queue_lifecycle(
                tag,
                token,
                ClientTransactionItem::DestroyActivity { finished: false },
            );
        }
        true
    }

    /// `IActivityClientController.isTopOfTask`.
    #[must_use]
    pub fn is_top_of_task(&self, token: u64) -> bool {
        if !self.activity_live(token) {
            return false;
        }
        let Some(task_id) = self.token_task_id(token) else {
            return false;
        };
        let Some(task) = self.ams.tasks.iter().find(|task| task.id == task_id) else {
            return false;
        };
        let top = task
            .activities
            .iter()
            .rev()
            .copied()
            .find(|token| self.activity_live(*token));
        top == Some(token)
    }

    /// `IActivityClientController.willActivityBeVisible`.
    #[must_use]
    pub fn will_activity_be_visible(&self, token: u64) -> bool {
        let Some(record) = self.activities.iter().find(|a| a.token == token) else {
            return false;
        };
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return false;
        }
        self.token_task_id(token)
            .and_then(|task_id| self.ams.task_by_id(task_id))
            .is_some()
    }

    /// Whether the host recorded `token` as finished.
    #[must_use]
    pub fn is_activity_finished(&self, token: u64) -> bool {
        self.activities
            .iter()
            .find(|a| a.token == token)
            .is_some_and(|a| a.finished)
            || self
                .ams
                .activities
                .iter()
                .find(|a| a.token == token)
                .is_some_and(|a| a.finished)
    }

    /// MPROC7: deliver a finished activity's result to its caller.
    ///
    /// Stock `ActivityTaskSupervisor` sends the caller one `ClientTransaction`
    /// whose callback is `ActivityResultItem` (a `ResultInfo` with the who /
    /// requestCode / resultCode / data `Intent`) and whose lifecycle request is
    /// `ResumeActivityItem`: `onActivityResult` runs, then the caller resumes.
    /// This is the host-built transaction the ADR requires (no guest helper),
    /// encoded by the one MPROC6 encoder and handed to the caller's own
    /// `IApplicationThread` through the existing per-tag delivery transport.
    fn deliver_result(&mut self, token: u64) {
        let trace = std::env::var_os("RAYDO_ATMS_TRACE").is_some();
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return;
        };
        let record = &self.activities[index];
        if trace {
            eprintln!(
                "RAYDOATMS result token={token:#x} result_to={:#x} request={} delivered={} \
                 finished={}",
                record.result_to, record.request_code, record.result_delivered, record.finished
            );
        }
        if record.result_delivered || record.result_to == 0 || record.result_to == token {
            return;
        }
        let caller = record.result_to;
        // Keep the result on the caller until the caller is the next top
        // activity; the activity below resumes first (AOSP forward-result).
        if let Some(next) = self.next_below_finished(token) {
            if next != caller {
                if trace {
                    eprintln!(
                        "RAYDOATMS result deferred token={token:#x} caller={caller:#x} next={next:#x}"
                    );
                }
                return;
            }
        }
        let request_code = record.request_code;
        let result_who = record.result_who.clone();
        let result_code = record.result_code;
        let data = record.result_data.clone();
        if let (Some(data), Some(package)) = (&data, self.package_of_token(caller)) {
            self.grant_intent_uris(data, &package);
        }
        let tag = self.activity_tag(caller);
        if trace {
            eprintln!(
                "RAYDOATMS result-route caller={caller:#x} tag={tag} attached={:?}",
                self.processes
                    .iter()
                    .map(|p| (p.tag, p.package_name.clone(), p.attached))
                    .collect::<Vec<_>>()
            );
        }
        if !self.processes.iter().any(|p| p.tag == tag && p.attached) {
            self.log_event(
                "ActivityManagerResult",
                raydo_protocol::LogLevel::Warn,
                format!(
                    "result for token={caller:#x} belongs to process {tag}, which is not attached"
                ),
            );
            // A result to a caller whose process died is stock's relaunch case:
            // the activity comes back with its saved instance state instead of
            // the result being dropped. Mark it delivered so activityDestroyed's
            // second call cannot queue a duplicate launch.
            if tag != PRIMARY_PROCESS_TAG && self.ams.launch_facts_for(caller).is_some() {
                self.relaunch_dead_activity(caller);
                if let Some(record) = self.activities.get_mut(index) {
                    record.result_delivered = true;
                }
            }
            return;
        }
        // A plain `startActivity` passes the caller token with requestCode -1:
        // it has no result to deliver, only the dead-caller relaunch above.
        if request_code < 0 {
            return;
        }
        let data_intent = match data {
            Some(facts) => match crate::client_transaction::intent(&facts) {
                Ok(intent) => Some(intent),
                Err(err) => {
                    self.log_event(
                        "ActivityManagerResult",
                        raydo_protocol::LogLevel::Warn,
                        format!("result data Intent could not be encoded: {err}"),
                    );
                    None
                }
            },
            None => None,
        };
        // `mResultWho` is **null** for a normal `startActivityForResult`
        // (`Instrumentation.execStartActivity` passes `mEmbeddedID`, which is
        // null; only an `ActivityGroup`-style embedded activity has a value).
        // `Activity.dispatchActivityResult` treats a non-null `who` as an
        // embedded id and does **not** call `onActivityResult` for it, so an
        // empty string silently swallowed the result (MPROC7).
        // SYSUI1: a non-null `who` is what `Activity.dispatchActivityResult`
        // needs to reach `onRequestPermissionsResult`; it comes from the
        // caller's `startActivityForResult(who, …)` AIDL argument.
        let info = crate::client_transaction::result_info(
            result_who.as_deref(),
            request_code,
            result_code,
            data_intent,
        );
        let item = crate::client_transaction::activity_result_item(vec![info]);
        let resume = crate::client_transaction::resume_item(2, true, false, false);
        let transaction = crate::client_transaction::client_transaction(
            Some(raydo_parcel::BinderId(caller)),
            Some(resume),
            vec![item],
        );
        self.log_event(
            "ActivityManagerResult",
            raydo_protocol::LogLevel::Debug,
            format!(
                "tag={tag} token={caller:#x} ActivityResultItem(request={request_code}, \
                 code={result_code}, who={result_who:?}) + ResumeActivityItem"
            ),
        );
        // SYSUI4: AOSP's ordering. `ActivityRecord.sendResult` stores the result
        // while the caller is not resumed; `TaskFragment.resumeTopActivity`
        // resumes the caller *with* the stored results, so a pause/stop the
        // server queued earlier but never sent is superseded. A dialog that
        // starts and finishes inside `onCreate` (the pre-granted arm) makes that
        // window real: the pause/stop were queued when the dialog became top and
        // the result arrives before the caller ever ran them. Drop those
        // undelivered items; the result transaction restarts the caller itself
        // (`ActivityResultItem` + `ResumeActivityItem`).
        self.withdraw_pending_pause_stop(tag, caller);
        self.pending_lifecycle_calls.push(PendingLifecycleCall {
            tag,
            token: caller,
            item: ClientTransactionItem::ResumeActivity,
            method: "scheduleTransaction".into(),
            args: vec![Value::TypedObject(transaction)],
        });
        self.activities[index].result_delivered = true;
        // `TaskFragment.resumeTopActivity` calls `next.notifyAppResumed()`
        // *before* it schedules the result+resume transaction. Model the same:
        // the caller is resumed from now on, so the guest's deferred
        // `activityStopped` (posted by `handleStopActivity` as a
        // `PendingTransactionActions.StopInfo` runnable) is the "reported stop,
        // but no longer stopping" case AOSP logs and ignores instead of an
        // illegal transition.
        self.notify_caller_resumed(caller);
        // The caller is the resumed, foreground activity now (stock: the result
        // transaction resumes it).
        self.tops.insert(tag, caller);
        self.publish_top(tag);
        self.publish_top_activity_to_wms(caller);
        self.mark_process_active(tag);
        self.recompute_orientation_for_top();
    }

    /// SYSUI4: withdraw queued-but-unsent pause/stop items for `token`.
    ///
    /// AOSP only ever pauses/stops an activity whose record is not about to be
    /// resumed with pending results: `ActivityRecord.sendResult` keeps the
    /// result on the record while the caller is not resumed and
    /// `TaskFragment.resumeTopActivity` sends `ActivityResultItem` +
    /// `ResumeActivityItem` in one transaction. Raydo queues the pause/stop when
    /// the dialog becomes top; when the dialog finishes before those were
    /// delivered they are stale and must not pause the caller after its result.
    pub(crate) fn withdraw_pending_pause_stop(&mut self, tag: u32, token: u64) {
        let is_superseded = |call: &PendingLifecycleCall| {
            call.tag == tag
                && call.token == token
                && matches!(
                    call.item,
                    ClientTransactionItem::PauseActivity { .. }
                        | ClientTransactionItem::StopActivity { .. }
                )
        };
        let withdrawn: Vec<ClientTransactionItem> = self
            .pending_lifecycle_calls
            .iter()
            .filter(|call| is_superseded(call))
            .map(|call| call.item.clone())
            .collect();
        if withdrawn.is_empty() {
            return;
        }
        self.pending_lifecycle_calls
            .retain(|call| !is_superseded(call));
        if withdrawn
            .iter()
            .any(|item| matches!(item, ClientTransactionItem::PauseActivity { .. }))
        {
            self.pause_issued.remove(&token);
        }
        self.log_event(
            "ActivityManagerResult",
            raydo_protocol::LogLevel::Debug,
            format!(
                "tag={tag} token={token:#x} withdrew superseded item(s) {withdrawn:?} \
                 (the result transaction restarts the caller; stock never pauses it)"
            ),
        );
    }

    /// SYSUI4: `ActivityRecord.notifyAppResumed` for the caller.
    ///
    /// The result delivery resumes the caller, so the host's model must say so
    /// before the guest's reports arrive; otherwise the deferred
    /// `activityStopped` that `handleStopActivity` posts
    /// (`PendingTransactionActions.StopInfo`) lands on a `Resumed` record and is
    /// rejected as `illegal transition Stop from Resumed`. AOSP's
    /// `ActivityRecord.activityStopped` answers exactly that case with
    /// "Activity reported stop, but no longer stopping" and ignores it.
    fn notify_caller_resumed(&mut self, caller: u64) {
        let Some(index) = self.activities.iter().position(|a| a.token == caller) else {
            return;
        };
        let previous = self.activities[index].lifecycle;
        if matches!(
            previous,
            ActivityLifecycle::Created
                | ActivityLifecycle::Started
                | ActivityLifecycle::Paused
                | ActivityLifecycle::Stopped
        ) {
            self.activities[index].lifecycle = ActivityLifecycle::Resumed;
            self.activities[index].resumed = true;
            self.log_event(
                "ActivityManagerResult",
                raydo_protocol::LogLevel::Debug,
                format!(
                    "token={caller:#x} notifyAppResumed {previous:?} -> Resumed \
                     (the result transaction resumes the caller)"
                ),
            );
        }
    }

    /// SYSUI3A: name the session's **primary** process (tag 0).
    ///
    /// The launcher starts the primary process, so it is the component that
    /// knows the package (`RAYDO_PROCESS_NAME`); stock AMS's `ProcessRecord`
    /// carries the process name from `startProcessLocked` on, before any attach.
    /// Everything that asks "which package does tag 0 run?" (`Peer::package_of`
    /// -> `pending_launch_for`, `process_list`, `process_has_work`) reads it from
    /// here. A record that already exists keeps its uid/app-thread; only the
    /// name is filled, and never overwritten with a different one.
    ///
    /// Returns whether the name is now the primary process's package.
    pub fn set_primary_package(&mut self, package: &str) -> bool {
        if package.is_empty() {
            return false;
        }
        match self.processes.iter_mut().find(|p| p.tag == 0) {
            Some(record) if !record.package_name.is_empty() => {
                // The record is already named: the name is the record's, and a
                // second, different seed must not contradict it.
                record.package_name == package
            }
            Some(record) => {
                record.package_name = package.to_string();
                self.primary_package = Some(package.to_string());
                true
            }
            // No record yet: `attach_application_for` fills it from
            // `primary_package` when the guest attaches. First seed wins.
            None => {
                if self.primary_package.is_none() {
                    self.primary_package = Some(package.to_string());
                }
                self.primary_package.as_deref() == Some(package)
            }
        }
    }

    /// Name the session's primary `(package, class)` (for tag-0 adoption).
    pub fn set_primary_activity(&mut self, package: &str, class: &str) -> bool {
        let ok = self.set_primary_package(package);
        if self.primary_activity.is_none() && !package.is_empty() && !class.is_empty() {
            self.primary_activity = Some((package.to_string(), class.to_string()));
        }
        ok
    }

    /// The primary package the launcher seeded, if any.
    #[must_use]
    pub fn primary_package(&self) -> Option<&str> {
        self.primary_package.as_deref()
    }

    /// Per-process derived proc state and capability, from the activity and
    /// service facts the host tracks.
    #[must_use]
    pub fn process_proc_state(&self, process: &ProcessRecord) -> (i32, i32) {
        // ProcessStateEnum / UidRecord capability bits.
        const STATE_TOP: i32 = 2;
        const STATE_FOREGROUND_SERVICE: i32 = 4;
        const STATE_SERVICE: i32 = 10;
        const STATE_CACHED_ACTIVITY: i32 = 16;
        const STATE_CACHED_EMPTY: i32 = 19;
        const CAP_ALL: i32 = 0x7f;
        const CAP_NETWORK: i32 = (1 << 3) | (1 << 5);
        const CAP_LOCATION: i32 = 1 << 0;
        const CAP_CAMERA: i32 = 1 << 1;
        const CAP_MICROPHONE: i32 = 1 << 2;
        const FGS_LOCATION: i32 = 1 << 3;
        const FGS_CAMERA: i32 = 1 << 6;
        const FGS_MICROPHONE: i32 = 1 << 7;
        let tag = process.tag;
        let top = self.process_live_activities(tag).any(|activity| {
            matches!(
                activity.lifecycle,
                ActivityLifecycle::Started | ActivityLifecycle::Resumed
            )
        });
        let has_activity = self.process_live_activities(tag).next().is_some();
        let mut foreground_service = false;
        let mut capability = 0;
        if self.ams.host_services.enabled {
            for record in self.ams.host_services.starts.records() {
                if record.package != process.package_name || !record.foreground.active {
                    continue;
                }
                foreground_service = true;
                let service_type = record.foreground.service_type;
                if service_type & FGS_LOCATION != 0 {
                    capability |= CAP_LOCATION;
                }
                if service_type & FGS_CAMERA != 0 {
                    capability |= CAP_CAMERA;
                }
                if service_type & FGS_MICROPHONE != 0 {
                    capability |= CAP_MICROPHONE;
                }
            }
        }
        let state = if top {
            STATE_TOP
        } else if foreground_service {
            STATE_FOREGROUND_SERVICE
        } else if self.ams.service_work_for_package(&process.package_name) {
            STATE_SERVICE
        } else if has_activity {
            STATE_CACHED_ACTIVITY
        } else {
            STATE_CACHED_EMPTY
        };
        let capability = match state {
            STATE_TOP => CAP_ALL | capability,
            STATE_FOREGROUND_SERVICE => CAP_NETWORK | capability,
            _ => 0,
        };
        (state, capability)
    }

    /// The current process state and capability of each running uid.
    ///
    /// Raydo has no OOM adjuster, so the state follows the same facts
    /// `running_app_process_info` uses: visible activity (`TOP`), active
    /// foreground service (`FOREGROUND_SERVICE`), started or bound service
    /// (`SERVICE`), stopped activity (`CACHED_ACTIVITY`), or `CACHED_EMPTY`.
    /// Bindings from a top process make the service `BOUND_TOP`, propagate
    /// `BFSL`, and pass the client capability for `BIND_INCLUDE_CAPABILITIES`,
    /// using the AOSP default capability for each process state.
    #[must_use]
    pub fn uid_snapshot_entries(&self) -> Vec<(i32, i32, i32)> {
        const STATE_TOP: i32 = 2;
        const STATE_BOUND_TOP: i32 = 3;
        const STATE_FOREGROUND_SERVICE: i32 = 4;
        const STATE_BOUND_FGS: i32 = 5;
        const CAP_BFSL: i32 = 1 << 4;
        const CAP_NETWORK: i32 = (1 << 3) | (1 << 5);
        const CAP_ALL: i32 = 0x7f;
        fn default_capability(state: i32, type_caps: i32) -> i32 {
            match state {
                STATE_TOP => CAP_ALL | type_caps,
                STATE_BOUND_TOP => CAP_BFSL | CAP_NETWORK,
                STATE_FOREGROUND_SERVICE => CAP_NETWORK | type_caps,
                STATE_BOUND_FGS => CAP_NETWORK,
                _ => 0,
            }
        }
        let mut tags: Vec<u32> = Vec::new();
        let mut states: Vec<i32> = Vec::new();
        let mut type_caps: Vec<i32> = Vec::new();
        let mut propagated: Vec<i32> = Vec::new();
        for process in &self.processes {
            if process.uid < 0 {
                continue;
            }
            let (state, capability) = self.process_proc_state(process);
            let extra = if state == STATE_FOREGROUND_SERVICE {
                capability & !CAP_NETWORK
            } else {
                0
            };
            tags.push(process.tag);
            states.push(state);
            type_caps.push(extra);
            propagated.push(0);
        }
        let effective = |state: i32, extra: i32, prop: i32| -> i32 {
            let mut capability = default_capability(state, extra) | prop;
            if state > STATE_BOUND_FGS {
                capability &= !CAP_BFSL;
            }
            capability
        };
        if self.ams.host_services.enabled && !tags.is_empty() {
            for _ in 0..3 {
                let mut changed = false;
                for bound in &self.ams.host_services.services {
                    for (target, process) in self.processes.iter().enumerate() {
                        if process.uid < 0 || target >= tags.len() {
                            continue;
                        }
                        let owns = match bound.owner_tag {
                            Some(owner) => owner == process.tag,
                            None => {
                                bound.package == process.package_name
                                    && bound.process_name == process.process_name
                            }
                        };
                        if !owns {
                            continue;
                        }
                        for connection in &bound.connections {
                            let client_tag = process_tag_of(connection.binder);
                            if client_tag == process.tag {
                                continue;
                            }
                            let Some(client) = tags.iter().position(|tag| *tag == client_tag)
                            else {
                                continue;
                            };
                            let client_state = states[client];
                            let client_cap =
                                effective(client_state, type_caps[client], propagated[client]);
                            let mut prop = 0;
                            if client_state < STATE_FOREGROUND_SERVICE {
                                prop |= CAP_BFSL;
                            } else if client_cap & CAP_BFSL != 0 {
                                prop |= CAP_BFSL;
                            }
                            if !connection.waive_priority && connection.include_capabilities {
                                prop |= client_cap;
                            }
                            let new_prop = propagated[target] | prop;
                            if new_prop != propagated[target] {
                                propagated[target] = new_prop;
                                changed = true;
                            }
                            if connection.waive_priority {
                                continue;
                            }
                            let candidate = if client_state <= STATE_BOUND_TOP {
                                STATE_BOUND_TOP
                            } else if client_state <= STATE_BOUND_FGS {
                                STATE_BOUND_FGS
                            } else {
                                states[target]
                            };
                            if candidate < states[target] {
                                states[target] = candidate;
                                changed = true;
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        let mut by_uid: std::collections::BTreeMap<i32, (i32, i32)> =
            std::collections::BTreeMap::new();
        for (index, process) in self.processes.iter().enumerate() {
            if process.uid < 0 || index >= tags.len() {
                continue;
            }
            let capability =
                effective(states[index], type_caps[index], propagated[index]);
            let entry = by_uid
                .entry(process.uid)
                .or_insert((states[index], capability));
            if states[index] < entry.0 {
                entry.0 = states[index];
            }
            entry.1 |= capability;
        }
        by_uid
            .into_iter()
            .map(|(uid, (state, capability))| (uid, state, capability))
            .collect()
    }

    fn uid_observer_watches(registration: &UidObserverRegistration, uid: i32) -> bool {
        registration
            .uids
            .as_ref()
            .map_or(true, |uids| uids.contains(&uid))
    }

    fn push_uid_observer_call(
        &mut self,
        observer: u64,
        code: u32,
        method: &'static str,
        values: &[Value],
    ) {
        let mut data = raydo_parcel::Parcel::new();
        if data.write_interface_token("android.app.IUidObserver").is_err() {
            return;
        }
        for value in values {
            match value {
                Value::Int(v) => data.write_int32(*v),
                Value::Long(v) => data.write_int64(*v),
                Value::Bool(v) => data.write_int32(i32::from(*v)),
                _ => return,
            }
        }
        self.pending_uid_deliveries.push(crate::host::PendingDelivery {
            target: raydo_parcel::BinderId(observer),
            interface: "android.app.IUidObserver".to_string(),
            code,
            method: method.to_string(),
            data,
        });
    }

    fn append_uid_event(
        &mut self,
        uid: i32,
        change: i32,
        proc_state: i32,
        capability: i32,
        seq: i64,
    ) {
        let id = self.uid_event_next_id;
        self.uid_event_next_id = id.wrapping_add(1);
        self.uid_event_log.push(UidChangeEvent {
            id,
            uid,
            change,
            proc_state,
            capability,
            seq,
        });
        if self.uid_event_log.len() > 8192 {
            self.uid_event_log.drain(..4096);
        }
        self.dispatch_uid_event(uid, change, proc_state, capability, seq);
    }

    /// Deliver one change record to every registered `IUidObserver` in AOSP
    /// order, honoring each registration's mask, cutpoint and uid filter.
    fn dispatch_uid_event(
        &mut self,
        uid: i32,
        change: i32,
        proc_state: i32,
        capability: i32,
        seq: i64,
    ) {
        if self.uid_observers.is_empty() {
            return;
        }
        let mut observers = std::mem::take(&mut self.uid_observers);
        for registration in &mut observers {
            if !Self::uid_observer_watches(registration, uid) {
                continue;
            }
            if change == UID_CHANGE_PROCSTATE && registration.which & 1 == 0 {
                continue;
            }
            if change & UID_CHANGE_IDLE != 0 {
                if registration.which & (1 << 2) != 0 {
                    self.push_uid_observer_call(
                        registration.observer,
                        3,
                        "onUidIdle",
                        &[Value::Int(uid), Value::Bool(false)],
                    );
                }
            } else if change & UID_CHANGE_ACTIVE != 0 && registration.which & (1 << 3) != 0 {
                self.push_uid_observer_call(
                    registration.observer,
                    2,
                    "onUidActive",
                    &[Value::Int(uid)],
                );
            }
            if registration.which & (1 << 4) != 0 {
                if change & UID_CHANGE_CACHED != 0 {
                    self.push_uid_observer_call(
                        registration.observer,
                        6,
                        "onUidCachedChanged",
                        &[Value::Int(uid), Value::Bool(true)],
                    );
                } else if change & UID_CHANGE_UNCACHED != 0 {
                    self.push_uid_observer_call(
                        registration.observer,
                        6,
                        "onUidCachedChanged",
                        &[Value::Int(uid), Value::Bool(false)],
                    );
                }
            }
            if change & UID_CHANGE_GONE != 0 {
                if registration.which & 2 != 0 {
                    self.push_uid_observer_call(
                        registration.observer,
                        1,
                        "onUidGone",
                        &[Value::Int(uid), Value::Bool(false)],
                    );
                }
                registration.last_proc_states.remove(&uid);
            } else {
                let mut report = registration.which & 1 != 0;
                if report && registration.cutpoint >= 0 {
                    match registration.last_proc_states.get(&uid).copied() {
                        Some(last) => {
                            let last_above = last <= registration.cutpoint;
                            let new_above = proc_state <= registration.cutpoint;
                            report = last_above != new_above;
                        }
                        None => report = proc_state != UID_STATE_NONEXISTENT,
                    }
                }
                if registration.which & (1 << 5) != 0
                    && change & UID_CHANGE_CAPABILITY != 0
                {
                    report = true;
                }
                if report {
                    if registration.cutpoint >= 0 {
                        registration.last_proc_states.insert(uid, proc_state);
                    }
                    self.push_uid_observer_call(
                        registration.observer,
                        4,
                        "onUidStateChanged",
                        &[
                            Value::Int(uid),
                            Value::Int(proc_state),
                            Value::Long(seq),
                            Value::Int(capability),
                        ],
                    );
                }
            }
        }
        self.uid_observers = observers;
    }

    /// Register one uid observer. AOSP sends no initial snapshot.
    pub fn register_uid_observer(
        &mut self,
        observer: u64,
        which: i32,
        cutpoint: i32,
        uids: Option<Vec<i32>>,
    ) {
        self.uid_observers
            .retain(|registration| registration.observer != observer);
        self.uid_observers.push(UidObserverRegistration {
            observer,
            which,
            cutpoint,
            uids,
            last_proc_states: std::collections::BTreeMap::new(),
        });
    }

    pub fn unregister_uid_observer(&mut self, observer: u64) {
        self.uid_observers
            .retain(|registration| registration.observer != observer);
    }

    pub fn add_uid_to_observer(&mut self, token: u64, uid: i32) {
        for registration in &mut self.uid_observers {
            if registration.observer == token {
                if let Some(uids) = &mut registration.uids {
                    if !uids.contains(&uid) {
                        uids.push(uid);
                    }
                }
                break;
            }
        }
    }

    pub fn remove_uid_from_observer(&mut self, token: u64, uid: i32) {
        for registration in &mut self.uid_observers {
            if registration.observer == token {
                if let Some(uids) = &mut registration.uids {
                    uids.retain(|watched| *watched != uid);
                }
                break;
            }
        }
    }

    /// Reconcile the tracked `UidRecord`s with the live process facts and
    /// produce AOSP change records for every transition.
    pub fn refresh_uid_observers(&mut self) {
        let snapshot: std::collections::BTreeMap<i32, (i32, i32)> = self
            .uid_snapshot_entries()
            .into_iter()
            .map(|(uid, state, capability)| (uid, (state, capability)))
            .collect();
        let live_uids: std::collections::BTreeSet<i32> = snapshot.keys().copied().collect();
        // AOSP keeps a uid whose foreground service start is still required
        // or that is on a device-idle allowlist from going idle while it is
        // background.
        let now = std::time::Instant::now();
        let allowlisted: std::collections::BTreeSet<i32> = self
            .processes
            .iter()
            .filter(|process| {
                process.uid >= 0
                    && (self.ams.package_on_device_idle_allowlist(&process.package_name, now)
                        || self.ams.host_services.starts.records().iter().any(|record| {
                            record.start_requested
                                && record.foreground.required
                                && (record.package == process.package_name
                                    || record.process_name == process.process_name)
                        }))
            })
            .map(|process| process.uid)
            .collect();
        for (&uid, &(proc_state, capability)) in &snapshot {
            let record = self
                .uid_records
                .entry(uid)
                .or_insert_with(UidRecordState::new);
            let mut change = 0;
            let is_background =
                proc_state >= UID_STATE_TRANSIENT_BACKGROUND && !allowlisted.contains(&uid);
            if is_background {
                if record.idle && !record.set_idle {
                    change |= UID_CHANGE_IDLE;
                }
            } else if record.idle {
                change |= UID_CHANGE_ACTIVE;
                record.idle = false;
            }
            let was_cached = record.set_proc_state > UID_STATE_RECEIVER;
            let is_cached = proc_state > UID_STATE_RECEIVER;
            if was_cached != is_cached || record.set_proc_state == UID_STATE_NONEXISTENT {
                change |= if is_cached {
                    UID_CHANGE_CACHED
                } else {
                    UID_CHANGE_UNCACHED
                };
            }
            if record.set_capability != capability {
                change |= UID_CHANGE_CAPABILITY;
            }
            if record.set_proc_state != proc_state {
                change |= UID_CHANGE_PROCSTATE;
                record.proc_state_seq = record.proc_state_seq.wrapping_add(1);
            }
            record.set_proc_state = proc_state;
            record.set_capability = capability;
            record.set_idle = record.idle;
            let seq = record.proc_state_seq;
            if change != 0 {
                self.append_uid_event(uid, change, proc_state, capability, seq);
            }
        }
        let gone: Vec<i32> = self
            .uid_records
            .keys()
            .filter(|uid| !live_uids.contains(*uid))
            .copied()
            .collect();
        for uid in gone {
            if let Some(record) = self.uid_records.remove(&uid) {
                self.append_uid_event(
                    uid,
                    UID_CHANGE_GONE | UID_CHANGE_PROCSTATE,
                    record.set_proc_state,
                    record.set_capability,
                    record.proc_state_seq,
                );
            }
        }
    }

    /// Raw change events after `since`, plus the latest event id. The first
    /// call with `None` returns no events so a watcher never sees a snapshot.
    #[must_use]
    pub fn uid_events_since(&self, since: Option<u64>) -> (u64, Vec<UidChangeEvent>) {
        let cursor = self.uid_event_next_id.saturating_sub(1);
        let events = match since {
            Some(since) => self
                .uid_event_log
                .iter()
                .filter(|event| event.id > since)
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        (cursor, events)
    }

    /// Stop all started services hosted by processes of `uid`.
    pub fn stop_uid_services_in_background(&mut self, uid: i32) {
        let packages: Vec<String> = self
            .processes
            .iter()
            .filter(|process| process.uid == uid && !process.package_name.is_empty())
            .map(|process| process.package_name.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        self.ams.stop_started_services_for_packages(&packages);
    }

    fn emit_uid_idle_and_state(&mut self, uid: i32, proc_state: i32, capability: i32, seq: i64) {
        if let Some(record) = self.uid_records.get_mut(&uid) {
            record.idle = true;
            record.set_idle = true;
        }
        self.append_uid_event(
            uid,
            UID_CHANGE_IDLE | UID_CHANGE_PROCSTATE,
            proc_state,
            capability,
            seq,
        );
    }

    /// `ActivityManagerService.runInBackgroundDisabled`: a `RUN_IN_BACKGROUND`
    /// deny stops an already-idle running uid or reports an absent uid idle.
    pub fn run_in_background_disabled(&mut self, uid: i32) {
        self.refresh_uid_observers();
        if let Some(record) = self.uid_records.get(&uid).cloned() {
            if record.idle {
                self.stop_uid_services_in_background(uid);
                self.emit_uid_idle_and_state(
                    uid,
                    record.set_proc_state,
                    record.set_capability,
                    record.proc_state_seq,
                );
                self.refresh_uid_observers();
            }
        } else {
            self.stop_uid_services_in_background(uid);
            self.append_uid_event(
                uid,
                UID_CHANGE_IDLE | UID_CHANGE_PROCSTATE,
                UID_STATE_NONEXISTENT,
                0,
                0,
            );
        }
    }

    /// `ActivityManagerService.makePackageIdle`: mark the package's live uids
    /// idle and stop their started services.
    pub fn make_package_idle(&mut self, package: &str, user_id: i32) -> Result<()> {
        self.refresh_uid_observers();
        let mut uids: Vec<i32> = self
            .processes
            .iter()
            .filter(|process| {
                process.package_name == package
                    && (user_id < 0 || process.uid.div_euclid(100_000) == user_id)
            })
            .map(|process| process.uid)
            .collect();
        uids.sort_unstable();
        uids.dedup();
        for uid in uids {
            let Some(record) = self.uid_records.get(&uid).cloned() else {
                continue;
            };
            let allowlisted = self
                .processes
                .iter()
                .any(|process| {
                    process.uid == uid
                        && self
                            .ams
                            .package_on_device_idle_allowlist(
                                &process.package_name,
                                std::time::Instant::now(),
                            )
                });
            if !allowlisted {
                self.stop_uid_services_in_background(uid);
            }
            self.emit_uid_idle_and_state(
                uid,
                record.set_proc_state,
                record.set_capability,
                record.proc_state_seq,
            );
        }
        self.refresh_uid_observers();
        Ok(())
    }

    /// A foreground-process snapshot for `am observe-foreground-process`:
    /// `(pid, uid, proc_state, top)` for each live process with a pid.
    #[must_use]
    pub fn foreground_process_snapshot(&self) -> Vec<(i32, i32, i32, bool)> {
        let top_tag = self.top_process_tag();
        let mut out: Vec<(i32, i32, i32, bool)> = self
            .processes
            .iter()
            .filter(|process| process.pid > 0 && process.uid >= 0)
            .map(|process| {
                let (state, _) = self.process_proc_state(process);
                (
                    process.pid,
                    process.uid,
                    state,
                    top_tag == Some(process.tag),
                )
            })
            .collect();
        out.sort_by_key(|entry| entry.0);
        out
    }

    /// Effective app-op mode for `(uid, package, code)` from the session's
    /// shared `AppOpsState` and permission table.
    #[must_use]
    pub fn app_op_mode_for_uid(&self, code: i32, uid: i32, package: &str) -> i32 {
        let store = self
            .runtime_permissions
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let state = self.ams.appops.as_ref().map(|state| {
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        match state {
            Some(state) => crate::declared::app_op_mode(
                &state,
                code,
                uid,
                package,
                store.as_deref(),
            ),
            None => {
                let empty = crate::declared::AppOpsState::new();
                crate::declared::app_op_mode(&empty, code, uid, package, store.as_deref())
            }
        }
    }

    /// Enforce `INTERACT_ACROSS_USERS_FULL` when `target_uid` belongs to a
    /// different Android user than `calling_uid`.
    pub fn check_uid_cross_user(
        &self,
        operation: &str,
        target_uid: i32,
        calling_uid: i32,
    ) -> Result<()> {
        if target_uid >= 0
            && target_uid.div_euclid(100_000) != calling_uid.div_euclid(100_000)
            && self.check_permission_for_uid(
                "android.permission.INTERACT_ACROSS_USERS_FULL",
                calling_uid,
            ) != 0
        {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "Permission Denial: {operation} from pid={} uid={calling_uid} requires android.permission.INTERACT_ACROSS_USERS_FULL",
                    raydo_parcel::calling_pid()
                ),
            ));
        }
        Ok(())
    }

    /// `ActivityManagerService.isUidActive`: a live uid whose last reported
    /// idle state is false.
    #[must_use]
    pub fn is_uid_active(&self, uid: i32) -> bool {
        self.uid_records.get(&uid).is_some_and(|record| !record.set_idle)
    }

    /// `ActivityManagerService.getUidProcessState`.
    #[must_use]
    pub fn uid_process_state(&self, uid: i32) -> i32 {
        self.uid_snapshot_entries()
            .iter()
            .find(|&&(entry_uid, _, _)| entry_uid == uid)
            .map_or(UID_STATE_NONEXISTENT, |&(_, state, _)| state)
    }

    /// `ActivityManagerService.getUidProcessCapabilities`.
    #[must_use]
    pub fn uid_process_capabilities(&self, uid: i32) -> i32 {
        self.uid_snapshot_entries()
            .iter()
            .find(|&&(entry_uid, _, _)| entry_uid == uid)
            .map_or(0, |&(_, _, capability)| capability)
    }

    /// `ActivityManagerService.getPackageProcessState`: the lowest proc state
    /// among live processes that host `package`.
    #[must_use]
    pub fn package_process_state(&self, package: &str) -> i32 {
        self.processes
            .iter()
            .filter(|process| {
                process.package_name == package || process.process_name == package
            })
            .map(|process| self.process_proc_state(process).0)
            .min()
            .unwrap_or(UID_STATE_NONEXISTENT)
    }

    /// `checkPermission`: the shared runtime table first, then install-time.
    /// `IActivityManager.checkPermission`'s answer for one **uid**
    /// (BINDERPID): AOSP asks the permission state for the calling uid, so two
    /// apps in one session with different uids get different answers.
    ///
    /// A uid the published table cannot resolve (and a caller that passed no
    /// uid, `-1`) keeps the package-level answer below — the single-package
    /// policy this state has always had — rather than reporting a grant or a
    /// denial for a process nobody named.
    #[must_use]
    pub fn check_permission_for_uid(&self, permission: &str, uid: i32) -> i32 {
        if uid >= 0 {
            if let Some(store) = self.runtime_permissions.as_ref() {
                let store = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !store.uid_grants.is_empty() {
                    return store.check_uid_permission(uid as u32, permission);
                }
                if store.entry(permission).is_some() {
                    return store.check(permission);
                }
            }
        }
        self.check_permission(permission)
    }

    pub fn check_permission(&self, permission: &str) -> i32 {
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.entry(permission).is_some() {
                return store.check(permission);
            }
        }
        if self.granted_permissions.iter().any(|p| p == permission) {
            0
        } else {
            -1
        }
    }

    /// ROT8b: does the host ATMS prove the task is finished?
    ///
    /// True only when no activity record is live (every record is finished or
    /// `Destroyed`), no `startActivity` is pending (AMS
    /// `pending_launches` is empty: a `finish()` + `startActivity(Home)` leaves
    /// Home's launch queued here until the guest materialises it), and no
    /// record is unnamed (a record with no class cannot be judged, so the
    /// answer fails closed). The guest's own process state alone is never
    /// enough: it cannot see a launch the host has accepted but not yet run.
    #[must_use]
    pub fn task_finished_proof(&self) -> bool {
        if !self.ams.pending_launches.is_empty() {
            return false;
        }
        self.activities
            .iter()
            .all(|a| {
                // `finished` (the framework's finishActivity) or a reported
                // destroy ends a record; anything else, including a record that
                // never left `Uncreated`, is treated as live (fail closed).
                !a.activity.is_empty()
                    && (a.finished || a.lifecycle == ActivityLifecycle::Destroyed)
            })
    }

    /// The lifecycle state of an activity.
    #[must_use]
    pub fn lifecycle_of(&self, token: u64) -> Option<ActivityLifecycle> {
        self.activities
            .iter()
            .find(|a| a.token == token)
            .map(|a| a.lifecycle)
    }
    pub fn app_task_ids(&self, package: &str) -> Vec<i32> {
        self.app_task_ids_for(package, raydo_parcel::calling_uid())
    }

    /// `RecentTasks.getAppTasksList(uid, package)`: the caller's tasks whose
    /// base package matches `package`, front to back.
    pub fn app_task_ids_for(&self, package: &str, calling_uid: u32) -> Vec<i32> {
        if package.is_empty() {
            return Vec::new();
        }
        let allowed_by_uid = calling_uid == 0
            || calling_uid == crate::permissions::SYSTEM_UID
            || self.ams.package_matches_uid(package, calling_uid)
            || self
                .processes
                .iter()
                .any(|p| p.package_name == package && p.uid as u32 == calling_uid);
        if !allowed_by_uid {
            return Vec::new();
        }
        let mut ids = Vec::new();
        for task_id in self.ams.ordered_recent_task_ids() {
            let Some(task) = self.ams.task_by_id(task_id) else {
                continue;
            };
            let base_package = task
                .base_intent
                .as_ref()
                .and_then(|intent| intent.component.as_ref().map(|(package, _)| package.as_str()))
                .or_else(|| task.root.as_ref().map(|root| root.package.as_str()));
            let matches = base_package == Some(package)
                || task
                    .activities
                    .iter()
                    .any(|token| self.activity_package(*token).as_deref() == Some(package));
            if matches && !ids.contains(&task.id) {
                ids.push(task.id);
            }
        }
        for activity in &self.activities {
            if !activity.finished
                && activity.token != FIXTURE_ACTIVITY_TOKEN
                && self.activity_package(activity.token).as_deref() == Some(package)
                && !ids.contains(&activity.task_id)
            {
                ids.push(activity.task_id);
            }
        }
        ids
    }

    /// Resolve `IActivityClientController.getCallingPackage(IBinder token)`.
    ///
    /// Mirrors AOSP `ActivityClientController.getCallingPackage`: checks that
    /// `token` refers to a live activity owned by the caller (when a non-zero
    /// caller identity is active), follows `result_to` to the live calling
    /// activity, and returns that caller's package name. Never substitutes the
    /// callee or any supplied package.
    #[must_use]
    pub fn calling_package(&self, token: u64, caller_uid: u32, caller_pid: i32) -> Option<String> {
        if token == 0 || !self.token_accessible(token, caller_uid, caller_pid) {
            return None;
        }
        let record = self.activities.iter().find(|a| a.token == token)?;
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return None;
        }
        let result_to = record.result_to;
        if result_to == 0 || result_to == token {
            return None;
        }
        let caller = self.activities.iter().find(|a| a.token == result_to)?;
        if caller.finished || caller.lifecycle == ActivityLifecycle::Destroyed {
            return None;
        }
        self.activity_package(result_to)
            .filter(|package| !package.is_empty())
    }

    /// The calling activity `(package, class)` for `IActivityClientController.getCallingActivity`.
    #[must_use]
    pub fn calling_activity(
        &self,
        token: u64,
        caller_uid: u32,
        caller_pid: i32,
    ) -> Option<(String, String)> {
        if token == 0 || !self.token_accessible(token, caller_uid, caller_pid) {
            return None;
        }
        let record = self.activities.iter().find(|a| a.token == token)?;
        if record.finished || record.lifecycle == ActivityLifecycle::Destroyed {
            return None;
        }
        let result_to = record.result_to;
        if result_to == 0 || result_to == token {
            return None;
        }
        let caller = self.activities.iter().find(|a| a.token == result_to)?;
        if caller.finished || caller.lifecycle == ActivityLifecycle::Destroyed {
            return None;
        }
        let package = self
            .activity_package(result_to)
            .filter(|package| !package.is_empty())?;
        Some((package, caller.activity.clone()))
    }

    fn token_accessible(&self, token: u64, caller_uid: u32, caller_pid: i32) -> bool {
        if caller_uid == 0
            || caller_uid == raydo_parcel::UNAUTHENTICATED_UID
            || caller_pid <= 0
        {
            return false;
        }
        let owner_tag = process_tag_of(token);
        let Some(owner) = self.processes.iter().find(|p| p.tag == owner_tag) else {
            return false;
        };
        if owner.uid <= 0 || owner.pid <= 0 {
            return false;
        }
        owner.uid as u32 == caller_uid && owner.pid == caller_pid
    }

    fn activity_package(&self, token: u64) -> Option<String> {
        if let Some(entry) = self.ams.activities.iter().rev().find(|a| a.token == token) {
            if !entry.package.is_empty() {
                return Some(entry.package.clone());
            }
        }
        if let Some(activity) = self.activities.iter().find(|a| a.token == token) {
            if let Some(process) = self
                .processes
                .iter()
                .find(|p| p.tag == process_tag_of(token) && !p.package_name.is_empty())
            {
                return Some(process.package_name.clone());
            }
            if process_tag_of(token) == PRIMARY_PROCESS_TAG {
                if let Some(package) = &self.primary_package {
                    return Some(package.clone());
                }
            }
            if activity.activity.is_empty() {
                return None;
            }
        }
        None
    }

    fn activity_component(&self, token: u64) -> Option<(String, String)> {
        if let Some(entry) = self.ams.activities.iter().rev().find(|a| a.token == token) {
            if !entry.package.is_empty() {
                return Some((entry.package.clone(), entry.class.clone()));
            }
        }
        let activity = self.activities.iter().find(|a| a.token == token)?;
        let package = self.activity_package(token)?;
        Some((package, activity.activity.clone()))
    }

    fn task_tokens(&self, task_id: i32) -> Vec<u64> {
        if let Some(task) = self.ams.tasks.iter().find(|t| t.id == task_id) {
            if !task.activities.is_empty() {
                return task.activities.clone();
            }
        }
        self.activities
            .iter()
            .filter(|a| a.task_id == task_id && !a.finished)
            .map(|a| a.token)
            .collect()
    }

    /// Remove a task and queue lifecycle items in stock `Task.removeActivities`
    /// order.
    ///
    /// AOSP walks the removed task from the bottom up: non-resumed activities
    /// below the top get `destroyIfPossible` immediately (bottom-up), while a
    /// resumed foreground top goes through `finishIfPossible`: it pauses, the
    /// next surviving task's top resumes, and the top is destroyed afterwards.
    /// Removing a background task does not pause or resume anything.
    pub fn remove_task(&mut self, task_id: i32) -> bool {
        let exists = self.ams.tasks.iter().any(|t| t.id == task_id)
            || self.ams.retained_tasks.iter().any(|t| t.id == task_id)
            || self
                .activities
                .iter()
                .any(|a| a.task_id == task_id && !a.finished);
        if !exists {
            return false;
        }
        let mut tokens = self.task_tokens(task_id);
        for activity in &self.activities {
            if activity.task_id == task_id
                && !activity.finished
                && activity.lifecycle != ActivityLifecycle::Destroyed
                && !tokens.contains(&activity.token)
            {
                tokens.push(activity.token);
            }
        }
        let removed_tokens: Vec<u64> = self
            .activities
            .iter()
            .filter(|a| a.task_id == task_id)
            .map(|a| a.token)
            .collect();
        let live: Vec<u64> = tokens
            .into_iter()
            .filter(|token| {
                self.activities.iter().any(|a| {
                    a.token == *token
                        && !a.finished
                        && a.lifecycle != ActivityLifecycle::Destroyed
                })
            })
            .collect();
        let foreground_top = self
            .tops
            .values()
            .copied()
            .find(|token| removed_tokens.contains(token) && live.contains(token));
        self.ams.tasks.retain(|t| t.id != task_id);
        self.ams.retained_tasks.retain(|t| t.id != task_id);
        self.ams.forget_task_recency(task_id);
        self.ams.activities.retain(|a| a.task_id != task_id);
        for activity in self
            .activities
            .iter_mut()
            .filter(|a| a.task_id == task_id)
        {
            activity.finished = true;
        }
        let live_callers: Vec<u64> = self
            .activities
            .iter()
            .filter(|a| !a.finished && a.lifecycle != ActivityLifecycle::Destroyed)
            .map(|a| a.token)
            .collect();
        let mut cross_task_results = Vec::new();
        for activity in &mut self.activities {
            if activity.result_to == 0 {
                continue;
            }
            if removed_tokens.contains(&activity.result_to)
                || !live_callers.contains(&activity.result_to)
            {
                activity.result_to = 0;
            } else if activity.task_id == task_id
                && activity.result_to != activity.token
                && activity.request_code >= 0
                && live.contains(&activity.token)
            {
                activity.result_code = 0;
                activity.result_data = None;
                cross_task_results.push((activity.token, activity.result_to));
            }
        }
        self.tops
            .retain(|_, token| !removed_tokens.contains(token));
        if self
            .previous_top
            .is_some_and(|(_, token)| removed_tokens.contains(&token))
        {
            self.previous_top = None;
        }
        let next = self
            .ams
            .tasks
            .iter()
            .rev()
            .find_map(|task| {
                task.activities
                    .iter()
                    .rev()
                    .copied()
                    .find(|token| {
                        !removed_tokens.contains(token)
                            && self.activities.iter().any(|a| {
                                a.token == *token
                                    && !a.finished
                                    && a.lifecycle != ActivityLifecycle::Destroyed
                            })
                    })
            })
            .or_else(|| {
                self.previous_top
                    .filter(|(_, token)| {
                        !removed_tokens.contains(token)
                            && self.activities.iter().any(|a| {
                                a.token == *token
                                    && !a.finished
                                    && a.lifecycle != ActivityLifecycle::Destroyed
                            })
                    })
                    .map(|(_, token)| token)
            });
        for token in live
            .iter()
            .filter(|token| Some(**token) != foreground_top)
        {
            let tag = process_tag_of(*token);
            self.mark_process_active(tag);
            self.queue_lifecycle(
                tag,
                *token,
                ClientTransactionItem::DestroyActivity { finished: true },
            );
        }
        if let Some(top) = foreground_top {
            let top_resumed = self
                .activities
                .iter()
                .find(|a| a.token == top)
                .is_some_and(|a| {
                    a.resumed || matches!(a.lifecycle, ActivityLifecycle::Resumed)
                });
            if top_resumed {
                self.queue_lifecycle(
                    process_tag_of(top),
                    top,
                    ClientTransactionItem::PauseActivity {
                        finished: true,
                        user_leaving: false,
                        auto_entering_pip: false,
                    },
                );
            }
            if let Some(next) = next {
                let next_tag = process_tag_of(next);
                let next_attached = self
                    .processes
                    .iter()
                    .any(|p| p.tag == next_tag && p.attached);
                let folded = if next_attached {
                    cross_task_results
                        .iter()
                        .position(|(_, caller)| *caller == next)
                } else {
                    None
                };
                if let Some(position) = folded {
                    let (token, _) = cross_task_results.remove(position);
                    self.deliver_result(token);
                } else {
                    self.withdraw_pending_pause_stop(next_tag, next);
                    self.queue_lifecycle(next_tag, next, ClientTransactionItem::ResumeActivity);
                    self.tops.insert(next_tag, next);
                    self.publish_top(next_tag);
                    self.publish_top_activity_to_wms(next);
                    self.mark_process_active(next_tag);
                }
            }
            let top_tag = process_tag_of(top);
            self.mark_process_active(top_tag);
            self.queue_lifecycle(
                top_tag,
                top,
                ClientTransactionItem::DestroyActivity { finished: true },
            );
        }
        for (token, _) in cross_task_results {
            if let Some(record) = self.activities.iter_mut().find(|a| a.token == token) {
                record.result_to = 0;
            }
        }
        true
    }

    /// The 45 `TaskInfo` fields shared by `RecentTaskInfo` (after its 6 own
    /// fields) and `RunningTaskInfo` (after its deprecated `id`).
    fn task_info_values(&self, task_id: i32) -> Option<Vec<Value>> {
        let task = self.ams.task_by_id(task_id);
        let tokens = self.task_tokens(task_id);
        let has_task = !tokens.is_empty()
            || task.is_some()
            || self
                .activities
                .iter()
                .any(|a| a.task_id == task_id && !a.finished);
        if !has_task {
            return None;
        }
        let component_value = |component: &Option<(String, String)>| match component {
            Some((package, class)) => Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.clone())),
                    Value::Str(Some(class.clone())),
                ],
            ),
            None => Parcelable::Null,
        };
        let task_root = task
            .and_then(|t| t.root.as_ref())
            .map(|root| (root.package.clone(), root.class.clone()));
        let root = tokens
            .first()
            .and_then(|token| self.activity_component(*token))
            .or(task_root);
        let top = tokens
            .last()
            .and_then(|token| self.activity_component(*token))
            .or_else(|| (!tokens.is_empty()).then(|| root.clone()).flatten());
        let base_component = component_value(&root);
        let top_component = component_value(&top);
        let base_intent = task
            .and_then(|t| t.base_intent.clone())
            .or_else(|| root.as_ref().map(|(package, class)| crate::ams::IntentFacts::explicit(package, class)))
            .unwrap_or_default()
            .to_parcelable();
        let live: Vec<&ActivityRecord> = self
            .activities
            .iter()
            .filter(|a| a.task_id == task_id && !a.finished)
            .collect();
        let num_activities = if live.is_empty() {
            tokens.len() as i32
        } else {
            live.len() as i32
        };
        let is_running = !live.is_empty();
        let is_focused = live.iter().any(|a| a.resumed);
        let display_id = live
            .first()
            .map(|a| a.display_id)
            .or_else(|| {
                self.activities
                    .iter()
                    .find(|a| a.task_id == task_id)
                    .map(|a| a.display_id)
            })
            .unwrap_or(0);
        let last_active = crate::intents::now_ms() as i64;
        let configuration = crate::client_transaction::process_configuration();
        Some(vec![
            Value::Int(0),
            Value::Int(task_id),
            Value::Int(display_id),
            Value::Bool(is_running),
            Value::Parcelable(base_intent),
            Value::Parcelable(base_component.clone()),
            Value::Parcelable(top_component),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(base_component),
            Value::Int(num_activities),
            Value::Long(last_active),
            Value::Parcelable(
                self.task_descriptions
                    .get(&task_id)
                    .cloned()
                    .unwrap_or(Parcelable::Null),
            ),
            Value::Bool(true),
            Value::Int(2),
            Value::Parcelable(configuration),
            Value::Binder(None),
            Value::Int(1),
            Value::Parcelable(Parcelable::Null),
            Value::Bool(false),
            Value::Int(-1),
            Value::Int(-1),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
            Value::Bool(true),
            Value::Int(-1),
            Value::Int(-1),
            Value::Int(0),
            Value::List(Some(Vec::new())),
            Value::Parcelable(Parcelable::Null),
            Value::Int(-1),
            Value::Bool(is_focused),
            Value::Bool(is_focused),
            Value::Bool(is_focused),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::Int(0),
            Value::Bool(false),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
        ])
    }

    pub fn recent_task_info(&self, task_id: i32) -> Option<Parcelable> {
        let info = self.task_info_values(task_id)?;
        let is_running = matches!(info.get(3), Some(Value::Bool(true)));
        let id = if is_running { task_id } else { -1 };
        let mut values = vec![
            Value::Int(id),
            Value::Int(task_id),
            Value::List(Some(Vec::new())),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
        ];
        values.extend(info);
        Some(Parcelable::ordered(
            crate::parcelable::RECENT_TASK_INFO_CLASS,
            values,
        ))
    }

    /// `ActivityManager.RunningTaskInfo` for `getTasks` / `getRunningTasks`:
    /// deprecated `id` int followed by the same `TaskInfo` fields.
    pub fn running_task_info(&self, task_id: i32) -> Option<Parcelable> {
        let info = self.task_info_values(task_id)?;
        let mut values = vec![Value::Int(task_id)];
        values.extend(info);
        Some(Parcelable::ordered(
            crate::parcelable::RUNNING_TASK_INFO_CLASS,
            values,
        ))
    }

    /// `RecentTasks.getRecentTasksImpl`: front-to-back task ids, honouring
    /// `FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS` unless `RECENT_WITH_EXCLUDED`.
    pub fn recent_task_ids(&self, max_num: i32, flags: i32) -> Vec<i32> {
        const RECENT_WITH_EXCLUDED: i32 = 0x0001;
        let with_excluded = flags & RECENT_WITH_EXCLUDED != 0;
        let mut ordered_ids: Vec<i32> = self.ams.ordered_recent_task_ids();
        for activity in self.activities.iter().rev() {
            if !activity.finished
                && !self.ams.hidden_recents.contains(&activity.task_id)
                && !ordered_ids.contains(&activity.task_id)
            {
                ordered_ids.push(activity.task_id);
            }
        }
        let mut ids = Vec::new();
        for (index, task_id) in ordered_ids.into_iter().enumerate() {
            if ids.len() as i32 >= max_num {
                break;
            }
            let excluded = self
                .ams
                .task_by_id(task_id)
                .and_then(|t| t.base_intent.as_ref())
                .is_some_and(|intent| intent.flags & crate::ams::EXCLUDE_FROM_RECENTS != 0);
            if excluded && !with_excluded && index != 0 {
                continue;
            }
            if self.task_info_values(task_id).is_none() {
                continue;
            }
            ids.push(task_id);
        }
        ids
    }

    /// `ActivityTaskManagerService.getTasks`: front-to-back running task ids.
    pub fn running_task_ids(&self, max_num: i32) -> Vec<i32> {
        if max_num <= 0 {
            return Vec::new();
        }
        let mut ids = Vec::new();
        for task in self.ams.tasks.iter().rev() {
            if ids.len() as i32 >= max_num {
                break;
            }
            let has_live = task.activities.iter().any(|token| {
                self.activities
                    .iter()
                    .any(|a| a.token == *token && !a.finished)
            });
            if has_live {
                ids.push(task.id);
            }
        }
        for activity in self.activities.iter().rev() {
            if ids.len() as i32 >= max_num {
                break;
            }
            if !activity.finished
                && activity.token != FIXTURE_ACTIVITY_TOKEN
                && !ids.contains(&activity.task_id)
            {
                ids.push(activity.task_id);
            }
        }
        ids
    }

    /// `IAppTask.moveToFront` / `ActivityTaskSupervisor.startActivityFromRecents`:
    /// bring a live task to the front and resume its top activity. An empty
    /// retained task is restored from its base intent with
    /// `FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`.
    pub fn move_task_to_front(&mut self, task_id: i32) -> bool {
        let token = self
            .ams
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .and_then(|task| {
                task.activities.iter().rev().copied().find(|token| {
                    self.activities.iter().any(|a| {
                        a.token == *token
                            && !a.finished
                            && a.lifecycle != ActivityLifecycle::Destroyed
                    })
                })
            });
        let Some(token) = token else {
            let restored = self
                .ams
                .restore_task_from_recents(task_id, Some(PRIMARY_PROCESS_TAG));
            if restored {
                self.enqueue_pending_resumes();
            }
            return restored;
        };
        self.ams.bring_task_to_front(task_id);
        self.ams.finish_no_history_activities();
        let tag = process_tag_of(token);
        if self.tops.get(&tag) == Some(&token) && self.focused_live_token() == Some(token) {
            self.enqueue_pending_resumes();
            return true;
        }
        self.ams.pending_resumes.push(token);
        self.enqueue_pending_resumes();
        true
    }

    /// `IAppTask.startActivity`: add the new activity to `task_id`'s task.
    pub fn start_activity_in_task(
        &mut self,
        task_id: i32,
        intent: &crate::ams::IntentFacts,
    ) -> Result<i32> {
        let result = self
            .ams
            .start_activity_in_task(task_id, intent, Some(PRIMARY_PROCESS_TAG))?;
        self.enqueue_pending_resumes();
        if matches!(
            result,
            crate::ams::START_TASK_TO_FRONT | crate::ams::START_DELIVERED_TO_TOP
        ) {
            let top = self
                .ams
                .tasks
                .iter()
                .find(|t| t.id == task_id)
                .and_then(|t| {
                    t.activities.iter().rev().copied().find(|token| {
                        self.activities.iter().any(|a| a.token == *token && !a.finished)
                    })
                });
            if let (Some(top), Some(pid)) = (top, self.top_process.as_ref()) {
                pid.store(process_tag_of(top), std::sync::atomic::Ordering::Release);
            }
        }
        Ok(result)
    }
}

impl AtmsState {
    /// The package that owns an activity record.
    fn package_for_activity(&self, record: &ActivityRecord) -> String {
        let tag = process_tag_of(record.token);
        self.processes
            .iter()
            .find(|p| p.tag == tag)
            .map(|p| p.package_name.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| self.primary_package.clone())
            .unwrap_or_default()
    }

    /// `ActivityRecord.supportsPictureInPicture()`: device feature, standard
    /// activity type (every Raydo activity is standard) and manifest flag.
    pub fn activity_supports_picture_in_picture(&self, index: usize) -> bool {
        if !self.supports_picture_in_picture {
            return false;
        }
        let Some(record) = self.activities.get(index) else {
            return false;
        };
        let package = self.package_for_activity(record);
        self.ams
            .manifests
            .supports_picture_in_picture_activity(&package, &record.activity)
    }

    /// Parse an `android.app.PictureInPictureParams` value (or null) into its
    /// typed form. Malformed payloads are refused rather than guessed.
    fn parse_pip_params(value: Option<&Value>) -> Result<PipParams> {
        let Some(value) = value else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "Expected non-null picture-in-picture params",
            ));
        };
        let Some(parcelable) = value.as_parcelable() else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "Expected non-null picture-in-picture params",
            ));
        };
        let Parcelable::Ordered { class, values } = parcelable else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "Expected non-null picture-in-picture params",
            ));
        };
        if class != "android.app.PictureInPictureParams" {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Expected PictureInPictureParams, got {class}"),
            ));
        }
        let pair = |index: usize| -> Option<(i32, i32)> {
            match values.get(index) {
                Some(Value::Cond { present: true, values }) => match values.as_slice() {
                    [Value::Int(n), Value::Int(d)] => Some((*n, *d)),
                    _ => None,
                },
                _ => None,
            }
        };
        let bool_field = |index: usize| -> Option<bool> {
            match values.get(index) {
                Some(Value::Cond { present: true, values }) => values.first().and_then(Value::as_bool),
                _ => None,
            }
        };
        let str_field = |index: usize| -> Option<String> {
            match values.get(index) {
                Some(Value::Cond { present: true, values }) => {
                    values.first().and_then(Value::as_str).map(str::to_string)
                }
                _ => None,
            }
        };
        let parse_action = |p: &Parcelable| -> Option<PipAction> {
            let Parcelable::Ordered { class, values } = p else {
                return None;
            };
            if class != "android.app.RemoteAction" {
                return None;
            }
            let pending_intent = values
                .get(3)
                .and_then(Value::as_parcelable)
                .and_then(|p| p.field(0))
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            Some(PipAction {
                title: values.get(1).and_then(Value::as_str).map(str::to_string),
                description: values.get(2).and_then(Value::as_str).map(str::to_string),
                enabled: values.get(4).and_then(Value::as_bool).unwrap_or(false),
                should_show_icon: values.get(5).and_then(Value::as_bool).unwrap_or(true),
                pending_intent,
            })
        };
        let actions_set = matches!(
            values.get(2),
            Some(Value::Cond { present: true, .. })
        );
        let mut actions = Vec::new();
        if let Some(Value::Cond { present: true, values: body }) = values.get(2) {
            if let Some(Value::List(Some(items))) = body.first() {
                for item in items {
                    if let Some(p) = item.as_parcelable() {
                        if let Some(action) = parse_action(p) {
                            actions.push(action);
                        }
                    }
                }
            }
        }
        actions.truncate(PIP_MAX_ACTIONS);
        let (close_action_set, close_action) = match values.get(3).and_then(Value::as_parcelable) {
            Some(Parcelable::Ordered { .. }) => (true, values
                .get(3)
                .and_then(Value::as_parcelable)
                .and_then(parse_action)),
            _ => (false, None),
        };
        let (source_rect_hint_set, source_rect_hint) = match values.get(4) {
            Some(Value::Cond { present: true, values: body }) => {
                let rect = body
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(|p| match p.fields() {
                        Some([
                            Value::Int(l),
                            Value::Int(t),
                            Value::Int(r),
                            Value::Int(b),
                        ]) => Some((*l, *t, *r, *b)),
                        _ => None,
                    });
                (true, rect)
            }
            _ => (false, None),
        };
        Ok(PipParams {
            aspect_ratio: pair(0),
            expanded_aspect_ratio: pair(1),
            actions_set,
            actions,
            close_action_set,
            close_action,
            source_rect_hint_set,
            source_rect_hint,
            auto_enter_enabled: bool_field(5),
            seamless_resize_enabled: bool_field(6),
            title: str_field(7),
            subtitle: str_field(8),
            launch_into_pip: bool_field(9),
        })
    }

    /// Stock `ActivityClientController.ensureValidPictureInPictureActivityParams`.
    fn validate_pip_params(
        &mut self,
        caller: &str,
        token: u64,
        value: Option<&Value>,
    ) -> Result<(usize, PipParams)> {
        if !self.supports_picture_in_picture {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                format!("{caller}: Device doesn't support picture-in-picture mode."),
            ));
        }
        let Some(index) = self.activities.iter().position(|a| a.token == token) else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                format!("{caller}: Can't find activity for token={token:#x}"),
            ));
        };
        if !self.activity_supports_picture_in_picture(index) {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                format!("{caller}: Current activity does not support picture-in-picture."),
            ));
        }
        let params = Self::parse_pip_params(value)?;
        let package = self.package_for_activity(&self.activities[index]);
        // Rate limit aspect-ratio changes to 60 per minute per package, like
        // `mSetPipAspectRatioQuotaTracker`.
        let current_ratio = self
            .pip
            .params
            .get(&token)
            .and_then(|p| p.aspect_ratio);
        if current_ratio.is_some()
            && params.aspect_ratio.is_some()
            && current_ratio != params.aspect_ratio
        {
            let now = std::time::Instant::now();
            self.pip
                .aspect_ratio_events
                .retain(|(_, at)| now.duration_since(*at) < std::time::Duration::from_secs(60));
            let count = self
                .pip
                .aspect_ratio_events
                .iter()
                .filter(|(pkg, _)| *pkg == package)
                .count();
            if count >= 60 {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    format!(
                        "{caller}: Too many PiP aspect ratio change requests from {package}"
                    ),
                ));
            }
            self.pip.aspect_ratio_events.push((package, now));
        }
        if let Some((num, den)) = params.aspect_ratio {
            let ratio = num as f32 / den as f32;
            if !ratio.is_finite()
                || ratio < PIP_MIN_ASPECT_RATIO
                || ratio > PIP_MAX_ASPECT_RATIO
            {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!(
                        "{caller}: Aspect ratio is too extreme (must be between {:.6} and {:.6}).",
                        PIP_MIN_ASPECT_RATIO, PIP_MAX_ASPECT_RATIO
                    ),
                ));
            }
        }
        Ok((index, params))
    }

    fn pip_display(&self) -> raydo_wm::DisplaySpec {
        self.wms.as_ref().map_or_else(
            raydo_wm::DisplaySpec::reference_1080x2400,
            |wms| {
                wms.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .display()
            },
        )
    }

    /// Auto-PiP on HOME only applies to a fullscreen task; split and freeform
    /// tasks keep their multi-window state until the module exits them.
    fn pip_task_is_fullscreen(&self, task_id: i32) -> bool {
        let Some(wms) = &self.wms else {
            return true;
        };
        let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
        guard.task_bounds(task_id).is_none_or(|task| {
            matches!(
                task.windowing_mode,
                raydo_wm::WINDOWING_MODE_FULLSCREEN | raydo_wm::WINDOWING_MODE_UNDEFINED
            )
        })
    }

    /// Display-space bounds of the pinned task: the live WMS task bounds when
    /// one exists, else the bounds recorded at entry.
    fn pinned_pip_rect(&self) -> Option<RectI> {
        let pinned = self.pip.pinned.as_ref()?;
        let recorded = RectI::new(
            pinned.bounds[0],
            pinned.bounds[1],
            pinned.bounds[2],
            pinned.bounds[3],
        );
        if let Some(wms) = &self.wms {
            let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(task) = guard.task_bounds(pinned.task_id) {
                return Some(task.bounds);
            }
        }
        Some(recorded)
    }

    fn pip_menu_items_for(&self, bounds: RectI) -> Vec<crate::pip_bounds::PipMenuItem> {
        let display = self.pip_display();
        let action_count = self.pip.pinned.as_ref().map_or(0, |pinned| {
            self.pip
                .params
                .get(&pinned.token)
                .map_or(pinned.action_count, |params| params.actions.len())
        });
        crate::pip_bounds::menu_items(bounds, action_count, display.density)
    }

    /// Destroy the host overlay layer of the visible PiP menu, if one exists.
    fn destroy_pip_menu_layer(&mut self) {
        let Some(handle) = self.pip.menu_layer.take() else {
            return;
        };
        let compositor = self.wms.as_ref().and_then(|wms| {
            wms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .compositor
                .clone()
        });
        if let Some(compositor) = compositor {
            compositor
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .destroy_layer_tree(raydo_parcel::BinderId(handle));
        }
    }

    /// Create (or recreate) the host C1 overlay layer for the open PiP menu.
    /// The layer draws a rendered menu strip above every window and owns no
    /// guest surface; closing the menu destroys it so an idle PiP window pays
    /// no compositor layer cost.
    fn install_pip_menu_layer(
        &mut self,
        bounds: RectI,
        items: &[crate::pip_bounds::PipMenuItem],
    ) {
        self.destroy_pip_menu_layer();
        if !self.pip.menu_open || items.is_empty() {
            return;
        }
        let strip_top = items
            .iter()
            .map(|item| item.bounds.top)
            .min()
            .unwrap_or(bounds.top);
        let Ok(width) = u32::try_from(bounds.width()) else {
            return;
        };
        let Ok(height) = u32::try_from(bounds.bottom - strip_top) else {
            return;
        };
        if width == 0 || height == 0 {
            return;
        }
        let Some((compositor, z)) = self.wms.as_ref().and_then(|wms| {
            let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
            let compositor = guard.compositor.clone()?;
            let max_z = guard.wm.windows.values().map(|w| w.z).max().unwrap_or(0);
            let z = i32::try_from(max_z.saturating_add(1)).unwrap_or(i32::MAX);
            Some((compositor, z))
        }) else {
            return;
        };
        let rgba = render_pip_menu_overlay(width, height, bounds, strip_top, items);
        let placement = crate::surface_client::LayerPlacement {
            x: bounds.left,
            y: strip_top,
            z,
            alpha: 1.0,
            dim_amount: 0.0,
            secure: false,
        };
        let layer = compositor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .create_host_layer("raydo-pip-menu", placement, width, height, &rgba);
        if let Some(handle) = layer {
            self.pip.menu_layer = Some(handle.0);
        }
    }

    fn refresh_pip_menu_overlay(&mut self) {
        let Some(bounds) = self.pinned_pip_rect() else {
            self.destroy_pip_menu_layer();
            return;
        };
        let items = self.pip_menu_items_for(bounds);
        self.install_pip_menu_layer(bounds, &items);
    }

    fn set_pip_menu_state(&mut self, open: bool) {
        self.pip.menu_open = open;
        self.refresh_pip_menu_overlay();
    }

    /// Open or close the pinned task's menu overlay.
    pub fn set_pip_menu(&mut self, open: bool) -> Result<()> {
        if self.pip.pinned.is_none() {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "no task is pinned in picture-in-picture".to_string(),
            });
        }
        self.set_pip_menu_state(open);
        Ok(())
    }

    /// Close the menu and destroy its overlay layer.
    fn close_pip_menu(&mut self) {
        self.pip.menu_open = false;
        self.destroy_pip_menu_layer();
    }

    /// Current task bounds for the source-hint offset. A fullscreen task has
    /// the display frame; a split/freeform/pinned task has its WMS bounds.
    fn amm_pip_task_bounds(&self, task_id: i32) -> Option<[i32; 4]> {
        let frame = if let Some(wms) = &self.wms {
            let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(task) = guard.task_bounds(task_id) {
                return Some([
                    task.bounds.left,
                    task.bounds.top,
                    task.bounds.right,
                    task.bounds.bottom,
                ]);
            }
            guard.display().frame
        } else {
            raydo_wm::DisplaySpec::reference_1080x2400().frame
        };
        Some([frame.left, frame.top, frame.right, frame.bottom])
    }

    fn offset_pip_source_hint(incoming: &mut PipParams, task_bounds: [i32; 4]) {
        if let Some((l, t, r, b)) = incoming.source_rect_hint {
            incoming.source_rect_hint = Some((
                l + task_bounds[0],
                t + task_bounds[1],
                r + task_bounds[0],
                b + task_bounds[1],
            ));
        }
    }

    /// Put the task in `WINDOWING_MODE_PINNED` at `bounds`, bind its activity
    /// window and raise it above the other app windows without taking focus.
    /// Returns the task's app bounds.
    fn set_wms_pinned_task(&self, task_id: i32, activity: &str, bounds: RectI) -> RectI {
        let Some(wms) = &self.wms else {
            return self.pip_display().task_app_bounds(bounds);
        };
        let mut guard = wms.lock().unwrap_or_else(|e| e.into_inner());
        guard.bind_task_activity(task_id, activity);
        let task = guard.set_task_bounds(task_id, bounds, raydo_wm::WINDOWING_MODE_PINNED);
        guard.raise_task(task_id);
        // A pinned task never holds window focus; move it to a fullscreen
        // window if one exists, else focus becomes none.
        guard.refresh_focus();
        let compositor = guard.compositor.clone();
        if let Some(compositor) = compositor {
            guard.refresh_bound_layer_placements(&compositor);
        }
        task.app_bounds
    }

    fn queue_pip_window(
        &mut self,
        task_id: i32,
        process: u32,
        bounds: RectI,
        app_bounds: RectI,
        activity: &str,
    ) {
        self.pip
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(crate::host::GuestCommand::PipWindow {
                task: task_id,
                process,
                rect: bounds,
                app_bounds,
                activity: Some(activity.to_string()),
            });
    }

    /// `IActivityClientController.setPictureInPictureParams`.
    pub fn set_picture_in_picture_params(
        &mut self,
        caller: &str,
        token: u64,
        value: Option<&Value>,
    ) -> Result<()> {
        let (index, incoming) = self.validate_pip_params(caller, token, value)?;
        // AOSP offsets the source rect hint by the task window bounds.
        let task_bounds = self
            .amm_pip_task_bounds(self.activities[index].task_id)
            .unwrap_or([0, 0, 0, 0]);
        let mut incoming = incoming;
        Self::offset_pip_source_hint(&mut incoming, task_bounds);
        let previous_aspect = self
            .pip
            .params
            .get(&token)
            .and_then(|p| p.aspect_ratio);
        let entry = self.pip.params.entry(token).or_insert_with(PipParams::empty);
        entry.copy_only_set(&incoming);
        let merged = entry.clone();
        if !self.pip.pinned.as_ref().is_some_and(|p| p.token == token) {
            return Ok(());
        }
        let previous_bounds = {
            let pinned = self.pip.pinned.as_mut().expect("checked pinned token");
            pinned.action_count = merged.actions.len();
            pinned.has_close_action = merged.close_action.is_some();
            pinned.bounds
        };
        if merged.aspect_ratio != previous_aspect {
            let display = self.pip_display();
            let current = RectI::new(
                previous_bounds[0],
                previous_bounds[1],
                previous_bounds[2],
                previous_bounds[3],
            );
            let aspect = merged
                .aspect_ratio_float()
                .unwrap_or(PIP_DEFAULT_ASPECT_RATIO);
            let adjusted = crate::pip_bounds::adjusted_bounds(&display, current, aspect);
            if adjusted != current {
                let (task_id, process, activity) = {
                    let pinned = self.pip.pinned.as_ref().expect("still pinned");
                    (pinned.task_id, pinned.process_tag, pinned.activity.clone())
                };
                let app_bounds = self.set_wms_pinned_task(task_id, &activity, adjusted);
                if let Some(pinned) = self.pip.pinned.as_mut() {
                    pinned.bounds = [
                        adjusted.left,
                        adjusted.top,
                        adjusted.right,
                        adjusted.bottom,
                    ];
                }
                self.queue_pip_window(task_id, process, adjusted, app_bounds, &activity);
            }
        }
        if self.pip.menu_open {
            self.refresh_pip_menu_overlay();
        }
        Ok(())
    }

    /// Pin one activity at the stock default PiP bounds, bind its WMS task and
    /// queue the `autoEnteringPip` pause. `queue_pip_command` is true only for
    /// app-initiated entries (which drain `pip.commands`); agent controls push a
    /// counted `GuestCommand::Window` through the module instead.
    fn pin_activity_in_picture_in_picture(
        &mut self,
        index: usize,
        token: u64,
        params: &PipParams,
        queue_pip_command: bool,
        schedule_pause: bool,
    ) -> Result<bool> {
        let record = self.activities[index].clone();
        let can_enter = matches!(
            record.lifecycle,
            ActivityLifecycle::Resumed | ActivityLifecycle::Started
        ) || record.resumed;
        if !can_enter {
            return Ok(false);
        }
        let task_bounds = self
            .amm_pip_task_bounds(record.task_id)
            .unwrap_or([0, 0, 0, 0]);
        let tag = process_tag_of(token);
        let display = self.pip_display();
        let aspect = params
            .aspect_ratio_float()
            .unwrap_or(PIP_DEFAULT_ASPECT_RATIO);
        let bounds = crate::pip_bounds::entry_bounds(&display, aspect);
        let task_rect = RectI::new(
            task_bounds[0],
            task_bounds[1],
            task_bounds[2],
            task_bounds[3],
        );
        let source_rect_hint = crate::pip_bounds::valid_source_hint(
            params
                .source_rect_hint
                .map(|(l, t, r, b)| RectI::new(l, t, r, b)),
            task_rect,
            bounds,
        )
        .map(|rect| [rect.left, rect.top, rect.right, rect.bottom]);
        let app_bounds = self.set_wms_pinned_task(record.task_id, &record.activity, bounds);
        self.close_pip_menu();
        self.pip.pinned = Some(PinnedPip {
            token,
            activity: record.activity.clone(),
            process_tag: tag,
            task_id: record.task_id,
            bounds: [bounds.left, bounds.top, bounds.right, bounds.bottom],
            action_count: params.actions.len(),
            has_close_action: params.close_action.is_some(),
            source_rect_hint,
        });
        if queue_pip_command {
            self.queue_pip_window(
                record.task_id,
                tag,
                bounds,
                app_bounds,
                &record.activity,
            );
        }
        // The activity is paused but remains visible: stock enters PiP by
        // moving to the pinned task and scheduling pause with autoEnteringPip.
        // A legacy entry from `onUserLeaveHint` already runs inside the HOME
        // user-leaving PauseActivityItem: keep that item and do not schedule a
        // second pause.
        if schedule_pause && self.home_leave_paused != Some(token) {
            self.withdraw_pending_pause_stop(tag, token);
            self.queue_lifecycle(
                tag,
                token,
                ClientTransactionItem::PauseActivity {
                    finished: false,
                    user_leaving: false,
                    auto_entering_pip: true,
                },
            );
        }
        Ok(true)
    }

    /// `IActivityClientController.enterPictureInPictureMode`.
    pub fn enter_picture_in_picture_mode(
        &mut self,
        caller: &str,
        token: u64,
        value: Option<&Value>,
    ) -> Result<bool> {
        let (index, incoming) = self.validate_pip_params(caller, token, value)?;
        if self.pip.pinned.as_ref().is_some_and(|p| p.token == token) {
            return Ok(true);
        }
        if self.pip.pinned.is_some() {
            return Ok(false);
        }
        // AOSP `r.setPictureInPictureParams(params)` merges only set fields and
        // truncates actions to the stock maximum.
        let task_bounds = self
            .amm_pip_task_bounds(self.activities[index].task_id)
            .unwrap_or([0, 0, 0, 0]);
        let mut incoming = incoming;
        Self::offset_pip_source_hint(&mut incoming, task_bounds);
        let merged = self.pip.params.entry(token).or_insert_with(PipParams::empty);
        merged.copy_only_set(&incoming);
        let params = merged.clone();
        self.pin_activity_in_picture_in_picture(index, token, &params, true, true)
    }

    fn foreground_activity_index(&self) -> Option<usize> {
        let active = |a: &ActivityRecord| {
            a.token != FIXTURE_ACTIVITY_TOKEN
                && !a.finished
                && matches!(
                    a.lifecycle,
                    ActivityLifecycle::Resumed | ActivityLifecycle::Started
                )
        };
        if let Some(tag) = self.top_process_tag() {
            if let Some(token) = self.tops.get(&tag).copied() {
                if let Some(index) = self
                    .activities
                    .iter()
                    .position(|a| active(a) && a.token == token)
                {
                    return Some(index);
                }
            }
            if let Some(index) = self
                .activities
                .iter()
                .rposition(|a| active(a) && process_tag_of(a.token) == tag)
            {
                return Some(index);
            }
        }
        if let Some((_, token)) = self.tops.iter().next_back() {
            if let Some(index) = self
                .activities
                .iter()
                .position(|a| active(a) && a.token == *token)
            {
                return Some(index);
            }
        }
        self.activities.iter().rposition(active)
    }

    /// Drain non-fatal unsupported-API notes.
    pub fn take_unsupported(&mut self) -> Vec<crate::host::UnsupportedNote> {
        std::mem::take(&mut self.unsupported)
    }

    fn note_unsupported(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        message: impl Into<String>,
    ) {
        self.unsupported.push(crate::host::UnsupportedNote {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
            message: message.into(),
        });
    }

    fn caller_has_permission(&self, uid: u32, permission: &str) -> bool {
        let app_id = crate::permissions::app_id(uid);
        if app_id == 0 || app_id == crate::permissions::SYSTEM_UID {
            return true;
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            let guard = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.uid_grants.is_empty() {
                return guard.check_uid_permission(uid, permission)
                    == crate::permissions::PERMISSION_GRANTED;
            }
        }
        self.check_permission_for_uid(permission, i32::try_from(uid).unwrap_or(-1)) == 0
    }

    fn enforce_task_permission(&self, func: &str, uid: u32) -> Result<()> {
        if self.caller_has_permission(uid, "android.permission.MANAGE_ACTIVITY_TASKS")
            || self.caller_has_permission(uid, "android.permission.MANAGE_ACTIVITY_STACKS")
        {
            return Ok(());
        }
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!(
                "Permission Denial: {func} from pid={} uid={uid} requires android.permission.MANAGE_ACTIVITY_TASKS",
                raydo_parcel::calling_pid()
            ),
        ))
    }

    fn clear_lock_task_state(&mut self) {
        self.lock_task_mode = LOCK_TASK_MODE_NONE;
        self.lock_task_uid = 0;
        self.lock_task_effective_uid = -1;
        self.lock_task_token = None;
        self.lock_task_task_id = None;
    }

    fn activity_lock_task_auth(&self, token: u64) -> i32 {
        let Some(record) = self
            .activities
            .iter()
            .find(|record| record.token == token && !record.finished)
        else {
            return LOCK_TASK_AUTH_DONT_LOCK;
        };
        let package = self.package_for_activity(record);
        let launch_mode = self
            .ams
            .manifests
            .activity_lock_task_mode(&package, &record.activity);
        let allowlisted = !package.is_empty()
            && self
                .lock_task_packages
                .iter()
                .any(|listed| listed == &package);
        lock_task_auth_from_manifest(launch_mode, allowlisted)
    }

    fn start_lock_task_mode(
        &mut self,
        token: u64,
        is_system_caller: bool,
        calling_uid: u32,
    ) -> Result<LockTaskStartOutcome> {
        let Some(index) = self
            .activities
            .iter()
            .position(|activity| activity.token == token && !activity.finished)
        else {
            return Ok(LockTaskStartOutcome::Ignored);
        };
        let auth = self.activity_lock_task_auth(token);
        if auth == LOCK_TASK_AUTH_DONT_LOCK {
            return Ok(LockTaskStartOutcome::Ignored);
        }
        if !is_system_caller {
            if auth == LOCK_TASK_AUTH_PINNABLE {
                return Ok(LockTaskStartOutcome::PinnedPrompt);
            }
            let top = self
                .foreground_activity_index()
                .map(|foreground| self.activities[foreground].token);
            if top != Some(token) {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "Invalid task, not in foreground",
                ));
            }
            if self.lock_task_mode == LOCK_TASK_MODE_PINNED {
                self.clear_lock_task_state();
            }
        }
        let package = self.package_for_activity(&self.activities[index]);
        let task_id = self.activities[index].task_id;
        let effective_uid = self
            .ams
            .manifests
            .package(&package)
            .map(|record| record.uid)
            .unwrap_or_else(|| i32::try_from(calling_uid).unwrap_or(-1));
        self.lock_task_mode = if is_system_caller {
            LOCK_TASK_MODE_PINNED
        } else {
            LOCK_TASK_MODE_LOCKED
        };
        self.lock_task_uid = if is_system_caller {
            0
        } else {
            i32::try_from(calling_uid).unwrap_or(-1)
        };
        self.lock_task_effective_uid = effective_uid;
        self.lock_task_token = Some(token);
        self.lock_task_task_id = Some(task_id);
        Ok(LockTaskStartOutcome::Started)
    }

    fn stop_lock_task_mode(
        &mut self,
        token: Option<u64>,
        is_system_caller: bool,
        calling_uid: u32,
    ) -> Result<()> {
        if self.lock_task_mode == LOCK_TASK_MODE_NONE {
            return Ok(());
        }
        if let Some(token) = token {
            let Some(index) = self
                .activities
                .iter()
                .position(|activity| activity.token == token)
            else {
                return Ok(());
            };
            if let Some(locked_task) = self.lock_task_task_id {
                if self.activities[index].task_id != locked_task {
                    return Ok(());
                }
            }
        }
        if is_system_caller {
            if self.lock_task_mode == LOCK_TASK_MODE_PINNED {
                self.clear_lock_task_state();
            }
            return Ok(());
        }
        if token.is_none() {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "can't stop LockTask for null task",
            ));
        }
        let uid = i32::try_from(calling_uid).unwrap_or(-1);
        if uid != self.lock_task_uid
            && !(self.lock_task_uid == 0 && uid == self.lock_task_effective_uid)
            && !self.caller_has_permission(
                calling_uid,
                "android.permission.MANAGE_ACTIVITY_TASKS",
            )
        {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "Invalid uid, expected {} callingUid={uid} effectiveUid={}",
                    self.lock_task_uid, self.lock_task_effective_uid
                ),
            ));
        }
        self.clear_lock_task_state();
        Ok(())
    }

    fn update_lock_task_packages(&mut self, packages: Vec<String>) {
        self.lock_task_packages = packages;
        if let Some(token) = self.lock_task_token {
            let auth = self.activity_lock_task_auth(token);
            if self.lock_task_mode == LOCK_TASK_MODE_LOCKED
                && !matches!(
                    auth,
                    LOCK_TASK_AUTH_ALLOWLISTED
                        | LOCK_TASK_AUTH_LAUNCHABLE
                        | LOCK_TASK_AUTH_LAUNCHABLE_PRIV
                )
            {
                self.clear_lock_task_state();
            }
        }
        if self.lock_task_mode == LOCK_TASK_MODE_NONE {
            if let Some(index) = self.foreground_activity_index() {
                let token = self.activities[index].token;
                if self.activity_lock_task_auth(token) == LOCK_TASK_AUTH_LAUNCHABLE {
                    let package = self.package_for_activity(&self.activities[index]);
                    let effective_uid = self
                        .ams
                        .manifests
                        .package(&package)
                        .map(|record| record.uid)
                        .unwrap_or(-1);
                    let task_id = self.activities[index].task_id;
                    self.lock_task_mode = LOCK_TASK_MODE_LOCKED;
                    self.lock_task_uid = 0;
                    self.lock_task_effective_uid = effective_uid;
                    self.lock_task_token = Some(token);
                    self.lock_task_task_id = Some(task_id);
                }
            }
        }
    }

    fn has_vr_feature(&self) -> bool {
        let Some(pms) = self.ams.pms.as_ref() else {
            return false;
        };
        pms.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_system_feature("android.hardware.vr.high_performance")
    }

    fn request_multiwindow_fullscreen(
        &mut self,
        token: u64,
        request: i32,
        callback: Option<u64>,
        deliveries: &mut Vec<PendingDelivery>,
    ) -> Result<()> {
        let Some(index) = self
            .activities
            .iter()
            .position(|activity| activity.token == token && !activity.finished)
        else {
            return Ok(());
        };
        let result = if self.activities[index].windowing_mode == WINDOWING_MODE_PINNED {
            FULLSCREEN_RESULT_APPROVED
        } else {
            let top = self
                .foreground_activity_index()
                .map(|foreground| self.activities[foreground].token);
            if top != Some(token) {
                FULLSCREEN_RESULT_FAILED_NOT_TOP_FOCUSED
            } else if request == FULLSCREEN_MODE_REQUEST_EXIT {
                if self.activities[index].windowing_mode != WINDOWING_MODE_FULLSCREEN
                    || self.activities[index].restore_windowing_mode == INVALID_WINDOWING_MODE
                {
                    FULLSCREEN_RESULT_FAILED_NOT_IN_FULLSCREEN_WITH_HISTORY
                } else {
                    FULLSCREEN_RESULT_APPROVED
                }
            } else {
                FULLSCREEN_RESULT_APPROVED
            }
        };
        if result == FULLSCREEN_RESULT_APPROVED {
            if request == FULLSCREEN_MODE_REQUEST_ENTER {
                self.activities[index].restore_windowing_mode =
                    self.activities[index].windowing_mode;
                self.activities[index].windowing_mode = WINDOWING_MODE_FULLSCREEN;
            } else if request == FULLSCREEN_MODE_REQUEST_EXIT {
                let target = self.activities[index].restore_windowing_mode;
                self.activities[index].restore_windowing_mode = INVALID_WINDOWING_MODE;
                self.activities[index].windowing_mode = target;
            }
        }
        if let Some(callback) = callback.filter(|callback| *callback != 0) {
            let mut data = raydo_parcel::Parcel::new();
            data.write_interface_token(crate::a11y_bind::REMOTE_CALLBACK)
                .map_err(ServiceError::Parcel)?;
            data.write_int32(1);
            let mut bundle = crate::value::Bundle::new();
            bundle.put("result", Value::Int(result));
            parcelable::write_bundle(&mut data, Some(&bundle))?;
            deliveries.push(PendingDelivery {
                target: raydo_parcel::BinderId(callback),
                interface: crate::a11y_bind::REMOTE_CALLBACK.to_string(),
                code: 1,
                method: "sendResult".into(),
                data,
            });
        }
        Ok(())
    }

    /// Agent control: enter PiP for the foreground activity using its stored
    /// parameters (or stock empty defaults).
    pub fn host_enter_picture_in_picture(&mut self) -> Result<PipControlTransition> {
        if !self.supports_picture_in_picture {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                "enterPictureInPictureMode: Device doesn't support picture-in-picture mode.",
            ));
        }
        if self.pip.pinned.is_some() {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "a task is already pinned in picture-in-picture; expand or close it \
                         before entering again"
                    .to_string(),
            });
        }
        let Some(index) = self.foreground_activity_index() else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "no foreground activity is resumed; cannot enter picture-in-picture"
                    .to_string(),
            });
        };
        if !self.activity_supports_picture_in_picture(index) {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                "enterPictureInPictureMode: Current activity does not support picture-in-picture.",
            ));
        }
        let token = self.activities[index].token;
        let params = self
            .pip
            .params
            .get(&token)
            .cloned()
            .unwrap_or_else(PipParams::empty);
        if !self.pin_activity_in_picture_in_picture(index, token, &params, false, true)? {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "the foreground activity is not resumed; cannot enter picture-in-picture"
                    .to_string(),
            });
        }
        let pinned = self.pip.pinned.clone().expect("pinned after entry");
        let display = self.pip_display();
        let rect = RectI::new(
            pinned.bounds[0],
            pinned.bounds[1],
            pinned.bounds[2],
            pinned.bounds[3],
        );
        let (bounds, app_bounds) = match &self.wms {
            Some(wms) => {
                let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
                match guard.task_bounds(pinned.task_id) {
                    Some(task) => (task.bounds, task.app_bounds),
                    None => (rect, display.task_app_bounds(rect)),
                }
            }
            None => (rect, display.task_app_bounds(rect)),
        };
        Ok(PipControlTransition {
            task_id: pinned.task_id,
            process: pinned.process_tag,
            activity: pinned.activity,
            windowing_mode: raydo_wm::WINDOWING_MODE_PINNED,
            bounds,
            app_bounds,
        })
    }

    fn discard_queued_pip_windows(&self, task_id: i32) {
        self.pip
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|command| {
                !matches!(
                    command,
                    crate::host::GuestCommand::PipWindow { task, .. } if *task == task_id
                )
            });
    }

    /// Agent control: expand the pinned task back to fullscreen and resume it.
    pub fn host_expand_picture_in_picture(&mut self) -> Result<PipControlTransition> {
        let Some(pinned) = self.pip.pinned.clone() else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "no task is pinned in picture-in-picture".to_string(),
            });
        };
        let index = self.ensure_known(pinned.token)?;
        if self.activities[index].finished
            || self.activities[index].lifecycle == ActivityLifecycle::Destroyed
        {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!(
                    "the pinned activity {} is no longer alive",
                    pinned.activity
                ),
            });
        }
        self.pip.pinned = None;
        self.close_pip_menu();
        self.discard_queued_pip_windows(pinned.task_id);
        let display = self.pip_display();
        let (bounds, app_bounds) = match &self.wms {
            Some(wms) => {
                let mut guard = wms.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear_task_bounds(pinned.task_id);
                guard.raise_task(pinned.task_id);
                guard.set_focused_task(Some(pinned.task_id));
                guard.refresh_focus();
                let compositor = guard.compositor.clone();
                if let Some(compositor) = compositor {
                    guard.refresh_bound_layer_placements(&compositor);
                }
                let display = guard.display();
                (display.frame, display.window_frame())
            }
            None => (display.frame, display.window_frame()),
        };
        let tag = process_tag_of(pinned.token);
        let was_resumed = self.activities[index].lifecycle == ActivityLifecycle::Resumed;
        self.withdraw_pending_pause_stop(tag, pinned.token);
        self.notify_caller_resumed(pinned.token);
        if self.activities[index].lifecycle == ActivityLifecycle::Resumed {
            self.activities[index].resumed = true;
        }
        if !was_resumed {
            self.queue_lifecycle(tag, pinned.token, ClientTransactionItem::ResumeActivity);
        }
        self.top_of_task(pinned.token);
        self.mark_process_active(tag);
        self.recompute_orientation_for_top();
        Ok(PipControlTransition {
            task_id: pinned.task_id,
            process: tag,
            activity: pinned.activity,
            windowing_mode: raydo_wm::WINDOWING_MODE_FULLSCREEN,
            bounds,
            app_bounds,
        })
    }

    /// Agent control: close the pinned task, finishing its activity.
    pub fn host_close_picture_in_picture(&mut self) -> Result<PipControlTransition> {
        let Some(pinned) = self.pip.pinned.clone() else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "no task is pinned in picture-in-picture".to_string(),
            });
        };
        self.ensure_known(pinned.token)?;
        let close_action = self
            .pip
            .params
            .get(&pinned.token)
            .and_then(|params| params.close_action.clone());
        self.pip.pinned = None;
        self.close_pip_menu();
        self.discard_queued_pip_windows(pinned.task_id);
        let display = self.pip_display();
        let (bounds, app_bounds) = match &self.wms {
            Some(wms) => {
                let mut guard = wms.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear_task_bounds(pinned.task_id);
                let compositor = guard.compositor.clone();
                if let Some(compositor) = compositor {
                    guard.refresh_bound_layer_placements(&compositor);
                }
                let display = guard.display();
                (display.frame, display.window_frame())
            }
            None => (display.frame, display.window_frame()),
        };
        // Stock invokes a custom close action before the default finish. The
        // action is best-effort: a disabled or dead sender never blocks close.
        if let Some(action) = close_action {
            if action.enabled && action.pending_intent != 0 {
                let _ = self.ams.send_pending_intent_with_fill_in(
                    action.pending_intent,
                    0,
                    crate::pending_intent::FillIn::None,
                );
            }
        }
        self.finish_activity(pinned.token, 0, None)?;
        Ok(PipControlTransition {
            task_id: pinned.task_id,
            process: pinned.process_tag,
            activity: pinned.activity,
            windowing_mode: raydo_wm::WINDOWING_MODE_FULLSCREEN,
            bounds,
            app_bounds,
        })
    }

    /// Agent control: fire the `index`-th enabled remote action of the pinned
    /// task through its stored `PendingIntent`.
    pub fn host_pip_action(&mut self, index: usize) -> Result<PipActionFired> {
        let Some(pinned) = self.pip.pinned.as_ref() else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: "no task is pinned in picture-in-picture".to_string(),
            });
        };
        let token = pinned.token;
        let params = self
            .pip
            .params
            .get(&token)
            .cloned()
            .unwrap_or_else(PipParams::empty);
        let Some(action) = params.actions.get(index).cloned() else {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!(
                    "no PiP action {index}; the pinned task has {} remote action(s)",
                    params.actions.len()
                ),
            });
        };
        let label = action
            .title
            .clone()
            .unwrap_or_else(|| format!("action {index}"));
        if !action.enabled {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!("PiP action {index} ({label}) is disabled"),
            });
        }
        if action.pending_intent == 0 {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!("PiP action {index} ({label}) has no PendingIntent"),
            });
        }
        let sender = action.pending_intent;
        let evidence = self
            .ams
            .send_pending_intent_with_fill_in(sender, 0, crate::pending_intent::FillIn::None)
            .map_err(|error| ServiceError::IllegalState {
                component: "atms",
                detail: format!("PiP action {index} ({label}) sender {sender}: {error}"),
            })?;
        if evidence.refused_cancelled {
            return Err(ServiceError::IllegalState {
                component: "atms",
                detail: format!("PiP action {index} ({label}) was not sent: the pending intent was cancelled"),
            });
        }
        let start_result = match evidence.outcome {
            Ok(code) if code >= 0 => code,
            Ok(code) => {
                return Err(ServiceError::IllegalState {
                    component: "atms",
                    detail: format!(
                        "PiP action {index} ({label}) was not resolved (start_result={code})"
                    ),
                });
            }
            Err(error) => {
                return Err(ServiceError::IllegalState {
                    component: "atms",
                    detail: format!("PiP action {index} ({label}) failed: {error}"),
                });
            }
        };
        self.close_pip_menu();
        Ok(PipActionFired {
            index,
            title: action.title,
            sender,
            start_result,
        })
    }

    /// Handle a host tap at display-space `(x, y)` on the pinned window and its
    /// menu. A tap outside the pinned window with the menu closed returns
    /// [`PipMenuTap::NotHandled`] so the normal input path delivers it.
    pub fn host_pip_tap(&mut self, x: i32, y: i32) -> PipMenuTap {
        let Some(pinned) = self.pip.pinned.as_ref() else {
            return PipMenuTap::NotHandled;
        };
        let token = pinned.token;
        let action_count = self
            .pip
            .params
            .get(&token)
            .map_or(pinned.action_count, |params| params.actions.len());
        let Some(bounds) = self.pinned_pip_rect() else {
            return PipMenuTap::NotHandled;
        };
        let display = self.pip_display();
        let items = crate::pip_bounds::menu_items(bounds, action_count, display.density);
        if self.pip.menu_open {
            if !bounds.contains(x, y) {
                self.close_pip_menu();
                return PipMenuTap::Dismissed;
            }
            for item in &items {
                if !item.bounds.contains(x, y) {
                    continue;
                }
                return match item.kind {
                    crate::pip_bounds::PipMenuKind::Close => PipMenuTap::Close,
                    crate::pip_bounds::PipMenuKind::Expand => PipMenuTap::Expand,
                    crate::pip_bounds::PipMenuKind::Action(index) => {
                        let enabled = self
                            .pip
                            .params
                            .get(&token)
                            .and_then(|params| params.actions.get(index))
                            .is_some_and(|action| action.enabled);
                        PipMenuTap::Action { index, enabled }
                    }
                };
            }
            self.close_pip_menu();
            return PipMenuTap::Toggled { open: false };
        }
        if bounds.contains(x, y) {
            self.set_pip_menu_state(true);
            return PipMenuTap::Toggled { open: true };
        }
        PipMenuTap::NotHandled
    }

    /// Handle a host swipe from `from` to `to` in display coordinates. A swipe
    /// that starts on the pinned window closes its menu and moves/snaps the
    /// pinned bounds; a swipe outside an open menu dismisses the menu.
    pub fn host_pip_swipe(&mut self, from: (i32, i32), to: (i32, i32)) -> PipSwipeOutcome {
        let Some(pinned) = self.pip.pinned.clone() else {
            return PipSwipeOutcome::NotHandled;
        };
        let Some(bounds) = self.pinned_pip_rect() else {
            return PipSwipeOutcome::NotHandled;
        };
        let started_inside = bounds.contains(from.0, from.1);
        if self.pip.menu_open {
            if !started_inside {
                self.close_pip_menu();
                return PipSwipeOutcome::DismissedMenu;
            }
            self.close_pip_menu();
        } else if !started_inside {
            return PipSwipeOutcome::NotHandled;
        }
        let display = self.pip_display();
        let dx = to.0.saturating_sub(from.0);
        let dy = to.1.saturating_sub(from.1);
        let moved = crate::pip_bounds::drag_bounds(&display, bounds, dx, dy);
        if moved == bounds {
            let app_bounds = self
                .wms
                .as_ref()
                .and_then(|wms| {
                    wms.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .task_bounds(pinned.task_id)
                })
                .map_or_else(|| display.task_app_bounds(bounds), |task| task.app_bounds);
            return PipSwipeOutcome::Moved {
                transition: PipControlTransition {
                    task_id: pinned.task_id,
                    process: pinned.process_tag,
                    activity: pinned.activity,
                    windowing_mode: raydo_wm::WINDOWING_MODE_PINNED,
                    bounds,
                    app_bounds,
                },
                changed: false,
            };
        }
        let app_bounds = self.set_wms_pinned_task(pinned.task_id, &pinned.activity, moved);
        if let Some(record) = self.pip.pinned.as_mut() {
            record.bounds = [moved.left, moved.top, moved.right, moved.bottom];
        }
        self.queue_pip_window(
            pinned.task_id,
            pinned.process_tag,
            moved,
            app_bounds,
            &pinned.activity,
        );
        PipSwipeOutcome::Moved {
            transition: PipControlTransition {
                task_id: pinned.task_id,
                process: pinned.process_tag,
                activity: pinned.activity,
                windowing_mode: raydo_wm::WINDOWING_MODE_PINNED,
                bounds: moved,
                app_bounds,
            },
            changed: true,
        }
    }

    /// JSON snapshot of the pinned PiP task for `multiwindow status` and
    /// `observe`; `None` when nothing is pinned.
    #[must_use]
    pub fn picture_in_picture_snapshot(&self) -> Option<serde_json::Value> {
        let pinned = self.pip.pinned.as_ref()?;
        let display = self.pip_display();
        let rect = RectI::new(
            pinned.bounds[0],
            pinned.bounds[1],
            pinned.bounds[2],
            pinned.bounds[3],
        );
        let (bounds, app_bounds, windowing_mode) = match &self.wms {
            Some(wms) => {
                let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
                match guard.task_bounds(pinned.task_id) {
                    Some(task) => (task.bounds, task.app_bounds, task.windowing_mode),
                    None => (
                        rect,
                        display.task_app_bounds(rect),
                        raydo_wm::WINDOWING_MODE_PINNED,
                    ),
                }
            }
            None => (
                rect,
                display.task_app_bounds(rect),
                raydo_wm::WINDOWING_MODE_PINNED,
            ),
        };
        let params = self
            .pip
            .params
            .get(&pinned.token)
            .cloned()
            .unwrap_or_else(PipParams::empty);
        let items = crate::pip_bounds::menu_items(bounds, params.actions.len(), display.density);
        let strip_top = items
            .first()
            .map_or(bounds.top, |item| item.bounds.top);
        let menu_bounds = [bounds.left, strip_top, bounds.right, bounds.bottom];
        let menu_items: Vec<serde_json::Value> = items
            .iter()
            .map(|item| match item.kind {
                crate::pip_bounds::PipMenuKind::Close => serde_json::json!({
                    "kind": "close",
                    "title": "Close",
                    "enabled": true,
                    "bounds": [
                        item.bounds.left,
                        item.bounds.top,
                        item.bounds.right,
                        item.bounds.bottom,
                    ],
                }),
                crate::pip_bounds::PipMenuKind::Expand => serde_json::json!({
                    "kind": "expand",
                    "title": "Expand",
                    "enabled": true,
                    "bounds": [
                        item.bounds.left,
                        item.bounds.top,
                        item.bounds.right,
                        item.bounds.bottom,
                    ],
                }),
                crate::pip_bounds::PipMenuKind::Action(index) => {
                    let action = params.actions.get(index);
                    serde_json::json!({
                        "kind": "action",
                        "index": index,
                        "title": action.and_then(|a| a.title.clone()),
                        "enabled": action.is_some_and(|a| a.enabled),
                        "bounds": [
                            item.bounds.left,
                            item.bounds.top,
                            item.bounds.right,
                            item.bounds.bottom,
                        ],
                    })
                }
            })
            .collect();
        Some(serde_json::json!({
            "mode": "pinned",
            "active": true,
            "task_id": pinned.task_id,
            "activity": pinned.activity,
            "process": pinned.process_tag,
            "windowing_mode": windowing_mode,
            "in_picture_in_picture_mode": true,
            "bounds": [bounds.left, bounds.top, bounds.right, bounds.bottom],
            "app_bounds": [app_bounds.left, app_bounds.top, app_bounds.right, app_bounds.bottom],
            "menu_open": self.pip.menu_open,
            "menu": {
                "open": self.pip.menu_open,
                "bounds": menu_bounds,
                "items": menu_items,
            },
            "source_rect_hint": pinned.source_rect_hint,
            "params": params.to_json(),
        }))
    }

    /// Clear all pinned state (used when the feature module detaches).
    pub fn clear_picture_in_picture_state(&mut self) {
        if let Some(pinned) = self.pip.pinned.take() {
            if let Some(wms) = &self.wms {
                let mut guard = wms.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear_task_bounds(pinned.task_id);
                let compositor = guard.compositor.clone();
                if let Some(compositor) = compositor {
                    guard.refresh_bound_layer_placements(&compositor);
                }
            }
        }
        self.pip.params.clear();
        self.close_pip_menu();
        self.pip
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

fn fill_pip_overlay_rect(
    buf: &mut [u8],
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    px: [u8; 4],
) {
    let x0 = x0.clamp(0, width as i32);
    let y0 = y0.clamp(0, height as i32);
    let x1 = x1.clamp(0, width as i32);
    let y1 = y1.clamp(0, height as i32);
    for y in y0..y1 {
        let row = y as usize * width as usize * 4;
        for x in x0..x1 {
            let at = row + x as usize * 4;
            if let Some(slot) = buf.get_mut(at..at + 4) {
                slot.copy_from_slice(&px);
            }
        }
    }
}

/// Render the pinned window's stock-style menu strip into an RGBA_8888 buffer:
/// a dark scrim over the bottom strip with a lightweight button per item.
fn render_pip_menu_overlay(
    width: u32,
    height: u32,
    bounds: RectI,
    strip_top: i32,
    items: &[crate::pip_bounds::PipMenuItem],
) -> Vec<u8> {
    let mut buf = vec![0u8; width as usize * height as usize * 4];
    fill_pip_overlay_rect(
        &mut buf,
        width,
        height,
        0,
        0,
        width as i32,
        height as i32,
        [18, 18, 22, 235],
    );
    for item in items {
        let x0 = item.bounds.left - bounds.left + 6;
        let y0 = item.bounds.top - strip_top + 6;
        let x1 = item.bounds.right - bounds.left - 6;
        let y1 = item.bounds.bottom - strip_top - 6;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (card, icon) = match item.kind {
            crate::pip_bounds::PipMenuKind::Close => ([132, 42, 42, 245], [255, 255, 255, 255]),
            crate::pip_bounds::PipMenuKind::Expand => ([42, 90, 138, 245], [255, 255, 255, 255]),
            crate::pip_bounds::PipMenuKind::Action(_) => ([62, 62, 72, 245], [240, 240, 240, 255]),
        };
        fill_pip_overlay_rect(&mut buf, width, height, x0, y0, x1, y1, card);
        let cx = (x0 + x1) / 2;
        let cy = (y0 + y1) / 2;
        let radius = ((x1 - x0).min(y1 - y0) / 5).clamp(4, 14);
        match item.kind {
            crate::pip_bounds::PipMenuKind::Close => {
                for offset in -radius..=radius {
                    for t in -2..=2 {
                        fill_pip_overlay_rect(
                            &mut buf,
                            width,
                            height,
                            cx + offset + t,
                            cy + offset,
                            cx + offset + t + 1,
                            cy + offset + 1,
                            icon,
                        );
                        fill_pip_overlay_rect(
                            &mut buf,
                            width,
                            height,
                            cx + offset + t,
                            cy - offset,
                            cx + offset + t + 1,
                            cy - offset + 1,
                            icon,
                        );
                    }
                }
            }
            crate::pip_bounds::PipMenuKind::Expand => {
                let arm = (radius * 2 / 3).max(3);
                for delta in 0..arm {
                    fill_pip_overlay_rect(
                        &mut buf,
                        width,
                        height,
                        cx - radius,
                        cy - radius + delta,
                        cx - radius + arm,
                        cy - radius + delta + 2,
                        icon,
                    );
                    fill_pip_overlay_rect(
                        &mut buf,
                        width,
                        height,
                        cx + radius - arm,
                        cy + radius - 2 - delta,
                        cx + radius,
                        cy + radius - delta,
                        icon,
                    );
                }
            }
            crate::pip_bounds::PipMenuKind::Action(_) => {
                let r = radius * 2 / 3;
                fill_pip_overlay_rect(
                    &mut buf,
                    width,
                    height,
                    cx - r,
                    cy - r,
                    cx + r,
                    cy + r,
                    icon,
                );
                fill_pip_overlay_rect(
                    &mut buf,
                    width,
                    height,
                    cx - r / 2,
                    cy - r / 2,
                    cx + r / 2,
                    cy + r / 2,
                    card,
                );
            }
        }
    }
    buf
}

impl Default for AtmsState {
    fn default() -> Self {
        Self::new()
    }
}

/// Which interface a [`AtmsService`] is answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtmsInterface {
    /// `android.app.IActivityManager`.
    ActivityManager,
    /// `android.app.IActivityTaskManager`.
    ActivityTaskManager,
    /// `android.app.IActivityClientController`.
    ClientController,
}

pub(crate) struct InjectedBroadcast {
    pub matched: i32,
    pub deliveries: Vec<crate::host::PendingDelivery>,
    pub manifest_receivers: Vec<crate::ams::PendingManifestReceiver>,
    /// Manifest receivers whose process must first finish another delivery.
    pub waiting: usize,
}

pub(crate) struct BroadcastCandidates {
    pub dynamic: Vec<crate::ams::PendingReceiver>,
    pub manifest: Vec<crate::ams::PendingManifestReceiver>,
    /// Manifest receivers whose process must first finish another delivery.
    pub waiting: Vec<crate::ams::PendingManifestReceiver>,
}

impl AtmsState {
    /// Host-initiated HOME launch (`ACTION_MAIN` + `CATEGORY_HOME`): starts the
    /// installed HOME activity, pauses a displaced foreground activity with
    /// `userLeaving=true`, and queues the pending resumes.
    pub fn launch_home(&mut self) -> Result<i32> {
        let mut intent = crate::ams::IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.HOME".into()],
            ..Default::default()
        };
        // Several packages can declare a HOME activity (CTS stubs do). Android
        // resolves through the preferred home; prefer the session launcher
        // when present and otherwise take the first manifest match instead of
        // treating HOME as ambiguous.
        let mut candidates = self.ams.manifests.matching_activities(&intent);
        let home_component = if let Some(index) = candidates
            .iter()
            .position(|c| c.package == crate::modules::launcher::LAUNCHER_PACKAGE)
        {
            let component = candidates.remove(index);
            intent.component = Some((component.package.clone(), component.class.clone()));
            Some(component)
        } else {
            let component = candidates.into_iter().next();
            if let Some(component) = &component {
                intent.component = Some((component.package.clone(), component.class.clone()));
            }
            component
        };
        let top = self.foreground_activity_index();
        let code = self
            .ams
            .start_activity_from_host(&intent, 0x1020_0000, 0, 0)?;
        self.home_leave_target = None;
        let top_displaced = top.filter(|index| {
            let record = &self.activities[*index];
            if record.finished
                || !matches!(
                    record.lifecycle,
                    ActivityLifecycle::Resumed | ActivityLifecycle::Started
                )
            {
                return false;
            }
            !home_component.as_ref().is_some_and(|home| {
                self.package_for_activity(record) == home.package
                    && record.activity == home.class
            })
        });
        let mut auto_entered = false;
        if let Some(index) = top_displaced {
            let token = self.activities[index].token;
            let auto_enter = (self.activities[index].resumed
                || self.activities[index].lifecycle == ActivityLifecycle::Resumed)
                && self.can_auto_enter_pip(index, token);
            if auto_enter {
                let params = self
                    .pip
                    .params
                    .get(&token)
                    .cloned()
                    .unwrap_or_else(PipParams::empty);
                auto_entered =
                    self.pin_activity_in_picture_in_picture(index, token, &params, true, true)?;
            }
            if !auto_entered
                && !self
                    .pip
                    .pinned
                    .as_ref()
                    .is_some_and(|pinned| pinned.token == token)
            {
                self.home_leave_target = Some(token);
            }
        }
        self.enqueue_pending_resumes();
        Ok(code)
    }
}

/// `IActivityManager` / `IActivityTaskManager` / `IActivityClientController`.
pub struct AtmsService {
    interface: AtmsInterface,
    state: Arc<Mutex<AtmsState>>,
    wiring: Wiring,
    orientation_targets: Arc<Mutex<std::collections::VecDeque<OrientationTarget>>>,
}

impl AtmsService {
    /// Wrap shared ATMS state.
    #[must_use]
    pub fn new(interface: AtmsInterface, state: Arc<Mutex<AtmsState>>, wiring: Wiring) -> Self {
        let orientation_targets = {
            if let Ok(mut state) = state.lock() {
                state.controller_binder = wiring.controller.0;
                state.provider_binder = wiring.content_provider.0;
                Arc::clone(&state.orientation_targets)
            } else {
                Arc::new(Mutex::new(std::collections::VecDeque::new()))
            }
        };
        Self {
            interface,
            state,
            wiring,
            orientation_targets,
        }
    }

    /// Shared queue of resolved orientation targets for the process loop.
    #[must_use]
    pub fn orientation_targets(&self) -> Arc<Mutex<std::collections::VecDeque<OrientationTarget>>> {
        Arc::clone(&self.orientation_targets)
    }

    /// `IActivityManager.getContentProvider` / `getContentProviderExternal`.
    ///
    /// The registry of Rust providers ([`crate::provider::ProviderRegistry`])
    /// decides the answer; an unknown authority records a miss and returns
    /// `None`, which the caller turns into the `null` holder Android returns.
    /// The provider in the holder is the local `IContentProvider` binder
    /// `ServiceHost` dispatches to, and the connection is the real
    /// `ContentProviderConnection` token the framework writes back on release.
    fn check_content_provider_permission(
        &self,
        declared: &crate::ams::DeclaredProvider,
        state: &AtmsState,
    ) -> Result<()> {
        let calling_uid = raydo_parcel::calling_uid();
        if calling_uid == 0 || calling_uid % 100_000 == crate::permissions::SYSTEM_UID {
            return Ok(());
        }
        let provider_uid = state
            .ams
            .manifests
            .package(&declared.package)
            .map_or(crate::pms::FIXTURE_UID, |package| package.uid);
        if calling_uid as i32 == provider_uid {
            return Ok(());
        }
        let holds = |permission: &str| {
            permission.is_empty()
                || state.check_permission_for_uid(permission, calling_uid as i32) == 0
        };
        if declared.exported
            && (holds(&declared.read_permission) || holds(&declared.write_permission))
        {
            return Ok(());
        }
        let package = state.ams.pms.as_ref().and_then(|pms| {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .name_for_uid(calling_uid as i32)
        });
        let granted = package.zip(state.uri_grants.as_ref()).is_some_and(|(package, store)| {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .holds_authority(&package, &declared.authority)
        });
        if granted {
            return Ok(());
        }
        let reason = if declared.exported {
            format!(
                "requires {} or {}",
                declared.read_permission, declared.write_permission
            )
        } else {
            format!("that is not exported from UID {provider_uid}")
        };
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!(
                "Permission Denial: opening provider {} from (uid={calling_uid}) {reason}",
                declared.class
            ),
        ))
    }

    fn content_provider_holder(
        &self,
        method: &str,
        authority: &str,
        caller: &str,
        caller_thread: u64,
        user_id: i32,
        enforce_permission: bool,
        state: &mut AtmsState,
    ) -> Result<Option<Parcelable>> {
        if let Some(entry) = state.provider_registry.acquire(method, authority, caller) {
            let app = crate::pms::AppInfo::hello_views_fallback(std::path::Path::new(&format!(
                "{}.apk",
                entry.package
            )));
            let provider_info = crate::pms::ProviderInfo {
                name: entry.class.clone(),
                package_name: entry.package.clone(),
                authority: entry.authority.clone(),
                process_name: entry.process_name.clone(),
                read_permission: entry.read_permission.clone(),
                write_permission: entry.write_permission.clone(),
                exported: entry.exported,
                grant_uri_permissions: entry.grant_uri_permissions,
                init_order: entry.init_order,
                meta_data: Vec::new(),
                attribution_tags: None,
            }
            .to_parcelable(&app);
            // `ContentProviderHolder.writeToParcel` (API 34):
            // `info.writeToParcel` (no marker), provider `writeStrongBinder`,
            // connection `writeStrongBinder`, `noReleaseNeeded`, `mLocal`.
            return Ok(Some(Parcelable::ordered(
                "android.app.ContentProviderHolder",
                vec![
                    Value::Parcelable(provider_info),
                    Value::Binder(Some(raydo_parcel::BinderId(entry.binder))),
                    Value::Binder(if entry.connection != 0 {
                        Some(raydo_parcel::BinderId(entry.connection))
                    } else {
                        None
                    }),
                    Value::Int(i32::from(entry.no_release_needed)),
                    // The provider is served in this process, so `mLocal` is true.
                    Value::Int(1),
                ],
            )));
        }
        if enforce_permission {
            if let Some(declared) = state.ams.manifests.resolve_provider(authority) {
                self.check_content_provider_permission(&declared, state)?;
            }
        }
        if let Some(entry) = state.guest_providers.get(authority) {
            return Ok(Some(guest_provider_holder_parcelable(entry)));
        }
        if let Some(published) = state
            .ams
            .get_content_provider(authority)
            .filter(|record| record.binder != 0)
        {
            let app = crate::pms::AppInfo::hello_views_fallback(std::path::Path::new(&format!(
                "{}.apk",
                published.package
            )));
            let provider_info = crate::pms::ProviderInfo {
                name: published.class.clone(),
                package_name: published.package.clone(),
                authority: published.authority.clone(),
                process_name: published.package.clone(),
                read_permission: String::new(),
                write_permission: String::new(),
                exported: true,
                grant_uri_permissions: true,
                init_order: published.init_order,
                meta_data: Vec::new(),
                attribution_tags: None,
            }
            .to_parcelable(&app);
            return Ok(Some(Parcelable::ordered(
                "android.app.ContentProviderHolder",
                vec![
                    Value::Parcelable(provider_info),
                    Value::Binder(Some(raydo_parcel::BinderId(published.binder))),
                    Value::Binder(None),
                    Value::Int(1),
                    Value::Int(i32::from(caller == published.package)),
                ],
            )));
        }
        let Some(declared) = state.ams.manifests.resolve_provider(authority) else {
            return Ok(None);
        };
        let caller_tag = process_tag_of(caller_thread);
        let caller_process = state
            .process(caller_tag)
            .map(|process| process.process_name.clone())
            .filter(|name| !name.is_empty())
            .or_else(|| {
                (caller_tag == 0)
                    .then(|| state.primary_package.clone())
                    .flatten()
                    .filter(|package| {
                        declared.process_name == *package || declared.process_name == declared.package
                    })
            })
            .unwrap_or_default();
        if !caller_process.is_empty() && declared.process_name == caller_process {
            return Ok(Some(declared_provider_holder(&declared, state, true)));
        }
        state.add_provider_waiter(authority, caller_thread, user_id);
        state.ams.request_provider_process(
            &declared.package,
            &declared.class,
            &declared.process_name,
        );
        Ok(Some(declared_provider_holder(&declared, state, false)))
    }
}

fn guest_provider_holder_parcelable(entry: &GuestProvider) -> Parcelable {
    Parcelable::ordered(
        "android.app.ContentProviderHolder",
        vec![
            Value::Parcelable(entry.info.clone()),
            Value::Binder(Some(raydo_parcel::BinderId(entry.binder))),
            Value::Binder(None),
            Value::Int(1),
            Value::Int(0),
        ],
    )
}

fn declared_provider_holder(
    declared: &crate::ams::DeclaredProvider,
    state: &AtmsState,
    local: bool,
) -> Parcelable {
    let uid = state
        .ams
        .manifests
        .package(&declared.package)
        .map_or(crate::pms::FIXTURE_UID, |package| package.uid);
    let app = crate::pms::AppInfo::for_package(&declared.package, uid, &declared.process_name);
    let info = crate::pms::ProviderInfo {
        name: declared.class.clone(),
        package_name: declared.package.clone(),
        authority: declared.authority.clone(),
        process_name: declared.process_name.clone(),
        read_permission: declared.read_permission.clone(),
        write_permission: declared.write_permission.clone(),
        exported: declared.exported,
        grant_uri_permissions: declared.grant_uri_permissions,
        init_order: declared.init_order,
        meta_data: Vec::new(),
        attribution_tags: None,
    }
    .to_parcelable(&app);
    Parcelable::ordered(
        "android.app.ContentProviderHolder",
        vec![
            Value::Parcelable(info),
            Value::Binder(None),
            Value::Binder(None),
            Value::Int(0),
            Value::Int(i32::from(local)),
        ],
    )
}

impl AtmsService {
    /// The ATMS state this service answers from (shared with every other user of
    /// the same wiring).
    ///
    /// The state now owns more than the lifecycle stream: the process/attach
    /// records and the [`crate::provider::ProviderRegistry`] that
    /// `getContentProvider` answers from. A decorator that wraps this service
    /// (the runtime's attach recorder) must reuse this `Arc` instead of a fresh
    /// [`AtmsState`], or the served provider set silently disappears.
    #[must_use]
    pub fn shared_state(&self) -> Arc<Mutex<AtmsState>> {
        Arc::clone(&self.state)
    }

    /// The structured record of every content-provider transaction this service
    /// has answered, oldest first — including `getContentProvider` misses (an
    /// unknown authority is a real answer with `hit: false`, not an error).
    #[must_use]
    pub fn provider_lookups(&mut self) -> Vec<crate::provider::ProviderLookup> {
        self.state
            .lock()
            .map(|state| state.provider_registry.lookups().to_vec())
            .unwrap_or_default()
    }

    /// MPROC4 step 3b: record that process `tag` exists (its guest connected).
    ///
    /// The uid is the uid already recorded for that package, else `0` (never a
    /// guessed uid).
    pub fn note_process_name(&mut self, tag: u32, name: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.note_process_name(tag, name);
        }
    }

    pub fn note_guest_pid(&mut self, tag: u32, guest_pid: i32) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(process) = state.process_mut(tag) {
                process.guest_pid = guest_pid;
            }
        }
    }

    pub fn note_process_started(&mut self, tag: u32, package: &str, uid: i32, pid: i32) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.process_started(tag, package, uid, pid);
    }

    /// Record a host-minted activity token the peer handed the guest.
    pub fn note_host_minted_activity_token(&mut self, token: u64) {
        if let Ok(mut state) = self.state.lock() {
            state.note_host_minted_activity_token(token);
        }
    }

    /// See [`AtmsState::foreground_chain`].
    #[must_use]
    pub fn foreground_chain(&self, tag: u32, token: u64) -> Vec<u64> {
        self.state
            .lock()
            .map(|state| state.foreground_chain(tag, token))
            .unwrap_or_default()
    }

    /// See [`AtmsState::is_activity_finished`].
    #[must_use]
    pub fn is_activity_finished(&self, token: u64) -> bool {
        self.state
            .lock()
            .map(|state| state.is_activity_finished(token))
            .unwrap_or(false)
    }

    /// Whether the primary guest's local launch for the start just recorded must
    /// schedule its own `PauseActivityItem(autoEnteringPip=true)`.
    pub fn take_local_launch_auto_pip(&mut self, tag: u32) -> bool {
        self.state
            .lock()
            .map(|mut state| state.take_local_launch_auto_pip(tag))
            .unwrap_or(false)
    }

    /// MPROC7: the launch recorded for `package` that the host still owes,
    /// as `(placeholder token, activity class)`.
    #[must_use]
    pub fn pending_launch_for(&self, tag: u32, package: &str) -> Option<(u64, String)> {
        let state = self.state.lock().ok()?;
        state
            .ams
            .pending_launch_for_tag(tag, package)
            .map(|launch| (launch.token, launch.class.clone()))
    }

    /// MPROC5c: record that process `tag` is gone (idle kill, crash, transport
    /// disconnect): its `ProcessRecord` and per-process records go with it.
    pub fn note_process_died(&mut self, tag: u32) {
        if let Ok(mut state) = self.state.lock() {
            state.process_died(tag);
        }
    }

    pub fn take_pending_reverse_deliveries(&mut self) -> Vec<PendingDelivery> {
        let reverse = {
            let Ok(mut state) = self.state.lock() else {
                return Vec::new();
            };
            std::mem::take(&mut state.pending_reverse_calls)
        };
        let mut deliveries = Vec::new();
        for (target, interface, method, values) in reverse {
            let Some(info) = raydo_aidl::lookup_by_name(&interface, &method) else {
                continue;
            };
            let Ok(data) = crate::codec::build_request(&interface, info, &values) else {
                continue;
            };
            deliveries.push(PendingDelivery {
                target: raydo_parcel::BinderId(target),
                interface,
                code: info.code,
                method,
                data,
            });
        }
        deliveries
    }

    /// MPROC5c: the processes the idle kill may take
    /// (`tag`, package, idle milliseconds).
    #[must_use]
    pub fn idle_processes(&self, idle: std::time::Duration) -> Vec<(u32, String, u64)> {
        self.state
            .lock()
            .map(|state| state.idle_processes(idle))
            .unwrap_or_default()
    }

    /// MPROC5c: when the next idle process reaches `idle` (the launcher's wake).
    #[must_use]
    pub fn next_idle_deadline(&self, idle: std::time::Duration) -> Option<std::time::Instant> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.next_idle_deadline(idle))
    }

    /// MPROC4 step 3b: the processes this session has (one `ProcessRecord` per
    /// app process tag), as `(tag, package, uid, pid, app_thread, attached)`.
    #[must_use]
    pub fn process_list(&self) -> Vec<(u32, String, i32, i32, Option<u64>, bool)> {
        self.state
            .lock()
            .map(|state| state.process_list())
            .unwrap_or_default()
    }

    /// MPROC4 step 3b: drain the spawn requests the resolution paths recorded
    /// (`startActivity`/`startService`/`bindService`). The launcher owns the
    /// processes, so it is the one that turns a request into a guest.
    pub fn take_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        self.state
            .lock()
            .map(|mut state| state.ams.take_spawn_requests())
            .unwrap_or_default()
    }

    /// The attached process record, if any: `(app thread binder id, attach
    /// seq, package)` (T-43 restore re-seed).
    #[must_use]
    pub fn attached_process(&self) -> Option<(u64, i64, String)> {
        self.state.lock().ok().and_then(|s| {
            s.process(0).map(|p| {
                (
                    p.app_thread.unwrap_or(0),
                    p.attach_seq,
                    p.package_name.clone(),
                )
            })
        })
    }

    /// Re-create the `attachApplication` record after a snapshot restore.
    ///
    /// The snapshot carries the restored heap but not the in-process ATMS
    /// state, so without this `finishAttachApplication` reports
    /// `finishAttachApplication before attachApplication`. The record is the
    /// same one the boot's real `attach` produced.
    pub fn seed_attach(&mut self, app_thread: u64, seq: i64, package: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.attach_application(app_thread, seq, package);
        }
    }

    /// SYSUI3A: name the session's primary process (tag 0).
    ///
    /// `ServiceHost::seed_primary_package` is the seam the launcher uses; it is
    /// the same fact ADR-0029 gives the host for every launch fact it builds
    /// (the launcher knows what it started).
    pub fn set_primary_package(&mut self, package: &str) -> bool {
        self.state
            .lock()
            .map(|mut s| s.set_primary_package(package))
            .unwrap_or(false)
    }

    /// Name the session's primary launcher `(package, class)` for tag-0 task tracking.
    pub fn set_primary_activity(&mut self, package: &str, class: &str) -> bool {
        self.state
            .lock()
            .map(|mut s| s.set_primary_activity(package, class))
            .unwrap_or(false)
    }

    /// Host-initiated HOME launch (`ACTION_MAIN` + `CATEGORY_HOME`).
    ///
    /// Stock API 34 behavior: a resumed foreground activity with
    /// `setAutoEnterEnabled(true)` enters PiP before HOME shows; otherwise the
    /// activity receives a `userLeaving=true` pause so `onUserLeaveHint` /
    /// `onPictureInPictureRequested` may enter PiP, then stops normally.
    /// Fails honestly (`IllegalState`) when no HOME activity is installed.
    pub fn launch_home(&mut self) -> Result<i32> {
        let state = self.shared_state();
        let mut state = state.lock().unwrap();
        state.launch_home()
    }

    /// Whether any installed activity resolves `ACTION_MAIN` + `CATEGORY_HOME`.
    #[must_use]
    pub fn has_home_activity(&self) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        let intent = crate::ams::IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.HOME".into()],
            ..Default::default()
        };
        !state.ams.manifests.matching_activities(&intent).is_empty()
    }

    /// The seeded primary package (tests/inspection).
    #[must_use]
    pub fn primary_package(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.primary_package().map(str::to_string))
    }

    /// Seed the component table `startActivity` resolves against (W38).
    ///
    /// The host's ATMS state starts empty, so a component launch decoded from
    /// `IActivityTaskManager.startActivity` resolved to `START_NOT_FOUND` even
    /// when the APK declared the target. The launcher calls this once, before
    /// the guest boots, with the same APK it installs in the PMS.
    pub fn seed_manifest_from_apk(&mut self, apk: &std::path::Path) -> Result<()> {
        self.seed_manifest_from_apk_with_uid(apk, crate::pms::FIXTURE_UID)
    }

    /// [`Self::seed_manifest_from_apk`] with the uid the package manager
    /// assigned. MPROC1: every installed package's manifest record must carry
    /// its **own** uid, because that uid decides which guest process an
    /// `android:process` declaration / component belongs to.
    pub fn seed_manifest_from_apk_with_uid(
        &mut self,
        apk: &std::path::Path,
        uid: i32,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.ams.manifests.add_apk(apk, uid)
    }

    /// Seed the component table from a base APK and its split APKs.
    pub fn set_gl_es_version(&self, version: i32) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).gl_es_version = version;
    }

    pub fn seed_manifest_from_apks(
        &mut self,
        base: &std::path::Path,
        splits: &[std::path::PathBuf],
    ) -> Result<()> {
        self.seed_manifest_from_apks_with_uid(base, splits, crate::pms::FIXTURE_UID)
    }

    /// Seed the component table from a base APK and its split APKs under `uid`.
    pub fn seed_manifest_from_apks_with_uid(
        &mut self,
        base: &std::path::Path,
        splits: &[std::path::PathBuf],
        uid: i32,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.ams.manifests.add_package_apks(base, splits, uid)
    }

    /// Remove a hot-detached extra package's manifest entries from ATMS.
    pub fn remove_manifest_package(&mut self, package: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        state.ams.manifests.remove_package(package)
    }

    /// Refuse a synthetic host manifest that collides in the activity table.
    pub fn check_synthetic_manifest(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<()> {
        let state = self.state.lock().unwrap();
        state.ams.manifests.check_synthetic_manifest(manifest, uid)
    }

    /// Seed a synthetic host manifest in the activity manifest table.
    pub fn seed_synthetic_manifest(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.ams.manifests.add_synthetic_manifest(manifest, uid)
    }

    /// Remove a synthetic manifest only when its uid matches.
    pub fn remove_synthetic_manifest(&mut self, package: &str, uid: i32) -> bool {
        let mut state = self.state.lock().unwrap();
        state.ams.manifests.remove_package_if_uid(package, uid)
    }

    /// Replay a previously missed intent saved by `CapabilityPromptState`
    /// once the missing module (e.g. `system.settings`) has been attached.
    pub fn replay_saved_intent(&mut self, intent_id: u64) -> Result<i32> {
        let mut state = self.state.lock().unwrap();
        let code = state.ams.replay_saved_intent(intent_id)?;
        state.enqueue_pending_resumes();
        Ok(code)
    }

    /// Deliver a host-initiated deep link (`ACTION_VIEW`) to a matching
    /// installed activity, via `onNewIntent` or fresh launch.
    pub fn open_url(
        &mut self,
        url: &str,
        package: Option<&str>,
        mime_type: Option<&str>,
        flags: i32,
    ) -> Result<crate::ams::OpenUrlOutcome> {
        let mut state = self.state.lock().unwrap();
        let outcome = state.ams.open_url(url, package, mime_type, flags)?;
        state.enqueue_pending_resumes();
        if outcome.delivery == crate::ams::OpenUrlDelivery::NewIntent {
            if let Some(top) = state.top_process.as_ref() {
                top.store(
                    process_tag_of(outcome.token),
                    std::sync::atomic::Ordering::Release,
                );
            }
        }
        Ok(outcome)
    }

    /// `am start` into the running session ([`crate::ams::AmsState::start_activity_from_shell`]).
    pub fn start_activity_from_shell(
        &mut self,
        intent: &crate::ams::IntentFacts,
    ) -> Result<std::result::Result<crate::ams::ShellStartOutcome, crate::ams::ShellStartError>>
    {
        let mut state = self.state.lock().unwrap();
        let outcome = state.ams.start_activity_from_shell(intent)?;
        state.enqueue_pending_resumes();
        if let Ok(started) = &outcome {
            if started.start_result != crate::ams::START_SUCCESS {
                if let Some(top) = state.top_process.as_ref() {
                    top.store(
                        process_tag_of(started.token),
                        std::sync::atomic::Ordering::Release,
                    );
                }
            }
        }
        Ok(outcome)
    }

    /// See [`crate::ams::AmsState::activity_stack`].
    pub fn activity_stack(&mut self) -> Vec<(i32, Vec<(String, String)>)> {
        self.state.lock().unwrap().ams.activity_stack()
    }

    /// Return the session's current night mode (`MODE_NIGHT_*`).
    pub fn night_mode(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .uimode
            .as_ref()
            .map(|u| u.lock().unwrap_or_else(|e| e.into_inner()).night_mode)
            .unwrap_or(crate::declared::MODE_NIGHT_NO)
    }

    /// The broadcast candidates skipped since `from`, as `reason` lines.
    pub(crate) fn broadcast_skips_since(&mut self, from: usize) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state
            .ams
            .broadcast_skips
            .iter()
            .skip(from)
            .map(|skip| {
                format!(
                    "{}{}: {}",
                    skip.receiver_package,
                    skip.receiver_class
                        .as_ref()
                        .map(|class| format!("/{class}"))
                        .unwrap_or_default(),
                    skip.reason
                )
            })
            .collect()
    }

    /// The dynamic receiver registrations recorded so far, oldest first, with
    /// the decoded `IntentFilter` facts (W28).
    #[must_use]
    pub fn receiver_registrations(&mut self) -> Vec<ReceiverRegistration> {
        self.state
            .lock()
            .map(|state| state.receiver_registrations.clone())
            .unwrap_or_default()
    }

    /// Deliver a broadcast the **host** originates (a service module's control
    /// op: an incoming SMS, an adapter state change).
    ///
    /// The intent goes through the same `AmsState::broadcast` matching a guest
    /// broadcast uses, so only registered, matching receivers are reached. Every
    /// queued match becomes an `IIntentReceiver.performReceive` delivery (a
    /// manifest receiver is reported, not fabricated). Returns the match count
    /// and the deliveries the caller must enqueue.
    pub fn inject_broadcast(
        &mut self,
        intent: &crate::ams::IntentFacts,
    ) -> Result<(i32, Vec<crate::host::PendingDelivery>)> {
        let mut state = self.state.lock().unwrap();
        state.ams.expire_ordered_broadcasts(std::time::Instant::now());
        let before = state.ams.pending_receivers.len();
        let matched = state.ams.broadcast(
            intent,
            0,
            0,
            None,
            &crate::ams::BroadcastSender::system(),
        )?;
        let new_dynamic = state.ams.pending_receivers.split_off(before);
        let deliveries = encode_receiver_deliveries(&mut state, new_dynamic);
        Ok((matched, deliveries))
    }

    /// Deliver a broadcast with an explicit authenticated sender.
    pub(crate) fn inject_broadcast_from_candidates(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
    ) -> Result<BroadcastCandidates> {
        let mut state = self.state.lock().unwrap();
        state.ams.expire_ordered_broadcasts(std::time::Instant::now());
        let dynamic_before = state.ams.pending_receivers.len();
        let manifest_before = state.ams.pending_manifest_receivers.len();
        let waiting_before = state.ams.waiting_broadcasts();
        state.ams.broadcast(intent, 0, 0, None, sender)?;
        let dynamic = state.ams.pending_receivers.split_off(dynamic_before);
        let manifest = state.ams.pending_manifest_receivers.split_off(manifest_before);
        let waiting = state.ams.waiting_manifest_receivers(waiting_before);
        Ok(BroadcastCandidates {
            dynamic,
            manifest,
            waiting,
        })
    }

    pub(crate) fn inject_broadcast_from(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
    ) -> Result<InjectedBroadcast> {
        self.inject_broadcast_from_with_permissions(sender, intent, &[])
    }

    pub(crate) fn inject_broadcast_from_with_permissions(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
        required_permissions: &[String],
    ) -> Result<InjectedBroadcast> {
        let mut state = self.state.lock().unwrap();
        state.ams.expire_ordered_broadcasts(std::time::Instant::now());
        let dynamic_before = state.ams.pending_receivers.len();
        let manifest_before = state.ams.pending_manifest_receivers.len();
        let waiting_before = state.ams.waiting_broadcasts();
        let matched = state.ams.broadcast_with_options(
            intent,
            0,
            0,
            None,
            sender,
            crate::ams::BroadcastOptions {
                required_permissions,
                ..Default::default()
            },
        )?;
        state.ams.start_injected_broadcasts(waiting_before);
        let new_dynamic = state.ams.pending_receivers.split_off(dynamic_before);
        let new_manifest = state.ams.pending_manifest_receivers.split_off(manifest_before);
        let waiting = state.ams.waiting_manifest_receivers(waiting_before).len();
        let deliveries = encode_receiver_deliveries(&mut state, new_dynamic);
        let mut manifest_receivers = Vec::new();
        for receiver in new_manifest {
            if state.attached_thread_for_package(&receiver.package).is_none() {
                state.log_event(
                    "ActivityManagerBroadcast",
                    raydo_protocol::LogLevel::Warn,
                    format!(
                        "manifest receiver {}/{} waiting for the package process",
                        receiver.package, receiver.class
                    ),
                );
                state.ams.request_process_for_package(
                    &receiver.package,
                    &receiver.class,
                    "broadcast",
                );
                state.deferred_manifest_receivers.push(receiver);
            } else {
                manifest_receivers.push(receiver);
            }
        }
        Ok(InjectedBroadcast {
            matched,
            deliveries,
            manifest_receivers,
            waiting,
        })
    }

    /// Record a dynamic receiver registration that the runtime's AMS already
    /// accepted (the session's one `registerReceiver`), so a broadcast the
    /// **system** originates is matched by the same receiver.
    pub fn register_receiver(
        &mut self,
        receiver: u64,
        package: &str,
        actions: Vec<String>,
        categories: Vec<String>,
        flags: i32,
    ) {
        let mut state = self.state.lock().unwrap();
        state.register_accepted_receiver(receiver_registration_from_parts(
            receiver, package, actions, categories, flags,
        ));
    }

    /// Drop a mirrored registration (the guest unregistered it).
    pub fn unregister_receiver(&mut self, receiver: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        state.unregister_receiver(receiver)
    }

    /// Drain the `IIntentReceiver.performReceive` deliveries the AMS state
    /// queued, whoever queued them.
    ///
    /// `PendingIntent` firing is the second producer: `IIntentSender.send`
    /// replays a `getBroadcast` sender through [`crate::ams::AmsState::broadcast`],
    /// which lands in the same queue a guest `broadcastIntent` uses. The peer's
    /// delivery drain calls this after every transaction and control op, so a
    /// fired sender reaches the app's dynamic receivers exactly like a
    /// host-originated broadcast ([`Self::inject_broadcast`]) does. A *manifest*
    /// receiver has no receiver binder in an Raydo session (there is no process
    /// to instantiate), so it is logged, never fabricated.
    pub fn take_receiver_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        let mut state = self.state.lock().unwrap();
        take_receiver_deliveries(&mut state)
    }

    #[must_use]
    pub fn next_receiver_deadline(&self) -> Option<std::time::Instant> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.ams.next_ordered_broadcast_deadline())
    }

    /// Drain queued `IApplicationThread.scheduleTransaction` lifecycle
    /// deliveries (pause/stop/resume), including any queued by host control
    /// ops (`launch_home`).
    pub fn take_lifecycle_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        let mut state = self.state.lock().unwrap();
        drain_lifecycle_deliveries(&mut state)
    }

    /// Drain the manifest-receiver matches.
    ///
    /// A manifest `<receiver>` is not an `IIntentReceiver`: stock
    /// `BroadcastQueue` asks the **owning process** to instantiate the class
    /// (`IApplicationThread.scheduleReceiver` → `ActivityThread
    /// .handleReceiver`), so the host builds that transaction. Fully-qualified
    /// classes only (the parser already expanded `.Name`), and a match whose
    /// package has no running process is reported here — a device would start
    /// the process, which this host cannot decide on its own.
    pub fn take_manifest_receiver_matches(&mut self) -> Vec<crate::ams::PendingManifestReceiver> {
        let mut state = self.state.lock().unwrap();
        let mut queued = state.ams.take_pending_manifest_receivers();
        queued.extend(std::mem::take(&mut state.deferred_manifest_receivers));
        let mut matches = Vec::new();
        for receiver in queued {
            if !state.ams.manifest_receiver_still_active(&receiver) {
                continue;
            }
            if state.attached_thread_for_package(&receiver.package).is_some() {
                state.grant_intent_uris(&receiver.intent, &receiver.package);
                matches.push(receiver);
                continue;
            }
            let already_deferred = state.deferred_manifest_receivers.iter().any(|pending| {
                pending.package == receiver.package
                    && pending.class == receiver.class
                    && pending.owner_uid == receiver.owner_uid
                    && pending.intent == receiver.intent
            });
            if !already_deferred {
                state.log_event(
                    "ActivityManagerBroadcast",
                    raydo_protocol::LogLevel::Warn,
                    format!(
                        "manifest receiver {}/{} waiting for the package process",
                        receiver.package, receiver.class
                    ),
                );
            }
            state.ams.request_process_for_package(
                &receiver.package,
                &receiver.class,
                "broadcast",
            );
            state.deferred_manifest_receivers.push(receiver);
        }
        matches
    }

    /// [`crate::ams::AmsState::manifest_receiver_undelivered`].
    pub(crate) fn manifest_receiver_undelivered(
        &mut self,
        receiver: &crate::ams::PendingManifestReceiver,
    ) {
        self.state
            .lock()
            .unwrap()
            .ams
            .manifest_receiver_undelivered(receiver);
    }

    /// Whether a receiver delivery waits for the next drain.
    pub(crate) fn has_receiver_deliveries(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.ams.pending_receivers.is_empty() || !state.ams.pending_manifest_receivers.is_empty()
    }

    /// The `IApplicationThread` of the attached process that owns `package`.
    #[must_use]
    pub fn app_thread_for_package(&mut self, package: &str) -> Option<u64> {
        let state = self.state.lock().unwrap();
        state.attached_thread_for_package(package)
    }
}

/// Convert the AMS state's queued receiver matches into `system -> app`
/// deliveries, logging the ones that cannot be delivered.
fn drain_lifecycle_deliveries(state: &mut AtmsState) -> Vec<crate::host::PendingDelivery> {
    let lifecycle = std::mem::take(&mut state.pending_lifecycle_calls);
    let enters = std::mem::take(&mut state.pending_enter_animation_complete);
    let mut calls: Vec<(u32, String, Vec<Value>)> = lifecycle
        .into_iter()
        .map(|call| (call.tag, call.method, call.args))
        .collect();
    for (token, on_top) in std::mem::take(&mut state.pending_top_resumed) {
        let live = state.activities.iter().any(|a| {
            a.token == token && !a.finished && a.lifecycle != ActivityLifecycle::Destroyed
        });
        if live {
            let transaction = crate::client_transaction::client_transaction(
                Some(raydo_parcel::BinderId(token)),
                None,
                vec![crate::client_transaction::top_resumed_item(on_top)],
            );
            calls.push((
                state.activity_tag(token),
                "scheduleTransaction".into(),
                vec![Value::TypedObject(transaction)],
            ));
        }
    }
    for (tag, token) in enters {
        calls.push((
            tag,
            "scheduleEnterAnimationComplete".into(),
            vec![Value::Binder(Some(raydo_parcel::BinderId(token)))],
        ));
    }
    calls
        .into_iter()
        .filter_map(|(tag, name, values)| encode_lifecycle_call(state, tag, &name, values))
        .collect()
}

fn encode_lifecycle_call(
    state: &mut AtmsState,
    tag: u32,
    name: &str,
    values: Vec<Value>,
) -> Option<crate::host::PendingDelivery> {
    if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
        eprintln!(
            "RAYDOATMS deliver tag={tag} method={name} app_thread={:?}",
            state
                .processes
                .iter()
                .find(|p| p.tag == tag)
                .and_then(|p| p.app_thread)
        );
    }
    let Some(app_thread) = state
        .processes
        .iter()
        .find(|p| p.tag == tag)
        .and_then(|p| p.app_thread)
    else {
        state.log_event(
            "ActivityManagerLifecycle",
            raydo_protocol::LogLevel::Warn,
            format!("tag={tag} has no IApplicationThread; {name} not delivered"),
        );
        return None;
    };
    let info = raydo_aidl::lookup_by_name("android.app.IApplicationThread", name)?;
    let Ok(data) = crate::codec::build_request("android.app.IApplicationThread", info, &values) else {
        state.log_event(
            "ActivityManagerLifecycle",
            raydo_protocol::LogLevel::Warn,
            format!("tag={tag} {name} could not be encoded"),
        );
        return None;
    };
    Some(PendingDelivery {
        target: raydo_parcel::BinderId(app_thread),
        interface: "android.app.IApplicationThread".into(),
        code: info.code,
        method: name.to_string(),
        data,
    })
}

fn encode_receiver_deliveries(
    state: &mut AtmsState,
    queued: Vec<crate::ams::PendingReceiver>,
) -> Vec<crate::host::PendingDelivery> {
    let mut deliveries = Vec::new();
    for receiver in queued {
        state.grant_intent_uris(&receiver.intent, &receiver.owner_package);
        match receiver.receiver_delivery() {
            Ok(delivery) => deliveries.push(delivery),
            Err(error) => {
                if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
                    eprintln!(
                        "RAYDOATMS receiver-delivery-failed receiver={:#x} {error}",
                        receiver.receiver
                    );
                }
                state.log_event(
                    "ActivityManagerBroadcast",
                    raydo_protocol::LogLevel::Warn,
                    format!("receiver delivery not encodable: {error}"),
                );
            }
        }
    }
    deliveries
}

fn take_receiver_deliveries(state: &mut AtmsState) -> Vec<crate::host::PendingDelivery> {
    state
        .ams
        .expire_ordered_broadcasts(std::time::Instant::now());
    let queued = state.ams.take_pending_receivers();
    encode_receiver_deliveries(state, queued)
}

pub struct AppTaskService {
    state: Arc<Mutex<AtmsState>>,
    task_id: i32,
    calling_uid: u32,
}

impl AppTaskService {
    pub fn new(state: Arc<Mutex<AtmsState>>, task_id: i32) -> Self {
        Self::new_for_caller(state, task_id, raydo_parcel::calling_uid())
    }

    pub fn new_for_caller(state: Arc<Mutex<AtmsState>>, task_id: i32, calling_uid: u32) -> Self {
        Self {
            state,
            task_id,
            calling_uid,
        }
    }

    fn write_failure(reply: &mut raydo_parcel::Parcel, code: i32, message: String) -> Result<()> {
        crate::exception::write_exception(reply, code, &message).map_err(ServiceError::Parcel)
    }

    fn check_caller(&self, calling_uid: u32) -> std::result::Result<(), (i32, String)> {
        if self.calling_uid == calling_uid
            || calling_uid == crate::permissions::SYSTEM_UID
            || calling_uid == 0
        {
            Ok(())
        } else {
            Err((
                crate::exception::EX_SECURITY,
                format!(
                    "Caller {} does not match caller of getAppTasks(): {calling_uid}",
                    self.calling_uid
                ),
            ))
        }
    }

    fn check_package(
        state: &AtmsState,
        package: &str,
        calling_uid: u32,
    ) -> std::result::Result<(), (i32, String)> {
        if calling_uid == 0
            || calling_uid == crate::permissions::SYSTEM_UID
            || state.ams.package_matches_uid(package, calling_uid)
        {
            Ok(())
        } else {
            Err((
                crate::exception::EX_SECURITY,
                format!("Permission Denial: package={package} does not belong to uid={calling_uid}"),
            ))
        }
    }
}

impl ServiceObject for AppTaskService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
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
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != "android.app.IAppTask" {
            return Ok(false);
        }
        let calling_uid = raydo_parcel::calling_uid();
        if let Err((exception_code, message)) = self.check_caller(calling_uid) {
            Self::write_failure(reply, exception_code, message)?;
            return Ok(true);
        }
        match code {
            1 => {
                let mut state = self.state.lock().unwrap();
                if state.remove_task(self.task_id) {
                    crate::exception::write_no_exception(reply);
                } else {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Unable to find task ID {}", self.task_id),
                    )?;
                }
                Ok(true)
            }
            2 => {
                let state = self.state.lock().unwrap();
                match state.recent_task_info(self.task_id) {
                    Some(info) => {
                        crate::exception::write_no_exception(reply);
                        reply.write_int32(1);
                        parcelable::write_payload(reply, &info)?;
                    }
                    None => Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Unable to find task ID {}", self.task_id),
                    )?,
                }
                Ok(true)
            }
            3 => {
                // `moveToFront(IApplicationThread appThread, String callingPackage)`.
                let _app_thread = data.read_strong_binder()?;
                let package = data.read_string16()?.unwrap_or_default();
                let mut state = self.state.lock().unwrap();
                if let Err((exception_code, message)) =
                    Self::check_package(&state, &package, calling_uid)
                {
                    Self::write_failure(reply, exception_code, message)?;
                    return Ok(true);
                }
                let exists = state.ams.task_by_id(self.task_id).is_some();
                if !exists || !state.move_task_to_front(self.task_id) {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("startActivityFromRecents: Task {} not found.", self.task_id),
                    )?;
                } else {
                    crate::exception::write_no_exception(reply);
                }
                Ok(true)
            }
            4 => {
                // `startActivity(IBinder whoThread, String callingPackage,
                // String callingFeatureId, Intent intent, String resolvedType,
                // Bundle bOptions)`.
                let who_thread = data.read_strong_binder()?;
                let package = data.read_string16()?.unwrap_or_default();
                let _feature = data.read_string16()?;
                let has_intent = data.read_int32()? != 0;
                let intent = if has_intent {
                    let payload = parcelable::read_payload(parcelable::INTENT_CLASS, data)?;
                    Some(crate::ams::IntentFacts::from_parcelable(&payload))
                } else {
                    None
                };
                let mut state = self.state.lock().unwrap();
                if let Err((exception_code, message)) =
                    Self::check_package(&state, &package, calling_uid)
                {
                    Self::write_failure(reply, exception_code, message)?;
                    return Ok(true);
                }
                if !state.ams.tasks.iter().any(|t| t.id == self.task_id) {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Unable to find task ID {}", self.task_id),
                    )?;
                    return Ok(true);
                }
                if who_thread.is_none() {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Bad app thread null".into(),
                    )?;
                    return Ok(true);
                }
                let Some(intent) = intent else {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_NULL_POINTER,
                        "Bad intent null".into(),
                    )?;
                    return Ok(true);
                };
                match state.start_activity_in_task(self.task_id, &intent) {
                    Ok(result) => {
                        crate::exception::write_no_exception(reply);
                        reply.write_int32(result);
                    }
                    Err(ServiceError::Android {
                        code,
                        message,
                    }) => Self::write_failure(reply, code, message)?,
                    Err(other) => return Err(other),
                }
                Ok(true)
            }
            5 => {
                let exclude = data.read_bool()?;
                let mut state = self.state.lock().unwrap();
                if state
                    .ams
                    .set_task_exclude_from_recents(self.task_id, exclude)
                {
                    crate::exception::write_no_exception(reply);
                } else {
                    Self::write_failure(
                        reply,
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Unable to find task ID {}", self.task_id),
                    )?;
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl AtmsService {
    /// Dispatch one transaction while the caller holds the ATMS state lock.
    fn call_locked(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
        state: &mut AtmsState,
    ) -> Result<CallResult> {
        if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
            let token = binder_u64(args.first());
            let known = state.activities.iter().any(|a| a.token == token);
            atms_trace(format!(
                "call {interface}.{} token={token:#x} known={known} known_tokens={:?} args={}",
                method.name,
                state.activities.iter().map(|a| a.token).collect::<Vec<_>>(),
                args.len()
            ));
        }
        let mut deliveries = Vec::new();
        let reply = match (self.interface, method.name.as_str()) {
            (AtmsInterface::ActivityTaskManager, "getAppTasks") => {
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let calling_uid = raydo_parcel::calling_uid();
                if let Err((exception_code, message)) =
                    AppTaskService::check_package(state, package, calling_uid)
                {
                    return Err(ServiceError::android(exception_code, message));
                }
                let task_ids = state.app_task_ids_for(package, calling_uid);
                let mut tasks = Vec::with_capacity(task_ids.len());
                for task_id in task_ids {
                    let binder = self.wiring.nodes.register(
                        "android.app.IAppTask",
                        Box::new(AppTaskService::new_for_caller(
                            Arc::clone(&self.state),
                            task_id,
                            calling_uid,
                        )),
                    );
                    tasks.push(Value::Binder(Some(binder)));
                }
                vec![Value::List(Some(tasks))]
            }
            (AtmsInterface::ActivityTaskManager, "removeRootTasksWithActivityTypes") => {
                // Every Raydo activity is a standard activity in a root task.
                let types = match args.first() {
                    Some(Value::IntArray(Some(types))) => types.clone(),
                    _ => Vec::new(),
                };
                if types.contains(&1) {
                    let task_ids: Vec<i32> =
                        state.ams.tasks.iter().map(|task| task.id).collect();
                    for task_id in task_ids {
                        state.remove_task(task_id);
                    }
                }
                Vec::new()
            }
            (AtmsInterface::ActivityTaskManager, "getTasks")
            | (AtmsInterface::ActivityManager, "getTasks") => {
                let max_num = args.first().and_then(Value::as_int).unwrap_or(0);
                let list = state
                    .running_task_ids(max_num)
                    .into_iter()
                    .filter_map(|task_id| state.running_task_info(task_id))
                    .map(Value::Parcelable)
                    .collect();
                vec![Value::List(Some(list))]
            }
            (AtmsInterface::ActivityTaskManager, "getRecentTasks")
            | (AtmsInterface::ActivityManager, "getRecentTasks") => {
                let max_num = args.first().and_then(Value::as_int).unwrap_or(0);
                let flags = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let items = state
                    .recent_task_ids(max_num, flags)
                    .into_iter()
                    .filter_map(|task_id| state.recent_task_info(task_id))
                    .map(Value::TypedObject)
                    .collect();
                vec![Value::TypedObject(parcelable::parceled_list_of(items))]
            }
            (AtmsInterface::ActivityManager, "checkPermission") => {
                // `IActivityManager.checkPermission(String permission, int pid,
                // int uid)`: AOSP's `ActivityManagerService.checkPermission`
                // delegates to `checkComponentPermission(permission, pid, uid,
                // -1, true)`, i.e. the answer is the **uid's**, not one package's
                // (BINDERPID). `Context.checkCallingPermission` reaches this on
                // the image, so an app's own uid decides the answer.
                let permission = args.first().and_then(Value::as_str).unwrap_or_default();
                let uid = args.get(2).and_then(Value::as_int).unwrap_or(-1);
                let answer = state.check_permission_for_uid(permission, uid);
                vec![Value::Int(answer)]
            }
            (AtmsInterface::ActivityManager, "checkUriPermission")
            | (AtmsInterface::ActivityManager, "checkUriPermissions") => {
                let multiple = method.name == "checkUriPermissions";
                let uri_text = |value: Option<&Value>| -> String {
                    value
                        .and_then(Value::as_parcelable)
                        .and_then(|p| p.field(1))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                let (uid_index, mode_index, user_index) = if multiple {
                    (2, 3, 4)
                } else {
                    (2, 3, 4)
                };
                let uid = args.get(uid_index).and_then(Value::as_int).unwrap_or(-1);
                let mode = args.get(mode_index).and_then(Value::as_int).unwrap_or(0);
                let user_id = args.get(user_index).and_then(Value::as_int).unwrap_or(0);
                let package = state.ams.pms.as_ref().and_then(|pms| {
                    pms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .name_for_uid(uid)
                });
                let check_one = |value: Option<&Value>| -> i32 {
                    let uri = uri_text(value);
                    state.uri_grants.as_ref().map_or(
                        if uid == 0 { 0 } else { -1 },
                        |store| {
                            store
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .check(uid, package.as_deref(), &uri, mode, user_id)
                        },
                    )
                };
                if multiple {
                    let answers = match args.first() {
                        Some(Value::List(Some(items))) => {
                            items.iter().map(|item| check_one(Some(item))).collect()
                        }
                        _ => Vec::new(),
                    };
                    vec![Value::IntArray(Some(answers))]
                } else {
                    vec![Value::Int(check_one(args.first()))]
                }
            }
            (AtmsInterface::ActivityManager, "grantUriPermission") => {
                let target = args.get(1).and_then(Value::as_str).unwrap_or_default();
                let uri = args
                    .get(2)
                    .and_then(Value::as_parcelable)
                    .and_then(|p| p.field(1))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mode = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let user_id = args.get(4).and_then(Value::as_int).unwrap_or(0);
                if !target.is_empty() && !uri.is_empty() {
                    let from_uid = raydo_parcel::calling_uid();
                    let from_package = state
                        .ams
                        .pms
                        .as_ref()
                        .and_then(|pms| {
                            pms.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .name_for_uid(i32::try_from(from_uid).unwrap_or(-1))
                        })
                        .unwrap_or_default();
                    if let Some(store) = state.uri_grants.as_ref() {
                        store
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .grant(
                                uri.to_string(),
                                target.to_string(),
                                from_package,
                                user_id,
                                mode,
                            );
                    }
                }
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "revokeUriPermission") => {
                let target = args.get(1).and_then(Value::as_str);
                let uri = args
                    .get(2)
                    .and_then(Value::as_parcelable)
                    .and_then(|p| p.field(1))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mode = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let user_id = args.get(4).and_then(Value::as_int).unwrap_or(0);
                if let Some(store) = state.uri_grants.as_ref() {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .revoke(target, uri, user_id, mode);
                }
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "forceStopPackage")
            | (AtmsInterface::ActivityManager, "forceStopPackageEvenWhenStopping") => {
                let calling_uid = raydo_parcel::calling_uid();
                let allowed = calling_uid % 100_000 == 2000
                    || state.check_permission_for_uid(
                        "android.permission.FORCE_STOP_PACKAGES",
                        i32::try_from(calling_uid).unwrap_or(-1),
                    ) == 0;
                if !allowed {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: forceStopPackage() from pid={}, uid={calling_uid} requires android.permission.FORCE_STOP_PACKAGES",
                            std::process::id()
                        ),
                    ));
                }
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                state.force_stop_package(package);
                vec![]
            }
            (AtmsInterface::ActivityManager, "killBackgroundProcesses") => {
                let calling_uid = raydo_parcel::calling_uid();
                let uid = i32::try_from(calling_uid).unwrap_or(-1);
                let allowed = calling_uid % 100_000 == 2000
                    || state.check_permission_for_uid(
                        "android.permission.KILL_BACKGROUND_PROCESSES",
                        uid,
                    ) == 0
                    || state.check_permission_for_uid(
                        "android.permission.RESTART_PACKAGES",
                        uid,
                    ) == 0;
                if !allowed {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: killBackgroundProcesses() from pid={}, uid={calling_uid} requires android.permission.KILL_BACKGROUND_PROCESSES",
                            std::process::id()
                        ),
                    ));
                }
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                state.kill_background_processes(package);
                vec![]
            }
            (AtmsInterface::ActivityManager, "attachApplication") => {
                let app_thread = args.first().and_then(Value::as_binder).map(|b| b.0);
                let seq = args.get(1).and_then(Value::as_long).unwrap_or(0);
                // MPROC4 step 3b: the `IApplicationThread` binder carries its
                // owning process tag in the peer's binder id, so the attach lands
                // on the right `ProcessRecord`. The package is the one the
                // process was started for (never a fabricated name).
                let tag = process_tag_of(app_thread.unwrap_or(0));
                state.attach_application_for(tag, app_thread.unwrap_or(0), seq, "");
                vec![]
            }
            (AtmsInterface::ActivityManager, "handleApplicationWtf") => {
                // `handleApplicationWtf(IBinder app, String tag, boolean
                // system, ParcelableCrashInfo crashInfo, int immediateCallerPid)`.
                // Stock AMS shows the crash dialog and returns "should the
                // process be killed". Raydo has no dialog: it records the WTF as
                // a guest log line (so the first error of a crashing app is
                // visible in the Raydo log instead of vanishing) and answers
                // `false`, i.e. keep the process alive — the framework's own
                // default `ApplicationThread` handler
                // (`Thread.setDefaultUncaughtExceptionHandler` →
                // `RuntimeInit`/`LoggingHandler`) has already logged the
                // stack, and killing the guest here would lose the rest of the
                // launch for no fidelity gain.
                let tag = args
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("WTF")
                    .to_string();
                let crash = args.get(3).and_then(Value::as_parcelable);
                let detail = describe_crash_info(crash);
                state.log_event(
                    "ActivityManagerWtf",
                    raydo_protocol::LogLevel::Warn,
                    format!("{tag}: {detail}"),
                );
                vec![Value::Bool(false)]
            }
            (AtmsInterface::ActivityManager, "registerReceiver")
            | (AtmsInterface::ActivityManager, "registerReceiverWithFeature") => {
                // `registerReceiver(IApplicationThread caller, String
                // callerPackage, IIntentReceiver receiver, IntentFilter filter,
                // String permission, int userId, int flags)` (code 18) and
                // `registerReceiverWithFeature(caller, callerPackage,
                // callerFeatureId, receiverId, receiver, filter, permission,
                // userId, flags)` (code 19). Arg order read from the image's
                // `IActivityManager$Stub$Proxy` in `classes.dex`.
                //
                // Raydo keeps no sticky-broadcast store, so the answer is the
                // typed `null` `Intent` — what stock answers when no sticky
                // broadcast matches the filter. The receiver and every decoded
                // `IntentFilter` fact are recorded (W28); nothing is delivered
                // to the guest's `IIntentReceiver`, so no delivery is claimed.
                let with_feature = method.name == "registerReceiverWithFeature";
                let package = args.get(1).and_then(Value::as_str).unwrap_or_default();
                let (receiver_index, filter_index, flags_index, receiver_id) = if with_feature {
                    (
                        4,
                        5,
                        8,
                        args.get(3).and_then(Value::as_str).unwrap_or_default(),
                    )
                } else {
                    (2, 3, 6, "")
                };
                let caller = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let receiver = args
                    .get(receiver_index)
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let filter = args.get(filter_index).and_then(Value::as_parcelable);
                let required_permission = args
                    .get(filter_index + 1)
                    .and_then(Value::as_str)
                    .filter(|permission| !permission.is_empty())
                    .map(str::to_string);
                let flags = args.get(flags_index).and_then(Value::as_int).unwrap_or(0);
                let user_id = args
                    .get(flags_index.wrapping_sub(1))
                    .and_then(Value::as_int)
                    .unwrap_or(0);
                let calling_uid = raydo_parcel::calling_uid();
                if crate::ams::registers_for_another_user(user_id, calling_uid)
                    && state.check_permission_for_uid(
                        "android.permission.INTERACT_ACROSS_USERS_FULL",
                        i32::try_from(calling_uid).unwrap_or(-1),
                    ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: registerReceiver from {package} asks to run as user {user_id} but is calling from uid {calling_uid}; this requires android.permission.INTERACT_ACROSS_USERS_FULL"
                        ),
                    ));
                }
                let mut registration = receiver_registration(
                    receiver,
                    package,
                    receiver_id.to_string(),
                    flags,
                    filter,
                );
                registration.uid = calling_uid;
                registration.required_permission = required_permission;
                let sticky = state.register_receiver(registration)?;
                state.ams.note_receiver_caller(receiver, caller);
                let reply_intent = sticky
                    .map(|intent| intent.to_parcelable())
                    .unwrap_or(Parcelable::Null);
                if receiver != 0 {
                    deliveries.extend(take_receiver_deliveries(state));
                }
                vec![Value::TypedObject(reply_intent)]
            }
            (AtmsInterface::ActivityManager, "unregisterReceiver") => {
                // `unregisterReceiver(IIntentReceiver receiver)`: void. Drop the
                // registration (and the `ams` matching record) so a later
                // broadcast cannot match a receiver that the guest removed.
                let receiver = binder_u64(args.first());
                state.unregister_receiver(receiver);
                deliveries.extend(take_receiver_deliveries(state));
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "finishAttachApplication") => {
                let seq = args.first().and_then(Value::as_long).unwrap_or(0);
                // The calling process is the unfinished attach with this start
                // sequence. Two processes can attach at the same time, so the
                // newest attach is only the fallback (MPROC4 step 3b).
                let tag = state
                    .processes
                    .iter()
                    .filter(|p| !p.attached)
                    .max_by_key(|p| (p.attach_seq == seq, p.attach_seq))
                    .map(|p| p.tag)
                    .unwrap_or(0);
                let data = state.finish_attach_application_for(tag, seq)?;
                if tag == 0 {
                    state.queue_bind_application(&data);
                }
                vec![]
            }
            (AtmsInterface::ActivityManager, "getContentProvider") => {
                // The framework calls this as `(caller, context.getOpPackageName(),
                // name, userId, stable)`, so the requested authority is the
                // *second* string argument. Reading the first returned
                // `dev.acos.fixtures.counter` for the `settings` lookup,
                // `ContentResolver.acquireProvider` got `null`, and
                // `Settings$NameValueCache` NPE'd before `Activity.onCreate`.
                let caller_thread = binder_u64(args.first());
                let caller = args.get(1).and_then(Value::as_str).unwrap_or_default();
                let authority = args.get(2).and_then(Value::as_str).unwrap_or_default();
                let user_id = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let holder = self.content_provider_holder(
                    "getContentProvider",
                    authority,
                    caller,
                    caller_thread,
                    user_id,
                    true,
                    state,
                )?;
                vec![match holder {
                    Some(h) => Value::TypedObject(h),
                    None => Value::TypedObject(Parcelable::Null),
                }]
            }
            (AtmsInterface::ActivityManager, "getContentProviderExternal") => {
                // `getContentProviderExternal(String name, int userId,
                // IBinder token, String callingPackage)`.
                let calling_uid = raydo_parcel::calling_uid();
                let app_id = calling_uid % 100_000;
                let allowed = matches!(app_id, 0 | 1000 | 2000)
                    || state.check_permission_for_uid(
                        "android.permission.ACCESS_CONTENT_PROVIDERS_EXTERNALLY",
                        i32::try_from(calling_uid).unwrap_or(-1),
                    ) == 0;
                if !allowed {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: getContentProviderExternal() from uid={calling_uid} requires android.permission.ACCESS_CONTENT_PROVIDERS_EXTERNALLY"
                        ),
                    ));
                }
                let authority = args.first().and_then(Value::as_str).unwrap_or_default();
                let caller = args.get(3).and_then(Value::as_str).unwrap_or_default();
                let user_id = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let holder = self.content_provider_holder(
                    "getContentProviderExternal",
                    authority,
                    caller,
                    0,
                    user_id,
                    true,
                    state,
                )?;
                vec![match holder {
                    Some(h) => Value::TypedObject(h),
                    None => Value::TypedObject(Parcelable::Null),
                }]
            }
            (AtmsInterface::ActivityManager, "publishContentProviders") => {
                let publisher_thread = binder_u64(args.first());
                let tag = process_tag_of(publisher_thread);
                if let Some(Value::List(Some(items))) = args.get(1) {
                    let mut records = Vec::new();
                    for item in items {
                        let Some(holder) = item.as_parcelable() else {
                            continue;
                        };
                        if let Some(record) = crate::ams::provider_from_holder(holder) {
                            records.push(record);
                        }
                        state.note_guest_provider_published(tag, holder);
                    }
                    state.ams.publish_content_providers(records);
                }
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "getMimeTypeFilterAsync") => {
                let uri = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(crate::cursor::uri_string)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 0: expected android.net.Uri".into(),
                    })?;
                let callback = args
                    .get(2)
                    .and_then(Value::as_parcelable)
                    .and_then(|callback| callback.field(0))
                    .and_then(Value::as_binder)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 2: expected android.os.RemoteCallback".into(),
                    })?;
                let authority = uri
                    .strip_prefix("content://")
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or("");
                if let Some(entry) = state.guest_providers.get(authority) {
                    state.pending_reverse_calls.push((
                        entry.binder,
                        "android.content.IContentProvider".to_string(),
                        "getTypeAnonymousAsync".to_string(),
                        vec![
                            Value::Parcelable(Parcelable::ordered(
                                "android.net.Uri",
                                vec![Value::Int(1), Value::Str8(Some(uri))],
                            )),
                            Value::Parcelable(Parcelable::ordered(
                                "android.os.RemoteCallback",
                                vec![Value::Binder(Some(callback))],
                            )),
                        ],
                    ));
                    Vec::new()
                } else if let Some(declared) = state.ams.manifests.resolve_provider(authority) {
                    state
                        .pending_mime_type_requests
                        .push(PendingMimeTypeRequest {
                            authority: authority.to_string(),
                            uri,
                            callback: callback.0,
                        });
                    state.ams.request_provider_process(
                        &declared.package,
                        &declared.class,
                        &declared.process_name,
                    );
                    Vec::new()
                } else if state.provider_registry.get(authority).is_some() {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: interface.to_string(),
                        code: method.code,
                        method: format!(
                            "getMimeTypeFilterAsync for content provider authority {authority}"
                        ),
                    });
                } else {
                    let mut data = raydo_parcel::Parcel::new();
                    data.write_interface_token(crate::a11y_bind::REMOTE_CALLBACK)
                        .map_err(ServiceError::Parcel)?;
                    data.write_int32(1);
                    parcelable::write_bundle(&mut data, Some(&crate::value::Bundle::new()))?;
                    deliveries.push(PendingDelivery {
                        target: callback,
                        interface: crate::a11y_bind::REMOTE_CALLBACK.to_string(),
                        code: 1,
                        method: "sendResult".to_string(),
                        data,
                    });
                    Vec::new()
                }
            }
            (AtmsInterface::ActivityManager, "removeContentProvider") => {
                // One-way: `removeContentProvider(IBinder connection, boolean
                // stable)`. The connection is the token this host handed out in
                // the holder, so the registry resolves the authority from it.
                let connection = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                state
                    .provider_registry
                    .release("removeContentProvider", None, connection, "");
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "removeContentProviderExternal") => {
                // `removeContentProviderExternal(String name, IBinder token)`.
                let authority = args.first().and_then(Value::as_str).unwrap_or_default();
                state.provider_registry.release(
                    "removeContentProviderExternal",
                    Some(authority),
                    0,
                    "",
                );
                Vec::new()
            }
            // `process_died` removes the providers of a dead process, so a report
            // from a client has nothing to add. Android ignores a report about a
            // live provider too.
            (AtmsInterface::ActivityManager, "unstableProviderDied") => Vec::new(),
            (AtmsInterface::ActivityManager, "appNotRespondingViaProvider") => {
                let calling_uid = raydo_parcel::calling_uid();
                let uid = i32::try_from(calling_uid).unwrap_or(-1);
                let allowed = matches!(calling_uid % 100_000, 0 | 1000 | 2000)
                    || state.check_permission_for_uid("android.permission.REMOVE_TASKS", uid) == 0;
                if !allowed {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: appNotRespondingViaProvider() from pid={}, uid={calling_uid} requires android.permission.REMOVE_TASKS",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let connection = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                if connection != 0 {
                    let target = state
                        .guest_providers
                        .values()
                        .find(|gp| gp.binder == connection)
                        .map(|gp| (gp.publisher_tag, gp.package.clone()))
                        .or_else(|| {
                            let tag = process_tag_of(connection);
                            (tag != 0).then(|| {
                                let pkg = state
                                    .process(tag)
                                    .map(|p| p.package_name.clone())
                                    .unwrap_or_default();
                                (tag, pkg)
                            })
                        });
                    if let Some((tag, package)) = target {
                        if tag != 0 {
                            if let Some(store) = state.runtime_permissions.as_ref() {
                                store
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .request_tag_kill(tag, &package, "appNotRespondingViaProvider");
                            }
                        }
                    }
                }
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "refContentProvider") => {
                // `refContentProvider(IBinder connection, int stable, int
                // unstable)`: the framework asserts on a `false` reply.
                let connection = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let stable = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let unstable = args.get(2).and_then(Value::as_int).unwrap_or(0);
                vec![Value::Bool(
                    state
                        .provider_registry
                        .ref_content_provider(connection, stable, unstable),
                )]
            }
            (AtmsInterface::ActivityManager, "setRenderThread") => {
                let tid = args.first().and_then(Value::as_int);
                // MPROC4: the render thread belongs to the calling process.
                let tag = process_tag_of(
                    args.first()
                        .and_then(Value::as_binder)
                        .map(|b| b.0)
                        .unwrap_or(0),
                );
                if let Some(process) = state.processes.iter_mut().find(|p| p.tag == tag) {
                    process.render_thread_tid = tid;
                }
                vec![]
            }
            (AtmsInterface::ActivityManager, "registerStrictModeCallback")
            | (AtmsInterface::ActivityManager, "showWaitingForDebugger") => Vec::new(),
            (AtmsInterface::ActivityTaskManager, "getActivityClientController") => {
                vec![Value::Binder(Some(raydo_parcel::BinderId(
                    state.controller_binder,
                )))]
            }
            (AtmsInterface::ActivityTaskManager, "isInLockTaskMode")
            | (AtmsInterface::ActivityManager, "isInLockTaskMode") => {
                vec![Value::Bool(state.lock_task_mode != LOCK_TASK_MODE_NONE)]
            }
            (AtmsInterface::ActivityTaskManager, "getLockTaskModeState")
            | (AtmsInterface::ActivityManager, "getLockTaskModeState") => {
                vec![Value::Int(state.lock_task_mode)]
            }
            (AtmsInterface::ActivityTaskManager, "updateLockTaskPackages")
            | (AtmsInterface::ActivityManager, "updateLockTaskPackages") => {
                let calling_uid = raydo_parcel::calling_uid();
                let app_id = crate::permissions::app_id(calling_uid);
                if app_id != 0
                    && app_id != crate::permissions::SYSTEM_UID
                    && !state.caller_has_permission(
                        calling_uid,
                        "android.permission.UPDATE_LOCK_TASK_PACKAGES",
                    )
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: updateLockTaskPackages() from pid={} uid={calling_uid} requires android.permission.UPDATE_LOCK_TASK_PACKAGES",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                state.update_lock_task_packages(strings(args.get(1)));
                Vec::new()
            }
            (AtmsInterface::ActivityTaskManager, "startSystemLockTaskMode")
            | (AtmsInterface::ActivityManager, "startSystemLockTaskMode") => {
                let calling_uid = raydo_parcel::calling_uid();
                state.enforce_task_permission("startSystemLockTaskMode", calling_uid)?;
                let task_id = args.first().and_then(Value::as_int).unwrap_or(-1);
                if let Some(index) = state
                    .activities
                    .iter()
                    .position(|activity| activity.task_id == task_id && !activity.finished)
                {
                    let token = state.activities[index].token;
                    state.start_lock_task_mode(token, true, calling_uid)?;
                }
                Vec::new()
            }
            (AtmsInterface::ActivityTaskManager, "stopSystemLockTaskMode") => {
                let calling_uid = raydo_parcel::calling_uid();
                state.enforce_task_permission("stopSystemLockTaskMode", calling_uid)?;
                state.stop_lock_task_mode(None, true, calling_uid)?;
                Vec::new()
            }
            (AtmsInterface::ActivityTaskManager, "updateLockTaskFeatures") => {
                let calling_uid = raydo_parcel::calling_uid();
                let app_id = crate::permissions::app_id(calling_uid);
                if app_id != 0
                    && app_id != crate::permissions::SYSTEM_UID
                    && !state.caller_has_permission(
                        calling_uid,
                        "android.permission.UPDATE_LOCK_TASK_PACKAGES",
                    )
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: updateLockTaskFeatures() from pid={} uid={calling_uid} requires android.permission.UPDATE_LOCK_TASK_PACKAGES",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                state.lock_task_features = args.get(1).and_then(Value::as_int).unwrap_or(0);
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "isVrModePackageEnabled") => {
                if !state.has_vr_feature() {
                    return Err(ServiceError::android(
                        crate::exception::EX_UNSUPPORTED_OPERATION,
                        "VR mode not supported on this device!",
                    ));
                }
                let Some(package) = component_name_package(args.first()) else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "packageName must not be null",
                    ));
                };
                let _ = package;
                vec![Value::Bool(false)]
            }
            (AtmsInterface::ActivityTaskManager, "reportAssistContextExtras") => Vec::new(),
            (AtmsInterface::ActivityTaskManager, "getDeviceConfigurationInfo") => {
                vec![Value::TypedObject(Parcelable::Ordered {
                    class: "android.content.pm.ConfigurationInfo".to_string(),
                    values: vec![
                        Value::Int(3),
                        Value::Int(1),
                        Value::Int(1),
                        Value::Int(0),
                        Value::Int(state.gl_es_version),
                    ],
                })]
            }
            (AtmsInterface::ClientController, "getDisplayId") => {
                let token = binder_u64(args.first());
                if token != 0 && !state.activities.iter().any(|a| a.token == token) {
                    let _ = state.adopt_activity(token);
                }
                vec![Value::Int(0)]
            }
            (AtmsInterface::ClientController, "activityResumed") => {
                let token = binder_u64(args.first());
                // The AIDL boolean is `handleSplashScreenExit`, NOT a resumed
                // flag (image `IActivityClientController`
                // `oneway void activityResumed(IBinder token, boolean
                // handleSplashScreenExit)`). Reading it as "resumed" meant the
                // host recorded `resumed=false` on every real resume and never
                // ran the top-of-task rule (MPROC5b run0/run1: no
                // `activityPaused` reached proc-a). The callback itself is the
                // resume.
                state.activity_resumed(token, true)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "activityIdle") => {
                let token = binder_u64(args.first());
                state.activity_idle(token)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "activityPaused") => {
                let token = binder_u64(args.first());
                state.activity_paused(token)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "activityStopped") => {
                let token = binder_u64(args.first());
                let state_bundle = typed_bundle(args.get(1));
                let persistent_bundle = typed_bundle(args.get(2));
                let description = crate::declared::char_sequence_arg(args, 3);
                let clicks = state_bundle
                    .as_ref()
                    .and_then(|b| b.get("clicks"))
                    .and_then(Value::as_int)
                    .and_then(|v| u32::try_from(v).ok());
                state.activity_stopped_with_state(
                    token,
                    SavedInstanceState {
                        state: state_bundle,
                        persistent_state: persistent_bundle,
                        description,
                    },
                    clicks,
                )?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "activityDestroyed") => {
                let token = binder_u64(args.first());
                state.activity_destroyed(token)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "activityTopResumedStateLost") => Vec::new(),
            (AtmsInterface::ClientController, "setTaskDescription") => {
                let token = binder_u64(args.first());
                if token != 0 && !state.activities.iter().any(|a| a.token == token) {
                    let _ = state.adopt_activity(token);
                }
                if let Some(td) = args
                    .get(1)
                    .and_then(Value::as_parcelable)
                    .filter(|p| !matches!(p, Parcelable::Null))
                {
                    if let Some(task_id) = state
                        .activities
                        .iter()
                        .find(|a| a.token == token)
                        .map(|a| a.task_id)
                    {
                        let mut stored = td.clone();
                        if let Parcelable::Ordered { values, .. } = &mut stored {
                            let is_bitmap_icon = matches!(
                                values.get(1),
                                Some(Value::Cond { present: true, values: inner })
                                    if matches!(
                                        inner.first().and_then(Value::as_parcelable).and_then(|p| p.field(0)),
                                        Some(Value::Int(1 | 5))
                                    )
                            );
                            let missing_filename = matches!(
                                values.get(11),
                                Some(Value::Cond { present: false, .. })
                            );
                            if is_bitmap_icon && missing_filename {
                                values[11] = Value::Cond {
                                    present: true,
                                    values: vec![Value::Str(Some(format!(
                                        "task_icon_{task_id}.png"
                                    )))],
                                };
                            }
                        }
                        state.task_descriptions.insert(task_id, stored);
                    }
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "reportSizeConfigurations") => Vec::new(),
            (AtmsInterface::ClientController, "onBackPressed") => {
                // ROT7: `onBackPressed(IBinder token,
                // IRequestFinishCallback callback)` (code 62, one-way). The
                // client has already decided that the framework's own back
                // handling ran; the server's half is to ask it to finish.
                let token = binder_u64(args.first());
                let callback = args.get(1).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
                state.on_back_pressed(token, callback)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "moveActivityTaskToBack") => {
                let token = binder_u64(args.first());
                let non_root = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                vec![Value::Bool(state.move_activity_task_to_back(token, non_root))]
            }
            (AtmsInterface::ClientController, "shouldUpRecreateTask") => {
                let token = binder_u64(args.first());
                let dest_affinity = args.get(1).and_then(Value::as_str);
                vec![Value::Bool(
                    state.should_up_recreate_task(token, dest_affinity),
                )]
            }
            (AtmsInterface::ClientController, "navigateUpTo") => {
                let token = binder_u64(args.first());
                let dest_intent = args.get(1).and_then(crate::ams::intent_from_value);
                let result_code = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let result_data = args
                    .get(4)
                    .and_then(Value::as_parcelable)
                    .filter(|parcelable| !matches!(parcelable, Parcelable::Null))
                    .map(crate::ams::IntentFacts::from_parcelable);
                let answer = state.navigate_up_to(
                    token,
                    dest_intent.as_ref(),
                    result_code,
                    result_data.as_ref(),
                )?;
                vec![Value::Bool(answer)]
            }
            (AtmsInterface::ClientController, "releaseActivityInstance") => {
                let token = binder_u64(args.first());
                vec![Value::Bool(state.release_activity_instance(token))]
            }
            (AtmsInterface::ClientController, "isTopOfTask") => {
                let token = binder_u64(args.first());
                vec![Value::Bool(state.is_top_of_task(token))]
            }
            (AtmsInterface::ClientController, "finishActivity") => {
                // `finishActivity(IBinder token, int resultCode, Intent
                // resultData, int finishTask)`: the `setResult` answer travels
                // with the finish, exactly as stock AMS reads it.
                let token = binder_u64(args.first());
                if token == 0 {
                    vec![Value::Bool(false)]
                } else {
                    let result_code = args.get(1).and_then(Value::as_int).unwrap_or(0);
                    let result_data = args
                        .get(2)
                        .and_then(Value::as_parcelable)
                        .filter(|parcelable| !matches!(parcelable, Parcelable::Null))
                        .map(crate::ams::IntentFacts::from_parcelable);
                    state.finish_activity(token, result_code, result_data)?;
                    vec![Value::Bool(true)]
                }
            }
            (AtmsInterface::ClientController, "finishActivityAffinity") => {
                let token = binder_u64(args.first());
                let finished = state.finish_activity_affinity(token)?;
                vec![Value::Bool(finished)]
            }
            // `ActivityThread.handleRelaunchActivityLocally` already executes its
            // own `ActivityRelaunchItem` + lifecycle request; the server only
            // records that the local relaunch was requested.
            (AtmsInterface::ClientController, "activityLocalRelaunch")
            | (AtmsInterface::ClientController, "activityRelaunched") => Vec::new(),
            // K2/R3: read-only activity query.
            (AtmsInterface::ClientController, "getTaskForActivity") => {
                let token = binder_u64(args.first());
                vec![Value::Int(state.task_for_token(token))]
            }
            // `ActivityManagerService.getMyMemoryState`: fills the caller's own
            // `RunningAppProcessInfo` (`ProcessList.fillInProcMemInfoLOSP`). The
            // caller is found by its kernel pid; a caller the host has no record of
            // leaves `outState` as the framework constructed it (AOSP
            // `if (proc != null)`), which is the default-constructed info below.
            (AtmsInterface::ActivityManager, "registerUidObserver")
            | (AtmsInterface::ActivityManager, "registerUidObserverForUids") => {
                let calling_uid =
                    i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <registerUidObserver> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let observer = binder_u64(args.first());
                let which = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let cutpoint = args.get(2).and_then(Value::as_int).unwrap_or(0);
                let uids = if method.name == "registerUidObserverForUids" {
                    match args.get(4) {
                        Some(Value::IntArray(Some(items))) => Some(items.clone()),
                        _ => None,
                    }
                } else {
                    None
                };
                state.register_uid_observer(observer, which, cutpoint, uids);
                if method.name == "registerUidObserverForUids" {
                    vec![Value::Binder(Some(raydo_parcel::BinderId(observer)))]
                } else {
                    Vec::new()
                }
            }
            (AtmsInterface::ActivityManager, "unregisterUidObserver") => {
                let observer = binder_u64(args.first());
                state.unregister_uid_observer(observer);
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "addUidToObserver") => {
                let calling_uid =
                    i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <registerUidObserver> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let token = binder_u64(args.first());
                let uid = args.get(2).and_then(Value::as_int).unwrap_or(-1);
                state.add_uid_to_observer(token, uid);
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "removeUidFromObserver") => {
                let calling_uid =
                    i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <registerUidObserver> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let token = binder_u64(args.first());
                let uid = args.get(2).and_then(Value::as_int).unwrap_or(-1);
                state.remove_uid_from_observer(token, uid);
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "isUidActive") => {
                let calling_uid = raydo_parcel::calling_uid();
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    i32::try_from(calling_uid).unwrap_or(-1),
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <isUidActive> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                state.refresh_uid_observers();
                let uid = args.first().and_then(Value::as_int).unwrap_or(-1);
                vec![Value::Bool(state.is_uid_active(uid))]
            }
            (AtmsInterface::ActivityManager, "getUidProcessState") => {
                let calling_uid = raydo_parcel::calling_uid();
                let calling_uid_i = i32::try_from(calling_uid).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid_i,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <getUidProcessState> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let uid = args.first().and_then(Value::as_int).unwrap_or(-1);
                state.check_uid_cross_user("getUidProcessState", uid, calling_uid_i)?;
                vec![Value::Int(state.uid_process_state(uid))]
            }
            (AtmsInterface::ActivityManager, "getUidProcessCapabilities") => {
                let calling_uid = raydo_parcel::calling_uid();
                let calling_uid_i = i32::try_from(calling_uid).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid_i,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <getUidProcessState> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let uid = args.first().and_then(Value::as_int).unwrap_or(-1);
                state.check_uid_cross_user("getUidProcessCapabilities", uid, calling_uid_i)?;
                vec![Value::Int(state.uid_process_capabilities(uid))]
            }
            (AtmsInterface::ActivityManager, "getPackageProcessState") => {
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let calling_uid = i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.PACKAGE_USAGE_STATS",
                    calling_uid,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission denial for <getPackageProcessState> from pid={}, uid={calling_uid} which requires PACKAGE_USAGE_STATS permission",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                vec![Value::Int(state.package_process_state(package))]
            }
            (AtmsInterface::ActivityManager, "makePackageIdle") => {
                let calling_uid = i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                if state.check_permission_for_uid(
                    "android.permission.FORCE_STOP_PACKAGES",
                    calling_uid,
                ) != 0
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: makePackageIdle() from pid={}, uid={calling_uid} requires android.permission.FORCE_STOP_PACKAGES",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let user_id = args.get(1).and_then(Value::as_int).unwrap_or(-1);
                state.make_package_idle(package, user_id)?;
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "setDeterministicUidIdle") => Vec::new(),
            (AtmsInterface::ActivityManager, "isBackgroundRestricted") => {
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let calling_uid = i32::try_from(raydo_parcel::calling_uid()).unwrap_or(-1);
                let package_uid = state
                    .runtime_permissions
                    .as_ref()
                    .and_then(|store| {
                        store
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .uid_for_package(package)
                    })
                    .and_then(|uid| i32::try_from(uid).ok())
                    .or_else(|| {
                        state
                            .ams
                            .manifests
                            .package(package)
                            .map(|record| record.uid)
                    })
                    .or_else(|| {
                        state
                            .processes
                            .iter()
                            .find(|process| process.package_name == package)
                            .map(|process| process.uid)
                    })
                    .or_else(|| {
                        (package == crate::pms::PLATFORM_PACKAGE)
                            .then_some(crate::permissions::SYSTEM_UID as i32)
                    });
                if package_uid != Some(calling_uid) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!(
                            "Uid {calling_uid} cannot query restriction state for package {package}"
                        ),
                    ));
                }
                let mode = state.app_op_mode_for_uid(70, calling_uid, package);
                vec![Value::Bool(mode != crate::declared::MODE_ALLOWED)]
            }
            (AtmsInterface::ActivityManager, "switchUser") => {
                let target = args.first().and_then(Value::as_int).unwrap_or(-1);
                vec![Value::Bool(target >= 0)]
            }
            (AtmsInterface::ActivityManager, "setStopUserOnSwitch") => {
                // Raydo has one user and never switches users.
                Vec::new()
            }
            (AtmsInterface::ActivityManager, "getCurrentUser") => {
                vec![crate::declared::UserState::new().user_info()]
            }
            (AtmsInterface::ActivityManager, "getCurrentUserId") => {
                vec![Value::Int(crate::declared::USER_SYSTEM)]
            }
            (AtmsInterface::ActivityManager, "getServices") => {
                let max_num = args.first().and_then(Value::as_int).unwrap_or(0);
                let calling_uid = raydo_parcel::calling_uid();
                vec![Value::List(Some(state.running_services(max_num, calling_uid)))]
            }
            (AtmsInterface::ActivityManager, "getProcessesInErrorState") => {
                vec![Value::List(None)]
            }
            (AtmsInterface::ActivityManager, "getRunningAppProcesses") => {
                let mut processes: Vec<_> = state.processes.iter().filter(|p| p.pid > 0).collect();
                processes.sort_by_key(|p| p.tag);
                let infos = processes
                    .into_iter()
                    .map(|p| Value::Parcelable(state.running_app_process_info(Some(p))))
                    .collect();
                vec![Value::List(Some(infos))]
            }
            (AtmsInterface::ActivityManager, "getMyMemoryState") => {
                let pid = raydo_parcel::calling_pid();
                let process = if pid == 0 {
                    state.process(PRIMARY_PROCESS_TAG)
                } else {
                    state.processes.iter().find(|p| p.pid == pid)
                };
                let info = state.running_app_process_info(process);
                vec![Value::Cond {
                    present: true,
                    values: vec![Value::Parcelable(info)],
                }]
            }
            (AtmsInterface::ClientController, "getCallingPackage") => {
                let token = binder_u64(args.first());
                let package = state.calling_package(
                    token,
                    raydo_parcel::calling_uid(),
                    raydo_parcel::calling_pid(),
                );
                vec![Value::Str(package)]
            }
            (AtmsInterface::ClientController, "getCallingActivity") => {
                let token = binder_u64(args.first());
                let component = state.calling_activity(
                    token,
                    raydo_parcel::calling_uid(),
                    raydo_parcel::calling_pid(),
                );
                let parcelable = match component {
                    Some((package, class)) => Parcelable::ordered(
                        "android.content.ComponentName",
                        vec![Value::Str(Some(package)), Value::Str(Some(class))],
                    ),
                    None => Parcelable::Null,
                };
                vec![Value::TypedObject(parcelable)]
            }
            (AtmsInterface::ClientController, "setRequestedOrientation") => {
                let token = binder_u64(args.first());
                let requested = args
                    .get(1)
                    .and_then(Value::as_int)
                    .unwrap_or(SCREEN_ORIENTATION_UNSET);
                state.set_requested_orientation(
                    token,
                    requested,
                    raydo_parcel::calling_uid(),
                    raydo_parcel::calling_pid(),
                )?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "getLaunchedFromUid") => {
                let token = binder_u64(args.first());
                vec![Value::Int(
                    state.get_launched_from_uid(token, raydo_parcel::calling_uid()),
                )]
            }
            (AtmsInterface::ClientController, "getLaunchedFromPackage") => {
                let token = binder_u64(args.first());
                vec![Value::Str(
                    state.get_launched_from_package(token, raydo_parcel::calling_uid()),
                )]
            }
            (AtmsInterface::ClientController, "setShowWhenLocked") => {
                let token = binder_u64(args.first());
                let show_when_locked = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                state.set_show_when_locked(token, show_when_locked);
                Vec::new()
            }
            (AtmsInterface::ClientController, "setTurnScreenOn") => {
                let token = binder_u64(args.first());
                let turn_screen_on = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                state.set_turn_screen_on(token, turn_screen_on);
                Vec::new()
            }
            (AtmsInterface::ClientController, "setRecentsScreenshotEnabled") => {
                let token = binder_u64(args.first());
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                state.set_recents_screenshot_enabled(token, enabled);
                Vec::new()
            }
            (AtmsInterface::ClientController, "convertFromTranslucent") => {
                let token = binder_u64(args.first());
                let changed = state
                    .activities
                    .iter_mut()
                    .find(|activity| activity.token == token && !activity.finished)
                    .is_some_and(|activity| !std::mem::replace(&mut activity.occludes_parent, true));
                vec![Value::Bool(changed)]
            }
            (AtmsInterface::ClientController, "convertToTranslucent") => {
                let token = binder_u64(args.first());
                let changed = state
                    .activities
                    .iter_mut()
                    .find(|activity| activity.token == token && !activity.finished)
                    .is_some_and(|activity| std::mem::replace(&mut activity.occludes_parent, false));
                vec![Value::Bool(changed)]
            }
            (AtmsInterface::ClientController, "isImmersive") => {
                let token = binder_u64(args.first());
                vec![Value::Bool(
                    state
                        .activities
                        .iter()
                        .find(|activity| activity.token == token && !activity.finished)
                        .is_some_and(|activity| activity.immersive),
                )]
            }
            (AtmsInterface::ClientController, "setImmersive") => {
                let token = binder_u64(args.first());
                let immersive = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                if let Some(activity) = state
                    .activities
                    .iter_mut()
                    .find(|activity| activity.token == token && !activity.finished)
                {
                    activity.immersive = immersive;
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "setShouldDockBigOverlays") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "setShouldDockBigOverlays is recorded but has no window effect",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "toggleFreeformWindowingMode") => {
                let token = binder_u64(args.first());
                let Some(index) = state
                    .activities
                    .iter()
                    .position(|activity| activity.token == token && !activity.finished)
                else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!(
                            "toggleFreeformWindowingMode: No activity record matching token={token:#x}"
                        ),
                    ));
                };
                let mode = state.activities[index].windowing_mode;
                if mode != WINDOWING_MODE_FREEFORM && mode != WINDOWING_MODE_FULLSCREEN {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_STATE,
                        "toggleFreeformWindowingMode: You can only toggle between fullscreen and freeform.",
                    ));
                }
                if mode == WINDOWING_MODE_FREEFORM {
                    state.activities[index].windowing_mode = WINDOWING_MODE_FULLSCREEN;
                } else {
                    let package = state.package_for_activity(&state.activities[index]);
                    let activity = state.activities[index].activity.clone();
                    if state
                        .ams
                        .manifests
                        .non_resizeable_activities
                        .contains(&(package, activity))
                    {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            "This activity is currently not freeform-enabled",
                        ));
                    }
                    state.activities[index].windowing_mode = WINDOWING_MODE_FREEFORM;
                }
                state.note_unsupported(
                    interface,
                    method,
                    "freeform windowing mode is recorded but not applied to window manager",
                );
                Vec::new()
            }
            (AtmsInterface::ClientController, "requestMultiwindowFullscreen") => {
                let token = binder_u64(args.first());
                let request = args
                    .get(1)
                    .and_then(Value::as_int)
                    .unwrap_or(FULLSCREEN_MODE_REQUEST_EXIT);
                let callback = args.get(2).and_then(Value::as_binder).map(|b| b.0);
                state.request_multiwindow_fullscreen(token, request, callback, &mut deliveries)?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "startLockTaskModeByToken") => {
                let token = binder_u64(args.first());
                if let LockTaskStartOutcome::PinnedPrompt = state.start_lock_task_mode(
                    token,
                    false,
                    raydo_parcel::calling_uid(),
                )? {
                    state.note_unsupported(
                        interface,
                        method,
                        "app pinning confirmation prompt is not available",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "stopLockTaskModeByToken") => {
                let token = args.first().and_then(Value::as_binder).map(|b| b.0);
                state.stop_lock_task_mode(token, false, raydo_parcel::calling_uid())?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "showLockTaskEscapeMessage") => {
                let token = binder_u64(args.first());
                if state.lock_task_mode == LOCK_TASK_MODE_PINNED
                    && state
                        .activities
                        .iter()
                        .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "lock task escape toast is not shown",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "setInheritShowWhenLocked") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "setInheritShowWhenLocked is recorded but has no window effect",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "setAllowCrossUidActivitySwitchFromBelow") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "setAllowCrossUidActivitySwitchFromBelow is recorded but has no window effect",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "invalidateHomeTaskSnapshot") => {
                let token = args.first().and_then(Value::as_binder).map(|b| b.0);
                if token.is_none() || token == Some(0) {
                    state.enforce_task_permission(
                        "invalidateHomeTaskSnapshot",
                        raydo_parcel::calling_uid(),
                    )?;
                    state.note_unsupported(
                        interface,
                        method,
                        "home task snapshot cache invalidation is not applied",
                    );
                } else if state
                    .activities
                    .iter()
                    .any(|activity| Some(activity.token) == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "home task snapshot cache invalidation is not applied",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "registerRemoteAnimations") => {
                let calling_uid = raydo_parcel::calling_uid();
                if !state.caller_has_permission(
                    calling_uid,
                    "android.permission.CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
                ) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: registerRemoteAnimations from pid={} uid={calling_uid} requires android.permission.CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                if !matches!(args.get(1).and_then(Value::as_parcelable), Some(parcelable) if !matches!(parcelable, Parcelable::Null))
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_NULL_POINTER,
                        "definition must not be null",
                    ));
                }
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "remote animations are not applied to transitions",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "unregisterRemoteAnimations") => {
                let calling_uid = raydo_parcel::calling_uid();
                if !state.caller_has_permission(
                    calling_uid,
                    "android.permission.CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
                ) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "Permission Denial: unregisterRemoteAnimations from pid={} uid={calling_uid} requires android.permission.CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
                            raydo_parcel::calling_pid()
                        ),
                    ));
                }
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "remote animations are not applied to transitions",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "splashScreenAttached") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "splash screen attachment is not applied",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "requestCompatCameraControl") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "camera compat control is not applied",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "enableTaskLocaleOverride") => {
                let calling_uid = raydo_parcel::calling_uid();
                if crate::permissions::app_id(calling_uid) == crate::permissions::SYSTEM_UID {
                    let token = binder_u64(args.first());
                    if state
                        .activities
                        .iter()
                        .any(|activity| activity.token == token && !activity.finished)
                    {
                        state.note_unsupported(
                            interface,
                            method,
                            "task locale override is not applied",
                        );
                    }
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "isRequestedToLaunchInTaskFragment") => {
                vec![Value::Bool(false)]
            }
            (AtmsInterface::ClientController, "setVrMode") => {
                if !state.has_vr_feature() {
                    return Err(ServiceError::android(
                        crate::exception::EX_UNSUPPORTED_OPERATION,
                        "VR mode not supported on this device!",
                    ));
                }
                let token = binder_u64(args.first());
                let Some(index) = state
                    .activities
                    .iter()
                    .position(|activity| activity.token == token && !activity.finished)
                else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Activity token is not in a root task",
                    ));
                };
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                let component = component_name_package(args.get(2));
                let mut result = 0;
                if let Some(package) = component.as_deref() {
                    let installed = state.ams.pms.as_ref().is_some_and(|pms| {
                        pms.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .lookup(Some(package))
                            .is_some()
                    });
                    result = if installed { -2 } else { -1 };
                }
                if result == 0 {
                    state.activities[index].requested_vr_component =
                        if enabled { component } else { None };
                    state.note_unsupported(
                        interface,
                        method,
                        "VR mode is recorded but no VR service is active",
                    );
                }
                vec![Value::Int(result)]
            }
            (AtmsInterface::ClientController, "dismissKeyguard") => {
                let message_present =
                    matches!(args.get(2), Some(Value::Cond { present: true, .. }));
                if message_present {
                    let calling_uid = raydo_parcel::calling_uid();
                    if !state.caller_has_permission(
                        calling_uid,
                        "android.permission.SHOW_KEYGUARD_MESSAGE",
                    ) {
                        return Err(ServiceError::android(
                            crate::exception::EX_SECURITY,
                            format!(
                                "Permission Denial: dismissKeyguard from pid={} uid={calling_uid} requires android.permission.SHOW_KEYGUARD_MESSAGE",
                                raydo_parcel::calling_pid()
                            ),
                        ));
                    }
                }
                let token = binder_u64(args.first());
                let callback = binder_u64(args.get(1));
                let visible = token != 0
                    && state
                        .activities
                        .iter()
                        .any(|activity| {
                            activity.token == token
                                && !activity.finished
                                && activity.lifecycle != ActivityLifecycle::Destroyed
                        });
                if callback != 0 {
                    state.pending_reverse_calls.push((
                        callback,
                        "com.android.internal.policy.IKeyguardDismissCallback".into(),
                        if visible {
                            "onDismissSucceeded".into()
                        } else {
                            "onDismissError".into()
                        },
                        Vec::new(),
                    ));
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "reportActivityFullyDrawn") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "fully drawn reporting is not applied",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "overridePendingTransition")
            | (AtmsInterface::ClientController, "overrideActivityTransition")
            | (AtmsInterface::ClientController, "clearOverrideActivityTransition") => {
                let token = binder_u64(args.first());
                if state
                    .activities
                    .iter()
                    .any(|activity| activity.token == token && !activity.finished)
                {
                    state.note_unsupported(
                        interface,
                        method,
                        "activity transition override is not applied",
                    );
                }
                Vec::new()
            }
            (AtmsInterface::ClientController, "getRequestedOrientation") => {
                let token = binder_u64(args.first());
                let requested = state.requested_orientation(
                    token,
                    raydo_parcel::calling_uid(),
                    raydo_parcel::calling_pid(),
                )?;
                vec![Value::Int(requested)]
            }
            (AtmsInterface::ClientController, "setPictureInPictureParams") => {
                let token = binder_u64(args.first());
                state.set_picture_in_picture_params(
                    "setPictureInPictureParams",
                    token,
                    args.get(1),
                )?;
                Vec::new()
            }
            (AtmsInterface::ClientController, "enterPictureInPictureMode") => {
                let token = binder_u64(args.first());
                let entered = state.enter_picture_in_picture_mode(
                    "enterPictureInPictureMode",
                    token,
                    args.get(1),
                )?;
                vec![Value::Bool(entered)]
            }
            (AtmsInterface::ClientController, "willActivityBeVisible") => {
                let token = binder_u64(args.first());
                vec![Value::Bool(state.will_activity_be_visible(token))]
            }
            _ => {
                let caller_tag = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| process_tag_of(b.0))
                    .or(Some(PRIMARY_PROCESS_TAG));
                state.adopt_start_caller(interface, method, args)?;
                let auto_pip_start = crate::ams::start_activity_args(interface, &method.name)
                    .map(|_| {
                        let old_token = state
                            .foreground_activity_index()
                            .map(|index| state.activities[index].token);
                        let pending: std::collections::BTreeSet<u64> = state
                            .ams
                            .pending_launches
                            .iter()
                            .map(|launch| launch.token)
                            .collect();
                        (old_token, pending)
                    });
                let invalid_result_sender = if interface == "android.app.IActivityManager"
                    && matches!(
                        method.name.as_str(),
                        "getIntentSender" | "getIntentSenderWithFeature"
                    )
                    && args.first().and_then(Value::as_int)
                        == Some(crate::pending_intent::TYPE_ACTIVITY_RESULT)
                {
                    let base = usize::from(method.name == "getIntentSenderWithFeature");
                    let token = args
                        .get(2 + base)
                        .and_then(Value::as_binder)
                        .map_or(0, |binder| binder.0);
                    !state
                        .activities
                        .iter()
                        .any(|activity| activity.token == token && !activity.finished)
                } else {
                    false
                };
                let background_start_denied = if interface == "android.app.IActivityManager"
                    && method.name == "startService"
                    && !matches!(args.get(3), Some(Value::Bool(true)))
                {
                    let component = args
                        .get(1)
                        .and_then(crate::ams::intent_from_value)
                        .and_then(|intent| state.ams.manifests.find_service(&intent));
                    // `getAppStartModeLOSP` allows the start for a caller that is
                    // not in the background.
                    const PROCESS_STATE_TRANSIENT_BACKGROUND: i32 = 8;
                    let caller_in_background = caller_tag.and_then(|tag| state.process(tag)).is_none_or(|caller| {
                        state.process_proc_state(caller).0 >= PROCESS_STATE_TRANSIENT_BACKGROUND
                    });
                    component.filter(|_| caller_in_background).and_then(|component| {
                        let key = format!("{}/{}", component.package, component.class);
                        let already_started = state
                            .ams
                            .host_services
                            .starts
                            .records()
                            .iter()
                            .any(|record| {
                                record.package == component.package
                                    && record.class == component.class
                                    && record.start_requested
                            })
                            || state
                                .ams
                                .services
                                .get(&key)
                                .is_some_and(|service| service.started);
                        if already_started {
                            return None;
                        }
                        let package_uid = state
                            .ams
                            .manifests
                            .package(&component.package)
                            .map(|package| package.uid)
                            .unwrap_or(-1);
                        let process = state.processes.iter().find(|process| {
                            process.package_name == component.package
                                || (package_uid >= 0 && process.uid == package_uid)
                        });
                        let uid = process.map(|process| process.uid).unwrap_or(package_uid);
                        if uid < 0 {
                            return None;
                        }
                        let has_activity = process.is_some_and(|process| {
                            state.activities.iter().any(|activity| {
                                !activity.finished
                                    && process_tag_of(activity.token) == process.tag
                            })
                        });
                        if has_activity {
                            return None;
                        }
                        if state.ams.package_on_device_idle_allowlist(
                            &component.package,
                            std::time::Instant::now(),
                        ) {
                            return None;
                        }
                        state.refresh_uid_observers();
                        let idle = state
                            .uid_records
                            .get(&uid)
                            .map_or(true, |record| record.idle);
                        idle.then_some(uid)
                    })
                } else {
                    None
                };
                let new_intents_before = state.ams.new_intents.len();
                let before_launch_tokens: Vec<u64> = state
                    .ams
                    .pending_launches
                    .iter()
                    .map(|l| l.token)
                    .collect();
                let result = if invalid_result_sender {
                    Some(CallResult {
                        reply: vec![Value::Binder(None)],
                        deliveries: Vec::new(),
                    })
                } else if let Some(uid) = background_start_denied {
                    Some(CallResult {
                        reply: vec![Value::TypedObject(Parcelable::ordered(
                            "android.content.ComponentName",
                            vec![
                                Value::Str(Some("?".to_string())),
                                Value::Str(Some(format!("app is in background uid {uid}"))),
                            ],
                        ))],
                        deliveries: Vec::new(),
                    })
                } else {
                    crate::ams::dispatch_with_caller(
                        &mut state.ams,
                        interface,
                        method,
                        args,
                        caller_tag,
                    )?
                };
                let Some(result) = result else {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: interface.to_string(),
                        code: method.code,
                        method: method.name.clone(),
                    });
                };
                let mut handed_over: Vec<(String, crate::ams::IntentFacts)> = state
                    .ams
                    .pending_launches
                    .iter()
                    .filter(|launch| !before_launch_tokens.contains(&launch.token))
                    .map(|launch| (launch.package.clone(), launch.intent.clone()))
                    .collect();
                handed_over.extend(
                    state.ams.new_intents[new_intents_before.min(state.ams.new_intents.len())..]
                        .iter()
                        .filter_map(|(token, intent)| {
                            Some((state.package_of_token(*token)?, intent.clone()))
                        }),
                );
                let service_intent = match method.name.as_str() {
                    "startService" if background_start_denied.is_none() => args.get(1),
                    "bindService" | "bindServiceInstance"
                        if result.reply.first().and_then(Value::as_int).unwrap_or(0) != 0 =>
                    {
                        args.get(2)
                    }
                    _ => None,
                };
                if let Some(intent) = service_intent.and_then(crate::ams::intent_from_value) {
                    if let Some(component) = state.ams.manifests.find_service(&intent) {
                        handed_over.push((component.package, intent));
                    }
                }
                for (package, intent) in handed_over {
                    state.grant_intent_uris(&intent, &package);
                }
                if let Some((Some(old_token), before)) = auto_pip_start {
                    if result.reply.first().and_then(Value::as_int)
                        == Some(crate::ams::START_SUCCESS)
                    {
                        let new_launch = state
                            .ams
                            .pending_launches
                            .iter()
                            .find(|launch| !before.contains(&launch.token))
                            .cloned();
                        if let Some(launch) = new_launch {
                            state.auto_enter_pip_on_start(old_token, &launch);
                        }
                    }
                }
                state.apply_result_clears();
                state.enqueue_pending_resumes();
                state.flush_pending_activity_results();
                // `broadcastIntent` reaches the app's dynamic receivers: the
                // host materialises each `IIntentReceiver.performReceive` from
                // the queued match (ADR-0029 late modules need this for
                // `SMS_RECEIVED`). The conversion is shared with the
                // `IIntentSender` fire path ([`take_receiver_deliveries`]).
                if std::env::var_os("RAYDO_ATMS_TRACE").is_some()
                    && matches!(
                        method.name.as_str(),
                        "broadcastIntent" | "broadcastIntentWithFeature"
                    )
                {
                    eprintln!(
                        "RAYDOATMS broadcast method={} reply={:?} receivers={} intent={:?}",
                        method.name,
                        result.reply.first(),
                        state.receiver_registrations.len(),
                        args.iter()
                            .filter_map(Value::as_parcelable)
                            .next()
                            .map(crate::ams::IntentFacts::from_parcelable)
                            .map(|f| (f.action, f.package, f.flags))
                    );
                    eprintln!(
                        "RAYDOATMS broadcast-queued manifest={} dynamic={} dyn_records={:?}",
                        state.ams.pending_manifest_receivers.len(),
                        state.ams.pending_receivers.len(),
                        state
                            .ams
                            .receivers
                            .iter()
                            .map(|r| (r.receiver, r.filter.actions.clone()))
                            .collect::<Vec<_>>()
                    );
                }
                state.flush_pending_activity_results();
                deliveries.extend(take_receiver_deliveries(state));
                deliveries.extend(drain_lifecycle_deliveries(state));
                deliveries.extend(std::mem::take(&mut state.ams.pending_intent_deliveries));
                state.refresh_uid_observers();
                deliveries.extend(std::mem::take(&mut state.pending_uid_deliveries));
                return Ok(CallResult {
                    reply: result.reply,
                    deliveries,
                });
            }
        };

        // Encode any queued `IApplicationThread` transaction deliveries.
        //
        // MPROC5: the per-process top-of-task items (pause/stop/resume) are
        // queued with the tag they belong to, because on a device every one of
        // them goes to **that** activity's own app thread, never to "the"
        // attached process.
        deliveries.extend(drain_lifecycle_deliveries(state));
        if let Some(app_thread) = state
            .processes
            .iter()
            .find(|p| p.attached)
            .and_then(|p| p.app_thread)
        {
            let pending = std::mem::take(&mut state.pending_app_thread_calls);
            for (name, values) in pending {
                if let Some(info) =
                    raydo_aidl::lookup_by_name("android.app.IApplicationThread", &name)
                {
                    let Ok(data) = crate::codec::build_request(
                        "android.app.IApplicationThread",
                        info,
                        &values,
                    ) else {
                        // The full `AppBindData` parcelables are a documented
                        // V1 gap; never fail the attach handshake because of it.
                        continue;
                    };
                    deliveries.push(PendingDelivery {
                        target: raydo_parcel::BinderId(app_thread),
                        interface: "android.app.IApplicationThread".into(),
                        code: info.code,
                        method: name,
                        data,
                    });
                }
            }
        }
        // Encode any queued `system -> guest` reverse calls: the
        // `IApplicationThread` transaction deliveries above, and any call a
        // transaction named a guest binder for (`IRequestFinishCallback`).
        let reverse = std::mem::take(&mut state.pending_reverse_calls);
        for (target, interface, method, values) in reverse {
            let Some(info) = raydo_aidl::lookup_by_name(&interface, &method) else {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface,
                    code: 0,
                    method,
                });
            };
            let data = crate::codec::build_request(&interface, info, &values)?;
            deliveries.push(PendingDelivery {
                target: raydo_parcel::BinderId(target),
                interface,
                code: info.code,
                method,
                data,
            });
        }
        let _ = parcelable::has_codec("android.app.servertransaction.ClientTransaction");
        state.refresh_uid_observers();
        deliveries.extend(std::mem::take(&mut state.pending_uid_deliveries));
        Ok(CallResult { reply, deliveries })
    }
}

impl ServiceObject for AtmsService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        let expected = match self.interface {
            AtmsInterface::ActivityManager => "android.app.IActivityManager",
            AtmsInterface::ActivityTaskManager => "android.app.IActivityTaskManager",
            AtmsInterface::ClientController => "android.app.IActivityClientController",
        };
        if interface != expected {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let state = Arc::clone(&self.state);
        let mut guard = state.lock().unwrap();
        let result = self.call_locked(interface, method, args, &mut guard);
        let pending = std::mem::take(&mut guard.pending_orientation_targets);
        drop(guard);
        if result.is_ok() && !pending.is_empty() {
            self.orientation_targets.lock().unwrap().extend(pending);
        }
        result
    }

    fn drain_events(&mut self) -> Vec<Event> {
        let mut state = self.state.lock().unwrap();
        std::mem::take(&mut state.protocol_events)
    }

    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state.lock().unwrap().refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state.lock().unwrap().refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state.lock().unwrap().refs.release_all()
    }

    fn drain_unsupported(&mut self) -> Vec<crate::host::UnsupportedNote> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_unsupported()
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

fn lock_task_auth_from_manifest(launch_mode: i32, allowlisted: bool) -> i32 {
    match launch_mode {
        LOCK_TASK_LAUNCH_MODE_NEVER => LOCK_TASK_AUTH_DONT_LOCK,
        LOCK_TASK_LAUNCH_MODE_ALWAYS => LOCK_TASK_AUTH_LAUNCHABLE_PRIV,
        LOCK_TASK_LAUNCH_MODE_IF_ALLOWLISTED => {
            if allowlisted {
                LOCK_TASK_AUTH_LAUNCHABLE
            } else {
                LOCK_TASK_AUTH_PINNABLE
            }
        }
        0 => {
            if allowlisted {
                LOCK_TASK_AUTH_ALLOWLISTED
            } else {
                LOCK_TASK_AUTH_PINNABLE
            }
        }
        _ => LOCK_TASK_AUTH_DONT_LOCK,
    }
}

fn component_name_package(value: Option<&Value>) -> Option<String> {
    let parcelable = value?.as_parcelable()?;
    let Parcelable::Ordered { class, values } = parcelable else {
        return None;
    };
    if class != "android.content.ComponentName" {
        return None;
    }
    values.first().and_then(Value::as_str).map(str::to_string)
}

fn binder_u64(v: Option<&Value>) -> u64 {
    v.and_then(Value::as_binder).map(|b| b.0).unwrap_or(0)
}

/// The `Bundle` a nullable typed-object argument carries.
///
/// AIDL `writeTypedObject` with `Bundle.CREATOR` decodes to
/// `TypedObject(Ordered { class: "android.os.Bundle", values: [Bundle(..)] })`;
/// a null typed object decodes to `TypedObject(Null)`.
fn typed_bundle(value: Option<&Value>) -> Option<Bundle> {
    if let Some(bundle) = value.and_then(Value::as_bundle) {
        return Some(bundle.clone());
    }
    let Some(Value::TypedObject(Parcelable::Ordered { class, values })) = value else {
        return None;
    };
    if class != "android.os.Bundle" && class != "android.os.PersistableBundle" {
        return None;
    }
    values.first().and_then(Value::as_bundle).cloned()
}

/// The app process tag a peer binder id names (MPROC4 step 3b).
///
/// `raydo-binder-peer` writes a process tag into bits 34..40 of every binder id it
/// imports from a guest (`PROC_SHIFT`/`PROC_MASK`); a host binder has none of
/// those bits set, so it names the primary process (tag 0).
#[must_use]
pub fn process_tag_of(binder: u64) -> u32 {
    ((binder >> 34) & 0x3f) as u32
}

/// `RAYDO_ATMS_TRACE` diagnostic sink.
///
/// `1` (or empty) writes the line to stderr; any other value is taken as a
/// file path and the line is appended there. The launcher's stderr is only
/// ring-buffered inside the CLI engine (8 KiB tail, surfaced on errors), so a
/// path is what a live-ART investigation needs: `RAYDO_ATMS_TRACE=/path/log`.
fn atms_trace(line: String) {
    match std::env::var_os("RAYDO_ATMS_TRACE") {
        None => {}
        Some(value) => {
            let value = value.to_string_lossy().into_owned();
            if value.is_empty() || value == "1" {
                eprintln!("RAYDOATMS {line}");
                return;
            }
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&value)
            {
                let _ = writeln!(file, "RAYDOATMS {line}");
            }
        }
    }
}

/// One-line description of a decoded `ParcelableCrashInfo` for the guest log.
///
/// Field indices follow `parcelable::SPECS` (which follows the image's
/// `CrashInfo.writeToParcel`): 0 handler class, 1 exception class, 2 message,
/// 3 throw file, 4 throw class, 5 throw method, 6 throw line, 7 stack trace,
/// 8 crash tag.
fn describe_crash_info(crash: Option<&Parcelable>) -> String {
    let Some(p) = crash else {
        return "null crash info".into();
    };
    let field = |i: usize| {
        p.field(i)
            .and_then(Value::as_str)
            .map(std::string::ToString::to_string)
    };
    let class = field(1).unwrap_or_else(|| "<no exception class>".into());
    let message = field(2).unwrap_or_default();
    let mut out = class;
    if !message.is_empty() {
        out.push_str(": ");
        out.push_str(&message);
    }
    if let Some(line) = p.field(6).and_then(Value::as_int) {
        if line > 0 {
            out.push_str(&format!(" (line {line})"));
        }
    }
    let stack = field(7).unwrap_or_default();
    let head: Vec<&str> = stack.lines().take(8).collect();
    if !head.is_empty() {
        out.push_str(" | ");
        out.push_str(&head.join(" | "));
    }
    out.chars().take(600).collect()
}

/// Reduce a decoded `android.content.IntentFilter` parcelable to the facts in
/// [`ReceiverRegistration`]. Field indices follow `parcelable::SPECS` (which
/// follows the image's `IntentFilter.writeToParcel`); a null filter is an empty
/// record, not an error.
/// A registration the runtime's AMS accepted, without a decoded `IntentFilter`
/// (the runtime keeps the decoded actions/categories it matched on).
/// The `IntentFilter` facts a [`ReceiverRegistration`] carries, in the shape
/// the AMS matcher reads.
fn filter_facts(registration: &ReceiverRegistration) -> crate::ams::ReceiverFilter {
    let mut data_types = registration.static_data_types.clone();
    for data_type in &registration.data_types {
        if !data_types.contains(data_type) {
            data_types.push(data_type.clone());
        }
    }
    crate::ams::ReceiverFilter {
        actions: registration.actions.clone(),
        categories: registration.categories.clone(),
        schemes: registration.schemes.clone(),
        data_types,
        scheme_specific_parts: registration
            .scheme_specific_parts
            .iter()
            .map(|pattern| crate::ams::DataPattern {
                pattern: pattern.pattern.clone(),
                kind: pattern.kind,
            })
            .collect(),
        authorities: registration
            .authorities
            .iter()
            .map(|authority| crate::ams::DataAuthority {
                host: authority.host.clone(),
                port: authority.port,
                wild: authority.wild,
            })
            .collect(),
        paths: registration
            .paths
            .iter()
            .map(|pattern| crate::ams::DataPattern {
                pattern: pattern.pattern.clone(),
                kind: pattern.kind,
            })
            .collect(),
        priority: registration.priority,
    }
}

fn receiver_registration_from_parts(
    receiver: u64,
    package: &str,
    actions: Vec<String>,
    categories: Vec<String>,
    flags: i32,
) -> ReceiverRegistration {
    ReceiverRegistration {
        receiver,
        package: package.to_string(),
        receiver_id: String::new(),
        uid: raydo_parcel::calling_uid(),
        required_permission: None,
        flags,
        actions,
        categories,
        ..ReceiverRegistration::default()
    }
}

fn receiver_registration(
    receiver: u64,
    package: &str,
    receiver_id: String,
    flags: i32,
    filter: Option<&Parcelable>,
) -> ReceiverRegistration {
    let mut record = ReceiverRegistration {
        receiver,
        package: package.to_string(),
        receiver_id,
        flags,
        ..ReceiverRegistration::default()
    };
    let Some(filter) = filter else {
        return record;
    };
    record.actions = strings(filter.field(0));
    record.categories = cond_strings(filter.field(1));
    record.schemes = cond_strings(filter.field(2));
    record.static_data_types = cond_strings(filter.field(3));
    record.data_types = cond_strings(filter.field(4));
    record.mime_groups = cond_strings(filter.field(5));
    record.scheme_specific_parts = patterns(filter.field(6));
    record.authorities = authorities(filter.field(7));
    record.paths = patterns(filter.field(8));
    record.priority = filter.field(9).and_then(Value::as_int).unwrap_or(0);
    record.has_static_partial_types = filter.field(10).and_then(Value::as_int).unwrap_or(0) != 0;
    record.has_dynamic_partial_types = filter.field(11).and_then(Value::as_int).unwrap_or(0) != 0;
    record.auto_verify = filter.field(12).and_then(Value::as_int).unwrap_or(0) != 0;
    record.instant_app_visibility = filter.field(13).and_then(Value::as_int).unwrap_or(0);
    record.order = filter.field(14).and_then(Value::as_int).unwrap_or(0);
    // Field 15 is the optional `PersistableBundle`; Raydo records its presence
    // but does not model the bundle body here (it is not filter matching state).
    record
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::StringArray(Some(items))) | Some(Value::StringList(Some(items))) => {
            items.iter().flatten().cloned().collect()
        }
        _ => Vec::new(),
    }
}

/// `Value::Cond { present, values: [StringList] }` -> its strings.
fn cond_strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Cond {
            present: true,
            values,
        }) => values.first().map_or_else(Vec::new, |v| strings(Some(v))),
        _ => Vec::new(),
    }
}

/// `Value::Cond { present, values: [List] }` or a plain `Value::List` -> its elements.
fn cond_list(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::List(Some(items))) => items.iter().collect(),
        Some(Value::Cond {
            present: true,
            values,
        }) => match values.first() {
            Some(Value::List(Some(items))) => items.iter().collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn patterns(value: Option<&Value>) -> Vec<PatternFacts> {
    cond_list(value)
        .into_iter()
        .map(|item| {
            let p = item.as_parcelable();
            PatternFacts {
                pattern: p
                    .and_then(|p| p.field(0))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                kind: p
                    .and_then(|p| p.field(1))
                    .and_then(Value::as_int)
                    .unwrap_or(0),
            }
        })
        .collect()
}

fn authorities(value: Option<&Value>) -> Vec<AuthorityFacts> {
    cond_list(value)
        .into_iter()
        .map(|item| {
            let p = item.as_parcelable();
            AuthorityFacts {
                host: p
                    .and_then(|p| p.field(0))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                wild: p
                    .and_then(|p| p.field(2))
                    .and_then(Value::as_int)
                    .unwrap_or(0)
                    != 0,
                port: p
                    .and_then(|p| p.field(3))
                    .and_then(Value::as_int)
                    .unwrap_or(0),
            }
        })
        .collect()
}

/// One-line receiver/filter summary for the guest log (no secret material: an
/// `IntentFilter` carries only action/category/data matching rules).
fn describe_receiver(r: &ReceiverRegistration) -> String {
    let mut out = format!(
        "registerReceiver receiver={:#x} package={} flags={:#x} actions={:?} categories={:?}",
        r.receiver, r.package, r.flags, r.actions, r.categories
    );
    if !r.schemes.is_empty() {
        out.push_str(&format!(" schemes={:?}", r.schemes));
    }
    if !r.data_types.is_empty() {
        out.push_str(&format!(" types={:?}", r.data_types));
    }
    if !r.static_data_types.is_empty() {
        out.push_str(&format!(" static_types={:?}", r.static_data_types));
    }
    if !r.mime_groups.is_empty() {
        out.push_str(&format!(" mime_groups={:?}", r.mime_groups));
    }
    if !r.authorities.is_empty() {
        out.push_str(&format!(" authorities={:?}", r.authorities));
    }
    if !r.paths.is_empty() {
        out.push_str(&format!(" paths={:?}", r.paths));
    }
    if !r.scheme_specific_parts.is_empty() {
        out.push_str(&format!(" scheme_parts={:?}", r.scheme_specific_parts));
    }
    if r.priority != 0 {
        out.push_str(&format!(" priority={}", r.priority));
    }
    if r.auto_verify {
        out.push_str(" autoVerify");
    }
    if r.has_static_partial_types || r.has_dynamic_partial_types {
        out.push_str(&format!(
            " partial_types=({},{})",
            r.has_static_partial_types, r.has_dynamic_partial_types
        ));
    }
    out.chars().take(600).collect()
}

// ---------------------------------------------------------------------------
// task / back-stack basics
// ---------------------------------------------------------------------------

/// The launch-mode decision for a `startActivity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchDecision {
    /// Deliver `onNewIntent` to the existing top instance (`singleTop`).
    ReuseTop,
    /// Clear the task above the existing instance and reuse it (`singleTask`).
    FinishAboveAndReuse,
    /// Create a new instance in the current task (`standard`).
    NewInstanceInTask,
    /// Create the activity in a new task (`singleInstance` / `NEW_TASK`).
    NewTask,
}

/// Decide how a launch is handled, from the manifest `launchMode` and whether
/// the target is already the top of its task.
///
/// `launch_mode` is the `ActivityInfo.launchMode` encoding:
/// `0=standard, 1=singleTop, 2=singleTask, 3=singleInstance`.
#[must_use]
pub fn decide_launch(launch_mode: i32, top_is_same: bool) -> LaunchDecision {
    match launch_mode {
        1 if top_is_same => LaunchDecision::ReuseTop,
        2 => LaunchDecision::FinishAboveAndReuse,
        3 => LaunchDecision::NewTask,
        _ => LaunchDecision::NewInstanceInTask,
    }
}

/// A minimal task/back-stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskStack {
    /// Monotonic task id.
    pub task_id: i32,
    /// Activity tokens from bottom to top.
    pub activities: Vec<u64>,
}

impl TaskStack {
    /// A new empty task.
    #[must_use]
    pub fn new(task_id: i32) -> Self {
        Self {
            task_id,
            activities: Vec::new(),
        }
    }

    /// Push a new activity on top.
    pub fn push(&mut self, token: u64) {
        self.activities.push(token);
    }

    /// Pop the top activity (the `back` key).
    pub fn pop(&mut self) -> Option<u64> {
        self.activities.pop()
    }

    /// The top activity token.
    #[must_use]
    pub fn top(&self) -> Option<u64> {
        self.activities.last().copied()
    }

    /// Remove everything above `token` (`singleTask` relaunch).
    pub fn clear_above(&mut self, token: u64) -> Vec<u64> {
        let Some(index) = self.activities.iter().position(|t| *t == token) else {
            return Vec::new();
        };
        self.activities.split_off(index + 1)
    }

    /// True when the task is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.activities.is_empty()
    }
}

#[cfg(test)]
mod get_mime_type_filter_tests {
    use super::*;
    use crate::value::Parcelable;

    #[test]
    fn missing_provider_answers_with_an_empty_bundle() {
        let state = Arc::new(Mutex::new(AtmsState::new()));
        let mut service = AtmsService::new(
            AtmsInterface::ActivityManager,
            state,
            Wiring::default(),
        );
        let method = raydo_aidl::lookup_by_name(
            "android.app.IActivityManager",
            "getMimeTypeFilterAsync",
        )
        .expect("method");
        let uri = Value::TypedObject(Parcelable::ordered(
            "android.net.Uri",
            vec![
                Value::Int(1),
                Value::Str8(Some("content://com.android.contacts/contacts".into())),
            ],
        ));
        let callback = Value::TypedObject(Parcelable::ordered(
            "android.os.RemoteCallback",
            vec![Value::Binder(Some(raydo_parcel::BinderId(0x77)))],
        ));
        let result = service
            .call(
                "android.app.IActivityManager",
                method,
                &[uri, Value::Int(0), callback],
            )
            .expect("call");
        assert!(result.reply.is_empty());
        assert_eq!(result.deliveries.len(), 1);
        let mut delivery = result.deliveries.into_iter().next().unwrap();
        assert_eq!(delivery.target, raydo_parcel::BinderId(0x77));
        assert_eq!(delivery.interface, crate::a11y_bind::REMOTE_CALLBACK);
        assert_eq!(delivery.code, 1);
        delivery.data.set_data_position(0);
        delivery
            .data
            .enforce_interface(crate::a11y_bind::REMOTE_CALLBACK)
            .unwrap();
        assert_eq!(delivery.data.read_int32().unwrap(), 1);
        let bundle = crate::parcelable::read_bundle(&mut delivery.data)
            .unwrap()
            .expect("empty bundle");
        assert!(bundle.entries.is_empty());
    }

    #[test]
    fn current_user_is_the_single_system_user() {
        let state = Arc::new(Mutex::new(AtmsState::new()));
        let mut service = AtmsService::new(
            AtmsInterface::ActivityManager,
            state,
            Wiring::default(),
        );
        let id_method = raydo_aidl::lookup_by_name(
            "android.app.IActivityManager",
            "getCurrentUserId",
        )
        .expect("method");
        let id = service
            .call("android.app.IActivityManager", id_method, &[])
            .expect("call");
        assert_eq!(id.reply, vec![Value::Int(0)]);

        let user_method = raydo_aidl::lookup_by_name(
            "android.app.IActivityManager",
            "getCurrentUser",
        )
        .expect("method");
        let user = service
            .call("android.app.IActivityManager", user_method, &[])
            .expect("call");
        let Value::TypedObject(parcelable) = &user.reply[0] else {
            panic!("getCurrentUser must return a UserInfo parcelable");
        };
        assert_eq!(parcelable.class(), Some("android.content.pm.UserInfo"));
        assert_eq!(parcelable.field(0), Some(&Value::Int(0)));
    }
}

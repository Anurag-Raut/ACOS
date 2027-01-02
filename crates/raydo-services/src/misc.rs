//! The small services: accessibility, input devices, text services, autofill,
//! audio, graphics stats, network management, game, virtual device, content
//! capture and voice interaction.
//!
//! Each reply is the value measured in `research/service-layer/services.tsv`
//! (with the trace row cited in the type docs). The rule everywhere is the same
//! as the rest of the layer: answer the measured call exactly, and return a
//! structured `UNSUPPORTED_ANDROID_API` for anything else — never a default
//! success.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::ParcelFd;

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::value::{Bundle, Parcelable, RawFdValue, Value};

// ---------------------------------------------------------------------------
// accessibility
// ---------------------------------------------------------------------------

/// One recorded `IAccessibilityManager.sendAccessibilityEvent` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yEvent {
    /// `AccessibilityEvent.getEventType()` (`TYPE_VIEW_CLICKED` = 1, ...).
    pub event_type: i32,
    /// `AccessibilityEvent.getEventTime()` (0 when the event was not decoded).
    pub event_time: i64,
    pub delivered: bool,
    pub dropped_by: Option<&'static str>,
}

/// One registered `IAccessibilityInteractionConnection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yConnection {
    /// `IWindow` binder the app registered the connection for.
    pub window: u64,
    /// The `IAccessibilityInteractionConnection` binder.
    pub connection: u64,
    /// Package reported by `ViewRootImpl`.
    pub package: String,
}

/// One accessibility window (MODA11Y3 step 1).
///
/// The facts come from the LAYER1 window stack (`crate::wms::WmsState`), which
/// is the one description of the stack composition, the UI tree and input read;
/// the accessibility window id is this module's own (assigned when the app
/// registers its interaction connection or when the window is first listed),
/// because that is the id the app's `ViewRootImpl` is handed back by
/// `addAccessibilityInteractionConnection` and the id the service passes to
/// `findAccessibilityNodeInfoByAccessibilityId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yWindow {
    /// `AccessibilityWindowInfo.getId()`.
    pub id: i32,
    /// The `IWindow` binder id the window was added with.
    pub window: u64,
    /// The registered `IAccessibilityInteractionConnection`, if any.
    pub connection: Option<u64>,
    /// The package that owns the window (`addAccessibilityInteractionConnection`).
    pub package: String,
    /// `AccessibilityWindowInfo` type (`TYPE_APPLICATION` = 1, ...).
    pub type_: i32,
    /// Layer: larger is higher (`getWindows` order is topmost first).
    pub layer: i32,
    /// Window frame in display coordinates.
    pub frame: (i32, i32, i32, i32),
    /// The window is the focused one.
    pub focused: bool,
    /// The window is the active one (AOSP: the focused one while no touch
    /// interaction is in progress).
    pub active: bool,
    pub flags: i32,
    /// `AccessibilityWindowInfo.getTitle()`, from the reported attributes.
    pub title: Option<String>,
    /// `AccessibilityWindowInfo.getLocales()`, from the reported attributes.
    pub locales: Option<String>,
}

/// One `AccessibilityWindowAttributes` reported for a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yWindowAttributes {
    /// Accessibility window id the attributes apply to.
    pub window_id: i32,
    /// `AccessibilityWindowAttributes.getWindowTitle()`.
    pub title: Option<String>,
    /// `LocaleList` string representation.
    pub locales: Option<String>,
}

/// One interaction request relayed to an app's
/// `IAccessibilityInteractionConnection` (MODA11Y3 step 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yInteraction {
    /// `IAccessibilityServiceConnection` transaction code (3 = by id, 4 = by
    /// text, 5 = by view id, 8 = perform action).
    pub code: u32,
    /// The accessibility window id the request named (resolved).
    pub window: i32,
    /// The `interactionId` the app must echo in the callback.
    pub interaction_id: i32,
    /// The `IWindow` binder whose connection the request went to.
    pub window_binder: u64,
}

/// The bounded interaction log (an always-on service polls).
const MAX_INTERACTIONS: usize = 128;

/// One system-initiated bind waiting for the app's `publishService` reply.
#[derive(Debug, Clone, PartialEq)]
pub struct A11yPendingBind {
    /// `package/.Class` as enabled in the secure settings.
    pub component: String,
    /// Package of the enabled service.
    pub package: String,
    /// Fully-qualified service class.
    pub class: String,
    /// The bind token that must come back in `publishService`.
    pub token: u64,
    /// `bindSeq` reported to the app (AOSP's monotonic per-bind sequence).
    pub seq: i64,
    /// The `ServiceInfo` parcel the bind was created with.
    pub info: crate::value::Parcelable,
}

/// One bound `AccessibilityService` (`onServiceConnected` ran).
#[derive(Debug, Clone, PartialEq)]
pub struct A11yBoundService {
    /// `package/.Class`.
    pub component: String,
    /// Package of the bound service.
    pub package: String,
    /// Fully-qualified class.
    pub class: String,
    /// The bind token the system created the service with (`plan_bind`'s
    /// `scheduleCreateService`/`scheduleBindService` token). The unbind pair
    /// (`scheduleUnbindService` + `scheduleStopService`) names it.
    pub token: u64,
    /// The app-side `IAccessibilityServiceClient` binder (`onBind`'s reply).
    pub binder: u64,
    /// `IAccessibilityServiceConnection` connection id handed to the service.
    pub connection_id: i32,
    /// The system-side connection node the service received.
    pub connection: u64,
    /// The window token passed to `init`.
    pub window_token: u64,
    /// The info the service last set through `setServiceInfo`, if any.
    pub service_info: Option<crate::value::Value>,
    /// The `AccessibilityServiceInfo` the bind was made with.
    pub bind_info: crate::value::Parcelable,
}

/// The connected `UiAutomation` service of the instrumented test process.
#[derive(Debug, Clone, PartialEq)]
pub struct A11yAutomation {
    /// The test process's `IAccessibilityServiceClient`.
    pub client: u64,
    /// The system-side `IAccessibilityServiceConnection` node handed to it.
    pub connection: u64,
    /// Connection id registered with `AccessibilityInteractionClient`.
    pub connection_id: i32,
    /// The overlay window token passed to `init`.
    pub window_token: u64,
    /// The `UiAutomation` flags of `connect`.
    pub flags: i32,
    /// The `AccessibilityServiceInfo` the automation runs with.
    pub service_info: crate::value::Parcelable,
    /// `false` for `FLAG_DONT_USE_ACCESSIBILITY`.
    pub use_accessibility: bool,
    /// Adopted shell permissions, in adopt order.
    pub adopted_permissions: Vec<String>,
    /// `true` after `adoptShellPermissionIdentity`.
    pub permission_identity: bool,
    /// `true` when `adoptShellPermissionIdentity` adopted all shell
    /// permissions (a null `permissions` argument).
    pub adopted_all_permissions: bool,
    /// The rotation observed by `connect` when rotation was frozen.
    pub initial_frozen_rotation: Option<i32>,
}

/// Which accessibility connection a transaction arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yRole {
    /// A manifest-declared accessibility service bound through settings.
    Service,
    /// The instrumented test process's `UiAutomation`.
    Automation,
}

/// `IAccessibilityManager` state.
///
/// ADR-0029's `accessibility` module owns the enabled/disabled state that the
/// stock service answered as a constant. The state is shared with the module
/// (which writes the secure settings at attach) and with the settings provider
/// (`Settings.Secure.getInt` must read exactly what the module wrote).
#[derive(Debug, Default)]
pub struct A11yState {
    /// The active `UiAutomation` connection, when an instrumented run
    /// connected one.
    pub automation: Option<A11yAutomation>,
    /// The activity-task state `performGlobalAction(HOME)` launches through.
    pub atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
    /// The session's runtime-permission table, shared with the PMS and
    /// `permissions` module, for `UiAutomation` permission operations.
    pub permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    /// Registered client binders.
    pub clients: Vec<u64>,
    /// Next client id (the reference returns 1).
    pub next_client_id: i64,
    /// The `Settings.Secure` table the module writes; `None` in a bare host
    /// built without the settings provider (the tests construct that shape).
    pub settings: Option<Arc<Mutex<crate::provider::SettingsState>>>,
    /// `Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES` entries, in enable
    /// order (`pkg/.Class` as stored on the device).
    pub enabled_services: Vec<String>,
    /// `Settings.Secure.ACCESSIBILITY_ENABLED`.
    pub enabled: bool,
    pub introspection: bool,
    /// The `Settings.Secure` generation this state was last reconciled
    /// against (`a11y_bind::sync_enabled_services`): a write moves the
    /// generation, which is the settings observer's trigger.
    pub observed_secure_generation: Option<i32>,
    /// The `setState` flag word the connected manager clients were last told
    /// about. Deliberately **not** updated by `enable_services`/`disable`:
    /// those write the settings table first, so the next reconciliation
    /// compares the new state against what clients last saw and notifies them
    /// for control-path changes and touch-exploration-only changes alike.
    pub notified_flags: i32,
    /// The enabled-service list the clients were last told about (see
    /// `notified_flags`).
    pub notified_services: Vec<String>,
    /// The packed UI-timeout pair clients were last told about.
    pub notified_ui_timeout: Option<i64>,
    /// The most recent events (bounded, newest last).
    pub events: Vec<A11yEvent>,
    /// Every interaction connection the app registered.
    pub connections: Vec<A11yConnection>,
    /// Set when a call arrived that this module cannot answer honestly.
    pub unsupported: Vec<String>,
    /// The package manager, so the installed service list is read from the
    /// **installed** APK (after attach) and not from the launch config.
    pub pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    /// The app process's `IApplicationThread`, captured from
    /// `attachApplication`; the bind has no target before that.
    pub app_thread: Option<u64>,
    /// Per-package `IApplicationThread` map for multi-process sessions (e.g.
    /// primary app + hot-attached `com.android.settings`), so attaching a
    /// secondary process never redirects a service bind to the wrong process.
    pub app_threads: std::collections::BTreeMap<String, u64>,
    /// The bind that is in flight (deliveries queued, `publishService` not yet
    /// received).
    pub pending_bind: Option<A11yPendingBind>,
    /// The bound service (`onServiceConnected` ran on the app side).
    pub bound_service: Option<A11yBoundService>,
    /// `bindSeq` counter for system-initiated binds.
    pub next_bind_seq: i64,
    /// `disableSelf()` was called by the service.
    pub self_disabled: bool,
    /// The LAYER1 window-manager state `getWindows` reads. `None` in a bare
    /// host (unit tests construct that shape); the module then reports no
    /// windows instead of inventing them.
    pub windows: Option<Arc<Mutex<crate::wms::WmsState>>>,
    /// The session's input channels.
    ///
    /// `performGlobalAction(GLOBAL_ACTION_BACK)` is routed through the same
    /// path a scenario `back`/`raydo key back` takes (a real `KEYCODE_BACK` on
    /// the window's `InputChannel`), so the app's own `Window` decides — a
    /// dialog dismisses first, then the activity finishes. `None` in a bare
    /// host: the action is then a structured refusal, never a fake `true`.
    pub input: Option<crate::window_session::input_dispatch::InputHost>,
    /// accessibility window id assigned to each `IWindow` binder.
    pub window_ids: Vec<(u64, i32)>,
    /// Next accessibility window id (1-based, never reused).
    pub next_window_id: i32,
    /// Window attributes reported for known windows.
    pub window_attributes: Vec<A11yWindowAttributes>,
    /// Interaction requests relayed to an app connection (bounded).
    pub interactions: Vec<A11yInteraction>,
    /// The bound service's `<accessibility-service>` meta-data
    /// (`AccessibilityServiceInfo.parseServiceInfo`): the capabilities and
    /// flags `AccessibilitySecurityPolicy` gates the interaction surface on.
    /// `None` while nothing is bound, and for a service that declares no
    /// meta-data — which is the AOSP answer an unprivileged service gets.
    pub service_config: Option<crate::a11y_config::A11yServiceConfig>,
    /// Window-stack changes the bound service has not been told about yet.
    ///
    /// AOSP's `AccessibilityWindowManager` emits one
    /// `AccessibilityEvent.TYPE_WINDOWS_CHANGED` per added/removed/changed
    /// window, and that event is what clears a service's
    /// `AccessibilityCache` (`AccessibilityCache.onAccessibilityEvent`).
    /// Without it a bound service that already asked `getWindows()` answers
    /// every later query from the cache and never sees a window added after
    /// its first query. Bounded like `events`.
    pub windows_changed: Vec<A11yWindowChange>,
    /// The compositor-client (C1) state: the newest composited frame and the
    /// `FLAG_SECURE` answer `takeScreenshot` needs.
    ///
    /// AOSP's `takeScreenshot` captures the display
    /// (`DisplayManagerInternal.userScreenshot`) and fails with
    /// `ERROR_TAKE_SCREENSHOT_SECURE_WINDOW` when a secure window is showing.
    /// Raydo's composited frame is C1's, so the module reads exactly that.
    /// `None` in a bare host (unit tests): a screenshot then answers
    /// `ERROR_TAKE_SCREENSHOT_INVALID_DISPLAY`, never pixels it does not have.
    pub compositor: Option<Arc<Mutex<crate::surface_client::SurfaceState>>>,
    /// `mRequestTakeScreenshotTimestampMs`: the last `takeScreenshot` request,
    /// for `ACCESSIBILITY_TAKE_SCREENSHOT_REQUEST_INTERVAL_TIMES_MS`.
    pub last_screenshot_ms: Option<i64>,
    /// Gesture sequences the module published, and their outcome (bounded).
    pub gestures: Vec<A11yGestureRecord>,
    /// Screenshot requests and their status (bounded).
    pub screenshots: Vec<A11yScreenshotRecord>,
    /// Guest callbacks this service holds strong references on: the
    /// `IAccessibilityManagerClient` of every connected app, the
    /// `IAccessibilityInteractionConnection` of every window, and the bound
    /// accessibility service's `IAccessibilityServiceClient` (`crate::refs`).
    /// The host's reference is what keeps a client's node rooted between
    /// `addClient` and `removeClient`; a detach releases whatever is left.
    pub refs: crate::refs::GuestRefs,
    pub spawn_requests: Vec<(String, String)>,
    pub spawn_requested: Vec<String>,
    pub awaiting_process: Option<String>,
    pub service_uses_cache: bool,
    pub service_package_names: Vec<String>,
    pub drop_connection_node: bool,
    pub delivered_counts: std::collections::BTreeMap<i32, u32>,
    pub dropped_counts: std::collections::BTreeMap<&'static str, u32>,
}

/// One `dispatchGesture` request, as the module served it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yGestureRecord {
    /// `AccessibilityService.mSequence`.
    pub sequence: i32,
    /// How many `MotionEvent`s the `ParceledListSlice` carried.
    pub events: usize,
    /// The boolean `dispatchGesture` answered: the request was accepted and its
    /// events will be published on the stroke's own timeline.
    pub accepted: bool,
    /// How many of those events have been published so far. The stroke is
    /// paced over its declared duration (AOSP's `MotionEventInjector` shape),
    /// so this trails `events` until the last one is due.
    pub published: usize,
    /// `true` when every event was published on the session input channel.
    pub delivered: bool,
    /// Why delivery failed (only when `delivered` is false).
    pub reason: Option<String>,
}

/// One `dispatchGesture` in flight, paced over its declared timeline.
///
/// AOSP's `MotionEventInjector` posts every sampled `MotionEvent` on its handler
/// with `delay = eventTime - now`, so the stroke keeps its *arrival* cadence:
/// `VelocityTracker`, touch slop and `OverScroller` see what a finger produces.
/// Publishing the whole stream in one turn does not: the guest's
/// `InputEventReceiver` batches it and a `ScrollView` applies only the
/// slop-crossing delta (measured: 11 px of a 400 px stroke).
///
/// Raydo keeps AOSP's shape on the peer's deadline-driven idle turn instead of a
/// handler thread: [`crate::a11y_bind::A11yConnectionNode::next_delivery_deadline`]
/// answers the next event's arrival instant and `advance_timed` publishes the
/// events that are due, so an idle session wakes exactly at the stroke's sample
/// times and never polls.
#[derive(Debug)]
pub struct PacedGesture {
    /// `AccessibilityService.mSequence`.
    pub sequence: i32,
    /// The window input channel the stroke goes to.
    pub token: raydo_parcel::BinderId,
    /// The client binder whose `onPerformGestureResult` answers when the last
    /// event has gone out.
    pub client: u64,
    /// The guest's own sampled events, `eventTime` anchored at [`Self::base_ns`].
    pub events: Vec<crate::input_channel::MotionEvent>,
    /// Index of the next event to publish.
    pub next: usize,
    /// Host `Instant` the stroke's `downTime` was stamped at.
    pub started: std::time::Instant,
    /// `eventTime` of the first event (the stroke's `downTime`).
    pub base_ns: i64,
}

impl PacedGesture {
    /// The host instant event `index` is due: the stroke's start plus the
    /// event's own offset, which is the guest's declared timeline unchanged.
    #[must_use]
    pub fn due(&self, index: usize) -> std::time::Instant {
        let offset = self.events[index]
            .event_time
            .saturating_sub(self.base_ns)
            .max(0);
        self.started
            + std::time::Duration::from_nanos(u64::try_from(offset).unwrap_or(u64::MAX / 2))
    }

    /// The next arrival instant, or `None` once every event is published.
    #[must_use]
    pub fn next_due(&self) -> Option<std::time::Instant> {
        (self.next < self.events.len()).then(|| self.due(self.next))
    }
}

/// One `takeScreenshot` request, as the module served it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yScreenshotRecord {
    /// The requested display id.
    pub display_id: i32,
    /// `AccessibilityService.TAKE_SCREENSHOT_SUCCESS` or one `ERROR_*` code
    /// (`-1` for the capability refusal, which AOSP throws instead of sending
    /// a status).
    pub status: i32,
}

/// One pending `TYPE_WINDOWS_CHANGED` event, as the window manager produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct A11yWindowChange {
    /// The changed window's `IWindow` binder id (the accessibility window id
    /// is assigned when the event is built).
    pub window: u64,
    /// `AccessibilityEvent.WINDOWS_CHANGE_*` mask.
    pub changes: i32,
}

const FLAG_NOT_FOCUSABLE: i32 = 0x8;
const FLAG_NOT_TOUCHABLE: i32 = 0x10;

/// Synthetic window key and id for the in-process IME overlay, which is not a
/// WMS `IWindow` but is a `TYPE_INPUT_METHOD` accessibility window on Android.
const A11Y_IME_WINDOW: u64 = u64::MAX;
const A11Y_IME_WINDOW_ID: i32 = i32::MAX - 1;
const A11Y_IME_PACKAGE: &str = "com.android.inputmethod.latin";

/// Keep the event log bounded; an always-on UI sends thousands of events.
const MAX_EVENTS: usize = 256;

impl A11yState {
    /// New disabled state with no settings table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            automation: None,
            atms: None,
            permissions: None,
            clients: Vec::new(),
            refs: crate::refs::GuestRefs::new(),
            next_client_id: 1,
            settings: None,
            enabled_services: Vec::new(),
            enabled: false,
            introspection: false,
            observed_secure_generation: None,
            notified_flags: 0,
            notified_services: Vec::new(),
            notified_ui_timeout: None,
            events: Vec::new(),
            connections: Vec::new(),
            unsupported: Vec::new(),
            pms: None,
            app_thread: None,
            app_threads: std::collections::BTreeMap::new(),
            pending_bind: None,
            bound_service: None,
            next_bind_seq: 0,
            self_disabled: false,
            windows: None,
            input: None,
            window_ids: Vec::new(),
            next_window_id: 1,
            window_attributes: Vec::new(),
            interactions: Vec::new(),
            service_config: None,
            windows_changed: Vec::new(),
            compositor: None,
            last_screenshot_ms: None,
            gestures: Vec::new(),
            screenshots: Vec::new(),
            spawn_requests: Vec::new(),
            spawn_requested: Vec::new(),
            awaiting_process: None,
            service_uses_cache: false,
            service_package_names: Vec::new(),
            drop_connection_node: false,
            delivered_counts: std::collections::BTreeMap::new(),
            dropped_counts: std::collections::BTreeMap::new(),
        }
    }

    /// `AccessibilityManagerService.getRecommendedTimeoutMillisLocked`:
    /// `IntPair.of(interactive, nonInteractive)` packed into one long, read
    /// from the secure settings keys the accessibility settings UI writes.
    #[must_use]
    pub fn ui_timeout_packed(&self) -> i64 {
        let read = |key: &str| -> i64 {
            self.settings
                .as_ref()
                .and_then(|settings| {
                    settings
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .secure
                        .get(key)
                        .and_then(|value| value.trim().parse::<i32>().ok())
                })
                .map_or(0, i64::from)
        };
        let interactive = read("accessibility_interactive_ui_timeout_ms");
        let non_interactive = read("accessibility_non_interactive_ui_timeout_ms");
        (interactive << 32) | (non_interactive & 0xffff_ffff)
    }

    /// New disabled state that writes through to `settings`.
    #[must_use]
    pub fn with_settings(settings: Arc<Mutex<crate::provider::SettingsState>>) -> Self {
        let state = Self {
            settings: Some(settings),
            ..Self::new()
        };
        // Take the initial value from the settings table: the launch config is
        // the equivalent of switching the service on in Settings, and a host
        // that was seeded with the value must boot in the same state.
        let (enabled, services) = match &state.settings {
            Some(settings) => {
                let settings = settings
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    settings
                        .secure
                        .get("accessibility_enabled")
                        .is_some_and(|v| v == "1"),
                    settings
                        .secure
                        .get("enabled_accessibility_services")
                        .map(|raw| {
                            raw.split(':')
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default(),
                )
            }
            None => (false, Vec::new()),
        };
        Self {
            enabled,
            enabled_services: services,
            ..state
        }
    }

    /// Turn the service list on (the launch config's `enable: [...]`).
    ///
    /// Writes `Settings.Secure.ACCESSIBILITY_ENABLED` and
    /// `ENABLED_ACCESSIBILITY_SERVICES` the same way
    /// `AccessibilityManagerService.setAccessibilityEnabled` does, then records
    /// the list this session believes is enabled.
    pub fn enable_services(&mut self, services: &[String]) -> Result<()> {
        for service in services {
            validate_component(service)?;
        }
        let Some(settings) = &self.settings else {
            if services.is_empty() {
                self.enabled_services.clear();
                self.enabled = false;
                return Ok(());
            }
            return Err(ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "host has no settings provider, so the secure settings cannot be written"
                    .into(),
            });
        };
        {
            let mut settings = settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // `put`, not a map insert: a real settings write bumps the
            // namespace generation, which is the counter
            // `Settings$GenerationTracker` hands the system's observers — the
            // trigger `a11y_bind::sync_enabled_services` reads.
            settings.put(
                crate::provider::Namespace::Secure,
                "enabled_accessibility_services",
                &services.join(":"),
            );
            settings.put(
                crate::provider::Namespace::Secure,
                "accessibility_enabled",
                if services.is_empty() { "0" } else { "1" },
            );
        }
        self.enabled_services = services.to_vec();
        self.enabled = !services.is_empty();
        Ok(())
    }

    /// Turn accessibility off and clear the secure settings (detach).
    pub fn disable(&mut self) {
        if let Some(settings) = &self.settings {
            let mut settings = settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            settings.put(
                crate::provider::Namespace::Secure,
                "enabled_accessibility_services",
                "",
            );
            settings.put(
                crate::provider::Namespace::Secure,
                "accessibility_enabled",
                "0",
            );
        }
        self.enabled_services.clear();
        self.enabled = false;
        self.connections.clear();
        // A bound service keeps no overlay authority once the module is turned
        // off: AOSP removes the accessibility window token with the service.
        if let Some(token) = self.bound_service.as_ref().map(|bound| bound.window_token) {
            self.release_overlay_token(token);
        }
        if let Some(bound) = self.bound_service.take() {
            self.refs.release(raydo_parcel::BinderId(bound.binder));
        }
        self.reset_bind_state();
    }

    fn reset_bind_state(&mut self) {
        self.pending_bind = None;
        self.awaiting_process = None;
        self.spawn_requests.clear();
        self.spawn_requested.clear();
        self.service_config = None;
        self.service_package_names.clear();
        self.service_uses_cache = false;
        self.drop_connection_node = true;
    }

    pub fn process_died(
        &mut self,
        tag: u32,
        owned_binders: &[raydo_parcel::BinderId],
    ) -> (bool, Vec<raydo_parcel::BinderId>) {
        let owned = |binder: u64| {
            owned_binders.iter().any(|b| b.0 == binder)
                || (binder & crate::host::GUEST_BINDER_TAG != 0
                    && crate::atms::process_tag_of(binder) == tag)
        };
        let mut drop_node = false;
        let pending_dead = self
            .pending_bind
            .as_ref()
            .and_then(|pending| self.app_thread_for(&pending.package))
            .is_some_and(owned);
        if pending_dead {
            self.pending_bind = None;
            self.service_config = None;
            self.service_package_names.clear();
            self.service_uses_cache = false;
            drop_node = true;
        }
        if self.bound_service.as_ref().is_some_and(|b| owned(b.binder)) {
            if let Some(bound) = self.bound_service.take() {
                self.release_overlay_token(bound.window_token);
                self.refs.release(raydo_parcel::BinderId(bound.binder));
            }
            self.service_config = None;
            self.service_package_names.clear();
            self.service_uses_cache = false;
            drop_node = true;
        }
        if self
            .automation
            .as_ref()
            .is_some_and(|automation| owned(automation.client) || owned(automation.connection))
        {
            if let Some(automation) = self.automation.take() {
                self.release_overlay_token(automation.window_token);
                self.refs.release(raydo_parcel::BinderId(automation.client));
            }
        }
        if drop_node {
            self.awaiting_process = None;
            self.spawn_requests.clear();
            self.spawn_requested.clear();
        }
        self.app_threads.retain(|_, thread| !owned(*thread));
        if self.app_thread.is_some_and(owned) {
            self.app_thread = self.app_threads.values().next().copied();
        }
        let dead_clients: Vec<u64> = self.clients.iter().copied().filter(|c| owned(*c)).collect();
        self.clients.retain(|c| !owned(*c));
        for client in dead_clients {
            self.refs.release(raydo_parcel::BinderId(client));
        }
        let dead_connections: Vec<u64> = self
            .connections
            .iter()
            .filter(|c| owned(c.connection) || owned(c.window))
            .map(|c| c.connection)
            .collect();
        for connection in &dead_connections {
            self.refs.release(raydo_parcel::BinderId(*connection));
        }
        let dead_windows: Vec<u64> = self
            .connections
            .iter()
            .filter(|c| owned(c.connection) || owned(c.window))
            .map(|c| c.window)
            .collect();
        self.connections
            .retain(|c| !(owned(c.connection) || owned(c.window)));
        for window in dead_windows {
            self.forget_window(window);
        }
        (drop_node, self.refs.drain_released())
    }

    /// `IWindowManager.addWindowToken(token, TYPE_ACCESSIBILITY_OVERLAY)`:
    /// record the overlay token the a11y manager created for a bound service,
    /// so the WMS accepts only that service's `TYPE_ACCESSIBILITY_OVERLAY`
    /// windows (`WindowManagerService.java:1630-1640, 9914-9928`).
    pub fn register_overlay_token(&mut self, token: u64) {
        if let Some(windows) = &self.windows {
            windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .wm
                .add_overlay_token(raydo_parcel::binder::BinderId(token));
        }
    }

    /// `IWindowManager.removeWindowToken`: the service is gone.
    pub fn release_overlay_token(&mut self, token: u64) {
        if let Some(windows) = &self.windows {
            windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .wm
                .remove_overlay_token(raydo_parcel::binder::BinderId(token));
        }
    }

    /// The `setState` flag word: bit 0 enabled, bit 1 touch exploration.
    ///
    /// `AccessibilityUserState.getClientStateLocked` includes a connected
    /// `UiAutomation` that uses the accessibility subsystem in the enabled bit.
    #[must_use]
    pub fn flags(&self) -> i32 {
        let mut bits = 0;
        let automation_introspects = self
            .automation
            .as_ref()
            .is_some_and(|automation| automation.use_accessibility);
        if self.enabled || self.introspection || automation_introspects {
            bits |= 1;
        }
        if self.settings.as_ref().is_some_and(|settings| {
            settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .secure
                .get("touch_exploration_enabled")
                .is_some_and(|v| v == "1")
        }) {
            bits |= 2;
        }
        bits
    }

    /// `AccessibilitySecurityPolicy.canRetrieveWindowContentLocked`: may the
    /// bound service read window content at all?
    #[must_use]
    pub fn can_retrieve_window_content(&self) -> bool {
        self.service_config
            .is_some_and(|config| config.can_retrieve_window_content())
    }

    /// `AccessibilitySecurityPolicy.canRetrieveWindowsLocked`: the window
    /// **list** (`getWindows`/`getWindow`) needs the content capability *and*
    /// `FLAG_RETRIEVE_INTERACTIVE_WINDOWS`.
    #[must_use]
    pub fn can_retrieve_windows(&self) -> bool {
        self.service_config
            .is_some_and(|config| config.can_retrieve_windows())
    }

    /// `AccessibilitySecurityPolicy.canTakeScreenshotLocked`: the service
    /// declared `canTakeScreenshot`.
    #[must_use]
    pub fn can_take_screenshot(&self) -> bool {
        self.service_config
            .is_some_and(|config| config.can_take_screenshot())
    }

    /// `AccessibilitySecurityPolicy.canPerformGestures`: the service declared
    /// `canPerformGestures`.
    #[must_use]
    pub fn can_perform_gestures(&self) -> bool {
        self.service_config
            .is_some_and(|config| config.can_perform_gestures())
    }

    /// The capabilities word of an `AccessibilityServiceInfo` payload.
    fn info_capabilities(info: &crate::value::Parcelable) -> i32 {
        info_field(info, 11).and_then(Value::as_int).unwrap_or(0)
    }

    /// The flags word of an `AccessibilityServiceInfo` payload.
    fn info_flags(info: &crate::value::Parcelable) -> i32 {
        info_field(info, 6).and_then(Value::as_int).unwrap_or(0)
    }

    /// The capabilities of `role`'s `AccessibilityServiceInfo`.
    #[must_use]
    pub fn role_capabilities(&self, role: A11yRole) -> i32 {
        match role {
            A11yRole::Service => self
                .service_config
                .map_or(0, |config| config.capabilities),
            A11yRole::Automation => self
                .automation
                .as_ref()
                .filter(|automation| automation.use_accessibility)
                .map_or(0, |automation| Self::info_capabilities(&automation.service_info)),
        }
    }

    /// `AccessibilitySecurityPolicy.canRetrieveWindowContentLocked` for `role`.
    #[must_use]
    pub fn role_can_retrieve_window_content(&self, role: A11yRole) -> bool {
        match role {
            A11yRole::Service => self.can_retrieve_window_content(),
            A11yRole::Automation => self.role_capabilities(role) & 1 != 0,
        }
    }

    /// `AccessibilitySecurityPolicy.canRetrieveWindowsLocked` for `role`.
    #[must_use]
    pub fn role_can_retrieve_windows(&self, role: A11yRole) -> bool {
        match role {
            A11yRole::Service => self.can_retrieve_windows(),
            A11yRole::Automation => {
                if !self.role_can_retrieve_window_content(role) {
                    return false;
                }
                self.automation
                    .as_ref()
                    .is_some_and(|automation| {
                        automation.use_accessibility
                            && Self::info_flags(&automation.service_info) & 0x40 != 0
                    })
            }
        }
    }

    /// `AccessibilitySecurityPolicy.canTakeScreenshotLocked` for `role`.
    #[must_use]
    pub fn role_can_take_screenshot(&self, role: A11yRole) -> bool {
        match role {
            A11yRole::Service => self.can_take_screenshot(),
            A11yRole::Automation => self.role_capabilities(role) & (1 << 7) != 0,
        }
    }

    /// `AccessibilitySecurityPolicy.canPerformGestures` for `role`.
    #[must_use]
    pub fn role_can_perform_gestures(&self, role: A11yRole) -> bool {
        match role {
            A11yRole::Service => self.can_perform_gestures(),
            A11yRole::Automation => self.role_capabilities(role) & (1 << 5) != 0,
        }
    }

    /// `AbstractAccessibilityServiceConnection.mFetchFlags`: the flags the
    /// system connection ORs into every accessibility interaction request.
    ///
    /// `AccessibilityServiceInfo` flags map to the `AccessibilityNodeInfo`
    /// service-request bits the app's `View` reads: report view ids (`1 << 8`),
    /// include not important views (`1 << 7`) and accessibility tool (`1 << 9`).
    #[must_use]
    pub fn role_fetch_flags(&self, role: A11yRole) -> i32 {
        let info = match role {
            A11yRole::Service => self.bound_info(),
            A11yRole::Automation => self
                .automation
                .as_ref()
                .filter(|automation| automation.use_accessibility)
                .map(|automation| Value::Parcelable(automation.service_info.clone())),
        };
        let Some(Value::Parcelable(info)) = info else {
            return 0;
        };
        let flags = Self::info_flags(&info);
        let mut fetch = 0;
        if flags & 0x2 != 0 {
            fetch |= 1 << 7;
        }
        if flags & 0x10 != 0 {
            fetch |= 1 << 8;
        }
        if matches!(info_field(&info, 18), Some(Value::Bool(true))) {
            fetch |= 1 << 9;
        }
        fetch
    }

    /// The `AccessibilityServiceInfo` `role` answers from.
    #[must_use]
    pub fn role_info(&self, role: A11yRole) -> Option<Value> {
        match role {
            A11yRole::Service => self.bound_info(),
            A11yRole::Automation => self
                .automation
                .as_ref()
                .filter(|automation| automation.use_accessibility)
                .map(|automation| Value::Parcelable(automation.service_info.clone())),
        }
    }

    /// Record `setServiceInfo` for `role`.
    pub fn role_set_service_info(&mut self, role: A11yRole, value: Option<Value>) {
        match role {
            A11yRole::Service => self.set_service_info(value),
            A11yRole::Automation => match (self.automation.as_mut(), value) {
                (Some(automation), Some(Value::Parcelable(info))) => {
                    automation.service_info = info;
                }
                (Some(_), _) => {}
                (None, _) => self
                    .unsupported
                    .push("UiAutomation setServiceInfo without a connection".into()),
            },
        }
    }

    /// The client binder `role` receives events and callbacks on.
    #[must_use]
    pub fn role_client(&self, role: A11yRole) -> Option<u64> {
        match role {
            A11yRole::Service => self.bound_service.as_ref().map(|bound| bound.binder),
            A11yRole::Automation => self
                .automation
                .as_ref()
                .filter(|automation| automation.use_accessibility)
                .map(|automation| automation.client),
        }
    }

    /// The connection id `role`'s window info carries.
    #[must_use]
    pub fn role_connection_id(&self, role: A11yRole) -> i32 {
        match role {
            A11yRole::Service => self
                .bound_service
                .as_ref()
                .map_or(-1, |bound| bound.connection_id),
            A11yRole::Automation => self
                .automation
                .as_ref()
                .filter(|automation| automation.use_accessibility)
                .map_or(-1, |automation| automation.connection_id),
        }
    }

    /// The event filter for `role`.
    #[must_use]
    pub fn event_filter_for(&self, role: A11yRole) -> crate::a11y_event::EventFilter {
        match role {
            A11yRole::Service => self.event_filter(),
            A11yRole::Automation => {
                let Some(automation) = self
                    .automation
                    .as_ref()
                    .filter(|automation| automation.use_accessibility)
                else {
                    return crate::a11y_event::EventFilter {
                        event_types: 0,
                        package_names: Vec::new(),
                        flags: 0,
                        can_retrieve_content: false,
                    };
                };
                let info = &automation.service_info;
                let event_types = info_field(info, 0).and_then(Value::as_int).unwrap_or(0);
                let mut package_names = Vec::new();
                if let Some(Value::StringArray(names)) = info_field(info, 1) {
                    package_names = names.iter().flatten().flatten().cloned().collect();
                }
                crate::a11y_event::EventFilter {
                    event_types,
                    package_names,
                    flags: Self::info_flags(info),
                    can_retrieve_content: Self::info_capabilities(info) & 1 != 0,
                }
            }
        }
    }

    /// `SystemClock.uptimeMillis()`-shaped now, for the screenshot rate limit.
    #[must_use]
    pub fn uptime_ms() -> i64 {
        crate::input_channel::monotonic_nanos() / 1_000_000
    }

    /// The window and window-local origin a touch gesture starts in.
    ///
    /// AOSP's `MotionEventInjector` injects into the display and the display
    /// dispatch picks the window under the touch point (`findTouchedWindowAt`).
    /// Raydo publishes per window channel, so when the session has a layer stack
    /// the target is the touchable window under `(x, y)` with the point in its
    /// own space. A point with no touchable live window under it has no target:
    /// the caller answers the gesture as cancelled instead of sending it to
    /// some other window. A bare host with no layer stack keeps the focused
    /// window fallback.
    pub fn gesture_target(
        &self,
        x: f32,
        y: f32,
    ) -> Result<(raydo_parcel::BinderId, (i32, i32))> {
        let Some(input) = self.input.as_ref() else {
            return Err(ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "dispatchGesture needs the session's input channels; this host has \
                         none (a bare host or the rust VM)"
                    .to_string(),
            });
        };
        if input.has_window_stack() {
            let target = input.touch_target(x, y).ok_or_else(|| {
                ServiceError::ModuleRejected {
                    module: "accessibility",
                    detail: format!(
                        "dispatchGesture: no touchable window at ({x}, {y})"
                    ),
                }
            })?;
            return Ok((target.token, target.origin));
        }
        input
            .focused_token()
            .map(|token| (token, (0, 0)))
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "dispatchGesture: no focused window input channel yet".to_string(),
            })
    }

    /// `true` when `token`'s input channel still has a live guest end.
    ///
    /// `dispatchGesture` checks this before it answers `true`: a paced stroke
    /// whose first event would land on a dead channel had to fail at the
    /// request, not after the app was told it was accepted.
    #[must_use]
    pub fn gesture_channel_is_live(&self, token: raydo_parcel::BinderId) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.is_live(token))
    }

    /// Publish a decoded gesture on the session's input channel.
    ///
    /// The events are the guest's own samples (the framework's
    /// `GestureDescription$MotionEventGenerator` produced them), so their
    /// `eventTime`s are published unchanged and the stroke keeps its timing.
    pub fn publish_gesture(
        &self,
        token: raydo_parcel::BinderId,
        events: &[crate::input_channel::MotionEvent],
    ) -> std::result::Result<(), String> {
        let Some(input) = self.input.as_ref() else {
            return Err("no session input channels".to_string());
        };
        let mut dispatch = input
            .state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        dispatch
            .inject_motion_series(token, events)
            .map(|_gesture| ())
            .map_err(|error| error.to_string())
    }

    /// Note that one more event of `sequence`'s stroke was published.
    pub fn note_gesture_published(&mut self, sequence: i32, published: usize) {
        if let Some(record) = self
            .gestures
            .iter_mut()
            .find(|record| record.sequence == sequence)
        {
            record.published = published;
        }
    }

    /// Finish a stroke: every event published (`delivered`) or a failure named
    /// by `reason`. The record is the host-side half of the answer; the
    /// service's own `onPerformGestureResult` is the other.
    pub fn finish_gesture(&mut self, sequence: i32, delivered: bool, reason: Option<String>) {
        if let Some(record) = self
            .gestures
            .iter_mut()
            .find(|record| record.sequence == sequence)
        {
            record.delivered = delivered;
            if delivered {
                record.published = record.events;
            }
            if reason.is_some() {
                record.reason = reason;
            }
        }
    }

    /// Record one event (bounded).
    pub fn record_event(&mut self, event_type: i32, event_time: i64) {
        self.record_event_outcome(event_type, event_time, None);
    }

    pub fn record_event_outcome(
        &mut self,
        event_type: i32,
        event_time: i64,
        dropped_by: Option<&'static str>,
    ) {
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
        }
        let delivered = dropped_by.is_none() && event_type >= 0;
        if event_type >= 0 {
            match dropped_by {
                None => *self.delivered_counts.entry(event_type).or_insert(0) += 1,
                Some(reason) => *self.dropped_counts.entry(reason).or_insert(0) += 1,
            }
        }
        self.events.push(A11yEvent {
            event_type,
            event_time,
            delivered,
            dropped_by: if event_type >= 0 { dropped_by } else { None },
        });
    }

    #[must_use]
    pub fn event_filter(&self) -> crate::a11y_event::EventFilter {
        let mut event_types = self.service_config.map_or(0, |c| c.event_types);
        let mut flags = self.service_config.map_or(0, |c| c.flags);
        let mut package_names = self.service_package_names.clone();
        if let Some(crate::value::Value::Parcelable(crate::value::Parcelable::Ordered {
            values,
            ..
        })) = self
            .bound_service
            .as_ref()
            .and_then(|bound| bound.service_info.as_ref())
        {
            if let Some(types) = values.first().and_then(Value::as_int) {
                event_types = types;
            }
            if let Some(Value::StringArray(names)) = values.get(1) {
                package_names = names.iter().flatten().flatten().cloned().collect();
            }
            if let Some(f) = values.get(6).and_then(Value::as_int) {
                flags = f;
            }
        }
        crate::a11y_event::EventFilter {
            event_types,
            package_names,
            flags,
            can_retrieve_content: self.can_retrieve_window_content(),
        }
    }

    /// Queue one `TYPE_WINDOWS_CHANGED` event for the bound service.
    ///
    /// Called by the window session when a window leaves the stack; AOSP's
    /// `AccessibilityWindowManager` queues exactly one event per change and
    /// `AbstractAccessibilityServiceConnection.notifyAccessibilityEvent`
    /// delivers it even to a service whose `eventTypes` do not include it,
    /// because `TYPE_WINDOWS_CHANGED` is cache-critical
    /// (`AccessibilityCache.CACHE_CRITICAL_EVENTS_MASK`).
    pub fn record_window_change(&mut self, window: u64, changes: i32) {
        if self.windows_changed.len() >= MAX_EVENTS {
            self.windows_changed.remove(0);
        }
        self.windows_changed
            .push(A11yWindowChange { window, changes });
    }

    /// Take the queued window changes (the caller builds the events).
    pub fn take_window_changes(&mut self) -> Vec<A11yWindowChange> {
        std::mem::take(&mut self.windows_changed)
    }

    /// Event counts by type, for the report.
    #[must_use]
    pub fn event_counts(&self) -> Vec<(i32, u32)> {
        let mut counts: Vec<(i32, u32)> = Vec::new();
        for event in &self.events {
            match counts.iter_mut().find(|(t, _)| *t == event.event_type) {
                Some((_, count)) => *count += 1,
                None => counts.push((event.event_type, 1)),
            }
        }
        counts
    }

    /// The honest state row the module report and `raydo_services` carry.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.enabled,
            "enabled_services": self.enabled_services,
            "installed_services": self.installed_services(),
            "clients": self.clients.len(),
            "connections": self.connections.iter().map(|c| serde_json::json!({
                "window": format!("{:#x}", c.window),
                "connection": format!("{:#x}", c.connection),
                "package": c.package,
            })).collect::<Vec<_>>(),
            "event_count": self.events.len(),
            "events_delivered": self.delivered_counts.iter().map(|(t, n)| {
                serde_json::json!({"type": t, "count": n})
            }).collect::<Vec<_>>(),
            "events_dropped": self.dropped_counts.iter().map(|(reason, n)| {
                serde_json::json!({"reason": reason, "count": n})
            }).collect::<Vec<_>>(),
            "event_types": self.event_counts().into_iter().map(|(t, n)| {
                serde_json::json!({"type": t, "count": n})
            }).collect::<Vec<_>>(),
            "service_bound": self.bound_service.is_some(),
            "bound_services": self.bound_service.iter().map(|b| b.component.clone()).collect::<Vec<_>>(),
            "not_bound": self.not_bound_services().into_iter().map(|(component, reason)| {
                serde_json::json!({"component": component, "reason": reason})
            }).collect::<Vec<_>>(),
            "windows": self.window_list_readonly().into_iter().map(|w| serde_json::json!({
                "id": w.id,
                "window": format!("{:#x}", w.window),
                "type": w.type_,
                "layer": w.layer,
                "bounds": [w.frame.0, w.frame.1, w.frame.2, w.frame.3],
                "focused": w.focused,
                "active": w.active,
                "flags": w.flags,
                "touchable": w.flags & FLAG_NOT_TOUCHABLE == 0,
                "focusable": w.flags & FLAG_NOT_FOCUSABLE == 0,
                "process": crate::atms::process_tag_of(w.window),
                "package": w.package,
                "connection": w.connection.map(|c| format!("{c:#x}")),
            })).collect::<Vec<_>>(),
            "interactions": self.interactions.iter().map(|i| serde_json::json!({
                "code": i.code,
                "window": i.window,
                "interaction_id": i.interaction_id,
            })).collect::<Vec<_>>(),
            "bound_service": self.bound_service.as_ref().map(|b| serde_json::json!({
                "component": b.component,
                "binder": format!("{:#x}", b.binder),
                "connection_id": b.connection_id,
                "connection": format!("{:#x}", b.connection),
                "service_info_set": b.service_info.is_some(),
            })),
            "bind_pending": self.pending_bind.as_ref().map(|p| serde_json::json!({
                "component": p.component,
                "token": format!("{:#x}", p.token),
                "seq": p.seq,
            })),
            "app_thread": self.app_thread.map(|t| format!("{t:#x}")),
            "self_disabled": self.self_disabled,
            // MODA11Y6: what the bound service declared in its
            // `<accessibility-service>` block, and what that allows it to do
            // (`AccessibilitySecurityPolicy`).
            "service_config": self.service_config.as_ref().map(|config| serde_json::json!({
                "event_types": config.event_types,
                "feedback_type": config.feedback_type,
                "notification_timeout": config.notification_timeout,
                "flags": config.flags,
                "capabilities": config.capabilities,
                "can_retrieve_window_content": config.can_retrieve_window_content(),
                "can_retrieve_windows": config.can_retrieve_windows(),
                "can_perform_gestures": config.can_perform_gestures(),
                "can_take_screenshot": config.can_take_screenshot(),
            })),
            // MODA11YNATIVE: the two Android 12+ service APIs this module
            // serves, with the outcome of every call.
            "gestures": self.gestures.iter().map(|g| serde_json::json!({
                "sequence": g.sequence,
                "events": g.events,
                "delivered": g.delivered,
                "reason": g.reason,
            })).collect::<Vec<_>>(),
            "screenshots": self.screenshots.iter().map(|s| serde_json::json!({
                "display_id": s.display_id,
                "status": s.status,
            })).collect::<Vec<_>>(),
            "unsupported": self.unsupported,
        })
    }

    /// The accessibility window id for an `IWindow` binder, assigned on first
    /// use and kept for the life of the session (AOSP's `AccessibilityWindowId`
    /// is per window, not per registration).
    pub fn window_id_for(&mut self, window: u64) -> i32 {
        if let Some((_, id)) = self.window_ids.iter().find(|(w, _)| *w == window) {
            return *id;
        }
        let id = self.next_window_id;
        self.next_window_id = self.next_window_id.saturating_add(1);
        self.window_ids.push((window, id));
        id
    }

    /// Forget the id of a window that was removed.
    pub fn forget_window(&mut self, window: u64) {
        self.window_ids.retain(|(w, _)| *w != window);
    }

    /// The LAYER1 window stack, topmost first, with the accessibility facts
    /// AOSP's `AccessibilityManagerService.getWindows` reports.
    ///
    /// The order and the layer are AOSP's: `getWindows` is ordered from the
    /// topmost window down, and `getLayer()` is `count - 1 - index` (so the
    /// topmost window has the largest layer). Everything else is read from the
    /// window stack: the type, the frame and which window is focused.
    pub fn window_snapshot(&mut self) -> Vec<A11yWindow> {
        let Some(windows) = &self.windows else {
            return Vec::new();
        };
        let (entries, focused, ime) = {
            let wms = windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entries: Vec<(u64, i32, i32, (i32, i32, i32, i32))> = wms
                .wm
                .layer_stack()
                .ordered()
                .into_iter()
                .map(|entry| {
                    (
                        entry.window,
                        entry.type_,
                        entry.flags,
                        (
                            entry.frame.left,
                            entry.frame.top,
                            entry.frame.right,
                            entry.frame.bottom,
                        ),
                    )
                })
                .collect();
            (entries, wms.wm.focus, wms.a11y_ime_window())
        };
        let total = entries.len() + usize::from(ime.is_some());
        let count = i32::try_from(total).unwrap_or(i32::MAX);
        let mut out = Vec::with_capacity(total);
        if let Some((type_, frame)) = ime {
            out.push(A11yWindow {
                id: A11Y_IME_WINDOW_ID,
                window: A11Y_IME_WINDOW,
                connection: None,
                package: A11Y_IME_PACKAGE.to_string(),
                type_,
                layer: count - 1,
                frame,
                focused: false,
                active: false,
                flags: 0,
                title: None,
                locales: None,
            });
        }
        let offset = i32::from(ime.is_some());
        for (index, (window, type_, flags, frame)) in entries.into_iter().rev().enumerate() {
            let id = self.window_id_for(window);
            let record = self.connections.iter().find(|c| c.window == window);
            let is_focused = focused == Some(window);
            let attributes = self
                .window_attributes
                .iter()
                .rev()
                .find(|attributes| attributes.window_id == id);
            out.push(A11yWindow {
                id,
                window,
                connection: record.map(|c| c.connection),
                package: record.map(|c| c.package.clone()).unwrap_or_default(),
                type_: a11y_window_type(type_),
                layer: count
                    - 1
                    - (i32::try_from(index).unwrap_or(0).saturating_add(offset)),
                frame,
                focused: is_focused,
                active: is_focused,
                flags,
                title: attributes.and_then(|attributes| attributes.title.clone()),
                locales: attributes.and_then(|attributes| attributes.locales.clone()),
            });
        }
        out
    }

    /// The window token a `performGlobalAction(GLOBAL_ACTION_BACK)` goes to.
    ///
    /// Same rule as the session's own Back (`InputHost::key`, the CLI's
    /// `raydo key back`): the most recently registered live window. For a dialog
    /// that is the dialog window, which is what makes AOSP's "dialog first,
    /// then the activity" fall out of the app's own key handling instead of a
    /// host-side guess.
    pub fn back_token(&self) -> Result<raydo_parcel::BinderId> {
        let Some(input) = self.input.as_ref() else {
            return Err(ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "performGlobalAction(BACK) needs the session's input channels; this host \
                         has none (a bare host or the rust VM)"
                    .to_string(),
            });
        };
        // Keys go to the focused window (`InputDispatcher::dispatchKeyLocked`
        // → `getFocusedWindowHandle`), never to "the newest window": a
        // `FLAG_NOT_FOCUSABLE` accessibility overlay added after the activity
        // would otherwise swallow Back.
        input
            .focused_token()
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "performGlobalAction(BACK): no focused window input channel yet"
                    .to_string(),
            })
    }

    /// Publish one real `KEYCODE_BACK` on that window's `InputChannel`.
    ///
    /// This is the session's Back path: the guest's `InputEventReceiver` reads
    /// the key and the app's own `Window`/`ViewRootImpl` handles it (a dialog
    /// dismisses, the activity finishes). The module reports only that the
    /// action was dispatched; what the app does with it is the app's business.
    pub fn publish_back(&self, token: raydo_parcel::BinderId) -> Result<()> {
        let Some(input) = self.input.as_ref() else {
            return Ok(());
        };
        let mut dispatch = input
            .state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::trace::line(format!(
            "RAYDOA11Y performGlobalAction back -> key on input channel {:#x}",
            token.0
        ));
        dispatch
            .inject_key(token, crate::input_channel::KEYCODE_BACK)
            .map(|_gesture| ())
            .map_err(|error| ServiceError::ModuleRejected {
                module: "accessibility",
                detail: format!("performGlobalAction(BACK) could not publish the key: {error}"),
            })
    }

    /// `performGlobalAction(GLOBAL_ACTION_HOME)`: the same host Home launch a
    /// scenario `key home` takes. Fails honestly when no activity answers
    /// `CATEGORY_HOME` or the session has no activity-task state.
    pub fn launch_home(&self) -> Result<i32> {
        let Some(atms) = &self.atms else {
            return Err(ServiceError::ModuleRejected {
                module: "accessibility",
                detail: "performGlobalAction(HOME) needs the session's activity-task state; this host has none"
                    .to_string(),
            });
        };
        let mut state = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.launch_home().map_err(|error| ServiceError::ModuleRejected {
            module: "accessibility",
            detail: format!("performGlobalAction(HOME): {error}"),
        })
    }

    /// The same list as [`Self::window_snapshot`] without assigning new ids
    /// (the report is built from `&self`); a window that was never registered
    /// or listed keeps id `0`.
    #[must_use]
    pub fn window_list_readonly(&self) -> Vec<A11yWindow> {
        let Some(windows) = &self.windows else {
            return Vec::new();
        };
        let (entries, focused, ime) = {
            let wms = windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entries: Vec<(u64, i32, i32, (i32, i32, i32, i32))> = wms
                .wm
                .layer_stack()
                .ordered()
                .into_iter()
                .map(|entry| {
                    (
                        entry.window,
                        entry.type_,
                        entry.flags,
                        (
                            entry.frame.left,
                            entry.frame.top,
                            entry.frame.right,
                            entry.frame.bottom,
                        ),
                    )
                })
                .collect();
            (entries, wms.wm.focus, wms.a11y_ime_window())
        };
        let total = entries.len() + usize::from(ime.is_some());
        let count = i32::try_from(total).unwrap_or(i32::MAX);
        let mut out = Vec::with_capacity(total);
        if let Some((type_, frame)) = ime {
            out.push(A11yWindow {
                id: A11Y_IME_WINDOW_ID,
                window: A11Y_IME_WINDOW,
                connection: None,
                package: A11Y_IME_PACKAGE.to_string(),
                type_,
                layer: count - 1,
                frame,
                focused: false,
                active: false,
                flags: 0,
                title: None,
                locales: None,
            });
        }
        let offset = i32::from(ime.is_some());
        for (index, (window, type_, flags, frame)) in entries.into_iter().rev().enumerate() {
            let id = self
                .window_ids
                .iter()
                .find(|(w, _)| *w == window)
                .map(|(_, id)| *id)
                .unwrap_or(0);
            let record = self.connections.iter().find(|c| c.window == window);
            let is_focused = focused == Some(window);
            let attributes = self
                .window_attributes
                .iter()
                .rev()
                .find(|attributes| attributes.window_id == id);
            out.push(A11yWindow {
                id,
                window,
                connection: record.map(|c| c.connection),
                package: record.map(|c| c.package.clone()).unwrap_or_default(),
                type_: a11y_window_type(type_),
                layer: count
                    - 1
                    - (i32::try_from(index).unwrap_or(0).saturating_add(offset)),
                frame,
                focused: is_focused,
                active: is_focused,
                flags,
                title: attributes.and_then(|attributes| attributes.title.clone()),
                locales: attributes.and_then(|attributes| attributes.locales.clone()),
            });
        }
        out
    }

    /// The window a service means by `accessibilityWindowId`:
    /// `ACTIVE_WINDOW_ID` (and `ANY_WINDOW_ID`) resolve to the active one.
    #[must_use]
    pub fn resolve_window(&self, windows: &[A11yWindow], requested: i32) -> Option<usize> {
        const ACTIVE_WINDOW_ID: i32 = 0x7fff_ffff;
        const ANY_WINDOW_ID: i32 = -2;
        match requested {
            ACTIVE_WINDOW_ID | ANY_WINDOW_ID => windows.iter().position(|w| w.active),
            -1 => None,
            id => windows.iter().position(|w| w.id == id),
        }
    }

    /// The accessibility window info for one id.
    #[must_use]
    pub fn window_by_id(&self, windows: &[A11yWindow], id: i32) -> Option<A11yWindow> {
        windows.iter().find(|w| w.id == id).cloned()
    }

    /// Record one relayed interaction (bounded).
    pub fn record_interaction(&mut self, interaction: A11yInteraction) {
        if self.interactions.len() >= MAX_INTERACTIONS {
            self.interactions.remove(0);
        }
        self.interactions.push(interaction);
    }

    #[must_use]
    pub fn not_bound_services(&self) -> Vec<(String, &'static str)> {
        if !self.enabled {
            return Vec::new();
        }
        self.enabled_services
            .iter()
            .skip(1)
            .map(|component| (component.clone(), "single-service limit"))
            .collect()
    }

    /// The accessibility services the **installed package** declares.
    ///
    /// AOSP's `getInstalledAccessibilityServiceList` reads
    /// `PackageManager.queryIntentServices(Intent(SERVICE_INTERFACE))` and keeps
    /// the services guarded by `BIND_ACCESSIBILITY_SERVICE`; the module attach
    /// happens before the APK is installed, so the list must be read lazily here
    /// (ADR-0029 amendment) instead of being copied from the launch config.
    #[must_use]
    pub fn installed_services(&self) -> Vec<String> {
        let Some(pms) = &self.pms else {
            return Vec::new();
        };
        let pms = pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pms.packages
            .iter()
            .flat_map(|installed| installed.services.iter())
            .filter(|service| service.permission == "android.permission.BIND_ACCESSIBILITY_SERVICE")
            .map(|service| {
                let package = service.package_name.clone();
                let class = service
                    .name
                    .strip_prefix(&format!("{package}."))
                    .map(|short| format!(".{short}"))
                    .unwrap_or_else(|| service.name.clone());
                format!("{package}/{class}")
            })
            .collect()
    }

    #[must_use]
    pub fn service_installed(&self, package: &str, class: &str) -> bool {
        let Some(pms) = &self.pms else {
            return false;
        };
        let pms = pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pms.packages.iter().any(|installed| {
            installed
                .services
                .iter()
                .any(|s| s.name == class && s.package_name == package)
        })
    }

    #[must_use]
    pub fn is_primary_package(&self, package: &str) -> bool {
        self.pms.as_ref().is_some_and(|pms| {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .primary()
                .app
                .package_name
                == package
        })
    }

    pub fn take_spawn_requests(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.spawn_requests)
    }

    /// Record the app process's `IApplicationThread` (`attachApplication`).
    pub fn set_app_thread(&mut self, binder: u64) {
        self.app_thread = Some(binder);
    }

    /// Record the `IApplicationThread` for a specific package (`attachApplication`).
    ///
    /// Multi-process sessions (e.g. primary app + hot-attached `com.android.settings`)
    /// have one `IApplicationThread` per process, so each package is indexed by
    /// name and a secondary process attaching never clobbers the primary app's
    /// fallback thread.
    pub fn set_app_thread_for_package(&mut self, package: &str, binder: u64) {
        if !package.is_empty() {
            self.app_threads.insert(package.to_string(), binder);
        }
        if self.app_thread.is_none() {
            self.app_thread = Some(binder);
        }
    }

    /// Look up the `IApplicationThread` for `package`. Once any per-package
    /// registration exists (multi-process session), an unknown package has no
    /// thread yet (`None`) rather than borrowing another process's thread; the
    /// single-process `app_thread` fallback applies only while the map is empty.
    #[must_use]
    pub fn app_thread_for(&self, package: &str) -> Option<u64> {
        if self.app_threads.is_empty() {
            self.app_thread
        } else {
            self.app_threads.get(package).copied()
        }
    }

    /// Record the `AccessibilityServiceInfo` the service set on connect.
    pub fn set_service_info(&mut self, value: Option<crate::value::Value>) {
        if let Some(bound) = self.bound_service.as_mut() {
            bound.service_info = value;
        } else {
            self.unsupported
                .push("setServiceInfo before the service was bound".into());
        }
    }

    /// The info `getServiceInfo` answers: what the service set, else the info
    /// the bind was made with.
    #[must_use]
    pub fn bound_info(&self) -> Option<crate::value::Value> {
        let bound = self.bound_service.as_ref()?;
        Some(
            bound
                .service_info
                .clone()
                .unwrap_or(crate::value::Value::Parcelable(bound.bind_info.clone())),
        )
    }

    /// Record a completed `publishService` handshake.
    pub fn bind_service(
        &mut self,
        pending: &A11yPendingBind,
        binder: u64,
        connection_id: i32,
        connection: u64,
        window_token: u64,
    ) {
        if binder != 0 {
            // The system calls into the bound service's
            // `IAccessibilityServiceClient` for every event; the host holds the
            // reference for as long as the service is bound.
            self.refs.hold(raydo_parcel::BinderId(binder));
        }
        self.bound_service = Some(A11yBoundService {
            token: pending.token,
            component: pending.component.clone(),
            package: pending.package.clone(),
            class: pending.class.clone(),
            binder,
            connection_id,
            connection,
            window_token,
            service_info: None,
            bind_info: pending.info.clone(),
        });
    }
}

/// `AccessibilityWindowInfo`'s view of a window type, from the AOSP mapping
/// (`AccessibilityWindowInfo.TYPE_*`).
///
/// `TYPE_APPLICATION` = 1, `TYPE_INPUT_METHOD` = 2, `TYPE_SYSTEM` = 3,
/// `TYPE_ACCESSIBILITY_OVERLAY` = 4, `TYPE_SPLIT_SCREEN_DIVIDER` = 5,
/// `TYPE_MAGNIFICATION_OVERLAY` = 6. Every other window kind is a system window
/// (`TYPE_SYSTEM`), which is what AOSP reports for a window that is not one of
/// the five named ones.
#[must_use]
pub fn a11y_window_type(type_: i32) -> i32 {
    use raydo_wm::layers::{
        WindowKind, TYPE_ACCESSIBILITY_MAGNIFICATION_OVERLAY, TYPE_ACCESSIBILITY_OVERLAY,
        TYPE_APPLICATION_MEDIA, TYPE_INPUT_METHOD, TYPE_INPUT_METHOD_DIALOG,
        TYPE_MAGNIFICATION_OVERLAY,
    };
    if type_ == TYPE_INPUT_METHOD || type_ == TYPE_INPUT_METHOD_DIALOG {
        return 2;
    }
    if type_ == TYPE_ACCESSIBILITY_OVERLAY {
        return 4;
    }
    if type_ == TYPE_MAGNIFICATION_OVERLAY || type_ == TYPE_ACCESSIBILITY_MAGNIFICATION_OVERLAY {
        return 6;
    }
    match WindowKind::of(type_) {
        WindowKind::Application => 1,
        // `TYPE_APPLICATION_MEDIA` is a sub-window drawn behind its activity;
        // AOSP reports sub-windows as `TYPE_APPLICATION`.
        WindowKind::SubWindow if type_ == TYPE_APPLICATION_MEDIA => 1,
        WindowKind::SubWindow => 1,
        _ => 3,
    }
}

/// Validate the device's component spelling: `pkg/.Class`, `pkg/full.Class`
/// or `pkg/Class`. A bare package (no `/`) is refused: it would enable nothing
/// while looking enabled in the reply.
pub fn validate_component(value: &str) -> Result<()> {
    let Some((package, class)) = value.split_once('/') else {
        return Err(ServiceError::ModuleRejected {
            module: "accessibility",
            detail: format!(
                "enabled service {value:?} must be spelled `package/.Class` or `package/full.Class`"
            ),
        });
    };
    if package.is_empty() || class.is_empty() {
        return Err(ServiceError::ModuleRejected {
            module: "accessibility",
            detail: format!("enabled service {value:?} has an empty package or class"),
        });
    }
    Ok(())
}

/// Compare two `package/class` component spellings canonically so `pkg/.Foo`
/// and `pkg/pkg.Foo` match.
pub(crate) fn same_component(a: &str, b: &str) -> bool {
    fn canonical(raw: &str) -> Option<(&str, String)> {
        let (pkg, cls) = raw.split_once('/')?;
        let full = if let Some(short) = cls.strip_prefix('.') {
            format!("{pkg}.{short}")
        } else {
            cls.to_string()
        };
        Some((pkg, full))
    }
    match (canonical(a), canonical(b)) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => a == b,
    }
}

/// The `AccessibilityServiceInfo` value the framework reads from
/// `getInstalledAccessibilityServiceList` / `getEnabledAccessibilityServiceList`.
///
/// Only the fields an app actually reads for an installed service are filled;
/// `resolveInfo` is null (the setting UI's label lookup is a later step) and the
/// scalar defaults are the ones a manifest without
/// `<accessibility-service>` metadata produces.
#[must_use]
pub fn service_info_value(component: &str) -> Option<Value> {
    let (package, class) = component.split_once('/')?;
    let class = if let Some(short) = class.strip_prefix('.') {
        format!("{package}.{short}")
    } else {
        class.to_string()
    };
    Some(Value::Parcelable(Parcelable::ordered(
        "android.accessibilityservice.AccessibilityServiceInfo",
        vec![
            Value::Int(-1),           // eventTypes: all
            Value::StringArray(None), // packageNames
            Value::Int(1),            // feedbackType: FEEDBACK_SPOKEN
            Value::Long(0),           // notificationTimeout
            Value::Int(0),            // nonInteractiveUiTimeout
            Value::Int(0),            // interactiveUiTimeout
            Value::Int(0),            // flags
            Value::Int(0),            // crashed
            Value::Parcelable(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.to_string())),
                    Value::Str(Some(class)),
                ],
            )),
            Value::Parcelable(Parcelable::Null), // resolveInfo
            Value::Str(None),                    // settingsActivityName
            Value::Int(0),                       // capabilities
            Value::Int(0),                       // summaryResId
            Value::Str(None),                    // nonLocalizedSummary
            Value::Int(0),                       // descriptionResId
            Value::Int(0),                       // animatedImageRes
            Value::Int(0),                       // htmlDescriptionRes
            Value::Str(None),                    // nonLocalizedDescription
            Value::Bool(false),                  // isAccessibilityTool
            Value::Str(None),                    // tileServiceName
            Value::Int(0),                       // introResId
            Value::Int(0),                       // motionEventSources
                                                 // No `mObservedMotionEventSources`: the image's framework
                                                 // `AccessibilityServiceInfo.writeToParcel`/`initFromParcel` stop at
                                                 // `mMotionEventSources` (see the spec in `parcelable.rs`), so a
                                                 // trailing int here would be 4 stray bytes the guest's reader
                                                 // leaves in the parcel.
        ],
    )))
}

fn info_field(info: &Parcelable, index: usize) -> Option<&Value> {
    if let Parcelable::Ordered { values, .. } = info {
        values.get(index)
    } else {
        None
    }
}

/// The `AccessibilityServiceInfo` `UiAutomationConnection.connect` registers:
/// all event types, generic feedback, the three default flags, the default
/// capabilities, accessibility-tool unless `FLAG_NOT_ACCESSIBILITY_TOOL`.
#[must_use]
pub fn automation_service_info(flags: i32) -> Parcelable {
    let mut value = service_info_value("com.android.server.accessibility/UiAutomation")
        .and_then(|value| match value {
            Value::Parcelable(parcelable) => Some(parcelable),
            _ => None,
        })
        .unwrap_or(Parcelable::Null);
    if let Parcelable::Ordered { values, .. } = &mut value {
        values[0] = Value::Int(-1);
        values[2] = Value::Int(16);
        values[6] = Value::Int(0x0001_0012);
        values[11] = Value::Int(11);
        values[18] = Value::Bool(flags & 4 == 0);
    }
    value
}

/// `IAccessibilityManager` handler.
pub struct A11yService {
    state: Arc<Mutex<A11yState>>,
}

impl A11yService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<A11yState>>) -> Self {
        Self { state }
    }

    /// The shared state (the `accessibility` module configures and reports it).
    #[must_use]
    pub fn state(&self) -> Arc<Mutex<A11yState>> {
        Arc::clone(&self.state)
    }

    /// `AccessibilityManagerService.onUserStateChangedLocked`: reconcile the
    /// bound service with the enable set the secure settings now hold.
    ///
    /// This is the settings observer's pull (`crate::a11y_bind`
    /// `sync_enabled_services`), called by the host at the session's delivery
    /// drain. A no-op when nothing changed, so it costs one settings read per
    /// drain and cannot loop.
    pub fn sync_from_settings(&mut self) -> Vec<crate::host::PendingDelivery> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::a11y_bind::sync_enabled_services(&mut state)
    }

}

impl ServiceObject for A11yService {
    /// The a11y manager's registrations (`addClient`,
    /// `addAccessibilityInteractionConnection`, the bound service) are host-held
    /// strong references: `A11yState::refs` is the one ledger, and this object
    /// (or the service-connection node, whichever serves the transaction) is
    /// what reports it to the host.
    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .release_all()
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.view.accessibility.IAccessibilityManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match method.name.as_str() {
            "addClient" => {
                // The image's `addClient` returns
                // `IntPair.of(stateFlags, relevantEventTypes)`: the high 32
                // bits are the state, the low bits the event mask
                // (`AccessibilityManager.tryConnectToServiceLocked` feeds
                // `IntPair.first` into `setStateLocked`). Returning a bare
                // client id leaves `isEnabled()` false, which is what the
                // pre-module service did.
                let state_flags = state.flags();
                let ui_timeout = state.ui_timeout_packed();
                if let Some(client) = args.first().and_then(Value::as_binder) {
                    if !state.clients.contains(&client.0) {
                        if state.clients.is_empty() {
                            // Nobody holds stale state: the first client is
                            // told the current state by this very reply.
                            state.notified_flags = state_flags;
                            state.notified_services = state.enabled_services.clone();
                            state.notified_ui_timeout = Some(ui_timeout);
                        }
                        state.clients.push(client.0);
                    }
                    // `AccessibilityManager.addClient` is a registration: the
                    // host keeps the client node alive until `removeClient`.
                    state.refs.hold(client);
                }
                let id = state.next_client_id;
                state.next_client_id += 1;
                let _ = id;
                // The app's `AccessibilityManager` connects here on start-up:
                // this is where AOSP's `AccessibilityManagerService` would
                // have bound the enabled services (`bindServiceAsUser`), so the
                // system -> app bind is planned from this call. A bind that
                // cannot start yet (no `attachApplication` yet, or nothing
                // installed) must not fail the app's `addClient`: it is
                // recorded and retried on the next call.
                let deliveries = match crate::a11y_bind::plan_bind(&mut state) {
                    Ok(deliveries) => deliveries,
                    Err(err) => {
                        let reason = format!("bind not started: {err}");
                        if !state.unsupported.contains(&reason) {
                            state.unsupported.push(reason);
                        }
                        Vec::new()
                    }
                };
                Ok(CallResult {
                    reply: vec![Value::Long(
                        (i64::from(state_flags) << 32) | i64::from(0x7fff_ffff),
                    )],
                    // The state is in the return value on this image; a
                    // delivery would be a second, unsolicited `setState`.
                    deliveries,
                })
            }
            "getInstalledAccessibilityServiceList" => {
                // `getInstalled...` reads the **package manager** (the installed
                // APK's `<service android:permission="…BIND_ACCESSIBILITY_SERVICE">`
                // records), exactly like AOSP's `queryIntentServices`, regardless
                // of whether each service is currently enabled (so Settings can
                // list installed services and present a toggle for each).
                let items = state
                    .installed_services()
                    .iter()
                    .filter_map(|service| service_info_value(service))
                    .collect();
                Ok(CallResult {
                    reply: vec![Value::List(Some(items))],
                    deliveries: Vec::new(),
                })
            }
            "getEnabledAccessibilityServiceList" => {
                // `getEnabled...` returns only installed services that are
                // currently enabled (matching either short `pkg/.Class` or
                // full `pkg/pkg.Class` spelling).
                let installed = state.installed_services();
                let mut items = Vec::new();
                if state.enabled {
                    for service in &state.enabled_services {
                        if installed.iter().any(|i| same_component(i, service)) {
                            if let Some(info) = service_info_value(service) {
                                items.push(info);
                            }
                        }
                    }
                }
                Ok(CallResult {
                    reply: vec![Value::List(Some(items))],
                    deliveries: Vec::new(),
                })
            }
            "sendAccessibilityEvent" => {
                let event_type = args.first().and_then(Value::as_int).unwrap_or(0);
                let event_time = args.get(1).and_then(Value::as_long).unwrap_or(0);
                let bytes = match args.get(2) {
                    Some(Value::ByteArray(Some(bytes))) => Some(bytes.clone()),
                    _ => None,
                };
                let verdict = crate::a11y_event::relay(&mut state, bytes.as_deref(), event_type);
                state.record_event_outcome(event_type, event_time, verdict.dropped_by);
                Ok(CallResult {
                    reply: Vec::new(),
                    deliveries: verdict
                        .delivery
                        .into_iter()
                        .chain(verdict.automation)
                        .collect(),
                })
            }
            "addAccessibilityInteractionConnection" => {
                let window = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let connection = args
                    .get(2)
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let package = args
                    .get(3)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                state.connections.push(A11yConnection {
                    window,
                    connection,
                    package,
                });
                if connection != 0 {
                    // The window's node tree is reachable only through this
                    // connection; the host holds it for as long as the app keeps
                    // it registered (`removeAccessibilityInteractionConnection`
                    // releases it).
                    state.refs.hold(raydo_parcel::BinderId(connection));
                }
                // `AccessibilityWindowId`: one id per `IWindow`, assigned on
                // first use and stable for the session. The same id is what
                // `AccessibilityWindowInfo.getId()` reports, so a service that
                // lists the windows can query the connection by id.
                let id = state.window_id_for(window);
                Ok(CallResult {
                    reply: vec![Value::Int(id)],
                    deliveries: Vec::new(),
                })
            }
            "removeAccessibilityInteractionConnection" => {
                let window = args.first().and_then(Value::as_binder).map(|b| b.0);
                if let Some(window) = window {
                    let gone: Vec<u64> = state
                        .connections
                        .iter()
                        .filter(|c| c.window == window)
                        .map(|c| c.connection)
                        .collect();
                    for connection in gone {
                        state.refs.release(raydo_parcel::BinderId(connection));
                    }
                    state.connections.retain(|c| c.window != window);
                    state.forget_window(window);
                }
                Ok(CallResult {
                    reply: Vec::new(),
                    deliveries: Vec::new(),
                })
            }
            "interrupt" => {
                state.record_event(-1, 0);
                Ok(CallResult {
                    reply: Vec::new(),
                    deliveries: Vec::new(),
                })
            }
            "getRecommendedTimeoutMillis" => Ok(CallResult {
                reply: vec![Value::Long(state.ui_timeout_packed())],
                deliveries: Vec::new(),
            }),
            "setAccessibilityWindowAttributes" => {
                let window_id = args.get(1).and_then(Value::as_int).unwrap_or(0);
                if state
                    .window_ids
                    .iter()
                    .any(|(_, id)| *id == window_id)
                {
                    let attributes = args
                        .get(3)
                        .and_then(Value::as_parcelable)
                        .filter(|parcelable| parcelable.class().is_some())
                        .map(|parcelable| A11yWindowAttributes {
                            window_id,
                            title: parcelable
                                .field(0)
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            locales: parcelable
                                .field(1)
                                .and_then(Value::as_parcelable)
                                .and_then(|locales| locales.field(0))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        });
                    state
                        .window_attributes
                        .retain(|attributes| attributes.window_id != window_id);
                    if let Some(attributes) = attributes {
                        state.window_attributes.push(attributes);
                    }
                }
                Ok(CallResult {
                    reply: Vec::new(),
                    deliveries: Vec::new(),
                })
            }
            "getFocusStrokeWidth" => Ok(CallResult {
                reply: vec![Value::Int(0)],
                deliveries: Vec::new(),
            }),
            "getFocusColor" => Ok(CallResult {
                reply: vec![Value::Int(0)],
                deliveries: Vec::new(),
            }),
            "isAudioDescriptionByDefaultEnabled" => Ok(CallResult {
                reply: vec![Value::Bool(false)],
                deliveries: Vec::new(),
            }),
            "removeClient" => {
                // `removeClient(IAccessibilityManagerClient)`: the decoded table
                // loses the client argument, so every client this service holds
                // is released (there is one per process).
                let named = args.first().and_then(Value::as_binder);
                match named {
                    Some(client) => {
                        state.clients.retain(|held| *held != client.0);
                        state.refs.release(client);
                    }
                    None => {
                        for client in std::mem::take(&mut state.clients) {
                            state.refs.release(raydo_parcel::BinderId(client));
                        }
                    }
                }
                Ok(CallResult {
                    reply: vec![Value::Bool(true)],
                    deliveries: Vec::new(),
                })
            }
            _ => {
                state.unsupported.push(method.name.clone());
                Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        }
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------
// input devices
// ---------------------------------------------------------------------------

/// `IInputManager` state (one synthetic touchscreen).
#[derive(Debug)]
pub struct InputState {
    /// Registered `IInputDevicesChangedListener` binders.
    pub listeners: Vec<u64>,
    /// PIDs that registered an `ITabletModeChangedListener`.
    pub tablet_mode_listeners: Vec<i32>,
    /// Last accepted `tryPointerSpeed` value.
    pub pointer_speed: i32,
    /// Last accepted `setPointerIconType` / `setCustomPointerIcon` type.
    pub pointer_icon_type: i32,
    /// Runtime input-port to display-port associations.
    pub port_associations: std::collections::BTreeMap<String, i32>,
    /// Runtime input-port to display unique-id associations.
    pub unique_id_associations: std::collections::BTreeMap<String, String>,
    /// Input devices disabled via `disableInputDevice`.
    pub disabled_devices: std::collections::BTreeSet<i32>,
    /// Non-fatal unsupported-API notes.
    pub unsupported: Vec<crate::host::UnsupportedNote>,
}

impl InputState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            listeners: Vec::new(),
            tablet_mode_listeners: Vec::new(),
            pointer_speed: 0,
            pointer_icon_type: 1000,
            port_associations: std::collections::BTreeMap::new(),
            unique_id_associations: std::collections::BTreeMap::new(),
            disabled_devices: std::collections::BTreeSet::new(),
            unsupported: Vec::new(),
        }
    }

    /// Drain non-fatal unsupported-API notes.
    pub fn take_unsupported(&mut self) -> Vec<crate::host::UnsupportedNote> {
        std::mem::take(&mut self.unsupported)
    }
}

impl Default for InputState {
    fn default() -> Self {
        Self::new()
    }
}

/// `IInputManager` handler.
pub struct InputService {
    state: Arc<Mutex<InputState>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    input: Option<Arc<Mutex<crate::window_session::input_dispatch::InputDispatch>>>,
}

impl InputService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<InputState>>) -> Self {
        Self {
            state,
            permissions: None,
            input: None,
        }
    }

    /// Attach the session's runtime permission table.
    #[must_use]
    pub fn with_permissions(
        mut self,
        permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    ) -> Self {
        self.permissions = permissions;
        self
    }

    /// Attach the live input dispatcher that publishes channel messages.
    #[must_use]
    pub fn with_input(
        mut self,
        input: Arc<Mutex<crate::window_session::input_dispatch::InputDispatch>>,
    ) -> Self {
        self.input = Some(input);
        self
    }

    fn has_permission(&self, uid: u32, permission: &str) -> bool {
        if let Some(store) = &self.permissions {
            let guard = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return guard.check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED;
        }
        let app_id = uid % 100_000;
        app_id == 0 || app_id == crate::permissions::SYSTEM_UID
    }

    fn enforce(&self, permission: &str, message: &str) -> Result<()> {
        if self.has_permission(raydo_parcel::calling_uid(), permission) {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                message.to_string(),
            ))
        }
    }

    /// The `KeyCharacterMap` payload for a synthetic `InputDevice` (W16).
    ///
    /// The image's reader is `KeyCharacterMap.nativeReadFromParcel` ->
    /// `KeyCharacterMap::readFromParcel`, i.e. the *native* map parcel: a
    /// `deviceId`, a `hasMap` marker and then the map's keys. The host builds
    /// that payload from the stock `/system/usr/keychars/Virtual.kcm`
    /// (virtual keyboard, id `-1`) or `Generic.kcm` (touchscreen, id `0`) that
    /// `tools/fetch/art-sysroot.sh` ships. A device whose stock file is missing gets
    /// the honest `hasMap = false` payload (no characters), never a guessed
    /// layout.
    fn key_character_map(id: i32) -> Parcelable {
        let bytes = crate::keychars::stock_parcel(id < 0)
            .unwrap_or_else(|| crate::keychars::null_parcel(id));
        Parcelable::ordered(
            "android.view.KeyCharacterMap",
            vec![Value::ByteArray(Some(bytes))],
        )
    }

    /// One synthetic `InputDevice`.
    ///
    /// `id = -1` is `KeyCharacterMap.VIRTUAL_KEYBOARD` and `id = 0` is the
    /// built-in touchscreen. Both carry a real `KeyCharacterMap`, so
    /// `KeyCharacterMap.load(deviceId)` (and its `VIRTUAL_KEYBOARD` fallback)
    /// returns a usable map instead of throwing `UnavailableException`.
    fn input_device(id: i32) -> Parcelable {
        let virtual_keyboard = id < 0;
        let name = if virtual_keyboard {
            "Raydo Virtual Keyboard"
        } else {
            "Raydo Touch"
        };
        let descriptor = if virtual_keyboard {
            "raydo-virtual-keyboard"
        } else {
            "raydo-touch"
        };
        let sources = if virtual_keyboard {
            0x0000_0101 // SOURCE_KEYBOARD
        } else {
            0x0000_1002 // SOURCE_TOUCHSCREEN
        };
        let keyboard_type = if virtual_keyboard {
            2 // InputDevice.KEYBOARD_TYPE_ALPHABETIC
        } else {
            0 // InputDevice.KEYBOARD_TYPE_NONE
        };
        Parcelable::ordered(
            "android.view.InputDevice",
            vec![
                Value::Parcelable(Self::key_character_map(id)), // mKeyCharacterMap
                Value::Int(id),                                 // mId
                Value::Int(1),                                  // mGeneration
                Value::Int(0),                                  // mControllerNumber
                Value::Str(Some(name.into())),                  // mName (writeString)
                Value::Int(0),                                  // mVendorId
                Value::Int(0),                                  // mProductId
                Value::Str(Some(descriptor.into())),            // mDescriptor (writeString)
                Value::Int(0),                                  // mIsExternal
                Value::Int(sources),                            // mSources
                Value::Int(keyboard_type),                      // mKeyboardType
                Value::Str8(None),                              // mKeyboardLanguageTag
                Value::Str8(None),                              // mKeyboardLayoutType
                Value::Int(0),                                  // mHasVibrator
                Value::Int(0),                                  // mHasMicrophone
                Value::Int(0),                                  // mHasButtonUnderPad
                Value::Int(0),                                  // mHasSensor
                Value::Int(0),                                  // mHasBattery
                Value::Parcelable(Parcelable::ordered(
                    "android.hardware.input.HostUsiVersion",
                    vec![Value::Int(-1), Value::Int(-1)],
                )), // mHostUsiVersion
                Value::Int(-1),                                 // mAssociatedDisplayId
                Value::Int(0),                                  // numRanges
            ],
        )
    }
}

impl ServiceObject for InputService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.hardware.input.IInputManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut state = self.state.lock().unwrap();
        let reply = match method.name.as_str() {
            "getVelocityTrackerStrategy" => vec![Value::Str(Some("impulse".into()))],
            // `InputManagerGlobal.populateInputDevicesLocked` builds its id
            // set from this call, so the virtual keyboard (-1) must be listed
            // or `getInputDevice(-1)` never reaches the service.
            "getInputDeviceIds" => vec![Value::IntArray(Some(vec![0, -1]))],
            "getInputDevice" => {
                let id = args.first().and_then(Value::as_int).unwrap_or(0);
                if id == 0 || id == -1 {
                    let device = Self::input_device(id);
                    if std::env::var_os("RAYDO_W16_TRACE").is_some() {
                        let kcm = crate::keychars::stock_parcel(id < 0)
                            .map(|b| b.len())
                            .unwrap_or(0);
                        let mut scratch = raydo_parcel::Parcel::new();
                        let reply_bytes = crate::parcelable::write_payload(&mut scratch, &device)
                            .map(|()| scratch.data_size())
                            .unwrap_or(0);
                        eprintln!(
                            "RAYDOW16 getInputDevice id={id} kcm_bytes={kcm} keys={} reply_bytes={reply_bytes}",
                            crate::keychars::stock()
                                .generic
                                .as_ref()
                                .map(|m| m.keys.len())
                                .unwrap_or(0)
                        );
                    }
                    vec![Value::TypedObject(device)]
                } else {
                    vec![Value::TypedObject(Parcelable::Null)]
                }
            }
            "registerInputDevicesChangedListener" => {
                if let Some(l) = args.first().and_then(Value::as_binder) {
                    state.listeners.push(l.0);
                }
                Vec::new()
            }
            "isInputDeviceEnabled" => {
                let device_id = args.first().and_then(Value::as_int).unwrap_or(0);
                let enabled =
                    (device_id == 0 || device_id == -1) && !state.disabled_devices.contains(&device_id);
                vec![Value::Bool(enabled)]
            }
            "enableInputDevice" => {
                self.enforce(
                    "android.permission.DISABLE_INPUT_DEVICE",
                    "Requires DISABLE_INPUT_DEVICE permission",
                )?;
                let device_id = args.first().and_then(Value::as_int).unwrap_or(0);
                state.disabled_devices.remove(&device_id);
                Vec::new()
            }
            "disableInputDevice" => {
                self.enforce(
                    "android.permission.DISABLE_INPUT_DEVICE",
                    "Requires DISABLE_INPUT_DEVICE permission",
                )?;
                let device_id = args.first().and_then(Value::as_int).unwrap_or(0);
                state.disabled_devices.insert(device_id);
                Vec::new()
            }
            "hasKeys" => {
                const MAX_HAS_KEYS_LEN: i32 = 1024;
                let device_id = args.first().and_then(Value::as_int).unwrap_or(0);
                let source_mask = args.get(1).and_then(Value::as_int).unwrap_or(-1);
                let key_codes = match args.get(2) {
                    Some(Value::IntArray(Some(codes))) => codes.as_slice(),
                    _ => &[],
                };
                let out_len = args.get(3).and_then(Value::as_int).unwrap_or(-1);
                if out_len > MAX_HAS_KEYS_LEN {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "keyExists length exceeds maximum",
                    ));
                }
                if out_len < 0 {
                    vec![Value::Bool(false), Value::BooleanArray(None)]
                } else {
                    let count = (out_len as usize).min(key_codes.len());
                    let maps = crate::keychars::stock();
                    let keyboard_match =
                        (device_id == -1 || device_id == -2) && (source_mask & 0x0000_0101) != 0;
                    let mut exists = vec![false; out_len as usize];
                    if keyboard_match {
                        if let Some(kcm) = maps.virtual_keyboard.as_ref().or(maps.generic.as_ref())
                        {
                            for i in 0..count {
                                let code = key_codes[i];
                                exists[i] = kcm.keys.binary_search_by_key(&code, |k| k.key_code).is_ok();
                            }
                        }
                    }
                    vec![Value::Bool(true), Value::BooleanArray(Some(exists))]
                }
            }
            "getKeyCodeForKeyLocation" => {
                let device_id = args.first().and_then(Value::as_int).unwrap_or(0);
                let location_key_code = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let mapped = if device_id == -1 || device_id == 0 {
                    location_key_code
                } else {
                    0
                };
                vec![Value::Int(mapped)]
            }
            "isMicMuted" => vec![Value::Int(0)],
            "isInTabletMode" => {
                self.enforce(
                    "android.permission.TABLET_MODE",
                    "Requires TABLET_MODE permission",
                )?;
                vec![Value::Int(0)]
            }
            "registerTabletModeChangedListener" => {
                self.enforce(
                    "android.permission.TABLET_MODE",
                    "Requires TABLET_MODE_LISTENER permission",
                )?;
                if args.first().and_then(Value::as_binder).is_none() {
                    return Err(ServiceError::android(
                        crate::exception::EX_NULL_POINTER,
                        "event must not be null",
                    ));
                }
                let pid = raydo_parcel::calling_pid();
                if state.tablet_mode_listeners.contains(&pid) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_STATE,
                        "The calling process has already registered a TabletModeChangedListener.",
                    ));
                }
                state.tablet_mode_listeners.push(pid);
                Vec::new()
            }
            "tryPointerSpeed" => {
                self.enforce(
                    "android.permission.SET_POINTER_SPEED",
                    "Requires SET_POINTER_SPEED permission",
                )?;
                let speed = args.first().and_then(Value::as_int).unwrap_or(0);
                if !(-7..=7).contains(&speed) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "speed out of range",
                    ));
                }
                state.pointer_speed = speed;
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "pointer speed is recorded but not applied to native input".into(),
                });
                Vec::new()
            }
            "setPointerIconType" => {
                let icon_type = args.first().and_then(Value::as_int).unwrap_or(0);
                if icon_type == -1 {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Use setCustomPointerIcon to set custom pointers",
                    ));
                }
                state.pointer_icon_type = icon_type;
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "pointer icon is recorded but not applied to native input".into(),
                });
                Vec::new()
            }
            "setCustomPointerIcon" => {
                let icon = args.first().and_then(Value::as_parcelable);
                if !matches!(icon, Some(p) if !matches!(p, Parcelable::Null)) {
                    return Err(ServiceError::android(
                        crate::exception::EX_NULL_POINTER,
                        "icon must not be null",
                    ));
                }
                state.pointer_icon_type = -1;
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "custom pointer icon is recorded but not applied to native input"
                        .into(),
                });
                Vec::new()
            }
            "requestPointerCapture" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|binder| binder.0);
                let Some(token) = token else {
                    return Err(ServiceError::android(
                        crate::exception::EX_NULL_POINTER,
                        "event must not be null",
                    ));
                };
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                let published = self.input.as_ref().is_some_and(|input| {
                    input
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .publish_pointer_capture(raydo_parcel::BinderId(token), enabled)
                        .is_ok()
                });
                if !published {
                    state.unsupported.push(crate::host::UnsupportedNote {
                        interface: interface.to_string(),
                        code: method.code,
                        method: method.name.clone(),
                        message: "pointer capture token has no live input channel".into(),
                    });
                }
                Vec::new()
            }
            "cancelCurrentTouch" => {
                self.enforce(
                    "android.permission.MONITOR_INPUT",
                    "Requires MONITOR_INPUT permission",
                )?;
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "current touch cancellation is not applied".into(),
                });
                Vec::new()
            }
            "pilferPointers" => {
                self.enforce(
                    "android.permission.MONITOR_INPUT",
                    "Requires MONITOR_INPUT permission",
                )?;
                if args.first().and_then(Value::as_binder).is_none() {
                    return Err(ServiceError::android(
                        crate::exception::EX_NULL_POINTER,
                        "inputChannelToken must not be null",
                    ));
                }
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "pointer pilfering is not applied to active gestures".into(),
                });
                Vec::new()
            }
            "addPortAssociation" | "removePortAssociation"
            | "addUniqueIdAssociation" | "removeUniqueIdAssociation" => {
                self.enforce(
                    "android.permission.ASSOCIATE_INPUT_DEVICE_TO_DISPLAY",
                    "Requires ASSOCIATE_INPUT_DEVICE_TO_DISPLAY permission",
                )?;
                let port = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ServiceError::android(
                            crate::exception::EX_NULL_POINTER,
                            "inputPort must not be null",
                        )
                    })?
                    .to_string();
                match method.name.as_str() {
                    "addPortAssociation" => {
                        let display_port = args.get(1).and_then(Value::as_int).unwrap_or(0);
                        state.port_associations.insert(port, display_port);
                    }
                    "removePortAssociation" => {
                        state.port_associations.remove(&port);
                    }
                    "addUniqueIdAssociation" => {
                        let unique_id = args
                            .get(1)
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                ServiceError::android(
                                    crate::exception::EX_NULL_POINTER,
                                    "displayUniqueId must not be null",
                                )
                            })?
                            .to_string();
                        state.unique_id_associations.insert(port, unique_id);
                    }
                    _ => {
                        state.unique_id_associations.remove(&port);
                    }
                }
                state.unsupported.push(crate::host::UnsupportedNote {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                    message: "input-display association is recorded but not applied to native input"
                        .into(),
                });
                Vec::new()
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }

    fn drain_unsupported(&mut self) -> Vec<crate::host::UnsupportedNote> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_unsupported()
    }
}

// ---------------------------------------------------------------------------
// text services
// ---------------------------------------------------------------------------

/// `ITextServicesManager` state (no spell checker).
#[derive(Debug, Default)]
pub struct TextServicesState;

impl TextServicesState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// `ITextServicesManager` handler.
pub struct TextServicesService {
    _state: Arc<Mutex<TextServicesState>>,
}

impl TextServicesService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<TextServicesState>>) -> Self {
        Self { _state: state }
    }
}

impl ServiceObject for TextServicesService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface != "com.android.internal.textservice.ITextServicesManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "getCurrentSpellCheckerSubtype" | "getCurrentSpellChecker" => {
                vec![Value::TypedObject(Parcelable::Null)]
            }
            "isSpellCheckerEnabled" => vec![Value::Bool(false)],
            "getSpellCheckerService" | "finishSpellCheckerService" => Vec::new(),
            "getEnabledSpellCheckers" => vec![Value::List(Some(Vec::new()))],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// autofill
// ---------------------------------------------------------------------------

/// `IAutoFillManager` state (disabled).
#[derive(Debug, Default)]
pub struct AutofillState {
    /// Registered clients.
    pub clients: Vec<u64>,
    /// Sessions started (and immediately finished).
    pub sessions: Vec<i32>,
    /// Strong references the host holds on the registered clients
    /// (`IAutoFillManagerClient`). A registration *is* a reference: it keeps the
    /// guest's node rooted until `removeClient`, and one ledger covers every
    /// module (`crate::refs`).
    pub refs: crate::refs::GuestRefs,
}

impl AutofillState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IAutoFillManager` handler.
pub struct AutofillService {
    state: Arc<Mutex<AutofillState>>,
}

impl AutofillService {
    /// `AutofillManager.FLAG_ADD_CLIENT_ENABLED` is clear: Raydo has no autofill
    /// service, so the flags word the client reads is `0`.
    const NO_AUTOFILL_FLAGS: i32 = 0;
    /// `AutofillManager.NO_SESSION` (`Integer.MAX_VALUE`, image dex
    /// `AutofillManager.startSessionLocked`): no session was started.
    const NO_SESSION: i32 = i32::MAX;

    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<AutofillState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for AutofillService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.view.autofill.IAutoFillManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut state = self.state.lock().unwrap();
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "addClient" => {
                if let Some(client) = args.first().and_then(Value::as_binder) {
                    if client.0 != 0 && !state.clients.contains(&client.0) {
                        state.clients.push(client.0);
                        // The service stores the client: one strong reference.
                        state.refs.hold(client);
                    }
                }
                // The IResultReceiver is the last argument; answer it with
                // `SyncResultReceiver.bundleFor(flags)` the way the platform's
                // autofill service does. `flags == 0` is "no autofill service is
                // enabled", which is what `AutofillManager.isEnabled()` reads
                // out of the receiver's **result code** (image dex:
                // `SyncResultReceiver.getIntResult()` returns `mResult`).
                if let Some(receiver) = args.last().and_then(Value::as_binder) {
                    deliveries.push(sync_result_delivery(receiver.0, 0, Some(Self::NO_AUTOFILL_FLAGS)));
                }
                Vec::new()
            }
            "startSession" => {
                state.sessions.push(0);
                // "No session": `AutofillManager.startSessionLocked` reads the
                // session id from the result code and then
                // `getOptionalExtraIntResult(0)`, which reads `EXTRA` out of the
                // bundle — so a null bundle is an NPE in the app, not "no
                // session" (image dex, `AutofillManager.startSessionLocked`).
                if let Some(receiver) = args.last().and_then(Value::as_binder) {
                    deliveries.push(sync_result_delivery(receiver.0, 0, Some(Self::NO_SESSION)));
                }
                Vec::new()
            }
            "removeClient" => {
                if let Some(client) = args.first().and_then(Value::as_binder) {
                    state.clients.retain(|held| *held != client.0);
                    state.refs.release(client);
                }
                Vec::new()
            }
            "finishSession" | "cancelSession" | "setHasCallback" => Vec::new(),
            "isServiceEnabled" | "isServiceSupported" | "isFieldClassificationEnabled" => {
                // All three are `oneway` on the wire and carry an
                // `IResultReceiver` as their last argument: the answer is the
                // receiver's **result code** (1 = enabled/supported), never a
                // reply int (a stray reply leaves the app waiting on a
                // `SyncResultReceiver` until its 5000 ms timeout).
                if let Some(receiver) = args.last().and_then(Value::as_binder) {
                    deliveries.push(sync_result_delivery(receiver.0, 0, None));
                }
                Vec::new()
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult { reply, deliveries })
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
}

/// `IResultReceiver.send(resultCode, resultData)` for an `IResultReceiver` that
/// the framework's own client wraps in a `SyncResultReceiver`.
///
/// A `SyncResultReceiver` reads **two** things (image dex,
/// `framework/classes3.dex` `Lcom/android/internal/util/SyncResultReceiver;`):
///
/// * `getIntResult()` returns the transaction's `resultCode` (`mResult`), which
///   is what `AutofillManager.isEnabled()` uses for the flags word: `0` =
///   no autofill service;
/// * `getOptionalExtraIntResult(int)` / `getParcelableResult()` / ... read the
///   `EXTRA` key (`EXTRA = "EXTRA"`, `bundleFor(int)` writes `putInt(EXTRA,
///   value)`) out of the `Bundle` argument — and NPE when the bundle is null.
///
/// So a method that answers through a `SyncResultReceiver` must pass the bundle
/// it means, not `null`. `extra` is `None` for the callers that only read the
/// result code.
fn sync_result_delivery(target: u64, result_code: i32, extra: Option<i32>) -> PendingDelivery {
    let info = raydo_aidl::lookup_by_name("com.android.internal.os.IResultReceiver", "send")
        .expect("IResultReceiver.send is in the AIDL table");
    let bundle = extra.map(|value| {
        let mut bundle = crate::value::Bundle::new();
        bundle.put("EXTRA", Value::Int(value));
        bundle
    });
    let args = vec![Value::Int(result_code), Value::Bundle(bundle)];
    let data = crate::codec::build_request("com.android.internal.os.IResultReceiver", info, &args)
        .unwrap_or_default();
    PendingDelivery {
        target: raydo_parcel::BinderId(target),
        interface: "com.android.internal.os.IResultReceiver".into(),
        code: info.code,
        method: info.name.clone(),
        data,
    }
}

// ---------------------------------------------------------------------------
// audio
// ---------------------------------------------------------------------------

pub(crate) const AUDIO_SERVICE_DESCRIPTOR: &str = "android.media.IAudioService";
const TX_TRACK_PLAYER: u32 = 1;
const TX_PLAYER_ATTRIBUTES: u32 = 2;
const TX_PLAYER_EVENT: u32 = 3;
const TX_RELEASE_PLAYER: u32 = 4;
const TX_PLAYER_SESSION_ID: u32 = 8;

/// `AudioPlaybackConfiguration.PLAYER_STATE_*` / `PLAYER_UPDATE_*` constants.
const PLAYER_STATE_UNKNOWN: i32 = -1;
const PLAYER_STATE_RELEASED: i32 = 0;
const PLAYER_STATE_IDLE: i32 = 1;
const PLAYER_STATE_STARTED: i32 = 2;
const PLAYER_STATE_PAUSED: i32 = 3;
const PLAYER_STATE_STOPPED: i32 = 4;
const PLAYER_UPDATE_DEVICE_ID: i32 = 5;
const PLAYER_UPDATE_PORT_ID: i32 = 6;
const PLAYER_UPDATE_MUTED: i32 = 7;
const PLAYER_UPDATE_FORMAT: i32 = 8;

/// Decoded `android.media.PlayerBase$PlayerIdCard` wire payload.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerIdCard {
    /// `AudioPlaybackConfiguration.PLAYER_TYPE_*` value.
    pub player_type: i32,
    /// Inline `android.media.AudioAttributes` payload.
    pub attributes: Parcelable,
    /// Non-null `IPlayer` callback binder.
    pub player_binder: raydo_parcel::BinderId,
    /// Audio session ID (`>= 0`; `0` is `AUDIO_SESSION_ALLOCATE`).
    pub session_id: i32,
}

/// Active player registration tracked by `IAudioService`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedPlayer {
    /// Distinct player interface ID (`piid >= 1`).
    pub piid: i32,
    /// Calling UID that registered this player.
    pub owner_uid: u32,
    /// Calling PID that registered this player.
    pub owner_pid: i32,
    /// `AudioPlaybackConfiguration.PLAYER_TYPE_*` value.
    pub player_type: i32,
    /// Latest `android.media.AudioAttributes`.
    pub attributes: Parcelable,
    /// `IPlayer` callback binder.
    pub player_binder: raydo_parcel::BinderId,
    /// Latest audio session ID.
    pub session_id: i32,
    /// Latest `PLAYER_STATE_*` value.
    pub state: i32,
    /// Latest device ID reported via `playerEvent`.
    pub device_id: i32,
}

/// Per-session `IAudioService` player tracking table.
#[derive(Debug, Clone)]
pub struct PlayerTracker {
    next_piid: i32,
    players: std::collections::BTreeMap<i32, TrackedPlayer>,
}

impl Default for PlayerTracker {
    fn default() -> Self {
        Self {
            next_piid: 1,
            players: std::collections::BTreeMap::new(),
        }
    }
}

impl PlayerTracker {
    /// Number of active tracked players.
    #[must_use]
    pub fn len(&self) -> usize {
        self.players.len()
    }

    /// Whether no players are currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.players.is_empty()
    }

    /// Look up one tracked player by `piid`.
    #[must_use]
    pub fn get(&self, piid: i32) -> Option<&TrackedPlayer> {
        self.players.get(&piid)
    }

    /// Whether a player of `uid` is started (`AudioPlayerStateMonitor`).
    #[must_use]
    pub fn uid_is_playing(&self, uid: u32) -> bool {
        self.players
            .values()
            .any(|player| player.owner_uid == uid && player.state == PLAYER_STATE_STARTED)
    }

    fn owned_mut(
        &mut self,
        piid: i32,
        owner_uid: u32,
        owner_pid: i32,
        method: &str,
    ) -> Result<&mut TrackedPlayer> {
        let Some(entry) = self.players.get_mut(&piid) else {
            return Err(audio_bad_request(
                method,
                format!("unknown player id {piid}"),
            ));
        };
        if entry.owner_uid != owner_uid || entry.owner_pid != owner_pid {
            return Err(audio_bad_request(
                method,
                format!("player id {piid} belongs to another owner"),
            ));
        }
        Ok(entry)
    }

    fn binder_in_use(&self, binder: raydo_parcel::BinderId) -> bool {
        self.players.values().any(|p| p.player_binder == binder)
    }

    fn register(
        &mut self,
        card: PlayerIdCard,
        owner_uid: u32,
        owner_pid: i32,
        refs: &mut crate::refs::GuestRefs,
    ) -> Result<i32> {
        let piid = self.next_piid;
        self.next_piid = piid
            .checked_add(1)
            .ok_or_else(|| audio_bad_request("trackPlayer", "player id space exhausted".into()))?;
        let binder = card.player_binder;
        self.players.insert(
            piid,
            TrackedPlayer {
                piid,
                owner_uid,
                owner_pid,
                player_type: card.player_type,
                attributes: card.attributes,
                player_binder: binder,
                session_id: card.session_id,
                state: PLAYER_STATE_IDLE,
                device_id: 0,
            },
        );
        refs.hold(binder);
        Ok(piid)
    }

    fn update_attributes(
        &mut self,
        piid: i32,
        owner_uid: u32,
        owner_pid: i32,
        attributes: Parcelable,
    ) -> Result<bool> {
        let entry = self.owned_mut(piid, owner_uid, owner_pid, "playerAttributes")?;
        let changed = entry.attributes != attributes;
        entry.attributes = attributes;
        Ok(changed)
    }

    fn update_event(
        &mut self,
        piid: i32,
        owner_uid: u32,
        owner_pid: i32,
        event: i32,
        event_id: i32,
    ) -> Result<bool> {
        let entry = self.owned_mut(piid, owner_uid, owner_pid, "playerEvent")?;
        let before = (entry.state, entry.device_id);
        match event {
            PLAYER_STATE_UNKNOWN
            | PLAYER_STATE_RELEASED
            | PLAYER_STATE_IDLE
            | PLAYER_STATE_STARTED
            | PLAYER_STATE_PAUSED
            | PLAYER_STATE_STOPPED
            | PLAYER_UPDATE_MUTED
            | PLAYER_UPDATE_FORMAT => {
                if matches!(event, PLAYER_STATE_UNKNOWN..=PLAYER_STATE_STOPPED) && event_id < 0 {
                    return Err(audio_bad_request(
                        "playerEvent",
                        format!("invalid device id {event_id}"),
                    ));
                }
                entry.state = event;
                if event == PLAYER_STATE_STARTED {
                    entry.device_id = event_id;
                }
            }
            PLAYER_UPDATE_DEVICE_ID => {
                if event_id < 0 {
                    return Err(audio_bad_request(
                        "playerEvent",
                        format!("invalid device id {event_id}"),
                    ));
                }
                entry.device_id = event_id;
            }
            PLAYER_UPDATE_PORT_ID => {}
            other => {
                return Err(audio_bad_request(
                    "playerEvent",
                    format!("invalid player event {other}"),
                ))
            }
        }
        Ok(before != (entry.state, entry.device_id))
    }

    fn update_session_id(
        &mut self,
        piid: i32,
        owner_uid: u32,
        owner_pid: i32,
        session_id: i32,
    ) -> Result<bool> {
        if session_id < 0 {
            return Err(audio_bad_request(
                "playerSessionId",
                format!("invalid session id {session_id}"),
            ));
        }
        let entry = self.owned_mut(piid, owner_uid, owner_pid, "playerSessionId")?;
        let changed = entry.session_id != session_id;
        entry.session_id = session_id;
        Ok(changed)
    }

    fn release(
        &mut self,
        piid: i32,
        owner_uid: u32,
        owner_pid: i32,
        refs: &mut crate::refs::GuestRefs,
    ) -> Result<()> {
        let _ = self.owned_mut(piid, owner_uid, owner_pid, "releasePlayer")?;
        if let Some(removed) = self.players.remove(&piid) {
            if !self.binder_in_use(removed.player_binder) {
                refs.release(removed.player_binder);
            }
        }
        Ok(())
    }

    fn configurations(&self, privileged: bool) -> Vec<Parcelable> {
        self.players
            .values()
            .filter(|player| privileged || player.state == PLAYER_STATE_STARTED)
            .map(|player| audio_playback_configuration(player, !privileged))
            .collect()
    }

    /// Returns whether a player was removed.
    pub(crate) fn release_for_pid(
        &mut self,
        pid: i32,
        refs: &mut crate::refs::GuestRefs,
    ) -> bool {
        if pid <= 0 {
            return false;
        }
        let mut released_binders = Vec::new();
        self.players.retain(|_, player| {
            if player.owner_pid == pid {
                released_binders.push(player.player_binder);
                false
            } else {
                true
            }
        });
        let removed = !released_binders.is_empty();
        for binder in released_binders {
            if !self.binder_in_use(binder) {
                refs.release(binder);
            }
        }
        removed
    }
}

fn anonymize_audio_attributes(attributes: &Parcelable) -> Parcelable {
    let field = |index| attributes.field(index).and_then(Value::as_int).unwrap_or(0);
    let usage = field(0);
    let content_type = field(1);
    let flags = field(3);
    const FLAG_ALL_PUBLIC: i32 = 0x111;
    const FLAG_NO_MEDIA_PROJECTION: i32 = 0x400;
    const FLAG_NO_SYSTEM_CAPTURE: i32 = 0x1000;
    const FLAG_MUTE_HAPTIC: i32 = 0x800;
    let allow_all = flags & (FLAG_NO_MEDIA_PROJECTION | FLAG_NO_SYSTEM_CAPTURE) == 0;
    let capture = if allow_all {
        0
    } else {
        FLAG_NO_MEDIA_PROJECTION | FLAG_NO_SYSTEM_CAPTURE
    };
    Parcelable::ordered(
        crate::parcelable::AUDIO_ATTRIBUTES_CLASS,
        vec![
            Value::Int(usage),
            Value::Int(content_type),
            Value::Int(-1),
            Value::Int((flags & FLAG_ALL_PUBLIC) | capture | FLAG_MUTE_HAPTIC),
            Value::Int(0),
            Value::StringArray(Some(Vec::new())),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
        ],
    )
}

fn audio_playback_configuration(player: &TrackedPlayer, anonymized: bool) -> Parcelable {
    let (device_id, muted_state, player_type, client_uid, client_pid) = if anonymized {
        (0, 0, -1, -1, -1)
    } else {
        (
            player.device_id,
            0,
            player.player_type,
            player.owner_uid as i32,
            player.owner_pid,
        )
    };
    let (attributes, binder, session_id) = if anonymized {
        (anonymize_audio_attributes(&player.attributes), None, 0)
    } else {
        (
            player.attributes.clone(),
            Some(player.player_binder),
            player.session_id,
        )
    };
    Parcelable::ordered(
        crate::parcelable::AUDIO_PLAYBACK_CONFIGURATION_CLASS,
        vec![
            Value::Int(player.piid),
            Value::Int(device_id),
            Value::Int(muted_state),
            Value::Int(player_type),
            Value::Int(client_uid),
            Value::Int(client_pid),
            Value::Int(player.state),
            Value::Parcelable(attributes),
            Value::Binder(binder),
            Value::Int(session_id),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(0),
        ],
    )
}

const PLAYBACK_CONFIG_DISPATCHER: &str = "android.media.IPlaybackConfigDispatcher";

fn playback_config_change(configs: &[Parcelable], flush: bool) -> Result<raydo_parcel::Parcel> {
    let mut data = raydo_parcel::Parcel::new();
    data.write_interface_token(PLAYBACK_CONFIG_DISPATCHER)?;
    data.write_int32(configs.len() as i32);
    for config in configs {
        data.write_int32(1);
        crate::parcelable::write_payload(&mut data, config)?;
    }
    data.write_int32(i32::from(flush));
    Ok(data)
}

fn require_audio_attributes(args: &[Value]) -> Result<()> {
    match args.first().and_then(Value::as_parcelable) {
        Some(parcelable) if !matches!(parcelable, Parcelable::Null) => Ok(()),
        _ => Err(ServiceError::Android {
            code: crate::exception::EX_NULL_POINTER,
            message: "attributes must not be null".into(),
        }),
    }
}

fn audio_bad_request(method: &str, detail: String) -> ServiceError {
    ServiceError::BadRequest {
        interface: AUDIO_SERVICE_DESCRIPTOR.to_string(),
        method: method.to_string(),
        detail,
    }
}

fn ensure_audio_consumed(data: &raydo_parcel::Parcel, method: &str) -> Result<()> {
    if data.data_position() != data.data_size() {
        return Err(audio_bad_request(
            method,
            format!(
                "unexpected trailing bytes ({} of {})",
                data.data_size() - data.data_position(),
                data.data_size()
            ),
        ));
    }
    Ok(())
}

/// True for the `IAudioService` player-tracking transactions handled raw.
pub(crate) fn is_audio_player_method(interface: &str, method: &str) -> bool {
    interface == AUDIO_SERVICE_DESCRIPTOR
        && matches!(
            method,
            "trackPlayer"
                | "playerAttributes"
                | "playerEvent"
                | "releasePlayer"
                | "playerSessionId"
        )
}

/// Decode `in PlayerBase.PlayerIdCard pic` (`writeTypedObject` marker + inline fields).
///
/// Mirrors `PlayerBase.PlayerIdCard.writeToParcel` (API 34):
/// `playerType (i32)`, inline `AudioAttributes`, `IPlayer` strong binder, `sessionId (i32)`.
pub(crate) fn decode_player_id_card(data: &mut raydo_parcel::Parcel) -> Result<PlayerIdCard> {
    let marker = data
        .read_int32()
        .map_err(|err| audio_bad_request("trackPlayer", format!("PlayerIdCard marker: {err}")))?;
    match marker {
        0 => return Err(audio_bad_request("trackPlayer", "PlayerIdCard is null".into())),
        1 => {}
        other => {
            return Err(audio_bad_request(
                "trackPlayer",
                format!("invalid PlayerIdCard marker {other}"),
            ))
        }
    }
    let player_type = data
        .read_int32()
        .map_err(|err| audio_bad_request("trackPlayer", format!("playerType: {err}")))?;
    if !matches!(player_type, -1 | 1 | 2 | 3 | 11..=15) {
        return Err(audio_bad_request(
            "trackPlayer",
            format!("invalid playerType {player_type}"),
        ));
    }
    let attributes =
        crate::parcelable::read_payload(crate::parcelable::AUDIO_ATTRIBUTES_CLASS, data).map_err(
            |err| audio_bad_request("trackPlayer", format!("inline AudioAttributes: {err}")),
        )?;
    let player_binder = data
        .read_strong_binder()
        .map_err(|err| audio_bad_request("trackPlayer", format!("IPlayer binder: {err}")))?
        .filter(|id| !id.is_null())
        .ok_or_else(|| audio_bad_request("trackPlayer", "IPlayer binder is null".into()))?;
    let session_id = data
        .read_int32()
        .map_err(|err| audio_bad_request("trackPlayer", format!("sessionId: {err}")))?;
    if session_id < 0 {
        return Err(audio_bad_request(
            "trackPlayer",
            format!("invalid sessionId {session_id}"),
        ));
    }
    ensure_audio_consumed(data, "trackPlayer")?;
    Ok(PlayerIdCard {
        player_type,
        attributes,
        player_binder,
        session_id,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayerCall {
    NotHandled,
    Unchanged,
    Changed { released: bool },
}

/// Shared raw dispatcher for `IAudioService` player-tracking transactions.
pub(crate) fn handle_audio_player_raw(
    tracker: &mut PlayerTracker,
    refs: &mut crate::refs::GuestRefs,
    code: u32,
    data: &mut raydo_parcel::Parcel,
    reply: &mut raydo_parcel::Parcel,
) -> Result<PlayerCall> {
    let owner_uid = raydo_parcel::calling_uid();
    let owner_pid = raydo_parcel::calling_pid();
    let changed = match code {
        TX_TRACK_PLAYER => {
            let card = decode_player_id_card(data)?;
            let piid = tracker.register(card, owner_uid, owner_pid, refs)?;
            crate::exception::write_no_exception(reply);
            reply.write_int32(piid);
            false
        }
        TX_PLAYER_ATTRIBUTES => {
            let piid = data.read_int32().map_err(|err| {
                audio_bad_request("playerAttributes", format!("piid: {err}"))
            })?;
            let marker = data.read_int32().map_err(|err| {
                audio_bad_request("playerAttributes", format!("AudioAttributes marker: {err}"))
            })?;
            if marker != 1 {
                return Err(audio_bad_request(
                    "playerAttributes",
                    format!("invalid or null AudioAttributes marker {marker}"),
                ));
            }
            let attributes =
                crate::parcelable::read_payload(crate::parcelable::AUDIO_ATTRIBUTES_CLASS, data)
                    .map_err(|err| {
                        audio_bad_request(
                            "playerAttributes",
                            format!("AudioAttributes payload: {err}"),
                        )
                    })?;
            ensure_audio_consumed(data, "playerAttributes")?;
            let changed = tracker.update_attributes(piid, owner_uid, owner_pid, attributes)?;
            crate::exception::write_no_exception(reply);
            changed
        }
        TX_PLAYER_EVENT => {
            let piid = data
                .read_int32()
                .map_err(|err| audio_bad_request("playerEvent", format!("piid: {err}")))?;
            let event = data
                .read_int32()
                .map_err(|err| audio_bad_request("playerEvent", format!("event: {err}")))?;
            let event_id = data
                .read_int32()
                .map_err(|err| audio_bad_request("playerEvent", format!("eventId: {err}")))?;
            ensure_audio_consumed(data, "playerEvent")?;
            let changed = tracker.update_event(piid, owner_uid, owner_pid, event, event_id)?;
            crate::exception::write_no_exception(reply);
            changed
        }
        TX_RELEASE_PLAYER => {
            let piid = data
                .read_int32()
                .map_err(|err| audio_bad_request("releasePlayer", format!("piid: {err}")))?;
            ensure_audio_consumed(data, "releasePlayer")?;
            tracker.release(piid, owner_uid, owner_pid, refs)?;
            crate::exception::write_no_exception(reply);
            true
        }
        TX_PLAYER_SESSION_ID => {
            let piid = data
                .read_int32()
                .map_err(|err| audio_bad_request("playerSessionId", format!("piid: {err}")))?;
            let session_id = data
                .read_int32()
                .map_err(|err| audio_bad_request("playerSessionId", format!("sessionId: {err}")))?;
            ensure_audio_consumed(data, "playerSessionId")?;
            let changed = tracker.update_session_id(piid, owner_uid, owner_pid, session_id)?;
            crate::exception::write_no_exception(reply);
            changed
        }
        _ => return Ok(PlayerCall::NotHandled),
    };
    Ok(if changed {
        PlayerCall::Changed {
            released: code == TX_RELEASE_PLAYER,
        }
    } else {
        PlayerCall::Unchanged
    })
}

/// The `IAudioService` callback lists a guest can register a dispatcher in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDispatcherFamily {
    /// `IRecordingConfigDispatcher`.
    Recording,
    /// `IPlaybackConfigDispatcher`.
    Playback,
    /// `IAudioServerStateDispatcher`.
    AudioServerState,
    /// `ICommunicationDeviceDispatcher`.
    CommunicationDevice,
    /// `IAudioModeDispatcher`.
    Mode,
}

/// One registered audio dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioDispatcher {
    /// Callback list the binder is registered in.
    pub family: AudioDispatcherFamily,
    /// Registered callback binder.
    pub binder: raydo_parcel::BinderId,
    /// Process that registered it.
    pub owner_pid: i32,
    /// Whether its owner may see every player with full detail.
    pub privileged: bool,
}

/// `AudioSystem.getNumStreamTypes()`.
pub const AUDIO_STREAM_COUNT: usize = 12;
/// `AudioManager.STREAM_MUSIC`.
pub const STREAM_MUSIC: i32 = 3;
/// `AudioManager.ADJUST_SAME`.
pub const ADJUST_SAME: i32 = 0;
/// `AudioManager.ADJUST_RAISE`.
pub const ADJUST_RAISE: i32 = 1;
/// `AudioManager.ADJUST_LOWER`.
pub const ADJUST_LOWER: i32 = -1;
/// `AudioManager.ADJUST_MUTE`.
pub const ADJUST_MUTE: i32 = -100;
/// `AudioManager.ADJUST_UNMUTE`.
pub const ADJUST_UNMUTE: i32 = 100;
/// `AudioManager.ADJUST_TOGGLE_MUTE`.
pub const ADJUST_TOGGLE_MUTE: i32 = 101;
/// `AudioManager.USE_DEFAULT_STREAM_TYPE`.
pub const USE_DEFAULT_STREAM_TYPE: i32 = i32::MIN;
/// `AudioSystem.AUDIO_STATUS_OK`.
pub const AUDIO_STATUS_OK: i32 = 0;
/// `AudioAttributes.ALLOW_CAPTURE_BY_ALL`.
pub const ALLOW_CAPTURE_BY_ALL: i32 = 1;
/// `AudioAttributes.ALLOW_CAPTURE_BY_SYSTEM`.
pub const ALLOW_CAPTURE_BY_SYSTEM: i32 = 2;
/// `AudioAttributes.ALLOW_CAPTURE_BY_NONE`.
pub const ALLOW_CAPTURE_BY_NONE: i32 = 3;
/// `AudioSystem.MODE_CURRENT`.
pub const MODE_CURRENT: i32 = -1;
/// `AudioSystem.MODE_NORMAL`.
pub const MODE_NORMAL: i32 = 0;
/// `AudioSystem.MODE_IN_CALL`.
pub const MODE_IN_CALL: i32 = 2;
/// `AudioSystem.MODE_CALL_SCREENING`.
pub const MODE_CALL_SCREENING: i32 = 4;
/// `AudioSystem.MODE_CALL_REDIRECT`.
pub const MODE_CALL_REDIRECT: i32 = 5;
/// `AudioSystem.MODE_COMMUNICATION_REDIRECT`.
pub const MODE_COMMUNICATION_REDIRECT: i32 = 6;
/// `AudioSystem.NUM_MODES`.
pub const AUDIO_MODE_COUNT: i32 = 7;

fn audio_status_ok() -> Vec<Value> {
    vec![Value::Int(AUDIO_STATUS_OK)]
}

fn volume_changed_intent(stream: i32, value: i32, prev_value: i32) -> crate::ams::IntentFacts {
    use crate::ams::{Extra, IntentFacts};
    use std::collections::BTreeMap;
    let mut extras = BTreeMap::new();
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_TYPE".to_string(),
        Extra::Int(stream),
    );
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_VALUE".to_string(),
        Extra::Int(value),
    );
    extras.insert(
        "android.media.EXTRA_PREV_VOLUME_STREAM_VALUE".to_string(),
        Extra::Int(prev_value),
    );
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_TYPE_ALIAS".to_string(),
        Extra::Int(stream),
    );
    IntentFacts {
        action: Some("android.media.VOLUME_CHANGED_ACTION".to_string()),
        data: None,
        mime_type: None,
        identifier: None,
        flags: 0x0400_0000,
        package: None,
        component: None,
        source_bounds: None,
        categories: Vec::new(),
        selector: None,
        clip_data: None,
        content_user_hint: -2,
        extras,
    }
}

fn stream_mute_changed_intent(stream: i32, muted: bool) -> crate::ams::IntentFacts {
    use crate::ams::{Extra, IntentFacts};
    use std::collections::BTreeMap;
    let mut extras = BTreeMap::new();
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_TYPE".to_string(),
        Extra::Int(stream),
    );
    extras.insert(
        "android.media.EXTRA_STREAM_VOLUME_MUTED".to_string(),
        Extra::Bool(muted),
    );
    IntentFacts {
        action: Some("android.media.STREAM_MUTE_CHANGED_ACTION".to_string()),
        data: None,
        mime_type: None,
        identifier: None,
        flags: 0,
        package: None,
        component: None,
        source_bounds: None,
        categories: Vec::new(),
        selector: None,
        clip_data: None,
        content_user_hint: -2,
        extras,
    }
}

/// `IAudioService` state (silent, no audio device).
#[derive(Debug)]
pub struct AudioState {
    /// Sound effects requested for evidence.
    pub effects: Vec<(i32, i32)>,
    /// Tracked `PlayerBase` registrations owned by calling processes.
    pub players: PlayerTracker,
    /// Registered dispatchers, at most one entry per family and binder.
    pub dispatchers: Vec<AudioDispatcher>,
    /// Strong references held on registered `IPlayer` and dispatcher binders.
    pub refs: crate::refs::GuestRefs,
    stream_volumes: [i32; AUDIO_STREAM_COUNT],
    stream_min_volumes: [i32; AUDIO_STREAM_COUNT],
    stream_max_volumes: [i32; AUDIO_STREAM_COUNT],
    stream_mutes: [bool; AUDIO_STREAM_COUNT],
    master_mute: bool,
    mode: i32,
    music_active: bool,
    capture_policies: std::collections::BTreeMap<u32, i32>,
    pending_broadcasts: Vec<crate::ams::IntentFacts>,
    pending_deliveries: Vec<PendingDelivery>,
}

impl Default for AudioState {
    fn default() -> Self {
        let mut stream_volumes = [10; AUDIO_STREAM_COUNT];
        stream_volumes[0] = 5;
        stream_volumes[1] = 7;
        stream_volumes[2] = 7;
        stream_volumes[4] = 7;
        stream_volumes[5] = 7;
        Self {
            effects: Vec::new(),
            players: PlayerTracker::default(),
            dispatchers: Vec::new(),
            refs: crate::refs::GuestRefs::new(),
            stream_volumes,
            stream_min_volumes: [1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0],
            stream_max_volumes: [5, 7, 7, 15, 7, 7, 15, 7, 15, 15, 15, 15],
            stream_mutes: [false; AUDIO_STREAM_COUNT],
            master_mute: false,
            mode: MODE_NORMAL,
            music_active: false,
            capture_policies: std::collections::BTreeMap::new(),
            pending_broadcasts: Vec::new(),
            pending_deliveries: Vec::new(),
        }
    }
}

impl AudioState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn resolve_stream(&self, stream: i32) -> usize {
        if (0..AUDIO_STREAM_COUNT as i32).contains(&stream) {
            stream as usize
        } else {
            STREAM_MUSIC as usize
        }
    }

    fn require_stream(&self, stream: i32, method: &str) -> Result<usize> {
        if (0..AUDIO_STREAM_COUNT as i32).contains(&stream) {
            Ok(stream as usize)
        } else {
            Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("{method}: unknown stream type {stream}"),
            ))
        }
    }

    fn require_direction(direction: i32, method: &str) -> Result<()> {
        if matches!(
            direction,
            ADJUST_SAME
                | ADJUST_RAISE
                | ADJUST_LOWER
                | ADJUST_MUTE
                | ADJUST_UNMUTE
                | ADJUST_TOGGLE_MUTE
        ) {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("{method}: invalid direction {direction}"),
            ))
        }
    }

    /// Current stream volume index (`IAudioService.getStreamVolume`).
    pub fn stream_volume(&self, stream: i32) -> Result<i32> {
        let idx = self.require_stream(stream, "getStreamVolume")?;
        Ok(self.stream_volumes[idx])
    }

    /// Minimum stream volume index.
    pub fn stream_min_volume(&self, stream: i32) -> Result<i32> {
        let idx = self.require_stream(stream, "getStreamMinVolume")?;
        Ok(self.stream_min_volumes[idx])
    }

    /// Maximum stream volume index.
    pub fn stream_max_volume(&self, stream: i32) -> Result<i32> {
        let idx = self.require_stream(stream, "getStreamMaxVolume")?;
        Ok(self.stream_max_volumes[idx])
    }

    /// Whether a stream is muted.
    pub fn stream_muted(&self, stream: i32) -> Result<bool> {
        let idx = self.require_stream(stream, "isStreamMute")?;
        Ok(self.stream_mutes[idx])
    }

    /// Master mute state.
    #[must_use]
    pub fn master_muted(&self) -> bool {
        self.master_mute
    }

    /// Set master mute.
    pub fn set_master_muted(&mut self, muted: bool) {
        self.master_mute = muted;
    }

    /// Current audio mode.
    #[must_use]
    pub fn mode(&self) -> i32 {
        self.mode
    }

    /// Set the current audio mode after validation and permission checks.
    pub fn set_mode_value(&mut self, mode: i32) {
        self.mode = if mode == MODE_CURRENT { self.mode } else { mode };
    }

    /// Per-uid playback capture policy (`ALLOW_CAPTURE_BY_ALL` by default).
    #[must_use]
    pub fn capture_policy(&self, uid: u32) -> i32 {
        self.capture_policies
            .get(&uid)
            .copied()
            .unwrap_or(ALLOW_CAPTURE_BY_ALL)
    }

    /// Validate and store a per-uid playback capture policy.
    pub fn set_capture_policy(&mut self, uid: u32, policy: i32) -> Result<()> {
        match policy {
            ALLOW_CAPTURE_BY_ALL | ALLOW_CAPTURE_BY_SYSTEM | ALLOW_CAPTURE_BY_NONE => {}
            _ => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "Unknown allow playback capture policy".to_string(),
                ))
            }
        }
        if policy == ALLOW_CAPTURE_BY_ALL {
            self.capture_policies.remove(&uid);
        } else {
            self.capture_policies.insert(uid, policy);
        }
        Ok(())
    }

    /// Set one stream's volume index, clamped to its range, and queue the
    /// `VOLUME_CHANGED_ACTION` broadcast when the value changed.
    pub fn set_stream_volume(&mut self, stream: i32, index: i32) -> Result<i32> {
        let idx = self.require_stream(stream, "setStreamVolume")?;
        let prev = self.stream_volumes[idx];
        let next = index.clamp(self.stream_min_volumes[idx], self.stream_max_volumes[idx]);
        self.stream_volumes[idx] = next;
        if next != prev {
            self.pending_broadcasts
                .push(volume_changed_intent(idx as i32, next, prev));
        }
        Ok(next)
    }

    /// Apply one volume direction to a stream (`ADJUST_*`), clamping to the
    /// stream's range and queueing the matching broadcast when volume changed.
    pub fn adjust_stream_volume(&mut self, stream: i32, direction: i32) -> Result<i32> {
        let idx = self.require_stream(stream, "adjustStreamVolume")?;
        Self::require_direction(direction, "adjustStreamVolume")?;
        self.adjust_stream_index(idx, direction);
        Ok(self.stream_volumes[idx])
    }

    fn adjust_stream_index(&mut self, idx: usize, direction: i32) {
        match direction {
            ADJUST_RAISE | ADJUST_LOWER => {
                if direction == ADJUST_RAISE && self.stream_mutes[idx] {
                    self.stream_mutes[idx] = false;
                    self.pending_broadcasts
                        .push(stream_mute_changed_intent(idx as i32, false));
                }
                let prev = self.stream_volumes[idx];
                let delta = if direction == ADJUST_RAISE { 1 } else { -1 };
                let next = (prev + delta)
                    .clamp(self.stream_min_volumes[idx], self.stream_max_volumes[idx]);
                self.stream_volumes[idx] = next;
                if next != prev {
                    self.pending_broadcasts
                        .push(volume_changed_intent(idx as i32, next, prev));
                }
            }
            ADJUST_MUTE | ADJUST_UNMUTE | ADJUST_TOGGLE_MUTE => {
                let next = match direction {
                    ADJUST_MUTE => true,
                    ADJUST_UNMUTE => false,
                    _ => !self.stream_mutes[idx],
                };
                if next != self.stream_mutes[idx] {
                    self.stream_mutes[idx] = next;
                    self.pending_broadcasts
                        .push(stream_mute_changed_intent(idx as i32, next));
                }
            }
            _ => {}
        }
    }

    /// Dispatch a hardware volume-key event against the shared audio state.
    ///
    /// Mirrors `MediaSessionService.dispatchVolumeKeyEventLocked`: volume
    /// up/down step once on `ACTION_DOWN` and do nothing on `ACTION_UP`; mute
    /// toggles on a non-repeating `ACTION_DOWN`.
    pub fn dispatch_volume_key(
        &mut self,
        key_code: i32,
        action: i32,
        repeat_count: i32,
        suggested_stream: i32,
        music_only: bool,
    ) {
        let down = action == 0;
        let up = action == 1;
        if !down && !up {
            return;
        }
        let idx = self.resolve_stream(suggested_stream);
        match key_code {
            24 | 25 => {
                if up || (music_only && !self.is_music_active()) {
                    return;
                }
                let direction = if key_code == 24 {
                    ADJUST_RAISE
                } else {
                    ADJUST_LOWER
                };
                self.adjust_stream_index(idx, direction);
            }
            164 => {
                if down && repeat_count == 0 && !(music_only && !self.is_music_active()) {
                    self.adjust_stream_index(idx, ADJUST_TOGGLE_MUTE);
                }
            }
            _ => {}
        }
    }

    /// `AudioService.isMusicActive`: true only while `media.playback` reports a
    /// playing track.
    #[must_use]
    pub fn is_music_active(&self) -> bool {
        self.music_active
    }

    /// Record whether an audio track plays now.
    pub fn set_music_active(&mut self, active: bool) {
        self.music_active = active;
    }

    /// Volume index of every stream.
    #[must_use]
    pub fn stream_volumes(&self) -> [i32; AUDIO_STREAM_COUNT] {
        self.stream_volumes
    }

    fn resolve_volume_stream(&self, suggested_stream: i32) -> i32 {
        if (0..AUDIO_STREAM_COUNT as i32).contains(&suggested_stream) {
            suggested_stream
        } else {
            STREAM_MUSIC
        }
    }

    /// Apply a suggested-stream direction from `dispatchAdjustVolume` or the
    /// volume-key path, naming the resolved stream for diagnostics.
    pub fn adjust_suggested_stream_volume(
        &mut self,
        suggested_stream: i32,
        direction: i32,
    ) -> Result<i32> {
        Self::require_direction(direction, "adjustSuggestedStreamVolume")?;
        let resolved = self.resolve_volume_stream(suggested_stream);
        self.adjust_stream_volume(resolved, direction)
    }

    /// Take queued system broadcasts for delivery after the transaction.
    pub(crate) fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        std::mem::take(&mut self.pending_broadcasts)
    }

    /// Add or remove one dispatcher registration and its strong reference.
    ///
    /// A null binder follows `AudioService.java`: the recording, playback and
    /// communication-device methods ignore it, the other two throw. Removing an
    /// unknown binder does nothing. The reference is shared by all families and
    /// by tracked players, so it is released only after the last of them.
    fn update_dispatcher(
        &mut self,
        family: AudioDispatcherFamily,
        register: bool,
        method: &str,
        args: &[Value],
        privileged: bool,
    ) -> Result<()> {
        let binder = match args.first() {
            Some(Value::Binder(binder)) => binder.filter(|id| !id.is_null()),
            _ => return Err(audio_bad_request(method, "expected a dispatcher binder".into())),
        };
        let Some(binder) = binder else {
            return match family {
                AudioDispatcherFamily::Recording
                | AudioDispatcherFamily::Playback
                | AudioDispatcherFamily::CommunicationDevice => Ok(()),
                AudioDispatcherFamily::AudioServerState | AudioDispatcherFamily::Mode => {
                    Err(audio_bad_request(method, "dispatcher binder is null".into()))
                }
            };
        };
        if !register {
            self.dispatchers
                .retain(|d| d.family != family || d.binder != binder);
            self.release_unused(binder);
            return Ok(());
        }
        if !self
            .dispatchers
            .iter()
            .any(|d| d.family == family && d.binder == binder)
        {
            self.dispatchers.push(AudioDispatcher {
                family,
                binder,
                owner_pid: raydo_parcel::calling_pid(),
                privileged,
            });
        }
        self.refs.hold(binder);
        Ok(())
    }

    /// `PlaybackActivityMonitor.dispatchPlaybackChange`: only a privileged
    /// callback holds an `IPlayer`, so only it must flush after a release.
    fn dispatch_playback_change(&mut self, released: bool) {
        for dispatcher in &self.dispatchers {
            if dispatcher.family != AudioDispatcherFamily::Playback {
                continue;
            }
            let configs = self.players.configurations(dispatcher.privileged);
            let flush = released && dispatcher.privileged;
            if let Ok(data) = playback_config_change(&configs, flush) {
                self.pending_deliveries.push(PendingDelivery {
                    target: dispatcher.binder,
                    interface: PLAYBACK_CONFIG_DISPATCHER.into(),
                    code: 1,
                    method: "dispatchPlaybackConfigChange".into(),
                    data,
                });
            }
        }
    }

    fn release_unused(&mut self, binder: raydo_parcel::BinderId) {
        if !self.dispatchers.iter().any(|d| d.binder == binder)
            && !self.players.binder_in_use(binder)
        {
            self.refs.release(binder);
        }
    }

    /// Take back references that a player release dropped although a dispatcher
    /// still uses the same binder (`PlayerTracker` only knows its players).
    fn rehold_dispatchers(&mut self) {
        for dispatcher in &self.dispatchers {
            self.refs.hold(dispatcher.binder);
        }
    }
}

/// `IAudioService` handler.
pub struct AudioService {
    state: Arc<Mutex<AudioState>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl AudioService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<AudioState>>) -> Self {
        Self {
            state,
            permissions: None,
        }
    }

    /// Wrap shared state with the session's runtime permission table.
    #[must_use]
    pub fn with_permissions(
        state: Arc<Mutex<AudioState>>,
        permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    ) -> Self {
        Self { state, permissions }
    }

    fn has_permission(&self, uid: u32, permission: &str) -> bool {
        if let Some(store) = &self.permissions {
            let guard = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return guard.check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED;
        }
        let app_id = uid % 100_000;
        app_id == 0 || app_id == crate::permissions::SYSTEM_UID
    }
}

fn update_audio_dispatcher(
    state: &mut AudioState,
    method_name: &str,
    args: &[Value],
    family: AudioDispatcherFamily,
    privileged: bool,
) -> Result<Vec<Value>> {
    let register = method_name.starts_with("register");
    state
        .update_dispatcher(family, register, method_name, args, privileged)
        .map(|()| Vec::new())
}

impl ServiceObject for AudioService {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        is_audio_player_method(interface, method)
    }

    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        self.state.lock().unwrap().drain_broadcasts()
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_SERVICE_DESCRIPTOR {
            return Ok(false);
        }
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        let handled =
            handle_audio_player_raw(&mut state.players, &mut state.refs, code, data, reply)?;
        state.rehold_dispatchers();
        if let PlayerCall::Changed { released } = handled {
            state.dispatch_playback_change(released);
        }
        Ok(handled != PlayerCall::NotHandled)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.state.lock().unwrap().pending_deliveries)
    }

    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state.lock().unwrap().refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        self.state.lock().unwrap().refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<raydo_parcel::BinderId> {
        let mut state = self.state.lock().unwrap();
        state.dispatchers.clear();
        // The host releases the returned set, so the ledger must not report
        // the same releases again after a later call.
        state.refs.release_all();
        state.refs.drain_released()
    }

    fn process_died(&mut self, pid: i32) -> Vec<raydo_parcel::BinderId> {
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        let released = state.players.release_for_pid(pid, &mut state.refs);
        if pid > 0 {
            let (dead, live) = std::mem::take(&mut state.dispatchers)
                .into_iter()
                .partition::<Vec<_>, _>(|d| d.owner_pid == pid);
            state.dispatchers = live;
            for dispatcher in dead {
                state.release_unused(dispatcher.binder);
            }
        }
        if released {
            state.dispatch_playback_change(true);
        }
        // The host applies only the returned releases here, so a reference that
        // was dropped and taken back must not be reported at all.
        state.rehold_dispatchers();
        let retained = state.refs.drain_retained();
        let mut released = state.refs.drain_released();
        released.retain(|id| !retained.contains(id));
        released
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != AUDIO_SERVICE_DESCRIPTOR {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        let reply = match method.name.as_str() {
            "registerRecordingCallback" | "unregisterRecordingCallback" => {
                update_audio_dispatcher(
                    state,
                    &method.name,
                    args,
                    AudioDispatcherFamily::Recording,
                    false,
                )?
            }
            "registerPlaybackCallback" | "unregisterPlaybackCallback" => {
                update_audio_dispatcher(
                    state,
                    &method.name,
                    args,
                    AudioDispatcherFamily::Playback,
                    self.has_permission(
                        raydo_parcel::calling_uid(),
                        "android.permission.MODIFY_AUDIO_ROUTING",
                    ),
                )?
            }
            "registerAudioServerStateDispatcher" | "unregisterAudioServerStateDispatcher" => {
                update_audio_dispatcher(
                    state,
                    &method.name,
                    args,
                    AudioDispatcherFamily::AudioServerState,
                    false,
                )?
            }
            "registerCommunicationDeviceDispatcher" | "unregisterCommunicationDeviceDispatcher" => {
                update_audio_dispatcher(
                    state,
                    &method.name,
                    args,
                    AudioDispatcherFamily::CommunicationDevice,
                    false,
                )?
            }
            "registerModeDispatcher" | "unregisterModeDispatcher" => {
                update_audio_dispatcher(
                    state,
                    &method.name,
                    args,
                    AudioDispatcherFamily::Mode,
                    false,
                )?
            }
            "areNavigationRepeatSoundEffectsEnabled" => vec![Value::Bool(false)],
            "playSoundEffect" => {
                let effect = args.first().and_then(Value::as_int).unwrap_or(0);
                let user = args.get(1).and_then(Value::as_int).unwrap_or(0);
                state.effects.push((effect, user));
                Vec::new()
            }
            "playSoundEffectVolume" => Vec::new(),
            "isMasterMute" => vec![Value::Bool(state.master_muted())],
            "setMasterMute" => {
                let muted = args.first().and_then(Value::as_bool).unwrap_or(false);
                state.set_master_muted(muted);
                Vec::new()
            }
            "isStreamMute" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                vec![Value::Bool(state.stream_muted(stream)?)]
            }
            "isMusicActive" => vec![Value::Bool(state.is_music_active())],
            "isVolumeFixed" => vec![Value::Bool(false)],
            "getMode" => vec![Value::Int(state.mode())],
            "setMode" => {
                let mode = args.first().and_then(Value::as_int).unwrap_or(0);
                let has_callback = args.get(1).and_then(Value::as_binder).is_some();
                if has_callback && self.has_permission(
                    raydo_parcel::calling_uid(),
                    "android.permission.MODIFY_AUDIO_SETTINGS",
                ) && (MODE_CURRENT..AUDIO_MODE_COUNT).contains(&mode) {
                    let resolved = if mode == MODE_CURRENT {
                        state.mode()
                    } else {
                        mode
                    };
                    let needs_phone_state = matches!(
                        resolved,
                        MODE_IN_CALL | MODE_CALL_REDIRECT | MODE_COMMUNICATION_REDIRECT
                    );
                    let call_screening = resolved == MODE_CALL_SCREENING;
                    if !call_screening
                        && (!needs_phone_state
                            || self.has_permission(
                                raydo_parcel::calling_uid(),
                                "android.permission.MODIFY_PHONE_STATE",
                            ))
                    {
                        state.set_mode_value(resolved);
                    }
                }
                Vec::new()
            }
            "getStreamMinVolume" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                vec![Value::Int(state.stream_min_volume(stream)?)]
            }
            "getStreamMaxVolume" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                vec![Value::Int(state.stream_max_volume(stream)?)]
            }
            "getStreamVolume" | "getLastAudibleStreamVolume" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                vec![Value::Int(state.stream_volume(stream)?)]
            }
            "setStreamVolume" | "setStreamVolumeWithAttribution" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                let index = args.get(1).and_then(Value::as_int).unwrap_or(0);
                state.set_stream_volume(stream, index)?;
                Vec::new()
            }
            "adjustStreamVolume" | "adjustStreamVolumeWithAttribution" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                let direction = args.get(1).and_then(Value::as_int).unwrap_or(0);
                state.adjust_stream_volume(stream, direction)?;
                Vec::new()
            }
            "setAllowedCapturePolicy" => {
                let policy = args.first().and_then(Value::as_int).unwrap_or(0);
                state.set_capture_policy(raydo_parcel::calling_uid(), policy)?;
                audio_status_ok()
            }
            "getAllowedCapturePolicy" => {
                vec![Value::Int(
                    state.capture_policy(raydo_parcel::calling_uid()),
                )]
            }
            // The built-in speaker route without Bluetooth is the only one a
            // Session has, so the observer is never called.
            "isBluetoothA2dpOn" => vec![Value::Bool(false)],
            "startWatchingRoutes" => vec![Value::TypedObject(Parcelable::ordered(
                "android.media.AudioRoutesInfo",
                vec![Value::Str(None), Value::Int(0)],
            ))],
            "abandonAudioFocus" => vec![Value::Int(1)],
            "getActivePlaybackConfigurations" => {
                let privileged = self.has_permission(
                    raydo_parcel::calling_uid(),
                    "android.permission.MODIFY_AUDIO_ROUTING",
                );
                let items = state
                    .players
                    .configurations(privileged)
                    .into_iter()
                    .map(Value::Parcelable)
                    .collect();
                vec![Value::List(Some(items))]
            }
            "getActiveRecordingConfigurations" => vec![Value::List(Some(Vec::new()))],
            "getDevicesForAttributes" => {
                let uid = raydo_parcel::calling_uid();
                if !self.has_permission(uid, "android.permission.MODIFY_AUDIO_ROUTING")
                    && !self.has_permission(uid, "android.permission.QUERY_AUDIO_STATE")
                {
                    return Err(ServiceError::Android {
                        code: crate::exception::EX_SECURITY,
                        message: "Missing MODIFY_AUDIO_ROUTING or QUERY_AUDIO_STATE permissions"
                            .into(),
                    });
                }
                require_audio_attributes(args)?;
                vec![Value::List(Some(Vec::new()))]
            }
            "getDevicesForAttributesUnprotected" => {
                require_audio_attributes(args)?;
                vec![Value::List(Some(Vec::new()))]
            }
            "getRingerModeExternal" => vec![Value::Int(2)],
            "isMicrophoneMuted" => vec![Value::Bool(false)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// graphics stats
// ---------------------------------------------------------------------------

/// `IGraphicsStats` state.
#[derive(Debug, Default)]
pub struct GraphicsStatsState {
    /// Processes that requested a stats buffer.
    pub requests: Vec<String>,
}

impl GraphicsStatsState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IGraphicsStats` handler.
pub struct GraphicsStatsService {
    state: Arc<Mutex<GraphicsStatsState>>,
}

impl GraphicsStatsService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<GraphicsStatsState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for GraphicsStatsService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.view.IGraphicsStats" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "requestBufferForProcess" => {
                let process = args.first().and_then(Value::as_str).unwrap_or_default();
                self.state
                    .lock()
                    .unwrap()
                    .requests
                    .push(process.to_string());
                // The real service hands out an ashmem region of `sizeof(ProfileData)`
                // (hwui's `ProfileDataContainer::switchStorageToAshmem` rejects
                // anything smaller: "Ashmem region is too small! Received 0,
                // required 584"). One page covers it.
                let fd = ParcelFd::memfd_sized("raydo-gfxstats", 4096).ok();
                vec![Value::TypedObject(Parcelable::ordered(
                    "android.os.ParcelFileDescriptor",
                    vec![Value::Int(0), Value::RawFd(fd.map(RawFdValue))],
                ))]
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// network management
// ---------------------------------------------------------------------------

/// `INetworkManagementService` state.
#[derive(Debug, Default)]
pub struct NetState {
    /// Recorded (uid, policy) pairs.
    pub cleartext_policies: Vec<(i32, i32)>,
}

impl NetState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `INetworkManagementService` handler.
pub struct NetService {
    state: Arc<Mutex<NetState>>,
}

impl NetService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<NetState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for NetService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.os.INetworkManagementService" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "setUidCleartextNetworkPolicy" => {
                let uid = args.first().and_then(Value::as_int).unwrap_or(0);
                let policy = args.get(1).and_then(Value::as_int).unwrap_or(0);
                self.state
                    .lock()
                    .unwrap()
                    .cleartext_policies
                    .push((uid, policy));
                Vec::new()
            }
            "isBandwidthControlEnabled" => vec![Value::Bool(false)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// A Session has no metered-data or background policy, so a listener never has
/// a change to hear about.
pub struct NetworkPolicyService;

const RESTRICT_BACKGROUND_STATUS_DISABLED: i32 = 1;

impl ServiceObject for NetworkPolicyService {
    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        let reply = match (interface, method.name.as_str()) {
            ("android.net.INetworkPolicyManager", "registerListener" | "unregisterListener") => {
                Vec::new()
            }
            (
                "android.net.INetworkPolicyManager",
                "getRestrictBackground"
                | "isUidNetworkingBlocked"
                | "isUidRestrictedOnMeteredNetworks",
            ) => vec![Value::Bool(false)],
            (
                "android.net.INetworkPolicyManager",
                "getRestrictBackgroundByCaller" | "getRestrictBackgroundStatus",
            ) => vec![Value::Int(RESTRICT_BACKGROUND_STATUS_DISABLED)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// Counts the traffic of the Session's network namespace, which the calling
/// process shares. The kernel gives no count per app, so a query for one uid
/// answers `TrafficStats.UNSUPPORTED`.
pub struct NetworkStatsService;

const TRAFFIC_UNSUPPORTED: i64 = -1;

/// `/proc/<pid>/net/dev` columns, in the order of `TrafficStats.TYPE_*`.
const TRAFFIC_COLUMNS: [usize; 4] = [0, 1, 8, 9];

fn interface_traffic(table: &str, kind: i32, wanted: impl Fn(&str) -> bool) -> i64 {
    let Some(column) = usize::try_from(kind).ok().and_then(|kind| TRAFFIC_COLUMNS.get(kind)) else {
        return TRAFFIC_UNSUPPORTED;
    };
    table
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| wanted(name.trim()))
        .filter_map(|(_, counts)| counts.split_whitespace().nth(*column)?.parse::<i64>().ok())
        .sum()
}

impl ServiceObject for NetworkStatsService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        let traffic = |kind: Option<&Value>, wanted: &dyn Fn(&str) -> bool| {
            let kind = kind.and_then(Value::as_int).unwrap_or(-1);
            let path = format!("/proc/{}/net/dev", raydo_parcel::calling_pid());
            std::fs::read_to_string(path)
                .map_or(TRAFFIC_UNSUPPORTED, |table| interface_traffic(&table, kind, wanted))
        };
        let reply = match (interface, method.name.as_str()) {
            ("android.net.INetworkStatsService", "getTotalStats") => {
                vec![Value::Long(traffic(args.first(), &|name| name != "lo"))]
            }
            ("android.net.INetworkStatsService", "getIfaceStats") => {
                let iface = args.first().and_then(Value::as_str).unwrap_or_default();
                vec![Value::Long(traffic(args.get(1), &|name| name == iface))]
            }
            ("android.net.INetworkStatsService", "getUidStats") => {
                vec![Value::Long(TRAFFIC_UNSUPPORTED)]
            }
            ("android.net.INetworkStatsService", "getMobileIfaces") => {
                vec![Value::StringArray(Some(Vec::new()))]
            }
            (
                "android.net.INetworkStatsService",
                "incrementOperationCount" | "forceUpdate",
            ) => Vec::new(),
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

#[cfg(test)]
#[test]
fn interface_traffic_reads_the_kernel_table() {
    let table = "Inter-|   Receive  |  Transmit\n \
                 face |bytes packets errs|bytes packets\n    \
                 lo: 10 1 0 0 0 0 0 0 10 1 0 0 0 0 0 0\n  \
                 eth0: 500 5 0 0 0 0 0 0 300 3 0 0 0 0 0 0\n";
    let read = |kind| interface_traffic(table, kind, |name| name != "lo");
    assert_eq!([0, 1, 2, 3, 4].map(read), [500, 5, 300, 3, TRAFFIC_UNSUPPORTED]);
}

// ---------------------------------------------------------------------------
// game / virtual device / content capture / voice
// ---------------------------------------------------------------------------

/// `IGameManagerService` state.
#[derive(Debug, Default)]
pub struct GameState;

impl GameState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// `IGameManagerService` handler.
pub struct GameService {
    _state: Arc<Mutex<GameState>>,
}

impl GameService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<GameState>>) -> Self {
        Self { _state: state }
    }
}

impl ServiceObject for GameService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.app.IGameManagerService" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "isAngleEnabled" => vec![Value::Bool(false)],
            // One-way notification from `ActivityThread.setupGraphicsSupport`:
            // the process finished its graphics bootstrap. Raydo has no game
            // mode / ANGLE policy to update, so recording the notification and
            // returning nothing is the service's real answer (the framework
            // discards the reply).
            "notifyGraphicsEnvironmentSetup" => Vec::new(),
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// `IVirtualDeviceManager` state.
#[derive(Debug, Default)]
pub struct VirtualDeviceState;

impl VirtualDeviceState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// `IVirtualDeviceManager` handler.
pub struct VirtualDeviceService {
    _state: Arc<Mutex<VirtualDeviceState>>,
}

impl VirtualDeviceService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<VirtualDeviceState>>) -> Self {
        Self { _state: state }
    }
}

impl ServiceObject for VirtualDeviceService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.companion.virtual.IVirtualDeviceManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "getDeviceIdForDisplayId" => vec![Value::Int(0)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// `IMediaRouterService` of a device whose only output is the built-in speaker.
///
/// `MediaRouter` builds the speaker route in the app from `IAudioService`. The
/// service only knows global routes of route providers, and there are none.
/// AOSP gives the global state only to a client that holds the signature
/// permission `CONFIGURE_WIFI_DISPLAY`, so an app reads null. An app can make a
/// discovery request or select its own route, and neither has an effect outside
/// its process (`MediaRouterService.setSelectedRouteLocked`, not trusted).
/// `MediaRouter2` and the volume of a global route are refused.
pub struct MediaRouterService {
    pms: Arc<Mutex<crate::pms::PmsState>>,
    audio: Arc<Mutex<AudioState>>,
}

impl MediaRouterService {
    /// A router over the package table and the shared audio state.
    #[must_use]
    pub fn new(pms: Arc<Mutex<crate::pms::PmsState>>, audio: Arc<Mutex<AudioState>>) -> Self {
        Self { pms, audio }
    }
}

impl ServiceObject for MediaRouterService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        let reply = match method.name.as_str() {
            "registerClientAsUser" => {
                if args.first().and_then(Value::as_binder).is_none() {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "client must not be null".into(),
                    });
                }
                let package = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if !crate::extras::caller_owns_package(Some(&self.pms), package) {
                    return Err(ServiceError::Android {
                        code: crate::exception::EX_SECURITY,
                        message: "packageName must match the calling uid".into(),
                    });
                }
                Vec::new()
            }
            "unregisterClient" | "setDiscoveryRequest" | "setSelectedRoute" => Vec::new(),
            "verifyPackageExists" => {
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let pms = self
                    .pms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let exists = pms
                    .packages
                    .iter()
                    .any(|installed| installed.app.package_name == package)
                    || pms.uid_packages.iter().any(|(_, name)| name == package);
                vec![Value::Bool(exists)]
            }
            "registerRouter2" => {
                if args.first().and_then(Value::as_binder).is_none() {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "router must not be null".into(),
                    });
                }
                let package = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if !crate::extras::caller_owns_package(Some(&self.pms), package) {
                    return Err(ServiceError::Android {
                        code: crate::exception::EX_SECURITY,
                        message: "packageName must match the calling uid".into(),
                    });
                }
                Vec::new()
            }
            "unregisterRouter2"
            | "setDiscoveryRequestWithRouter2"
            | "setRouteListingPreference"
            | "updateScanningStateWithRouter2" => Vec::new(),
            "getRemoteSessions" => vec![Value::List(Some(Vec::new()))],
            "getState" => vec![Value::TypedObject(Parcelable::Null)],
            "isPlaybackActive" => vec![Value::Bool(
                self.audio
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .players
                    .uid_is_playing(raydo_parcel::calling_uid()),
            )],
            "getSystemRoutes" => {
                let audio = self
                    .audio
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let volume_max = audio.stream_max_volume(STREAM_MUSIC).unwrap_or(0);
                let volume = audio.stream_volume(STREAM_MUSIC).unwrap_or(0);
                vec![Value::List(Some(vec![Value::Parcelable(
                    default_speaker_route(volume_max, volume),
                )]))]
            }
            "getSystemSessionInfo" | "getSystemSessionInfoForPackage" => {
                let package = if method.name == "getSystemSessionInfoForPackage" {
                    args.last().and_then(Value::as_str)
                } else {
                    Some("")
                };
                let Some(package) = package else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "packageName must not be null".into(),
                    });
                };
                let audio = self
                    .audio
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let volume_max = audio.stream_max_volume(STREAM_MUSIC).unwrap_or(0);
                let volume = audio.stream_volume(STREAM_MUSIC).unwrap_or(0);
                vec![Value::TypedObject(system_routing_session(
                    package,
                    volume_max,
                    volume,
                ))]
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

fn system_routing_session(package: &str, volume_max: i32, volume: i32) -> Parcelable {
    Parcelable::ordered(
        "android.media.RoutingSessionInfo",
        vec![
            Value::Str(Some("SYSTEM_SESSION".into())),
            Value::Str(Some("Phone".into())),
            Value::Str(None),
            Value::Str(Some(package.into())),
            Value::Str(None),
            Value::StringList(Some(vec![Some("DEFAULT_ROUTE".into())])),
            Value::StringList(Some(vec![Some("DEFAULT_ROUTE".into())])),
            Value::StringList(Some(Vec::new())),
            Value::StringList(Some(Vec::new())),
            Value::Int(1),
            Value::Int(volume_max),
            Value::Int(volume),
            Value::Bundle(None),
            Value::Bool(true),
        ],
    )
}

fn default_speaker_route(volume_max: i32, volume: i32) -> Parcelable {
    Parcelable::ordered(
        "android.media.MediaRoute2Info",
        vec![
            Value::Str(Some("DEFAULT_ROUTE".into())),
            Value::Str(Some("Phone".into())),
            Value::StringList(Some(vec![
                Some("android.media.route.feature.LIVE_AUDIO".into()),
                Some("android.media.route.feature.LIVE_VIDEO".into()),
                Some("android.media.route.feature.LOCAL_PLAYBACK".into()),
            ])),
            Value::Int(2),
            Value::Bool(true),
            Value::NamedParcelable(Parcelable::Null),
            Value::Str(None),
            Value::Int(2),
            Value::Str(None),
            Value::Str(None),
            Value::Int(1),
            Value::Int(volume_max),
            Value::Int(volume),
            Value::Str(None),
            Value::StringArray(Some(Vec::new())),
            Value::Bundle(None),
            Value::Str(Some(
                "com.android.server.media/.SystemMediaRoute2Provider".into(),
            )),
            Value::Bool(false),
            Value::StringArray(Some(Vec::new())),
        ],
    )
}

/// `IContentCaptureManager` state.
#[derive(Debug, Default)]
pub struct ContentCaptureState {
    /// Registered callbacks.
    pub callbacks: Vec<u64>,
}

impl ContentCaptureState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IContentCaptureManager` handler.
pub struct ContentCaptureService {
    state: Arc<Mutex<ContentCaptureState>>,
}

impl ContentCaptureService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<ContentCaptureState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for ContentCaptureService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.view.contentcapture.IContentCaptureManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "registerContentCaptureOptionsCallback" => {
                if let Some(cb) = args.get(1).and_then(Value::as_binder) {
                    self.state.lock().unwrap().callbacks.push(cb.0);
                }
                Vec::new()
            }
            "isContentCaptureFeatureEnabled" => vec![Value::Bool(false)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// `IVoiceInteractionManagerService` state.
#[derive(Debug, Default)]
pub struct VoiceState {
    /// Recorded activity events.
    pub events: Vec<(u64, i32)>,
}

impl VoiceState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IVoiceInteractionManagerService` handler.
pub struct VoiceService {
    state: Arc<Mutex<VoiceState>>,
}

impl VoiceService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<VoiceState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for VoiceService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.app.IVoiceInteractionManagerService" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "notifyActivityEventChanged" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let event = args.get(1).and_then(Value::as_int).unwrap_or(0);
                self.state.lock().unwrap().events.push((token, event));
                Vec::new()
            }
            "isSessionRunning" => vec![Value::Bool(false)],
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// `IAndroidFuture` state (Raydo never blocks on a future).
#[derive(Debug, Default)]
pub struct FutureState {
    /// Completed futures.
    pub completed: Vec<u64>,
}

impl FutureState {
    /// New state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IAndroidFuture` handler.
pub struct FutureService {
    state: Arc<Mutex<FutureState>>,
}

impl FutureService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<FutureState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for FutureService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.infra.IAndroidFuture" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let reply = match method.name.as_str() {
            "complete" => {
                let key = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(|p| p.field(0))
                    .and_then(Value::as_int)
                    .map(|v| v as u64)
                    .unwrap_or(0);
                self.state.lock().unwrap().completed.push(key);
                Vec::new()
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// Placeholder so the registry can keep the `IContentService` import stable.
pub type ContentServiceState = ();

// ---------------------------------------------------------------------------
// sensors (W26 -> MODSENS): the native `sensorservice`, now in `crate::sensors`
// ---------------------------------------------------------------------------
//
// `SystemSensorManager.nativeCreate` (libandroid_runtime) constructs
// `android::SensorManager`, which calls
// `defaultServiceManager()->getService(String16("sensorservice"))`; a **null**
// answer costs libbinder's `ServiceManagerShim::getService` retry loop
// (`native/libs/binder/IServiceManager.cpp:309`) 5000 ms per lookup and the
// framework makes two, which spent ~12 s of the launcher's resume budget (W25
// §3c). The node therefore always exists.
//
// The reply shapes, the sensor table and the event channel live in
// [`crate::sensors`] since the `sensors` service module fills the node with a
// scripted feed (ADR-0029). This module re-exports the names W26 pinned so the
// existing evidence tests keep compiling against one source of truth.
pub use crate::sensors::{
    SENSOR_CREATE_DIRECT_CONNECTION, SENSOR_CREATE_EVENT_CONNECTION,
    SENSOR_GET_DYNAMIC_SENSOR_LIST, SENSOR_GET_SENSOR_LIST, SENSOR_NOARG_INT,
    SENSOR_SERVER_DESCRIPTOR,
};

/// A convenience `Bundle` for evidence.
#[must_use]
pub fn empty_bundle() -> Bundle {
    Bundle::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_thread_for_unknown_package_is_none_when_registrations_exist() {
        let mut state = A11yState::new();
        state.set_app_thread(7);
        // Single-process session: the fallback thread answers any package.
        assert_eq!(state.app_thread_for("any.pkg"), Some(7));
        state.set_app_thread_for_package("com.primary", 7);
        state.set_app_thread_for_package("com.settings", 9);
        assert_eq!(state.app_thread_for("com.settings"), Some(9));
        assert_eq!(state.app_thread_for("com.unknown"), None);
    }

    fn a11y_with_client() -> (A11yState, Arc<Mutex<crate::provider::SettingsState>>) {
        let settings = Arc::new(Mutex::new(crate::provider::SettingsState::new()));
        let mut state = A11yState::new();
        state.settings = Some(Arc::clone(&settings));
        state.clients.push(0x55);
        (state, settings)
    }

    fn state_codes(deliveries: &[crate::host::PendingDelivery]) -> Vec<u32> {
        deliveries.iter().map(|d| d.code).collect()
    }

    #[test]
    fn introspection_flag_enables_accessibility_state_without_settings() {
        let settings = Arc::new(Mutex::new(crate::provider::SettingsState::new()));
        let mut state = A11yState::with_settings(Arc::clone(&settings));
        assert_eq!(state.flags(), 0);
        state.introspection = true;
        assert_eq!(state.flags(), 1);
        let bare = A11yState::new();
        assert_eq!(bare.flags(), 0);
    }

    #[test]
    fn touch_exploration_only_change_notifies_clients() {
        let (mut state, settings) = a11y_with_client();
        {
            let mut s = settings.lock().unwrap();
            s.put(crate::provider::Namespace::Secure, "accessibility_enabled", "0");
        }
        let _ = crate::a11y_bind::sync_enabled_services(&mut state);
        assert_eq!(state.notified_flags, 0);
        settings.lock().unwrap().put(
            crate::provider::Namespace::Secure,
            "touch_exploration_enabled",
            "1",
        );
        let out = crate::a11y_bind::sync_enabled_services(&mut state);
        // setState (code 1) + notifyServicesStateChanged (code 2).
        assert_eq!(state_codes(&out), vec![1, 2], "{out:?}");
        assert_eq!(state.notified_flags, 2);
    }

    #[test]
    fn control_path_enable_and_disable_notify_clients() {
        let (mut state, _settings) = a11y_with_client();
        state.enable_services(&["p/.S".to_string()]).unwrap();
        let out = crate::a11y_bind::sync_enabled_services(&mut state);
        assert!(state_codes(&out).contains(&1), "enable must notify: {out:?}");
        state.disable();
        let out = crate::a11y_bind::sync_enabled_services(&mut state);
        assert!(state_codes(&out).contains(&1), "disable must notify: {out:?}");
        assert_eq!(state.notified_flags, 0);
    }

    /// A11YPACE: a paced stroke's arrival instants are its own declared
    /// timeline — the first event at the stroke's start, every later one at its
    /// guest `eventTime` offset. `next_due` is what the peer's idle turn sleeps
    /// on, so this is the whole schedule contract.
    #[test]
    fn a_paced_gesture_is_due_on_its_declared_timeline() {
        let base = 1_000_000_000i64;
        let events = (0..4)
            .map(|i| {
                crate::input_channel::MotionEvent::touch(
                    i,
                    crate::input_channel::ACTION_MOVE,
                    base,
                    base + i as i64 * 16_000_000,
                    0.0,
                    0.0,
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let mut gesture = PacedGesture {
            sequence: 7,
            token: raydo_parcel::BinderId(0x10),
            client: 0x20,
            events,
            next: 0,
            started,
            base_ns: base,
        };
        assert_eq!(gesture.due(0), started, "the DOWN is due immediately");
        assert_eq!(
            gesture.due(3),
            started + std::time::Duration::from_millis(48),
            "the fourth sample is 3 x 16 ms into the stroke"
        );
        assert_eq!(gesture.next_due(), Some(started));
        gesture.next = 3;
        assert_eq!(
            gesture.next_due(),
            Some(started + std::time::Duration::from_millis(48))
        );
        gesture.next = 4;
        assert_eq!(gesture.next_due(), None, "nothing left to publish");
    }

    /// W16: the `IInputManager.getInputDevice` reply carries the image's native
    /// `KeyCharacterMap` payload (from the stock `Virtual.kcm`) and the field
    /// order matches the image's `InputDevice(Parcel)` (no `mDeviceBus` and no
    /// view-behaviour boolean; see the spec comment). A reply
    /// that is one word off makes the Java reader shift every later field, which
    /// is how W13's synthetic device ended up with `mSources == 2`.
    #[test]
    fn the_virtual_keyboard_input_device_matches_the_image_field_order() {
        let device = InputService::input_device(-1);
        let mut parcel = raydo_parcel::Parcel::new();
        crate::parcelable::write_payload(&mut parcel, &device).expect("write InputDevice");
        let bytes = parcel.marshall();
        assert_eq!(bytes.len() % 4, 0);
        let mut p = Reader {
            bytes: &bytes,
            pos: 0,
        };

        // mKeyCharacterMap: FieldOp::Raw -> nativeReadFromParcel payload.
        assert_eq!(p.i32(), -1, "KCM deviceId is the virtual keyboard");
        assert_eq!(p.i32(), 1, "KCM hasMap");
        let load_file = p.cstring();
        assert!(
            load_file == "/system/usr/keychars/Virtual.kcm"
                || load_file == "/system/usr/keychars/Generic.kcm",
            "stock KCM file, got {load_file}"
        );
        assert_eq!(p.i32(), 4, "type FULL");
        assert_eq!(p.i32(), 0, "no overlay");
        let num_keys = p.i32();
        assert!(num_keys > 60, "parsed {num_keys} keys");
        for _ in 0..num_keys {
            let _key_code = p.i32();
            let _label = p.i32();
            let _number = p.i32();
            while p.i32() == 1 {
                let _ = (p.i32(), p.i32(), p.i32(), p.i32());
            }
        }
        assert_eq!((p.i32(), p.i32(), p.i32()), (0, 0, 0), "empty remap tables");

        // The InputDevice scalar fields, in Java `readFromParcel` order.
        assert_eq!(p.i32(), -1, "mId");
        assert_eq!(p.i32(), 1, "mGeneration");
        assert_eq!(p.i32(), 0, "mControllerNumber");
        assert_eq!(p.string16(), "Raydo Virtual Keyboard");
        assert_eq!(p.i32(), 0, "mVendorId");
        assert_eq!(p.i32(), 0, "mProductId");
        assert_eq!(p.string16(), "raydo-virtual-keyboard");
        assert_eq!(p.i32(), 0, "mIsExternal");
        assert_eq!(p.i32(), 0x101, "mSources = SOURCE_KEYBOARD");
        assert_eq!(p.i32(), 2, "mKeyboardType = ALPHABETIC");
        assert_eq!(p.i32(), -1, "mKeyboardLanguageTag null");
        assert_eq!(p.i32(), -1, "mKeyboardLayoutType null");
        for field in [
            "vibrator",
            "microphone",
            "buttonUnderPad",
            "sensor",
            "battery",
        ] {
            assert_eq!(p.i32(), 0, "mHas{field}");
        }
        assert_eq!(p.i32(), -1, "HostUsiVersion major");
        assert_eq!(p.i32(), -1, "HostUsiVersion minor");
        assert_eq!(p.i32(), -1, "mAssociatedDisplayId");
        assert_eq!(p.i32(), 0, "numRanges");
        assert!(
            p.pos == bytes.len(),
            "consumed {} of {}",
            p.pos,
            bytes.len()
        );
    }

    /// The native KCM payload has no wire length; the codec's `Raw` reader must
    /// walk it (deviceId, cstring, key records, remap tables) so a captured
    /// `InputDevice` reply decodes back to the same value (the replay oracle).
    #[test]
    fn the_input_device_reply_round_trips_through_the_codec() {
        let device = InputService::input_device(-1);
        let mut parcel = raydo_parcel::Parcel::new();
        crate::parcelable::write_payload(&mut parcel, &device).expect("write");
        parcel.set_data_position(0);
        let decoded = crate::parcelable::read_payload("android.view.InputDevice", &mut parcel)
            .expect("decode");
        assert_eq!(decoded, device, "InputDevice must round-trip byte for byte");
        parcel.enforce_no_data_avail().expect("no trailing bytes");
    }

    struct Reader<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl Reader<'_> {
        fn i32(&mut self) -> i32 {
            let v = i32::from_le_bytes(self.bytes[self.pos..self.pos + 4].try_into().unwrap());
            self.pos += 4;
            v
        }
        fn string16(&mut self) -> String {
            let len = self.i32();
            assert!(len >= 0, "non-null string");
            let start = self.pos;
            let utf16: Vec<u16> = (0..len as usize)
                .map(|i| {
                    u16::from_le_bytes(
                        self.bytes[start + i * 2..start + i * 2 + 2]
                            .try_into()
                            .unwrap(),
                    )
                })
                .collect();
            self.pos += (len as usize + 1) * 2;
            while self.pos % 4 != 0 {
                self.pos += 1;
            }
            String::from_utf16(&utf16).unwrap()
        }
        fn cstring(&mut self) -> &str {
            let start = self.pos;
            while self.bytes[self.pos] != 0 {
                self.pos += 1;
            }
            let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
            self.pos += 1;
            while self.pos % 4 != 0 {
                self.pos += 1;
            }
            s
        }
    }

    #[test]
    fn audio_service_readonly_queries_and_honest_focus_refusal() {
        let mut host = crate::host::ServiceHost::standard();
        let binder = host
            .check_service("audio")
            .expect("lookup succeeds")
            .expect("audio is registered");

        let audio_attrs = || {
            Value::TypedObject(Parcelable::ordered(
                "android.media.AudioAttributes",
                vec![
                    Value::Int(1),
                    Value::Int(2),
                    Value::Int(-1),
                    Value::Int(0),
                    Value::Int(0),
                    Value::StringArray(Some(vec![])),
                    Value::Cond {
                        present: false,
                        values: vec![],
                    },
                ],
            ))
        };

        let cases: &[(&str, u32, Vec<Value>, Value)] = &[
            ("getMode", 50, vec![], Value::Int(0)),
            ("isMusicActive", 161, vec![Value::Bool(false)], Value::Bool(false)),
            ("isVolumeFixed", 211, vec![], Value::Bool(false)),
            ("getStreamVolume", 21, vec![Value::Int(3)], Value::Int(10)),
            ("getStreamMinVolume", 22, vec![Value::Int(3)], Value::Int(0)),
            ("getStreamMaxVolume", 23, vec![Value::Int(3)], Value::Int(15)),
            ("isStreamMute", 17, vec![Value::Int(3)], Value::Bool(false)),
            (
                "abandonAudioFocus",
                71,
                vec![
                    Value::Binder(None),
                    Value::Str(Some("client-1".into())),
                    audio_attrs(),
                    Value::Str(Some("dev.raydo.test".into())),
                ],
                Value::Int(1),
            ),
        ];

        for (name, expected_code, args, expected_reply) in cases {
            let method = host
                .method("android.media.IAudioService", name)
                .unwrap_or_else(|| panic!("missing method {name}"))
                .clone();
            assert_eq!(method.code, *expected_code, "{name}");
            let mut data =
                crate::codec::build_request("android.media.IAudioService", &method, args)
                    .unwrap_or_else(|e| panic!("build_request {name}: {e}"));
            data.set_data_position(0);
            let mut reply = raydo_parcel::Parcel::new();
            host.transact(binder, method.code, &mut data, &mut reply, 0)
                .unwrap_or_else(|e| panic!("transact {name}: {e}"));
            reply.set_data_position(0);
            let decoded = crate::codec::parse_reply("android.media.IAudioService", &method, &mut reply)
                .unwrap_or_else(|e| panic!("parse_reply {name}: {e}"));
            assert_eq!(decoded, vec![expected_reply.clone()], "{name}");
        }

        let req_method = host
            .method("android.media.IAudioService", "requestAudioFocus")
            .expect("requestAudioFocus method")
            .clone();
        assert_eq!(req_method.code, 70);
        let mut data = crate::codec::build_request(
            "android.media.IAudioService",
            &req_method,
            &[
                audio_attrs(),
                Value::Int(1),
                Value::Binder(None),
                Value::Binder(None),
                Value::Str(Some("client-1".into())),
                Value::Str(Some("dev.raydo.test".into())),
                Value::Str(None),
                Value::Int(0),
                Value::Binder(None),
                Value::Int(34),
            ],
        )
        .expect("build_request requestAudioFocus");
        data.set_data_position(0);
        let mut reply = raydo_parcel::Parcel::new();
        let err = host
            .transact(binder, req_method.code, &mut data, &mut reply, 0)
            .expect_err("requestAudioFocus must fail honestly");
        assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
        assert!(matches!(
            err,
            ServiceError::UnsupportedAndroidApi { code: 70, .. }
        ));
    }

    #[test]
    fn input_manager_has_keys_and_key_location() {
        let mut host = crate::host::ServiceHost::standard();
        let binder = host.check_service("input").unwrap().unwrap();
        let method = host
            .method("android.hardware.input.IInputManager", "hasKeys")
            .expect("hasKeys method")
            .clone();
        let mut data = crate::codec::build_request(
            "android.hardware.input.IInputManager",
            &method,
            &[
                Value::Int(-2),
                Value::Int(-1),
                Value::IntArray(Some(vec![29, 9999])),
                Value::Int(2),
            ],
        )
        .unwrap();
        data.set_data_position(0);
        let mut reply = raydo_parcel::Parcel::new();
        host.transact(binder, method.code, &mut data, &mut reply, 0)
            .unwrap();
        reply.set_data_position(0);
        let decoded =
            crate::codec::parse_reply("android.hardware.input.IInputManager", &method, &mut reply)
                .unwrap();
        assert_eq!(decoded[0], Value::Bool(true));
        if let Value::BooleanArray(Some(flags)) = &decoded[1] {
            assert_eq!(flags.len(), 2);
            assert!(!flags[1]);
        } else {
            panic!("expected BooleanArray reply");
        }

        let loc_method = host
            .method(
                "android.hardware.input.IInputManager",
                "getKeyCodeForKeyLocation",
            )
            .expect("getKeyCodeForKeyLocation method")
            .clone();
        let mut loc_data = crate::codec::build_request(
            "android.hardware.input.IInputManager",
            &loc_method,
            &[Value::Int(-1), Value::Int(29)],
        )
        .unwrap();
        loc_data.set_data_position(0);
        let mut loc_reply = raydo_parcel::Parcel::new();
        host.transact(binder, loc_method.code, &mut loc_data, &mut loc_reply, 0)
            .unwrap();
        loc_reply.set_data_position(0);
        let loc_decoded = crate::codec::parse_reply(
            "android.hardware.input.IInputManager",
            &loc_method,
            &mut loc_reply,
        )
        .unwrap();
        assert_eq!(loc_decoded, vec![Value::Int(29)]);

        let mut bad_req = crate::codec::build_request(
            "android.hardware.input.IInputManager",
            &method,
            &[
                Value::Int(-2),
                Value::Int(-1),
                Value::IntArray(Some(vec![29])),
                Value::Int(i32::MAX),
            ],
        )
        .unwrap();
        bad_req.set_data_position(0);
        let mut bad_reply = raydo_parcel::Parcel::new();
        let err = host
            .transact(binder, method.code, &mut bad_req, &mut bad_reply, 0)
            .expect_err("oversized out_len must be refused");
        assert_eq!(err.code(), "SERVICE_ANDROID_EXCEPTION");
    }

    #[test]
    fn input_manager_enable_disable_device() {
        let mut host = crate::host::ServiceHost::standard();
        let binder = host.check_service("input").unwrap().unwrap();
        let is_enabled = host
            .method("android.hardware.input.IInputManager", "isInputDeviceEnabled")
            .unwrap()
            .clone();
        let disable = host
            .method("android.hardware.input.IInputManager", "disableInputDevice")
            .unwrap()
            .clone();
        let enable = host
            .method("android.hardware.input.IInputManager", "enableInputDevice")
            .unwrap()
            .clone();

        let call_is_enabled = |host: &mut crate::host::ServiceHost, id: i32| {
            let mut req = crate::codec::build_request(
                "android.hardware.input.IInputManager",
                &is_enabled,
                &[Value::Int(id)],
            )
            .unwrap();
            req.set_data_position(0);
            let mut rep = raydo_parcel::Parcel::new();
            host.transact(binder, is_enabled.code, &mut req, &mut rep, 0)
                .unwrap();
            rep.set_data_position(0);
            crate::codec::parse_reply("android.hardware.input.IInputManager", &is_enabled, &mut rep)
                .unwrap()
        };

        assert_eq!(call_is_enabled(&mut host, 0), vec![Value::Bool(true)]);
        assert_eq!(call_is_enabled(&mut host, 99), vec![Value::Bool(false)]);

        let mut req = crate::codec::build_request(
            "android.hardware.input.IInputManager",
            &disable,
            &[Value::Int(0)],
        )
        .unwrap();
        req.set_data_position(0);
        let mut rep = raydo_parcel::Parcel::new();
        host.transact(binder, disable.code, &mut req, &mut rep, 0)
            .unwrap();
        assert_eq!(call_is_enabled(&mut host, 0), vec![Value::Bool(false)]);

        let mut req = crate::codec::build_request(
            "android.hardware.input.IInputManager",
            &enable,
            &[Value::Int(0)],
        )
        .unwrap();
        req.set_data_position(0);
        let mut rep = raydo_parcel::Parcel::new();
        host.transact(binder, enable.code, &mut req, &mut rep, 0)
            .unwrap();
        assert_eq!(call_is_enabled(&mut host, 0), vec![Value::Bool(true)]);
    }
}

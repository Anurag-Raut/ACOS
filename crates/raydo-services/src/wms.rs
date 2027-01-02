//! `svc.wms`: the service side the app talks to for `IWindowManager` /
//! `IWindowSession` (BACKLOG T-29).
//!
//! The VM-independent window policy lives in `raydo-wm` (`crates/raydo-wm`); this
//! module is the **service-object** face of it:
//!
//! * [`WmsState`] owns one `raydo_wm::wms::WindowManager` plus the session the
//!   app's `IWindowSession` binder maps to, and exposes the typed operations
//!   (`open_session`, `add_to_display_as_user`, `relayout`, `finish_drawing`,
//!   `set_insets`, `update_requested_visible_types`, …).
//! * [`WmsService`] is the lazily-constructed [`ServiceObject`] the
//!   `IServiceManager` name `window` resolves to and the direct handler for the
//!   scalar `IWindowManager` methods (`useBLAST`, `hasNavigationBar`,
//!   `isInTouchMode`, `setInTouchMode`, `getCurrentAnimatorScale`).
//!
//! # Why the parcelables are written by `raydo-runtime`, not here
//!
//! `addToDisplayAsUser`/`relayout` carry `WindowManager$LayoutParams` in and
//! `ClientWindowFrames` / `MergedConfiguration` / `SurfaceControl` /
//! `InsetsState` / `InsetsSourceControl$Array` out. Their byte layouts are
//! already transcribed from the framework `writeToParcel` in
//! [`raydo_wm::codec`] (see `results/wm/parcelable_layouts.txt`); duplicating
//! them in the flat `FieldOp` engine here would be a second, weaker source of
//! truth (the engine cannot express inline nested payloads such as
//! `MergedConfiguration`'s three raw `Configuration`s). The Binder transport
//! therefore routes the two WMS descriptors to
//! `raydo_runtime::wms_java`, which decodes/encodes with those codecs and calls
//! straight into [`WmsState`]. The scalar `IWindowManager` methods are answered
//! here too so the dispatcher has a real handler for them.
//!
//! State is keyed per session exactly as `raydo-wm` does; the reference device is
//! the hello-views geometry (1080x2400, density 420, status bar 128, nav 63).

use std::sync::{Arc, Mutex};

use raydo_parcel::binder::BinderId;
use raydo_wm::callbacks::{IWINDOW_DESCRIPTOR, WmCallback};
use raydo_wm::codec::{LayoutParams, SurfaceControlInfo};
use raydo_wm::display::DisplaySpec;
/// W7: re-export the app-window inset selector so every engine
/// (`raydo-art launch`, the daemon, the verifier) spells it the same way.
pub use raydo_wm::display::{InsetsMode, DEFAULT_INSETS_MODE, INSETS_ENV};
use raydo_wm::error::{Result as WmResult, WmError};
use raydo_wm::wms::{AddWindowResult, RelayoutResult, SessionId, WindowId, WindowManager};

/// Parse an `RAYDO_WM_INSETS` value (`carve` / `report`).
#[must_use]
pub fn parse_insets_mode(value: &str) -> Option<InsetsMode> {
    InsetsMode::parse(value)
}

/// W47: the stock `Configuration.screenLayout` for the reference display;
/// `raydo-art` forwards it to the launch guest (`RAYDOLAUNCH_SCREEN_LAYOUT`).
pub use raydo_wm::wms::REFERENCE_SCREEN_LAYOUT;

use raydo_aidl::MethodInfo;

use crate::host::{CallResult, PendingDelivery, ServiceObject, Wiring};
use crate::value::Value;

/// Extra state the launch-time `IWindowManager` calls need but `raydo-wm` does
/// not model (they are device facts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayFacts {
    /// `getInitialDisplaySize` width.
    pub width: i32,
    /// `getInitialDisplaySize` height.
    pub height: i32,
    /// `getInitialDisplayDensity`/`getBaseDisplayDensity`.
    pub density_dpi: i32,
    /// `hasNavigationBar`.
    pub has_navigation_bar: bool,
    /// `getDisplayImePolicy` (`DISPLAY_IME_POLICY_LOCAL`).
    pub ime_policy: i32,
}

impl DisplayFacts {
    /// The reference hello-views device, with any active display override
    /// applied so `getInitialDisplaySize` / `getBaseDisplayDensity` follow
    /// `raydo launch --density` / `--display` / `--reference`.
    #[must_use]
    pub fn reference() -> Self {
        if let Some(o) = crate::display::display_override() {
            return Self {
                width: o.width,
                height: o.height,
                density_dpi: o.density_dpi,
                has_navigation_bar: o.nav_bar_bottom > 0,
                ime_policy: 0,
            };
        }
        Self {
            width: raydo_wm::display::DISPLAY_WIDTH,
            height: raydo_wm::display::DISPLAY_HEIGHT,
            density_dpi: raydo_wm::display::DENSITY_DPI as i32,
            has_navigation_bar: true,
            ime_policy: 0,
        }
    }
}

/// A real compositor layer bound to one `raydo-wm` window surface handle (W5).
///
/// `raydo-wm` allocates a *synthetic* handle per window (`0x1000 + n`) which is
/// not a binder. This record maps it to the layer `surface_client` issued, so
/// the `SurfaceControl` that goes on the wire carries the compositor's client
/// node, a registered layer-handle binder and the compositor's layer id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceLayerBinding {
    /// The layer-handle binder `createSurface` issued (what a transaction names).
    pub handle: BinderId,
    /// `CreateSurfaceResult.layerId`.
    pub layer_id: u64,
}

/// One `IWindowSession` of this host (stock `com.android.server.wm.Session`,
/// `WindowManagerService.openSession`).
///
/// Stock creates a **new** session object inside `openSession` and answers with
/// its `IWindowSession` binder, so every app process talks to its own node and
/// every window operation is validated against the session the call arrived on.
/// MPROC5b measured what a single shared node does: proc-b's `openSession`
/// overwrote the one session id and proc-a's next `relayout` was refused
/// (`unknown session 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionEntry {
    /// The `raydo-wm` session id this node serves.
    pub id: SessionId,
    /// The `ServiceHost` node the `openSession` reply carried.
    pub binder: BinderId,
    /// The app process the session's `IWindow` binders belong to.
    ///
    /// Stock stores `Session.mClientPid` from `Binder.getCallingPid()` at
    /// `openSession`. Raydo has no caller identity on the host yet (the queued
    /// BINDERPID track), so this is the process the host recorded as the owner
    /// of the `IWindow` binder the session added — the same process by
    /// construction, and never a guess. `None` until the first window is added.
    pub process: Option<u32>,
}

const DRAG_FLAG_OPAQUE: i32 = 1 << 9;
const DRAG_SHADOW_ALPHA: f32 = 0.7071;

#[derive(Debug)]
struct ActiveDrag {
    token: BinderId,
    source_window: WindowId,
    x: f32,
    y: f32,
    thumb_x: f32,
    thumb_y: f32,
    clip_data: Option<Vec<u8>>,
    clip_description: Option<Vec<u8>>,
    shadow_layer: Option<BinderId>,
    shadow_alpha: f32,
    shadow_z: i32,
    notified: Vec<WindowId>,
    inside: bool,
    awaiting_drop: Option<WindowId>,
}

/// The window-manager state machine plus every open `IWindowSession`.
#[derive(Debug)]
pub struct WmsState {
    /// The `raydo-wm` state machine.
    pub wm: WindowManager,
    /// Device facts not owned by `raydo-wm`.
    pub facts: DisplayFacts,
    /// Every open session, by `raydo-wm` session id.
    pub sessions: std::collections::HashMap<SessionId, SessionEntry>,
    /// The **VM transport's** current session.
    ///
    /// `raydo-runtime`'s `wms_java` routes `IWindowSession` transactions by
    /// descriptor (one guest per VM, no per-session binder identity on that
    /// transport), so it needs one name for "the session the app is using".
    /// The persistent host never reads this field: each session node passes its
    /// own id to every operation (MPROC5c).
    pub current: SessionId,
    /// The compositor registry, when one is installed. A session death destroys
    /// its windows' layers through it (W42: the layer *is* the window's pixels).
    pub compositor: Option<Arc<Mutex<crate::surface_client::SurfaceState>>>,
    /// Windows whose most recent guest `relayout` asked for `View.VISIBLE`.
    ///
    /// A window shown by the system before the guest resumes is not ready for
    /// input until the guest's own relayout reports it visible: the app's
    /// `ViewRootImpl` is still stopped until then and drops key events.
    pub relayout_visible: std::collections::HashSet<WindowId>,
    /// Number of `finishDrawing` calls recorded.
    pub finish_drawing_count: u64,
    /// Number of real buffer submissions published through the compositor
    /// backend. `finishDrawing` alone never increments this.
    pub frames_published: u64,
    /// Service-side input dispatcher (T-36). The runtime installs the
    /// per-window frame writers; this state owns hit-testing, sequencing and
    /// ack accounting.
    pub input: crate::input::InputDispatcher,
    /// The live session's `FOCUS` publisher, when one is installed. A pinned
    /// task change can move WMS focus outside an `add`/`relayout`/`remove`
    /// transaction, so [`Self::refresh_focus`] publishes it here too.
    live_input: Option<Arc<Mutex<crate::window_session::input_dispatch::InputDispatch>>>,
    /// The real compositor layer behind each `raydo-wm` window surface handle
    /// (W5). Populated on the first `relayout` of a window.
    pub surface_layers: std::collections::HashMap<u64, SurfaceLayerBinding>,
    added_ns: std::collections::HashMap<WindowId, i64>,
    ime_visible: bool,
    ime_overlay: Option<BinderId>,
    /// Where an IME show/hide signals that it queued the app-visible insets
    /// callbacks (see [`crate::DeliveryWake`]).
    ///
    /// The IME hide is driven by a key on the input channel, so its `IWindow`
    /// callbacks have no transaction to ride: without this edge the app only
    /// learns the keyboard is gone on the binder peer's next turn — a second of
    /// latency, or never when the peer is idle. `None` keeps the VM transport,
    /// where the queue is drained by the caller.
    wake: Option<Arc<crate::DeliveryWake>>,
    active_drag: Option<ActiveDrag>,
    drag_generation: u64,
    last_drag_source: Option<u64>,
    drag_deliveries: Vec<PendingDelivery>,
    rotation_frozen: bool,
}

impl Default for WmsState {
    fn default() -> Self {
        Self::new()
    }
}

impl WmsState {
    /// A state machine on the reference display with one open session.
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_insets(InsetsMode::from_env(raydo_wm::display::DEFAULT_INSETS_MODE))
    }

    /// W7b: [`Self::new`] with an explicit app-window inset model.
    ///
    /// Tests and replay drivers use this so their frame expectations do not
    /// depend on the caller's `RAYDO_WM_INSETS`.
    #[must_use]
    pub fn new_with_insets(insets_mode: InsetsMode) -> Self {
        let display = match crate::display::display_override() {
            Some(o) => DisplaySpec::custom_with_insets(
                o.width,
                o.height,
                o.density_dpi as u32,
                o.status_bar_top,
                o.nav_bar_bottom,
                insets_mode,
            ),
            None => DisplaySpec::reference_with_insets(insets_mode),
        };
        let mut wm = WindowManager::new(display);
        let (session, session_binder) = wm.open_session(None);
        let mut sessions = std::collections::HashMap::new();
        sessions.insert(
            session,
            SessionEntry {
                id: session,
                binder: session_binder,
                process: None,
            },
        );
        Self {
            wm,
            facts: DisplayFacts::reference(),
            sessions,
            current: session,
            compositor: None,
            relayout_visible: std::collections::HashSet::new(),
            finish_drawing_count: 0,
            frames_published: 0,
            input: crate::input::InputDispatcher::new(),
            live_input: None,
            surface_layers: std::collections::HashMap::new(),
            added_ns: std::collections::HashMap::new(),
            ime_visible: false,
            ime_overlay: None,
            wake: None,
            active_drag: None,
            drag_generation: 0,
            last_drag_source: None,
            drag_deliveries: Vec::new(),
            rotation_frozen: false,
        }
    }

    /// Install the compositor registry so a session death can destroy its
    /// windows' layers (the `registry` install path does this).
    pub fn set_compositor(&mut self, compositor: Arc<Mutex<crate::surface_client::SurfaceState>>) {
        self.compositor = Some(compositor);
        self.sync_ime_overlay();
    }

    fn sync_ime_overlay(&mut self) {
        let Some(compositor) = self.compositor.clone() else {
            return;
        };
        {
            let mut state = compositor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(handle) = self.ime_overlay.take() {
                state.destroy_layer_tree(handle);
            }
            if !self.ime_visible {
                return;
            }
            let display = self.wm.display;
            let rect = display.bars.ime_visible;
            let Ok(width) = u32::try_from(rect.width()) else {
                return;
            };
            let Ok(height) = u32::try_from(rect.height()) else {
                return;
            };
            if width == 0 || height == 0 {
                return;
            }
            let max_z = self.wm.windows.values().map(|w| w.z).max().unwrap_or(0);
            let z = i32::try_from(max_z.saturating_add(1)).unwrap_or(i32::MAX);
            let rgba = crate::status_strip::render_keyboard_overlay(width, height);
            let placement = crate::surface_client::LayerPlacement {
                x: rect.left,
                y: rect.top,
                z,
                alpha: 1.0,
                dim_amount: 0.0,
                secure: false,
            };
            if let Some(handle) = state.create_host_layer(
                "raydo-ime-overlay",
                placement,
                width,
                height,
                &rgba,
            ) {
                self.ime_overlay = Some(handle);
            }
        }
    }

    /// Attach the live input dispatcher so focus changes outside a window
    /// transaction still publish `FOCUS(true/false)` to the guest channels.
    pub fn attach_live_input(
        &mut self,
        input: Arc<Mutex<crate::window_session::input_dispatch::InputDispatch>>,
    ) {
        self.live_input = Some(input);
    }

    /// The VM transport's current session (see [`WmsState::current`]).
    #[must_use]
    pub fn current_session(&self) -> SessionId {
        self.current
    }

    /// The `IWindowSession` binder of the VM transport's current session.
    #[must_use]
    pub fn session_binder(&self) -> BinderId {
        self.sessions
            .get(&self.current)
            .map(|entry| entry.binder)
            .unwrap_or(BinderId(0))
    }

    /// Open a session for the **VM transport** and return its synthetic binder.
    pub fn open_session(&mut self) -> BinderId {
        let (session, binder) = self.wm.open_session(None);
        self.sessions.insert(
            session,
            SessionEntry {
                id: session,
                binder,
                process: None,
            },
        );
        self.current = session;
        binder
    }

    /// Allocate a session without a host node yet (the persistent host's
    /// `IWindowManager.openSession` registers one per call).
    pub fn allocate_session(&mut self) -> SessionId {
        let (session, binder) = self.wm.open_session(None);
        self.sessions.insert(
            session,
            SessionEntry {
                id: session,
                binder,
                process: None,
            },
        );
        session
    }

    /// Record the host node that serves `session` (the binder the `openSession`
    /// reply carries).
    pub fn attach_host_node(&mut self, session: SessionId, binder: BinderId) {
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.binder = binder;
        }
    }

    /// Record which app process `session` belongs to (the owner of its first
    /// `IWindow`). Ignored for an unknown session.
    pub fn record_session_process(&mut self, session: SessionId, process: u32) {
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.process.get_or_insert(process);
        }
    }

    /// The session that owns `window`, from the window records.
    #[must_use]
    pub fn session_of_window(&self, window: WindowId) -> Option<SessionId> {
        self.wm.window_session(window)
    }

    /// Refuse an operation whose window belongs to **another** session.
    ///
    /// This is the stock check (`WindowManagerService.windowForClientLocked`
    /// resolves the window through the calling `Session`): a `relayout` that
    /// arrives on proc-b's session node for proc-a's window is
    /// `unknown session`, exactly like the image's `IllegalArgumentException`.
    fn check_session_window(&self, session: SessionId, window: WindowId) -> WmResult<()> {
        match self.wm.window_session(window) {
            Some(owner) if owner == session => Ok(()),
            Some(_) => Err(WmError::UnknownSession(session)),
            None => Err(WmError::UnknownWindow(window)),
        }
    }

    /// The windows one session owns, in creation order.
    #[must_use]
    pub fn session_windows(&self, session: SessionId) -> Vec<WindowId> {
        self.wm
            .sessions
            .get(&session)
            .map(|record| record.windows.clone())
            .unwrap_or_default()
    }

    /// Session death (stock `Session.kill`): drop the session, its windows, and
    /// their compositor layers.
    ///
    /// Returns the host node that must be unregistered and the windows dropped.
    /// Unknown session: `None` (a second death report is not an error).
    pub fn close_session(&mut self, session: SessionId) -> Option<(BinderId, Vec<WindowId>)> {
        let entry = self.sessions.remove(&session)?;
        for window in self.session_windows(session) {
            if let Some(compositor) = self.compositor.clone() {
                self.destroy_surface_layer(window, &compositor);
            }
            self.added_ns.remove(&window);
            self.input.remove_window(window);
        }
        let windows = self.wm.close_session(session);
        if self.current == session {
            // The VM transport lost its session: fall back to any other open
            // session so a later call is refused per-window, not by id.
            self.current = self.sessions.keys().copied().next().unwrap_or(u64::MAX);
        }
        Some((entry.binder, windows))
    }

    /// Every session recorded as belonging to process `tag`.
    #[must_use]
    pub fn sessions_of_process(&self, tag: u32) -> Vec<SessionId> {
        let mut ids: Vec<SessionId> = self
            .sessions
            .values()
            .filter(|entry| entry.process == Some(tag))
            .map(|entry| entry.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Whether process `tag` owns a **visible** window.
    ///
    /// MPROC5c's idle kill reads this: a process whose window is on screen is
    /// not idle, whatever its activity records say (the window is the surface
    /// the user can see).
    #[must_use]
    pub fn process_has_visible_window(&self, tag: u32) -> bool {
        self.sessions.values().any(|entry| {
            entry.process == Some(tag)
                && self
                    .session_windows(entry.id)
                    .iter()
                    .any(|w| self.wm.windows.get(w).is_some_and(|record| record.visible))
        })
    }

    /// Session death for a process: every session whose window binders the
    /// process owned, plus every session whose recorded process tag is `tag`
    /// (a session that never added a window is still the process's).
    ///
    /// Returns the host nodes to unregister, one per closed session.
    pub fn close_process_sessions(
        &mut self,
        tag: u32,
        window_binders: &[BinderId],
        registrar_owners: impl Fn(BinderId) -> Option<u32>,
    ) -> Vec<(SessionId, BinderId, Vec<WindowId>)> {
        let mut victims: Vec<(SessionId, Option<u32>)> = Vec::new();
        for entry in self.sessions.values() {
            let owns_window = self
                .session_windows(entry.id)
                .iter()
                .any(|w| window_binders.contains(&BinderId(*w)));
            let process = entry.process.or_else(|| {
                self.session_windows(entry.id)
                    .first()
                    .and_then(|w| registrar_owners(BinderId(*w)))
            });
            if (process == Some(tag) || owns_window) && process.is_some() {
                victims.push((entry.id, process));
            }
        }
        victims.sort_unstable();
        let mut closed = Vec::new();
        for (session, _) in victims {
            if let Some((binder, windows)) = self.close_session(session) {
                closed.push((session, binder, windows));
            }
        }
        closed
    }

    /// Tell the IME-insets producer where to wake the binder peer.
    ///
    /// The registry attaches it from [`crate::ServiceHost::delivery_wake`], so
    /// the queue and the wake belong to the same session.
    pub fn attach_delivery_wake(&mut self, wake: Arc<crate::DeliveryWake>) {
        self.wake = Some(wake);
    }

    pub fn take_drag_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.drag_deliveries)
    }

    pub fn drag_active_for(&self, source: BinderId) -> bool {
        self.active_drag
            .as_ref()
            .is_some_and(|drag| drag.source_window == source.0)
    }

    pub fn drag_generation(&self) -> u64 {
        self.drag_generation
    }

    pub fn drag_started_since(&self, source: BinderId, generation: u64) -> bool {
        self.drag_generation != generation && self.last_drag_source == Some(source.0)
    }

    fn queue_drag_event_local(
        &mut self,
        window: WindowId,
        action: i32,
        x: f32,
        y: f32,
        offset_x: f32,
        offset_y: f32,
        result: bool,
        clip_data: Option<Vec<u8>>,
        clip_description: Option<Vec<u8>>,
    ) {
        let callback = WmCallback::DispatchDragEvent {
            action,
            x,
            y,
            offset_x,
            offset_y,
            result,
            clip_data,
            clip_description,
        };
        let Ok(data) = callback.to_parcel() else {
            eprintln!("{IWINDOW_DESCRIPTOR}: dispatchDragEvent encode failed");
            return;
        };
        self.drag_deliveries.push(PendingDelivery {
            target: BinderId(window),
            interface: IWINDOW_DESCRIPTOR.to_string(),
            code: callback.code(),
            method: callback.method().to_string(),
            data,
        });
        if let Some(wake) = &self.wake {
            wake.wake();
        }
    }

    fn queue_drag_event(
        &mut self,
        window: WindowId,
        action: i32,
        screen_x: f32,
        screen_y: f32,
        offset_x: f32,
        offset_y: f32,
        result: bool,
        clip_data: Option<Vec<u8>>,
        clip_description: Option<Vec<u8>>,
    ) {
        let Some(frame) = self.wm.windows.get(&window).map(|record| record.frame) else {
            return;
        };
        self.queue_drag_event_local(
            window,
            action,
            screen_x - frame.left as f32,
            screen_y - frame.top as f32,
            offset_x,
            offset_y,
            result,
            clip_data,
            clip_description,
        );
    }

    fn move_drag_shadow(&mut self, x: f32, y: f32, thumb_x: f32, thumb_y: f32, layer: BinderId, z: i32, alpha: f32) {
        let Some(compositor) = self.compositor.clone() else {
            return;
        };
        let mut state = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.place_drag_shadow(
            layer,
            (x - thumb_x).round() as i32,
            (y - thumb_y).round() as i32,
            z,
            alpha,
        );
    }

    pub fn perform_drag(
        &mut self,
        session: SessionId,
        window: BinderId,
        flags: i32,
        shadow: Option<SurfaceControlInfo>,
        touch_source: i32,
        x: f32,
        y: f32,
        thumb_x: f32,
        thumb_y: f32,
        clip_data: Option<Vec<u8>>,
        clip_description: Option<Vec<u8>>,
    ) -> Option<BinderId> {
        let _ = touch_source;
        if self.active_drag.is_some() {
            return None;
        }
        if self.wm.window_session(window.0) != Some(session) {
            return None;
        }
        if !self.wm.windows.get(&window.0).is_some_and(|record| record.visible) {
            return None;
        }
        if let Some(input) = &self.live_input {
            let mut dispatch = input
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = dispatch.cancel_touch(window);
        }
        let shadow_layer = shadow.and_then(|control| control.layer_binder);
        let alpha = if flags & DRAG_FLAG_OPAQUE != 0 {
            1.0
        } else {
            DRAG_SHADOW_ALPHA
        };
        let max_z = self.wm.windows.values().map(|record| record.z).max().unwrap_or(0);
        let shadow_z = i32::try_from(max_z.saturating_add(2)).unwrap_or(i32::MAX);
        if let Some(layer) = shadow_layer {
            self.move_drag_shadow(x, y, thumb_x, thumb_y, layer, shadow_z, alpha);
        }
        let token = window;
        let started_description = clip_description.clone();
        self.drag_generation = self.drag_generation.wrapping_add(1);
        self.last_drag_source = Some(window.0);
        self.active_drag = Some(ActiveDrag {
            token,
            source_window: window.0,
            x,
            y,
            thumb_x,
            thumb_y,
            clip_data,
            clip_description,
            shadow_layer,
            shadow_alpha: alpha,
            shadow_z,
            notified: vec![window.0],
            inside: true,
            awaiting_drop: None,
        });
        self.queue_drag_event(
            window.0,
            1,
            x,
            y,
            thumb_x,
            thumb_y,
            false,
            None,
            started_description,
        );
        Some(token)
    }

    pub fn drag_move(&mut self, source: BinderId, x: f32, y: f32) {
        let Some((thumb_x, thumb_y, layer, z, alpha, was_inside)) = self
            .active_drag
            .as_mut()
            .filter(|drag| drag.source_window == source.0 && drag.awaiting_drop.is_none())
            .map(|drag| {
                drag.x = x;
                drag.y = y;
                (
                    drag.thumb_x,
                    drag.thumb_y,
                    drag.shadow_layer,
                    drag.shadow_z,
                    drag.shadow_alpha,
                    drag.inside,
                )
            })
        else {
            return;
        };
        if let Some(layer) = layer {
            self.move_drag_shadow(x, y, thumb_x, thumb_y, layer, z, alpha);
        }
        let now_inside = self
            .wm
            .windows
            .get(&source.0)
            .is_some_and(|record| record.frame.contains(x as i32, y as i32));
        if now_inside {
            if let Some(drag) = self.active_drag.as_mut() {
                drag.inside = true;
            }
            let notified: Vec<WindowId> = self
                .active_drag
                .as_ref()
                .map(|drag| drag.notified.clone())
                .unwrap_or_default();
            for window in notified {
                if self.wm.windows.get(&window).is_some_and(|record| record.visible && record.frame.contains(x as i32, y as i32)) {
                    self.queue_drag_event(window, 2, x, y, thumb_x, thumb_y, false, None, None);
                }
            }
        } else if was_inside {
            if let Some(drag) = self.active_drag.as_mut() {
                drag.inside = false;
            }
            let notified: Vec<WindowId> = self
                .active_drag
                .as_ref()
                .map(|drag| drag.notified.clone())
                .unwrap_or_default();
            for window in notified {
                self.queue_drag_event(window, 6, x, y, thumb_x, thumb_y, false, None, None);
            }
        }
    }

    pub fn drag_drop(&mut self, source: BinderId, x: f32, y: f32) {
        let Some((thumb_x, thumb_y, layer, z, alpha, notified, clip_data, clip_description)) = self
            .active_drag
            .as_ref()
            .filter(|drag| drag.source_window == source.0 && drag.awaiting_drop.is_none())
            .map(|drag| {
                (
                    drag.thumb_x,
                    drag.thumb_y,
                    drag.shadow_layer,
                    drag.shadow_z,
                    drag.shadow_alpha,
                    drag.notified.clone(),
                    drag.clip_data.clone(),
                    drag.clip_description.clone(),
                )
            })
        else {
            return;
        };
        if let Some(drag) = self.active_drag.as_mut() {
            drag.x = x;
            drag.y = y;
        }
        if let Some(layer) = layer {
            self.move_drag_shadow(x, y, thumb_x, thumb_y, layer, z, alpha);
        }
        let target = notified
            .into_iter()
            .filter(|window| {
                self.wm.windows
                    .get(window)
                    .is_some_and(|record| record.visible && record.frame.contains(x as i32, y as i32))
            })
            .max_by_key(|window| self.wm.windows.get(window).map(|record| record.z).unwrap_or(0));
        if let Some(target) = target {
            if let Some(drag) = self.active_drag.as_mut() {
                drag.awaiting_drop = Some(target);
            }
            self.queue_drag_event(
                target,
                3,
                x,
                y,
                thumb_x,
                thumb_y,
                false,
                clip_data,
                clip_description,
            );
        } else {
            self.end_drag(false);
        }
    }

    pub fn drag_cancel(&mut self, source: BinderId) {
        if self
            .active_drag
            .as_ref()
            .is_some_and(|drag| drag.source_window == source.0)
        {
            self.end_drag(false);
        }
    }

    pub fn drag_report_drop(&mut self, window: BinderId, consumed: bool) {
        if self
            .active_drag
            .as_ref()
            .is_some_and(|drag| drag.awaiting_drop == Some(window.0))
        {
            self.end_drag(consumed);
        }
    }

    pub fn drag_cancel_token(&mut self, token: BinderId) {
        if self
            .active_drag
            .as_ref()
            .is_some_and(|drag| drag.token == token)
        {
            self.end_drag(false);
        }
    }

    fn end_drag(&mut self, result: bool) {
        let Some(drag) = self.active_drag.take() else {
            return;
        };
        for window in drag.notified {
            if result {
                self.queue_drag_event_local(
                    window,
                    4,
                    0.0,
                    0.0,
                    drag.thumb_x,
                    drag.thumb_y,
                    true,
                    None,
                    None,
                );
            } else {
                self.queue_drag_event(
                    window,
                    4,
                    drag.x,
                    drag.y,
                    drag.thumb_x,
                    drag.thumb_y,
                    false,
                    None,
                    None,
                );
            }
        }
        if let (Some(layer), Some(compositor)) = (drag.shadow_layer, &self.compositor) {
            let mut state = compositor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.destroy_layer_tree(layer);
        }
    }

    /// ROT3: rotate the display to `rotation` (0..3, a target rotation).
    ///
    /// The WMS half of a display rotation: `DisplaySpec::rotated` swaps the
    /// frame, moves the bars (AOSP `DisplayPolicy` puts the status bar on the
    /// top edge of the *rotated* display) and re-derives app bounds/insets, so
    /// every later `relayout` reply carries the new frame and the new
    /// `MergedConfiguration`.
    pub fn rotate(&mut self, rotation: u8) -> DisplaySpec {
        let display = self.wm.display.rotated(rotation);
        self.wm.display = display;
        self.facts.width = display.frame.width();
        self.facts.height = display.frame.height();
        self.sync_ime_overlay();
        display
    }

    /// `IWindowManager.getDefaultDisplayRotation`.
    #[must_use]
    pub const fn default_display_rotation(&self) -> i32 {
        self.wm.display.rotation as i32
    }

    /// `IWindowManager.isRotationFrozen`.
    #[must_use]
    pub const fn is_rotation_frozen(&self) -> bool {
        self.rotation_frozen
    }

    /// `IWindowManager.freezeRotation`: validate the rotation argument
    /// (`-1` freezes the current rotation) and mark rotation frozen. Returns
    /// the effective target rotation.
    pub fn freeze_rotation(&mut self, rotation: i32) -> std::result::Result<u8, String> {
        if !(-1..=3).contains(&rotation) {
            return Err("Rotation argument must be -1 or a valid rotation constant.".to_string());
        }
        self.rotation_frozen = true;
        Ok(if rotation == -1 {
            self.wm.display.rotation % 4
        } else {
            rotation as u8
        })
    }

    /// `IWindowManager.thawRotation`.
    pub fn thaw_rotation(&mut self) {
        self.rotation_frozen = false;
    }

    /// Current display geometry owned by this WMS.
    #[must_use]
    pub const fn display(&self) -> DisplaySpec {
        self.wm.display
    }

    /// EMU: change the live display density (`wm density`). Same pixel frame,
    /// new `densityDpi`/`density`, density-derived config status-bar strip and
    /// `DisplayFacts::density_dpi`.
    pub fn set_density(&mut self, density_dpi: u32) -> DisplaySpec {
        let display = self.wm.display.with_density(density_dpi);
        self.wm.display = display;
        self.facts.density_dpi = display.density_dpi as i32;
        self.sync_ime_overlay();
        display
    }

    pub fn set_ime_mode(&mut self, mode: &str) -> Result<DisplaySpec, String> {
        let toolbar = match mode.trim().to_ascii_lowercase().as_str() {
            "full" | "phone" | "soft" => false,
            "toolbar" | "hardware" => true,
            other => {
                return Err(format!(
                    "ime mode must be full or toolbar (got {other:?})"
                ))
            }
        };
        let display = self.wm.display.with_ime_toolbar(toolbar);
        self.wm.display = display;
        self.sync_ime_overlay();
        Ok(display)
    }

    /// EMU: set (or clear) the live display locale (`wm set-locale`).
    pub fn set_locale(&mut self, locale: Option<String>) {
        self.wm.set_locale(locale);
    }

    /// Apply the live `Settings.System.FONT_SCALE` to the display configuration.
    pub fn set_font_scale(&mut self, font_scale: f32) {
        self.wm.set_font_scale(font_scale);
    }

    #[must_use]
    pub fn locale(&self) -> Option<&str> {
        self.wm.locale()
    }

    /// Set or clear one package's application locale override.
    pub fn set_app_locale(&mut self, package: &str, locales: Option<String>) {
        self.wm.set_app_locale(package, locales);
    }

    /// Record the locale tags a package's own resources define.
    pub fn set_app_supported_locales(&mut self, package: &str, locales: Vec<String>) {
        self.wm.set_app_supported_locales(package, locales);
    }

    /// Set or update the multi-window bounds and windowing mode of `task_id`
    /// (`docs/MULTIWINDOW_PLAN.md` §4.1).
    pub fn set_task_bounds(
        &mut self,
        task_id: i32,
        bounds: raydo_wm::RectI,
        windowing_mode: i32,
    ) -> raydo_wm::TaskRecord {
        self.wm.set_task_bounds(task_id, bounds, windowing_mode)
    }

    /// Clear any multi-window bounds override for `task_id`, restoring fullscreen.
    pub fn clear_task_bounds(&mut self, task_id: i32) -> Option<raydo_wm::TaskRecord> {
        self.wm.clear_task_bounds(task_id)
    }

    /// Clear every task bounds override.
    pub fn clear_all_task_bounds(&mut self) {
        self.wm.clear_all_task_bounds();
    }

    /// Current task bounds override for `task_id`, if any.
    #[must_use]
    pub fn task_bounds(&self, task_id: i32) -> Option<raydo_wm::TaskRecord> {
        self.wm.task_bounds(task_id)
    }

    pub fn bind_task_activity(&mut self, task_id: i32, activity: &str) {
        self.wm.bind_task_activity(task_id, activity);
    }

    #[must_use]
    pub fn task_activity(&self, task_id: i32) -> Option<String> {
        self.wm.task_activity(task_id).map(str::to_string)
    }

    pub fn set_focused_task(&mut self, task_id: Option<i32>) {
        self.wm.set_focused_task(task_id);
    }

    pub fn set_top_activity(&mut self, token: Option<u64>) {
        self.wm.set_top_activity(token);
    }

    /// Hide or show all windows of an activity token and publish the matching
    /// `dispatchAppVisibility` callbacks plus input focus.
    pub fn set_activity_visible(&mut self, token: u64, visible: bool) -> bool {
        let before = self.wm.callbacks.len();
        let changed = self.wm.set_activity_visible(token, visible);
        if changed.is_empty() {
            return false;
        }
        let ids: Vec<WindowId> = self.wm.windows.keys().copied().collect();
        for id in ids {
            if let Some(record) = self.wm.windows.get(&id) {
                self.input.refresh_window(record);
            }
        }
        if let Some(input) = &self.live_input {
            let focus = self.wm.focus.map(BinderId);
            let mut dispatch = input
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = dispatch.set_focus(focus) {
                eprintln!("RAYDOWMS set_activity_visible: publish focus failed: {error}");
            }
        }
        self.wake_queued_deliveries(before);
        true
    }

    #[must_use]
    pub fn focused_task(&self) -> Option<i32> {
        self.wm.focused_task()
    }

    pub fn focus_task(&mut self, task_id: i32) -> bool {
        let before = self.wm.callbacks.len();
        let changed = self.wm.focus_task(task_id);
        self.wake_queued_deliveries(before);
        changed
    }

    /// Raise an app task's windows without changing focus.
    pub fn raise_task(&mut self, task_id: i32) -> bool {
        self.wm.raise_task(task_id)
    }

    /// Republish focus after a pinned-task change (see [`WindowManager::refresh_focus`]).
    pub fn refresh_focus(&mut self) {
        let before = self.wm.callbacks.len();
        self.wm.refresh_focus();
        if let Some(input) = &self.live_input {
            let focus = self.wm.focus.map(BinderId);
            let mut dispatch = input
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = dispatch.set_focus(focus) {
                eprintln!("RAYDOWMS refresh_focus: publish focus failed: {error}");
            }
        }
        self.wake_queued_deliveries(before);
    }

    pub fn split_focus_change_at(&mut self, x: i32, y: i32) -> Option<(String, String)> {
        let before = self.wm.callbacks.len();
        let (from, to) = self
            .wm
            .split_focus_change_at(raydo_wm::geom::PointI::new(x, y))?;
        self.wake_queued_deliveries(before);
        let lost = self.wm.task_activity(from)?.to_string();
        let gained = self.wm.task_activity(to)?.to_string();
        Some((lost, gained))
    }

    #[must_use]
    pub fn split_pair_live(&self, first: &str, second: &str) -> bool {
        self.wm.split_pair_live(first, second)
    }

    /// All tasks that currently have a multi-window bounds override.
    #[must_use]
    pub fn tasks(&self) -> Vec<raydo_wm::TaskRecord> {
        self.wm.tasks.values().copied().collect()
    }

    #[must_use]
    pub fn multi_window_active(&self) -> bool {
        self.wm.tasks.values().any(raydo_wm::TaskRecord::is_multi_window)
    }

    /// Bind `surface` to a real layer in the compositor-client registry and
    /// rewrite the control so the guest's `SurfaceControl` carries that
    /// compositor's client binder, layer-handle binder and layer id (W5).
    ///
    /// Idempotent per `raydo-wm` surface handle: repeated relayouts of the same
    /// window reuse one layer (the handle pool is bounded at
    /// [`crate::surface_client::LAYER_HANDLE_POOL`]). Returns `None` when the
    /// pool is exhausted or the control has no handle; the caller then leaves
    /// the W3 placeholder body in place rather than fabricating a layer.
    pub fn bind_surface_layer(
        &mut self,
        surface: &mut SurfaceControlInfo,
        compositor: &Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> Option<SurfaceLayerBinding> {
        let wm_handle = surface.handle?;
        let client = {
            let state = compositor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.client_binder
        };
        if client.is_null() {
            // No `ISurfaceComposerClient` node installed: the placeholder is
            // the honest answer (W3), and no layer can be created.
            return None;
        }
        let binding = if let Some(binding) = self.surface_layers.get(&wm_handle).copied() {
            binding
        } else {
            let mut state = compositor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (handle, layer_id) = state.create_layer(
                &surface.name,
                surface.width.max(0).unsigned_abs(),
                surface.height.max(0).unsigned_abs(),
                1, // PIXEL_FORMAT_RGBA_8888, the format the control writes
                0,
                None,
            )?;
            drop(state);
            let binding = SurfaceLayerBinding {
                handle,
                layer_id: layer_id.unsigned_abs().into(),
            };
            self.surface_layers.insert(wm_handle, binding);
            binding
        };
        surface.client = Some(client);
        surface.layer_binder = Some(binding.handle);
        surface.handle = Some(binding.layer_id);
        Some(binding)
    }

    /// Push a window's z-order, frame origin and dim amount into the compositor
    /// registry (**W35**).
    ///
    /// Those three values are the *window manager's*: the guest never puts a
    /// window frame, a z-order against other windows or a dim layer on the
    /// layer wire (`layer_state_t` has x/y/z but not the frame origin, and there
    /// is no dim in `gui::WindowInfo` beyond `FLAG_DIM_BEHIND` in
    /// `layoutParamsFlags` — the dim layer is `mDimLayer`, which the real
    /// `WindowManagerService` owns). The C1 composite therefore reads them from
    /// here: on every `relayout`, so a dialog that appears, moves or dims is
    /// what the next captured frame shows.
    ///
    /// `false` when the window or the layer is unknown (never a fabricated
    /// placement).
    pub fn publish_layer_placement(
        &self,
        binding: SurfaceLayerBinding,
        window: WindowId,
        compositor: &Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> bool {
        let Some(record) = self.wm.windows.get(&window) else {
            return false;
        };
        let dim_amount = if record.params.flags & crate::surface_client::FLAG_DIM_BEHIND != 0 {
            record.params.dim_amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // W54: the layer is the window's *surface*, which stock sizes as
        // `frame + surfaceInsets` and positions at `frame − surfaceInsets`
        // (`WindowState.getSurfaceWidth/Height` + `setSurfaceBoundariesLocked`;
        // `SurfaceView.java:1180` converts a frame into this space the same
        // way). The client draws its content at the inset offset inside that
        // larger buffer, so dropping the offset draws an elevation-shadowed
        // dialog 2·Z too far right and down, clipped by the buffer edge.
        let insets = record.params.surface_insets;
        let placement = crate::surface_client::LayerPlacement {
            x: record.frame.left - insets.left,
            y: record.frame.top - insets.top,
            z: i32::try_from(record.z).unwrap_or(i32::MAX),
            alpha: record.params.alpha.clamp(0.0, 1.0),
            dim_amount,
            // `FLAG_SECURE` is the window's, so the compositor can blank a
            // captured frame instead of publishing the app's pixels.
            secure: record.params.flags & crate::surface_client::FLAG_SECURE != 0,
        };
        let task_crop = self
            .wm
            .task_for_window(window)
            .filter(raydo_wm::TaskRecord::is_multi_window)
            .map(|task| crate::surface_client::Rect {
                left: task.bounds.left,
                top: task.bounds.top,
                right: task.bounds.right,
                bottom: task.bounds.bottom,
            });
        let chrome = Self::window_chrome(record);
        let mut state = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.set_layer_task_crop(binding.handle, task_crop);
        let placed = state.set_layer_placement(binding.handle, placement);
        state.set_layer_chrome(binding.handle, chrome);
        placed
    }

    fn window_chrome(
        record: &raydo_wm::WindowRecord,
    ) -> crate::status_strip::WindowChrome {
        crate::status_strip::WindowChrome {
            requested_visible_types: record.requested_visible_types,
            system_ui_visibility: record.params.system_ui_visibility,
            insets_appearance: record.params.insets_appearance,
            is_app: record.kind == raydo_wm::WindowKind::Application
                && record.params.package_name.as_deref()
                    != Some(crate::modules::notifications::SHADE_PACKAGE),
        }
    }

    /// The status bar chrome bits of the topmost visible application window.
    #[must_use]
    pub fn status_bar_chrome(&self) -> Option<crate::status_strip::WindowChrome> {
        self.wm
            .windows
            .values()
            .filter(|record| record.visible && Self::window_chrome(record).is_app)
            .max_by_key(|record| (record.z, record.seq))
            .map(Self::window_chrome)
    }

    /// `IWindowSession.addToDisplayAsUser` on `session`.
    pub fn add_to_display_as_user_for(
        &mut self,
        session: SessionId,
        window: BinderId,
        params: LayoutParams,
        requested_visible_types: i32,
    ) -> WmResult<AddWindowResult> {
        let added = self
            .wm
            .add_to_display_as_user(session, window, params, requested_visible_types)?;
        if added.result == raydo_wm::wms::ADD_OKAY {
            self.added_ns
                .insert(added.window, crate::display_events::now_ns());
        }
        Ok(added)
    }

    /// `IWindowSession.addToDisplayAsUser` (VM transport's current session).
    pub fn add_to_display_as_user(
        &mut self,
        window: BinderId,
        params: LayoutParams,
        requested_visible_types: i32,
    ) -> WmResult<AddWindowResult> {
        self.add_to_display_as_user_for(self.current, window, params, requested_visible_types)
    }

    /// `IWindowSession.relayout` on `session`, without a client-measured size.
    pub fn relayout_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        params: LayoutParams,
        sync_seq: i32,
    ) -> WmResult<RelayoutResult> {
        self.relayout_with_requested_for(session, window, params, -1, -1, sync_seq)
    }

    /// `IWindowSession.relayout` without a client-measured size (VM transport).
    pub fn relayout(
        &mut self,
        window: WindowId,
        params: LayoutParams,
        sync_seq: i32,
    ) -> WmResult<RelayoutResult> {
        self.relayout_for(self.current, window, params, sync_seq)
    }

    /// `IWindowSession.relayout` with the client-reported measured size.
    ///
    /// The input dispatcher's routing frame is kept consistent with the frame
    /// the client lays out in (the real WMS frame), so a `WRAP_CONTENT` dialog
    /// whose frame is the measured size still hit-tests its buttons.
    pub fn relayout_with_requested(
        &mut self,
        window: WindowId,
        params: LayoutParams,
        requested_width: i32,
        requested_height: i32,
        sync_seq: i32,
    ) -> WmResult<RelayoutResult> {
        self.relayout_with_requested_for(
            self.current,
            window,
            params,
            requested_width,
            requested_height,
            sync_seq,
        )
    }

    /// [`Self::relayout_with_requested`] on an explicit session: the call is
    /// validated against the session node it arrived on (MPROC5c).
    pub fn relayout_with_requested_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        params: LayoutParams,
        requested_width: i32,
        requested_height: i32,
        sync_seq: i32,
    ) -> WmResult<RelayoutResult> {
        self.check_session_window(session, window)?;
        let r = self.wm.relayout_with_requested(
            session,
            window,
            params,
            requested_width,
            requested_height,
            sync_seq,
        )?;
        // LAYER0: the routing frame, the layer-stack z and the FLAG_NOT_TOUCHABLE
        // answer are all refreshed together, so a relayout cannot leave the
        // dispatcher hit-testing against a stale stack.
        if let Some(record) = self.wm.windows.get(&window) {
            self.input.refresh_window(record);
        }
        Ok(r)
    }

    /// `IWindowSession.remove` (VM transport's current session).
    pub fn remove(&mut self, window: WindowId) -> WmResult<()> {
        self.remove_for(self.current, window)
    }

    /// `IWindowSession.remove` on `session`.
    pub fn remove_for(&mut self, session: SessionId, window: WindowId) -> WmResult<()> {
        self.check_session_window(session, window)?;
        self.wm.remove(window)?;
        self.added_ns.remove(&window);
        self.input.remove_window(window);
        // The remaining windows' `z` are relative stack positions and just
        // shifted; a stale one would route a touch to the wrong window.
        let ids: Vec<WindowId> = self.wm.windows.keys().copied().collect();
        for id in ids {
            if let Some(record) = self.wm.windows.get(&id) {
                self.input.refresh_window(record);
            }
        }
        Ok(())
    }

    /// Destroy the compositor layer subtree bound to `window` (**W42**).
    ///
    /// Stock: `WindowManagerService.removeWindow` destroys the window's
    /// `SurfaceControl`, and `SurfaceFlinger` drops the layer together with its
    /// children (including the BLAST child that holds the pixels). Without this
    /// the composite kept drawing a destroyed Activity's stored buffer (W38
    /// residual §5.3). The registry is keyed by the window's `raydo-wm` surface
    /// handle ([`raydo_wm::wms::WindowRecord::surface_handle`]), so this must run
    /// **before** `IWindowSession.remove` drops the window record. Returns the
    /// number of layers dropped; `None` when the window never bound a layer
    /// (nothing to destroy — never a fabricated count).
    pub fn destroy_surface_layer(
        &mut self,
        window: WindowId,
        compositor: &Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> Option<usize> {
        let surface_handle = self.wm.windows.get(&window)?.surface_handle?;
        let binding = self.surface_layers.remove(&surface_handle)?;
        let mut state = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dropped = state.destroy_layer_tree(binding.handle);
        if std::env::var_os("RAYDO_WMS_TRACE").is_some() {
            eprintln!(
                "RAYDOWMS destroy-layer window={:#x} surface={surface_handle:#x} layer={:#x} dropped={dropped}",
                window, binding.handle.0
            );
        }
        Some(dropped)
    }

    /// Update a window's WM visibility (`View.VISIBLE` vs `INVISIBLE`/`GONE`)
    /// on `session`, refresh input window records (since stack order and
    /// visibility govern focus and hit-testing), and return whether visibility
    /// changed.
    pub fn set_window_visible_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        visible: bool,
    ) -> WmResult<bool> {
        self.check_session_window(session, window)?;
        let changed = self.wm.set_relayout_window_visible(window, visible)?;
        if visible {
            self.relayout_visible.insert(window);
        } else {
            self.relayout_visible.remove(&window);
        }
        if changed {
            let ids: Vec<WindowId> = self.wm.windows.keys().copied().collect();
            for id in ids {
                if let Some(record) = self.wm.windows.get(&id) {
                    self.input.refresh_window(record);
                }
            }
        }
        Ok(changed)
    }

    /// Re-publish every bound compositor layer placement so z-order shifts
    /// (e.g. bringing a stopped window back to front) reach C1 immediately.
    pub fn refresh_bound_layer_placements(
        &self,
        compositor: &Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) {
        let entries: Vec<(WindowId, SurfaceLayerBinding)> = self
            .wm
            .windows
            .iter()
            .filter_map(|(&id, rec)| {
                let handle = rec.surface_handle?;
                let binding = self.surface_layers.get(&handle).copied()?;
                Some((id, binding))
            })
            .collect();
        for (id, binding) in entries {
            let _ = self.publish_layer_placement(binding, id, compositor);
        }
    }

    /// Hide or show a window's layer (`eLayerHidden`), for a `relayout` whose
    /// `viewVisibility` is `GONE`/`VISIBLE` (**W42**). `false` when the window
    /// has no bound layer.
    pub fn set_surface_visible(
        &self,
        window: WindowId,
        visible: bool,
        compositor: &Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> bool {
        let Some(surface_handle) = self
            .wm
            .windows
            .get(&window)
            .and_then(|record| record.surface_handle)
        else {
            return false;
        };
        let Some(binding) = self.surface_layers.get(&surface_handle) else {
            return false;
        };
        let mut state = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.set_layer_hidden(binding.handle, !visible)
    }

    /// The producer frame number of the newest UI buffer C1 stores for `window`
    /// and composites, or `None` when it has none or is hidden. The layer comes
    /// from the window's surface binding, because `placement.z` is only
    /// republished on `relayout` and goes stale when another window is removed.
    #[must_use]
    pub fn window_stored_frame(
        &self,
        window: WindowId,
        state: &crate::surface_client::SurfaceState,
    ) -> Option<u64> {
        let surface_handle = self.wm.windows.get(&window)?.surface_handle?;
        let root = self.surface_layers.get(&surface_handle)?.handle;
        if state.layer(root)?.hidden {
            return None;
        }
        let layer = state.window_ui_layer(root).filter(|layer| !layer.hidden)?;
        let buffer = layer.latest.as_ref()?;
        (buffer.frame_number > 0 && buffer.width > 0 && buffer.height > 0)
            .then_some(buffer.frame_number)
    }

    /// The windows of Guest App Process `tag`. A session whose process was never
    /// recorded belongs to the primary process.
    #[must_use]
    pub fn process_windows(&self, tag: u32) -> Vec<WindowId> {
        self.sessions
            .values()
            .filter(|entry| entry.process.unwrap_or(0) == tag)
            .flat_map(|entry| self.session_windows(entry.id))
            .collect()
    }

    /// Monotonic time `window` was added (0 when unknown).
    #[must_use]
    pub fn window_added_ns(&self, window: WindowId) -> i64 {
        self.added_ns.get(&window).copied().unwrap_or(0)
    }

    /// `IWindowSession.finishDrawing`: records the drawing callback. It does
    /// **not** publish a frame; only a real compositor buffer submission does
    /// (see `raydo-runtime`'s `WmSurfaceBackend`).
    pub fn finish_drawing(&mut self, window: WindowId, seq: i32) -> WmResult<()> {
        self.finish_drawing_for(self.current, window, seq)
    }

    /// `IWindowSession.finishDrawing` on `session`.
    pub fn finish_drawing_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        seq: i32,
    ) -> WmResult<()> {
        self.check_session_window(session, window)?;
        self.wm.finish_drawing(window, seq)?;
        self.finish_drawing_count += 1;
        Ok(())
    }

    /// The activity token carried by `window`'s layout parameters, if any.
    #[must_use]
    pub fn activity_token_for_window(&self, window: WindowId) -> Option<u64> {
        self.wm
            .windows
            .get(&window)
            .and_then(|record| record.params.token)
            .map(|token| token.0)
    }

    /// Whether any window of `token` has completed its first draw.
    #[must_use]
    pub fn activity_window_drawn(&self, token: u64) -> bool {
        self.wm.windows.values().any(|record| {
            record.params.token == Some(BinderId(token))
                && record.state == raydo_wm::wms::WindowState::Drawn
        })
    }

    /// Record a real buffer submission (called by the compositor backend).
    pub fn note_buffer_submitted(&mut self) {
        self.frames_published += 1;
    }

    /// `IWindowSession.setInsets` (oneway).
    pub fn set_insets(
        &mut self,
        window: WindowId,
        touchable_region: Option<raydo_wm::geom::RectI>,
        content_insets: Option<raydo_wm::geom::RectI>,
    ) -> WmResult<()> {
        self.set_insets_for(self.current, window, touchable_region, content_insets)
    }

    /// `IWindowSession.setInsets` on `session`.
    pub fn set_insets_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        touchable_region: Option<raydo_wm::geom::RectI>,
        content_insets: Option<raydo_wm::geom::RectI>,
    ) -> WmResult<()> {
        self.check_session_window(session, window)?;
        self.wm.set_insets(window, touchable_region, content_insets)
    }

    /// `IWindowSession.updateRequestedVisibleTypes` (oneway).
    pub fn update_requested_visible_types(&mut self, window: WindowId, types: i32) -> WmResult<()> {
        self.update_requested_visible_types_for(self.current, window, types)
    }

    /// `IWindowSession.updateRequestedVisibleTypes` on `session`.
    pub fn update_requested_visible_types_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        types: i32,
    ) -> WmResult<()> {
        if self.wm.window_session(window) != Some(session) {
            return Ok(());
        }
        self.wm.update_requested_visible_types(window, types)?;
        let Some(compositor) = self.compositor.clone() else {
            return Ok(());
        };
        let enabled = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_strip_enabled();
        if enabled {
            self.refresh_bound_layer_placements(&compositor);
        }
        Ok(())
    }

    #[must_use]
    pub fn ime_consumes_point(&self, x: f32, y: f32) -> bool {
        if !self.ime_visible {
            return false;
        }
        let rect = self.wm.display.bars.ime_visible;
        x >= rect.left as f32
            && x < rect.right as f32
            && y >= rect.top as f32
            && y < rect.bottom as f32
    }

    /// The visible in-process keyboard as an `AccessibilityWindowInfo` target:
    /// its type (`TYPE_INPUT_METHOD` = 2) and frame. `None` while hidden.
    #[must_use]
    pub fn a11y_ime_window(&self) -> Option<(i32, (i32, i32, i32, i32))> {
        if !self.ime_visible {
            return None;
        }
        let rect = self.wm.display.bars.ime_visible;
        Some((2, (rect.left, rect.top, rect.right, rect.bottom)))
    }

    /// The in-process IME showed/hid the soft input on the focused window.
    ///
    /// This is the IMMS side of `showSoftInput`/`hideSoftInput`: the IME bit of
    /// the window's requested-visible types follows the IME and the
    /// app-visible `IWindow` insets callbacks are queued for the focused
    /// window (the change an app sees on a phone).
    pub fn set_ime_visible(&mut self, visible: bool) -> WmResult<()> {
        let before = self.wm.callbacks.len();
        let mut frame_changed = false;
        if visible {
            let Some(window) = self.wm.focused_window().map(|w| w.id) else {
                return Ok(());
            };
            let old_frame = self.wm.windows.get(&window).map(|w| w.frame);
            self.wm.set_ime_visible(window, true)?;
            frame_changed = self.wm.windows.get(&window).map(|w| w.frame) != old_frame;
        } else {
            let ime_windows: Vec<WindowId> = self
                .wm
                .windows
                .iter()
                .filter(|(_, record)| {
                    record.requested_visible_types & raydo_wm::codec::inset_type::IME != 0
                })
                .map(|(&id, _)| id)
                .collect();
            if ime_windows.is_empty() {
                if let Some(window) = self.wm.focused_window().map(|w| w.id) {
                    let old_frame = self.wm.windows.get(&window).map(|w| w.frame);
                    self.wm.set_ime_visible(window, false)?;
                    frame_changed = self.wm.windows.get(&window).map(|w| w.frame) != old_frame;
                }
            } else {
                for window in ime_windows {
                    let old_frame = self.wm.windows.get(&window).map(|w| w.frame);
                    self.wm.set_ime_visible(window, false)?;
                    if self.wm.windows.get(&window).map(|w| w.frame) != old_frame {
                        frame_changed = true;
                    }
                }
            }
        }
        if visible {
            self.ime_visible = self.wm.focused_window().is_some_and(|w| w.ime_visible());
        } else {
            self.ime_visible = false;
        }
        if frame_changed {
            if let Some(compositor) = self.compositor.clone() {
                self.refresh_bound_layer_placements(&compositor);
            }
        }
        self.sync_ime_overlay();
        self.wake_queued_deliveries(before);
        Ok(())
    }

    /// Wake the binder peer when this call queued app-visible deliveries.
    fn wake_queued_deliveries(&self, queued_before: usize) {
        let Some(wake) = &self.wake else { return };
        if self.wm.callbacks.len() > queued_before {
            wake.wake();
        }
    }

    /// `IWindowSession.reportSystemGestureExclusionChanged` (oneway; recorded by
    /// validating that the window exists).
    pub fn report_system_gesture_exclusion_changed(&mut self, window: WindowId) -> WmResult<()> {
        self.report_system_gesture_exclusion_changed_for(self.current, window)
    }

    /// `IWindowSession.reportSystemGestureExclusionChanged` on `session`.
    pub fn report_system_gesture_exclusion_changed_for(
        &mut self,
        session: SessionId,
        window: WindowId,
    ) -> WmResult<()> {
        self.check_session_window(session, window)
    }

    /// `IWindowSession.pokeDrawLock` (oneway at the Java level; recorded).
    pub fn poke_draw_lock(&mut self, window: WindowId) -> WmResult<()> {
        self.poke_draw_lock_for(self.current, window)
    }

    /// `IWindowSession.pokeDrawLock` on `session`.
    pub fn poke_draw_lock_for(&mut self, session: SessionId, window: WindowId) -> WmResult<()> {
        self.check_session_window(session, window)
    }

    /// `IWindowSession.onRectangleOnScreenRequested` (oneway).
    pub fn on_rectangle_on_screen_requested(
        &mut self,
        window: WindowId,
        rect: Option<raydo_wm::geom::RectI>,
    ) -> WmResult<()> {
        self.on_rectangle_on_screen_requested_for(self.current, window, rect)
    }

    /// `IWindowSession.onRectangleOnScreenRequested` on `session`.
    pub fn on_rectangle_on_screen_requested_for(
        &mut self,
        session: SessionId,
        window: WindowId,
        rect: Option<raydo_wm::geom::RectI>,
    ) -> WmResult<()> {
        self.check_session_window(session, window)?;
        self.wm.on_rectangle_on_screen_requested(window, rect)
    }

    /// `IWindowManager.useBLAST`.
    #[must_use]
    pub const fn use_blast(&self) -> bool {
        true
    }

    /// `IWindowManager.getCurrentAnimatorScale`.
    ///
    /// P12: the per-session animation scale installed by the launcher (the
    /// real-Android path is the `animator_duration_scale` setting observed by
    /// the system process, which then calls `IWindowSessionCallback`).
    #[must_use]
    pub fn current_animator_scale(&self) -> f32 {
        crate::animation::scale()
    }

    /// `IWindowManager.hasNavigationBar`.
    #[must_use]
    pub fn has_navigation_bar(&self, display_id: i32) -> bool {
        display_id == self.wm.display.id && self.facts.has_navigation_bar
    }

    /// `IWindowManager.isInTouchMode`.
    #[must_use]
    pub fn is_in_touch_mode(&self, display_id: i32) -> bool {
        self.wm.is_in_touch_mode(display_id)
    }

    /// `IWindowManager.setInTouchMode`.
    pub fn set_in_touch_mode(&mut self, in_touch_mode: bool, display_id: i32) {
        let before = self.wm.is_in_touch_mode(display_id);
        self.wm.set_in_touch_mode(in_touch_mode, display_id);
        if before != self.wm.is_in_touch_mode(display_id) {
            if let Some(input) = &self.live_input {
                let mut dispatch = input
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(error) = dispatch.set_touch_mode(in_touch_mode) {
                    eprintln!(
                        "RAYDOWMS set_in_touch_mode: publish touch mode failed: {error}"
                    );
                }
            }
        }
    }

    /// `IWindowManager.isKeyguardLocked`.
    ///
    /// Raydo has no keyguard: nothing ever shows a lock screen (the launcher goes
    /// straight to the activity, and `WmsState` has no KeyguardController).
    /// `false` is therefore the true answer for this device, not a default: on a
    /// phone with no lock screen `KeyguardManager.isKeyguardLocked()` answers
    /// `false` (`KeyguardManager.java:579-585` reads
    /// `WindowManagerService.mKeyguardController.isKeyguardShowing()`, which is
    /// false while no keyguard exists). REFAPPBOOT: RefApp's accessibility service
    /// calls `KeyguardManager.isKeyguardLocked()` from `onServiceConnected`, so
    /// an unsupported error here kills the service process at bind time.
    #[must_use]
    pub const fn is_keyguard_locked(&self) -> bool {
        false
    }

    /// `IWindowManager.isKeyguardSecure(int userId)`.
    ///
    /// As [`Self::is_keyguard_locked`]: no keyguard, so no user has a secure lock
    /// screen (`KeyguardController.isKeyguardSecure` is false without one). A
    /// locked SIM card also makes AOSP answer `true`; Raydo has no SIM card state
    /// (the telephony module is scripted), so nothing can be SIM-locked either.
    #[must_use]
    pub const fn is_keyguard_secure(&self) -> bool {
        false
    }
}

/// The lazily-constructed service object for the `window` service.
///
/// It answers the scalar `IWindowManager` methods itself and leaves the
/// `IWindowSession`/parcelable path to `raydo_runtime::wms_java` (which has the
/// VM-facing codecs). Direct dispatch of an `IWindowSession` method here is a
/// structured `UNSUPPORTED_ANDROID_API`, never a default success.
pub struct WmsService {
    state: Arc<Mutex<WmsState>>,
    _binder: BinderId,
    /// The per-call session factory (`openSession` → a new session **and** a
    /// new host node). `None` before `registry` has finished installing the
    /// pieces a session needs (window-id node, compositor, input producer): an
    /// `openSession` then fails structurally instead of answering a binder the
    /// host cannot route.
    sessions: Arc<Mutex<Option<crate::window_session::SessionFactory>>>,
}

impl std::fmt::Debug for WmsService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WmsService")
            .field("state", &self.state.lock().map(|s| s.facts))
            .finish()
    }
}

impl WmsService {
    /// Build the service around shared state.
    #[must_use]
    pub fn new(
        state: Arc<Mutex<WmsState>>,
        wiring: Wiring,
        sessions: Arc<Mutex<Option<crate::window_session::SessionFactory>>>,
    ) -> Self {
        Self {
            state,
            _binder: wiring.self_binder,
            sessions,
        }
    }

    /// The shared state (for the runtime that owns the wire codecs).
    #[must_use]
    pub fn shared_state(&self) -> Arc<Mutex<WmsState>> {
        Arc::clone(&self.state)
    }

    fn unsupported(interface: &str, method: &MethodInfo) -> crate::error::ServiceError {
        crate::error::ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        }
    }
}

impl ServiceObject for WmsService {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> crate::error::Result<CallResult> {
        if interface != "android.view.IWindowManager" {
            return Err(Self::unsupported(interface, method));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reply = match method.name.as_str() {
            "useBLAST" => vec![Value::Bool(state.use_blast())],
            "getCurrentAnimatorScale" => vec![Value::Float(state.current_animator_scale())],
            "hasNavigationBar" => {
                let display = args.first().and_then(Value::as_int).unwrap_or(0);
                vec![Value::Bool(state.has_navigation_bar(display))]
            }
            "isInTouchMode" => {
                let display = args.first().and_then(Value::as_int).unwrap_or(0);
                vec![Value::Bool(state.is_in_touch_mode(display))]
            }
            "setInTouchMode" => {
                let on = args.first().and_then(Value::as_bool).unwrap_or(false);
                let display = args.get(1).and_then(Value::as_int).unwrap_or(0);
                state.set_in_touch_mode(on, display);
                vec![]
            }
            "setInTouchModeOnAllDisplays" => {
                let on = args.first().and_then(Value::as_bool).unwrap_or(false);
                let display = state.wm.display.id;
                state.set_in_touch_mode(on, display);
                vec![]
            }
            // Input targets come from the live window state at publish time, so
            // no window transaction can still be on its way to the dispatcher.
            "syncInputTransactions" => vec![],
            "getDefaultDisplayRotation" => {
                vec![Value::Int(state.default_display_rotation())]
            }
            "freezeRotation" => {
                let rotation = args.first().and_then(Value::as_int).unwrap_or(-1);
                if let Err(message) = state.freeze_rotation(rotation) {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        message,
                    ));
                }
                vec![]
            }
            "thawRotation" => {
                state.thaw_rotation();
                vec![]
            }
            "isRotationFrozen" => vec![Value::Bool(state.is_rotation_frozen())],
            // AOSP's keyguard queries: this device has no lock screen, so the
            // honest answer is "not locked, not secure" (see the `WmsState`
            // methods' AOSP evidence). RefApp's accessibility service asks this
            // while connecting, before it adds its overlay window.
            "isKeyguardLocked" => vec![Value::Bool(state.is_keyguard_locked())],
            "isKeyguardSecure" => vec![Value::Bool(state.is_keyguard_secure())],
            "disableKeyguard" | "reenableKeyguard" => Vec::new(),
            "getWindowInsets" => {
                let display = args.first().and_then(Value::as_int).unwrap_or(0);
                if display != state.wm.display.id {
                    return Err(crate::error::ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: format!("Display#{display} could not be found!"),
                    });
                }
                let insets = state
                    .wm
                    .focused_window()
                    .map(|w| w.insets_state.clone())
                    .unwrap_or_else(|| {
                        raydo_wm::wms::reference_insets_state(&state.wm.display, false)
                    });
                let mut parcel = raydo_parcel::Parcel::new();
                {
                    use raydo_wm::codec::ParcelCodec;
                    insets.write_to_parcel(&mut parcel).map_err(|e| {
                        crate::error::ServiceError::Internal(format!(
                            "InsetsState.writeToParcel: {e}"
                        ))
                    })?;
                }
                parcel.set_data_position(0);
                let payload =
                    crate::parcelable::read_payload("android.view.InsetsState", &mut parcel)?;
                vec![
                    Value::Bool(true),
                    Value::Cond {
                        present: true,
                        values: vec![Value::Parcelable(payload)],
                    },
                ]
            }
            "attachWindowContextToDisplayArea" => {
                let Some(Value::Binder(Some(_))) = args.first() else {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "clientToken must not be null!",
                    ));
                };
                let display = args.get(2).and_then(Value::as_int).unwrap_or(0);
                if display != state.wm.display.id {
                    vec![Value::TypedObject(crate::value::Parcelable::Null)]
                } else {
                    let config = state.wm.merged_configuration().merged;
                    vec![configuration_value(&config)?]
                }
            }
            "attachToDisplayContent" => {
                let Some(Value::Binder(Some(_))) = args.first() else {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "clientToken must not be null!",
                    ));
                };
                let display = args.get(1).and_then(Value::as_int).unwrap_or(0);
                if display != state.wm.display.id {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!(
                            "attachToDisplayContent: trying to attach to a non-existing display:{display}"
                        ),
                    ));
                }
                let config = state.wm.merged_configuration().merged;
                vec![configuration_value(&config)?]
            }
            "attachWindowContextToWindowToken" => {
                let Some(Value::Binder(Some(_))) = args.first() else {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "clientToken must not be null!",
                    ));
                };
                vec![]
            }
            "detachWindowContextFromWindowContainer" => {
                let Some(Value::Binder(Some(_))) = args.first() else {
                    return Err(crate::error::ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "clientToken must not be null!",
                    ));
                };
                vec![]
            }
            // `IWindowManager.openSession(IWindowSessionCallback)` creates a
            // **new** session and answers **that session's** `IWindowSession`
            // binder, exactly like stock `WindowManagerService.openSession`
            // (`new Session(this, callback)`). MPROC5b measured why one shared
            // node cannot work for two processes: the second `openSession`
            // overwrote the first session id and the first process's next
            // `relayout` was refused (`unknown session 2`). A new session
            // record is allocated on every call, exactly like the real WMS.
            "openSession" => {
                let factory = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
                    .ok_or_else(|| {
                        crate::error::ServiceError::Internal(
                            "android.view.IWindowSession cannot be opened: the session factory                              is not installed on the host"
                                .into(),
                        )
                    })?;
                // The factory takes the state lock itself; drop ours first.
                drop(state);
                let binder = factory.open();
                return Ok(CallResult {
                    reply: vec![Value::Binder(Some(binder))],
                    deliveries: Vec::new(),
                });
            }
            // The parcelable-bearing methods are served by `wms_java`.
            _ => return Err(Self::unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// The reply value of a display `Configuration` from the `raydo-wm` codec.
fn configuration_value(
    config: &raydo_wm::codec::Configuration,
) -> crate::error::Result<Value> {
    let mut parcel = raydo_parcel::Parcel::new();
    raydo_wm::codec::ParcelCodec::write_to_parcel(config, &mut parcel).map_err(|error| {
        crate::error::ServiceError::Internal(format!(
            "Configuration.writeToParcel: {error}"
        ))
    })?;
    parcel.set_data_position(0);
    Ok(Value::Parcelable(crate::parcelable::read_payload(
        "android.content.res.Configuration",
        &mut parcel,
    )?))
}

/// Add the `window` service name and a `WmsService` entry to the standard host.
///
/// Kept in this module so `registry` only needs the one-line call; the shared
/// state is returned so the runtime's transport can drive the same object.
pub fn install(host: &mut crate::host::ServiceHost) -> Arc<Mutex<WmsState>> {
    install_with_insets(host, None).state
}

/// What [`install_with_insets`] hands the registry: the shared state and the
/// slot the per-call session factory goes into once the pieces a session needs
/// (the `IWindowId` node, the compositor, the input producer) are installed.
#[derive(Clone, Debug)]
pub struct WmsInstall {
    /// The state machine every `IWindowSession` node serves.
    pub state: Arc<Mutex<WmsState>>,
    /// The session-factory slot (`registry` fills it).
    pub sessions: Arc<Mutex<Option<crate::window_session::SessionFactory>>>,
}

/// W7b: [`install`] with an explicitly chosen app-window inset model.
///
/// `None` keeps the process environment / build default. Tests that pin the
/// pre-W7 carved wire geometry use `Some(InsetsMode::Carve)` instead of
/// mutating the process environment (which is not thread-safe).
pub fn install_with_insets(
    host: &mut crate::host::ServiceHost,
    insets: Option<InsetsMode>,
) -> WmsInstall {
    let state = Arc::new(Mutex::new(match insets {
        Some(mode) => WmsState::new_with_insets(mode),
        None => WmsState::new(),
    }));
    let sessions: Arc<Mutex<Option<crate::window_session::SessionFactory>>> =
        Arc::new(Mutex::new(None));
    if let Some(wake) = host.delivery_wake() {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attach_delivery_wake(wake);
    }
    let factory_state = Arc::clone(&state);
    let factory_sessions = Arc::clone(&sessions);
    host.register("window", "android.view.IWindowManager", move |w| {
        Box::new(WmsService::new(
            Arc::clone(&factory_state),
            w,
            Arc::clone(&factory_sessions),
        )) as Box<dyn ServiceObject>
    });
    WmsInstall { state, sessions }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_inset_model_is_report() {
        // ADR-0026 decision 6: phone-like edge-to-edge is the build default.
        assert_eq!(DEFAULT_INSETS_MODE, InsetsMode::Report);
    }

    #[test]
    fn report_model_gives_the_app_the_full_display() {
        let mut st = WmsState::new_with_insets(InsetsMode::Report);
        let add = st
            .add_to_display_as_user(BinderId(0x12), app_params(), 0)
            .unwrap();
        assert_eq!(add.result, ADD_OKAY);
        assert_eq!(add.out_frame, RectI::new(0, 0, 1080, 2400));
        assert_eq!(
            add.insets_state
                .visible_insets_for(inset_type::STATUS_BAR)
                .top,
            128,
            "report model still reports the status bar"
        );
    }
    use raydo_wm::codec::inset_type;
    use raydo_wm::geom::RectI;
    use raydo_wm::wms::{ADD_BAD_APP_TOKEN, ADD_OKAY, RELAYOUT_RES_FIRST_TIME};

    fn app_params() -> LayoutParams {
        LayoutParams::application("dev.acos.fixtures.helloviews", "MainActivity")
    }

    #[test]
    fn add_relayout_and_finish_drawing_are_recorded() {
        // The pre-W7 carved frame, pinned explicitly: the build default is
        // `report` since W7b (ADR-0026 decision 6), and this test asserts the
        // frozen carve geometry.
        let mut st = WmsState::new_with_insets(InsetsMode::Carve);
        let add = st
            .add_to_display_as_user(BinderId(0x11), app_params(), 0)
            .unwrap();
        assert_eq!(add.result, ADD_OKAY);
        assert_eq!(add.out_frame, RectI::new(0, 128, 1080, 2337));
        assert_eq!(
            add.insets_state
                .visible_insets_for(inset_type::STATUS_BAR)
                .top,
            128,
            "status bar inset"
        );
        assert_eq!(
            add.insets_state
                .visible_insets_for(inset_type::NAVIGATION_BAR)
                .bottom,
            63,
            "nav bar inset"
        );

        let first = st.relayout(add.window, app_params(), -1).unwrap();
        let second = st.relayout(add.window, app_params(), -1).unwrap();
        assert_eq!(first.frames.frame, second.frames.frame);
        assert_eq!(first.surface.handle, second.surface.handle);
        assert_ne!(first.result & RELAYOUT_RES_FIRST_TIME, 0);
        assert_eq!(second.result & RELAYOUT_RES_FIRST_TIME, 0);

        assert_eq!(st.frames_published, 0);
        st.finish_drawing(add.window, 0).unwrap();
        assert_eq!(st.finish_drawing_count, 1);
        assert_eq!(
            st.frames_published, 0,
            "finishDrawing alone must not publish a frame"
        );
        st.note_buffer_submitted();
        assert_eq!(st.frames_published, 1);
    }

    #[test]
    fn get_window_insets_returns_the_display_insets_state() {
        let state = Arc::new(Mutex::new(WmsState::new_with_insets(InsetsMode::Report)));
        let mut svc = WmsService::new(
            Arc::clone(&state),
            Wiring::default(),
            Arc::new(Mutex::new(None)),
        );
        let method = MethodInfo {
            name: "getWindowInsets".to_string(),
            signature: "(ILandroid/os/IBinder;Landroid/view/InsetsState;)Z".to_string(),
            return_type: "Z".to_string(),
            code: 113,
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        };
        let out = svc
            .call(
                "android.view.IWindowManager",
                &method,
                &[Value::Int(0), Value::Binder(Some(BinderId(0x21)))],
            )
            .expect("getWindowInsets must answer");
        assert_eq!(out.reply[0], Value::Bool(true));
        let Value::Cond { present, values } = &out.reply[1] else {
            panic!("expected conditional InsetsState reply");
        };
        assert!(present);
        let Value::Parcelable(payload) = &values[0] else {
            panic!("expected parcelable InsetsState");
        };
        assert_eq!(payload.class(), Some("android.view.InsetsState"));
        let fields = payload.fields().expect("ordered InsetsState fields");
        assert_eq!(fields.len(), 7);
        let Value::Parcelable(display_frame) = &fields[0] else {
            panic!("expected display frame Rect");
        };
        assert_eq!(
            display_frame.fields(),
            Some(&[
                Value::Int(0),
                Value::Int(0),
                Value::Int(1080),
                Value::Int(2400)
            ][..])
        );

        let err = svc
            .call(
                "android.view.IWindowManager",
                &method,
                &[Value::Int(7), Value::Binder(None)],
            )
            .expect_err("unknown display must not report success");
        assert!(matches!(
            err,
            crate::error::ServiceError::BadRequest { .. }
        ));
    }

    #[test]
    fn attach_window_context_returns_the_display_configuration() {
        let state = Arc::new(Mutex::new(WmsState::new_with_insets(InsetsMode::Report)));
        let mut svc = WmsService::new(
            Arc::clone(&state),
            Wiring::default(),
            Arc::new(Mutex::new(None)),
        );
        let method = MethodInfo {
            name: "attachWindowContextToDisplayArea".to_string(),
            signature: "(Landroid/os/IBinder;IILandroid/os/Bundle;)Landroid/content/res/Configuration;".to_string(),
            return_type: "Landroid/content/res/Configuration;".to_string(),
            code: 123,
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        };
        let out = svc
            .call(
                "android.view.IWindowManager",
                &method,
                &[
                    Value::Binder(Some(BinderId(0x51))),
                    Value::Int(2),
                    Value::Int(0),
                    Value::Bundle(None),
                ],
            )
            .expect("attachWindowContextToDisplayArea must answer");
        let Value::Parcelable(payload) = &out.reply[0] else {
            panic!("expected parcelable Configuration");
        };
        assert_eq!(payload.class(), Some("android.content.res.Configuration"));
        let fields = payload.fields().expect("ordered Configuration fields");
        let Value::Int(density) = fields[18] else {
            panic!("densityDpi");
        };
        assert_eq!(density, raydo_wm::display::DENSITY_DPI as i32);

        let err = svc
            .call(
                "android.view.IWindowManager",
                &method,
                &[
                    Value::Binder(None),
                    Value::Int(2),
                    Value::Int(0),
                    Value::Bundle(None),
                ],
            )
            .expect_err("a null clientToken must be refused");
        assert!(matches!(
            err,
            crate::error::ServiceError::Android { code, .. }
                if code == crate::exception::EX_ILLEGAL_ARGUMENT
        ));
    }

    #[test]
    fn open_session_returns_a_fresh_session_binder() {
        let mut st = WmsState::new();
        let a = st.session_binder();
        let b = st.open_session();
        assert_ne!(a, b);
        assert_eq!(st.session_binder(), b);
        assert_eq!(st.sessions.len(), 2, "both sessions stay open");
    }

    /// MPROC5c, the MPROC5b failure as a test: with one session per
    /// `openSession`, a window belongs to the session that added it, so a
    /// `relayout` that arrives on **another** session is refused instead of
    /// being validated against a shared "last session".
    #[test]
    fn a_second_session_cannot_relayout_the_first_ones_window() {
        let mut st = WmsState::new();
        let first = st.current;
        let add = st
            .add_to_display_as_user_for(first, BinderId(0x21), app_params(), 0)
            .unwrap();
        assert_eq!(add.result, ADD_OKAY);
        let second = st.allocate_session();
        assert!(
            matches!(
                st.relayout_with_requested_for(second, add.window, app_params(), -1, -1, 0),
                Err(WmError::UnknownSession(s)) if s == second
            ),
            "proc-b's relayout of proc-a's window must be refused (MPROC5b: unknown session 2)"
        );
        // ... while the owning session's own relayout is served.
        st.relayout_with_requested_for(first, add.window, app_params(), -1, -1, 0)
            .expect("the owning session relayouts its own window");
        // Every other window operation is validated the same way.
        assert!(matches!(
            st.remove_for(second, add.window),
            Err(WmError::UnknownSession(s)) if s == second
        ));
        assert!(matches!(
            st.finish_drawing_for(second, add.window, 0),
            Err(WmError::UnknownSession(s)) if s == second
        ));
    }

    /// MPROC5c: a session death drops that session's windows — and only those.
    #[test]
    fn closing_a_session_drops_its_windows_and_keeps_the_others() {
        let mut st = WmsState::new();
        let first = st.current;
        let a = st
            .add_to_display_as_user_for(first, BinderId(0x31), app_params(), 0)
            .unwrap();
        let second = st.allocate_session();
        let b = st
            .add_to_display_as_user_for(second, BinderId(0x32), app_params(), 0)
            .unwrap();
        st.record_session_process(second, 1);
        assert_eq!(st.sessions_of_process(1), vec![second]);
        let closed = st.close_session(second).expect("the session existed");
        assert_eq!(closed.1, vec![b.window]);
        assert!(
            st.wm.windows.contains_key(&a.window),
            "the other session's window stays"
        );
        assert!(matches!(
            st.relayout_for(second, b.window, app_params(), 0),
            Err(WmError::UnknownWindow(w)) if w == b.window
        ));
    }

    #[test]
    fn duplicate_add_is_structured() {
        let mut st = WmsState::new();
        st.add_to_display_as_user(BinderId(7), app_params(), 0)
            .unwrap();
        let dup = st
            .add_to_display_as_user(BinderId(7), app_params(), 0)
            .unwrap();
        assert_eq!(dup.result, raydo_wm::wms::ADD_DUPLICATE_ADD);
        assert!(matches!(
            st.relayout(999, app_params(), -1),
            Err(WmError::UnknownWindow(999))
        ));
    }

    #[test]
    fn null_window_is_bad_app_token() {
        let mut st = WmsState::new();
        let r = st
            .add_to_display_as_user(BinderId(0), app_params(), 0)
            .unwrap();
        assert_eq!(r.result, ADD_BAD_APP_TOKEN);
    }

    #[test]
    fn scalar_window_manager_facts() {
        let st = WmsState::new();
        assert!(st.use_blast());
        assert_eq!(st.current_animator_scale(), 1.0);
        assert!(st.has_navigation_bar(0));
        assert!(st.is_in_touch_mode(0));
    }

    #[test]
    fn ime_mode_visibility_and_overlay_follow_the_display() {
        let mut st = WmsState::new_with_insets(InsetsMode::Report);
        let mut host = crate::host::ServiceHost::new();
        let compositor = crate::surface_client::install(
            &mut host,
            crate::compositor_client::DisplayDescriptor::reference(),
        );
        st.set_compositor(Arc::clone(&compositor));
        st.add_to_display_as_user(BinderId(0x71), app_params(), 0)
            .unwrap();
        assert!(!st.ime_consumes_point(540.0, 1800.0));
        st.set_ime_visible(true).unwrap();
        assert!(st.ime_consumes_point(540.0, 1800.0));
        assert!(!st.ime_consumes_point(540.0, 1500.0));
        assert!(!st.ime_consumes_point(-1.0, 1800.0));
        {
            let surface = compositor.lock().unwrap();
            let overlays: Vec<_> = surface
                .layers()
                .filter(|layer| layer.name == "raydo-ime-overlay")
                .collect();
            assert_eq!(overlays.len(), 1);
            assert_eq!((overlays[0].width, overlays[0].height), (1080, 883));
            assert_eq!(overlays[0].placement.unwrap().y, 1517);
            assert!(overlays[0].latest.is_some());
        }
        let toolbar = st.set_ime_mode("toolbar").unwrap();
        assert_eq!(toolbar.bars.ime_visible.height(), 126);
        assert!(st.ime_consumes_point(540.0, 2300.0));
        assert!(!st.ime_consumes_point(540.0, 1800.0));
        {
            let surface = compositor.lock().unwrap();
            let overlays: Vec<_> = surface
                .layers()
                .filter(|layer| layer.name == "raydo-ime-overlay")
                .collect();
            assert_eq!(overlays.len(), 1);
            assert_eq!((overlays[0].width, overlays[0].height), (1080, 126));
            assert_eq!(overlays[0].placement.unwrap().y, 2274);
        }
        assert!(st.set_ime_mode("bogus").is_err());
        assert_eq!(st.display().ime_toolbar, true);
        let full = st.set_ime_mode("phone").unwrap();
        assert!(!full.ime_toolbar);
        assert_eq!(full.bars.ime_visible.height(), 883);
        assert!(st.ime_consumes_point(540.0, 1800.0));
        st.set_ime_visible(false).unwrap();
        assert!(!st.ime_consumes_point(540.0, 1800.0));
        assert!(compositor
            .lock()
            .unwrap()
            .layers()
            .all(|layer| layer.name != "raydo-ime-overlay"));
    }

    #[test]
    fn live_locale_and_density_update_display_state() {
        let mut st = WmsState::new_with_insets(InsetsMode::Carve);
        assert_eq!(st.locale(), None);
        assert_eq!(st.display().density_dpi, 420);
        assert_eq!(st.facts.density_dpi, 420);

        let dense = st.set_density(320);
        assert_eq!(dense.density_dpi, 320);
        assert_eq!(st.display().density_dpi, 320);
        assert_eq!(st.facts.density_dpi, 320);
        let cfg = st.wm.merged_configuration();
        assert_eq!(cfg.global.density_dpi, 320);
        assert_eq!(cfg.global.screen_width_dp, 540);
        assert_eq!(cfg.global.screen_height_dp, 1200);

        st.set_density(420);
        assert_eq!(st.display().density_dpi, 420);
        assert_eq!(st.facts.density_dpi, 420);
        assert_eq!(st.wm.merged_configuration().global.density_dpi, 420);

        st.set_locale(Some("ar-EG".to_string()));
        assert_eq!(st.locale(), Some("ar-EG"));
        let cfg = st.wm.merged_configuration();
        assert_eq!(cfg.global.locale_list.as_deref(), Some("ar-EG"));
        assert!(cfg.global.user_set_locale);
        assert_eq!(cfg.global.screen_layout & 0xc0, 0x80, "RTL layout direction");

        st.set_locale(None);
        assert_eq!(st.locale(), None);
        let cfg = st.wm.merged_configuration();
        assert_eq!(cfg.global.locale_list.as_deref(), Some("en-US"));
        assert!(!cfg.global.user_set_locale);
        assert_eq!(cfg.global.screen_layout, REFERENCE_SCREEN_LAYOUT);
    }
}

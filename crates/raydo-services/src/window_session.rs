//! `android.view.IWindowSession` served by the `ServiceHost` itself (W1).
//!
//! `ViewRootImpl`'s constructor calls `IWindowManager.openSession` once and then
//! every window operation of the launch goes through the returned
//! `IWindowSession`. P4c §5 recorded the wall: the `window` service answered
//! `openSession` with `UNSUPPORTED_ANDROID_API`, because the session binder
//! `raydo-wm` allocates is an id the `ServiceHost` does not know.
//!
//! This module makes the session a real host node:
//!
//! * `registry::install` registers it with [`ServiceHost::register_dynamic`]
//!   under the descriptor `android.view.IWindowSession`, so the binder the
//!   `openSession` reply carries is routable back into this process;
//! * [`WindowSessionService`] answers the transactions `ViewRootImpl` makes, in
//!   the **image's** argument/reply order (see [`codes`]);
//! * the shared [`WmsState`] is the same one the `window` service uses, so the
//!   policy is still `raydo-wm`'s.
//!
//! # Why `raw_transact` and not the decoded `WireOp` engine
//!
//! `addToDisplayAsUser`/`relayout` carry `WindowManager$LayoutParams`,
//! `InsetsState`, `InsetsSourceControl$Array`, `ClientWindowFrames`,
//! `MergedConfiguration` and `SurfaceControl` inline. Their byte layouts are
//! transcribed in [`raydo_wm::codec`] (DEX-derived, `results/wm/`); re-encoding
//! them through the flat value engine here would be a second, weaker source of
//! truth. `raw_transact` reads and writes the parcel directly with those
//! codecs, exactly like `raydo-runtime`'s `wms_java` (the VM path that has been
//! serving the same interface) — the shapes are the same because both use
//! `raydo_wm::codec`.
//!
//! # Evidence for the wire shapes
//!
//! Every order below was read out of the **image's** generated stub
//! (`classes4.dex` `Landroid/view/IWindowSession$Stub$Proxy;`, disassembled with
//! `cargo run -p raydo-dex --example dexdump`). The transaction codes are the
//! image's, which is one behind the `android-14.0.0_r75` AIDL for the tail of
//! the interface (`grantInputChannel` is 35, not 36; `clearTouchableRegion` is
//! 40, not 41; the image additionally has `transferEmbeddedTouchFocusToHost`),
//! so a table transcribed from the tag alone would dispatch one method off.
//! [`codes`] records the image values.
//!
//! # What is deliberately not real
//!
//! * `relayout`'s `outSurfaceControl` is a **structural placeholder**: the body
//!   is the exact `SurfaceControl` shape (`String8 name`, `width`, `height`,
//!   presence, 8-byte handle) but the handle is not a SurfaceFlinger layer —
//!   no `SurfaceControl$Transaction` is ever applied to it, and the pixel path
//!   still comes from the Raydo renderer, not from a buffer the app queued. What
//!   the real thing needs (a `SurfaceControl` owned by a compositor, a
//!   `Transaction` applier and the vsync/`finishDrawing` handshake) is W-R's
//!   surface/vsync architecture, not designed here.
//! * `setInsets`' `Region` is not decoded (native-backed body, last argument,
//!   oneway); the window's touchable region is not modelled by `raydo-wm` V1.
//! * `relayout`'s trailing `out Bundle` (the sync-seq channel) is written null:
//!   Raydo has no surface sync group, and the framework treats null as "no
//!   sync".

#[path = "input_dispatch.rs"]
pub mod input_dispatch;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};
use raydo_wm::callbacks::{PendingCallback, WmCallback, IWINDOW_DESCRIPTOR};
use raydo_wm::codec::{LayoutParams, ParcelCodec};
use raydo_wm::geom::RectI;
use raydo_wm::wms::{AddWindowResult, RelayoutResult};

use crate::error::{Result as SResult, ServiceError};
use crate::host::{PendingDelivery, ServiceObject, UnsupportedNote};
use crate::wms::WmsState;

/// The `IWindowSession` transaction codes of the **API-34 image**
/// (`classes4.dex`, `IWindowSession$Stub$Proxy`).
pub mod codes {
    /// `addToDisplay(IWindow, LayoutParams, viewVisibility, layerStackId,
    /// requestedVisibleTypes, out InputChannel, out InsetsState,
    /// out InsetsSourceControl.Array, out Rect, out float[])` → `int`.
    pub const ADD_TO_DISPLAY: u32 = 1;
    /// Same as [`ADD_TO_DISPLAY`] plus a `userId`.
    pub const ADD_TO_DISPLAY_AS_USER: u32 = 2;
    /// `addToDisplayWithoutInputChannel` → `int`.
    pub const ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL: u32 = 3;
    /// `remove(IBinder clientToken)` (oneway at the Java level, request has a reply).
    pub const REMOVE: u32 = 4;
    /// `relayout(...)` → `int`.
    pub const RELAYOUT: u32 = 5;
    /// `relayoutAsync(...)` (oneway).
    pub const RELAYOUT_ASYNC: u32 = 6;
    /// `outOfMemory(IWindow)` → `boolean`.
    pub const OUT_OF_MEMORY: u32 = 7;
    /// `setInsets(IWindow, touchableInsets, Rect, Rect, Region)` (oneway).
    pub const SET_INSETS: u32 = 8;
    /// `finishDrawing(IWindow, SurfaceControl.Transaction, seqId)` (oneway).
    pub const FINISH_DRAWING: u32 = 9;
    /// `performHapticFeedback(effectId, always[, fromIme])` → `boolean`.
    pub const PERFORM_HAPTIC_FEEDBACK: u32 = 10;
    /// `performHapticFeedbackAsync` (oneway).
    pub const PERFORM_HAPTIC_FEEDBACK_ASYNC: u32 = 11;
    /// `performDrag(IWindow, flags, SurfaceControl, touchSource, x, y, thumbX,
    /// thumbY, ClipData)` → `IBinder`.
    pub const PERFORM_DRAG: u32 = 12;
    /// `dropForAccessibility(IWindow, x, y)` → `boolean`.
    pub const DROP_FOR_ACCESSIBILITY: u32 = 13;
    /// `reportDropResult(IWindow, consumed)` (oneway).
    pub const REPORT_DROP_RESULT: u32 = 14;
    /// `cancelDragAndDrop(IBinder dragToken, skipAnimation)` (oneway).
    pub const CANCEL_DRAG_AND_DROP: u32 = 15;
    /// `dragRecipientEntered(IWindow)` (oneway).
    pub const DRAG_RECIPIENT_ENTERED: u32 = 16;
    /// `dragRecipientExited(IWindow)` (oneway).
    pub const DRAG_RECIPIENT_EXITED: u32 = 17;
    /// `setWallpaperPosition(IBinder windowToken, x, y, xStep, yStep)` (oneway).
    pub const SET_WALLPAPER_POSITION: u32 = 18;
    /// `setWallpaperZoomOut(IBinder windowToken, scale)` (oneway).
    pub const SET_WALLPAPER_ZOOM_OUT: u32 = 19;
    /// `setShouldZoomOutWallpaper(IBinder windowToken, shouldZoom)` (oneway).
    pub const SET_SHOULD_ZOOM_OUT_WALLPAPER: u32 = 20;
    /// `wallpaperOffsetsComplete(IBinder window)` (oneway).
    pub const WALLPAPER_OFFSETS_COMPLETE: u32 = 21;
    /// `setWallpaperDisplayOffset(IBinder windowToken, x, y)` (oneway).
    pub const SET_WALLPAPER_DISPLAY_OFFSET: u32 = 22;
    /// `sendWallpaperCommand(IBinder window, action, x, y, z, extras, sync)`
    /// → `Bundle`.
    pub const SEND_WALLPAPER_COMMAND: u32 = 23;
    /// `wallpaperCommandComplete(IBinder window, result)` (oneway).
    pub const WALLPAPER_COMMAND_COMPLETE: u32 = 24;
    /// `onRectangleOnScreenRequested(IBinder token, Rect rectangle)` (oneway).
    pub const ON_RECTANGLE_ON_SCREEN_REQUESTED: u32 = 25;
    /// `getWindowId(IBinder window)` → `IWindowId`.
    pub const GET_WINDOW_ID: u32 = 26;
    /// `pokeDrawLock(IBinder window)`.
    pub const POKE_DRAW_LOCK: u32 = 27;
    /// `updateRequestedVisibleTypes(IWindow, int)` (oneway).
    pub const UPDATE_REQUESTED_VISIBLE_TYPES: u32 = 32;
    /// `reportSystemGestureExclusionChanged(IWindow, List<Rect>)` (oneway).
    pub const REPORT_SYSTEM_GESTURE_EXCLUSION_CHANGED: u32 = 33;
    /// `reportKeepClearAreasChanged(IWindow, List<Rect>, List<Rect>)` (oneway).
    pub const REPORT_KEEP_CLEAR_AREAS_CHANGED: u32 = 34;
    /// `setOnBackInvokedCallbackInfo(IWindow, OnBackInvokedCallbackInfo)` (oneway).
    pub const SET_ON_BACK_INVOKED_CALLBACK_INFO: u32 = 39;
    /// `clearTouchableRegion(IWindow)`.
    pub const CLEAR_TOUCHABLE_REGION: u32 = 40;
    /// `cancelDraw(IWindow)` → `boolean`.
    pub const CANCEL_DRAW: u32 = 41;
}

/// The descriptor every transaction of this interface carries.
pub const DESCRIPTOR: &str = "android.view.IWindowSession";

/// A window left or entered the layer stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowStackChange {
    /// `addToDisplayAsUser` created the window (`ADD_OKAY`).
    Added(u64),
    /// `remove` dropped the window.
    Removed(u64),
}

/// The sink a session installs so another system component (the accessibility
/// module) learns about window-stack changes the way AOSP's
/// `AccessibilityWindowManager` does — one event per added/removed window.
///
/// It is called **after** the window-manager state lock is released: the sink
/// takes its own state lock and builds deliveries, and holding the window
/// state across that would order the two locks against
/// `A11yState::window_snapshot` (which takes them the other way round). See
/// `results/handoff/MODA11Y6/README.md` §1.
///
/// It returns the deliveries the change owes the guest; the session hands them
/// to the host through [`ServiceObject::drain_raw_deliveries`].
pub type WindowStackSink =
    std::sync::Arc<dyn Fn(WindowStackChange) -> Vec<PendingDelivery> + Send + Sync>;

/// One `IWindow` callback body as a delivery, when it is an in-process IME
/// show/hide callback.
///
/// One encoder for both drains: the `IWindowSession` object returns these after
/// one of its own transactions, and the IME manager returns them right after
/// the `showSoftInput`/`hideSoftInput` transaction that caused them. The IME's
/// *hide* is driven by a key on the input channel (no transaction of its own),
/// so the binder peer also drains this queue on its idle tick.
pub fn ime_inset_delivery(pc: &PendingCallback) -> Option<PendingDelivery> {
    let is_ime_insets = matches!(
        pc.callback,
        WmCallback::InsetsControlChanged { ime: true, .. }
            | WmCallback::ShowInsets { from_ime: true, .. }
            | WmCallback::HideInsets { from_ime: true, .. }
            | WmCallback::Resized { ime: true, .. }
    );
    if !is_ime_insets || pc.window == 0 {
        return None;
    }
    let data = match pc.callback.to_parcel() {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "{DESCRIPTOR}: IME insets callback for window {}: {e}",
                pc.window
            );
            return None;
        }
    };
    if std::env::var_os("RAYDO_W6_CALLBACKS").is_some() {
        eprintln!(
            "RAYDOW6 deliver {IWINDOW_DESCRIPTOR}.{} code={} → window {:#x}",
            pc.callback.method(),
            pc.callback.code(),
            pc.window
        );
    }
    Some(PendingDelivery {
        target: BinderId(pc.window),
        interface: IWINDOW_DESCRIPTOR.to_string(),
        code: pc.callback.code(),
        method: pc.callback.method().to_string(),
        data,
    })
}

/// Pop and encode every queued in-process IME insets callback.
///
/// Non-IME callbacks are put back untouched (delivering those from the
/// add/relayout path is the W5 §5.1 problem, not this module's).
pub fn take_ime_insets_deliveries(wms: &mut WmsState) -> Vec<PendingDelivery> {
    let mut kept = Vec::new();
    let mut out = Vec::new();
    while let Some(pc) = wms.wm.callbacks.pop() {
        match ime_inset_delivery(&pc) {
            Some(delivery) => out.push(delivery),
            None => kept.push(pc),
        }
    }
    for pc in kept {
        wms.wm.callbacks.push(pc.window, pc.callback);
    }
    out
}

/// The host node behind `IWindowManager.openSession`.
///
/// One instance per `ServiceHost`; it shares the [`WmsState`] with the `window`
/// service, so `addToDisplayAsUser` here and `relayout` there see the same
/// windows.
pub struct WindowSessionService {
    state: Arc<Mutex<WmsState>>,
    /// The `raydo-wm` session **this node** serves.
    ///
    /// Stock `WindowManagerService.openSession` creates one `Session` per call
    /// and every later operation is validated against it
    /// (`windowForClientLocked`). MPROC5c creates one node per call too, so this
    /// id — not a shared "last session" — is what every handler passes to
    /// `raydo-wm`, and a `relayout` for another process's window is refused
    /// because it arrived on the wrong node.
    session: raydo_wm::wms::SessionId,
    /// The `IWindowId` binder `getWindowId` answers with (registered as an aux
    /// binder so it is routable rather than a fabricated id).
    window_id_binder: BinderId,
    /// The compositor-client registry `relayout` binds the window's
    /// `SurfaceControl` to (W5). `None` keeps the W3 placeholder body — that is
    /// the state of a host with no compositor installed.
    compositor: Option<Arc<Mutex<crate::surface_client::SurfaceState>>>,
    /// Windows whose `IWindow.dispatchAppVisibility(true)` has already been
    /// handed to the peer (W6). One delivery per window: the callback queue is
    /// re-populated by every window operation, and a second `true` would just
    /// re-traverse.
    visibility_delivered: HashSet<u64>,
    /// `IWindow` callbacks the queue produced but this slice does not deliver
    /// yet (W5 §5.1: `resized(reportDraw)` from the relayout path and the
    /// image-less code 17 must not be put on the wire). Counted so a silent
    /// drop can be measured.
    callbacks_deferred: usize,
    /// I2: the one authoritative `InputChannel` producer for this host. When
    /// present, `addToDisplayAsUser` writes *this* registry's client fd (not
    /// `raydo-wm`'s private channel), publishes the real FOCUS/TOUCH_MODE
    /// state, and `relayout` wakes the env-driven injector.
    input: Option<input_dispatch::InputHost>,
    /// Who hears about window-stack changes (the accessibility module).
    window_changes: Option<WindowStackSink>,
    /// Deliveries a window-stack change produced, waiting for
    /// [`ServiceObject::drain_raw_deliveries`].
    window_change_deliveries: Vec<PendingDelivery>,
    /// The session's activity manager state, told when an activity window draws.
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
    /// The host's binder-owner table, so the first `addToDisplayAsUser` can
    /// record which app process this session belongs to (stock
    /// `Session.mClientPid`, which AOSP reads from `Binder.getCallingPid`).
    owners: Option<crate::host::NodeRegistrar>,
    /// Non-fatal unsupported-API notes for the peer evidence log.
    unsupported_notes: Vec<UnsupportedNote>,
}

impl std::fmt::Debug for WindowSessionService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowSessionService")
            .field("window_id", &self.window_id_binder)
            .field("visibility_delivered", &self.visibility_delivered.len())
            .field("callbacks_deferred", &self.callbacks_deferred)
            .field("input", &self.input.as_ref().map(|h| h.is_active()))
            .finish()
    }
}

impl WindowSessionService {
    /// Build the session node around shared `raydo-wm` state, serving `session`.
    #[must_use]
    pub fn new(
        state: Arc<Mutex<WmsState>>,
        session: raydo_wm::wms::SessionId,
        window_id_binder: BinderId,
    ) -> Self {
        Self {
            state,
            session,
            window_id_binder,
            compositor: None,
            visibility_delivered: HashSet::new(),
            callbacks_deferred: 0,
            input: None,
            window_changes: None,
            window_change_deliveries: Vec::new(),
            atms: None,
            owners: None,
            unsupported_notes: Vec::new(),
        }
    }

    /// Report activity window draws to the session's activity manager.
    #[must_use]
    pub fn with_atms(mut self, atms: Arc<Mutex<crate::atms::AtmsState>>) -> Self {
        self.atms = Some(atms);
        self
    }

    /// The `raydo-wm` session this node serves.
    #[must_use]
    pub fn session(&self) -> raydo_wm::wms::SessionId {
        self.session
    }

    /// Hand the host's binder-owner table to the session (the process this
    /// session's `IWindow`s belong to).
    #[must_use]
    pub fn with_owners(mut self, owners: crate::host::NodeRegistrar) -> Self {
        self.owners = Some(owners);
        self
    }

    /// Install the window-stack sink (the accessibility module's
    /// `TYPE_WINDOWS_CHANGED` producer).
    #[must_use]
    pub fn with_window_changes(mut self, sink: WindowStackSink) -> Self {
        self.window_changes = Some(sink);
        self
    }

    /// Install or replace the window-stack sink on a node a host already
    /// registered (`ServiceHost::dynamic_object_mut`). A test does this to
    /// model a sink that stalls; production installs it once through
    /// [`Self::with_window_changes`].
    pub fn set_window_changes(&mut self, sink: WindowStackSink) {
        self.window_changes = Some(sink);
    }

    /// Tell the sink about a stack change and keep the deliveries it produced.
    ///
    /// Must be called with `self.state`'s guard **dropped**: the sink reads the
    /// accessibility state, whose `window_snapshot` takes the window-manager
    /// state, so calling it under the guard would order the locks the other
    /// way round.
    fn notify_window_change(&mut self, change: WindowStackChange) {
        let Some(sink) = self.window_changes.clone() else {
            return;
        };
        let deliveries = sink(change);
        if !deliveries.is_empty() {
            self.window_change_deliveries.extend(deliveries);
        }
    }

    /// I2: hand I1's producer registry to the session. Without this call the
    /// W2 fd path is unchanged (unit fixtures without a producer).
    #[must_use]
    pub fn with_input(mut self, input: input_dispatch::InputHost) -> Self {
        self.input = Some(input);
        self
    }

    /// Serve `relayout` with a real compositor behind it (W5).
    ///
    /// Without this the reply's `SurfaceControl` carries W3's placeholder
    /// binders; with it, the control names the compositor's
    /// `ISurfaceComposerClient` node and a layer handle that
    /// `createSurface`/`setTransactionState` resolve in that registry.
    #[must_use]
    pub fn with_compositor(
        mut self,
        compositor: Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> Self {
        self.compositor = Some(compositor);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WmsState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn unsupported(code: u32) -> ServiceError {
        ServiceError::UnsupportedAndroidApi {
            interface: DESCRIPTOR.to_string(),
            code,
            method: method_name(code).unwrap_or_else(|| format!("code {code}")),
        }
    }
}

/// The method name for a code, from the `raydo-aidl` table (`None` when the
/// table has no entry — the caller then reports `code N`).
#[must_use]
pub fn method_name(code: u32) -> Option<String> {
    raydo_aidl::lookup(DESCRIPTOR, code).map(|m| m.name.clone())
}

// ---------------------------------------------------------------------------
// Reads (the order the image's proxy writes)
// ---------------------------------------------------------------------------

fn perr(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(format!("{DESCRIPTOR}: parcel: {e}"))
}

/// An `raydo-wm` policy error: the host turns this into a structured
/// `WM_*` failure for the guest, never a silent success.
fn werr(e: raydo_wm::error::WmError) -> ServiceError {
    ServiceError::Internal(format!("{DESCRIPTOR}: {e}"))
}

/// `Parcel.writeTypedObject(LayoutParams)`: presence marker, then the body.
fn read_layout_params(data: &mut Parcel) -> SResult<Option<LayoutParams>> {
    if data.read_int32().map_err(perr)? == 0 {
        return Ok(None);
    }
    LayoutParams::read_from_parcel(data)
        .map(Some)
        .map_err(|e| ServiceError::Internal(format!("{DESCRIPTOR}: LayoutParams: {e}")))
}

/// `Parcel.writeTypedObject(Rect)`: presence marker, then four ints.
fn read_rect(data: &mut Parcel) -> SResult<Option<RectI>> {
    if data.read_int32().map_err(perr)? == 0 {
        return Ok(None);
    }
    RectI::read_from_parcel(data)
        .map(Some)
        .map_err(|e| ServiceError::Internal(format!("{DESCRIPTOR}: Rect: {e}")))
}

/// `writeTypedList(List<Rect>)`: count, then one typed `Rect` per element.
fn skip_typed_rect_list(data: &mut Parcel) -> SResult<()> {
    let count = data.read_int32().map_err(perr)?;
    for _ in 0..count.max(0) {
        let _ = read_rect(data)?;
    }
    Ok(())
}

fn read_window(data: &mut Parcel) -> SResult<Option<BinderId>> {
    data.read_strong_binder().map_err(perr)
}

fn read_typed_surface_control(
    data: &mut Parcel,
) -> SResult<Option<raydo_wm::codec::SurfaceControlInfo>> {
    if data.read_int32().map_err(perr)? == 0 {
        return Ok(None);
    }
    raydo_wm::codec::SurfaceControlInfo::read_from_parcel(data)
        .map(Some)
        .map_err(|e| ServiceError::Internal(format!("{DESCRIPTOR}: SurfaceControl: {e}")))
}

/// Read a `writeTypedObject(Bundle)` request field: presence marker plus the
/// bundle body when present.
fn skip_typed_bundle(data: &mut Parcel) -> SResult<()> {
    if data.read_int32().map_err(perr)? != 0 {
        let _ = crate::parcelable::read_bundle(data)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Writes (the order the image's proxy reads)
// ---------------------------------------------------------------------------

/// `Parcel.writeTypedObject` for an out parcelable: `1` + body, or `0`.
fn present<T: ParcelCodec>(reply: &mut Parcel, value: Option<&T>) -> SResult<()> {
    match value {
        Some(v) => {
            reply.write_int32(1);
            v.write_to_parcel(reply)
                .map_err(|e| ServiceError::Internal(format!("{DESCRIPTOR}: {}: {e}", T::NAME)))
        }
        None => {
            reply.write_int32(0);
            Ok(())
        }
    }
}

/// `out InputChannel` exactly as the image's AIDL stub + `InputChannel`
/// natives put it on the wire:
///
/// ```text
/// int32  1                 // AIDL `writeTypedObject(InputChannel)` presence
/// int32  1                 // `nativeReadFromParcel`'s `isInitialized`
/// strong binder  token     // `InputChannel::writeToParcel` (libinput.so:0x78d40)
/// String16       name      //   `writeUtf8AsUtf16`
/// file descriptor fd       //   `writeUniqueFileDescriptor`
/// ```
///
/// The order is **not** `name, fd, token`: `InputChannel::readFromParcel`
/// (`libinput.so:0x78dc0`, reached from
/// `android_view_InputChannel_nativeReadFromParcel` which first reads the
/// `isInitialized` int) reads the token binder, then the name, then the
/// descriptor. Writing the name first desynchronises the whole reply at the
/// first native read, which is what made the guest mis-parse the
/// `InsetsState` that follows (`results/art-runtime/L1.md` E2). Evidence:
/// the image's own `IWindowSession$Stub.onTransact` writes
/// `writeTypedObject(inputChannel, flags)` and `libandroid_runtime.so`'s
/// native write calls `InputChannel::writeToParcel` inline.
///
/// The descriptor is a duplicate of the client end of the window's socketpair,
/// so the framework installs an `InputEventReceiver` on a channel the Raydo
/// dispatcher keeps the other end of.
fn write_input_channel(
    state: &mut WmsState,
    input: Option<&input_dispatch::InputHost>,
    add: &AddWindowResult,
    reply: &mut Parcel,
) -> SResult<()> {
    // I2: when the producer registry is installed it is the **only** fd the
    // guest gets; the server end lives in that registry keyed by the window
    // token, so `inject_tap`/`inject_key` can publish on the same socket.
    if let (Some(input), Some(token)) = (input, add.input_channel.token) {
        let result = {
            let mut dispatch = input
                .state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dispatch.write_and_forget(token, reply)
        };
        return result.map_err(|e| {
            ServiceError::Internal(format!("{DESCRIPTOR}: register window input: {e}"))
        });
    }
    let handle = add.input_channel.channel_handle;
    let fd = state
        .wm
        .channels
        .get(handle)
        .and_then(raydo_wm::transport::Channel::duplicate_client_fd);
    // The image's stub creates the `InputChannel` object *before* the call
    // (`new-instance ... InputChannel; <init>()V`) and then writes it with
    // `writeTypedObject`, so the AIDL presence marker is **always** `1`; a
    // channel the server never initialised is written as `isInitialized = 0`
    // (`nativeWriteToParcel`: `parcel->writeInt32(0)`), not as an absent
    // object. That is also the failure path of a rejected add.
    reply.write_int32(1);
    let Some(fd) = fd else {
        reply.write_int32(0); // native `isInitialized`
        return Ok(());
    };
    use std::os::fd::AsFd;
    reply.write_int32(1); // native `isInitialized`
    reply.write_strong_binder_opt(add.input_channel.token);
    reply
        .write_string16_opt(Some(&add.input_channel.name))
        .map_err(perr)?;
    reply.write_file_descriptor(fd.as_fd()).map_err(perr)?;
    Ok(())
}

/// `out float[] sizeCompatScale`.
///
/// An AIDL `out float[]` is **caller-allocated**: the client writes its length in
/// the request (`data.writeInt(array.length)`, visible in
/// `IWindowSession$Stub$Proxy.addToDisplayAsUser` as `array-length`), the stub
/// allocates exactly that many floats, and `Parcel.readFloatArray(val)` throws
/// `RuntimeException("bad array lengths")` unless the reply's count matches
/// `val.length` (`Parcel.java:1719`). So the count is the client's length, not
/// ours: pad with `0.0` / truncate the policy values to it.
fn write_size_compat_scale(reply: &mut Parcel, values: &[f32], client_len: i32) -> SResult<()> {
    // S7: the length is guest-declared; never allocate an attacker-chosen size.
    const MAX_SIZE_COMPAT_SCALE: usize = 8;
    let len = usize::try_from(client_len).unwrap_or(0);
    if len > MAX_SIZE_COMPAT_SCALE {
        return Err(perr(format!(
            "sizeCompatScale length {len} exceeds {MAX_SIZE_COMPAT_SCALE}"
        )));
    }
    let mut out = vec![0.0f32; len];
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = *value;
    }
    reply.write_float_array(Some(&out)).map_err(perr)
}

/// `addToDisplayAsUser`'s reply, in the image's read order:
/// `int result`, then `InputChannel`, `InsetsState`,
/// `InsetsSourceControl$Array`, `Rect attachedFrame` (each typed) and
/// `float[] sizeCompatScale`.
///
/// The image's `onTransact` creates all four out objects before dispatching and
/// writes them unconditionally (`writeTypedObject` + `writeFloatArray`), so the
/// presence markers do not depend on the result: a rejected add still carries a
/// full `InsetsState`/controls body (the values `raydo-wm` returns for the
/// rejection) and an uninitialised channel.
/// The `int` that `addToDisplay*` answers: the result code, plus the touch mode.
fn add_result_code(state: &WmsState, result: i32) -> i32 {
    if result == raydo_wm::wms::ADD_OKAY {
        result
            | raydo_wm::wms::ADD_FLAG_APP_VISIBLE
            | if state.use_blast() {
                raydo_wm::wms::ADD_FLAG_USE_BLAST
            } else {
                0
            }
            | if state.is_in_touch_mode(0) {
                raydo_wm::wms::ADD_FLAG_IN_TOUCH_MODE
            } else {
                0
            }
    } else {
        result
    }
}

fn write_add_result(
    state: &mut WmsState,
    input: Option<&input_dispatch::InputHost>,
    add: &AddWindowResult,
    size_compat_scale_len: i32,
    reply: &mut Parcel,
) -> SResult<()> {
    reply.write_int32(add_result_code(state, add.result));
    write_input_channel(state, input, add, reply)?;
    present(reply, Some(&add.insets_state))?;
    present(reply, Some(&add.insets_controls))?;
    present(reply, Some(&add.out_frame))?;
    write_size_compat_scale(reply, &add.out_float, size_compat_scale_len)
}

/// `relayout`'s reply, in the image's read order: `int result`,
/// `ClientWindowFrames`, `MergedConfiguration`, `SurfaceControl`, `InsetsState`,
/// `InsetsSourceControl$Array` (each typed) and the trailing `Bundle`.
fn write_relayout_result(r: &RelayoutResult, reply: &mut Parcel) -> SResult<()> {
    reply.write_int32(r.result);
    present(reply, Some(&r.frames))?;
    present(reply, Some(&r.merged_configuration))?;
    present(reply, Some(&r.surface))?;
    present(reply, Some(&r.insets_state))?;
    present(reply, Some(&r.insets_controls))?;
    // `out Bundle` (the SyncSeqId channel): null, the framework's own "no sync
    // group" case.
    reply.write_int32(0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Drop guard for `RAYDO_WMS_TRACE`: one `exit` line per transaction, including
/// the early `?` returns, so a line that never completes is visible.
struct RawTransactTrace {
    enabled: bool,
    code: u32,
}

impl Drop for RawTransactTrace {
    fn drop(&mut self) {
        if self.enabled {
            crate::trace::line(format!("RAYDOWMS exit code={}", self.code));
        }
    }
}

impl ServiceObject for WindowSessionService {
    /// The host configures a registered node through this (`sensors` does the
    /// same for its feed); the window-stack sink is installed that way by
    /// `registry::install` and by tests.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> SResult<crate::host::CallResult> {
        // Every method of this interface carries a parcelable payload; none is
        // expressible as decoded values, so the generic path is a structured
        // error naming the interface and method (never a silent default).
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    /// W6: deliver `IWindow.dispatchAppVisibility(true)` to the app.
    ///
    /// The window binder arrived in `addToDisplayAsUser` as the app's own
    /// `IWindow.Stub` (`BinderId` tagged as a Java local binder by the peer), so
    /// a `PendingDelivery` addressed at it becomes a real oneway transaction on
    /// the guest's looper. The callbacks are popped from `raydo-wm`'s queue in the
    /// order the WMS queued them (visibility → focus → insets), but only the
    /// visibility one is put on the wire:
    ///
    /// * `windowFocusChanged` is the replay model's explicit extension (code
    ///   17); the API-34 `IWindow` has no such transaction and its `$Stub` would
    ///   answer a `Transaction failed` for an unknown code;
    /// * `resized(reportDraw=true)`/`insetsControlChanged` are the *post-layout*
    ///   callbacks. Delivering them from the relayout path is the shape that
    ///   hung W5's guest (results/art-runtime/W5.md §5.1), and the first
    ///   traversal does not need them (`mFirst` forces measure/layout/draw).
    ///   They stay counted in `callbacks_deferred` until a slice that can prove
    ///   the ordering ships them.
    ///
    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        std::mem::take(&mut self.unsupported_notes)
    }

    /// The visibility callback is delivered **once per window**, so a queue that
    /// keeps growing across relayouts cannot turn into a traversal storm.
    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        // Window-stack change deliveries (the accessibility events a window
        // add/remove owes the bound service) go out with the window callbacks.
        let mut out = std::mem::take(&mut self.window_change_deliveries);
        let mut pending = Vec::new();
        {
            let mut state = self.lock();
            out.extend(state.take_drag_deliveries());
            while let Some(pc) = state.wm.callbacks.pop() {
                pending.push(pc);
            }
        }
        for pc in pending {
            let method = pc.callback.method();
            let code = pc.callback.code();
            match &pc.callback {
                WmCallback::DispatchAppVisibility { visible: true } => {
                    // W9: the I2 diagnostic hold is gone. It existed because W6's
                    // first traversal blocked the main looper in
                    // `Surface.nativeLockCanvas` (no buffer yet), so an injected
                    // tap would never run. C1 now decodes the real BLAST
                    // transaction and releases buffers, so the first traversal
                    // returns; visibility is delivered while an injection plan is
                    // active and input + frames coexist.
                    // A rejected add (`null` IWindow) has no binder to address.
                    // There is nothing to deliver to, and a fabricated handle
                    // would be a fake callback.
                    if pc.window == 0 {
                        self.callbacks_deferred += 1;
                        continue;
                    }
                    if !self.visibility_delivered.insert(pc.window) {
                        continue;
                    }
                    let data = match pc.callback.to_parcel() {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!(
                                "{DESCRIPTOR}: visibility callback for window {}: {e}",
                                pc.window
                            );
                            continue;
                        }
                    };
                    if std::env::var_os("RAYDO_W6_CALLBACKS").is_some() {
                        eprintln!(
                            "RAYDOW6 deliver {IWINDOW_DESCRIPTOR}.{method} code={code} \
                             → window {:#x}",
                            pc.window
                        );
                    }
                    out.push(PendingDelivery {
                        target: BinderId(pc.window),
                        interface: IWINDOW_DESCRIPTOR.to_string(),
                        code,
                        method: method.to_string(),
                        data,
                    });
                }
                WmCallback::DispatchAppVisibility { visible: false } => {
                    if pc.window == 0 || !self.visibility_delivered.remove(&pc.window) {
                        self.callbacks_deferred += 1;
                        continue;
                    }
                    let data = match pc.callback.to_parcel() {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!(
                                "{DESCRIPTOR}: visibility callback for window {}: {e}",
                                pc.window
                            );
                            continue;
                        }
                    };
                    out.push(PendingDelivery {
                        target: BinderId(pc.window),
                        interface: IWINDOW_DESCRIPTOR.to_string(),
                        code,
                        method: method.to_string(),
                        data,
                    });
                }
                // REL3I: the IME showed/hid. A phone's app learns the soft
                // input changed through these two `IWindow` callbacks
                // (`showInsets`/`hideInsets` for the IMS readiness,
                // `insetsControlChanged` for the control itself) and relayouts
                // from them. They are only queued by the IME path
                // (`WmsState::set_ime_visible`), never by the launch/relayout
                // sequence W5 measured as a hang, so the ordering caveat there
                // does not apply.
                WmCallback::InsetsControlChanged { ime: true, .. }
                | WmCallback::ShowInsets { from_ime: true, .. }
                | WmCallback::HideInsets { from_ime: true, .. }
                | WmCallback::Resized { ime: true, .. } => {
                    match ime_inset_delivery(&pc) {
                        Some(delivery) => out.push(delivery),
                        None => self.callbacks_deferred += 1,
                    }
                }
                other => {
                    // Includes the launch-time `insetsControlChanged`/`resized`
                    // callbacks: W5 §5.1 measured that delivering those from the
                    // add/relayout path hangs the guest, so they stay deferred.
                    self.callbacks_deferred += 1;
                    if std::env::var_os("RAYDO_W6_CALLBACKS").is_some() {
                        eprintln!(
                            "RAYDOW6 defer {IWINDOW_DESCRIPTOR}.{} code={} (window {:#x})",
                            other.method(),
                            other.code(),
                            pc.window
                        );
                    }
                }
            }
        }
        out
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> SResult<bool> {
        // `RAYDO_WMS_TRACE=1` prints one line per `IWindowSession` transaction
        // (code, request size, whether the state lock was acquired, and the
        // add/relayout shapes). W32 needed it to locate a dialog window that
        // blocked the guest main thread: the last `enter` with no `exit` is the
        // transaction that never completed, which no probe sample can show
        // (the guest stops sampling and `WindowManagerGlobal.mLock` hides why).
        let trace = std::env::var_os("RAYDO_WMS_TRACE").is_some()
            || std::env::var_os("RAYDO_TRACE_FILE").is_some();
        let _trace_guard = RawTransactTrace {
            enabled: trace,
            code,
        };
        if trace {
            crate::trace::line(format!(
                "RAYDOWMS enter code={code} ({}) avail={}",
                method_name(code).unwrap_or_else(|| "?".into()),
                data.data_avail()
            ));
        }
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        if trace {
            crate::trace::line(format!("RAYDOWMS lock-wait code={code}"));
        }
        let mut state = self.lock();
        if trace {
            crate::trace::line(format!("RAYDOWMS locked code={code}"));
        }
        let window_id = self.window_id_binder;
        // Collected while the state lock is held, delivered after it is
        // released (`notify_window_change` takes the accessibility state).
        let mut stack_change: Option<WindowStackChange> = None;
        let mut drawn_activity: Option<u64> = None;
        let mut global_drag_note: Option<u32> = None;
        match code {
            codes::ADD_TO_DISPLAY | codes::ADD_TO_DISPLAY_AS_USER => {
                // IWindow, LayoutParams (typed), viewVisibility, layerStackId,
                // [userId], requestedVisibleTypes, then `float[]` (its length).
                let window = read_window(data)?.unwrap_or(BinderId(0));
                let params = read_layout_params(data)?;
                let view_visibility = data.read_int32().map_err(perr)?;
                let _layer_stack = data.read_int32().map_err(perr)?;
                let _user_id = if code == codes::ADD_TO_DISPLAY_AS_USER {
                    data.read_int32().map_err(perr)?
                } else {
                    0
                };
                let requested_visible_types = data.read_int32().map_err(perr)?;
                // The client's `float[]` out array length (`array-length` in the
                // image's proxy). The reply count must match it exactly.
                let size_compat_scale_len = data.read_int32().map_err(perr)?;
                let params = params.ok_or_else(|| {
                    ServiceError::Internal(format!(
                        "{DESCRIPTOR}: {}: missing LayoutParams",
                        method_name(code).unwrap_or_else(|| "addToDisplayAsUser".into())
                    ))
                })?;
                if trace {
                    eprintln!(
                        "RAYDOWMS add-request window={:#x} type={} token={:?} title={:?} w={} h={}",
                        window.0,
                        params.type_,
                        params.token,
                        params.title,
                        params.width,
                        params.height
                    );
                }
                let add = state
                    .add_to_display_as_user_for(
                        self.session,
                        window,
                        params,
                        requested_visible_types,
                    )
                    .map_err(werr)?;
                // Stock `Session.mClientPid`: the process this session's window
                // belongs to, from the host's own record of who handed the
                // `IWindow` binder over (never a guessed pid).
                let known = state
                    .sessions
                    .get(&self.session)
                    .and_then(|entry| entry.process)
                    .is_some();
                if add.result == raydo_wm::wms::ADD_OKAY && !known {
                    if let Some(tag) = self
                        .owners
                        .as_ref()
                        .and_then(|owners| owners.binder_owner(window))
                    {
                        state.record_session_process(self.session, tag);
                    }
                }
                if add.result == raydo_wm::wms::ADD_OKAY {
                    // AOSP `AccessibilityWindowManager.updateWindowsLocked`
                    // reports every window that entered the stack
                    // (`WINDOWS_CHANGE_ADDED`), which is what clears a bound
                    // service's window cache.
                    stack_change = Some(WindowStackChange::Added(window.0));
                    // Adding a window can reorder the existing stack (a pinned
                    // PiP task stays above a newly added fullscreen window), so
                    // bound C1 layers must take their new z before the next
                    // capture.
                    if let Some(compositor) = self.compositor.clone() {
                        state.refresh_bound_layer_placements(&compositor);
                    }
                }
                if trace {
                    eprintln!(
                        "RAYDOWMS add-done window={:#x} result={} frame={:?}",
                        window.0, add.result, add.out_frame
                    );
                }
                // I2: create the authoritative pair before the reply so the
                // body written below is the fd the guest installs its real
                // `InputEventReceiver` on. The FOCUS/TOUCH_MODE messages are
                // queued on it here (the guest reads them after nativeInit).
                if let (Some(input), Some(token), true) = (
                    self.input.as_ref(),
                    add.input_channel.token,
                    add.result == raydo_wm::wms::ADD_OKAY,
                ) {
                    let mut dispatch = input
                        .state()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    dispatch
                        .register_window_with_touch_mode(
                            token,
                            &add.input_channel.name,
                            state.is_in_touch_mode(0),
                        )
                        .map_err(|e| {
                            ServiceError::Internal(format!(
                                "{DESCRIPTOR}: register window input: {e}"
                            ))
                        })?;
                    // LAYER1: focus is the WMS layer stack's answer (topmost
                    // focusable window), not "the window that just registered".
                    // A FLAG_NOT_FOCUSABLE overlay must not take focus from the
                    // activity; a dialog above it must.
                    dispatch
                        .set_focus(state.wm.focus.map(BinderId))
                        .map_err(|e| {
                            ServiceError::Internal(format!("{DESCRIPTOR}: publish focus: {e}"))
                        })?;
                }
                crate::exception::write_no_exception(reply);
                write_add_result(
                    &mut state,
                    self.input.as_ref(),
                    &add,
                    size_compat_scale_len,
                    reply,
                )?;
                // W5 finding: the real WMS also sends `IWindow`
                // `dispatchAppVisibility(true)` here, and `ViewRootImpl`
                // derives `mAppVisible` from the add result's
                // `ADD_FLAG_APP_VISIBLE` bit, set by `add_result_code` for a
                // visible window (AOSP sets it for `mActivityRecord == null ||
                // isClientVisible()`). W6 delivers the callback in
                // `drain_raw_deliveries` (after this reply), one callback only:
                // W5's attempt to flush the whole queue from both add and
                // relayout hung the guest (results/art-runtime/W5.md §5.1).
                // `viewVisibility` is not part of the add policy yet; record it
                // in the trace surface only (see W1.md §4).
                let _ = view_visibility;
            }
            codes::ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL => {
                let window = read_window(data)?.unwrap_or(BinderId(0));
                let params = read_layout_params(data)?;
                let _ = data.read_int32().map_err(perr)?; // viewVisibility
                let _ = data.read_int32().map_err(perr)?; // layerStackId
                let size_compat_scale_len = data.read_int32().map_err(perr)?;
                let params = params.ok_or_else(|| {
                    ServiceError::Internal(format!(
                        "{DESCRIPTOR}: addToDisplayWithoutInputChannel: missing LayoutParams"
                    ))
                })?;
                let add = state
                    .add_to_display_as_user_for(self.session, window, params, 0)
                    .map_err(werr)?;
                crate::exception::write_no_exception(reply);
                reply.write_int32(add_result_code(&state, add.result));
                // InsetsState, Rect attachedFrame typed; no InputChannel.
                present(reply, Some(&add.insets_state))?;
                present(reply, Some(&add.out_frame))?;
                write_size_compat_scale(reply, &add.out_float, size_compat_scale_len)?;
            }
            codes::REMOVE => {
                if let Some(binder) = read_window(data)? {
                    // W42: the window's compositor layer (and the BLAST child
                    // that holds its pixels) goes with it. A destroyed
                    // Activity's surface must not stay in the composite: the
                    // frame after Back has to be the Activity below it. This
                    // runs first because the registry is keyed by the window's
                    // `raydo-wm` surface handle.
                    if let Some(compositor) = self.compositor.clone() {
                        let dropped = state.destroy_surface_layer(binder.0, &compositor);
                        if trace {
                            eprintln!(
                                "RAYDOWMS remove-layer window={:#x} dropped={dropped:?}",
                                binder.0
                            );
                        }
                    }
                    state.remove_for(self.session, binder.0).map_err(werr)?;
                    stack_change = Some(WindowStackChange::Removed(binder.0));
                    if let Some(input) = &self.input {
                        let mut dispatch = input
                            .state()
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        dispatch.remove(binder);
                        // The focused window is gone: publish FOCUS(true) to the
                        // topmost focusable window that remains.
                        dispatch
                            .set_focus(state.wm.focus.map(BinderId))
                            .map_err(|e| {
                                ServiceError::Internal(format!("{DESCRIPTOR}: publish focus: {e}"))
                            })?;
                    }
                }
                crate::exception::write_no_exception(reply);
            }
            codes::RELAYOUT => {
                // IWindow, LayoutParams (typed), requestedWidth, requestedHeight,
                // viewVisibility, flags, seq, lastSyncSeqId.
                let window = read_window(data)?.ok_or_else(|| {
                    ServiceError::Internal(format!("{DESCRIPTOR}: relayout: null IWindow"))
                })?;
                let params = read_layout_params(data)?;
                let requested_width = data.read_int32().map_err(perr)?;
                let requested_height = data.read_int32().map_err(perr)?;
                let view_visibility = data.read_int32().map_err(perr)?;
                let _flags = data.read_int32().map_err(perr)?;
                let seq = data.read_int32().map_err(perr)?;
                let _last_sync_seq_id = data.read_int32().map_err(perr)?;
                // `attrs` is null when the client's attributes did not change;
                // the real WMS then keeps the stored params.
                let params = match params {
                    Some(p) => p,
                    None => state
                        .wm
                        .windows
                        .get(&window.0)
                        .map(|rec| rec.params.clone())
                        .ok_or_else(|| {
                            ServiceError::Internal(format!(
                                "{DESCRIPTOR}: relayout: null attrs and unknown window {}",
                                window.0
                            ))
                        })?,
                };
                if trace {
                    eprintln!(
                        "RAYDOWMS relayout-request window={:#x} type={} token={:?} w={} h={} req={}x{} surfaceInsets={:?}",
                        window.0, params.type_, params.token, params.width, params.height,
                        requested_width, requested_height, params.surface_insets
                    );
                }
                let mut r = state
                    .relayout_with_requested_for(
                        self.session,
                        window.0,
                        params,
                        requested_width,
                        requested_height,
                        seq,
                    )
                    .map_err(werr)?;
                let visibility = match view_visibility {
                    0 => Some(true),
                    4 | 8 => Some(false),
                    _ => None,
                };
                let visibility_changed = if let Some(visible) = visibility {
                    state
                        .set_window_visible_for(self.session, window.0, visible)
                        .map_err(werr)?
                } else {
                    false
                };
                if trace {
                    eprintln!(
                        "RAYDOWMS relayout-done window={:#x} result={:#x} frame={:?} surface={}x{}",
                        window.0, r.result, r.frames.frame, r.surface.width, r.surface.height
                    );
                }
                // W5: bind the window's `SurfaceControl` to a real compositor
                // layer before it goes on the wire. A failure (exhausted handle
                // pool) leaves the W3 placeholder body, which is a legal reply
                // but cannot get a BLAST surface — the framework's own
                // "invalid SurfaceControl" path, never a fabricated layer.
                if let Some(compositor) = self.compositor.clone() {
                    match state.bind_surface_layer(&mut r.surface, &compositor) {
                        None => eprintln!(
                            "{DESCRIPTOR}: relayout: no compositor layer bound for window {}; \
                             replying with the placeholder SurfaceControl",
                            window.0
                        ),
                        // W35: the window's z-order, frame origin and dim amount
                        // are the window manager's, so the composite reads them
                        // from here (every relayout, so a moved/resized window
                        // moves in the next frame).
                        Some(binding) => {
                            let drawn =
                                state.publish_layer_placement(binding, window.0, &compositor);
                            // W42: `relayout` carries the client root's
                            // `View.getVisibility()`. An `INVISIBLE`/`GONE` window
                            // surface is hidden in the same transaction, a `VISIBLE`
                            // one is shown again (stock `WMS.relayoutWindow` keeps
                            // `mWinAnimator`'s visibility in step).
                            if visibility_changed {
                                state.refresh_bound_layer_placements(&compositor);
                            }
                            if drawn {
                                if let Some(visible) = visibility {
                                    state.set_surface_visible(window.0, visible, &compositor);
                                }
                            }
                        }
                    }
                }
                crate::exception::write_no_exception(reply);
                write_relayout_result(&r, reply)?;
                // I2: the first traversal is the first moment the live view
                // tree has bounds. Wake the env-driven injector (no-op when no
                // plan is configured).
                if let Some(input) = &self.input {
                    // A relayout can change `FLAG_NOT_FOCUSABLE`; focus moves
                    // with the stack's target, in the same order the tree sees.
                    let mut dispatch = input
                        .state()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    dispatch
                        .set_focus(state.wm.focus.map(BinderId))
                        .map_err(|e| {
                            ServiceError::Internal(format!("{DESCRIPTOR}: publish focus: {e}"))
                        })?;
                    drop(dispatch);
                    input.note_relayout(window);
                }
                // W5 finding: `resized(reportDraw=true)` is the other callback
                // the client needs before it will draw; same open item as the
                // visibility callback above. It is deliberately **not**
                // delivered here: `drain_raw_deliveries` counts it as deferred,
                // and W5 §5.1 records why (the relayout-driven flush is the
                // shape that hung).
            }
            codes::RELAYOUT_ASYNC => {
                // Oneway: same request shape, no reply body.
                let window = read_window(data)?.ok_or_else(|| {
                    ServiceError::Internal(format!("{DESCRIPTOR}: relayoutAsync: null IWindow"))
                })?;
                let params = read_layout_params(data)?;
                let requested_width = data.read_int32().map_err(perr)?;
                let requested_height = data.read_int32().map_err(perr)?;
                let view_visibility = data.read_int32().map_err(perr)?;
                let _ = data.read_int32().map_err(perr)?;
                let seq = data.read_int32().map_err(perr)?;
                let _ = data.read_int32().map_err(perr)?;
                let mut frame_changed = false;
                if let Some(params) = params {
                    let r = state
                        .relayout_with_requested_for(
                            self.session,
                            window.0,
                            params,
                            requested_width,
                            requested_height,
                            seq,
                        )
                        .map_err(werr)?;
                    frame_changed =
                        (r.result & raydo_wm::wms::RELAYOUT_RES_SURFACE_RESIZED) != 0;
                }
                let async_visibility = match view_visibility {
                    0 => Some(true),
                    4 | 8 => Some(false),
                    _ => None,
                };
                if let Some(visible) = async_visibility {
                    if let Ok(changed) =
                        state.set_window_visible_for(self.session, window.0, visible)
                    {
                        if let Some(compositor) = self.compositor.clone() {
                            if changed || frame_changed {
                                state.refresh_bound_layer_placements(&compositor);
                            }
                            state.set_surface_visible(window.0, visible, &compositor);
                        }
                        if changed {
                            if let Some(input) = &self.input {
                                if let Ok(mut dispatch) = input.state().lock() {
                                    let _ = dispatch.set_focus(state.wm.focus.map(BinderId));
                                }
                            }
                        }
                    }
                } else if frame_changed {
                    if let Some(compositor) = self.compositor.clone() {
                        state.refresh_bound_layer_placements(&compositor);
                    }
                }
            }
            codes::OUT_OF_MEMORY => {
                let _ = read_window(data)?;
                crate::exception::write_no_exception(reply);
                // No memory-pressure signal exists in Raydo, so the honest
                // answer is "the system is not out of memory".
                reply.write_bool(false);
            }
            codes::PERFORM_HAPTIC_FEEDBACK => {
                let _effect = data.read_int32().map_err(perr)?;
                let _always = data.read_bool().map_err(perr)?;
                // The image writes only two arguments here; a third boolean is
                // read leniently when present.
                if data.data_avail() > 0 {
                    let _ = data.read_int32().map_err(perr)?;
                }
                crate::exception::write_no_exception(reply);
                reply.write_bool(false);
            }
            codes::SET_INSETS => {
                let window = read_window(data)?;
                let _touchable_insets = data.read_int32().map_err(perr)?;
                let _content = read_rect(data)?;
                let _visible = read_rect(data)?;
                // Trailing `Region` is native-backed and last; its body is not
                // decoded (W1.md §4).
                if let Some(window) = window {
                    state
                        .set_insets_for(self.session, window.0, None, None)
                        .map_err(werr)?;
                }
            }
            codes::FINISH_DRAWING => {
                let window = read_window(data)?;
                // `SurfaceControl$Transaction` is a typed object whose body is
                // the native op buffer. It is **not** interpreted yet (the
                // post-draw transaction is a different flatten from the
                // `setTransactionState` parcel; see results/art-runtime/W5.md).
                // Record its size and whether it carries a `GraphicBuffer`
                // (`GB01`) so the next wall is measurable from the peer log.
                if data.read_int32().map_err(perr)? != 0 {
                    let body = data.read_byte_array().map_err(perr)?;
                    if std::env::var_os("RAYDO_W5_BUF").is_some() {
                        let bytes = body.as_deref().unwrap_or(&[]);
                        let has_gb = bytes.windows(4).any(|w| w == b"GB01");
                        eprintln!(
                            "RAYDOW5 finishDrawing transaction bytes={} has_gralloc_buffer={has_gb}",
                            bytes.len()
                        );
                    }
                }
                let seq = data.read_int32().map_err(perr)?;
                if let Some(window) = window {
                    state
                        .finish_drawing_for(self.session, window.0, seq)
                        .map_err(werr)?;
                    drawn_activity = state.activity_token_for_window(window.0);
                }
            }
            codes::PERFORM_DRAG => {
                let window = read_window(data)?;
                let flags = data.read_int32().map_err(perr)?;
                let shadow = read_typed_surface_control(data)?;
                let touch_source = data.read_int32().map_err(perr)?;
                let x = data.read_float().map_err(perr)?;
                let y = data.read_float().map_err(perr)?;
                let thumb_x = data.read_float().map_err(perr)?;
                let thumb_y = data.read_float().map_err(perr)?;
                let mut clip_data = None;
                let mut clip_description = None;
                if data.read_int32().map_err(perr)? != 0 {
                    let start = data.data_position();
                    let shape = crate::parcelable::read_clip_shape(data)?;
                    let end = data.data_position();
                    let raw = data.marshall();
                    let body = raw
                        .get(start..end)
                        .ok_or_else(|| {
                            ServiceError::Internal(format!(
                                "{DESCRIPTOR}: performDrag: ClipData body out of range"
                            ))
                        })?
                        .to_vec();
                    let description = raw
                        .get(start..start + shape.description_len)
                        .ok_or_else(|| {
                            ServiceError::Internal(format!(
                                "{DESCRIPTOR}: performDrag: ClipDescription out of range"
                            ))
                        })?
                        .to_vec();
                    clip_description = Some(description);
                    clip_data = Some(body);
                }
                let token = window.and_then(|window| {
                    state.perform_drag(
                        self.session,
                        window,
                        flags,
                        shadow,
                        touch_source,
                        x,
                        y,
                        thumb_x,
                        thumb_y,
                        clip_data,
                        clip_description,
                    )
                });
                crate::exception::write_no_exception(reply);
                reply.write_strong_binder_opt(token);
                if token.is_some() && flags & (1 << 8) != 0 {
                    global_drag_note = Some(code);
                }
            }
            codes::DROP_FOR_ACCESSIBILITY => {
                let _window = read_window(data)?;
                let _x = data.read_int32().map_err(perr)?;
                let _y = data.read_int32().map_err(perr)?;
                crate::exception::write_no_exception(reply);
                // No accessibility drag is in progress.
                reply.write_bool(false);
            }
            codes::REPORT_DROP_RESULT => {
                let window = read_window(data)?;
                let consumed = data.read_bool().map_err(perr)?;
                if let Some(window) = window {
                    state.drag_report_drop(window, consumed);
                }
            }
            codes::CANCEL_DRAG_AND_DROP => {
                let token = data.read_strong_binder().map_err(perr)?;
                let _skip_animation = data.read_bool().map_err(perr)?;
                if let Some(token) = token {
                    state.drag_cancel_token(token);
                }
            }
            codes::DRAG_RECIPIENT_ENTERED | codes::DRAG_RECIPIENT_EXITED => {
                let _window = read_window(data)?;
            }
            codes::SET_WALLPAPER_POSITION => {
                let _window = data.read_strong_binder().map_err(perr)?;
                for _ in 0..4 {
                    let _ = data.read_float().map_err(perr)?;
                }
                // No wallpaper window exists, so there is no wallpaper offset
                // to update.
            }
            codes::SET_WALLPAPER_ZOOM_OUT => {
                let _window = data.read_strong_binder().map_err(perr)?;
                let _scale = data.read_float().map_err(perr)?;
            }
            codes::SET_SHOULD_ZOOM_OUT_WALLPAPER => {
                let _window = data.read_strong_binder().map_err(perr)?;
                let _should_zoom = data.read_bool().map_err(perr)?;
            }
            codes::WALLPAPER_OFFSETS_COMPLETE => {
                let _window = data.read_strong_binder().map_err(perr)?;
            }
            codes::SET_WALLPAPER_DISPLAY_OFFSET => {
                let _window = data.read_strong_binder().map_err(perr)?;
                let _x = data.read_int32().map_err(perr)?;
                let _y = data.read_int32().map_err(perr)?;
            }
            codes::SEND_WALLPAPER_COMMAND => {
                let _window = data.read_strong_binder().map_err(perr)?;
                let _action = data.read_string16().map_err(perr)?;
                let _x = data.read_int32().map_err(perr)?;
                let _y = data.read_int32().map_err(perr)?;
                let _z = data.read_int32().map_err(perr)?;
                skip_typed_bundle(data)?;
                let _sync = data.read_bool().map_err(perr)?;
                // No wallpaper window receives the command; the framework's
                // reply Bundle is null.
                crate::exception::write_no_exception(reply);
                reply.write_int32(0);
            }
            codes::WALLPAPER_COMMAND_COMPLETE => {
                let _window = data.read_strong_binder().map_err(perr)?;
                skip_typed_bundle(data)?;
            }
            codes::ON_RECTANGLE_ON_SCREEN_REQUESTED => {
                let window = read_window(data)?;
                let rect = read_rect(data)?;
                if let Some(window) = window {
                    state
                        .on_rectangle_on_screen_requested_for(self.session, window.0, rect)
                        .map_err(werr)?;
                }
            }
            codes::GET_WINDOW_ID => {
                let _ = read_window(data)?;
                crate::exception::write_no_exception(reply);
                reply.write_strong_binder_opt(Some(window_id));
            }
            codes::POKE_DRAW_LOCK => {
                let window = read_window(data)?;
                if let Some(window) = window {
                    state
                        .poke_draw_lock_for(self.session, window.0)
                        .map_err(werr)?;
                }
                crate::exception::write_no_exception(reply);
            }
            codes::UPDATE_REQUESTED_VISIBLE_TYPES => {
                let window = read_window(data)?;
                let types = data.read_int32().map_err(perr)?;
                if let Some(window) = window {
                    state
                        .update_requested_visible_types_for(self.session, window.0, types)
                        .map_err(werr)?;
                }
            }
            codes::REPORT_SYSTEM_GESTURE_EXCLUSION_CHANGED => {
                let window = read_window(data)?;
                skip_typed_rect_list(data)?;
                if let Some(window) = window {
                    state
                        .report_system_gesture_exclusion_changed_for(self.session, window.0)
                        .map_err(werr)?;
                }
            }
            codes::REPORT_KEEP_CLEAR_AREAS_CHANGED => {
                let _window = read_window(data)?;
                skip_typed_rect_list(data)?;
                skip_typed_rect_list(data)?;
            }
            codes::SET_ON_BACK_INVOKED_CALLBACK_INFO => {
                let window = read_window(data)?;
                // `OnBackInvokedCallbackInfo` typed object; the body is not
                // interpreted (nothing invokes back in this launch).
                if let Some(window) = window {
                    state
                        .poke_draw_lock_for(self.session, window.0)
                        .map_err(werr)?;
                }
            }
            codes::CLEAR_TOUCHABLE_REGION => {
                let window = read_window(data)?;
                if let Some(window) = window {
                    state
                        .poke_draw_lock_for(self.session, window.0)
                        .map_err(werr)?;
                }
                crate::exception::write_no_exception(reply);
            }
            codes::CANCEL_DRAW => {
                let _ = read_window(data)?;
                crate::exception::write_no_exception(reply);
                // There is no queued draw to cancel: the Raydo WMS never defers
                // the client's traversal.
                reply.write_bool(false);
            }
            codes::PERFORM_HAPTIC_FEEDBACK_ASYNC => {
                let _effect = data.read_int32().map_err(perr)?;
                let _always = data.read_bool().map_err(perr)?;
            }
            _ => return Err(Self::unsupported(code)),
        }
        // The window-manager state lock is released **before** anything that
        // can wait on another system component (the accessibility state here,
        // a guest round trip anywhere): `A11yState::window_snapshot` takes the
        // window state, so holding it while the sink runs would order the two
        // the other way round (results/handoff/MODA11Y6/README.md §1).
        drop(state);
        if let Some(token) = drawn_activity {
            if let Some(atms) = &self.atms {
                let deliveries = atms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .activity_drawn(token);
                if !deliveries.is_empty() {
                    self.window_change_deliveries.extend(deliveries);
                }
            }
        }
        if let Some(code) = global_drag_note {
            self.unsupported_notes.push(UnsupportedNote {
                interface: DESCRIPTOR.to_string(),
                code,
                method: "performDrag".to_string(),
                message: "DRAG_FLAG_GLOBAL across apps is not implemented; the drag stays in the source window".to_string(),
            });
        }
        if let Some(change) = stack_change {
            self.notify_window_change(change);
        }
        Ok(true)
    }
}

/// Creates one `IWindowSession` **host node** per `IWindowManager.openSession`
/// call, the way stock `WindowManagerService.openSession` creates one `Session`
/// per call.
///
/// `registry` installs it once the pieces a session needs exist (`IWindowId`,
/// the compositor, the input producer); `WmsService` then asks it for a binder
/// on every `openSession`.
#[derive(Clone)]
pub struct SessionFactory {
    state: Arc<Mutex<WmsState>>,
    window_id_binder: BinderId,
    nodes: crate::host::NodeRegistrar,
    compositor: Option<Arc<Mutex<crate::surface_client::SurfaceState>>>,
    input: Option<input_dispatch::InputHost>,
    window_changes: Option<WindowStackSink>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
}

impl std::fmt::Debug for SessionFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionFactory")
            .field("window_id", &self.window_id_binder)
            .field("compositor", &self.compositor.is_some())
            .field("input", &self.input.as_ref().map(|h| h.is_active()))
            .finish()
    }
}

impl SessionFactory {
    /// A factory for `state`'s sessions.
    #[must_use]
    pub fn new(
        state: Arc<Mutex<WmsState>>,
        window_id_binder: BinderId,
        nodes: crate::host::NodeRegistrar,
    ) -> Self {
        Self {
            state,
            window_id_binder,
            nodes,
            compositor: None,
            input: None,
            window_changes: None,
            atms: None,
        }
    }

    /// Report activity window draws to the session's activity manager.
    pub fn set_atms(&mut self, atms: Arc<Mutex<crate::atms::AtmsState>>) {
        self.atms = Some(atms);
    }

    /// Serve the sessions' `relayout` with a real compositor (W5).
    #[must_use]
    pub fn with_compositor(
        mut self,
        compositor: Arc<Mutex<crate::surface_client::SurfaceState>>,
    ) -> Self {
        self.compositor = Some(compositor);
        self
    }

    /// Serve the sessions with the session's one authoritative input producer
    /// (I2).
    #[must_use]
    pub fn with_input(mut self, input: input_dispatch::InputHost) -> Self {
        self.input = Some(input);
        self
    }

    /// Every session this factory creates reports its window-stack changes to
    /// the accessibility module's sink (MODA11Y6's `TYPE_WINDOWS_CHANGED`
    /// producer).
    #[must_use]
    pub fn with_window_changes(mut self, sink: WindowStackSink) -> Self {
        self.window_changes = Some(sink);
        self
    }

    /// `IWindowManager.openSession`: allocate a session and register its node,
    /// answering the binder the caller must use for every later window call.
    pub fn open(&self) -> BinderId {
        let session = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allocate_session();
        let mut node =
            WindowSessionService::new(Arc::clone(&self.state), session, self.window_id_binder)
                .with_owners(self.nodes.clone());
        if let Some(compositor) = &self.compositor {
            node = node.with_compositor(Arc::clone(compositor));
        }
        if let Some(input) = &self.input {
            node = node.with_input(input.clone());
        }
        if let Some(sink) = &self.window_changes {
            node = node.with_window_changes(sink.clone());
        }
        if let Some(atms) = &self.atms {
            node = node.with_atms(Arc::clone(atms));
        }
        let binder = self.nodes.register(DESCRIPTOR, Box::new(node));
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attach_host_node(session, binder);
        binder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_codes_are_the_implemented_ones() {
        // Guards against a table transcribed from the tag AIDL: the image's
        // codes for the tail differ by one.
        assert_eq!(codes::ADD_TO_DISPLAY_AS_USER, 2);
        assert_eq!(codes::RELAYOUT, 5);
        assert_eq!(codes::FINISH_DRAWING, 9);
        assert_eq!(codes::PERFORM_DRAG, 12);
        assert_eq!(codes::SET_WALLPAPER_POSITION, 18);
        assert_eq!(codes::SEND_WALLPAPER_COMMAND, 23);
        assert_eq!(codes::WALLPAPER_COMMAND_COMPLETE, 24);
        assert_eq!(codes::GET_WINDOW_ID, 26);
        assert_eq!(codes::POKE_DRAW_LOCK, 27);
        assert_eq!(codes::UPDATE_REQUESTED_VISIBLE_TYPES, 32);
        assert_eq!(codes::SET_ON_BACK_INVOKED_CALLBACK_INFO, 39);
        assert_eq!(codes::CLEAR_TOUCHABLE_REGION, 40);
        assert_eq!(codes::CANCEL_DRAW, 41);
    }

    fn test_transact(
        host: &mut crate::host::ServiceHost,
        binder: BinderId,
        code: u32,
        data: &mut Parcel,
    ) -> Parcel {
        let mut reply = Parcel::new();
        host.transact(binder, code, data, &mut reply, 0)
            .expect("transaction");
        reply.set_data_position(0);
        reply
    }

    fn test_open_session(host: &mut crate::host::ServiceHost) -> BinderId {
        let wm = host
            .binder_for_descriptor("android.view.IWindowManager")
            .expect("window service");
        let mut data = Parcel::new();
        data.write_interface_token("android.view.IWindowManager")
            .expect("token");
        data.write_strong_binder_opt(None);
        data.set_data_position(0);
        let mut reply = test_transact(host, wm, 4, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        reply
            .read_strong_binder()
            .expect("session binder")
            .expect("non-null IWindowSession")
    }

    fn test_add_to_display(
        host: &mut crate::host::ServiceHost,
        session: BinderId,
        window: BinderId,
    ) -> Parcel {
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_int32(1);
        LayoutParams::application("dev.acos.fixtures.counter", "MainActivity")
            .write_to_parcel(&mut data)
            .expect("LayoutParams");
        data.write_int32(0); // viewVisibility
        data.write_int32(-1); // layerStackId
        data.write_int32(0); // userId
        data.write_int32(0); // requestedVisibleTypes
        data.write_int32(0); // out float[] length
        data.set_data_position(0);
        let mut reply = test_transact(host, session, codes::ADD_TO_DISPLAY_AS_USER, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        reply
    }

    fn test_relayout_parcel(window: BinderId, view_visibility: i32) -> Parcel {
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_int32(0); // attrs null
        data.write_int32(-1); // requestedWidth
        data.write_int32(-1); // requestedHeight
        data.write_int32(view_visibility);
        data.write_int32(0); // flags
        data.write_int32(0); // seq
        data.write_int32(-1); // lastSyncSeqId
        data.set_data_position(0);
        data
    }

    fn test_read_relayout_layer(reply: &mut Parcel) -> BinderId {
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        let _result = reply.read_int32().expect("result");
        assert_eq!(reply.read_int32().expect("frames present"), 1);
        let _ = raydo_wm::codec::ClientWindowFrames::read_from_parcel(reply).expect("frames");
        assert_eq!(reply.read_int32().expect("configuration present"), 1);
        let _ = raydo_wm::codec::MergedConfiguration::read_from_parcel(reply).expect("config");
        assert_eq!(reply.read_int32().expect("surface present"), 1);
        let surface = raydo_wm::codec::SurfaceControlInfo::read_from_parcel(reply).expect("surface");
        surface.layer_binder.expect("bound compositor layer")
    }

    #[test]
    fn relayout_async_visible_after_initial_gone_restores_compositor_visibility() {
        let mut host = crate::host::ServiceHost::new();
        let handles = crate::registry::install_with_handles_and_insets(&mut host, None);
        let session = test_open_session(&mut host);
        let window = BinderId(0x5701);

        let _add_reply = test_add_to_display(&mut host, session, window);

        // Initial synchronous GONE (View.GONE = 8) hides the compositor layer,
        // while WM ignores pre-visibility GONE so `visible` stays true.
        let mut reply = test_transact(
            &mut host,
            session,
            codes::RELAYOUT,
            &mut test_relayout_parcel(window, 8),
        );
        let layer = test_read_relayout_layer(&mut reply);
        assert!(
            handles.compositor.lock().unwrap().layer(layer).unwrap().hidden,
            "initial sync GONE hides the bound compositor layer"
        );
        {
            let wms = handles.wms.lock().unwrap();
            let rec = &wms.wm.windows[&window.0];
            assert!(rec.visible);
            assert!(!rec.ever_visible);
        }

        // Plant a sentinel placement and clear input focus so we can verify
        // that a no-change async VISIBLE restores layer visibility without
        // refreshing placements or republishing focus.
        {
            let mut comp = handles.compositor.lock().unwrap();
            let mut placement = comp.layer(layer).unwrap().placement.unwrap();
            placement.x = 123;
            assert!(comp.set_layer_placement(layer, placement));
        }
        handles.input.state().lock().unwrap().set_focus(None).unwrap();

        // Async VISIBLE (0) sets ever_visible = true but WM returns changed = false.
        let _ = test_transact(
            &mut host,
            session,
            codes::RELAYOUT_ASYNC,
            &mut test_relayout_parcel(window, 0),
        );

        let comp = handles.compositor.lock().unwrap();
        let rec = comp.layer(layer).unwrap();
        assert!(
            !rec.hidden,
            "async VISIBLE must restore compositor layer visibility even when WM visibility did not change"
        );
        assert_eq!(
            rec.placement.unwrap().x,
            123,
            "async VISIBLE with no WM visibility change must not refresh placements"
        );
        drop(comp);
        assert_eq!(
            handles.input.state().lock().unwrap().focused(),
            None,
            "async VISIBLE with no WM visibility change must not republish focus"
        );
    }

    #[test]
    fn drag_and_wallpaper_group_answer_without_drag_or_wallpaper_window() {
        let mut host = crate::host::ServiceHost::new();
        let _handles = crate::registry::install_with_handles_and_insets(&mut host, None);
        let session = test_open_session(&mut host);

        // 12 performDrag: unknown window -> null token, no unsupported note.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6001)));
        data.write_int32(0); // flags
        raydo_wm::codec::write_typed_object(
            &mut data,
            Some(&raydo_wm::codec::SurfaceControlInfo::default()),
        )
        .expect("surface");
        data.write_int32(0); // touchSource
        for _ in 0..4 {
            data.write_float(0.0);
        }
        data.write_int32(0); // null ClipData
        data.set_data_position(0);
        let mut reply = test_transact(&mut host, session, codes::PERFORM_DRAG, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert_eq!(reply.read_strong_binder().expect("drag token"), None);
        assert!(host.take_unsupported_notes().is_empty());

        // 13 dropForAccessibility: no drag in progress -> false.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6001)));
        data.write_int32(10);
        data.write_int32(20);
        data.set_data_position(0);
        let mut reply = test_transact(
            &mut host,
            session,
            codes::DROP_FOR_ACCESSIBILITY,
            &mut data,
        );
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert!(!reply.read_bool().expect("drop result"));

        // 14..17 drag notifications are accepted as no-ops.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6001)));
        data.write_bool(true);
        data.set_data_position(0);
        let _ = test_transact(&mut host, session, codes::REPORT_DROP_RESULT, &mut data);

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6001)));
        data.write_bool(true);
        data.set_data_position(0);
        let _ = test_transact(&mut host, session, codes::CANCEL_DRAG_AND_DROP, &mut data);

        for code in [
            codes::DRAG_RECIPIENT_ENTERED,
            codes::DRAG_RECIPIENT_EXITED,
        ] {
            let mut data = Parcel::new();
            data.write_interface_token(DESCRIPTOR).expect("token");
            data.write_strong_binder_opt(Some(BinderId(0x6001)));
            data.set_data_position(0);
            let _ = test_transact(&mut host, session, code, &mut data);
        }

        // 18 setWallpaperPosition: no wallpaper window -> accepted no-op.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        for v in [0.5f32, 0.25, 0.1, 0.2] {
            data.write_float(v);
        }
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::SET_WALLPAPER_POSITION,
            &mut data,
        );

        // 19..22 wallpaper updates: accepted no-ops (no wallpaper window).
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.write_float(0.5);
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::SET_WALLPAPER_ZOOM_OUT,
            &mut data,
        );

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.write_bool(true);
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::SET_SHOULD_ZOOM_OUT_WALLPAPER,
            &mut data,
        );

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::WALLPAPER_OFFSETS_COMPLETE,
            &mut data,
        );

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.write_int32(5);
        data.write_int32(-7);
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::SET_WALLPAPER_DISPLAY_OFFSET,
            &mut data,
        );

        // 23 sendWallpaperCommand: no wallpaper -> null Bundle reply.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.write_string16("android.wallpaper.command").expect("action");
        data.write_int32(1);
        data.write_int32(2);
        data.write_int32(3);
        data.write_int32(1); // non-null typed Bundle
        crate::parcelable::write_bundle(&mut data, Some(&crate::value::Bundle::new()))
            .expect("bundle");
        data.write_bool(false);
        data.set_data_position(0);
        let mut reply = test_transact(
            &mut host,
            session,
            codes::SEND_WALLPAPER_COMMAND,
            &mut data,
        );
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert_eq!(reply.read_int32().expect("null Bundle"), 0);

        // 24 wallpaperCommandComplete: accepted no-op.
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(BinderId(0x6002)));
        data.write_int32(1); // non-null typed Bundle
        crate::parcelable::write_bundle(&mut data, Some(&crate::value::Bundle::new()))
            .expect("bundle");
        data.set_data_position(0);
        let _ = test_transact(
            &mut host,
            session,
            codes::WALLPAPER_COMMAND_COMPLETE,
            &mut data,
        );
    }

    fn drag_start_request(
        window: BinderId,
        flags: i32,
        shadow: Option<&raydo_wm::codec::SurfaceControlInfo>,
        x: f32,
        y: f32,
        thumb_x: f32,
        thumb_y: f32,
        clip: Option<(&str, &str)>,
    ) -> Parcel {
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_int32(flags);
        raydo_wm::codec::write_typed_object(&mut data, shadow).expect("surface");
        data.write_int32(0); // touchSource
        for v in [x, y, thumb_x, thumb_y] {
            data.write_float(v);
        }
        match clip {
            Some((label, text)) => {
                data.write_int32(1);
                crate::parcelable::write_clip_data(
                    &mut data,
                    Some(label),
                    "text/plain",
                    Some(text),
                    None,
                    None,
                )
                .expect("clip data");
            }
            None => data.write_int32(0),
        }
        data.set_data_position(0);
        data
    }

    fn parse_drag_delivery(delivery: &PendingDelivery) -> (i32, f32, f32, f32, f32, bool) {
        assert_eq!(delivery.interface, IWINDOW_DESCRIPTOR);
        assert_eq!(delivery.code, 12);
        assert_eq!(delivery.method, "dispatchDragEvent");
        let mut p = delivery.data.clone();
        p.set_data_position(0);
        p.enforce_interface(IWINDOW_DESCRIPTOR).expect("interface");
        assert_eq!(p.read_int32().expect("typed marker"), 1);
        let action = p.read_int32().expect("action");
        let x = p.read_float().expect("x");
        let y = p.read_float().expect("y");
        let offset_x = p.read_float().expect("offset x");
        let offset_y = p.read_float().expect("offset y");
        let result = p.read_int32().expect("result") != 0;
        (action, x, y, offset_x, offset_y, result)
    }

    #[test]
    fn perform_drag_dispatches_events_and_tears_down_shadow() {
        let mut host = crate::host::ServiceHost::new();
        let handles = crate::registry::install_with_handles_and_insets(&mut host, None);
        let session = test_open_session(&mut host);
        let window = BinderId(0x5710);
        let _add_reply = test_add_to_display(&mut host, session, window);
        let _ = test_transact(
            &mut host,
            session,
            codes::RELAYOUT,
            &mut test_relayout_parcel(window, 0),
        );
        host.take_deliveries();

        let shadow_layer = {
            let placement = crate::surface_client::LayerPlacement {
                x: 0,
                y: 0,
                z: 0,
                alpha: 1.0,
                dim_amount: 0.0,
                secure: false,
            };
            let rgba = vec![0u8; 4 * 4 * 4];
            handles
                .compositor
                .lock()
                .unwrap()
                .create_host_layer("drag-shadow", placement, 4, 4, &rgba)
                .expect("shadow layer")
        };
        let shadow = raydo_wm::codec::SurfaceControlInfo {
            name: "drag-shadow".into(),
            width: 4,
            height: 4,
            handle: Some(1),
            client: None,
            layer_binder: Some(shadow_layer),
        };
        let frame = {
            let state = handles.wms.lock().unwrap();
            state.wm.windows[&window.0].frame
        };
        let sx = (frame.left + 20) as f32;
        let sy = (frame.top + 30) as f32;

        let mut data = drag_start_request(
            window,
            0,
            Some(&shadow),
            sx,
            sy,
            3.0,
            4.0,
            Some(("drag-label", "drag-payload")),
        );
        let mut reply = test_transact(&mut host, session, codes::PERFORM_DRAG, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert_eq!(reply.read_strong_binder().expect("token"), Some(window));

        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1);
        let started = &deliveries[0];
        assert_eq!(started.target, window);
        let (action, x, y, ox, oy, result) = parse_drag_delivery(started);
        assert_eq!((action, x, y, ox, oy, result), (1, 20.0, 30.0, 3.0, 4.0, false));
        let started_bytes = started.data.marshall();
        assert!(started_bytes.windows(5).any(|w| w == b"label"));
        assert!(!started_bytes.windows(12).any(|w| w == b"drag-payload"));

        {
            let comp = handles.compositor.lock().unwrap();
            let layer = comp.layer(shadow_layer).expect("shadow exists during drag");
            let placement = layer.placement.expect("shadow placement");
            assert_eq!((placement.x, placement.y), (17, 26));
            assert!((placement.alpha - 0.7071).abs() < 1e-4);
            assert!(!layer.hidden);
        }

        {
            let mut state = handles.wms.lock().unwrap();
            state.drag_move(window, sx + 10.0, sy + 10.0);
            let moves = state.take_drag_deliveries();
            assert_eq!(moves.len(), 1);
            let (action, x, y, _, _, _) = parse_drag_delivery(&moves[0]);
            assert_eq!((action, x, y), (2, 30.0, 40.0));
            state.drag_drop(window, sx + 20.0, sy + 20.0);
            let drops = state.take_drag_deliveries();
            assert_eq!(drops.len(), 1);
            let (action, x, y, _, _, _) = parse_drag_delivery(&drops[0]);
            assert_eq!((action, x, y), (3, 40.0, 50.0));
            let drop_bytes = drops[0].data.marshall();
            assert!(drop_bytes.windows(12).any(|w| w == b"drag-payload"));
        }

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_bool(true);
        data.set_data_position(0);
        let _ = test_transact(&mut host, session, codes::REPORT_DROP_RESULT, &mut data);
        let ended = host.take_deliveries();
        assert_eq!(ended.len(), 1);
        let (action, _, _, _, _, result) = parse_drag_delivery(&ended[0]);
        assert_eq!(action, 4);
        assert!(result);
        assert!(handles.compositor.lock().unwrap().layer(shadow_layer).is_none());

        let mut data = drag_start_request(window, 0, None, sx, sy, 0.0, 0.0, None);
        let mut reply = test_transact(&mut host, session, codes::PERFORM_DRAG, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert_eq!(reply.read_strong_binder().expect("token"), Some(window));
        host.take_deliveries();

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_bool(false);
        data.set_data_position(0);
        let _ = test_transact(&mut host, session, codes::CANCEL_DRAG_AND_DROP, &mut data);
        let cancelled = host.take_deliveries();
        assert_eq!(cancelled.len(), 1);
        let (action, _, _, _, _, result) = parse_drag_delivery(&cancelled[0]);
        assert_eq!(action, 4);
        assert!(!result);
        assert!(host.take_unsupported_notes().is_empty());

        let mut data = drag_start_request(
            window,
            1 << 8,
            None,
            sx,
            sy,
            0.0,
            0.0,
            Some(("drag-label", "drag-payload")),
        );
        let mut reply = test_transact(&mut host, session, codes::PERFORM_DRAG, &mut data);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::NO_EXCEPTION
        );
        assert_eq!(reply.read_strong_binder().expect("token"), Some(window));
        host.take_deliveries();
        let notes = host.take_unsupported_notes();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].method, "performDrag");
        assert!(notes[0].message.contains("DRAG_FLAG_GLOBAL"));

        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).expect("token");
        data.write_strong_binder_opt(Some(window));
        data.write_bool(false);
        data.set_data_position(0);
        let _ = test_transact(&mut host, session, codes::CANCEL_DRAG_AND_DROP, &mut data);
        let _ = host.take_deliveries();
    }

    #[test]
    fn relayout_async_checks_ownership_and_refreshes_on_visibility_change() {
        let mut host = crate::host::ServiceHost::new();
        let handles = crate::registry::install_with_handles_and_insets(&mut host, None);
        let session_a = test_open_session(&mut host);
        let session_b = test_open_session(&mut host);
        let window = BinderId(0x5702);

        let _add_reply = test_add_to_display(&mut host, session_a, window);
        let mut reply = test_transact(
            &mut host,
            session_a,
            codes::RELAYOUT,
            &mut test_relayout_parcel(window, 0),
        );
        let layer = test_read_relayout_layer(&mut reply);
        assert!(!handles.compositor.lock().unwrap().layer(layer).unwrap().hidden);
        assert_eq!(handles.input.state().lock().unwrap().focused(), Some(window));

        // Wrong session must not hide the layer or touch focus.
        let _ = test_transact(
            &mut host,
            session_b,
            codes::RELAYOUT_ASYNC,
            &mut test_relayout_parcel(window, 8),
        );
        assert!(!handles.compositor.lock().unwrap().layer(layer).unwrap().hidden);
        assert_eq!(handles.input.state().lock().unwrap().focused(), Some(window));

        // Owner hiding via async GONE (8) triggers a real WM visibility change,
        // refreshing placements, hiding the layer, and updating focus.
        {
            let mut comp = handles.compositor.lock().unwrap();
            let mut placement = comp.layer(layer).unwrap().placement.unwrap();
            placement.x = 123;
            assert!(comp.set_layer_placement(layer, placement));
        }
        let _ = test_transact(
            &mut host,
            session_a,
            codes::RELAYOUT_ASYNC,
            &mut test_relayout_parcel(window, 8),
        );
        {
            let comp = handles.compositor.lock().unwrap();
            let rec = comp.layer(layer).unwrap();
            assert!(rec.hidden);
            assert_eq!(rec.placement.unwrap().x, 0, "real change refreshes placements");
        }
        assert_eq!(handles.input.state().lock().unwrap().focused(), None);

        // Owner showing again via async VISIBLE (0) restores layer and focus.
        let _ = test_transact(
            &mut host,
            session_a,
            codes::RELAYOUT_ASYNC,
            &mut test_relayout_parcel(window, 0),
        );
        assert!(!handles.compositor.lock().unwrap().layer(layer).unwrap().hidden);
        assert_eq!(handles.input.state().lock().unwrap().focused(), Some(window));
    }
}

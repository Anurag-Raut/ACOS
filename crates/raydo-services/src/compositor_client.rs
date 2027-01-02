//! `android.gui.ISurfaceComposer` — the compositor-client surface stock `libgui`
//! talks to (W-R option A, tasks T1/T2).
//!
//! `SurfaceComposerClient`/`DisplayEventReceiver` reach the compositor through
//! `ComposerServiceAIDL::getComposerService()`, which is
//! `ServiceManager.getService("SurfaceFlinger")` + `ISurfaceComposer::asInterface`.
//! [`crate::registry::install`] therefore registers this node under the
//! `ServiceManager` name `SurfaceFlinger`, and this module answers the subset of
//! transactions the frame-clock half of the launch needs.
//!
//! # What this node is, and is not
//!
//! It is the **client half** of a compositor: the bookkeeping calls a client
//! makes before it can hold a `BitTube`. It is not a compositor — there is no
//! layer, no display, no transaction applier. `createConnection`
//! (`ISurfaceComposerClient`, `SurfaceSession`, W-R task T1) is deliberately
//! **not** implemented here and answers a structured
//! `UNSUPPORTED_ANDROID_API`, because `SurfaceSession` is the surface half of
//! W-R and this task is the clock half.
//!
//! # Wire evidence
//!
//! Every code below was read out of the **image's** `libgui.so`: the generated
//! `android::gui::BpSurfaceComposer::<method>` passes the transaction code as an
//! immediate to `IBinder::transact` (`.cache/art/sysroot/system/lib64/libgui.so`,
//! e.g. `createDisplayEventConnection` at `0x15499b` writes `0x2`,
//! `getMaxAcquiredBufferCount` at `0x15c655` writes `0x39`).
//!
//! **The image is not the `android-14.0.0_r75` tag for the tail of this
//! interface**: counting the tag's `ISurfaceComposer.aidl` in declaration order
//! gives `getMaxAcquiredBufferCount` = 65, the image answers 57. The methods this
//! task uses (`createDisplayEventConnection` 2, `createConnection` 3,
//! `getPhysicalDisplayIds` 6, `getPhysicalDisplayToken` 7,
//! `getSupportedFrameTimestamps` 8, `getDisplayStats` 10, `getDisplayState` 11)
//! agree with the tag; [`codes`] records the image values and pins them in a
//! test. The same check found the image has **no** `getSchedulingPolicy` on
//! `IDisplayEventConnection` (see [`crate::display_events::codes`]).
//!
//! Argument shapes come from the image's proxy disassembly plus the tag's AIDL:
//! `VsyncSource`/`EventRegistration` are `byte`-backed AIDL enums, and
//! `libbinder`'s `Parcel::writeByte` is `writeInt32` (`Parcel.cpp:1395`), so both
//! are 4 bytes; `long[]` is `int32 count` + `int64` elements
//! (`Parcel::readInt64Vector`).
//!
//! # What is synthesized (and how)
//!
//! * `getPhysicalDisplayIds` answers the one logical display Raydo has
//!   (`DisplayInfo::hello_views`), and `getPhysicalDisplayToken` answers a real
//!   aux binder so the token the framework passes back to
//!   `getDisplayStats`/`getDisplayState` is routable.
//! * `getDisplayStats.vsyncTime` is `CLOCK_MONOTONIC` **now** and
//!   `vsyncPeriod` is the same 60 Hz period the vsync thread uses, so
//!   `Surface::getDisplayRefreshCycleDuration` and the clock agree.
//! * `getMaxAcquiredBufferCount` is [`DEFAULT_MAX_ACQUIRED_BUFFERS`] (2), the
//!   value a real `SurfaceFlinger` computes from the refresh rate and the
//!   app/SF pipeline depth (`SurfaceFlinger::calculateMaxAcquiredBufferCount`
//!   is `max(min_acquired_buffers, ceil(presentLatency/period) - 1)`: 1..=2 at
//!   60 Hz, 3 at 120 Hz — never 12+). `BufferQueueCore`'s own ctor default is
//!   1 and BLAST's `setMaxDequeuedBufferCount(2)` adds the other 2 slots. BLAST sizes its whole buffer pool as
//!   `maxDequeued(2) + maxAcquired`, so this number is also Raydo's per-session
//!   frame budget *if* released slots were not recycled. They are: C1 returns a
//!   slot on every latched frame through the stock contract —
//!   `FrameEventHistoryStats.frameNumber` names the frame just latched and
//!   `previousReleaseCallbackId` names the buffer it replaced, which is what
//!   `BLASTBufferQueue` recycles (+ its stale-release sweep for merged frames).
//!   W11 measured 4 allocations across a >60-frame interactive session at this
//!   default, so no larger pool is needed. `RAYDO_MAX_ACQUIRED_BUFFERS` overrides
//!   it for measurement (1..=64).
//! * `getSupportedFrameTimestamps` answers `POSTED..RELEASE` (0..=9, i.e. every
//!   `FrameEvent` except `EVENT_COUNT`). Raydo produces none of them; the list
//!   only tells the framework which `FrameEventHistory` slots exist.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel};

use crate::display_events::{self, now_ns, ConnectionPool, PERIOD_NS_60HZ};
use crate::error::{Result as SResult, ServiceError};
use crate::exception;
use crate::host::ServiceObject;
use crate::surface_client::{self, SurfaceState};

/// The `ISurfaceComposer` transaction codes of the **API-34 image**.
pub mod codes {
    /// `bootFinished()`.
    pub const BOOT_FINISHED: u32 = 1;
    /// `createDisplayEventConnection(VsyncSource, EventRegistration, IBinder layer)`
    /// → `IDisplayEventConnection`.
    pub const CREATE_DISPLAY_EVENT_CONNECTION: u32 = 2;
    /// `createConnection()` → `ISurfaceComposerClient` (W-R T1, not this task).
    pub const CREATE_CONNECTION: u32 = 3;
    /// `getPhysicalDisplayIds()` → `long[]`.
    pub const GET_PHYSICAL_DISPLAY_IDS: u32 = 6;
    /// `getPhysicalDisplayToken(long displayId)` → `IBinder`.
    pub const GET_PHYSICAL_DISPLAY_TOKEN: u32 = 7;
    /// `getSupportedFrameTimestamps()` → `FrameEvent[]`.
    pub const GET_SUPPORTED_FRAME_TIMESTAMPS: u32 = 8;
    /// `getDisplayStats(IBinder display)` → `DisplayStatInfo`.
    pub const GET_DISPLAY_STATS: u32 = 10;
    /// `getDisplayState(IBinder display)` → `DisplayState`.
    pub const GET_DISPLAY_STATE: u32 = 11;
    /// `getStaticDisplayInfo(long displayId)` → `StaticDisplayInfo`.
    pub const GET_STATIC_DISPLAY_INFO: u32 = 12;
    /// `getDynamicDisplayInfoFromId(long displayId)` → `DynamicDisplayInfo`.
    pub const GET_DYNAMIC_DISPLAY_INFO_FROM_ID: u32 = 13;
    /// `getDynamicDisplayInfoFromToken(IBinder display)` → `DynamicDisplayInfo`.
    pub const GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN: u32 = 14;
    /// `getDisplayNativePrimaries(IBinder display)` → `DisplayPrimaries`.
    pub const GET_DISPLAY_NATIVE_PRIMARIES: u32 = 15;
    /// `getBootDisplayModeSupport()` → `boolean`.
    pub const GET_BOOT_DISPLAY_MODE_SUPPORT: u32 = 19;
    /// `getHdrOutputConversionSupport()` → `boolean`.
    pub const GET_HDR_OUTPUT_CONVERSION_SUPPORT: u32 = 22;
    /// `getColorManagement()` → `boolean`.
    pub const GET_COLOR_MANAGEMENT: u32 = 33;
    /// `getCompositionPreference()` → `CompositionPreference`.
    pub const GET_COMPOSITION_PREFERENCE: u32 = 34;
    /// `getProtectedContentSupport()` → `boolean`.
    pub const GET_PROTECTED_CONTENT_SUPPORT: u32 = 38;
    /// `isWideColorDisplay(IBinder token)` → `boolean`.
    pub const IS_WIDE_COLOR_DISPLAY: u32 = 39;
    /// `getDisplayBrightnessSupport(IBinder displayToken)` → `boolean`.
    pub const GET_DISPLAY_BRIGHTNESS_SUPPORT: u32 = 48;
    /// `getMaxAcquiredBufferCount()` → `int`.
    ///
    /// The image's value. The `android-14.0.0_r75` AIDL order gives 65 (see the
    /// module docs) — a table transcribed from the tag would be eight off.
    pub const GET_MAX_ACQUIRED_BUFFER_COUNT: u32 = 57;
    /// `addWindowInfosListener(IWindowInfosListener)` → `WindowInfosListenerInfo`.
    pub const ADD_WINDOW_INFOS_LISTENER: u32 = 58;
    /// `removeWindowInfosListener(IWindowInfosListener)` → `void`.
    pub const REMOVE_WINDOW_INFOS_LISTENER: u32 = 59;
}

const WINDOW_INFOS_LISTENER_DESCRIPTOR: &str = "android.gui.IWindowInfosListener";
const WINDOW_INFOS_PUBLISHER_DESCRIPTOR: &str = "android.gui.IWindowInfosPublisher";
const ON_WINDOW_INFOS_CHANGED_CODE: u32 = 1;
const ACK_WINDOW_INFOS_RECEIVED_CODE: u32 = 1;
const INPUT_CONFIG_NO_INPUT_CHANNEL: i32 = 1 << 0;
const INPUT_CONFIG_NOT_VISIBLE: i32 = 1 << 1;
const INPUT_CONFIG_NOT_FOCUSABLE: i32 = 1 << 2;
const INPUT_CONFIG_NOT_TOUCHABLE: i32 = 1 << 3;
const INPUT_CONFIG_PREVENT_SPLITTING: i32 = 1 << 4;
const INPUT_CONFIG_WATCH_OUTSIDE_TOUCH: i32 = 1 << 9;
const INPUT_CONFIG_SLIPPERY: i32 = 1 << 10;
const LP_FLAG_NOT_FOCUSABLE: i32 = 0x0000_0008;
const LP_FLAG_NOT_TOUCHABLE: i32 = 0x0000_0010;
const LP_FLAG_WATCH_OUTSIDE_TOUCH: i32 = 0x0004_0000;
const LP_FLAG_SPLIT_TOUCH: i32 = 0x0080_0000;
const LP_FLAG_SLIPPERY: i32 = 0x2000_0000;

/// The descriptor every `ISurfaceComposer` transaction carries.
pub const DESCRIPTOR: &str = "android.gui.ISurfaceComposer";

/// `ServiceManager` name the framework looks the compositor up by
/// (`ComposerServiceAIDL.cpp`: `getService(String16("SurfaceFlinger"))`).
pub const SERVICE_NAME: &str = "SurfaceFlinger";

/// The API-34 **AIDL** name. `SurfaceComposerClient.cpp:146`
/// (`ComposerServiceAIDL::connectLocked`) asks for `SurfaceFlingerAIDL` first;
/// `SurfaceFlinger` is the pre-AIDL name the same library still falls back to.
/// The image's `DisplayEventReceiver` therefore never reaches the legacy name
/// unless this alias exists (observed: `waitForService for
/// SurfaceFlingerAIDL` failing, L1 §2).
pub const AIDL_SERVICE_NAME: &str = "SurfaceFlingerAIDL";

/// `ISurfaceComposer.VsyncSource.eVsyncSourceApp`.
pub const VSYNC_SOURCE_APP: i32 = 0;
/// `ISurfaceComposer.VsyncSource.eVsyncSourceSurfaceFlinger`.
pub const VSYNC_SOURCE_SURFACE_FLINGER: i32 = 1;
/// `ISurfaceComposer.EventRegistration.modeChanged`.
pub const EVENT_REGISTRATION_MODE_CHANGED: i32 = 1;
/// `ISurfaceComposer.EventRegistration.frameRateOverride`.
pub const EVENT_REGISTRATION_FRAME_RATE_OVERRIDE: i32 = 2;

/// The display Raydo reports: one internal logical display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayDescriptor {
    /// `PhysicalDisplayId.value` (`getPhysicalDisplayIds`).
    pub display_id: u64,
    /// `DisplayState.layerStack`.
    pub layer_stack: i32,
    /// `DisplayState.orientation` (`Rotation.Rotation0` = 0).
    pub orientation: i32,
    /// `DisplayState.layerStackSpaceRect.width`.
    pub width: i32,
    /// `DisplayState.layerStackSpaceRect.height`.
    pub height: i32,
}

impl DisplayDescriptor {
    /// The reference device's single display (`DisplayInfo::hello_views`).
    #[must_use]
    pub fn reference() -> Self {
        let info = crate::display::DisplayInfo::hello_views();
        Self {
            display_id: info.display_id as u64,
            layer_stack: info.layer_stack,
            orientation: info.rotation,
            width: info.logical_width,
            height: info.logical_height,
        }
    }
}

/// The `ISurfaceComposer` node.
pub struct SurfaceComposerService {
    pool: Arc<Mutex<ConnectionPool>>,
    /// The client-side surface bookkeeping `createConnection` hands out and
    /// `SET_TRANSACTION_STATE` applies into.
    surface: Arc<Mutex<SurfaceState>>,
    /// The `IBinder` `getPhysicalDisplayToken` answers, so a caller can pass it
    /// back to `getDisplayStats`/`getDisplayState`.
    display_token: BinderId,
    /// `createDisplayEventConnection` arguments seen, in call order. The
    /// framework passes `eVsyncSourceApp` + no registration on the
    /// `Choreographer` path; recording them is what makes a wrong value visible
    /// in the evidence stream instead of silent.
    connections: Vec<ConnectionRequest>,
    publisher_binder: BinderId,
    window_infos: Arc<Mutex<WindowInfosHub>>,
}

struct WindowInfosHub {
    wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
    surface: Arc<Mutex<SurfaceState>>,
    listeners: Vec<(i64, BinderId, i32)>,
    next_listener_id: i64,
    next_vsync_id: i64,
    unacked: std::collections::BTreeMap<i64, Vec<i64>>,
    delayed_update: bool,
    pending_deliveries: Vec<crate::host::PendingDelivery>,
}

impl WindowInfosHub {
    fn new(
        surface: Arc<Mutex<SurfaceState>>,
        wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
    ) -> Self {
        Self {
            wms,
            surface,
            listeners: Vec::new(),
            next_listener_id: 1,
            next_vsync_id: 1,
            unacked: std::collections::BTreeMap::new(),
            delayed_update: false,
            pending_deliveries: Vec::new(),
        }
    }

    fn build_delivery(&self, target: BinderId, vsync_id: i64) -> crate::host::PendingDelivery {
        let display = self
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display();
        let mut data = Parcel::new();
        let _ = data.write_interface_token(WINDOW_INFOS_LISTENER_DESCRIPTOR);
        data.write_parcelable_marker(true);
        let mut windows = Vec::new();
        if let Some(wms) = &self.wms {
            let guard = wms.lock().unwrap_or_else(|e| e.into_inner());
            let mut records: Vec<_> = guard
                .wm
                .windows
                .values()
                .filter(|r| r.state != raydo_wm::wms::WindowState::Removed)
                .cloned()
                .collect();
            records.sort_by(|a, b| b.z.cmp(&a.z).then_with(|| b.seq.cmp(&a.seq)));
            for record in records {
                let owner_pid = guard
                    .sessions
                    .get(&record.session)
                    .and_then(|s| s.process)
                    .unwrap_or(0) as i32;
                windows.push((record, owner_pid));
            }
        }
        data.write_uint32(windows.len() as u32);
        for (record, owner_pid) in &windows {
            write_window_info(&mut data, record, *owner_pid);
        }
        data.write_uint32(1);
        data.write_int32(0);
        data.write_int32(display.width);
        data.write_int32(display.height);
        data.write_float(1.0);
        data.write_float(0.0);
        data.write_float(0.0);
        data.write_float(0.0);
        data.write_float(1.0);
        data.write_float(0.0);
        data.write_int64(vsync_id);
        data.write_int64(now_ns() as i64);
        data.write_strong_binder_opt(None);
        data.set_data_position(0);
        crate::host::PendingDelivery {
            target,
            interface: WINDOW_INFOS_LISTENER_DESCRIPTOR.into(),
            code: ON_WINDOW_INFOS_CHANGED_CODE,
            method: "onWindowInfosChanged".into(),
            data,
        }
    }

    fn add_listener(&mut self, target: BinderId, owner_pid: i32) -> i64 {
        let listener_id = self.next_listener_id;
        self.next_listener_id += 1;
        if let Some((existing_id, _, _)) = self.listeners.iter().find(|(_, b, _)| *b == target) {
            return *existing_id;
        }
        self.listeners.push((listener_id, target, owner_pid));
        let vsync_id = self.next_vsync_id;
        self.next_vsync_id += 1;
        self.unacked.entry(vsync_id).or_default().push(listener_id);
        let delivery = self.build_delivery(target, vsync_id);
        self.pending_deliveries.push(delivery);
        listener_id
    }

    fn remove_listener(&mut self, target: BinderId) {
        let removed_ids: Vec<i64> = self
            .listeners
            .iter()
            .filter(|(_, b, _)| *b == target)
            .map(|(id, _, _)| *id)
            .collect();
        self.listeners.retain(|(_, b, _)| *b != target);
        for id in removed_ids {
            self.ack_all_for_listener(id);
        }
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        let mut released = Vec::new();
        let mut removed_ids = Vec::new();
        self.listeners.retain(|(id, target, owner_pid)| {
            if *owner_pid == pid {
                released.push(*target);
                removed_ids.push(*id);
                false
            } else {
                true
            }
        });
        for id in removed_ids {
            self.ack_all_for_listener(id);
        }
        released
    }

    fn notify_changed(&mut self) {
        if self.listeners.is_empty() {
            return;
        }
        if !self.unacked.is_empty() {
            self.delayed_update = true;
            return;
        }
        self.delayed_update = false;
        let vsync_id = self.next_vsync_id;
        self.next_vsync_id += 1;
        let ids: Vec<i64> = self.listeners.iter().map(|(id, _, _)| *id).collect();
        let targets: Vec<BinderId> = self.listeners.iter().map(|(_, b, _)| *b).collect();
        self.unacked.insert(vsync_id, ids);
        for target in targets {
            let delivery = self.build_delivery(target, vsync_id);
            self.pending_deliveries.push(delivery);
        }
    }

    fn ack(&mut self, vsync_id: i64, listener_id: i64) {
        if let Some(ids) = self.unacked.get_mut(&vsync_id) {
            ids.retain(|id| *id != listener_id);
            if ids.is_empty() {
                self.unacked.remove(&vsync_id);
            }
        }
        if self.unacked.is_empty() && self.delayed_update {
            self.delayed_update = false;
            self.notify_changed();
        }
    }

    fn ack_all_for_listener(&mut self, listener_id: i64) {
        let vsyncs: Vec<i64> = self.unacked.keys().copied().collect();
        for vsync_id in vsyncs {
            self.ack(vsync_id, listener_id);
        }
    }

    fn take_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        std::mem::take(&mut self.pending_deliveries)
    }
}

struct WindowInfosPublisherService {
    hub: Arc<Mutex<WindowInfosHub>>,
}

impl ServiceObject for WindowInfosPublisherService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[crate::value::Value],
    ) -> SResult<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn drain_raw_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        self.hub
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_deliveries()
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        _reply: &mut Parcel,
    ) -> SResult<bool> {
        if interface != WINDOW_INFOS_PUBLISHER_DESCRIPTOR {
            return Ok(false);
        }
        if code == ACK_WINDOW_INFOS_RECEIVED_CODE {
            let vsync_id = data.read_int64().map_err(perr)?;
            let listener_id = data.read_int64().map_err(perr)?;
            self.hub
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ack(vsync_id, listener_id);
            return Ok(true);
        }
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code,
            method: format!("code {code}"),
        })
    }
}

/// One recorded `createDisplayEventConnection` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionRequest {
    /// `VsyncSource` as the caller sent it.
    pub vsync_source: i32,
    /// `EventRegistration` flags as the caller sent them.
    pub event_registration: i32,
    /// `true` when a non-null layer handle accompanied the request.
    pub has_layer: bool,
}

impl SurfaceComposerService {
    /// Serve `pool`; `display_token` is the aux binder
    /// `getPhysicalDisplayToken` returns.
    #[must_use]
    pub fn new(
        pool: Arc<Mutex<ConnectionPool>>,
        display_token: BinderId,
        surface: Arc<Mutex<SurfaceState>>,
    ) -> Self {
        let window_infos = Arc::new(Mutex::new(WindowInfosHub::new(Arc::clone(&surface), None)));
        Self {
            pool,
            surface,
            display_token,
            connections: Vec::new(),
            publisher_binder: BinderId::NULL,
            window_infos,
        }
    }

    /// Attach a shared `WindowInfosHub` and publisher binder.
    #[must_use]
    fn with_window_infos_hub(
        mut self,
        window_infos: Arc<Mutex<WindowInfosHub>>,
        publisher_binder: BinderId,
    ) -> Self {
        self.window_infos = window_infos;
        self.publisher_binder = publisher_binder;
        self
    }

    fn current_display(&self) -> DisplayDescriptor {
        self.surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display()
    }

    /// The surface state, for a test/runtime that installs this node directly.
    #[must_use]
    pub fn surface_state(&self) -> Arc<Mutex<SurfaceState>> {
        Arc::clone(&self.surface)
    }

    /// The `createDisplayEventConnection` calls seen so far.
    #[must_use]
    pub fn connections(&self) -> &[ConnectionRequest] {
        &self.connections
    }
}

impl ServiceObject for SurfaceComposerService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[crate::value::Value],
    ) -> SResult<crate::host::CallResult> {
        // `android.gui` has no `raydo-aidl` tables (W-R §1): every transaction of
        // this native interface is served by `raw_transact`.
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn next_delivery_deadline(&self) -> Option<std::time::Instant> {
        self.surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .next_delivery_deadline()
    }

    fn drain_raw_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        let mut out = self
            .surface
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_deliveries();
        out.append(
            &mut self
                .window_infos
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_deliveries(),
        );
        out
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        self.window_infos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .process_died(pid)
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> SResult<bool> {
        // `Transaction::apply` uses the **legacy** interface
        // (`android.ui.ISurfaceComposer`, `SET_TRANSACTION_STATE` = 8) on the
        // same `SurfaceFlinger` binder the AIDL calls use. Dispatch on the
        // token before the code, because code 8 means different methods on the
        // two interfaces.
        if interface == surface_client::LEGACY_COMPOSER_DESCRIPTOR {
            return match code {
                surface_client::SET_TRANSACTION_STATE => {
                    let res = surface_client::apply_transaction_state(&self.surface, data, reply)?;
                    self.window_infos
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .notify_changed();
                    Ok(res)
                }
                _ => Err(ServiceError::UnsupportedAndroidApi {
                    interface: surface_client::LEGACY_COMPOSER_DESCRIPTOR.to_string(),
                    code,
                    method: format!("code {code}"),
                }),
            };
        }
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        match code {
            codes::BOOT_FINISHED => {
                exception::write_no_exception(reply);
                Ok(true)
            }
            codes::CREATE_CONNECTION => {
                exception::write_no_exception(reply);
                reply.write_strong_binder_opt(Some(
                    self.surface
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .client_binder,
                ));
                Ok(true)
            }
            codes::CREATE_DISPLAY_EVENT_CONNECTION => {
                // VsyncSource (int32: a byte-backed AIDL enum on a writeByte
                // that libbinder implements as writeInt32), EventRegistration
                // (int32), then the nullable layer handle.
                let vsync_source = data.read_int32().map_err(perr)?;
                let event_registration = data.read_int32().map_err(perr)?;
                let layer = data.read_strong_binder().map_err(perr)?;
                if vsync_source != VSYNC_SOURCE_APP && vsync_source != VSYNC_SOURCE_SURFACE_FLINGER
                {
                    return Err(ServiceError::BadRequest {
                        interface: DESCRIPTOR.to_string(),
                        method: "createDisplayEventConnection".into(),
                        detail: format!("unknown VsyncSource {vsync_source}"),
                    });
                }
                self.connections.push(ConnectionRequest {
                    vsync_source,
                    event_registration,
                    has_layer: layer.is_some(),
                });
                let display = self.current_display();
                let binder = self
                    .pool
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .open_next(display.display_id, PERIOD_NS_60HZ)?;
                exception::write_no_exception(reply);
                reply.write_strong_binder_opt(Some(binder));
                Ok(true)
            }
            codes::GET_PHYSICAL_DISPLAY_IDS => {
                let display = self.current_display();
                exception::write_no_exception(reply);
                reply
                    .write_int64_array(Some(&[display.display_id as i64]))
                    .map_err(perr)?;
                Ok(true)
            }
            codes::GET_PHYSICAL_DISPLAY_TOKEN => {
                let _display_id = data.read_int64().map_err(perr)?;
                exception::write_no_exception(reply);
                reply.write_strong_binder_opt(Some(self.display_token));
                Ok(true)
            }
            codes::GET_SUPPORTED_FRAME_TIMESTAMPS => {
                exception::write_no_exception(reply);
                // FrameEvent::POSTED (0) .. FrameEvent::RELEASE (9);
                // EVENT_COUNT (10) is not an event.
                reply
                    .write_int32_array(Some(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]))
                    .map_err(perr)?;
                Ok(true)
            }
            codes::GET_DISPLAY_STATS => {
                let _display = data.read_strong_binder().map_err(perr)?;
                exception::write_no_exception(reply);
                reply.write_parcelable_marker(true);
                reply.write_int32(20);
                reply.write_int64(now_ns());
                reply.write_int64(PERIOD_NS_60HZ);
                Ok(true)
            }
            codes::GET_DISPLAY_STATE => {
                let _display = data.read_strong_binder().map_err(perr)?;
                let display = self.current_display();
                exception::write_no_exception(reply);
                reply.write_parcelable_marker(true);
                reply.write_int32(28);
                reply.write_int32(display.layer_stack);
                reply.write_int32(display.orientation);
                reply.write_parcelable_marker(true);
                reply.write_int32(12);
                reply.write_int32(display.width);
                reply.write_int32(display.height);
                Ok(true)
            }
            codes::GET_STATIC_DISPLAY_INFO => {
                let _display_id = data.read_int64().map_err(perr)?;
                exception::write_no_exception(reply);
                write_static_display_info(reply)?;
                Ok(true)
            }
            codes::GET_DYNAMIC_DISPLAY_INFO_FROM_ID => {
                let _display_id = data.read_int64().map_err(perr)?;
                exception::write_no_exception(reply);
                write_dynamic_display_info(reply)?;
                Ok(true)
            }
            codes::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN => {
                let _display = data.read_strong_binder().map_err(perr)?;
                exception::write_no_exception(reply);
                write_dynamic_display_info(reply)?;
                Ok(true)
            }
            codes::GET_DISPLAY_NATIVE_PRIMARIES => {
                let _display = data.read_strong_binder().map_err(perr)?;
                exception::write_no_exception(reply);
                write_display_native_primaries(reply);
                Ok(true)
            }
            codes::GET_BOOT_DISPLAY_MODE_SUPPORT
            | codes::GET_HDR_OUTPUT_CONVERSION_SUPPORT
            | codes::GET_COLOR_MANAGEMENT
            | codes::GET_PROTECTED_CONTENT_SUPPORT => {
                exception::write_no_exception(reply);
                reply.write_bool(false);
                Ok(true)
            }
            codes::GET_COMPOSITION_PREFERENCE => {
                exception::write_no_exception(reply);
                write_composition_preference(reply);
                Ok(true)
            }
            codes::IS_WIDE_COLOR_DISPLAY | codes::GET_DISPLAY_BRIGHTNESS_SUPPORT => {
                let _display = data.read_strong_binder().map_err(perr)?;
                exception::write_no_exception(reply);
                reply.write_bool(false);
                Ok(true)
            }
            codes::GET_MAX_ACQUIRED_BUFFER_COUNT => {
                exception::write_no_exception(reply);
                // The stock answer is small; the release contract (not the
                // pool depth) is what keeps a session's frame budget bounded
                // (W11). Never a display-pipeline number larger than the phone's.
                let acquired = std::env::var("RAYDO_MAX_ACQUIRED_BUFFERS")
                    .ok()
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|v| *v > 0 && *v <= 64)
                    .unwrap_or(DEFAULT_MAX_ACQUIRED_BUFFERS);
                reply.write_int32(acquired as i32);
                Ok(true)
            }
            codes::ADD_WINDOW_INFOS_LISTENER => {
                let listener = data.read_strong_binder().map_err(perr)?;
                let owner_pid = raydo_parcel::calling_pid();
                let listener_id = if let Some(target) = listener {
                    self.window_infos
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .add_listener(target, owner_pid)
                } else {
                    0
                };
                exception::write_no_exception(reply);
                reply.write_parcelable_marker(true);
                write_structured_parcelable(reply, |p| {
                    p.write_int64(listener_id);
                    let publisher = if self.publisher_binder.is_null() {
                        None
                    } else {
                        Some(self.publisher_binder)
                    };
                    p.write_strong_binder_opt(publisher);
                });
                Ok(true)
            }
            codes::REMOVE_WINDOW_INFOS_LISTENER => {
                let listener = data.read_strong_binder().map_err(perr)?;
                if let Some(target) = listener {
                    self.window_infos
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove_listener(target);
                }
                exception::write_no_exception(reply);
                Ok(true)
            }
            _ => Err(ServiceError::UnsupportedAndroidApi {
                interface: DESCRIPTOR.to_string(),
                code,
                method: method_name(code).map_or_else(|| format!("code {code}"), str::to_string),
            }),
        }
    }
}

/// BLAST's acquired-buffer budget when `RAYDO_MAX_ACQUIRED_BUFFERS` is unset.
///
/// The stock-like value (see the module docs); the buffer *pool* is
/// `maxDequeued(2) + this`, and the release path (not the pool) is what makes a
/// long session allocate a bounded number of buffers (W11: 2 allocations across
/// 832 stored frames).
pub const DEFAULT_MAX_ACQUIRED_BUFFERS: u32 = 2;

/// Best-effort method name for a code, for the structured-unsupported record.
#[must_use]
pub fn method_name(code: u32) -> Option<&'static str> {
    Some(match code {
        codes::BOOT_FINISHED => "bootFinished",
        codes::CREATE_DISPLAY_EVENT_CONNECTION => "createDisplayEventConnection",
        codes::CREATE_CONNECTION => "createConnection",
        codes::GET_PHYSICAL_DISPLAY_IDS => "getPhysicalDisplayIds",
        codes::GET_PHYSICAL_DISPLAY_TOKEN => "getPhysicalDisplayToken",
        codes::GET_SUPPORTED_FRAME_TIMESTAMPS => "getSupportedFrameTimestamps",
        codes::GET_DISPLAY_STATS => "getDisplayStats",
        codes::GET_DISPLAY_STATE => "getDisplayState",
        codes::GET_STATIC_DISPLAY_INFO => "getStaticDisplayInfo",
        codes::GET_DYNAMIC_DISPLAY_INFO_FROM_ID => "getDynamicDisplayInfoFromId",
        codes::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN => "getDynamicDisplayInfoFromToken",
        codes::GET_DISPLAY_NATIVE_PRIMARIES => "getDisplayNativePrimaries",
        codes::GET_BOOT_DISPLAY_MODE_SUPPORT => "getBootDisplayModeSupport",
        codes::GET_HDR_OUTPUT_CONVERSION_SUPPORT => "getHdrOutputConversionSupport",
        codes::GET_COLOR_MANAGEMENT => "getColorManagement",
        codes::GET_COMPOSITION_PREFERENCE => "getCompositionPreference",
        codes::GET_PROTECTED_CONTENT_SUPPORT => "getProtectedContentSupport",
        codes::IS_WIDE_COLOR_DISPLAY => "isWideColorDisplay",
        codes::GET_DISPLAY_BRIGHTNESS_SUPPORT => "getDisplayBrightnessSupport",
        codes::GET_MAX_ACQUIRED_BUFFER_COUNT => "getMaxAcquiredBufferCount",
        codes::ADD_WINDOW_INFOS_LISTENER => "addWindowInfosListener",
        codes::REMOVE_WINDOW_INFOS_LISTENER => "removeWindowInfosListener",
        _ => return None,
    })
}

fn perr(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(format!("{DESCRIPTOR}: parcel: {e}"))
}

const DISPLAY_CONNECTION_INTERNAL: i32 = 0;
const DATASPACE_V0_SRGB: i32 = 142_671_872;
const PIXEL_FORMAT_RGBA_8888: i32 = 1;
const PREFERRED_BOOT_DISPLAY_MODE_NONE: i32 = -1;
const DISPLAY_MODE_GROUP_NONE: i32 = -1;
const SRGB_PRIMARIES: [[f32; 3]; 4] = [
    [0.4123, 0.2126, 0.0193],
    [0.3576, 0.7152, 0.1192],
    [0.1805, 0.0722, 0.9506],
    [0.9505, 1.0, 1.0891],
];

/// Write the `gui::StaticDisplayInfo` parcelable of the single internal display.
fn write_static_display_info(reply: &mut Parcel) -> SResult<()> {
    let info = crate::display::DisplayInfo::hello_views();
    reply.write_parcelable_marker(true);
    reply.write_int32(24);
    reply.write_int32(DISPLAY_CONNECTION_INTERNAL);
    reply.write_float(info.density_dpi as f32 / 160.0);
    reply.write_bool(false);
    reply.write_parcelable_marker(false);
    reply.write_int32(info.install_orientation);
    Ok(())
}

/// Body size of the image's `gui::DisplayMode` wire form, which has no
/// `vsyncRate` field (`libgui` writes `peakRefreshRate` then `appVsyncOffset`).
fn display_mode_body_size(mode: &crate::display::DisplayMode) -> i32 {
    68 + 4 * mode.supported_hdr_types.len() as i32
}

/// Write one `gui::DisplayMode` entry of the supported display mode list.
fn write_display_mode_parcelable(
    reply: &mut Parcel,
    mode: &crate::display::DisplayMode,
    info: &crate::display::DisplayInfo,
) -> SResult<()> {
    reply.write_parcelable_marker(true);
    reply.write_int32(display_mode_body_size(mode));
    reply.write_int32(mode.mode_id);
    reply.write_parcelable_marker(true);
    reply.write_int32(12);
    reply.write_int32(mode.width);
    reply.write_int32(mode.height);
    reply.write_float(info.physical_x_dpi);
    reply.write_float(info.physical_y_dpi);
    reply.write_int32_array(Some(&mode.supported_hdr_types))
        .map_err(perr)?;
    reply.write_float(mode.refresh_rate);
    reply.write_int64(info.app_vsync_offset_nanos);
    reply.write_int64(0);
    reply.write_int64(info.presentation_deadline_nanos);
    reply.write_int32(DISPLAY_MODE_GROUP_NONE);
    Ok(())
}

/// Write the `gui::DynamicDisplayInfo` parcelable of the single internal display.
fn write_dynamic_display_info(reply: &mut Parcel) -> SResult<()> {
    let info = crate::display::DisplayInfo::hello_views();
    let hdr_types: [i32; 0] = [];
    let hdr_body = 20 + 4 * hdr_types.len() as i32;
    let mut modes_bytes = 4;
    for mode in &info.supported_modes {
        modes_bytes += 4 + display_mode_body_size(mode);
    }
    let colors_bytes = 4 + 4 * info.supported_color_modes.len() as i32;
    let body =
        4 + modes_bytes + 4 + 4 + colors_bytes + 4 + 4 + hdr_body + 4 + 4 + 4;
    reply.write_parcelable_marker(true);
    reply.write_int32(body);
    reply.write_int32(info.supported_modes.len() as i32);
    for mode in &info.supported_modes {
        write_display_mode_parcelable(reply, mode, &info)?;
    }
    reply.write_int32(info.mode_id);
    reply.write_float(info.refresh_rate);
    reply
        .write_int32_array(Some(&info.supported_color_modes))
        .map_err(perr)?;
    reply.write_int32(info.color_mode);
    reply.write_parcelable_marker(true);
    reply.write_int32(hdr_body);
    reply.write_int32_array(Some(&hdr_types)).map_err(perr)?;
    reply.write_float(0.0);
    reply.write_float(0.0);
    reply.write_float(0.0);
    reply.write_bool(false);
    reply.write_bool(false);
    reply.write_int32(PREFERRED_BOOT_DISPLAY_MODE_NONE);
    Ok(())
}

/// Write the sRGB `gui::DisplayPrimaries` parcelable of the internal display.
fn write_display_native_primaries(reply: &mut Parcel) {
    reply.write_parcelable_marker(true);
    reply.write_int32(84);
    for primary in SRGB_PRIMARIES {
        reply.write_parcelable_marker(true);
        reply.write_int32(16);
        reply.write_float(primary[0]);
        reply.write_float(primary[1]);
        reply.write_float(primary[2]);
    }
}

/// Write the `gui::CompositionPreference` of the sRGB RGBA_8888 display.
fn write_composition_preference(reply: &mut Parcel) {
    reply.write_parcelable_marker(true);
    reply.write_int32(20);
    reply.write_int32(DATASPACE_V0_SRGB);
    reply.write_int32(PIXEL_FORMAT_RGBA_8888);
    reply.write_int32(DATASPACE_V0_SRGB);
    reply.write_int32(PIXEL_FORMAT_RGBA_8888);
}

fn write_structured_parcelable(parcel: &mut Parcel, body: impl FnOnce(&mut Parcel)) {
    let start = parcel.data_position();
    let objects_before = parcel.objects_count();
    parcel.write_int32(0);
    body(parcel);
    let end = parcel.data_position();
    let binder_stability_bytes = (parcel.objects_count() - objects_before) * 4;
    parcel.set_data_position(start);
    parcel.write_int32((end - start + binder_stability_bytes) as i32);
    parcel.set_data_position(end);
}

fn write_window_info(parcel: &mut Parcel, record: &raydo_wm::wms::WindowRecord, owner_pid: i32) {
    let name = record
        .params
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!record.surface_name.is_empty()).then_some(record.surface_name.as_str()))
        .unwrap_or("Window");
    let package_name = record.params.package_name.as_deref().unwrap_or("");
    let window_token = record.callback.or(Some(BinderId(record.id)));
    let alpha = if record.params.alpha < 0.0 {
        1.0
    } else {
        record.params.alpha.clamp(0.0, 1.0)
    };
    let mut input_config = 0;
    if record.input_channel_handle <= 0 {
        input_config |= INPUT_CONFIG_NO_INPUT_CHANNEL;
    }
    if !record.visible {
        input_config |= INPUT_CONFIG_NOT_VISIBLE;
    }
    if (record.params.flags & LP_FLAG_NOT_FOCUSABLE) != 0 {
        input_config |= INPUT_CONFIG_NOT_FOCUSABLE;
    }
    if (record.params.flags & LP_FLAG_NOT_TOUCHABLE) != 0 {
        input_config |= INPUT_CONFIG_NOT_TOUCHABLE;
    }
    if (record.params.flags & LP_FLAG_SPLIT_TOUCH) == 0 {
        input_config |= INPUT_CONFIG_PREVENT_SPLITTING;
    }
    if (record.params.flags & LP_FLAG_WATCH_OUTSIDE_TOUCH) != 0 {
        input_config |= INPUT_CONFIG_WATCH_OUTSIDE_TOUCH;
    }
    if (record.params.flags & LP_FLAG_SLIPPERY) != 0 {
        input_config |= INPUT_CONFIG_SLIPPERY;
    }
    let width = (record.frame.right - record.frame.left).max(0);
    let height = (record.frame.bottom - record.frame.top).max(0);

    parcel.write_int32(1);
    parcel.write_strong_binder_opt(window_token);
    parcel.write_int64(5_000_000_000);
    parcel.write_int32(record.id as i32);
    let _ = parcel.write_string16(name);
    parcel.write_int32(record.params.flags);
    parcel.write_int32(record.params.type_);
    parcel.write_int32(record.frame.left);
    parcel.write_int32(record.frame.top);
    parcel.write_int32(record.frame.right);
    parcel.write_int32(record.frame.bottom);
    parcel.write_int32(0);
    parcel.write_float(1.0);
    parcel.write_float(alpha);
    parcel.write_float(1.0);
    parcel.write_float(0.0);
    parcel.write_float(0.0);
    parcel.write_float(0.0);
    parcel.write_float(1.0);
    parcel.write_float(0.0);
    parcel.write_int32(0);
    parcel.write_int32(owner_pid);
    parcel.write_int32(0);
    let _ = parcel.write_string16(package_name);
    parcel.write_int32(input_config);
    parcel.write_int32(0);
    write_structured_parcelable(parcel, |p| {
        p.write_strong_binder_opt(record.params.token);
        let _ = p.write_string16(name);
        p.write_int64(5_000);
    });
    if width > 0 && height > 0 {
        parcel.write_int32(20);
        parcel.write_uint32(1);
        parcel.write_int32(record.frame.left);
        parcel.write_int32(record.frame.top);
        parcel.write_int32(record.frame.right);
        parcel.write_int32(record.frame.bottom);
    } else {
        parcel.write_int32(4);
        parcel.write_uint32(0);
    }
    parcel.write_bool(false);
    parcel.write_strong_binder_opt(None);
    parcel.write_strong_binder_opt(window_token);
    parcel.write_strong_binder_opt(None);
}

/// The auxiliary binder descriptor `getPhysicalDisplayToken` answers with.
pub const DISPLAY_TOKEN_DESCRIPTOR: &str = "android.gui.PhysicalDisplayToken";

/// Install the `SurfaceFlinger` node and its connection pool on `host`.
///
/// Returns the pool so a test (or the runtime) can inspect the connection
/// objects without going through `ServiceHost::as_any_mut`.
pub fn install(
    host: &mut crate::host::ServiceHost,
    display: DisplayDescriptor,
) -> Arc<Mutex<ConnectionPool>> {
    install_full(host, display).0
}

/// Install both halves and return `(frame-clock pool, surface state)`.
///
/// `registry::install` only needs the pool (it is what
/// `createDisplayEventConnection` allocates from); a test that drives
/// `createConnection`/`createSurface`/`setTransactionState` needs the surface
/// state to assert the latest-buffer store and the queued callbacks without a
/// guest process.
pub fn install_full(
    host: &mut crate::host::ServiceHost,
    display: DisplayDescriptor,
) -> (Arc<Mutex<ConnectionPool>>, Arc<Mutex<SurfaceState>>) {
    install_full_with_wms(host, display, None)
}

/// Install both halves with WMS state so `addWindowInfosListener` can report windows.
pub fn install_full_with_wms(
    host: &mut crate::host::ServiceHost,
    display: DisplayDescriptor,
    wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
) -> (Arc<Mutex<ConnectionPool>>, Arc<Mutex<SurfaceState>>) {
    let surface = surface_client::install(host, display);
    let pool = display_events::install(host);
    let token = host.register_aux(DISPLAY_TOKEN_DESCRIPTOR);
    let window_infos = Arc::new(Mutex::new(WindowInfosHub::new(Arc::clone(&surface), wms)));
    let publisher = host.register_dynamic(
        WINDOW_INFOS_PUBLISHER_DESCRIPTOR,
        Box::new(WindowInfosPublisherService {
            hub: Arc::clone(&window_infos),
        }),
    );
    host.register_dynamic_named(
        SERVICE_NAME,
        DESCRIPTOR,
        Box::new(
            SurfaceComposerService::new(Arc::clone(&pool), token, Arc::clone(&surface))
                .with_window_infos_hub(window_infos, publisher),
        ),
    );
    host.alias_service_name(AIDL_SERVICE_NAME, DESCRIPTOR);
    (pool, surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_codes_are_pinned() {
        // Read out of the image's `BpSurfaceComposer::<method>` immediates.
        assert_eq!(codes::CREATE_DISPLAY_EVENT_CONNECTION, 2);
        assert_eq!(codes::CREATE_CONNECTION, 3);
        assert_eq!(codes::GET_PHYSICAL_DISPLAY_IDS, 6);
        assert_eq!(codes::GET_PHYSICAL_DISPLAY_TOKEN, 7);
        assert_eq!(codes::GET_SUPPORTED_FRAME_TIMESTAMPS, 8);
        assert_eq!(codes::GET_DISPLAY_STATS, 10);
        assert_eq!(codes::GET_DISPLAY_STATE, 11);
        assert_eq!(codes::GET_STATIC_DISPLAY_INFO, 12);
        assert_eq!(codes::GET_DYNAMIC_DISPLAY_INFO_FROM_ID, 13);
        assert_eq!(codes::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN, 14);
        assert_eq!(codes::GET_DISPLAY_NATIVE_PRIMARIES, 15);
        assert_eq!(codes::GET_BOOT_DISPLAY_MODE_SUPPORT, 19);
        assert_eq!(codes::GET_HDR_OUTPUT_CONVERSION_SUPPORT, 22);
        assert_eq!(codes::GET_COLOR_MANAGEMENT, 33);
        assert_eq!(codes::GET_COMPOSITION_PREFERENCE, 34);
        assert_eq!(codes::GET_PROTECTED_CONTENT_SUPPORT, 38);
        assert_eq!(codes::IS_WIDE_COLOR_DISPLAY, 39);
        assert_eq!(codes::GET_DISPLAY_BRIGHTNESS_SUPPORT, 48);
        // The image, not the r75 tag (the tag's declaration order gives 65).
        assert_eq!(codes::GET_MAX_ACQUIRED_BUFFER_COUNT, 57);
    }

    #[test]
    fn method_names_cover_every_implemented_code() {
        for code in [
            codes::BOOT_FINISHED,
            codes::CREATE_DISPLAY_EVENT_CONNECTION,
            codes::GET_PHYSICAL_DISPLAY_IDS,
            codes::GET_PHYSICAL_DISPLAY_TOKEN,
            codes::GET_SUPPORTED_FRAME_TIMESTAMPS,
            codes::GET_DISPLAY_STATS,
            codes::GET_DISPLAY_STATE,
            codes::GET_STATIC_DISPLAY_INFO,
            codes::GET_DYNAMIC_DISPLAY_INFO_FROM_ID,
            codes::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN,
            codes::GET_DISPLAY_NATIVE_PRIMARIES,
            codes::GET_BOOT_DISPLAY_MODE_SUPPORT,
            codes::GET_HDR_OUTPUT_CONVERSION_SUPPORT,
            codes::GET_COLOR_MANAGEMENT,
            codes::GET_COMPOSITION_PREFERENCE,
            codes::GET_PROTECTED_CONTENT_SUPPORT,
            codes::IS_WIDE_COLOR_DISPLAY,
            codes::GET_DISPLAY_BRIGHTNESS_SUPPORT,
            codes::GET_MAX_ACQUIRED_BUFFER_COUNT,
        ] {
            assert!(method_name(code).is_some(), "code {code} has no name");
        }
        assert!(method_name(9999).is_none());
    }

    fn reply_with(code: u32, write_args: impl FnOnce(&mut Parcel)) -> Parcel {
        let mut host = crate::host::ServiceHost::standard();
        let sf = host
            .check_service(SERVICE_NAME)
            .unwrap()
            .expect("SurfaceFlinger");
        let mut data = Parcel::new();
        data.write_interface_token(DESCRIPTOR).unwrap();
        write_args(&mut data);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(sf, code, &mut data, &mut reply, 0).unwrap();
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), crate::exception::NO_EXCEPTION);
        reply
    }

    fn display_reply(code: u32) -> Parcel {
        reply_with(code, |data| data.write_strong_binder_opt(None))
    }

    #[test]
    fn display_stats_reply_has_aosp_aidl_presence_marker_and_body_size() {
        let mut reply = display_reply(codes::GET_DISPLAY_STATS);
        assert_eq!(reply.data_size(), 4 + 4 + 4 + 8 + 8);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 20);
        let _vsync_time = reply.read_int64().unwrap();
        assert_eq!(reply.read_int64().unwrap(), PERIOD_NS_60HZ);
        assert_eq!(reply.data_avail(), 0);
    }

    #[test]
    fn display_state_reply_has_nested_size_parcelable_layout() {
        let reference = DisplayDescriptor::reference();
        let mut reply = display_reply(codes::GET_DISPLAY_STATE);
        assert_eq!(reply.data_size(), 4 + 4 + 4 + 4 + 4 + 4 + 4 + 4 + 4);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 28);
        assert_eq!(reply.read_int32().unwrap(), reference.layer_stack);
        assert_eq!(reply.read_int32().unwrap(), reference.orientation);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 12);
        assert_eq!(reply.read_int32().unwrap(), reference.width);
        assert_eq!(reply.read_int32().unwrap(), reference.height);
        assert_eq!(reply.data_avail(), 0);
    }

    #[test]
    fn static_display_info_reply_has_parcelable_layout() {
        let mut reply = reply_with(codes::GET_STATIC_DISPLAY_INFO, |data| {
            data.write_int64(0);
        });
        assert_eq!(reply.data_size(), 4 + 4 + 24);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 24);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_float().unwrap(), 420.0 / 160.0);
        assert_eq!(reply.read_bool().unwrap(), false);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.data_avail(), 0);
    }

    #[test]
    fn dynamic_display_info_reply_has_mode_and_hdr_layout() {
        let mut reply = reply_with(codes::GET_DYNAMIC_DISPLAY_INFO_FROM_ID, |data| {
            data.write_int64(0);
        });
        assert_eq!(reply.data_size(), 4 + 4 + 136);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 136);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 68);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 12);
        assert_eq!(reply.read_int32().unwrap(), 1080);
        assert_eq!(reply.read_int32().unwrap(), 2400);
        assert_eq!(reply.read_float().unwrap(), 420.0);
        assert_eq!(reply.read_float().unwrap(), 420.0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_float().unwrap(), 60.000004);
        assert_eq!(reply.read_int64().unwrap(), 0);
        assert_eq!(reply.read_int64().unwrap(), 0);
        assert_eq!(reply.read_int64().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), -1);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_float().unwrap(), 60.000004);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 20);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_float().unwrap(), 0.0);
        assert_eq!(reply.read_float().unwrap(), 0.0);
        assert_eq!(reply.read_float().unwrap(), 0.0);
        assert_eq!(reply.read_bool().unwrap(), false);
        assert_eq!(reply.read_bool().unwrap(), false);
        assert_eq!(reply.read_int32().unwrap(), -1);
        assert_eq!(reply.data_avail(), 0);

        let mut from_token = reply_with(codes::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN, |data| {
            data.write_strong_binder_opt(None);
        });
        assert_eq!(from_token.data_size(), 4 + 4 + 136);
        assert_eq!(from_token.read_int32().unwrap(), 1);
        assert_eq!(from_token.read_int32().unwrap(), 136);
        assert_eq!(from_token.read_int32().unwrap(), 1);
    }

    #[test]
    fn display_native_primaries_reply_has_cie_xyz_layout() {
        let mut reply = reply_with(codes::GET_DISPLAY_NATIVE_PRIMARIES, |data| {
            data.write_strong_binder_opt(None);
        });
        assert_eq!(reply.data_size(), 4 + 4 + 84);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 84);
        for (x, y, z) in [
            (0.4123, 0.2126, 0.0193),
            (0.3576, 0.7152, 0.1192),
            (0.1805, 0.0722, 0.9506),
            (0.9505, 1.0, 1.0891),
        ] {
            assert_eq!(reply.read_int32().unwrap(), 1);
            assert_eq!(reply.read_int32().unwrap(), 16);
            assert_eq!(reply.read_float().unwrap(), x);
            assert_eq!(reply.read_float().unwrap(), y);
            assert_eq!(reply.read_float().unwrap(), z);
        }
        assert_eq!(reply.data_avail(), 0);
    }

    #[test]
    fn composition_preference_reply_has_parcelable_layout() {
        let mut reply = reply_with(codes::GET_COMPOSITION_PREFERENCE, |_data| {});
        assert_eq!(reply.data_size(), 4 + 4 + 20);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int32().unwrap(), 20);
        assert_eq!(reply.read_int32().unwrap(), DATASPACE_V0_SRGB);
        assert_eq!(reply.read_int32().unwrap(), PIXEL_FORMAT_RGBA_8888);
        assert_eq!(reply.read_int32().unwrap(), DATASPACE_V0_SRGB);
        assert_eq!(reply.read_int32().unwrap(), PIXEL_FORMAT_RGBA_8888);
        assert_eq!(reply.data_avail(), 0);
    }

    #[test]
    fn display_capability_replies_are_false() {
        for code in [
            codes::GET_BOOT_DISPLAY_MODE_SUPPORT,
            codes::GET_HDR_OUTPUT_CONVERSION_SUPPORT,
            codes::GET_COLOR_MANAGEMENT,
            codes::GET_PROTECTED_CONTENT_SUPPORT,
        ] {
            let mut reply = reply_with(code, |_data| {});
            assert_eq!(reply.data_size(), 4 + 4);
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(reply.data_avail(), 0);
        }
        for code in [
            codes::IS_WIDE_COLOR_DISPLAY,
            codes::GET_DISPLAY_BRIGHTNESS_SUPPORT,
        ] {
            let mut reply = reply_with(code, |data| data.write_strong_binder_opt(None));
            assert_eq!(reply.data_size(), 4 + 4);
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(reply.data_avail(), 0);
        }
    }

    #[test]
    fn reference_display_is_the_one_display_manager_reports() {
        let d = DisplayDescriptor::reference();
        assert_eq!(d.display_id, 0);
        assert_eq!((d.width, d.height), (1080, 2400));
        assert_eq!(d.orientation, 0);
    }

    #[test]
    fn add_and_remove_window_infos_listener_deliver_initial_update() {
        let mut host = crate::host::ServiceHost::new();
        let wms = Arc::new(Mutex::new(crate::wms::WmsState::new()));
        let _ = install_full_with_wms(&mut host, DisplayDescriptor::reference(), Some(wms));
        let sf = host.check_service(SERVICE_NAME).unwrap().unwrap();
        let listener = BinderId(777);

        let mut req = Parcel::new();
        req.write_interface_token(DESCRIPTOR).unwrap();
        req.write_strong_binder(listener);
        req.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(sf, codes::ADD_WINDOW_INFOS_LISTENER, &mut req, &mut reply, 0)
            .unwrap();
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        let size = reply.read_int32().unwrap();
        assert!(size > 8);
        assert_eq!(reply.read_int64().unwrap(), 1);
        assert!(reply.read_strong_binder().unwrap().is_some());
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].target, listener);
        assert_eq!(deliveries[0].code, ON_WINDOW_INFOS_CHANGED_CODE);

        let mut rm = Parcel::new();
        rm.write_interface_token(DESCRIPTOR).unwrap();
        rm.write_strong_binder(listener);
        rm.set_data_position(0);
        let mut rm_reply = Parcel::new();
        host.transact(
            sf,
            codes::REMOVE_WINDOW_INFOS_LISTENER,
            &mut rm,
            &mut rm_reply,
            0,
        )
        .unwrap();
    }

    #[test]
    fn window_infos_ack_gating_dead_process_and_flags() {
        let mut host = crate::host::ServiceHost::new();
        let surface = surface_client::install(&mut host, DisplayDescriptor::reference());
        let mut hub = WindowInfosHub::new(surface, None);
        let l1 = BinderId(1001);
        let l2 = BinderId(1002);
        let _id1 = hub.add_listener(l1, 50);
        let id2 = hub.add_listener(l2, 60);
        assert_eq!(hub.take_deliveries().len(), 2);

        hub.notify_changed();
        assert!(hub.take_deliveries().is_empty());
        assert!(hub.delayed_update);

        let released = hub.process_died(50);
        assert_eq!(released, vec![l1]);
        assert!(hub.take_deliveries().is_empty());

        hub.ack(2, id2);
        let flushed = hub.take_deliveries();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].target, l2);
        assert!(!hub.delayed_update);

        let mut p = Parcel::new();
        let mut record = raydo_wm::wms::WindowRecord {
            id: 1,
            session: 1,
            callback: Some(BinderId(99)),
            params: raydo_wm::codec::LayoutParams {
                alpha: 0.0,
                flags: LP_FLAG_NOT_FOCUSABLE | LP_FLAG_NOT_TOUCHABLE | LP_FLAG_WATCH_OUTSIDE_TOUCH,
                ..raydo_wm::codec::LayoutParams::default()
            },
            frame: raydo_wm::geom::RectI { left: 0, top: 0, right: 100, bottom: 100 },
            display_frame: raydo_wm::geom::RectI { left: 0, top: 0, right: 100, bottom: 100 },
            parent_frame: raydo_wm::geom::RectI { left: 0, top: 0, right: 100, bottom: 100 },
            attached_in_parent: false,
            visible: true,
            has_surface: true,
            surface_handle: None,
            surface_name: "zero-alpha".into(),
            input_channel_handle: 1,
            requested_visible_types: 0,
            focusable: false,
            z: 1,
            seq: 1,
            kind: raydo_wm::layers::WindowKind::Application,
            relayout_seq: 1,
            insets_state: raydo_wm::codec::InsetsState {
                display_frame: raydo_wm::geom::RectI::default(),
                display_cutout: raydo_wm::codec::Cutout::NoCutout,
                rounded_corners: None,
                rounded_corner_frame: raydo_wm::geom::RectI::default(),
                privacy_indicator_bounds: None,
                display_shape: None,
                sources: Vec::new(),
            },
            insets_controls: raydo_wm::codec::InsetsSourceControlArray::default(),
            state: raydo_wm::wms::WindowState::Drawn,
            first_relayout_done: true,
            ever_visible: true,
            last_requested_width: 100,
            last_requested_height: 100,
        };
        write_window_info(&mut p, &record, 50);
        p.set_data_position(0);
        assert_eq!(p.read_int32().unwrap(), 1);
        let _ = p.read_strong_binder().unwrap();
        let _ = p.read_int64().unwrap();
        let _ = p.read_int32().unwrap();
        let _ = p.read_string16().unwrap();
        let _ = p.read_int32().unwrap();
        let _ = p.read_int32().unwrap();
        for _ in 0..5 {
            let _ = p.read_int32().unwrap();
        }
        let _ = p.read_float().unwrap();
        assert_eq!(p.read_float().unwrap(), 0.0);
        for _ in 0..6 {
            let _ = p.read_float().unwrap();
        }
        for _ in 0..3 {
            let _ = p.read_int32().unwrap();
        }
        let _ = p.read_string16().unwrap();
        let cfg = p.read_int32().unwrap();
        assert_ne!(cfg & INPUT_CONFIG_NOT_FOCUSABLE, 0);
        assert_ne!(cfg & INPUT_CONFIG_NOT_TOUCHABLE, 0);
        assert_ne!(cfg & INPUT_CONFIG_WATCH_OUTSIDE_TOUCH, 0);
        assert_eq!(cfg & INPUT_CONFIG_NOT_VISIBLE, 0);

        record.params.alpha = -1.0;
        let mut p2 = Parcel::new();
        write_window_info(&mut p2, &record, 50);
        p2.set_data_position(0);
        let _ = p2.read_int32().unwrap();
        let _ = p2.read_strong_binder().unwrap();
        let _ = p2.read_int64().unwrap();
        let _ = p2.read_int32().unwrap();
        let _ = p2.read_string16().unwrap();
        for _ in 0..7 {
            let _ = p2.read_int32().unwrap();
        }
        let _ = p2.read_float().unwrap();
        assert_eq!(p2.read_float().unwrap(), 1.0);
    }
}

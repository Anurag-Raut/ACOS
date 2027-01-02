//! `ServiceHost` — the in-process Binder dispatcher.
//!
//! The later native layer calls
//!
//! ```text
//! host.transact(binder_handle, code, &data, &mut reply, flags) -> Result<()>
//! ```
//!
//! `transact` peeks the interface token, looks up `(descriptor, code)` in the
//! **mechanically decoded** `raydo-aidl` tables (never a hand-typed code table),
//! decodes the request by the decoded `WireOp` layout, invokes the lazily
//! constructed service state machine, and writes the exception header plus the
//! decoded reply layout. Unknown pairs are a structured
//! `UNSUPPORTED_ANDROID_API`, never a default success.
//!
//! ## Intentional deviations from AOSP (keep both; `docs/FINDINGS.md` F-0015)
//!
//! The `android.os.IServiceManager` surface follows AOSP's
//! `frameworks/native/cmds/servicemanager/ServiceManager.cpp` (registered names
//! answer `Status::ok` with a possibly-null binder; `unregisterForNotifications`
//! answers `EX_ILLEGAL_STATE` when nothing is pending) with two deliberate
//! differences:
//!
//! * `registerForNotifications` for a name that is **neither registered nor
//!   declared by a shipped module** is refused with `EX_ILLEGAL_ARGUMENT`
//!   naming it. AOSP accepts it and never fires the callback; Raydo has no VINTF
//!   manifest and no lazy service start, so such a name can never appear and
//!   waiting for it would hang the caller forever.
//! * `isDeclared` answers from the **loaded module manifests**
//!   (`ModuleManifest::provided_names`), not a VINTF device manifest, which Raydo
//!   does not have. This is what gives `waitForDeclaredService`/`waitForService`
//!   something real to wait on.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

use raydo_aidl::{InterfaceInfo, MethodInfo, WireOp};
use raydo_parcel::{BinderId, BinderKind, BinderRegistry, Parcel};
use raydo_protocol::Event;

use crate::codec;
use crate::error::{codes, Result, ServiceError};
use crate::exception::{write_exception, write_no_exception, EX_SERVICE_SPECIFIC};

const DUMP_TRANSACTION: u32 = 0x5F44_4D50;
use crate::trace::{self, CallTrace, TraceSink};

/// Ceiling on binder owner records (one per app binder the service layer saw).
///
/// A real session exports a handful per process (`IApplicationThread`, a few
/// `IInterface` callbacks); 8192 is generous, and exceeding it is counted, not
/// hidden.
pub const MAX_BINDER_OWNERS: usize = 8192;

/// A binder-to-binder delivery the native layer must enqueue on the target
/// looper (the `system -> app` direction).
#[derive(Debug)]
pub struct PendingDelivery {
    /// Target binder (an app-side object such as `IApplicationThread`).
    pub target: BinderId,
    /// AIDL interface descriptor.
    pub interface: String,
    /// Transaction code.
    pub code: u32,
    /// Method name.
    pub method: String,
    /// Fully encoded request parcel (interface token already written).
    pub data: Parcel,
}

/// One `IServiceManager.registerForNotifications` request waiting for its name
/// to appear (ADR-0029: a module that is not attached yet).
#[derive(Clone, Debug)]
struct PendingNotification {
    /// Service name the client is waiting for.
    name: String,
    /// The client's `android.os.IServiceCallback` binder.
    callback: BinderId,
}

/// `android.os.IServiceManager` name, for the notification frame.
const SERVICE_MANAGER_DESCRIPTOR: &str = "android.os.IServiceManager";
/// `android.os.IServiceCallback`, the client's registration callback.
const SERVICE_CALLBACK_DESCRIPTOR: &str = "android.os.IServiceCallback";
/// `IServiceCallback.onRegistration(String, IBinder)`.
const SERVICE_CALLBACK_ON_REGISTRATION: u32 = 1;

/// Bit 32 of a binder id: every binder object owned by the **guest** JVM
/// arrives with it (`raydo-binder-peer`'s `JAVA_TAG`, tagged where the parcel is
/// decoded). The driver owns those nodes, so a host reference on one is a
/// reference the driver can act on even though the host's [`BinderRegistry`]
/// never registered the handle itself.
pub const GUEST_BINDER_TAG: u64 = 1 << 32;

/// The `IServiceCallback.onRegistration(@utf8InCpp String, IBinder)` frame.
///
/// The AIDL is `oneway interface IServiceCallback { void onRegistration(
/// @utf8InCpp String name, IBinder binder); }`
/// (`frameworks/native/libs/binder/aidl/android/os/IServiceCallback.aidl`), so the
/// name is `Parcel::writeUtf8` (= `writeString8`) and a oneway frame carries no
/// exception header.
fn registration_delivery(callback: BinderId, name: &str, binder: BinderId) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(SERVICE_CALLBACK_DESCRIPTOR);
    let _ = data.write_string8(name);
    data.write_strong_binder(binder);
    PendingDelivery {
        target: callback,
        interface: SERVICE_CALLBACK_DESCRIPTOR.to_string(),
        code: SERVICE_CALLBACK_ON_REGISTRATION,
        method: "onRegistration".to_string(),
        data,
    }
}

/// The wakeup a `system -> app` delivery needs when it is queued **outside**
/// the binder peer's turn.
///
/// A delivery produced while the peer is answering a transaction rides the
/// reply: `Peer::handle` drains the queue at the end of its turn. A delivery
/// produced by another thread (the launcher injecting a key that makes the
/// in-process IME hide itself, a compositor callback) has no turn to ride, and
/// the peer is blocked in `poll(2)` on its socket. `DeliveryWake` is that
/// missing edge: the producer writes one byte, the peer's idle wait returns and
/// it drains the queue.
///
/// This is a self-pipe, not a timer: an idle session with nothing queued never
/// wakes (the 1 s receive timeout this replaces only noticed `stop`).
#[derive(Debug)]
pub struct DeliveryWake {
    reader: std::os::unix::net::UnixStream,
    writer: std::os::unix::net::UnixStream,
}

impl DeliveryWake {
    /// Create the pair. The owner keeps it for the session's lifetime.
    ///
    /// A `SOCK_STREAM` socketpair is `CLOEXEC`-like (Rust creates it with
    /// `SOCK_CLOEXEC`, so no fd leaks into the guest) and a non-blocking write
    /// of one byte can never park a producer.
    ///
    /// # Errors
    ///
    /// `socketpair(2)`'s error, or the one from setting non-blocking mode.
    pub fn new() -> std::io::Result<Self> {
        use std::os::unix::net::UnixStream;
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        Ok(Self { reader, writer })
    }

    /// The end the peer's idle wait polls.
    #[must_use]
    pub fn read_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd as _;
        self.reader.as_raw_fd()
    }

    /// Signal that a delivery is queued. Coalescing is intentional: one byte
    /// means "drain the queue", and the drain empties it.
    pub fn wake(&self) {
        use std::io::Write as _;
        let byte = 1u8;
        // A failed write means the peer is gone; the delivery is then moot and
        // this must never become a producer-side error.
        let mut writer = &self.writer;
        let _ = writer.write(&[byte]);
    }

    /// Consume every pending wakeup byte (the queue, not the count, is the
    /// state).
    pub fn drain(&self) {
        use std::io::Read as _;
        let mut buf = [0u8; 64];
        let mut reader = &self.reader;
        while let Ok(read) = reader.read(&mut buf) {
            if read == 0 {
                return;
            }
        }
    }
}

/// The result of one service handler call.
#[derive(Debug, Default)]
pub struct CallResult {
    /// Reply values in decoded order.
    pub reply: Vec<ValueOut>,
    /// `system -> app` deliveries to enqueue.
    pub deliveries: Vec<PendingDelivery>,
}

/// Alias so the public signature reads clearly.
pub type ValueOut = crate::value::Value;

/// A non-fatal `UNSUPPORTED_ANDROID_API` record: the call still answers the guest
/// (so the app keeps working), but the behaviour it asks for is not implemented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedNote {
    /// AIDL interface descriptor.
    pub interface: String,
    /// Transaction code.
    pub code: u32,
    /// Method name.
    pub method: String,
    /// Human-readable reason.
    pub message: String,
}

/// A service state machine.
pub trait ServiceObject: Send {
    /// Handle one decoded transaction.
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[crate::value::Value],
    ) -> Result<CallResult>;

    /// Drain lifecycle/log events produced by this service.
    fn drain_events(&mut self) -> Vec<Event> {
        Vec::new()
    }

    /// Drain non-fatal unsupported-API notes produced while answering a call.
    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        Vec::new()
    }

    /// Downcast hook so the host can configure a specific service (for
    /// example, point the package manager at the APK being launched). Default
    /// services are not configurable this way.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Handle a transaction whose wire format the decoded `WireOp` vocabulary
    /// cannot express. `data` is positioned just after the interface token and
    /// the implementation writes the **whole** reply (exception header first).
    ///
    /// The one interface that needs this today is `IBulkCursor`: it is a
    /// hand-written `Binder` subclass (no generated `$Stub`), so it has no
    /// entry in the `raydo-aidl` tables, and its `getWindow` reply is a
    /// `CursorWindow` frame rather than an AIDL type.
    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        let _ = (interface, code, data, reply);
        Ok(false)
    }

    /// Whether this object's transactions carry no interface token, as the plain
    /// `Binder` subclasses `ParcelableListBinder` and the `ParceledListSlice`
    /// retriever do. The host then skips the token check for this node.
    fn tokenless(&self) -> bool {
        false
    }

    /// `IContentProvider.query`: a provider returns its rows here and the host
    /// allocates the `IBulkCursor` binder and writes the framework's
    /// `BulkCursorDescriptor` + `CursorWindow` reply.
    ///
    /// `data` is positioned after the interface token. `Ok(None)` means the
    /// object does not serve `query` (the dispatcher then reports the usual
    /// structured unsupported error).
    fn content_query(
        &mut self,
        interface: &str,
        data: &mut Parcel,
    ) -> Result<Option<crate::cursor::CursorResult>> {
        let _ = (interface, data);
        Ok(None)
    }

    /// `true` when a dynamically registered object (an `IBulkCursor`) is done
    /// and the host may drop it after this transaction.
    fn finished(&self) -> bool {
        false
    }

    /// Reverse transactions a `raw_transact` handler queued during the call.
    ///
    /// The decoded path returns deliveries in [`CallResult`]; a raw handler
    /// (the compositor's `ITransactionCompletedListener` callbacks) has no
    /// `CallResult`, so it parks them here and the dispatcher appends them to
    /// the host queue that the runtime already turns into frames (C1).
    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        Vec::new()
    }

    /// Broadcasts this object wants the **host** to originate after the current
    /// transaction (a module reacting to an app's call: `net.wifi`'s
    /// `startScan` ends in `SCAN_RESULTS_AVAILABLE`).
    ///
    /// A `ServiceObject` has no host handle, so it parks the intents here and
    /// the dispatcher delivers them through the session's own
    /// `IActivityManager` once the reply is written, exactly as a control op's
    /// [`ServiceHost::broadcast_intent`] would. Drained after a **dynamic**
    /// node's transaction (the path every module node takes).
    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        Vec::new()
    }

    /// Broadcasts this object wants the host to originate with required
    /// receiver permissions.
    fn drain_protected_broadcasts(&mut self) -> Vec<crate::ams::HostBroadcast> {
        Vec::new()
    }

    /// Whether a **decoded-table** service (one reached through `entries`, not a
    /// dynamic node) serves `method` of `interface` itself through
    /// [`Self::raw_transact`] because the generic codec cannot express the
    /// argument or reply (`IClipboard.setPrimaryClip` carries a `ClipData`, whose
    /// bytes the service keeps verbatim). `false` keeps the decoded `call` path.
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        let _ = (interface, method);
        false
    }

    /// The next instant at which this object's **own schedule** will have a
    /// `system -> app` delivery ready (`None` = it has no timed feed).
    ///
    /// A timed feed is driven by the peer, not by a timer thread: the peer's
    /// idle turn asks for this, sleeps until exactly that instant (or until a
    /// guest frame arrives, whichever is first) and then calls
    /// [`Self::advance_timed`]. That is what keeps an idle session with no timed
    /// module at zero wakeups, and it is why a scheduled delivery lands on its
    /// deadline instead of on the next poll.
    fn next_delivery_deadline(&self) -> Option<std::time::Instant> {
        None
    }

    /// Advance this object's schedule to `now`, queueing every delivery that is
    /// due (and at most one extra, so a late wakeup never storms the guest).
    ///
    /// Called only from [`ServiceHost::take_timed_deliveries`], i.e. from the
    /// peer's idle turn, for the same locking reason as
    /// [`Self::drain_raw_deliveries`].
    fn advance_timed(&mut self, now: std::time::Instant) {
        let _ = now;
    }

    /// Binders this handler started holding a strong reference to since the
    /// last drain (a registered callback, a stored `IIntentReceiver`, ...).
    ///
    /// A registration *is* a reference: the framework's `Parcel` took one when
    /// the binder was flattened, and the service that stored the handle owns it
    /// until it drops the registration. Reporting it here is what lets the host
    /// keep the guest's node alive for as long as the registration exists and
    /// release it (→ `BR_RELEASE` + `BR_DECREFS`) when it does not.
    ///
    /// Drained after **both** dispatch paths (the decoded `raydo-aidl` `call`
    /// and `raw_transact`), so a module uses one mechanism wherever its
    /// interface is served. The host applies the retained set before the
    /// released one, so a handler that re-registers the same binder in one
    /// transaction nets out.
    fn drain_retained(&mut self) -> Vec<BinderId> {
        Vec::new()
    }

    /// Binders the handler dropped its registration (strong reference) for.
    fn drain_released(&mut self) -> Vec<BinderId> {
        Vec::new()
    }

    /// Drop **every** reference this handler still holds and return them.
    ///
    /// Called when the handler goes away while the guest may still be alive:
    /// module detach (the object is dropped, so a later transient can never
    /// report the release) and session teardown. A handler holds its
    /// registrations in shared state, so the release has to be reported here
    /// rather than in `Drop` (which has no host to report to).
    fn release_all_refs(&mut self) -> Vec<BinderId> {
        Vec::new()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        self.release_all_refs()
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        let _ = pid;
        Vec::new()
    }

    fn process_tag_died(&mut self, tag: u32) {
        let _ = tag;
    }
}

/// A node a service created while answering a transaction, waiting for the
/// host to install it (see [`NodeRegistrar`]).
pub struct PendingNode {
    binder: BinderId,
    descriptor: &'static str,
    object: Box<dyn ServiceObject>,
}

/// The handle a service uses to create a **new host node mid-transaction**.
///
/// Stock Android does exactly this inside `IWindowManager.openSession`: the
/// system process runs `new Session(this, callback)` and answers the caller
/// with that new `IWindowSession` binder, so every app process talks to its own
/// session object. Raydo's `ServiceHost` owns its dispatch table (`&mut self`
/// during `transact`), so a service cannot insert an entry itself; it allocates
/// the binder and parks the object here, and the host installs it when the
/// transaction that created it returns — before the caller can use the handle.
#[derive(Clone)]
pub struct NodeRegistrar {
    registry: Arc<BinderRegistry>,
    owners: Arc<Mutex<std::collections::HashMap<u64, u32>>>,
    guest_services: Arc<Mutex<std::collections::HashMap<(u32, String), BinderId>>>,
    pending: Arc<Mutex<Vec<PendingNode>>>,
}

impl std::fmt::Debug for NodeRegistrar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeRegistrar")
            .field(
                "pending",
                &self.pending.lock().map(|p| p.len()).unwrap_or(0),
            )
            .finish()
    }
}

impl NodeRegistrar {
    /// Allocate a binder and park `object` for installation under it.
    pub fn register(&self, descriptor: &'static str, object: Box<dyn ServiceObject>) -> BinderId {
        self.register_with(descriptor, move |_| object)
    }

    /// Allocate a binder, build the object with its own handle, and park it.
    pub fn register_with(
        &self,
        descriptor: &'static str,
        build: impl FnOnce(BinderId) -> Box<dyn ServiceObject>,
    ) -> BinderId {
        let binder = self.registry.register_local(descriptor);
        let object = build(binder);
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(PendingNode {
                binder,
                descriptor,
                object,
            });
        binder
    }

    /// The app process that owns `binder`, when the host recorded it.
    ///
    /// This is the same record the host keeps: a binder an app process handed
    /// over in a request parcel is owned by that process. A window session uses
    /// it to learn which process its `IWindow` belongs to (stock
    /// `Session.mClientPid`, which AOSP reads from `Binder.getCallingPid`).
    #[must_use]
    pub fn binder_owner(&self, binder: BinderId) -> Option<u32> {
        if binder.is_null() {
            return None;
        }
        self.owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&binder.0)
            .copied()
    }

    /// Look up a guest-registered service owned by exactly process `tag`.
    #[must_use]
    pub fn guest_service_for_tag(&self, tag: u32, name: &str) -> Option<BinderId> {
        self.guest_services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(tag, name.to_string()))
            .copied()
    }

    /// Look up a guest-registered service (`IServiceManager.addService`) owned
    /// by process `tag`, or any process when `tag` is `None`.
    #[must_use]
    pub fn guest_service(&self, tag: Option<u32>, name: &str) -> Option<BinderId> {
        let map = self
            .guest_services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(t) = tag {
            if let Some(id) = map.get(&(t, name.to_string())).copied() {
                return Some(id);
            }
        }
        map.iter()
            .find(|((_, n), _)| n == name)
            .map(|(_, id)| *id)
    }
}

/// Wiring handed to a lazily-constructed service.
#[derive(Clone, Debug)]
pub struct Wiring {
    /// This service's own binder handle.
    pub self_binder: BinderId,
    /// The `IActivityClientController` binder (for ATMS).
    pub controller: BinderId,
    /// The `IContentProvider` binder for `settings`.
    pub content_provider: BinderId,
    /// The `IPackageInstaller` binder (`IPackageManager.getPackageInstaller`).
    /// It is an aux node: a package query names it, but Raydo never installs.
    pub package_installer: BinderId,
    /// MPROC5c: how a service creates a new host node while answering a
    /// transaction (AOSP's `IWindowManager.openSession` → `new Session(...)`).
    pub nodes: NodeRegistrar,
    /// Shared host → guest command outbox (for `IAlarmManager.setTime`).
    pub guest_commands: Arc<Mutex<Vec<GuestCommand>>>,
    /// Shared guest wall-clock offset (for `IAlarmManager.setTime`).
    pub guest_clock_offset_ms: Arc<std::sync::atomic::AtomicI64>,
}

impl Default for Wiring {
    fn default() -> Self {
        Self {
            self_binder: BinderId(0),
            controller: BinderId(0),
            content_provider: BinderId(0),
            package_installer: BinderId(0),
            nodes: NodeRegistrar {
                registry: Arc::new(BinderRegistry::new()),
                owners: Arc::new(Mutex::new(std::collections::HashMap::new())),
                guest_services: Arc::new(Mutex::new(std::collections::HashMap::new())),
                pending: Arc::new(Mutex::new(Vec::new())),
            },
            guest_commands: Arc::new(Mutex::new(Vec::new())),
            guest_clock_offset_ms: Arc::default(),
        }
    }
}

type Factory = Arc<dyn Fn(Wiring) -> Box<dyn ServiceObject> + Send + Sync>;

/// What a host first-use hook decided for the transaction it saw.
///
/// The hook runs before normal dispatch on the binder it is installed on. The
/// request `Parcel` is read-only: the hook cannot consume it, so the original
/// call is forwarded unchanged exactly once.
pub enum FirstUseHookOutcome {
    /// This transaction is not the first use the hook serves. Keep the hook
    /// installed and let the original service answer the call.
    Keep,
    /// The hook handled first use (for example by attaching a module). Drop the
    /// hook and forward the original transaction once.
    Handled,
    /// First use was attempted but failed. Drop the hook and return this
    /// structured error instead of forwarding the call.
    Failed(ServiceError),
}

type FirstUseHook =
    Box<dyn Fn(&mut ServiceHost, u32, &Parcel) -> FirstUseHookOutcome + Send + Sync>;

type ServiceLookupHook = Box<dyn Fn(&mut ServiceHost) -> crate::error::Result<()> + Send + Sync>;

/// `(sender binder, code, fill-in) -> evidence` for one `IIntentSender.send`.
///
/// The delivery is `AmsState::send_pending_intent_with_fill_in`, which owns the
/// sender table, the `Intent.fillIn` merge and the activity/broadcast/service
/// start paths; publishing a closure keeps that state out of the module API
/// while still letting a module fire a sender for real:
///
/// * `notifications` `tap`/`action` pass `None` (a notification action carries
///   no fill-in),
/// * `location` passes a fill-in whose extras carry the fix, exactly like
///   `LocationProviderManager$LocationPendingIntentTransport`.
pub type FireSender = Arc<
    dyn Fn(
            u64,
            i32,
            Option<crate::ams::IntentFacts>,
        ) -> crate::error::Result<crate::pending_intent::SendEvidence>
        + Send
        + Sync,
>;

/// One sender a system-UI result asks the AMS to fire, with an optional
/// fill-in intent (inline reply carries `RemoteInput` results in its clip and
/// extras).
#[derive(Debug, Clone, PartialEq)]
pub struct SystemUiFire {
    /// The `PendingIntent` sender binder to send.
    pub sender: u64,
    /// Optional fill-in facts; `None` sends with `FillIn::None`.
    pub fill_in: Option<crate::ams::IntentFacts>,
}

/// SYSUI2: `(the result Intent a system-UI app set) -> the senders the system
/// must fire`.
///
/// The shade answers a row tap/dismiss/action/reply through its result intent;
/// the notification module owns the records (which notification that key
/// names, whether it leaves the list, and the reply fill-in), while the
/// `PendingIntent` sender table and the activity start live in the AMS.
/// Publishing one closure keeps the notification records out of the ATMS
/// while still letting the result fire the real senders, which is what
/// systemui's own process does on a device.
pub type SystemUiResultSink =
    Arc<dyn Fn(&crate::ams::IntentFacts) -> Vec<SystemUiFire> + Send + Sync>;

/// The slot an [`crate::atms::AtmsState`] holds for a [`SystemUiResultSink`].
///
/// A closure has no `Debug`, and the ATMS state's own `Debug` output is read by
/// session evidence, so the slot prints whether the seam is set instead of
/// failing to derive.
#[derive(Clone, Default)]
pub struct SystemUiResultSinkSlot(Option<SystemUiResultSink>);

impl SystemUiResultSinkSlot {
    /// Publish the sink (the module that owns the system app's records).
    pub fn set(&mut self, sink: SystemUiResultSink) {
        self.0 = Some(sink);
    }

    /// Remove it (module detach: ADR-0029 leaves no registration behind).
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// The sink, when a module published one.
    #[must_use]
    pub fn get(&self) -> Option<SystemUiResultSink> {
        self.0.clone()
    }

    /// Whether a sink is published.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.0.is_some()
    }
}

impl core::fmt::Debug for SystemUiResultSinkSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "SystemUiResultSinkSlot({})",
            if self.0.is_some() { "set" } else { "empty" }
        )
    }
}

/// The registration tables as they were at [`ServiceHost::begin_scope`].
///
/// ADR-0029 requires that detaching a module leaves **no** registration behind,
/// including the ones a module registered indirectly (an aux binder, a dynamic
/// node, an alias). Keeping the pre-attach snapshot is the only way to prove
/// that by construction instead of trusting each module's `detach` to enumerate
/// what its `attach` did.
pub struct RegistrationScope {
    entries: Vec<&'static str>,
    names: HashMap<&'static str, &'static str>,
    aux: HashMap<&'static str, BinderId>,
    dynamic: Vec<u64>,
    binder_descriptors: HashMap<u64, &'static str>,
    notification: Option<std::sync::Arc<std::sync::Mutex<crate::declared::NotificationState>>>,
    permission_store: Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>>,
    appops_state: Option<std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>>,
    pending_intent_fire: Option<FireSender>,
    jobs: Option<std::sync::Arc<std::sync::Mutex<crate::job_scheduler::JobState>>>,
    alarm: Option<std::sync::Arc<std::sync::Mutex<crate::alarm_manager::AlarmState>>>,
    battery: Option<std::sync::Arc<std::sync::Mutex<crate::modules::battery::BatteryState>>>,
    /// Index of this scope's overwrite log in [`ServiceHost::overwrites`].
    ///
    /// A module that replaces a `core` name registers the same descriptor, so
    /// deleting what was added cannot describe the rollback: `end_scope` must
    /// restore the **factory and binder** that descriptor had before. Without
    /// this a detached module's factory kept answering (MODNOTIF2).
    depth: usize,
}

impl core::fmt::Debug for RegistrationScope {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // `FireSender` is a closure, which has no `Debug`; every other field is
        // sized data a caller may want in a log.
        f.debug_struct("RegistrationScope")
            .field("entries", &self.entries.len())
            .field("names", &self.names.len())
            .field("aux", &self.aux.len())
            .field("dynamic", &self.dynamic.len())
            .field("binder_descriptors", &self.binder_descriptors.len())
            .field("notification", &self.notification.is_some())
            .field("permission_store", &self.permission_store.is_some())
            .field("appops_state", &self.appops_state.is_some())
            .field("pending_intent_fire", &self.pending_intent_fire.is_some())
            .field("depth", &self.depth)
            .finish()
    }
}

struct ServiceEntry {
    binder: BinderId,
    factory: Factory,
    object: Option<Box<dyn ServiceObject>>,
}

#[derive(Clone, Default)]
pub struct CompositorSlot(
    std::sync::Arc<
        std::sync::Mutex<
            Option<std::sync::Arc<std::sync::Mutex<crate::surface_client::SurfaceState>>>,
        >,
    >,
);

impl CompositorSlot {
    fn set(&self, compositor: std::sync::Arc<std::sync::Mutex<crate::surface_client::SurfaceState>>) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(compositor);
    }

    fn get(&self) -> Option<std::sync::Arc<std::sync::Mutex<crate::surface_client::SurfaceState>>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    #[must_use]
    pub fn video_frames_posted(&self) -> u64 {
        self.get()
            .map(|c| {
                c.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .video_frames_posted()
            })
            .unwrap_or(0)
    }
}

/// The dispatcher.
pub struct ServiceHost {
    /// `Arc` because a service that must mint a **fresh** binder handle while
    /// answering a transaction cannot reach `&mut ServiceHost`: the IME's
    /// `InputBindResult` channel token is one `openInputChannelPair`'s own
    /// `BBinder` (see [`crate::ime::ImeState::start_input`]), so the IME state
    /// holds an `Arc` of the same registry the host allocates from.
    registry: Arc<BinderRegistry>,
    /// One entry per registered descriptor.
    entries: HashMap<&'static str, ServiceEntry>,
    /// Descriptor for every binder handle (including secondary binders).
    binder_descriptors: HashMap<u64, &'static str>,
    /// Service-manager name -> descriptor.
    names: HashMap<&'static str, &'static str>,
    /// Extra binders that are not top-level services (`IActivityClientController`,
    /// `IContentProvider`).
    aux: HashMap<&'static str, BinderId>,
    /// Binders created while answering a transaction (the `IBulkCursor` a
    /// `query` hands back), keyed by binder id.
    dynamic: HashMap<u64, Box<dyn ServiceObject>>,
    /// One-shot first-use hooks keyed by binder handle (`media.session` owns the
    /// manager tombstone's hook). The hook sees the request before normal
    /// dispatch and may attach a module; it never consumes the request.
    first_use_hooks: HashMap<u64, FirstUseHook>,
    service_lookup_hooks: HashMap<String, ServiceLookupHook>,

    /// `ServiceManager` names a shipped module may provide later: AOSP's VINTF
    /// declaration (`isDeclared`), which is what lets `waitForService` wait for a
    /// service that is not running yet.
    declared: Vec<&'static str>,
    /// Pending `IServiceManager.registerForNotifications` callbacks (ADR-0029:
    /// a live module attach is the event they wait for).
    notifications: Vec<PendingNotification>,

    /// Owner process tag for every binder that lives in an app process
    /// (MPROC2 step 3a). A host service node has no entry; an app binder is
    /// recorded the first time its process hands it to the service layer
    /// (`addService`, `attachApplication`, any request parcel).
    binder_owners: Arc<Mutex<HashMap<u64, u32>>>,
    /// Guest-registered per-process services (`IServiceManager.addService`),
    /// keyed by `(process_tag, service_name)` -> guest `BinderId`.
    guest_services: Arc<Mutex<HashMap<(u32, String), BinderId>>>,
    /// Binder records refused because the table was full (never a silent drop).
    binder_owner_drops: u64,
    /// Nodes services parked during a transaction ([`NodeRegistrar`]).
    pending_nodes: Arc<Mutex<Vec<PendingNode>>>,
    /// The registrar handed to every lazily-constructed service.
    nodes: NodeRegistrar,
    deliveries: Vec<PendingDelivery>,
    /// Non-fatal unsupported-API notes queued by handlers for the peer log.
    unsupported_notes: Vec<UnsupportedNote>,
    /// Host-held strong references per binder: one per live registration
    /// (telephony listener, `IIntentReceiver`, `IAccessibilityManagerClient`,
    /// PendingIntent sender, ...). The count is what the peer reports to the
    /// driver as `F_REF`, so a node exists exactly while the host references it.
    refs: HashMap<u64, u32>,
    /// Binders whose last host reference was dropped and that the peer still has
    /// to tell the driver about (`F_REF` release).
    released_binders: Vec<BinderId>,
    trace: Option<Box<dyn TraceSink>>,
    seq: AtomicU64,
    constructions: u64,
    /// Binder handles the guest still holds from a **detached** module, mapped
    /// to the module id. ADR-0029 item 2: a detach removes the registration, but
    /// the guest's `BinderProxy` still carries the old handle; a transaction on
    /// it must answer the structured "module is off, attach it" error naming the
    /// module, never a bare `unknown binder handle` that no agent can act on.
    dead: HashMap<u64, &'static str>,
    /// The `INotificationManager` state, kept here so the runtime (which plays
    /// the system-UI role) can surface a toast the app asked for. Android shows
    /// a text toast from `NotificationManagerService` in the system process;
    /// Raydo has one process, so the runtime renders the recorded request.
    notification: Option<std::sync::Arc<std::sync::Mutex<crate::declared::NotificationState>>>,
    /// The `IStatusBarService` state, so a module can install the system-UI
    /// action behind `expandNotificationsPanel`.
    statusbar: Option<std::sync::Arc<std::sync::Mutex<crate::declared::StatusBarState>>>,
    uimode: Option<std::sync::Arc<std::sync::Mutex<crate::declared::UiModeState>>>,
    /// The accessibility module's state, when a session installed it. The
    /// dispatcher needs it for the two system -> app steps that are not an
    /// `IAccessibilityManager` call: capturing the app thread from
    /// `attachApplication` and answering `IActivityManager.publishService`
    /// (MODA11Y2).
    /// Held **weakly**: the accessibility state's lifetime must end with the
    /// registration that owns it (ADR-0029 detach), and a strong handle here
    /// would keep the settings provider's generation memfd alive after detach
    /// (the conformance kit's `detach-restores` baseline).
    a11y: Option<std::sync::Weak<std::sync::Mutex<crate::misc::A11yState>>>,
    /// The Session's shared account state and authenticator binds.
    account: Option<std::sync::Weak<std::sync::Mutex<crate::account::AccountState>>>,
    sync: Option<std::sync::Weak<std::sync::Mutex<crate::provider::SyncState>>>,
    /// The default-network state the session's `connectivity` service answers
    /// from (`core`'s, or the `network` module's while it is attached). A module
    /// whose own state changes the default network (`net.wifi`) moves it through
    /// this handle instead of reaching around the service.
    connectivity: Option<std::sync::Arc<std::sync::Mutex<crate::connectivity::ConnectivityState>>>,
    /// The `IAccessibilityServiceConnection` node handed to a bound service.
    a11y_connection: Option<BinderId>,
    /// The display's accessibility-overlay window token (`init`'s third
    /// argument; `getOverlayWindowToken` answers it).
    a11y_window_token: Option<BinderId>,
    /// The one runtime-permission table `ActivityManager.checkPermission`,
    /// `PackageManager.checkPermission` and `IPermissionManager` all read
    /// (`crate::permissions`). Modules that own the name share it through this
    /// slot, exactly like the notification state.
    permission_store: Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>>,
    /// The session's one AppOps mode table, shared with the permission
    /// checker and the `appops` service.
    appops_state: Option<std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>>,
    /// MPROC8: this session runs **real app processes**, so the host performs
    /// AOSP's `ActiveServices` work for a guest `bindService` (create/bind the
    /// service in its own process, answer `IServiceConnection.connected` on
    /// `publishService`, unbind/stop, and report a dead process). The in-process
    /// runtime keeps its own bind path (`AmsState::pending_binds`), so the flag
    /// is off there: one implementation per seam, chosen by what the session
    /// actually is.
    host_side_services: bool,
    /// The one way to *fire* a `PendingIntent` sender (MODNOTIF4). A module
    /// owns the notification records but the sender table and the activity
    /// start live in the AMS, so the registry publishes the delivery here
    /// instead of a module reaching into the ATMS state.
    pending_intent_fire: Option<FireSender>,
    /// SYSUI2: the session's activity manager. A module that owns a system app
    /// starts that app's activity and reads its result through this handle (see
    /// [`ServiceHost::set_atms`]).
    atms: Option<std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>>,
    /// The session's MediaProjection state shared by the manager node, each
    /// projection token and the display service.
    projection: Option<std::sync::Arc<crate::projection::ProjectionState>>,
    package_installer:
        Option<std::sync::Arc<std::sync::Mutex<crate::package_installer::PackageInstallerState>>>,
    /// The host paths of this session's WebView endpoints, published by the
    /// launcher (WV8 `webview` module). The module answers `status` from them
    /// instead of recomputing a path the launcher already decided, so the two
    /// cannot name different sockets.
    webview_gate: Option<WebviewGate>,
    /// Overwrite logs, one per open [`RegistrationScope`].
    overwrites: Vec<Vec<(&'static str, BinderId, Factory)>>,
    /// Dynamic-node overwrites, one per open [`RegistrationScope`]. A module
    /// attaching over a dynamic tombstone replaces its object in place (the
    /// guest may already hold the binder); `end_scope` restores the old object
    /// and keeps the binder handle.
    dynamic_overwrites: Vec<Vec<(&'static str, BinderId, Box<dyn ServiceObject>)>>,
    /// Where a producer signals that it queued a `system -> app` delivery with
    /// no transaction to ride (see [`DeliveryWake`]). `None` keeps the host
    /// synchronous-only: the VM transport never has an idle peer to wake.
    delivery_wake: Option<Arc<DeliveryWake>>,
    /// The static settings state the session's provider answers from. Modules
    /// that change settings a stock manager would update (for example
    /// `system.time` clearing `auto_time`/`auto_time_zone`) move it here. A
    /// weak reference keeps the host from extending the provider state's
    /// lifetime past `core`'s registration scope.
    settings: Option<std::sync::Weak<std::sync::Mutex<crate::provider::SettingsState>>>,
    /// The `CLOCK_REALTIME` offset `system.time` applied to the guest (0 until
    /// a `set_time` commits). Host services that compare or report the app's
    /// wall clock add it: RTC alarms (`system.jobs`) and fix times (`location`).
    guest_clock_offset_ms: Arc<std::sync::atomic::AtomicI64>,
    /// Shared time detector state behind `ITimeDetectorService` and
    /// `cmd time_detector`.
    time_detector: Option<Arc<Mutex<crate::time_detector::TimeDetectorState>>>,
    /// MULTIWIN3 (ADR-0029, 2026-11-18 amendment): the session's live window
    /// manager state (`WmsState`), published by `registry::install_*` just like
    /// `atms`, so modules such as `multiwindow` mutate the real WMS state.
    wms: Option<std::sync::Arc<std::sync::Mutex<crate::wms::WmsState>>>,
    /// Compositor-client state (`SurfaceState`), published when the compositor
    /// installs so process teardown drops the dead process's cached buffers.
    compositor: CompositorSlot,
    /// MULTIWIN3 (ADR-0029, 2026-11-18 amendment — option A): typed host → guest
    /// commands queued by a module's `control` op or by `IAlarmManager.setTime`.
    /// The launcher loop drains this outbox after each `services` request, writes
    /// each command to the owning guest process, waits for a fresh probe sample,
    /// and returns the settled UI tree in the same control reply.
    guest_commands: Arc<Mutex<Vec<GuestCommand>>>,
    /// v0.6.1: on-demand capability prompts recorded when an app hits a
    /// tombstone or unhandled settings/external intent.
    prompts:
        Option<std::sync::Arc<std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>>>,
    jobs: Option<std::sync::Arc<std::sync::Mutex<crate::job_scheduler::JobState>>>,
    job_bind: Option<std::sync::Weak<std::sync::Mutex<crate::job_bind::JobBindState>>>,
    download_jobs: Option<std::sync::Arc<std::sync::Mutex<crate::job_bind::JobBindState>>>,
    job_history: Option<std::sync::Weak<std::sync::Mutex<crate::modules::jobs::JobHistory>>>,
    alarm: Option<std::sync::Arc<std::sync::Mutex<crate::alarm_manager::AlarmState>>>,
    audio: Option<std::sync::Arc<std::sync::Mutex<crate::misc::AudioState>>>,
    picker: Option<std::sync::Arc<std::sync::Mutex<crate::picker_provider::PickerRegistry>>>,
    shared_storage: Option<std::sync::Arc<std::sync::Mutex<crate::shared_storage::SharedStorage>>>,
    battery: Option<std::sync::Arc<std::sync::Mutex<crate::modules::battery::BatteryState>>>,
    power: Option<std::sync::Arc<std::sync::Mutex<crate::extras::PowerState>>>,
    thermal: Option<std::sync::Arc<std::sync::Mutex<crate::extras::ThermalState>>>,
    wifi: Option<std::sync::Arc<std::sync::Mutex<crate::modules::wifi::WifiState>>>,
    status_strip: Option<
        std::sync::Arc<std::sync::Mutex<crate::status_strip::StatusStripState>>,
    >,
    status_strip_timezone: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pending_alarm_completion: Option<std::sync::Arc<crate::alarm_manager::AlarmCompletion>>,
    alarm_delivery_watch: Vec<(BinderId, std::sync::Arc<crate::alarm_manager::AlarmCompletion>)>,
}

/// One typed host → guest command queued via [`ServiceHost::push_guest_command`]
/// (ADR-0029, 2026-11-18 amendment — option A outbox).
///
/// Reusable across windowing/configuration modules (`multiwindow` now; rotation
/// and PiP later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestCommand {
    /// Deliver a task windowing-mode / bounds update to the guest process that
    /// owns `task` (`WINDOW <mode> <l> <t> <r> <b> <al> <at> <ar> <ab>`).
    Window {
        /// Task id (matches `ActivityRecord.task_id`, default `10`).
        task: i32,
        /// Owning guest process tag (`0` = primary process).
        process: u32,
        /// Task bounds in display pixels.
        rect: raydo_wm::RectI,
        /// Task app bounds in display pixels (bounds minus overlapping system bars).
        app_bounds: raydo_wm::RectI,
        /// `WindowConfiguration.WINDOWING_MODE_*` (`1` = fullscreen, `6` = multi-window, …).
        windowing_mode: i32,
        activity: Option<String>,
    },
    /// Deliver an app-initiated PiP window update to the owning guest process
    /// (`PIPWINDOW <l> <t> <r> <b> <al> <at> <ar> <ab> [activity]`), i.e.
    /// `WINDOW 2 …` without consuming the multi-window command ack counter.
    PipWindow {
        task: i32,
        process: u32,
        rect: raydo_wm::RectI,
        app_bounds: raydo_wm::RectI,
        activity: Option<String>,
    },
    LaunchAdjacent {
        task: i32,
        process: u32,
        activity: String,
        rect: raydo_wm::RectI,
        app_bounds: raydo_wm::RectI,
        windowing_mode: i32,
    },
    FinishActivity {
        process: u32,
        activity: String,
    },
    TopResumed {
        process: u32,
        activity: String,
        on_top: bool,
    },
    SetTimezone {
        process: u32,
        tz: String,
    },
    SetTime {
        process: u32,
        offset_ms: i64,
    },
}

impl GuestCommand {
    #[must_use]
    pub fn process(&self) -> u32 {
        match self {
            Self::Window { process, .. }
            | Self::PipWindow { process, .. }
            | Self::LaunchAdjacent { process, .. }
            | Self::FinishActivity { process, .. }
            | Self::TopResumed { process, .. }
            | Self::SetTimezone { process, .. }
            | Self::SetTime { process, .. } => *process,
        }
    }

    #[must_use]
    pub fn is_time(&self) -> bool {
        matches!(self, Self::SetTimezone { .. } | Self::SetTime { .. })
    }

    #[must_use]
    pub fn control_line(&self) -> String {
        match self {
            Self::Window {
                rect,
                app_bounds,
                windowing_mode,
                activity,
                ..
            } => {
                let base = format!(
                    "WINDOW {windowing_mode} {} {} {} {} {} {} {} {}",
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    app_bounds.left,
                    app_bounds.top,
                    app_bounds.right,
                    app_bounds.bottom
                );
                match activity {
                    Some(activity) => format!("{base} {activity}"),
                    None => base,
                }
            }
            Self::PipWindow {
                rect,
                app_bounds,
                activity,
                ..
            } => {
                let base = format!(
                    "PIPWINDOW {} {} {} {} {} {} {} {}",
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    app_bounds.left,
                    app_bounds.top,
                    app_bounds.right,
                    app_bounds.bottom
                );
                match activity {
                    Some(activity) => format!("{base} {activity}"),
                    None => base,
                }
            }
            Self::LaunchAdjacent {
                activity,
                rect,
                app_bounds,
                windowing_mode,
                ..
            } => format!(
                "SPLITLAUNCH {activity} {windowing_mode} {} {} {} {} {} {} {} {}",
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                app_bounds.left,
                app_bounds.top,
                app_bounds.right,
                app_bounds.bottom
            ),
            Self::FinishActivity { activity, .. } => format!("SPLITFINISH {activity}"),
            Self::TopResumed {
                activity, on_top, ..
            } => format!("TOPRESUMED {activity} {}", u8::from(*on_top)),
            Self::SetTimezone { tz, .. } => format!("TIMEZONE {tz}"),
            Self::SetTime { offset_ms, .. } => format!("TIME {offset_ms}"),
        }
    }
}

/// The host endpoints the launcher bound for a session's WebView (ADR-0031).
///
/// `socket` is the per-session gate the guest connects to (mounted at
/// `/run/raydo/webview.sock`); `broker_socket` is the shared daemon's endpoint,
/// which exists only while a broker runs (one Chromium per host).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebviewGate {
    /// The session's gate socket (host path).
    pub socket: Option<std::path::PathBuf>,
    /// The shared broker's endpoint (host path), if the launcher named one.
    pub broker_socket: Option<std::path::PathBuf>,
}

impl core::fmt::Debug for ServiceHost {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ServiceHost")
            .field("registered_descriptors", &self.entries.len())
            .field("registered_names", &self.names.len())
            .field("aux", &self.aux.len())
            .field("constructions", &self.constructions)
            .field("deliveries", &self.deliveries.len())
            .field(
                "guest_commands",
                &self
                    .guest_commands
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .len(),
            )
            .field("trace", &self.trace.is_some())
            .finish()
    }
}

impl Default for ServiceHost {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub(crate) struct BroadcastOutcome {
    pub matched: i32,
    pub queued: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StrictDeliveryReceipt {
    pub uid: i32,
    pub package: String,
    pub tag: u32,
}

#[derive(Debug)]
pub(crate) struct StrictBroadcastOutcome {
    pub matched: i32,
    pub targets: Vec<StrictDeliveryReceipt>,
}

fn process_matches_strict(
    process: &crate::atms::ProcessRecord,
    package: &str,
    owner_uid: u32,
) -> bool {
    if !process.attached {
        return false;
    }
    if !process.package_name.is_empty()
        && !package.is_empty()
        && process.package_name != package
    {
        return false;
    }
    if process.uid != 0
        && owner_uid != 0
        && u32::try_from(process.uid).ok() != Some(owner_uid)
    {
        return false;
    }
    process
        .app_thread
        .is_some_and(|thread| thread != 0 && thread & GUEST_BINDER_TAG != 0)
}

fn strict_attached_process<'a>(
    processes: &'a [crate::atms::ProcessRecord],
    tag: u32,
    package: &str,
    owner_uid: u32,
) -> Option<&'a crate::atms::ProcessRecord> {
    processes
        .iter()
        .find(|process| {
            process.tag == tag && process_matches_strict(process, package, owner_uid)
        })
}

pub(crate) fn manifest_schedule_receiver_args(
    receiver: &crate::ams::PendingManifestReceiver,
    intent: &crate::ams::IntentFacts,
    info: &crate::value::Parcelable,
) -> [crate::value::Value; 12] {
    const PROCESS_STATE_RECEIVER: i32 = 11;
    let mut intent = intent.clone();
    intent.component = Some((receiver.package.clone(), receiver.class.clone()));
    let (sent_from_uid, sent_from_package) = if receiver.share_identity {
        (
            receiver.sender.uid as i32,
            (!receiver.sender.package.is_empty()).then(|| receiver.sender.package.clone()),
        )
    } else {
        (-1, None)
    };
    [
        crate::value::Value::Parcelable(intent.to_parcelable()),
        crate::value::Value::Parcelable(info.clone()),
        crate::value::Value::Parcelable(crate::a11y_bind::default_compat_info()),
        crate::value::Value::Int(receiver.result_code),
        crate::value::Value::Str(receiver.result_data.clone()),
        crate::value::Value::Bundle(receiver.result_extras.clone()),
        crate::value::Value::Bool(receiver.ordered),
        crate::value::Value::Bool(false),
        crate::value::Value::Int(0),
        crate::value::Value::Int(PROCESS_STATE_RECEIVER),
        crate::value::Value::Int(sent_from_uid),
        crate::value::Value::Str(sent_from_package),
    ]
}

impl ServiceHost {
    /// An empty host. Call [`ServiceHost::install_standard`] to register the
    /// Raydo service set.
    #[must_use]
    pub fn new() -> Self {
        let registry = Arc::new(BinderRegistry::new());
        let binder_owners = Arc::new(Mutex::new(HashMap::new()));
        let guest_services = Arc::new(Mutex::new(HashMap::new()));
        let pending_nodes: Arc<Mutex<Vec<PendingNode>>> = Arc::new(Mutex::new(Vec::new()));
        Self {
            registry: Arc::clone(&registry),
            binder_owners: Arc::clone(&binder_owners),
            guest_services: Arc::clone(&guest_services),
            pending_nodes: Arc::clone(&pending_nodes),
            nodes: NodeRegistrar {
                registry,
                owners: binder_owners,
                guest_services,
                pending: pending_nodes,
            },
            entries: HashMap::new(),
            binder_descriptors: HashMap::new(),
            names: HashMap::new(),
            aux: HashMap::new(),
            dynamic: HashMap::new(),
            first_use_hooks: HashMap::new(),
            service_lookup_hooks: HashMap::new(),

            declared: Vec::new(),
            notifications: Vec::new(),
            host_side_services: false,

            binder_owner_drops: 0,
            deliveries: Vec::new(),
            unsupported_notes: Vec::new(),
            dead: HashMap::new(),
            refs: HashMap::new(),
            released_binders: Vec::new(),
            trace: None,
            seq: AtomicU64::new(1),
            constructions: 0,
            notification: None,
            statusbar: None,
            uimode: None,
            a11y: None,
            account: None,
            sync: None,
            connectivity: None,
            a11y_connection: None,
            a11y_window_token: None,
            permission_store: None,
            appops_state: None,
            pending_intent_fire: None,
            atms: None,
            projection: None,
            package_installer: None,
            webview_gate: None,
            overwrites: Vec::new(),
            dynamic_overwrites: Vec::new(),
            delivery_wake: None,
            wms: None,
            settings: None,
            guest_clock_offset_ms: Arc::default(),
            compositor: CompositorSlot::default(),
            guest_commands: Arc::new(Mutex::new(Vec::new())),
            time_detector: None,
            prompts: None,
            jobs: None,
            job_bind: None,
            download_jobs: None,
            job_history: None,
            alarm: None,
            audio: None,
            picker: None,
            shared_storage: None,
            battery: None,
            power: None,
            thermal: None,
            wifi: None,
            status_strip: None,
            status_strip_timezone: std::sync::Arc::new(std::sync::Mutex::new(None)),
            pending_alarm_completion: None,
            alarm_delivery_watch: Vec::new(),
        }
    }

    /// The session's guest wall-clock offset from the Host clock, in ms.
    #[must_use]
    pub fn guest_clock_offset_ms(&self) -> &Arc<std::sync::atomic::AtomicI64> {
        &self.guest_clock_offset_ms
    }

    /// MPROC5c: the handle a service uses to create a new host node while
    /// answering a transaction.
    #[must_use]
    pub fn node_registrar(&self) -> NodeRegistrar {
        self.nodes.clone()
    }

    /// Install every node a service parked during the transaction that just
    /// ran.
    ///
    /// Called by [`ServiceHost::transact`] before the reply is handed back, so
    /// the binder a reply names (a fresh `IWindowSession`) is routable the
    /// moment the caller can use it. The peer's `direct_dispatch` path (a
    /// registered service reached around the ownership marker) runs the object
    /// itself, so it calls this too.
    pub fn install_pending_nodes(&mut self) -> usize {
        let pending: Vec<PendingNode> = {
            let mut queue = self
                .pending_nodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *queue)
        };
        let count = pending.len();
        for node in pending {
            self.binder_descriptors
                .insert(node.binder.0, node.descriptor);
            self.dynamic.insert(node.binder.0, node.object);
        }
        count
    }

    /// Drop a dynamically registered node (the object that owned it is gone:
    /// a window session's process died). A later transaction on the handle
    /// fails structurally instead of reaching a stale object.
    pub fn drop_dynamic_node(&mut self, binder: BinderId) -> bool {
        let dropped_pending = {
            let mut queue = self
                .pending_nodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = queue.len();
            queue.retain(|node| node.binder.0 != binder.0);
            queue.len() != before
        };
        if dropped_pending {
            self.binder_descriptors.remove(&binder.0);
            self.first_use_hooks.remove(&binder.0);
            self.registry.remove(binder);
            return true;
        }
        self.binder_descriptors.remove(&binder.0);
        self.first_use_hooks.remove(&binder.0);
        self.registry.remove(binder);
        let Some(mut object) = self.dynamic.remove(&binder.0) else {
            return false;
        };
        for id in object.release_all_refs() {
            self.release_binder(id);
        }
        true
    }

    /// Attach the session's delivery wakeup (ART transport).
    ///
    /// Services that queue deliveries from outside a transaction get the same
    /// handle through the registry, so the queue and the wake can never
    /// disagree about which session they belong to.
    pub fn set_delivery_wake(&mut self, wake: Arc<DeliveryWake>) {
        if let Some(state) = self.package_installer.as_ref() {
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_delivery_wake(Some(Arc::clone(&wake)));
        }
        self.delivery_wake = Some(wake);
    }

    /// The session's delivery wakeup, when the transport has one.
    #[must_use]
    pub fn delivery_wake(&self) -> Option<Arc<DeliveryWake>> {
        self.delivery_wake.clone()
    }

    /// Register a service name and descriptor.
    pub fn register(
        &mut self,
        name: &'static str,
        descriptor: &'static str,
        factory: impl Fn(Wiring) -> Box<dyn ServiceObject> + Send + Sync + 'static,
    ) -> BinderId {
        let binder = self.registry.register_local(descriptor);
        self.binder_descriptors.insert(binder.0, descriptor);
        self.names.insert(name, descriptor);
        let factory: Factory = Arc::new(factory);
        // A registration over a name that exists is recorded so the open scope
        // (if any) can put the old factory back on rollback. Modules replacing a
        // `core` name do exactly this.
        if let Some(previous) = self.entries.get(descriptor) {
            if let Some(log) = self.overwrites.last_mut() {
                log.push((descriptor, previous.binder, Arc::clone(&previous.factory)));
            }
        }
        // MODTAIL2: a module may depend on a registration appearing later in
        // the same attach (the bluetooth/wifi nodes). Both hooks run.
        self.notify_registered(name);
        self.entries.insert(
            descriptor,
            ServiceEntry {
                binder,
                factory,
                object: None,
            },
        );
        binder
    }

    /// Register an object under a binder created now (a binder a service
    /// returns inside a reply, e.g. the `IBulkCursor` of a `query`).
    ///
    /// The object is addressed by id only; it has no `ServiceManager` name and
    /// is not a lazily constructed service.
    pub fn register_dynamic(
        &mut self,
        descriptor: &'static str,
        object: Box<dyn ServiceObject>,
    ) -> BinderId {
        let binder = self.registry.register_local(descriptor);
        self.binder_descriptors.insert(binder.0, descriptor);
        self.dynamic.insert(binder.0, object);
        binder
    }

    /// Number of live dynamic binder objects.
    #[must_use]
    pub fn dynamic_objects(&self) -> usize {
        self.dynamic.len()
    }

    /// Register a dynamic (`raw_transact`-served) node **and** give it a
    /// `ServiceManager` name.
    ///
    /// Interfaces outside the decoded `raydo-aidl` tables (`android.gui.*`, the
    /// W-R compositor surface) have no factory to construct lazily, so they are
    /// registered by object; they still need a name because the framework
    /// reaches them through `ServiceManager.getService` (W-R T2:
    /// `getService("SurfaceFlinger")`).
    pub fn register_dynamic_named(
        &mut self,
        name: &'static str,
        descriptor: &'static str,
        object: Box<dyn ServiceObject>,
    ) -> BinderId {
        // One node per descriptor: a module taking over a name `core` serves
        // (`location`) or a tombstone (`media.session`) replaces that node
        // instead of adding a second binder with the same descriptor, which
        // would make `checkService` ambiguous and leave a stray binder behind
        // when one of them is removed. Replacing in place keeps the binder
        // handle a guest proxy already holds; an open scope restores the old
        // object on rollback/detach.
        if let Some(id) = self.dynamic_descriptor(descriptor) {
            let binder = BinderId(id);
            if let Some(previous) = self.dynamic.insert(id, object) {
                if let Some(log) = self.dynamic_overwrites.last_mut() {
                    log.push((descriptor, binder, previous));
                }
            }
            self.first_use_hooks.remove(&id);
            self.names.insert(name, descriptor);
            self.notify_registered(name);
            return binder;
        }
        let binder = self.register_dynamic(descriptor, object);
        self.names.insert(name, descriptor);
        self.notify_registered(name);
        binder
    }

    /// Install the one-shot first-use hook for `binder`.
    pub fn set_first_use_hook(
        &mut self,
        binder: BinderId,
        hook: impl Fn(&mut ServiceHost, u32, &Parcel) -> FirstUseHookOutcome
            + Send
            + Sync
            + 'static,
    ) {
        self.first_use_hooks.insert(binder.0, Box::new(hook));
    }

    /// Remove the first-use hook from `binder`, if one is installed.
    pub fn clear_first_use_hook(&mut self, binder: BinderId) {
        self.first_use_hooks.remove(&binder.0);
    }

    /// Whether `binder` currently has a first-use hook (diagnostics/tests).
    #[must_use]
    pub fn has_first_use_hook(&self, binder: BinderId) -> bool {
        self.first_use_hooks.contains_key(&binder.0)
    }

    pub fn set_service_lookup_hook(
        &mut self,
        name: &str,
        hook: impl Fn(&mut ServiceHost) -> crate::error::Result<()> + Send + Sync + 'static,
    ) {
        self.service_lookup_hooks.insert(name.to_string(), Box::new(hook));
    }

    pub fn clear_service_lookup_hook(&mut self, name: &str) {
        self.service_lookup_hooks.remove(name);
    }

    #[must_use]
    pub fn has_service_lookup_hook(&self, name: &str) -> bool {
        self.service_lookup_hooks.contains_key(name)
    }

    /// Drop any dynamic node registered under `descriptor` (there is at most one
    /// after [`Self::register_dynamic_named`]'s takeover rule, but a node may
    /// have been registered by [`Self::register_dynamic`] without a name).
    fn dynamic_descriptor(&self, descriptor: &str) -> Option<u64> {
        self.binder_descriptors
            .iter()
            .find(|(id, existing)| **existing == descriptor && self.dynamic.contains_key(id))
            .map(|(id, _)| *id)
    }

    fn remove_descriptor(&mut self, descriptor: &'static str) -> Option<BinderId> {
        let id = self.dynamic_descriptor(descriptor)?;
        self.dynamic.remove(&id);
        self.first_use_hooks.remove(&id);
        self.binder_descriptors.remove(&id);
        self.registry.remove(BinderId(id));
        Some(BinderId(id))
    }

    /// Give a descriptor that is already registered a second
    /// `ServiceManager` name (an alias).
    ///
    /// The API-34 image asks for the AIDL compositor under
    /// `SurfaceFlingerAIDL` (`SurfaceComposerClient.cpp:146`) while the older
    /// path uses `SurfaceFlinger`; both must resolve to the same node, and a
    /// second `register_dynamic_named` would allocate a second binder.
    pub fn alias_service_name(&mut self, name: &'static str, descriptor: &'static str) {
        self.names.insert(name, descriptor);
        self.notify_registered(name);
    }

    /// Register an auxiliary binder (a binder returned by another service).
    pub fn register_aux(&mut self, descriptor: &'static str) -> BinderId {
        let binder = self.registry.register_local(descriptor);
        self.binder_descriptors.insert(binder.0, descriptor);
        self.aux.insert(descriptor, binder);
        binder
    }

    /// Register the host-minted activity token of process `tag` (MPROC7).
    ///
    /// On a device the activity token is a `Binder` created in system_server
    /// (`ActivityRecord.token`). Raydo's system service side is the host, so the
    /// host mints it here. Its id carries `tag` in the same bits the peer uses
    /// for a guest-minted binder ([`crate::atms::process_tag_of`] reads bits
    /// 34..40), so "which process owns this activity" stays derivable from the
    /// token alone, exactly as for the guest-minted tokens of MPROC5.
    ///
    /// The node is routable: a transaction addressed to it reaches the host
    /// dispatcher like any other auxiliary node (the activity token is an
    /// opaque `Binder` to the framework; it is never used as an interface).
    pub fn register_activity_token(&mut self, tag: u32) -> BinderId {
        const PROCESS_TAG_SHIFT: u32 = 34;
        const PROCESS_TAG_MASK: u64 = 0x3f;
        const LOW_MASK: u64 = (1 << PROCESS_TAG_SHIFT) - 1;
        let binder = self.registry.register_local("android.app.ActivityToken");
        // Free the untagged id: only the tagged one is the token.
        self.registry.remove(binder);
        self.binder_descriptors.remove(&binder.0);
        let id = (u64::from(tag) & PROCESS_TAG_MASK) << PROCESS_TAG_SHIFT | (binder.0 & LOW_MASK);
        self.registry
            .register_at(id, "android.app.ActivityToken", BinderKind::Local);
        self.binder_descriptors
            .insert(id, "android.app.ActivityToken");
        BinderId(id)
    }

    /// Record which app process owns a binder (MPROC2 step 3a).
    ///
    /// Called whenever a process hands the service layer a binder of its own:
    /// `IServiceManager.addService`, `attachApplication` (its
    /// `IApplicationThread`) and every binder object in a request parcel. The
    /// record is what lets a delivery be addressed to the process that can
    /// receive it, and what a process teardown drops.
    ///
    /// The table is bounded: a guest that keeps exporting binders must not own
    /// an unbounded host allocation. A refusal is counted
    /// ([`ServiceHost::binder_owner_drops`]), never silently discarded, and the
    /// binder is still usable — only its owner record is missing.
    ///
    /// Returns `true` when the owner was recorded (or already was that owner).
    pub fn set_binder_owner(&mut self, binder: BinderId, tag: u32) -> bool {
        if binder.is_null() {
            return false;
        }
        let mut owners = self
            .binder_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = owners.get(&binder.0) {
            if *existing == tag {
                return true;
            }
        } else if owners.len() >= MAX_BINDER_OWNERS {
            drop(owners);
            self.binder_owner_drops = self.binder_owner_drops.saturating_add(1);
            eprintln!(
                "raydo-services: ART_RESOURCE_LIMIT: binder owner table is full 
                 ({MAX_BINDER_OWNERS} records); binder {:#x} of process {tag} is not recorded",
                binder.0
            );
            return false;
        }
        owners.insert(binder.0, tag);
        true
    }

    /// The app process that owns `binder`, when it is an app binder.
    #[must_use]
    pub fn binder_owner(&self, binder: BinderId) -> Option<u32> {
        self.binder_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&binder.0)
            .copied()
    }

    /// Every binder recorded as owned by process `tag`, ascending.
    #[must_use]
    pub fn binders_of_process(&self, tag: u32) -> Vec<BinderId> {
        let owners = self
            .binder_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut v: Vec<BinderId> = owners
            .iter()
            .filter(|(_, owner)| **owner == tag)
            .map(|(id, _)| BinderId(*id))
            .collect();
        v.sort_unstable_by_key(|b| b.0);
        v
    }

    /// Record a guest-registered service (`IServiceManager.addService`) so host
    /// modules (e.g. `hw.camera`'s Option A frame-sink delivery) can target the
    /// guest helper binder living in process `tag`.
    pub fn register_guest_service(&mut self, tag: u32, name: String, binder: BinderId) {
        if binder.is_null() {
            return;
        }
        self.guest_services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((tag, name), binder);
    }

    /// Drop every binder record owned by process `tag` (the process exited).
    ///
    /// Returns how many records were dropped. A later delivery to one of those
    /// ids fails structurally instead of reaching a stale handle.
    pub fn drop_process_binders(&mut self, tag: u32) -> usize {
        self.guest_services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(owner, _), _| *owner != tag);
        let mut owners = self
            .binder_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = owners.len();
        owners.retain(|_, owner| *owner != tag);
        before - owners.len()
    }

    /// Binder owner records refused because the table was full.
    #[must_use]
    pub fn binder_owner_drops(&self) -> u64 {
        self.binder_owner_drops
    }

    /// Look up an auxiliary binder.
    #[must_use]
    pub fn aux(&self, descriptor: &str) -> Option<BinderId> {
        self.aux.get(descriptor).copied()
    }

    /// The binder registry.
    #[must_use]
    pub fn binder_registry(&self) -> &BinderRegistry {
        &self.registry
    }

    /// The binder registry, shareable with a service that must mint a new
    /// handle per object (the IME's per-pair `InputChannel` token).
    #[must_use]
    pub fn binder_registry_arc(&self) -> Arc<BinderRegistry> {
        Arc::clone(&self.registry)
    }

    /// Every binder handle this host knows, as `(id, descriptor, kind)` sorted
    /// by id. Snapshot of the process binder-id layout (T-43/W102-A).
    #[must_use]
    pub fn export_binder_layout(&self) -> Vec<(u64, String, BinderKind)> {
        self.registry.binders()
    }

    /// Re-create the binder handles at their boot-process ids and re-point the
    /// dispatch tables at them (T-43/W102-A restore re-seed).
    ///
    /// A restored heap still carries the boot process's raw `mObject` /
    /// `mNativeData` values; without this a `BinderProxy` transaction reaches a
    /// fresh host whose ids were allocated in a different order and fails with
    /// `unknown binder handle`.
    pub fn import_binder_layout(&mut self, layout: &[(u64, String, BinderKind)]) {
        for (id, desc, kind) in layout {
            self.registry.register_at(*id, desc.clone(), *kind);
        }
        // Re-point the dispatch tables. Iterating by ascending id means the
        // highest id for a descriptor wins, matching the boot host (a later
        // `register` of the same descriptor, e.g. the recording ATMS wrapper,
        // is what `entries[descriptor].binder` held).
        for (id, desc, _) in layout {
            let static_desc = self
                .entries
                .keys()
                .copied()
                .find(|k| *k == desc.as_str())
                .or_else(|| self.aux.keys().copied().find(|k| *k == desc.as_str()));
            if let Some(d) = static_desc {
                self.binder_descriptors.insert(*id, d);
                if let Some(entry) = self.entries.get_mut(d) {
                    entry.binder = BinderId(*id);
                }
                if self.aux.contains_key(d) {
                    self.aux.insert(d, BinderId(*id));
                }
            }
        }
    }

    /// Remove the `ServiceManager` name `name` and whatever binder it resolved
    /// to, returning the freed handle.
    ///
    /// Used when a module attaches over a tombstone: the tombstone (a dynamic
    /// node with no factory) must disappear, otherwise the name keeps resolving
    /// to an object that reports "module not attached" while the module *is*
    /// attached. Entries registered with [`Self::register`] are removed too.
    pub fn remove_service(&mut self, name: &str) -> Option<BinderId> {
        let descriptor = self.names.remove(name)?;
        if let Some(entry) = self.entries.remove(descriptor) {
            self.first_use_hooks.remove(&entry.binder.0);
            self.binder_descriptors.remove(&entry.binder.0);
            self.registry.remove(entry.binder);
            return Some(entry.binder);
        }
        let binder = self.binder_for_descriptor(descriptor)?;
        self.dynamic.remove(&binder.0);
        self.first_use_hooks.remove(&binder.0);
        self.aux.remove(descriptor);
        self.binder_descriptors.remove(&binder.0);
        self.registry.remove(binder);
        Some(binder)
    }

    /// Remember that a detached module used to answer `binder`, so the guest's
    /// stale proxy gets the structured "module is off" error (see `dead`).
    pub fn mark_detached_binder(&mut self, binder: BinderId, module: &'static str) {
        self.dead.insert(binder.0, module);
    }

    /// Drop every dead-handle record (a module re-attach replaces them).
    pub fn clear_detached_binders(&mut self, module: &str) {
        self.dead.retain(|_, owner| *owner != module);
    }

    /// Drop every strong reference `descriptor`'s handler holds on guest
    /// binders and release them on the host, returning what was released.
    ///
    /// This is the seam for a module that installs a feed/back-end into a node
    /// it does **not** own (the `sensors` module serves through `core`'s
    /// `sensorservice` node, whose lifetime is the session's): the object
    /// survives the module's scope, so `end_scope` does not see the
    /// registrations the module caused and the module's `detach` reports them
    /// here. A descriptor that was never constructed holds nothing.
    pub fn release_object_refs(&mut self, descriptor: &str) -> Vec<BinderId> {
        let held = match self.entries.get_mut(descriptor) {
            Some(entry) => match entry.object.as_mut() {
                Some(object) => object.release_all_refs(),
                None => Vec::new(),
            },
            None => {
                // A node registered with `register_dynamic` (the compositor, the
                // sensor/display event connections, `location`'s
                // `ILocationManager`) serves through the dynamic table.
                let Some(binder) = self.binder_for_descriptor(descriptor) else {
                    return Vec::new();
                };
                match self.dynamic.get_mut(&binder.0) {
                    Some(object) => object.release_all_refs(),
                    None => Vec::new(),
                }
            }
        };
        for id in &held {
            self.release_binder(*id);
        }
        held
    }

    /// Apply the reference changes every handler reported outside a binder
    /// transaction.
    ///
    /// A handler's `drain_retained`/`drain_released` runs after both dispatch
    /// paths, but a module can also answer a pending request from a **control
    /// op** (`hw.biometric`'s scripted `auth`, a fixture driving a module from
    /// the harness): there is no transaction to drain after, so without this
    /// the one-shot release would wait for the guest's next call — the node
    /// stays rooted (and the app's callback object stays alive) in between.
    ///
    /// Returns `(retained, released)` for evidence.
    pub fn drain_refs(&mut self) -> (Vec<BinderId>, Vec<BinderId>) {
        let mut retained: Vec<BinderId> = Vec::new();
        let mut released: Vec<BinderId> = Vec::new();
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                retained.append(&mut object.drain_retained());
                released.append(&mut object.drain_released());
            }
        }
        for object in self.dynamic.values_mut() {
            retained.append(&mut object.drain_retained());
            released.append(&mut object.drain_released());
        }
        for id in &retained {
            self.retain_binder(*id);
        }
        for id in &released {
            self.release_binder(*id);
        }
        (retained, released)
    }

    /// Release **every** reference every live handler holds (session teardown:
    /// the guest process is gone, so its nodes must not stay rooted on a
    /// long-lived peer).
    pub fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut held: Vec<BinderId> = Vec::new();
        if let Some(alarm) = &self.alarm {
            let mut state = alarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = state.refs.release_all();
            for id in state.refs.drain_released() {
                if !held.contains(&id) {
                    held.push(id);
                }
            }
        }
        for job_bind in self.job_binds() {
            let state = job_bind
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            held.extend(state.held_service_binders());
        }
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                held.extend(object.release_all_refs());
            }
        }
        for object in self.dynamic.values_mut() {
            held.extend(object.release_all_refs());
        }
        for id in &held {
            self.release_binder(*id);
        }
        held
    }

    /// Snapshot the registration tables so a module's registrations can be
    /// rolled back as a unit (ADR-0029 detach).
    #[must_use]
    pub fn begin_scope(&mut self) -> RegistrationScope {
        self.overwrites.push(Vec::new());
        self.dynamic_overwrites.push(Vec::new());
        RegistrationScope {
            entries: self.entries.keys().copied().collect(),
            names: self.names.clone(),
            aux: self.aux.clone(),
            dynamic: self.dynamic.keys().copied().collect(),
            binder_descriptors: self.binder_descriptors.clone(),
            notification: self.notification.as_ref().map(std::sync::Arc::clone),
            permission_store: self.permission_store.as_ref().map(std::sync::Arc::clone),
            appops_state: self.appops_state.as_ref().map(std::sync::Arc::clone),
            pending_intent_fire: self.pending_intent_fire.as_ref().map(std::sync::Arc::clone),
            jobs: self.jobs.as_ref().map(std::sync::Arc::clone),
            alarm: self.alarm.as_ref().map(std::sync::Arc::clone),
            battery: self.battery.as_ref().map(std::sync::Arc::clone),
            depth: self.overwrites.len() - 1,
        }
    }

    /// Remove every registration made since `scope` was taken and return the
    /// binder handles that were freed.
    ///
    /// Names and aux binders that existed before the scope are restored (a
    /// module may legitimately re-register a name another module owns only if
    /// the manifest overlap check rejects it, so this is a safety net, not a
    /// feature). Binders are dropped from the [`BinderRegistry`] as well, so a
    /// subsequent `checkService` answers `null` exactly as it did before the
    /// attach.
    pub fn end_scope(&mut self, scope: RegistrationScope) -> Vec<BinderId> {
        let mut freed: Vec<BinderId> = Vec::new();
        let before_entries: std::collections::HashSet<&'static str> =
            scope.entries.iter().copied().collect();
        let added_entries: Vec<&'static str> = self
            .entries
            .keys()
            .copied()
            .filter(|key| !before_entries.contains(key))
            .collect();
        for key in added_entries {
            if let Some(mut entry) = self.entries.remove(key) {
                // The object is about to be dropped. Any callback registration
                // it still holds has to be released *now*: `Drop` has no host to
                // report to, and the guest may outlive the detach.
                if let Some(mut object) = entry.object.take() {
                    for id in object.release_all_refs() {
                        self.release_binder(id);
                    }
                }
                freed.push(entry.binder);
            }
        }
        // Restore every descriptor this scope overwrote: the module's factory
        // and binder go away (the binder is in `freed` below), core's factory
        // and binder come back. The object is dropped, not kept, so the
        // restored factory constructs core's service again with its own shared
        // state (the state is behind an `Arc`, so this is not a reset).
        let overwritten: Vec<(&'static str, BinderId, Factory)> =
            if self.overwrites.len() > scope.depth {
                self.overwrites.split_off(scope.depth).concat()
            } else {
                Vec::new()
            };
        for (descriptor, binder, factory) in overwritten {
            let mut dropped_refs: Vec<BinderId> = Vec::new();
            if let Some(entry) = self.entries.get_mut(descriptor) {
                if let Some(mut object) = entry.object.take() {
                    dropped_refs = object.release_scope_refs();
                }
                freed.push(entry.binder);
                self.registry.remove(entry.binder);
                self.binder_descriptors.remove(&entry.binder.0);
            }
            for id in dropped_refs {
                self.release_binder(id);
            }
            self.entries.insert(
                descriptor,
                ServiceEntry {
                    binder,
                    factory,
                    object: None,
                },
            );
            self.binder_descriptors.insert(binder.0, descriptor);
        }
        let mut dynamic_overwritten: Vec<(&'static str, BinderId, Box<dyn ServiceObject>)> =
            Vec::new();
        if self.dynamic_overwrites.len() > scope.depth {
            for mut log in self.dynamic_overwrites.split_off(scope.depth) {
                dynamic_overwritten.append(&mut log);
            }
        }
        for (descriptor, binder, previous) in dynamic_overwritten {
            if let Some(mut current) = self.dynamic.insert(binder.0, previous) {
                for held in current.release_all_refs() {
                    self.release_binder(held);
                }
            }
            self.binder_descriptors.insert(binder.0, descriptor);
            self.first_use_hooks.remove(&binder.0);
        }
        let added_names: Vec<&'static str> = self
            .names
            .keys()
            .copied()
            .filter(|key| !scope.names.contains_key(key))
            .collect();
        for key in added_names {
            self.names.remove(key);
        }
        // Restore any pre-existing alias the module overwrote.
        let restored: Vec<&'static str> = scope.names.keys().copied().collect();
        for (name, descriptor) in &scope.names {
            self.names.insert(name, descriptor);
        }
        for name in restored {
            self.notify_registered(name);
        }
        let added_aux: Vec<&'static str> = self
            .aux
            .keys()
            .copied()
            .filter(|key| !scope.aux.contains_key(key))
            .collect();
        for key in added_aux {
            if let Some(binder) = self.aux.remove(key) {
                freed.push(binder);
            }
        }
        for (descriptor, binder) in &scope.aux {
            self.aux.insert(descriptor, *binder);
        }
        let known_dynamic: std::collections::HashSet<u64> = scope.dynamic.iter().copied().collect();
        let added_dynamic: Vec<u64> = self
            .dynamic
            .keys()
            .copied()
            .filter(|id| !known_dynamic.contains(id))
            .collect();
        for id in added_dynamic {
            if let Some(mut object) = self.dynamic.remove(&id) {
                for held in object.release_all_refs() {
                    self.release_binder(held);
                }
            }
            self.first_use_hooks.remove(&id);
            freed.push(BinderId(id));
        }
        let added_descriptors: Vec<u64> = self
            .binder_descriptors
            .keys()
            .copied()
            .filter(|id| !scope.binder_descriptors.contains_key(id))
            .collect();
        for id in added_descriptors {
            self.binder_descriptors.remove(&id);
            if !freed.iter().any(|binder| binder.0 == id) {
                freed.push(BinderId(id));
            }
        }
        self.overwrites.truncate(scope.depth);
        self.dynamic_overwrites.truncate(scope.depth);
        if !scope.notification.as_ref().is_some_and(|before| {
            self.notification
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.notification = scope.notification.clone();
        }
        if !scope.permission_store.as_ref().is_some_and(|before| {
            self.permission_store
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.permission_store = scope.permission_store.clone();
        }
        if !scope.appops_state.as_ref().is_some_and(|before| {
            self.appops_state
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.appops_state = scope.appops_state.clone();
        }
        if !scope.pending_intent_fire.as_ref().is_some_and(|before| {
            self.pending_intent_fire
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.pending_intent_fire = scope.pending_intent_fire.clone();
        }
        if !scope.jobs.as_ref().is_some_and(|before| {
            self.jobs
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.jobs = scope.jobs.clone();
        }
        if !scope.alarm.as_ref().is_some_and(|before| {
            self.alarm
                .as_ref()
                .is_some_and(|now| std::sync::Arc::ptr_eq(before, now))
        }) {
            self.alarm = scope.alarm.clone();
        }
        let battery_unchanged = match (&scope.battery, &self.battery) {
            (None, None) => true,
            (Some(before), Some(now)) => std::sync::Arc::ptr_eq(before, now),
            _ => false,
        };
        if !battery_unchanged {
            self.battery = scope.battery.clone();
        }
        for binder in &freed {
            self.registry.remove(*binder);
        }
        self.deliveries
            .retain(|delivery| !freed.iter().any(|binder| binder.0 == delivery.target.0));
        freed.sort_unstable_by_key(|binder| binder.0);
        freed.dedup_by_key(|binder| binder.0);
        freed
    }

    /// Register the `INotificationManager` state (called by
    /// [`crate::registry::install`]).
    pub fn set_notification_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::declared::NotificationState>>,
    ) {
        self.notification = Some(state);
    }

    /// MPROC8: this session runs real app processes, so the host performs AOSP's
    /// `ActiveServices` work for a guest `bindService` (create/bind the service
    /// in its own process, answer the caller's `IServiceConnection` on
    /// `publishService`, unbind/stop on `unbindService`, disconnect on process
    /// death).
    ///
    /// Called by the ART launcher, which is the only component that knows the
    /// session has guest processes; the in-process runtime keeps its own bind
    /// path and leaves this off ([`crate::ams::AmsState::pending_binds`]).
    pub fn set_host_side_services(&mut self, enabled: bool) {
        if self.host_side_services == enabled {
            return;
        }
        self.host_side_services = enabled;
        if let Some(state) = self.ams_state() {
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ams
                .host_services
                .enabled = enabled;
        }
    }

    /// Whether this session performs host-side service binds (MPROC8).
    #[must_use]
    pub fn host_side_services(&self) -> bool {
        self.host_side_services
    }

    /// The activity manager's state, when the session has one (constructed on
    /// first use).
    pub(crate) fn ams_state(&mut self) -> Option<std::sync::Arc<Mutex<crate::atms::AtmsState>>> {
        let object = self.ensure("android.app.IActivityTaskManager").ok()?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(|service| service.shared_state())
    }

    /// The `IActivityManager` calls whose answer needs the cross-service
    /// `ActiveServices` table (MPROC8).
    ///
    /// AOSP's `ActivityManagerService` does this work itself; Raydo has no system
    /// process, so the host dispatcher is where the service table lives. Each
    /// arm only *records* and *queues*: the reply the guest sees is the activity
    /// manager's own (a `bindService` boolean), and the app-side work is a
    /// delivery to the process that must perform it.
    fn handle_synthetic_gms_bind(
        &mut self,
        method: &raydo_aidl::MethodInfo,
        args: &[crate::value::Value],
    ) -> Result<Option<bool>> {
        let Some(parcel) = args
            .get(2)
            .and_then(crate::value::Value::as_parcelable)
        else {
            return Ok(None);
        };
        let mut intent = crate::ams::IntentFacts::from_parcelable(parcel);
        if intent.component.is_none() && intent.mime_type.is_none() {
            intent.mime_type = args
                .get(3)
                .and_then(crate::value::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        let Some(state) = self.atms() else {
            return Ok(None);
        };
        let Some(resolved) = ({
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.ams.manifests.find_service(&intent)
        }) else {
            return Ok(None);
        };
        if resolved.package != crate::modules::gms::SYNTHETIC_PACKAGE
            || resolved.class != crate::modules::gms::FCM_SERVICE
        {
            return Ok(None);
        }
        let connection = args
            .get(4)
            .and_then(crate::value::Value::as_binder)
            .map(|b| b.0)
            .unwrap_or(0);
        if connection == 0 {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityManager".into(),
                method: method.name.clone(),
                detail: "a null IServiceConnection cannot be bound".into(),
            });
        }
        let manifest_uid = {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let manifests = &state.ams.manifests;
            if !manifests.synthetic_packages.contains(crate::modules::gms::SYNTHETIC_PACKAGE) {
                None
            } else {
                manifests
                    .package(crate::modules::gms::SYNTHETIC_PACKAGE)
                    .and_then(|record| {
                        let service = record.services.iter().any(|component| {
                            component.class == crate::modules::gms::FCM_SERVICE
                                && component.filters.iter().any(|filter| {
                                    filter.actions.iter().any(|action| {
                                        action == crate::modules::gms::ACTION_C2DM_REGISTER
                                    })
                                })
                        });
                        (record.package == crate::modules::gms::SYNTHETIC_PACKAGE
                            && record.package == resolved.package
                            && service
                            && record.uid > 0)
                            .then_some(record.uid)
                    })
            }
        };
        let Some(manifest_uid) = manifest_uid else {
            return Ok(Some(false));
        };
        let live_synthetic = self
            .pms_state()
            .map(|pms| {
                let state = pms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(record) = state.lookup(Some(crate::modules::gms::SYNTHETIC_PACKAGE))
                else {
                    return false;
                };
                let mappings = state
                    .uid_packages
                    .iter()
                    .filter(|(_, name)| name == crate::modules::gms::SYNTHETIC_PACKAGE)
                    .count();
                mappings == 1
                    && state.uid_packages.iter().any(|(uid, name)| {
                        *uid == manifest_uid
                            && name == crate::modules::gms::SYNTHETIC_PACKAGE
                    })
                    && record.app.uid == manifest_uid
                    && record.app.package_name == crate::modules::gms::SYNTHETIC_PACKAGE
                    && record.package.package_name == crate::modules::gms::SYNTHETIC_PACKAGE
                    && record.package.signatures.is_empty()
                    && record.package.signature_scheme == 0
                    && record.apk_path.as_os_str().is_empty()
                    && record.services.iter().any(|service| {
                        service.name == crate::modules::gms::FCM_SERVICE
                            && service.package_name == crate::modules::gms::SYNTHETIC_PACKAGE
                            && service.enabled
                            && service.exported
                    })
            })
            .unwrap_or(false);
        if !live_synthetic {
            return Ok(Some(false));
        }
        let Some(node) = self.binder_for_descriptor(crate::modules::gms::MESSENGER_DESCRIPTOR) else {
            return Ok(Some(false));
        };
        let auto_create = args
            .get(5)
            .and_then(crate::value::Value::as_long)
            .unwrap_or(0)
            & crate::service_bind::BIND_AUTO_CREATE
            != 0;
        let (deliveries, newly_held) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_held = state.ams.host_services.holds_connection(connection);
            let deliveries = state.ams.host_services.bind_host_owned(
                &resolved,
                connection,
                &intent,
                auto_create,
                node.0,
            )?;
            let now_held = state.ams.host_services.holds_connection(connection);
            (deliveries, !was_held && now_held)
        };
        if newly_held {
            self.retain_binder(BinderId(connection));
        }
        self.deliveries.extend(deliveries);
        Ok(Some(true))
    }

    fn handle_synthetic_gms_unbind(
        &mut self,
        args: &[crate::value::Value],
        reply: &mut Vec<crate::value::Value>,
    ) {
        let connection = args
            .first()
            .and_then(crate::value::Value::as_binder)
            .map(|b| b.0)
            .unwrap_or(0);
        if connection == 0 {
            return;
        }
        let Some(state) = self.atms() else {
            return;
        };
        let (released, still_held) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let released = state.ams.host_services.release_host_owned(connection);
            let still_held = state.ams.host_services.holds_connection(connection);
            (released, still_held)
        };
        if !released {
            return;
        }
        self.deliveries
            .retain(|delivery| delivery.target.0 != connection);
        if !still_held {
            self.release_binder(BinderId(connection));
        }
        if let Some(first) = reply.first_mut() {
            *first = crate::value::Value::Bool(true);
        } else {
            reply.push(crate::value::Value::Bool(true));
        }
    }

    fn handle_widget_remote_views_bind(
        &mut self,
        request: crate::modules::widgets::RemoteBindRequest,
    ) -> bool {
        let connection = request.connection;
        if connection == 0 {
            return false;
        }
        let Some(state) = self.ams_state() else {
            return false;
        };
        let (resolved, target) = {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(resolved) = state.ams.manifests.find_service(&request.intent) else {
                return false;
            };
            let process_name = state
                .ams
                .manifests
                .service_process_name(&resolved.package, &resolved.class);
            let target = state
                .processes
                .iter()
                .find(|p| {
                    p.package_name == resolved.package
                        && p.process_name == process_name
                        && p.app_thread.is_some()
                })
                .and_then(|p| p.app_thread.map(|thread| (p.tag, thread)));
            (resolved, target)
        };
        let Some((service_info, app_info)) =
            self.service_record(&resolved.package, &resolved.class)
        else {
            return false;
        };
        let token = self.register_dynamic(
            "android.app.ServiceToken",
            Box::new(crate::service_bind::ServiceToken),
        );
        let auto_create = request.flags & crate::service_bind::BIND_AUTO_CREATE != 0;
        let include_capabilities =
            request.flags & crate::service_bind::BIND_INCLUDE_CAPABILITIES != 0;
        let waive_priority = request.flags & crate::service_bind::BIND_WAIVE_PRIORITY != 0;
        let (already_held, bound, now_held, token_used) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let already_held =
                state.ams.host_services.holds_connection(connection);
            let result = state.ams.host_services.bind_with_flags(
                &resolved,
                token,
                connection,
                &request.intent,
                &service_info,
                &app_info,
                target,
                auto_create,
                include_capabilities,
                waive_priority,
            );
            if auto_create && target.is_none() && result.is_ok() {
                state.ams.request_service_process(&resolved, "bindRemoteViewsService");
            }
            let now_held = state.ams.host_services.holds_connection(connection);
            let token_used = state.ams.host_services.by_token(token.0).is_some();
            (already_held, result, now_held, token_used)
        };
        if !token_used {
            self.drop_dynamic_node(token);
        }
        match bound {
            Ok(deliveries) => {
                if !already_held && now_held {
                    self.retain_binder(BinderId(connection));
                }
                self.deliveries.extend(deliveries);
                true
            }
            Err(error) => {
                eprintln!(
                    "raydo-services: bindRemoteViewsService({}/{}) could not be recorded: {error}",
                    resolved.package, resolved.class
                );
                false
            }
        }
    }

    fn host_service_hook(&mut self, method: &str, args: &[crate::value::Value]) {
        match method {
            "bindService" | "bindServiceInstance" => {
                let Some(sent) = args
                    .get(2)
                    .and_then(crate::value::Value::as_parcelable)
                    .map(crate::ams::IntentFacts::from_parcelable)
                else {
                    return;
                };
                let mut intent = sent.clone();
                if intent.component.is_none() && intent.mime_type.is_none() {
                    intent.mime_type = args
                        .get(3)
                        .and_then(crate::value::Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                let connection = args
                    .get(4)
                    .and_then(crate::value::Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let flags = args
                    .get(5)
                    .and_then(crate::value::Value::as_long)
                    .unwrap_or(0);
                let auto_create = flags & crate::service_bind::BIND_AUTO_CREATE != 0;
                let include_capabilities =
                    flags & crate::service_bind::BIND_INCLUDE_CAPABILITIES != 0;
                let waive_priority = flags & crate::service_bind::BIND_WAIVE_PRIORITY != 0;
                let Some(state) = self.ams_state() else {
                    return;
                };
                let (resolved, target) = {
                    let state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Ok(Some(resolved)) = state.ams.manifests.find_service_instance(
                        &intent,
                        crate::ams::service_instance_arg(method, args.get(6)),
                    ) else {
                        return;
                    };
                    if std::env::var_os("RAYDO_SERVICE_BIND_TRACE").is_some() {
                        eprintln!(
                            "raydo-services: bind {}/{}: processes={:?}",
                            resolved.package,
                            resolved.class,
                            state
                                .processes
                                .iter()
                                .map(|p| (p.tag, p.package_name.clone(), p.app_thread, p.attached))
                                .collect::<Vec<_>>()
                        );
                    }
                    let process_name = state
                        .ams
                        .manifests
                        .service_process_name(&resolved.package, &resolved.class);
                    let target = state
                        .processes
                        .iter()
                        .find(|p| {
                            p.package_name == resolved.package
                                && p.process_name == process_name
                                && p.app_thread.is_some()
                        })
                        .and_then(|p| p.app_thread.map(|thread| (p.tag, thread)));
                    (resolved, target)
                };
                let Some((service_info, app_info)) =
                    self.service_record(&resolved.package, &resolved.class)
                else {
                    return;
                };
                let token = self.register_dynamic(
                    "android.app.ServiceToken",
                    Box::new(crate::service_bind::ServiceToken),
                );
                let (already_held, bound, now_held, token_used) = {
                    let mut state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let already_held =
                        connection != 0 && state.ams.host_services.holds_connection(connection);
                    let result = state.ams.host_services.bind_with_flags(
                        &resolved,
                        token,
                        connection,
                        &sent,
                        &service_info,
                        &app_info,
                        target,
                        auto_create,
                        include_capabilities,
                        waive_priority,
                    );
                    if auto_create && target.is_none() && result.is_ok() {
                        state.ams.request_service_process(&resolved, "bindService");
                    }
                    let now_held =
                        connection != 0 && state.ams.host_services.holds_connection(connection);
                    let token_used = state.ams.host_services.by_token(token.0).is_some();
                    (already_held, result, now_held, token_used)
                };
                if !token_used {
                    self.drop_dynamic_node(token);
                }
                match bound {
                    Ok(deliveries) => {
                        if !already_held && now_held {
                            self.retain_binder(BinderId(connection));
                        }
                        self.deliveries.extend(deliveries);
                    }
                    Err(error) => {
                        eprintln!(
                            "raydo-services: bindService({}/{}) could not be recorded: {error}",
                            resolved.package, resolved.class
                        );
                    }
                }
            }
            "unbindService" => {
                let connection = args
                    .first()
                    .and_then(crate::value::Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                if connection == 0 {
                    return;
                }
                let Some(state) = self.ams_state() else {
                    return;
                };
                let (was_held, deliveries, still_held) = {
                    let mut state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let was_held = state.ams.host_services.holds_connection(connection);
                    let (deliveries, _gone) = state.ams.host_services.unbind(connection);
                    let still_held = state.ams.host_services.holds_connection(connection);
                    (was_held, deliveries, still_held)
                };
                if was_held && !still_held {
                    self.release_binder(BinderId(connection));
                }
                self.deliveries.extend(deliveries);
            }
            "unbindFinished" => {
                let token = args.first().and_then(crate::value::Value::as_binder);
                let intent = args.get(1).and_then(crate::value::Value::as_parcelable);
                let (Some(token), Some(intent)) = (token, intent) else {
                    return;
                };
                let intent = crate::ams::IntentFacts::from_parcelable(intent);
                let Some(state) = self.ams_state() else {
                    return;
                };
                let rebind = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .ams
                    .host_services
                    .unbind_finished(token.0, &intent);
                match rebind {
                    Ok(deliveries) => self.deliveries.extend(deliveries),
                    Err(error) => {
                        eprintln!("raydo-services: onRebind could not be delivered: {error}");
                    }
                }
            }
            "attachApplication" => {
                let thread = args
                    .first()
                    .and_then(crate::value::Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                // AOSP `ActivityManagerService.attachApplicationLocked`: the
                // process is addressable from the moment it names its
                // `IApplicationThread`, and `mServices.attachApplicationLocked`
                // (which is what `realStartServiceLocked` runs from) is in the
                // **same** method — before the app's `bindApplication` returns.
                // So the record is found by its app thread, not by "already
                // finished attaching": a process that exists only because a
                // `bindService` needed it has no other attach, and waiting for
                // `finishAttachApplication` there would strand the bind for
                // ever (measured: a bind-only spawn never received
                // `scheduleCreateService`, the caller waited out its timeout).
                let record = self.ams_state().and_then(|state| {
                    let state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state
                        .processes
                        .iter()
                        .find(|p| p.app_thread == Some(thread))
                        .map(|p| (p.tag, p.package_name.clone(), p.process_name.clone()))
                });
                if let Some((tag, package, process_name)) = record {
                    self.start_waiting_services(tag, thread, &package, &process_name);
                }
            }
            _ => {}
        }
    }

    /// AOSP `ActiveServices.realStartServiceLocked` for process `tag`: deliver
    /// `scheduleCreateService` + `scheduleBindService` for every bound service
    /// of `package` that still waits for its process.
    ///
    /// The service table and the package manager are two hosts' state, so the
    /// records are read (lock released), resolved through the package manager and
    /// then assigned (lock taken again) — never both under one lock.
    fn start_waiting_services(&mut self, tag: u32, thread: u64, package: &str, process_name: &str) {
        let Some(state) = self.ams_state() else {
            return;
        };
        let waiting = {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .ams
                .host_services
                .waiting_for_process(package, process_name)
        };
        for (package, class) in waiting {
            let Some((info, app)) = self.service_record(&package, &class) else {
                continue;
            };
            let assigned = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state
                    .ams
                    .host_services
                    .assign_process(tag, thread, &package, &class, &info, &app)
            };
            match assigned {
                Ok(deliveries) => self.deliveries.extend(deliveries),
                Err(error) => eprintln!(
                    "raydo-services: cannot bring up {package}/{class} for process {tag}: {error}"
                ),
            }
        }
    }

    /// MPROC8: process `tag` died — every caller bound to one of its services
    /// hears `connected(name, null, true)` (which `LoadedApk.ServiceDispatcher`
    /// turns into `onServiceDisconnected`), and the host drops the references it
    /// held on those callers' `IServiceConnection`s.
    ///
    /// Called by the peer when a driver connection closes, beside the activity
    /// manager's own `ProcessRecord` teardown, so a dead process can never leave
    /// a caller waiting for a callback that will not come.
    pub fn objects_process_died(&mut self, pid: i32) {
        if pid > 0 {
            let dead_tag = self.atms().and_then(|state| {
                let guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .processes
                    .iter()
                    .find(|process| process.pid == pid)
                    .map(|process| process.tag)
            });
            if let Some(tag) = dead_tag {
                self.notify_process_tag_died(tag);
            }
        }
        let mut released = Vec::new();
        let unfinished: Vec<u64> = self
            .dynamic
            .iter()
            .filter(|(_, object)| !object.finished())
            .map(|(&id, _)| id)
            .collect();
        for object in self.dynamic.values_mut() {
            released.extend(object.process_died(pid));
        }
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                released.extend(object.process_died(pid));
            }
        }
        let finished_nodes: Vec<BinderId> = unfinished
            .into_iter()
            .filter(|id| self.dynamic.get(id).is_some_and(|object| object.finished()))
            .map(BinderId)
            .collect();
        for node in finished_nodes {
            self.drop_dynamic_node(node);
        }
        for id in released {
            self.release_binder(id);
        }
    }

    fn notify_process_tag_died(&mut self, tag: u32) {
        for object in self.dynamic.values_mut() {
            object.process_tag_died(tag);
        }
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                object.process_tag_died(tag);
            }
        }
    }

    pub fn service_process_died(&mut self, tag: u32) {
        let owned_binders = self.binders_of_process(tag);
        self.service_process_died_with_binders(tag, &owned_binders);
    }

    pub fn service_process_died_with_binders(&mut self, tag: u32, owned_binders: &[BinderId]) {
        self.notify_process_tag_died(tag);
        if let Some(sync) = self.sync.as_ref().and_then(std::sync::Weak::upgrade) {
            let (released, stale_nodes) = {
                let mut state = sync
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.process_died(owned_binders)
            };
            for node in stale_nodes {
                self.drop_dynamic_node(node);
            }
            for binder in released {
                self.release_binder(binder);
            }
        }
        if let Some(notif) = &self.notification {
            let front_dead = notif
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .process_died(tag, owned_binders);
            if front_dead {
                crate::declared::drive_toasts(notif, std::time::Instant::now(), false);
            }
        }
        self.release_process_compositor_buffers(tag, owned_binders);
        self.cleanup_process_alarms(tag, owned_binders);
        let dead_alarm_nodes: Vec<BinderId> = {
            let owners = self
                .binder_owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.dynamic
                .iter_mut()
                .filter_map(|(&id, object)| {
                    let node = object.as_any_mut().and_then(|any| {
                        any.downcast_mut::<crate::alarm_manager::AlarmCompleteListenerNode>()
                    })?;
                    let listener = node.expected_listener();
                    let owned_by_tag = owned_binders.contains(&listener)
                        || owners.get(&listener.0).copied() == Some(tag)
                        || (listener.0 & GUEST_BINDER_TAG != 0
                            && crate::atms::process_tag_of(listener.0) == tag);
                    owned_by_tag.then_some(BinderId(id))
                })
                .collect()
        };
        for node in dead_alarm_nodes {
            self.drop_dynamic_node(node);
        }
        for job_bind in self.job_binds() {
            let (drop_nodes, release_binders) =
                crate::job_bind::cleanup_process(&job_bind, tag);
            for node in drop_nodes {
                self.drop_dynamic_node(node);
            }
            for binder in release_binders {
                self.release_binder(binder);
            }
        }
        if let Some(a11y) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) {
            let (drop_node, released) = a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .process_died(tag, owned_binders);
            if drop_node {
                self.drop_accessibility_connection_node();
            }
            for binder in released {
                self.release_binder(binder);
            }
        }
        if !self.host_side_services {
            let Some(state) = self.atms() else {
                return;
            };
            let (host_owned, released) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let host_owned =
                    state.ams.host_services.release_host_owned_client_died(tag);
                let released: Vec<u64> = host_owned
                    .iter()
                    .copied()
                    .filter(|connection| {
                        !state.ams.host_services.holds_connection(*connection)
                    })
                    .collect();
                (host_owned, released)
            };
            if !host_owned.is_empty() {
                self.deliveries.retain(|delivery| {
                    !host_owned
                        .iter()
                        .any(|connection| BinderId(*connection) == delivery.target)
                });
            }
            for connection in released {
                self.release_binder(BinderId(connection));
            }
            return;
        }
        let Some(state) = self.ams_state() else {
            return;
        };
        let (host_owned, deliveries, released, effects, retired) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let host_owned = state.ams.host_services.release_host_owned_client_died(tag);
            state.ams.host_services.starts_process_died(tag);
            state.ams.drop_binds_of_client(tag);
            let died = match state.ams.host_services.process_died(tag) {
                Ok((deliveries, released)) => (Ok(deliveries), released),
                Err(error) => (Err(error), Vec::new()),
            };
            state.ams.drop_stopped_started_services();
            let effects = state.ams.host_services.starts.take_effects();
            let retired = state.ams.host_services.take_retired_tokens();
            let mut released = died.1;
            released.extend(host_owned.iter().copied());
            released.sort_unstable();
            released.dedup();
            let released: Vec<u64> = released
                .into_iter()
                .filter(|connection| !state.ams.host_services.holds_connection(*connection))
                .collect();
            (host_owned, died.0, released, effects, retired)
        };
        if !host_owned.is_empty() {
            self.deliveries.retain(|delivery| {
                !host_owned
                    .iter()
                    .any(|connection| BinderId(*connection) == delivery.target)
            });
        }
        for token in retired {
            self.drop_dynamic_node(BinderId(token));
        }
        for effect in effects {
            self.apply_foreground_effect(effect);
        }
        for connection in released {
            self.release_binder(BinderId(connection));
        }
        match deliveries {
            Ok(deliveries) => {
                for delivery in &deliveries {
                    eprintln!(
                        "raydo-services: process {tag} died: {} to {:#x}",
                        delivery.method, delivery.target.0
                    );
                }
                self.deliveries.extend(deliveries);
            }
            Err(error) => {
                eprintln!("raydo-services: process {tag} died: service disconnect failed: {error}");
            }
        }
    }

    pub fn set_job_state(
        &mut self,
        jobs: std::sync::Arc<std::sync::Mutex<crate::job_scheduler::JobState>>,
    ) {
        self.jobs = Some(jobs);
    }

    #[must_use]
    pub fn job_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::job_scheduler::JobState>>> {
        self.jobs.clone()
    }

    pub fn set_job_bind_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::job_bind::JobBindState>>>,
    ) {
        self.job_bind = state.as_ref().map(std::sync::Arc::downgrade);
    }

    #[must_use]
    pub fn job_bind_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::job_bind::JobBindState>>> {
        self.job_bind.as_ref().and_then(std::sync::Weak::upgrade)
    }

    pub fn set_download_jobs(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::job_bind::JobBindState>>>,
    ) {
        self.download_jobs = state;
    }

    #[must_use]
    pub fn job_binds(
        &self,
    ) -> Vec<std::sync::Arc<std::sync::Mutex<crate::job_bind::JobBindState>>> {
        self.job_bind_state()
            .into_iter()
            .chain(self.download_jobs.clone())
            .collect()
    }

    /// The other jobs of a Session wait for a `system.jobs` `run`. A download
    /// is something the user sees at once, so its job starts on its own.
    fn start_ready_download_jobs(&mut self) {
        for (record, constraints) in self.waiting_download_jobs() {
            let ready = constraints.min_latency_satisfied
                && constraints.unforced_unsatisfied.is_empty()
                && constraints.unforced_unknown.is_empty();
            if !ready {
                continue;
            }
            let Some(bind) = self.download_jobs.clone() else {
                return;
            };
            if let Err(error) =
                crate::job_bind::start_unattended(self, &bind, &record, constraints.context)
            {
                self.unsupported_notes.push(UnsupportedNote {
                    interface: crate::job_bind::JOB_SERVICE_DESCRIPTOR.into(),
                    code: 0,
                    method: "startJob".into(),
                    message: format!("download job {} did not start: {error}", record.id()),
                });
                if let Some(jobs) = &self.jobs {
                    jobs.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .cancel_if_seq(
                            record.uid,
                            record.namespace.as_deref(),
                            record.id(),
                            record.seq,
                        );
                }
            }
        }
    }

    fn waiting_download_jobs(
        &self,
    ) -> Vec<(
        crate::job_scheduler::JobRecord,
        crate::modules::jobs::EvaluatedJobConstraints,
    )> {
        let (Some(bind), Some(jobs)) = (&self.download_jobs, &self.jobs) else {
            return Vec::new();
        };
        let mut waiting: Vec<crate::job_scheduler::JobRecord> = jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .jobs
            .iter()
            .filter(|job| crate::modules::downloads::is_download_job(job))
            .cloned()
            .collect();
        if waiting.is_empty() {
            return Vec::new();
        }
        let attached = self.atms.as_ref().is_some_and(|atms| {
            atms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attached_thread_for_package(crate::modules::downloads::PACKAGE)
                .is_some_and(|thread| thread != 0)
        });
        if !attached {
            return Vec::new();
        }
        {
            let running = bind
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            waiting.retain(|job| {
                !running.is_job_running(job.uid, job.namespace.as_deref(), job.id())
            });
        }
        let network = self.connectivity_snapshot();
        let battery = crate::modules::jobs::read_battery_snapshot(self);
        let now = crate::intents::now_ms();
        waiting
            .into_iter()
            .map(|job| {
                let constraints = crate::modules::jobs::evaluate_job_constraints(
                    network,
                    battery.as_ref(),
                    &job,
                    now,
                    &crate::modules::jobs::ForceSelection::None,
                );
                (job, constraints)
            })
            .collect()
    }

    fn next_download_job_deadline(&self) -> Option<std::time::Instant> {
        let now = crate::intents::now_ms();
        self.waiting_download_jobs()
            .iter()
            .filter_map(|(_, constraints)| constraints.earliest_at_ms)
            .filter(|at| *at > now)
            .min()
            .map(|at| std::time::Instant::now() + std::time::Duration::from_millis(at - now))
    }

    #[must_use]
    pub fn job_exec_wait(&self, exec_id: u64) -> Option<crate::job_bind::JobExecWait> {
        self.job_bind_state().and_then(|bind| {
            bind.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .exec_waiter_or_exited(exec_id)
        })
    }

    pub fn set_job_history(
        &mut self,
        history: Option<std::sync::Arc<std::sync::Mutex<crate::modules::jobs::JobHistory>>>,
    ) {
        self.job_history = history.as_ref().map(std::sync::Arc::downgrade);
    }

    #[must_use]
    pub fn job_history(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::modules::jobs::JobHistory>>> {
        self.job_history.as_ref().and_then(std::sync::Weak::upgrade)
    }

    #[must_use]
    pub fn pms_state(
        &mut self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::pms::PmsState>>> {
        let object = self.ensure("android.content.pm.IPackageManager").ok()?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())
            .map(|service| service.shared_state())
    }

    pub fn set_alarm_state(
        &mut self,
        alarm: std::sync::Arc<std::sync::Mutex<crate::alarm_manager::AlarmState>>,
    ) {
        self.alarm = Some(alarm);
    }

    pub fn set_audio_state(
        &mut self,
        audio: std::sync::Arc<std::sync::Mutex<crate::misc::AudioState>>,
    ) {
        self.audio = Some(audio);
    }

    #[must_use]
    pub fn audio_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::misc::AudioState>>> {
        self.audio.clone()
    }

    #[must_use]
    pub fn alarm_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::alarm_manager::AlarmState>>> {
        self.alarm.clone()
    }

    pub fn cleanup_process_alarms(&mut self, tag: u32, owned_binders: &[BinderId]) -> usize {
        let Some(alarm) = &self.alarm else {
            return 0;
        };
        let (removed, released, clock_changed) = {
            let mut state = alarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = state.remove_for_process(tag, owned_binders);
            let released = if removed > 0 {
                state.refs.drain_released()
            } else {
                Vec::new()
            };
            let clock_changed = removed > 0 && state.take_clock_change();
            (removed, released, clock_changed)
        };
        for id in released {
            self.release_binder(id);
        }
        if clock_changed {
            let _ = self.broadcast_intent(&crate::alarm_manager::next_alarm_clock_intent());
        }
        removed
    }

    pub fn drain_alarm_released_refs(&mut self) {
        let released = {
            let Some(alarm) = &self.alarm else {
                return;
            };
            let mut state = alarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.refs.drain_released()
        };
        for id in released {
            self.release_binder(id);
        }
    }

    pub fn set_pending_alarm_completion(
        &mut self,
        completion: Option<std::sync::Arc<crate::alarm_manager::AlarmCompletion>>,
    ) {
        self.pending_alarm_completion = completion;
    }

    pub fn take_pending_alarm_completion(
        &mut self,
    ) -> Option<std::sync::Arc<crate::alarm_manager::AlarmCompletion>> {
        self.pending_alarm_completion.take()
    }

    pub fn watch_alarm_delivery(
        &mut self,
        complete_binder: BinderId,
        completion: std::sync::Arc<crate::alarm_manager::AlarmCompletion>,
    ) {
        self.alarm_delivery_watch
            .retain(|(_, comp)| !comp.is_delivered() && !comp.is_settled());
        self.alarm_delivery_watch.push((complete_binder, completion));
    }

    pub fn clear_alarm_delivery_watch(&mut self) {
        self.alarm_delivery_watch.clear();
    }

    pub fn report_delivery_outcome(
        &mut self,
        delivery: &PendingDelivery,
        outcome: std::result::Result<(), &str>,
    ) {
        if self.alarm_delivery_watch.is_empty()
            || delivery.interface != crate::alarm_manager::ALARM_LISTENER_DESCRIPTOR
            || delivery.code != crate::alarm_manager::ALARM_LISTENER_DO_ALARM
        {
            return;
        }
        let ids = delivery.data.binder_ids();
        let Some(pos) = self.alarm_delivery_watch.iter().position(|(binder, comp)| {
            comp.expected_listener() == delivery.target && ids.contains(binder)
        }) else {
            return;
        };
        let (complete_binder, completion) = self.alarm_delivery_watch.remove(pos);
        match outcome {
            Ok(()) => completion.mark_delivered(),
            Err(reason) => {
                completion.mark_dropped(reason);
                self.drop_dynamic_node(complete_binder);
            }
        }
    }

    /// Publish the compositor-client state so process teardown drops the dead
    /// process's `BufferCache` entries.
    pub fn set_compositor(
        &mut self,
        compositor: std::sync::Arc<std::sync::Mutex<crate::surface_client::SurfaceState>>,
    ) {
        self.compositor.set(compositor);
    }

    #[must_use]
    pub fn compositor_video_frames_posted(&self) -> u64 {
        self.compositor.video_frames_posted()
    }

    #[must_use]
    pub fn compositor_slot(&self) -> CompositorSlot {
        self.compositor.clone()
    }

    /// Tell the compositor about the layer handles in a parcel that goes from
    /// one guest process to another.
    pub fn share_layer_handles(&mut self, binders: &[BinderId]) {
        for binder in binders {
            if self.descriptor_of(*binder) != Some(crate::surface_client::LAYER_HANDLE_DESCRIPTOR) {
                continue;
            }
            if let Some(compositor) = self.compositor.get() {
                compositor
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .share_layer_handle(*binder);
            }
        }
    }

    /// Retire a guest-released compositor layer handle unless its frame is
    /// still shown.
    pub fn guest_released_node(&mut self, binder: BinderId) -> usize {
        if self.descriptor_of(binder) == Some(crate::pending_intent::DESCRIPTOR) {
            let removed = self
                .atms
                .as_ref()
                .map(|atms| {
                    let mut state = atms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.ams.intent_senders.guest_released(binder.0)
                })
                .unwrap_or(false);
            if removed && self.held_refs(binder) == 0 {
                return usize::from(self.drop_dynamic_node(binder));
            }
            return 0;
        }
        if self.descriptor_of(binder) != Some(crate::surface_client::LAYER_HANDLE_DESCRIPTOR) {
            return 0;
        }
        let Some(compositor) = self.compositor.get() else {
            return 0;
        };
        let dropped = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .release_layer_handle(binder);
        dropped
    }

    /// Release every compositor `BufferCache` entry owned by process `tag` or
    /// any of its recorded binder tokens.
    pub fn release_process_compositor_buffers(
        &mut self,
        tag: u32,
        owned_binders: &[BinderId],
    ) -> usize {
        let Some(compositor) = self.compositor.get() else {
            return 0;
        };
        let released = compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .release_process_buffers(tag, owned_binders);
        released
    }

    /// The package manager's `ServiceInfo`/`AppInfo` for `package`'s `class`
    /// (MPROC8: the payload of `scheduleCreateService`).
    fn service_record(
        &mut self,
        package: &str,
        class: &str,
    ) -> Option<(crate::pms::ServiceInfo, crate::pms::AppInfo)> {
        let class = crate::ams::declared_service_class(class);
        let object = self.ensure("android.content.pm.IPackageManager").ok()?;
        let state = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())
            .map(|service| service.shared_state())?;
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.packages.iter().find_map(|installed| {
            installed
                .services
                .iter()
                .find(|s| s.package_name == package && s.name == class)
                .cloned()
                .map(|service| (service, installed.app.clone()))
        })
    }

    /// Install the accessibility state the dispatcher hooks into (called by
    /// [`crate::registry::install`]).
    pub fn set_accessibility_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::misc::A11yState>>,
    ) {
        self.a11y = Some(std::sync::Arc::downgrade(&state));
    }

    /// Install the account state the dispatcher hooks into.
    pub fn set_account_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::account::AccountState>>,
    ) {
        self.account = Some(std::sync::Arc::downgrade(&state));
    }

    pub fn set_sync_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::provider::SyncState>>,
    ) {
        self.sync = Some(std::sync::Arc::downgrade(&state));
    }

    #[must_use]
    pub fn take_sync_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        self.sync
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .map(|state| {
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take_spawn_requests()
            })
            .unwrap_or_default()
    }

    /// Drain process spawns requested by pending authenticator binds.
    #[must_use]
    pub fn take_account_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        self.account
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .map(|state| {
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take_spawn_requests()
            })
            .unwrap_or_default()
    }

    /// Publish the default-network state the `connectivity` service answers
    /// from. Called by [`crate::registry::install`] for `core`'s service and by
    /// the `network` module while it replaces it (and again, with `core`'s
    /// handle, when it detaches).
    pub fn set_connectivity_state(
        &mut self,
        state: Option<
            std::sync::Arc<std::sync::Mutex<crate::connectivity::ConnectivityState>>,
        >,
    ) {
        self.connectivity = state;
    }

    pub fn set_battery_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::modules::battery::BatteryState>>>,
    ) {
        self.battery = state;
    }

    #[must_use]
    pub fn battery_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::modules::battery::BatteryState>>> {
        self.battery.clone()
    }

    pub fn set_power_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::extras::PowerState>>>,
    ) {
        self.power = state;
    }

    #[must_use]
    pub fn power_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::extras::PowerState>>> {
        self.power.clone()
    }

    pub fn set_thermal_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::extras::ThermalState>>>,
    ) {
        self.thermal = state;
    }

    #[must_use]
    pub fn thermal_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::extras::ThermalState>>> {
        self.thermal.clone()
    }

    /// `cmd thermalservice override-status` / `reset`: update the shared status
    /// and queue one `IThermalStatusListener.onStatusChange` per listener.
    pub fn shell_thermal_status(&mut self, status: i32) -> Result<()> {
        let Some(thermal) = self.thermal.as_ref() else {
            return Err(ServiceError::Internal(
                "no thermal service state in this session".into(),
            ));
        };
        let deliveries = thermal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_status(status);
        for delivery in deliveries {
            self.queue_delivery(delivery);
        }
        Ok(())
    }

    pub fn set_time_detector_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::time_detector::TimeDetectorState>>>,
    ) {
        self.time_detector = state;
    }

    #[must_use]
    pub fn time_detector_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::time_detector::TimeDetectorState>>> {
        self.time_detector.clone()
    }

    pub fn set_wifi_state(
        &mut self,
        state: Option<std::sync::Arc<std::sync::Mutex<crate::modules::wifi::WifiState>>>,
    ) {
        self.wifi = state;
        self.refresh_status_strip();
    }

    #[must_use]
    pub fn wifi_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::modules::wifi::WifiState>>> {
        self.wifi.clone()
    }

    pub fn set_status_strip_timezone(&mut self, timezone: Option<String>) {
        *self
            .status_strip_timezone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = timezone;
        self.refresh_status_strip();
    }

    fn ensure_status_strip(
        &mut self,
    ) -> std::sync::Arc<std::sync::Mutex<crate::status_strip::StatusStripState>> {
        self.status_strip
            .get_or_insert_with(|| {
                std::sync::Arc::new(std::sync::Mutex::new(
                    crate::status_strip::StatusStripState::default(),
                ))
            })
            .clone()
    }

    #[must_use]
    pub fn status_strip_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::status_strip::StatusStripState>>> {
        self.status_strip.clone()
    }

    /// Refresh the strip snapshot from the session's scripted time, battery,
    /// Wi-Fi and notification state.
    pub fn refresh_status_strip(&mut self) {
        let strip = self.ensure_status_strip();
        let offset_ms = self
            .guest_clock_offset_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        let timezone = self
            .status_strip_timezone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (battery_level, battery_charging) = self
            .battery
            .as_ref()
            .map(|battery| {
                let battery = battery
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (battery.level.clamp(0, 100), battery.charging)
            })
            .unwrap_or((100, false));
        let (wifi_enabled, wifi_connected) = self
            .wifi
            .as_ref()
            .map(|wifi| {
                let wifi = wifi
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (wifi.enabled, wifi.is_associated())
            })
            .unwrap_or((false, false));
        let mut strip = strip
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        strip.offset_ms = offset_ms;
        strip.timezone = timezone;
        strip.battery_level = battery_level;
        strip.battery_charging = battery_charging;
        strip.wifi_enabled = wifi_enabled;
        strip.wifi_connected = wifi_connected;
    }

    /// Turn the opt-in status bar strip on or off; off removes it from the
    /// compositor so capture is pixel-identical with no strip work.
    pub fn set_status_strip_enabled(&mut self, enabled: bool) {
        let strip = self.ensure_status_strip();
        self.refresh_status_strip();
        strip
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enabled = enabled;
        let compositor = self.compositor.get();
        if let Some(compositor) = &compositor {
            compositor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_status_strip(enabled.then(|| strip.clone()));
        }
        if enabled {
            if let (Some(wms), Some(compositor)) = (&self.wms, &compositor) {
                wms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .refresh_bound_layer_placements(compositor);
            }
        }
    }

    #[must_use]
    pub fn status_strip_snapshot(&mut self) -> serde_json::Value {
        self.refresh_status_strip();
        let chrome = self
            .wms
            .as_ref()
            .and_then(|wms| {
                wms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .status_bar_chrome()
            });
        let strip = self.ensure_status_strip();
        let strip = strip
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        strip.snapshot(crate::status_strip::host_now_ms(), chrome)
    }

    /// The state behind the `connectivity` service that is answering right now.
    #[must_use]
    pub fn connectivity_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::connectivity::ConnectivityState>>> {
        self.connectivity.clone()
    }

    #[must_use]
    pub fn connectivity_snapshot(&self) -> crate::connectivity::ConnectivitySnapshot {
        match &self.connectivity {
            Some(state) => state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot(),
            None => crate::connectivity::ConnectivitySnapshot::none(),
        }
    }

    /// The accessibility state, when the session installed it.
    #[must_use]
    pub fn accessibility_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::misc::A11yState>>> {
        self.a11y.as_ref().and_then(std::sync::Weak::upgrade)
    }

    /// The `IAccessibilityServiceConnection` node a bound service receives.
    ///
    /// Registered once, lazily: the node is a dynamic (`raw_transact`-style)
    /// object, and `IAccessibilityServiceConnection` has no `raydo-aidl` table
    /// (the service-side accessibility AIDL is not in the decoded set), so it
    /// answers through [`ServiceObject::call`] with the method names it knows
    /// and a structured refusal otherwise.
    pub fn drop_accessibility_connection_node(&mut self) {
        if let Some(node) = self.a11y_connection.take() {
            self.binder_descriptors.remove(&node.0);
            self.registry.remove(node);
            self.dynamic.remove(&node.0);
        }
    }

    pub fn accessibility_connection_node(&mut self) -> BinderId {
        if let Some(binder) = self.a11y_connection {
            return binder;
        }
        let Some(state) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) else {
            return BinderId(0);
        };
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drop_connection_node = false;
        let binder = self.register_dynamic(
            crate::a11y_bind::SERVICE_CONNECTION,
            Box::new(crate::a11y_bind::A11yConnectionNode::new(state)),
        );
        self.a11y_connection = Some(binder);
        binder
    }

    /// The display's accessibility-overlay window token (`init`'s third
    /// argument). One per session, like one display.
    pub fn accessibility_window_token(&mut self) -> BinderId {
        if let Some(binder) = self.a11y_window_token {
            return binder;
        }
        let binder = self.register_aux("dev.raydo.a11y.OverlayWindowToken");
        self.a11y_window_token = Some(binder);
        binder
    }

    /// The `INotificationManager` state, when the standard set is installed.
    #[must_use]
    pub fn notification_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::declared::NotificationState>>> {
        self.notification.as_ref().map(std::sync::Arc::clone)
    }

    /// Register the `IStatusBarService` state (called by
    /// [`crate::registry::install`]).
    pub fn set_statusbar_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::declared::StatusBarState>>,
    ) {
        self.statusbar = Some(state);
    }

    /// The `IStatusBarService` state, when the standard set is installed.
    #[must_use]
    pub fn statusbar_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::declared::StatusBarState>>> {
        self.statusbar.as_ref().map(std::sync::Arc::clone)
    }

    pub fn set_uimode_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::declared::UiModeState>>,
    ) {
        self.uimode = Some(state);
    }

    /// Publish the session's `PendingIntent` delivery path (called by
    /// [`crate::registry::install`]).
    pub fn set_pending_intent_fire(&mut self, fire: FireSender) {
        self.pending_intent_fire = Some(fire);
    }

    /// The delivery path a `notifications` `tap` uses.
    #[must_use]
    pub fn pending_intent_fire(&self) -> Option<FireSender> {
        self.pending_intent_fire.as_ref().map(std::sync::Arc::clone)
    }

    /// Publish the session's one runtime-permission table (called by
    /// [`crate::registry::install`]).
    pub fn set_permission_store(
        &mut self,
        store: std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>,
    ) {
        self.permission_store = Some(store);
    }

    /// The runtime-permission table, when a standard set (or the `permissions`
    /// module) published one.
    #[must_use]
    pub fn permission_store(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>> {
        self.permission_store.as_ref().map(std::sync::Arc::clone)
    }

    /// Publish the session's one AppOps mode table.
    pub fn set_appops_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>,
    ) {
        self.appops_state = Some(state);
    }

    /// The AppOps mode table, when core or a module published one.
    #[must_use]
    pub fn appops_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>> {
        self.appops_state.as_ref().map(std::sync::Arc::clone)
    }

    /// Publish the session's activity manager (called by
    /// [`crate::registry::install`]).
    ///
    /// SYSUI2: a module that owns a **system app** acts as the server's own
    /// client, which is exactly system_server's role for
    /// `GrantPermissionsActivity` and the notification shade: it starts that
    /// app's activity for the system ([`crate::ams::AmsState::start_activity`],
    /// whose resolution queues the spawn/launch the launcher owns) and reads the
    /// result the app answered ([`crate::atms::AtmsState::system_ui_result_sink`]).
    /// Both are the session's existing state, so the module gets the same handle
    /// the peer thread uses rather than a second copy.
    pub fn set_atms(
        &mut self,
        atms: std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>,
    ) {
        self.atms = Some(atms);
    }

    /// The session's activity manager, when a standard set published one.
    #[must_use]
    pub fn atms(&self) -> Option<std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>> {
        self.atms.as_ref().map(std::sync::Arc::clone)
    }

    pub fn set_projection_state(
        &mut self,
        state: std::sync::Arc<crate::projection::ProjectionState>,
    ) {
        self.projection = Some(state);
    }

    #[must_use]
    pub fn projection_state(&self) -> Option<std::sync::Arc<crate::projection::ProjectionState>> {
        self.projection.as_ref().map(std::sync::Arc::clone)
    }

    /// Publish the session's `PackageInstaller` state.
    pub fn set_package_installer_state(
        &mut self,
        state: std::sync::Arc<std::sync::Mutex<crate::package_installer::PackageInstallerState>>,
    ) {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_delivery_wake(self.delivery_wake.clone());
        self.package_installer = Some(state);
    }

    /// The session's `PackageInstaller` state, when installed.
    #[must_use]
    pub fn package_installer_state(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::package_installer::PackageInstallerState>>> {
        self.package_installer.as_ref().map(std::sync::Arc::clone)
    }

    /// Configure the session's `PackageInstaller` staging and install paths.
    pub fn configure_package_installer(
        &self,
        config: crate::package_installer::PackageInstallerConfig,
    ) {
        if let Some(state) = self.package_installer.as_ref() {
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .configure(config);
        }
    }

    /// Drain runtime package lifecycle events produced by `PackageInstaller`.
    pub fn drain_package_lifecycle_events(
        &self,
    ) -> Vec<crate::package_installer::PackageLifecycleEvent> {
        let Some(state) = self.package_installer.as_ref() else {
            return Vec::new();
        };
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_lifecycle_events()
    }

    /// Publish the session's live window manager state (called by
    /// [`crate::registry::install_with_handles_and_insets`]).
    pub fn set_wms(&mut self, wms: std::sync::Arc<std::sync::Mutex<crate::wms::WmsState>>) {
        self.wms = Some(wms);
    }

    /// The session's live window manager state, when a standard set published one.
    #[must_use]
    pub fn wms(&self) -> Option<std::sync::Arc<std::sync::Mutex<crate::wms::WmsState>>> {
        self.wms.as_ref().map(std::sync::Arc::clone)
    }

    /// Publish the session's settings state (called by
    /// [`crate::registry::install_with_handles_and_insets`]).
    pub fn set_settings(
        &mut self,
        settings: &std::sync::Arc<std::sync::Mutex<crate::provider::SettingsState>>,
    ) {
        self.settings = Some(std::sync::Arc::downgrade(settings));
    }

    /// The session's settings state, when a standard set published one.
    #[must_use]
    pub fn settings(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::provider::SettingsState>>> {
        self.settings.as_ref().and_then(std::sync::Weak::upgrade)
    }

    /// Queue a typed host → guest command for the launcher loop to write to the
    /// owning guest process and settle to a fresh probe sample (ADR-0029,
    /// 2026-11-18 amendment — option A).
    pub fn push_guest_command(&mut self, command: GuestCommand) {
        self.guest_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(command);
    }

    /// Drain all queued host → guest commands in FIFO order.
    pub fn drain_guest_commands(&mut self) -> Vec<GuestCommand> {
        std::mem::take(
            &mut *self
                .guest_commands
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Inspect queued host → guest commands without draining them.
    #[must_use]
    pub fn pending_guest_commands(&self) -> Vec<GuestCommand> {
        self.guest_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Publish this session's WebView endpoints (WV8: the launcher binds the
    /// gate socket, so it is the one that knows the paths).
    pub fn set_webview_gate(&mut self, gate: WebviewGate) {
        self.webview_gate = Some(gate);
    }

    /// The WebView endpoints, when the launcher published them.
    #[must_use]
    pub fn webview_gate(&self) -> Option<&WebviewGate> {
        self.webview_gate.as_ref()
    }

    /// Enable the per-call trace.
    pub fn enable_trace(&mut self, sink: Box<dyn TraceSink>) {
        self.trace = Some(sink);
    }

    /// Disable the per-call trace.
    pub fn disable_trace(&mut self) -> Option<Box<dyn TraceSink>> {
        self.trace.take()
    }

    /// Number of service objects constructed so far (the lazy-construction
    /// metric).
    #[must_use]
    pub fn constructions(&self) -> u64 {
        self.constructions
    }

    /// Descriptors with a registered service.
    #[must_use]
    pub fn descriptors(&self) -> Vec<&'static str> {
        let mut v: Vec<_> = self.entries.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// Registered `ServiceManager` names.
    #[must_use]
    pub fn service_names(&self) -> Vec<&'static str> {
        let mut v: Vec<_> = self.names.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// True when `name` is registered **or** declared by a shipped module.
    ///
    /// AOSP answers this from the device's VINTF manifest
    /// (`ServiceManager::isDeclared`, `servicemanager/ServiceManager.cpp:596`):
    /// true for a service that exists on the device even while it is not
    /// running. Raydo's equivalent declaration is a module manifest's
    /// `services` list, registered here by [`Self::declare_service_name`], so
    /// `ServiceManager.isDeclared`/`waitForDeclaredService` agree with the
    /// modules the build can attach. **Intentional Raydo deviation** (no VINTF
    /// manifest exists); see the module docs and `docs/FINDINGS.md` F-0015.
    #[must_use]
    pub fn is_declared(&self, name: &str) -> bool {
        self.names.contains_key(name) || self.declared.iter().any(|declared| *declared == name)
    }

    /// Declare `name`: a shipped module can provide it even though it is not
    /// registered now (the module is `off` or not attached yet).
    pub fn declare_service_name(&mut self, name: &'static str) {
        if !self.names.contains_key(name) && !self.declared.contains(&name) {
            self.declared.push(name);
        }
    }

    /// The declared-but-not-registered names (the module-provided gaps).
    #[must_use]
    pub fn declared_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self
            .declared
            .iter()
            .copied()
            .filter(|name| !self.names.contains_key(name))
            .collect();
        names.sort_unstable();
        names
    }

    /// Fire the pending `registerForNotifications` callbacks for `name`, if it
    /// resolves now.
    ///
    /// Called from every path that gives a descriptor a `ServiceManager` name
    /// (a live module attach, an alias), so a client blocked in
    /// `ServiceManager.waitForService` gets `IServiceCallback.onRegistration`
    /// exactly when the service appears — AOSP's `ServiceManager::addService`
    /// (`servicemanager/ServiceManager.cpp:480-499`).
    fn notify_registered(&mut self, name: &str) {
        if self.notifications.is_empty() {
            return;
        }
        let Ok(Some(binder)) = self.check_service(name) else {
            return;
        };
        let (fire, keep): (Vec<PendingNotification>, Vec<PendingNotification>) =
            std::mem::take(&mut self.notifications)
                .into_iter()
                .partition(|notification| notification.name == name);
        self.notifications = keep;
        for notification in fire {
            self.deliveries
                .push(registration_delivery(notification.callback, name, binder));
        }
    }

    /// How many registration callbacks are waiting (tests and the report).
    #[must_use]
    pub fn pending_notifications(&self) -> usize {
        self.notifications.len()
    }

    /// Resolve a service-manager name to its binder, constructing the service
    /// on first request. Unknown names return `None` (Android returns `null`).
    ///
    /// A descriptor served by a **dynamic** node and no factory (the
    /// `android.gui.ISurfaceComposer` node behind `SurfaceFlinger`, W-R T2)
    /// resolves to that node's binder: `raw_transact`-served interfaces have no
    /// `raydo-aidl` table, so they are registered with
    /// [`ServiceHost::register_dynamic`] rather than a factory.
    pub fn check_service(&mut self, name: &str) -> Result<Option<BinderId>> {
        if !self.names.contains_key(name) {
            if let Some(hook) = self.service_lookup_hooks.remove(name) {
                hook(self)?;
            }
        }
        let Some(descriptor) = self.names.get(name).copied() else {
            return Ok(None);
        };
        if let Some(entry) = self.entries.get(&descriptor) {
            let binder = entry.binder;
            self.ensure(descriptor)?;
            return Ok(Some(binder));
        }
        Ok(self.binder_for_descriptor(descriptor))
    }

    /// Resolve a descriptor's binder without constructing the service.
    #[must_use]
    pub fn binder_for_descriptor(&self, descriptor: &str) -> Option<BinderId> {
        self.entries
            .get(descriptor)
            .map(|e| e.binder)
            .or_else(|| self.aux.get(descriptor).copied())
            .or_else(|| {
                // A dynamically registered node (e.g. the `IWindowSession` the
                // `window` service's `openSession` answers, W1).
                self.binder_descriptors
                    .iter()
                    .find(|(id, d)| **d == descriptor && self.dynamic.contains_key(id))
                    .map(|(id, _)| BinderId(*id))
            })
    }

    /// The descriptor a binder handle was registered under.
    #[must_use]
    pub fn descriptor_of(&self, binder: BinderId) -> Option<&'static str> {
        self.binder_descriptors.get(&binder.0).copied()
    }

    /// The `IContentProvider` binder for `authority`, plus the structured record
    /// of the lookup (a miss is `holder = null`, exactly what Android returns).
    ///
    /// This is the seam a service object uses to materialise a
    /// `ContentProviderHolder`; the registry itself lives in
    /// [`crate::provider::ProviderRegistry`].
    #[must_use]
    pub fn provider_lookups(&mut self) -> Vec<crate::provider::ProviderLookup> {
        let Ok(object) = self.ensure("android.app.IActivityManager") else {
            return Vec::new();
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(crate::atms::AtmsService::provider_lookups)
            .unwrap_or_default()
    }

    /// Construct the service for `descriptor` if it is not built yet.
    pub fn ensure(&mut self, descriptor: &'static str) -> Result<&mut dyn ServiceObject> {
        let needs = match self.entries.get(descriptor) {
            Some(e) => e.object.is_none(),
            None => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: descriptor.to_string(),
                    code: 0,
                    method: "<service not registered>".into(),
                })
            }
        };
        if needs {
            let factory = self
                .entries
                .get(descriptor)
                .map(|e| Arc::clone(&e.factory))
                .ok_or_else(|| ServiceError::Internal("entry vanished".into()))?;
            let binder = self.entries[descriptor].binder;
            let wiring = Wiring {
                self_binder: binder,
                controller: self
                    .aux
                    .get("android.app.IActivityClientController")
                    .copied()
                    .unwrap_or(BinderId(0)),
                content_provider: self
                    .aux
                    .get("android.content.IContentProvider")
                    .copied()
                    .unwrap_or(BinderId(0)),
                package_installer: self
                    .aux
                    .get("android.content.pm.IPackageInstaller")
                    .copied()
                    .unwrap_or(BinderId(0)),
                nodes: self.nodes.clone(),
                guest_commands: Arc::clone(&self.guest_commands),
                guest_clock_offset_ms: Arc::clone(&self.guest_clock_offset_ms),
            };
            let object = factory(wiring);
            self.constructions += 1;
            if let Some(e) = self.entries.get_mut(descriptor) {
                e.object = Some(object);
            }
        }
        Ok(self
            .entries
            .get_mut(descriptor)
            .and_then(|e| e.object.as_mut())
            .map(Box::as_mut)
            .expect("service object was just constructed"))
    }

    /// The service object of a **dynamic** node, for a module that configures a
    /// node another module (`core`) published.
    ///
    /// ADR-0029's `as_any_mut` seam is "the host configures a specific service".
    /// `ensure` only walks the lazy `entries` table; a `raw_transact`-served node
    /// (`android.gui.*`, e.g. `sensorservice`) lives in `dynamic`. The `sensors`
    /// module takes the node `core` published and installs its feed into it, so
    /// the binder an app already holds keeps working (a hot attach must not
    /// invalidate a proxy).
    pub fn dynamic_object_mut(
        &mut self,
        descriptor: &str,
    ) -> Option<&mut (dyn ServiceObject + 'static)> {
        let binder = self.binder_for_descriptor(descriptor)?;
        self.dynamic.get_mut(&binder.0).map(Box::as_mut)
    }

    /// The ATMS attach record, if the activity service has one (T-43 re-seed).
    #[must_use]
    pub fn attached_process(&mut self) -> Option<(u64, i64, String)> {
        let object = self.ensure("android.app.IActivityManager").ok()?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .and_then(|s| s.attached_process())
    }

    /// Re-create the `attachApplication` record in a fresh host after a
    /// snapshot restore, so the restored framework's `finishAttachApplication`
    /// finds its process (T-43).
    pub fn seed_attached_process(
        &mut self,
        app_thread: u64,
        seq: i64,
        package: &str,
    ) -> Result<()> {
        let object = self.ensure("android.app.IActivityManager")?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity service is not an AtmsService".into())
            })?;
        service.seed_attach(app_thread, seq, package);
        Ok(())
    }

    /// SYSUI3A: name the session's primary process (tag 0).
    ///
    /// Stock AMS's `ProcessRecord` is created by `startProcessLocked` with the
    /// process name; Raydo's primary process is started by the **launcher**, so
    /// the launcher (the only component that knows the session package) is the
    /// one that records the name. `attachApplication` carries no package, so
    /// without this the primary record stayed unnamed and
    /// `Peer::package_of(0)` could not find the launch a `startActivity` into the
    /// already-running primary had recorded (the notification shade's row tap).
    /// Returns whether the activity service took the name.
    pub fn seed_primary_package(&mut self, package: &str) -> bool {
        let Ok(object) = self.ensure("android.app.IActivityTaskManager") else {
            return false;
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(|service| service.set_primary_package(package))
            .unwrap_or(false)
    }

    /// Name the session's primary launcher activity `(package, class)` so an
    /// adopted tag-0 activity token can be registered in AMS's task stack for
    /// later `NEW_TASK` / Launcher resume switches.
    pub fn seed_primary_activity(&mut self, package: &str, class: &str) -> bool {
        let Ok(object) = self.ensure("android.app.IActivityTaskManager") else {
            return false;
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(|service| service.set_primary_activity(package, class))
            .unwrap_or(false)
    }

    /// Host-initiated HOME key launch (`ACTION_MAIN` + `CATEGORY_HOME` with
    /// `FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_RESET_TASK_IF_NEEDED`).
    /// Fails honestly when no installed activity answers `CATEGORY_HOME`.
    pub fn launch_home(&mut self) -> Result<i32> {
        let object = self.ensure("android.app.IActivityTaskManager")?;
        let atms = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or(ServiceError::Internal(
                "IActivityTaskManager is not AtmsService".into(),
            ))?;
        atms.launch_home()
    }

    /// Force-stop the package: clear its runtime state, mark it stopped and
    /// queue its process kill.
    pub fn force_stop_package(&mut self, package: &str) -> Result<()> {
        let state = if let Some(atms) = self.atms() {
            atms
        } else {
            self.synthetic_atms_state().ok_or(ServiceError::Internal(
                "force_stop_package needs the activity task manager".into(),
            ))?
        };
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .force_stop_package(package);
        Ok(())
    }

    /// Whether any installed activity in this session answers `ACTION_MAIN` +
    /// `CATEGORY_HOME`.
    #[must_use]
    pub fn has_home_activity(&mut self) -> bool {
        let Ok(object) = self.ensure("android.app.IActivityTaskManager") else {
            return false;
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .is_some_and(|atms| atms.has_home_activity())
    }

    /// The dynamic receiver registrations `IActivityManager`
    /// (`registerReceiver[WithFeature]`) has recorded, with the decoded
    /// `IntentFilter` facts (W28). Oldest first.
    #[must_use]
    pub fn receiver_registrations(&mut self) -> Vec<crate::atms::ReceiverRegistration> {
        let Ok(object) = self.ensure("android.app.IActivityManager") else {
            return Vec::new();
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(crate::atms::AtmsService::receiver_registrations)
            .unwrap_or_default()
    }

    /// Mirror a **guest** dynamic receiver registration into the session's
    /// host-side AMS state.
    ///
    /// The guest's `registerReceiver` is served by the runtime's AMS state
    /// (`ams_java`), while a broadcast the **system** originates — a module
    /// `control` op, and a fired `PendingIntent` whose sender record is
    /// host-side — is delivered through [`Self::broadcast_intent`]'s state. Both
    /// registers live in the same session; without this mirror the host-side
    /// matcher saw no dynamic receiver, so a scripted fix/SMS fired from a
    /// module reached nobody. The guest's own `broadcastIntent` keeps using the
    /// runtime state, so a receiver is never delivered twice.
    pub fn mirror_dynamic_receiver(
        &mut self,
        receiver: u64,
        actions: Vec<String>,
        categories: Vec<String>,
        flags: i32,
    ) -> Result<()> {
        let object = self.ensure("android.app.IActivityManager")?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity service is not an AtmsService".into())
            })?;
        service.register_receiver(receiver, "", actions, categories, flags);
        Ok(())
    }

    /// Drop a mirrored registration when the guest unregisters it.
    pub fn mirror_unregister_receiver(&mut self, receiver: u64) -> Result<bool> {
        let object = self.ensure("android.app.IActivityManager")?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity service is not an AtmsService".into())
            })?;
        Ok(service.unregister_receiver(receiver))
    }

    /// Publish (or withdraw) one `PackageManager.hasSystemFeature` answer.
    ///
    /// A host with no package manager has no `hasSystemFeature` that could
    /// disagree with the attached set (the conformance kit attaches a module to
    /// an otherwise empty host); every real session attaches `core`, which
    /// registers the package manager, before any other module.
    pub fn set_system_feature(&mut self, name: &str, enabled: bool) -> Result<()> {
        if !self
            .entries
            .contains_key("android.content.pm.IPackageManager")
        {
            return Ok(());
        }
        let object = self.ensure("android.content.pm.IPackageManager")?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())
            .ok_or_else(|| ServiceError::Internal("package service is not a PmsService".into()))?;
        service.set_system_feature(name, enabled)
    }

    /// Queue a `system -> app` delivery a module produced outside a binder
    /// transaction (a scripted call-state event, an authentication result).
    ///
    /// The peer thread drains [`ServiceHost::take_deliveries`] after a control
    /// request, so a module's `control` can reach the app without waiting for
    /// the app to call back in.
    pub fn queue_delivery(&mut self, delivery: PendingDelivery) {
        self.deliveries.push(delivery);
    }

    /// Take one strong reference on `id` (a service stored the binder).
    ///
    /// Returns the new count. Two kinds of id can be referenced:
    ///
    /// * a handle the [`BinderRegistry`] knows (a local node, a proxy); and
    /// * a **guest** binder (`GUEST_BINDER_TAG`, the peer's `JAVA_TAG`), which
    ///   is the shape every callback reaches a module as. The registry does not
    ///   have to know it: the driver owns those nodes, and rooting them is
    ///   exactly what the reference is for.
    ///
    /// A null id is refused (`0`), and so is an unknown host-local id: a
    /// reference to a handle the host cannot name would be a reference to
    /// nothing.
    pub fn retain_binder(&mut self, id: BinderId) -> u32 {
        if id.0 == 0 || (!self.registry.contains(id) && id.0 & GUEST_BINDER_TAG == 0) {
            return 0;
        }
        let count = self.refs.entry(id.0).or_insert(0);
        *count = count.saturating_add(1);
        *count
    }

    /// Drop one strong reference. At zero the binder is queued for release, so
    /// the peer tells the driver to unroot the node (`F_REF` release →
    /// `BR_RELEASE` + `BR_DECREFS`). Returns the remaining count.
    pub fn release_binder(&mut self, id: BinderId) -> u32 {
        let Some(count) = self.refs.get_mut(&id.0) else {
            // Nothing was held: a release for a reference the host never took
            // must not tell the driver to unroot a node the guest may still be
            // using (`retain` refused, `release` silently ignored).
            return 0;
        };
        *count = count.saturating_sub(1);
        let remaining = *count;
        if remaining == 0 {
            self.refs.remove(&id.0);
            if !self.released_binders.contains(&id) {
                self.released_binders.push(id);
            }
        }
        remaining
    }

    /// Host-held reference count of `id` (diagnostics and tests).
    #[must_use]
    pub fn held_refs(&self, id: BinderId) -> u32 {
        self.refs.get(&id.0).copied().unwrap_or(0)
    }

    /// Every binder the host currently holds a strong reference on.
    ///
    /// A process teardown releases exactly the ones its own driver exported
    /// (the peer filters by owner tag), so the table never outlives a process.
    #[must_use]
    pub fn held_ref_ids(&self) -> Vec<BinderId> {
        let mut ids: Vec<BinderId> = self.refs.keys().map(|id| BinderId(*id)).collect();
        ids.sort_unstable_by_key(|b| b.0);
        ids
    }

    /// Binders whose last host reference was dropped since the last call.
    #[must_use]
    pub fn take_released_binders(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released_binders)
    }

    /// Deliver a broadcast the **host** originates (a module's control op).
    ///
    /// Goes through the session's own `IActivityManager` state, so the same
    /// dynamic receivers a guest broadcast reaches get it, and queues the
    /// resulting `IIntentReceiver.performReceive` deliveries. A broadcast the
    /// app registered no receiver for is not an error (Android's own rule); the
    /// matched count says what happened.
    pub fn broadcast_intent(&mut self, intent: &crate::ams::IntentFacts) -> Result<i32> {
        self.broadcast_from(&crate::ams::BroadcastSender::system(), intent)
            .map(|outcome| outcome.matched)
    }

    /// Deliver a broadcast with an authenticated sender from a host module.
    pub(crate) fn broadcast_from(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
    ) -> Result<BroadcastOutcome> {
        self.broadcast_from_with_required_permissions(sender, intent, &[])
    }

    /// Deliver a broadcast with an authenticated sender and required receiver
    /// permissions.
    pub(crate) fn broadcast_from_with_required_permissions(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
        required_permissions: &[String],
    ) -> Result<BroadcastOutcome> {
        let object = self.ensure("android.app.IActivityManager")?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity service is not an AtmsService".into())
            })?;
        let injected =
            service.inject_broadcast_from_with_permissions(sender, intent, required_permissions)?;
        let matched = injected.matched;
        let dynamic_queued = injected.deliveries.len() as i32;
        self.deliveries.extend(injected.deliveries);
        let manifest_deliveries = self.encode_manifest_receiver_deliveries(injected.manifest_receivers);
        let manifest_queued = (manifest_deliveries.len() + injected.waiting) as i32;
        self.deliveries.extend(manifest_deliveries);
        Ok(BroadcastOutcome {
            matched,
            queued: dynamic_queued + manifest_queued,
        })
    }

    pub(crate) fn broadcast_from_strict(
        &mut self,
        sender: &crate::ams::BroadcastSender,
        intent: &crate::ams::IntentFacts,
    ) -> Result<StrictBroadcastOutcome> {
        let (candidates, atms) = {
            let object = self.ensure("android.app.IActivityManager")?;
            let service = object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
                .ok_or_else(|| {
                    ServiceError::Internal("activity service is not an AtmsService".into())
                })?;
            let candidates = service.inject_broadcast_from_candidates(sender, intent)?;
            (candidates, service.shared_state())
        };
        let (processes, manifest_threads) = {
            let state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let processes = state.processes.clone();
            let manifest_threads = candidates
                .manifest
                .iter()
                .chain(&candidates.waiting)
                .map(|receiver| state.attached_thread_for_package(&receiver.package))
                .collect::<Vec<_>>();
            (processes, manifest_threads)
        };
        let mut deliveries = Vec::new();
        let mut targets = Vec::new();
        let owner_tags = candidates
            .dynamic
            .iter()
            .map(|receiver| self.binder_owner(BinderId(receiver.receiver)))
            .collect::<Vec<_>>();
        for (receiver, owner_tag) in candidates.dynamic.iter().zip(owner_tags) {
            let binder = receiver.receiver;
            if binder == 0 || binder & GUEST_BINDER_TAG == 0 {
                continue;
            }
            let tag = owner_tag.unwrap_or_else(|| crate::atms::process_tag_of(binder));
            let Some(process) = strict_attached_process(
                &processes,
                tag,
                &receiver.owner_package,
                receiver.owner_uid,
            ) else {
                continue;
            };
            let Ok(delivery) = receiver.receiver_delivery() else {
                continue;
            };
            let uid = if receiver.owner_uid != 0 {
                i32::try_from(receiver.owner_uid).unwrap_or(process.uid)
            } else {
                process.uid
            };
            let package = if receiver.owner_package.is_empty() {
                process.package_name.clone()
            } else {
                receiver.owner_package.clone()
            };
            deliveries.push(delivery);
            targets.push(StrictDeliveryReceipt {
                uid,
                package,
                tag: process.tag,
            });
        }
        let ready = candidates.manifest.len();
        let manifest = candidates.manifest.into_iter().chain(candidates.waiting);
        for (index, (receiver, thread)) in manifest.zip(manifest_threads).enumerate() {
            let process = thread
                .filter(|thread| *thread != 0 && thread & GUEST_BINDER_TAG != 0)
                .and_then(|thread| {
                    processes.iter().find(|process| {
                        process.app_thread == Some(thread)
                            && process_matches_strict(process, &receiver.package, receiver.owner_uid)
                    })
                });
            let delivery = process
                .filter(|_| index < ready)
                .and_then(|process| process.app_thread)
                .and_then(|thread| self.manifest_delivery_for_thread(&receiver, thread));
            if index < ready && delivery.is_none() {
                atms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .ams
                    .manifest_receiver_undelivered(&receiver);
                continue;
            }
            let Some(process) = process else {
                continue;
            };
            let uid = if receiver.owner_uid != 0 {
                i32::try_from(receiver.owner_uid).unwrap_or(process.uid)
            } else {
                process.uid
            };
            let package = if receiver.package.is_empty() {
                process.package_name.clone()
            } else {
                receiver.package.clone()
            };
            deliveries.extend(delivery);
            targets.push(StrictDeliveryReceipt {
                uid,
                package,
                tag: process.tag,
            });
        }
        let matched = i32::try_from(targets.len()).unwrap_or(i32::MAX);
        self.deliveries.extend(deliveries);
        Ok(StrictBroadcastOutcome { matched, targets })
    }

    #[must_use]
    pub fn has_activity_manager(&self) -> bool {
        self.atms.is_some() || self.entries.contains_key("android.app.IActivityManager")
    }

    pub fn set_sticky_broadcast(&mut self, intent: crate::ams::IntentFacts) -> Result<()> {
        let atms = if let Some(atms) = self.atms.clone() {
            atms
        } else {
            let object = self.ensure("android.app.IActivityManager")?;
            let service = object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
                .ok_or_else(|| {
                    ServiceError::Internal("activity service is not an AtmsService".into())
                })?;
            service.shared_state()
        };
        atms.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ams
            .set_sticky_broadcast(intent);
        Ok(())
    }

    pub fn remove_sticky_broadcast(&mut self, action: &str) -> Result<bool> {
        let atms = if let Some(atms) = self.atms.clone() {
            atms
        } else {
            let object = self.ensure("android.app.IActivityManager")?;
            let service = object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
                .ok_or_else(|| {
                    ServiceError::Internal("activity service is not an AtmsService".into())
                })?;
            service.shared_state()
        };
        let removed = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ams
            .remove_sticky_broadcast(action);
        Ok(removed)
    }

    /// Re-point the in-process package manager at `apk_path`.    ///
    /// `ServiceHost::standard()` seeds the PMS with the `hello-views` fixture;
    /// the runtime calls this before boot so the framework's
    /// `getApplicationInfo(<launched package>)` resolves the real APK instead
    /// of raising `unknown service name <package>`. Returns an error (never a
    /// silent no-op) when the package service is missing or mistyped.
    pub fn install_package_from_apk(&mut self, apk_path: &std::path::Path) -> Result<()> {
        self.install_package_from_apk_as(apk_path, None)
    }

    /// The same install, publishing `guest_source_dir` as the APK's
    /// `sourceDir`/`publicSourceDir` (the path the confined guest can open).
    pub fn install_package_from_apk_as(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
    ) -> Result<()> {
        let service = self.pms_mut()?;
        service.set_package_from_apk_as(apk_path, guest_source_dir)
    }

    /// Install the primary package from a base APK plus split APKs with guest paths.
    pub fn install_package_from_apks_as(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
        splits: &[(std::path::PathBuf, String)],
    ) -> Result<()> {
        let service = self.pms_mut()?;
        service.set_package_from_apks_as(apk_path, guest_source_dir, splits)
    }

    /// Install the primary package with the session ABI policy and native layout.
    pub fn install_package_from_apks_as_with_layout(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
        splits: &[(std::path::PathBuf, String)],
        policy: &raydo_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
    ) -> Result<()> {
        let service = self.pms_mut()?;
        service.set_package_from_apks_as_with_layout(
            apk_path,
            guest_source_dir,
            splits,
            policy,
            layout,
        )
    }

    /// MPROC1: install an **additional** package into this session's package
    /// manager (the launched APK stays installed) and return its uid.
    pub fn install_extra_package_from_apk_as(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
    ) -> Result<i32> {
        let service = self.pms_mut()?;
        service.install_extra_package_from_apk_as(apk_path, guest_source_dir, guest_native_lib_dir)
    }

    /// Install an additional package with split APKs into this session's package manager.
    pub fn install_extra_package_from_apks_as(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(std::path::PathBuf, String)],
    ) -> Result<i32> {
        let service = self.pms_mut()?;
        service.install_extra_package_from_apks_as(
            apk_path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
        )
    }

    /// Install an extra package with the session ABI policy and native layout.
    pub fn install_extra_package_from_apks_as_with_layout(
        &mut self,
        apk_path: &std::path::Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(std::path::PathBuf, String)],
        policy: &raydo_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
    ) -> Result<i32> {
        let service = self.pms_mut()?;
        service.install_extra_package_from_apks_as_with_layout(
            apk_path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
            policy,
            layout,
        )
    }

    /// Mark an installed package as a privileged system app and grant its permissions.
    pub fn mark_privileged_system_package(
        &mut self,
        package: &str,
        perms: &[&str],
    ) -> Result<bool> {
        let service = self.pms_mut()?;
        let state = service.shared_state();
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.mark_privileged_system_package(package, perms))
    }

    fn synthetic_atms_state(
        &mut self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>> {
        if let Some(atms) = self.atms.as_ref() {
            return Some(std::sync::Arc::clone(atms));
        }
        let object = self.ensure("android.app.IActivityTaskManager").ok()?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(|service| service.shared_state())
    }

    fn synthetic_rejected(error: ServiceError) -> ServiceError {
        match error {
            ServiceError::ModuleRejected { .. } => error,
            ServiceError::BadRequest { detail, .. } => ServiceError::ModuleRejected {
                module: crate::modules::gms::MODULE_ID,
                detail,
            },
            other => ServiceError::ModuleRejected {
                module: crate::modules::gms::MODULE_ID,
                detail: other.to_string(),
            },
        }
    }

    /// Install the synthetic host package in PMS and seed its manifest in ATMS.
    pub fn install_synthetic_package(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
    ) -> Result<i32> {
        let missing = || ServiceError::ModuleRejected {
            module: crate::modules::gms::MODULE_ID,
            detail: "requires the session package manager and activity task manager".into(),
        };
        let pms = self.pms_state().ok_or_else(missing)?;
        let atms = self.synthetic_atms_state().ok_or_else(missing)?;
        let uid = {
            let state = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .synthetic_install_uid(manifest)
                .map_err(Self::synthetic_rejected)?
        };
        {
            let state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .ams
                .manifests
                .check_synthetic_manifest(manifest, uid)
                .map_err(Self::synthetic_rejected)?;
        }
        {
            let mut state = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .install_synthetic_with_uid(manifest, uid)
                .map_err(Self::synthetic_rejected)?;
        }
        let atms_result = {
            let mut state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .ams
                .manifests
                .add_synthetic_manifest(manifest, uid)
                .map_err(Self::synthetic_rejected)
        };
        if let Err(error) = atms_result {
            let mut state = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = state.remove_synthetic(&manifest.package, uid);
            return Err(error);
        }
        Ok(uid)
    }

    /// Remove only the owned synthetic package record and manifest seed.
    pub fn remove_synthetic_package(&mut self, package: &str, uid: i32) -> bool {
        let removed_pms = self
            .pms_state()
            .map(|pms| {
                pms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove_synthetic(package, uid)
            })
            .unwrap_or(false);
        let removed_atms = self
            .synthetic_atms_state()
            .map(|atms| {
                atms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .ams
                    .manifests
                    .remove_package_if_uid(package, uid)
            })
            .unwrap_or(false);
        removed_pms || removed_atms
    }

    /// Drop host-owned synthetic bind records, queued callbacks and connection refs.
    pub fn clear_host_owned_binds_for(&mut self, package: &str) {
        let Some(state) = self.atms() else {
            return;
        };
        let (removed, released) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = state.ams.host_services.clear_host_owned(package);
            let released: Vec<u64> = removed
                .iter()
                .copied()
                .filter(|connection| !state.ams.host_services.holds_connection(*connection))
                .collect();
            (removed, released)
        };
        if !removed.is_empty() {
            self.deliveries.retain(|delivery| {
                !removed
                    .iter()
                    .any(|connection| BinderId(*connection) == delivery.target)
            });
        }
        for connection in released {
            self.release_binder(BinderId(connection));
        }
    }

    /// Remove a hot-detached extra system package from both PMS and ATMS
    /// (`ManifestDb`).
    pub fn remove_extra_package(&mut self, package: &str) -> bool {
        let removed_pms = self
            .pms_mut()
            .map(|pms| pms.remove_package(package))
            .unwrap_or(false);
        let removed_atms = self
            .ensure("android.app.IActivityTaskManager")
            .ok()
            .and_then(|obj| {
                obj.as_any_mut()
                    .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            })
            .map(|atms| atms.remove_manifest_package(package))
            .unwrap_or(false);
        removed_pms || removed_atms
    }

    /// Attach the session's shared `CapabilityPromptState` (called by
    /// `registry::install_with_handles_and_insets`).
    pub fn set_capability_prompts(
        &mut self,
        prompts: std::sync::Arc<
            std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>,
        >,
    ) {
        self.prompts = Some(prompts);
    }

    /// Shared handle to the session's `CapabilityPromptState`, if wired.
    #[must_use]
    pub fn capability_prompts(
        &self,
    ) -> Option<
        std::sync::Arc<std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>>,
    > {
        self.prompts.clone()
    }

    /// Replay a previously missed intent saved by `CapabilityPromptState`
    /// through ATMS once the needed module (e.g. `system.settings`) is attached.
    pub fn replay_saved_intent(&mut self, intent_id: u64) -> Result<i32> {
        let object = self.ensure("android.app.IActivityTaskManager")?;
        let atms = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity task service is not an AtmsService".into())
            })?;
        atms.replay_saved_intent(intent_id)
    }

    /// Attach the session's shared `PickerRegistry` (`content://com.raydo.picker/...`).
    pub fn set_picker_registry(
        &mut self,
        picker: std::sync::Arc<std::sync::Mutex<crate::picker_provider::PickerRegistry>>,
    ) {
        self.picker = Some(picker);
    }

    /// Shared handle to the session's `PickerRegistry`, if wired.
    #[must_use]
    pub fn picker_registry(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::picker_provider::PickerRegistry>>> {
        self.picker.clone()
    }

    /// Attach the session's shared storage state.
    pub fn set_shared_storage(
        &mut self,
        shared: std::sync::Arc<std::sync::Mutex<crate::shared_storage::SharedStorage>>,
    ) {
        self.shared_storage = Some(shared);
    }

    /// Shared handle to the session's shared storage state, if wired.
    #[must_use]
    pub fn shared_storage(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<crate::shared_storage::SharedStorage>>> {
        self.shared_storage.clone()
    }

    pub fn shell_content(
        &mut self,
        verb: &str,
        uri: &str,
        projection: Option<&[String]>,
        selection: Option<&str>,
        binds: &[(String, String)],
    ) -> Result<String> {
        let format_cursor = |cursor: crate::cursor::CursorResult| -> String {
            if cursor.rows.is_empty() {
                return "No result found.\n".to_string();
            }
            let mut out = String::new();
            for (idx, row) in cursor.rows.iter().enumerate() {
                out.push_str(&format!("Row: {idx} "));
                for (c_idx, col) in cursor.columns.iter().enumerate() {
                    if c_idx > 0 {
                        out.push_str(", ");
                    }
                    let val = match row.get(c_idx) {
                        Some(crate::cursor::Field::Null) | None => "NULL".to_string(),
                        Some(crate::cursor::Field::Long(n)) => n.to_string(),
                        Some(crate::cursor::Field::Double(f)) => f.to_string(),
                        Some(crate::cursor::Field::Text(s)) => {
                            s.trim_end_matches('\0').to_string()
                        }
                        Some(crate::cursor::Field::Blob(b)) => format!("<blob {} bytes>", b.len()),
                    };
                    out.push_str(&format!("{col}={val}"));
                }
                out.push('\n');
            }
            out
        };
        let mut values = crate::shared_storage::Values::new();
        for (k, v) in binds {
            values.insert(k.clone(), v.clone());
        }
        if uri.starts_with("content://media") {
            let Some(shared) = self.shared_storage.as_ref() else {
                return Err(ServiceError::BadRequest {
                    interface: "content".into(),
                    method: verb.into(),
                    detail: "shared storage is not wired".into(),
                });
            };
            return match verb {
                "query" => Ok(format_cursor(crate::media_provider::shell_query_media(
                    shared, uri, projection, selection,
                )?)),
                "update" => {
                    let _ = crate::media_provider::shell_update_media(
                        shared, uri, &values, selection,
                    )?;
                    Ok(String::new())
                }
                _ => Err(ServiceError::BadRequest {
                    interface: "content".into(),
                    method: verb.into(),
                    detail: format!("unsupported content verb {verb}"),
                }),
            };
        }
        Err(ServiceError::BadRequest {
            interface: "content".into(),
            method: verb.into(),
            detail: format!("unsupported content URI {uri}"),
        })
    }

    /// Deliver a host-initiated deep link (`ACTION_VIEW`) through ATMS to a
    /// matching installed activity, failing honestly with `START_NOT_FOUND`
    /// when no activity matches.
    pub fn open_url(
        &mut self,
        url: &str,
        package: Option<&str>,
        mime_type: Option<&str>,
        flags: i32,
    ) -> Result<crate::ams::OpenUrlOutcome> {
        let object = self.ensure("android.app.IActivityTaskManager")?;
        let atms = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity task service is not an AtmsService".into())
            })?;
        atms.open_url(url, package, mime_type, flags)
    }

    /// `am start` into the running session.
    pub fn start_activity_from_shell(
        &mut self,
        intent: &crate::ams::IntentFacts,
    ) -> Result<std::result::Result<crate::ams::ShellStartOutcome, crate::ams::ShellStartError>>
    {
        self.atms_service()?.start_activity_from_shell(intent)
    }

    /// `am broadcast`: send `intent` as the adb shell uid. Returns the matched and
    /// queued receiver counts and one line per receiver the checks skipped.
    pub fn broadcast_from_shell(
        &mut self,
        intent: &crate::ams::IntentFacts,
    ) -> Result<(i32, i32, Vec<String>)> {
        let before = self.atms_service()?.broadcast_skips_since(0).len();
        let sender = crate::ams::BroadcastSender {
            uid: crate::ams::SHELL_UID,
            package: "com.android.shell".into(),
        };
        let outcome = self.broadcast_from(&sender, intent)?;
        let skipped = self.atms_service()?.broadcast_skips_since(before);
        Ok((outcome.matched, outcome.queued, skipped))
    }

    /// `dumpsys activity`'s facts: the live activities of every task, front first.
    pub fn activity_stack(&mut self) -> Result<Vec<(i32, Vec<(String, String)>)>> {
        Ok(self.atms_service()?.activity_stack())
    }

    /// Return the session's current night mode label for `cmd uimode night`.
    pub fn shell_uimode_night(&mut self) -> Result<&'static str> {
        let mode = self.atms_service()?.night_mode();
        Ok(match mode {
            crate::declared::MODE_NIGHT_YES => "yes",
            crate::declared::MODE_NIGHT_AUTO => "auto",
            crate::declared::MODE_NIGHT_CUSTOM => "custom_schedule",
            _ => "no",
        })
    }

    pub fn shell_uimode(&mut self, request: &serde_json::Value) -> Result<String> {
        let args: Vec<&str> = request
            .get("args")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
            .unwrap_or_default();
        let Some(uimode) = self.uimode.clone() else {
            return Err(ServiceError::Internal("no uimode state".into()));
        };
        let settings = self.settings();
        let persist = |st: &crate::declared::UiModeState| {
            if st.car_mode_enabled {
                return;
            }
            if let Some(settings) = &settings {
                let mut s = settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                s.put(
                    crate::provider::Namespace::Secure,
                    "ui_night_mode",
                    &st.night_mode.to_string(),
                );
                s.put(
                    crate::provider::Namespace::Secure,
                    "ui_night_mode_custom_type",
                    &st.custom_night_mode_type.to_string(),
                );
                s.put(
                    crate::provider::Namespace::Secure,
                    "dark_theme_custom_start_time",
                    &st.custom_start_us.to_string(),
                );
                s.put(
                    crate::provider::Namespace::Secure,
                    "dark_theme_custom_end_time",
                    &st.custom_end_us.to_string(),
                );
            }
        };
        let (out, changed_ui_mode) = match args.as_slice() {
            ["night"] => {
                let st = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let label = match st.night_mode {
                    crate::declared::MODE_NIGHT_YES => "yes",
                    crate::declared::MODE_NIGHT_AUTO => "auto",
                    crate::declared::MODE_NIGHT_CUSTOM => {
                        if st.custom_night_mode_type == crate::declared::MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
                            "custom_bedtime"
                        } else {
                            "custom_schedule"
                        }
                    }
                    _ => "no",
                };
                (format!("Night mode: {label}\n"), None)
            }
            ["night", val] => {
                let (mode, custom_type, label) = match *val {
                    "yes" => (
                        crate::declared::MODE_NIGHT_YES,
                        crate::declared::MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
                        "yes",
                    ),
                    "no" => (
                        crate::declared::MODE_NIGHT_NO,
                        crate::declared::MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
                        "no",
                    ),
                    "auto" => (
                        crate::declared::MODE_NIGHT_AUTO,
                        crate::declared::MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
                        "auto",
                    ),
                    "custom_schedule" => (
                        crate::declared::MODE_NIGHT_CUSTOM,
                        crate::declared::MODE_NIGHT_CUSTOM_TYPE_SCHEDULE,
                        "custom_schedule",
                    ),
                    "custom_bedtime" => (
                        crate::declared::MODE_NIGHT_CUSTOM,
                        crate::declared::MODE_NIGHT_CUSTOM_TYPE_BEDTIME,
                        "custom_bedtime",
                    ),
                    other => {
                        return Err(ServiceError::BadRequest {
                            interface: "uimode".into(),
                            method: "night".into(),
                            detail: format!("unknown night mode: {other}"),
                        });
                    }
                };
                let mut st = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.set_night_mode(mode);
                st.custom_night_mode_type = custom_type;
                persist(&st);
                let ui_mode = st.ui_mode();
                (format!("Night mode: {label}\n"), Some(ui_mode))
            }
            ["time", which @ ("start" | "end"), raw] => {
                let parts: Vec<&str> = raw.split(':').collect();
                let (h, m, s) = match parts.as_slice() {
                    [h, m] => (h.parse::<i64>().ok(), m.parse::<i64>().ok(), Some(0i64)),
                    [h, m, s] => (h.parse::<i64>().ok(), m.parse::<i64>().ok(), s.parse::<i64>().ok()),
                    _ => (None, None, None),
                };
                let (Some(h), Some(m), Some(s)) = (h, m, s) else {
                    return Err(ServiceError::BadRequest {
                        interface: "uimode".into(),
                        method: "time".into(),
                        detail: format!("bad time: {raw}"),
                    });
                };
                let us = (h * 3600 + m * 60 + s) * 1_000_000;
                let mut st = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if *which == "start" {
                    st.custom_start_us = us;
                } else {
                    st.custom_end_us = us;
                }
                persist(&st);
                (format!("Night mode custom {which} time: {raw}\n"), None)
            }
            ["car"] => {
                let st = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let label = if st.car_mode_enabled { "yes" } else { "no" };
                (format!("Car mode: {label}\n"), None)
            }
            ["car", val @ ("yes" | "no")] => {
                let mut st = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if *val == "yes" {
                    st.car_mode_priorities.entry(0).or_insert_with(String::new);
                } else {
                    st.car_mode_priorities.remove(&0);
                }
                st.car_mode_enabled = !st.car_mode_priorities.is_empty();
                let mode = st.night_mode;
                st.set_night_mode(mode);
                (format!("Car mode: {val}\n"), Some(st.ui_mode()))
            }
            _ => {
                return Err(ServiceError::BadRequest {
                    interface: "uimode".into(),
                    method: "shell".into(),
                    detail: format!("unsupported uimode args: {args:?}"),
                });
            }
        };
        if let Some(ui_mode) = changed_ui_mode {
            let threads: Vec<u64> = self
                .atms
                .as_ref()
                .and_then(|state| state.lock().ok())
                .map(|state| {
                    state
                        .processes
                        .iter()
                        .filter_map(|p| p.app_thread)
                        .filter(|&t| t != 0)
                        .collect()
                })
                .unwrap_or_default();
            for thread in threads {
                if let Ok(delivery) = crate::client_transaction::configuration_change_delivery(
                    BinderId(thread),
                    ui_mode,
                ) {
                    self.deliveries.push(delivery);
                }
            }
        }
        Ok(out)
    }

    /// `settings get|put|delete|list` on the session's settings provider state.
    /// `Ok(None)` is an unset key. A put bumps the generation the framework's
    /// settings cache checks; content observers are not notified.
    pub fn shell_settings(
        &mut self,
        verb: &str,
        namespace: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<String>> {
        let refused = |detail: String| ServiceError::BadRequest {
            interface: "settings".into(),
            method: verb.to_string(),
            detail,
        };
        let namespace = match namespace {
            "global" => crate::provider::Namespace::Global,
            "secure" => crate::provider::Namespace::Secure,
            "system" => crate::provider::Namespace::System,
            other => return Err(refused(format!("unknown namespace {other:?}"))),
        };
        let settings = self
            .settings()
            .ok_or_else(|| ServiceError::Internal("no settings provider state".into()))?;
        let result = {
            let mut settings = settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match (verb, value) {
                ("get", _) => Ok(settings.get(namespace, key)),
                ("list", _) => Ok(Some(
                    settings
                        .map(namespace)
                        .iter()
                        .map(|(key, value)| format!("{key}={value}\n"))
                        .collect(),
                )),
                ("put", Some(value)) => {
                    settings.put(namespace, key, value);
                    Ok(None)
                }
                ("put", None) => Err(refused("put needs a value".into())),
                ("delete", _) => {
                    settings.delete(namespace, key);
                    Ok(None)
                }
                _ => Err(refused("use get, put, delete or list".into())),
            }
        }?;
        let pending = self.take_settings_deliveries();
        if !pending.is_empty() {
            self.deliveries.extend(pending);
            if let Some(wake) = &self.delivery_wake {
                wake.wake();
            }
        }
        Ok(result)
    }

    /// Build the full `CoreSettingsObserver` bundle from the current settings
    /// state, matching AOSP's secure/system/global maps.
    fn core_settings_bundle(state: &crate::provider::SettingsState) -> crate::value::Bundle {
        use crate::provider::Namespace;
        use crate::value::Value;
        let mut entries = Vec::new();
        for key in [
            "long_press_timeout",
            "multi_press_timeout",
            "key_repeat_timeout_ms",
            "key_repeat_delay_ms",
        ] {
            if let Some(value) = state
                .get(Namespace::Secure, key)
                .and_then(|v| v.parse::<i32>().ok())
            {
                entries.push((key.to_string(), Value::Int(value)));
            }
        }
        if let Some(value) = state.get(Namespace::System, "time_12_24") {
            entries.push(("time_12_24".to_string(), Value::Str(Some(value))));
        }
        for key in [
            "debug_view_attributes",
            "angle_gl_driver_all_angle",
            "enable_gpu_debug_layers",
            "updatable_driver_all_apps",
        ] {
            if let Some(value) = state
                .get(Namespace::Global, key)
                .and_then(|v| v.parse::<i32>().ok())
            {
                entries.push((key.to_string(), Value::Int(value)));
            }
        }
        for key in [
            "debug_view_attributes_application_package",
            "angle_debug_package",
            "angle_gl_driver_selection_pkgs",
            "angle_gl_driver_selection_values",
            "angle_egl_features",
            "show_angle_in_use_dialog_box",
            "gpu_debug_app",
            "gpu_debug_layers",
            "gpu_debug_layers_gles",
            "gpu_debug_layer_app",
            "updatable_driver_production_opt_in_apps",
            "updatable_driver_prerelease_opt_in_apps",
            "updatable_driver_production_opt_out_apps",
            "updatable_driver_production_denylist",
            "updatable_driver_production_allowlist",
            "updatable_driver_production_denylists",
            "updatable_driver_sphal_libraries",
        ] {
            if let Some(value) = state.get(Namespace::Global, key) {
                entries.push((key.to_string(), Value::Str(Some(value))));
            }
        }
        crate::value::Bundle { entries }
    }

    /// Drain settings-driven deliveries: `IContentObserver.onChangeEtc` for
    /// changed rows and `IApplicationThread.setCoreSettings` when a
    /// `CoreSettingsObserver` key changed.
    fn take_settings_deliveries(&mut self) -> Vec<PendingDelivery> {
        let Some(settings) = self.settings() else {
            return Vec::new();
        };
        let (mut deliveries, core, uimode_deliveries, power_ui_mode) = {
            let mut state = settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = state.take_pending_notifications();
            let uris: Vec<String> = changed
                .into_iter()
                .map(|(namespace, key)| {
                    format!("content://settings/{}/{key}", namespace.as_str())
                })
                .collect();
            let deliveries =
                crate::provider::observer_deliveries(&state, &uris, None, false, 0, 0);
            let core = state
                .take_core_settings_dirty()
                .then(|| Self::core_settings_bundle(&state));
            let mut uimode_deliveries = Vec::new();
            let mut power_ui_mode = None;
            if let Some(uimode) = &self.uimode {
                let mut ui = uimode.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                uimode_deliveries = ui.sync_contrast_deliveries(&state);
                power_ui_mode = ui.sync_power_save(&state);
            }
            (deliveries, core, uimode_deliveries, power_ui_mode)
        };
        deliveries.extend(uimode_deliveries);
        if let Some(ui_mode) = power_ui_mode {
            let threads: Vec<u64> = self
                .atms
                .as_ref()
                .and_then(|state| state.lock().ok())
                .map(|state| {
                    state
                        .processes
                        .iter()
                        .filter_map(|p| p.app_thread)
                        .filter(|&t| t != 0)
                        .collect()
                })
                .unwrap_or_default();
            for thread in threads {
                if let Ok(delivery) = crate::client_transaction::configuration_change_delivery(
                    BinderId(thread),
                    ui_mode,
                ) {
                    deliveries.push(delivery);
                }
            }
        }
        if let Some(bundle) = core {
            let threads: Vec<u64> = self
                .atms
                .as_ref()
                .and_then(|state| state.lock().ok())
                .map(|state| {
                    state
                        .processes
                        .iter()
                        .filter_map(|p| p.app_thread)
                        .filter(|&t| t != 0)
                        .collect()
                })
                .unwrap_or_default();
            for thread in threads {
                let mut data = Parcel::new();
                let _ = data.write_interface_token("android.app.IApplicationThread");
                data.write_int32(1);
                let _ = crate::parcelable::write_bundle(&mut data, Some(&bundle));
                deliveries.push(PendingDelivery {
                    target: BinderId(thread),
                    interface: "android.app.IApplicationThread".into(),
                    code: 29,
                    method: "setCoreSettings".into(),
                    data,
                });
            }
        }
        deliveries
    }

    /// `cmd time_detector` shell commands and test hooks.
    pub fn shell_time_detector(
        &mut self,
        request: &serde_json::Value,
    ) -> Result<Option<String>> {
        let action = request
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let bad = |detail: String| ServiceError::BadRequest {
            interface: "time_detector".into(),
            method: action.to_string(),
            detail,
        };
        let state = self
            .time_detector
            .as_ref()
            .ok_or_else(|| ServiceError::Internal("no time detector state".into()))?;
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match action {
            "clear_system_clock_network_time" | "clear_network_time" => {
                state.clear_network_time();
                Ok(None)
            }
            "set_system_clock_network_time" => {
                let elapsed = request
                    .get("elapsed_realtime")
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| bad("set_system_clock_network_time needs elapsed_realtime".into()))?;
                let epoch = request
                    .get("unix_epoch_time")
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| bad("set_system_clock_network_time needs unix_epoch_time".into()))?;
                let uncertainty = request
                    .get("uncertainty_millis")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| bad("set_system_clock_network_time needs uncertainty_millis".into()))?;
                state.set_network_time(crate::time_detector::NetworkTime {
                    elapsed_realtime_ms: elapsed,
                    unix_epoch_time_ms: epoch,
                    uncertainty_ms: uncertainty,
                });
                Ok(None)
            }
            "get_network_time" => Ok(Some(state.network_time_text())),
            "set_time_state_for_tests" => {
                let elapsed = request
                    .get("elapsed_realtime")
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| bad("set_time_state_for_tests needs elapsed_realtime".into()))?;
                let epoch = request
                    .get("unix_epoch_time")
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| bad("set_time_state_for_tests needs unix_epoch_time".into()))?;
                let confirm = request
                    .get("user_should_confirm_time")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                state.time_state = Some((elapsed, epoch, confirm));
                Ok(None)
            }
            "is_auto_detection_enabled" => Ok(Some(
                if state.auto_detection_enabled {
                    "true"
                } else {
                    "false"
                }
                .to_string(),
            )),
            "get_time_state" => Ok(Some(match state.time_state {
                Some((elapsed, epoch, confirm)) => format!(
                    "TimeState{{mUnixEpochTime=UnixEpochTime{{mElapsedRealtimeMillis={elapsed}, mUnixEpochTimeMillis={epoch}}}, mUserShouldConfirmTime={confirm}}}"
                ),
                None => "null".to_string(),
            })),
            "set_auto_detection_enabled" => {
                let enabled = request
                    .get("value")
                    .and_then(serde_json::Value::as_bool)
                    .ok_or_else(|| bad("set_auto_detection_enabled needs a boolean".into()))?;
                state.auto_detection_enabled = enabled;
                Ok(None)
            }
            other => Err(bad(format!("unknown time_detector action {other:?}"))),
        }
    }

    /// `cmd device_config` shell commands: namespace reads/writes and the test
    /// sync mode.
    pub fn shell_device_config(
        &mut self,
        verb: &str,
        namespace: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<String>> {
        let bad = |detail: String| ServiceError::BadRequest {
            interface: "device_config".into(),
            method: verb.to_string(),
            detail,
        };
        const SYNC_MODES: [&str; 3] = ["none", "persistent", "until_reboot"];
        let state = self
            .settings()
            .ok_or_else(|| ServiceError::Internal("no settings state".into()))?;
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match verb {
            "get_sync_disabled_for_tests" => Ok(Some(
                usize::try_from(state.sync_disabled_mode)
                    .ok()
                    .and_then(|mode| SYNC_MODES.get(mode))
                    .unwrap_or(&"none")
                    .to_string(),
            )),
            "set_sync_disabled_for_tests" => {
                let mode = value.unwrap_or(namespace);
                state.sync_disabled_mode = SYNC_MODES
                    .iter()
                    .position(|known| *known == mode)
                    .and_then(|index| i32::try_from(index).ok())
                    .ok_or_else(|| bad(format!("bad sync disabled mode {mode:?}")))?;
                Ok(None)
            }
            "get" => Ok(Some(
                state
                    .config
                    .get(&format!("{namespace}/{key}"))
                    .cloned()
                    .unwrap_or_else(|| "null".into()),
            )),
            "list" => {
                let prefix = format!("{namespace}/");
                Ok(Some(
                    state
                        .config
                        .iter()
                        .filter_map(|(name, value)| {
                            Some(format!("{}={value}\n", name.strip_prefix(&prefix)?))
                        })
                        .collect(),
                ))
            }
            "put" => {
                let value = value.ok_or_else(|| bad("put needs a value".into()))?;
                state.config.insert(format!("{namespace}/{key}"), value.to_string());
                Ok(None)
            }
            "delete" => {
                state.config.remove(&format!("{namespace}/{key}"));
                Ok(None)
            }
            other => Err(bad(format!("unknown device_config command {other:?}"))),
        }
    }

    /// `cmd alarm set-time <millis>`: set the guest wall clock offset and queue
    /// the guest `TIME` command. The shell is allowed; the binder `setTime`
    /// path enforces `SET_TIME` for applications.
    pub fn shell_alarm_set_time(&mut self, millis: i64) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| ServiceError::BadRequest {
                interface: "alarm".into(),
                method: "set-time".into(),
                detail: format!("host clock is before the Unix epoch: {error}"),
            })?
            .as_millis();
        let now = i64::try_from(now).map_err(|_| ServiceError::BadRequest {
            interface: "alarm".into(),
            method: "set-time".into(),
            detail: "host clock exceeds the i64 millisecond range".into(),
        })?;
        let offset = millis.checked_sub(now).ok_or_else(|| ServiceError::BadRequest {
            interface: "alarm".into(),
            method: "set-time".into(),
            detail: "time is outside the representable offset range".into(),
        })?;
        self.guest_clock_offset_ms
            .store(offset, std::sync::atomic::Ordering::Relaxed);
        self.push_guest_command(GuestCommand::SetTime {
            process: 0,
            offset_ms: offset,
        });
        self.refresh_status_strip();
        Ok(())
    }

    /// `cmd appops` operations on the session's live `IAppOpsService`.
    pub fn shell_appops(
        &mut self,
        request: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        const IFACE: &str = "com.android.internal.app.IAppOpsService";
        let action = request
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let bad = |detail: String| ServiceError::BadRequest {
            interface: "appops".into(),
            method: action.to_string(),
            detail,
        };
        let number = |key: &str| {
            request
                .get(key)
                .and_then(serde_json::Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        };
        let target = |host: &mut Self, spec: &str| -> Result<(i32, Option<String>)> {
            if let Ok(uid) = spec.parse::<i32>() {
                return Ok((uid, None));
            }
            let uid = host
                .permission_store()
                .and_then(|store| {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .uid_for_package(spec)
                })
                .and_then(|uid| i32::try_from(uid).ok())
                .or_else(|| host.package_uid(spec))
                .ok_or_else(|| bad(format!("No UID for {spec} in user 0")))?;
            Ok((uid, Some(spec.to_string())))
        };
        let mut appops_set: Option<(i32, i32, Option<String>, i32)> = None;
        let (method_name, args): (&str, Vec<crate::value::Value>) = match action {
            "set" => {
                let spec = request
                    .get("target")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| bad("set needs a string `target`".into()))?;
                let code = number("code").ok_or_else(|| bad("set needs integer `code`".into()))?;
                let mode = number("mode").ok_or_else(|| bad("set needs integer `mode`".into()))?;
                let uid_mode = request
                    .get("uid_mode")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let (uid, package) = target(self, spec)?;
                appops_set = Some((code, uid, package.clone(), mode));
                if uid_mode || package.is_none() {
                    (
                        "setUidMode",
                        vec![
                            crate::value::Value::Int(code),
                            crate::value::Value::Int(uid),
                            crate::value::Value::Int(mode),
                        ],
                    )
                } else {
                    (
                        "setMode",
                        vec![
                            crate::value::Value::Int(code),
                            crate::value::Value::Int(uid),
                            crate::value::Value::Str(package),
                            crate::value::Value::Int(mode),
                        ],
                    )
                }
            }
            "get" => {
                let spec = request
                    .get("target")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| bad("get needs a string `target`".into()))?;
                let (uid, package) = target(self, spec)?;
                let ops = number("code").map(|op| vec![op]);
                let op_arg = || match &ops {
                    Some(ops) => crate::value::Value::IntArray(Some(ops.clone())),
                    None => crate::value::Value::IntArray(None),
                };
                let mut collected = Vec::new();
                if let Some(package) = package {
                    let uid_reply = self.call_appops(
                        "getUidOps",
                        &[crate::value::Value::Int(uid), op_arg()],
                    )?;
                    collected.extend(app_ops_package_ops_json(uid_reply));
                    let pkg_reply = self.call_appops(
                        "getOpsForPackage",
                        &[
                            crate::value::Value::Int(uid),
                            crate::value::Value::Str(Some(package)),
                            op_arg(),
                        ],
                    )?;
                    collected.extend(app_ops_package_ops_json(pkg_reply));
                } else {
                    let uid_reply = self.call_appops(
                        "getUidOps",
                        &[crate::value::Value::Int(uid), op_arg()],
                    )?;
                    collected.extend(app_ops_package_ops_json(uid_reply));
                }
                return Ok(serde_json::json!({ "ops": collected }));
            }
            "query-op" => {
                let code = number("code").ok_or_else(|| bad("query-op needs integer `code`".into()))?;
                let reply = self.call_appops(
                    "getPackagesForOps",
                    &[crate::value::Value::IntArray(Some(vec![code]))],
                )?;
                let ops = app_ops_package_ops_json(reply);
                return Ok(serde_json::json!({ "ops": ops }));
            }
            "reset" => {
                let user = number("user").unwrap_or(-2);
                let package = request
                    .get("package")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                (
                    "resetAllModes",
                    vec![
                        crate::value::Value::Int(user),
                        crate::value::Value::Str(package),
                    ],
                )
            }
            other => return Err(bad(format!("unknown appops action {other:?}"))),
        };
        self.call_appops(method_name, &args)?;
        if let Some((code, uid, Some(_package), mode)) = appops_set {
            if code == 63 && mode != crate::declared::MODE_ALLOWED && mode != crate::declared::MODE_DEFAULT {
                if let Some(atms) = self.atms() {
                    let mut state = atms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.run_in_background_disabled(uid);
                }
            }
        }
        Ok(serde_json::json!({ "ok": true }))
    }

    /// Apply a `cmd deviceidle` allowlist change to the session's activity
    /// manager state and refresh UID observers.
    pub fn shell_deviceidle(
        &mut self,
        request: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let action = request
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let packages: Vec<String> = request
            .get("packages")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let remove = request
            .get("remove")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let duration_ms = request
            .get("duration_ms")
            .and_then(serde_json::Value::as_i64)
            .filter(|value| *value > 0)
            .map(|value| std::time::Duration::from_millis(value as u64));
        let state = if let Some(atms) = self.atms() {
            atms
        } else {
            self.synthetic_atms_state().ok_or(ServiceError::Internal(
                "deviceidle needs the activity task manager".into(),
            ))?
        };
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match action {
            "whitelist" => {
                for package in &packages {
                    state
                        .ams
                        .set_device_idle_whitelist(package, !remove);
                }
            }
            "tempwhitelist" => {
                for package in &packages {
                    state
                        .ams
                        .set_device_idle_temp_whitelist(package, duration_ms, remove);
                }
            }
            other => {
                return Err(ServiceError::BadRequest {
                    interface: "deviceidle".into(),
                    method: action.to_string(),
                    detail: format!("unknown deviceidle action {other:?}"),
                });
            }
        }
        state.refresh_uid_observers();
        Ok(serde_json::json!({}))
    }

    fn call_appops(
        &mut self,
        method_name: &str,
        args: &[crate::value::Value],
    ) -> Result<Vec<crate::value::Value>> {
        const IFACE: &str = "com.android.internal.app.IAppOpsService";
        let method = raydo_aidl::lookup_by_name(IFACE, method_name).ok_or_else(|| {
            ServiceError::UnsupportedAndroidApi {
                interface: IFACE.to_string(),
                code: 0,
                method: method_name.to_string(),
            }
        })?;
        raydo_parcel::registry::push_calling_identity(crate::ams::SHELL_UID, 100);
        let result = self
            .ensure(IFACE)
            .and_then(|object| object.call(IFACE, method, args).map(|call| call.reply));
        let _ = raydo_parcel::registry::pop_calling_identity();
        result
    }

    fn atms_service(&mut self) -> Result<&mut crate::atms::AtmsService> {
        self.ensure("android.app.IActivityTaskManager")?
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .ok_or_else(|| {
                ServiceError::Internal("activity task service is not an AtmsService".into())
            })
    }

    /// Whether the package manager binds `package` to `uid`.
    ///
    /// Prefers the installed record when present; otherwise accepts an exact
    /// `packages_for_uid` mapping so a Session authority table and PMS agree on
    /// one nonzero uid for one package.
    pub fn package_uid_authorized(&mut self, package: &str, uid: u32) -> bool {
        if package.is_empty() {
            return false;
        }
        let Ok(uid_i) = i32::try_from(uid) else {
            return false;
        };
        let Ok(object) = self.ensure("android.content.pm.IPackageManager") else {
            return false;
        };
        let Some(service) = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())
        else {
            return false;
        };
        let state = service.shared_state();
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(record) = state.lookup(Some(package)) {
            let isolated = (99_000..100_000).contains(&uid_i)
                && record
                    .services
                    .iter()
                    .any(|service| service.flags & crate::pms::FLAG_ISOLATED_PROCESS != 0);
            return record.app.uid == uid_i || isolated;
        }
        state
            .packages_for_uid(uid_i)
            .iter()
            .any(|name| name == package)
    }

    /// The uid the package manager allocated for `package` in this session.
    ///
    /// `None` when the package manager is not registered or the package is not
    /// installed — never a guessed uid. BINDERPID uses it to record the caller
    /// identity of a guest process: the socket's uid is the sandbox's mapped
    /// 1000 and says nothing about the app, while this is the uid
    /// `PackageManager.getPackageUid` and the permission checks answer with.
    pub fn package_uid(&mut self, package: &str) -> Option<i32> {
        if package.is_empty() {
            return None;
        }
        let object = self.ensure("android.content.pm.IPackageManager").ok()?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())?;
        let state = service.shared_state();
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.lookup(Some(package)).map(|record| record.app.uid)
    }

    pub fn package_permission_granted(&mut self, package: &str, permission: &str) -> Option<bool> {
        if package.is_empty() {
            return None;
        }
        let object = self.ensure("android.content.pm.IPackageManager").ok()?;
        let service = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())?;
        let state = service.shared_state();
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.lookup(Some(package))?;
        Some(
            state.check_permission_for(Some(package), permission)
                == crate::permissions::PERMISSION_GRANTED,
        )
    }

    fn dump_binder_output(&self, descriptor: &str, fd: std::os::fd::BorrowedFd<'_>) {
        if descriptor != "android.os.IPowerManager" {
            return;
        }
        let (present, charging, wake_locks) = self
            .power_state()
            .map(|state| {
                let state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    state.battery_present,
                    state.charging,
                    state.wake_locks.len(),
                )
            })
            .unwrap_or((false, false, 0));
        let text = format!(
            "POWER MANAGER (dumpsys power)\n  battery_present={present}\n  charging={charging}\n  wake_locks={wake_locks}\n"
        );
        let _ = rustix::io::write(fd, text.as_bytes());
    }

    fn pms_mut(&mut self) -> Result<&mut crate::pms::PmsService> {
        let object = self.ensure("android.content.pm.IPackageManager")?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())
            .ok_or_else(|| ServiceError::Internal("package service is not a PmsService".into()))
    }

    /// Dispatch one transaction.
    ///
    /// `data` must be positioned at the start (interface token first). `reply`
    /// is written from position 0 as a fresh reply.
    pub fn transact(
        &mut self,
        binder: BinderId,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
        flags: u32,
    ) -> Result<()> {
        let oneway = flags & 1 != 0;
        let started = trace::start();
        let hook_error = match self.first_use_hooks.remove(&binder.0) {
            Some(hook) => match hook(self, code, data) {
                FirstUseHookOutcome::Keep => {
                    if !self.first_use_hooks.contains_key(&binder.0)
                        && self.binder_descriptors.contains_key(&binder.0)
                    {
                        self.first_use_hooks.insert(binder.0, hook);
                    }
                    None
                }
                FirstUseHookOutcome::Handled => None,
                FirstUseHookOutcome::Failed(error) => Some(error),
            },
            None => None,
        };
        let result = match hook_error {
            Some(error) => Err(error),
            None => self.transact_inner(binder, code, data, reply, oneway),
        };
        if result.is_ok() {
            self.install_pending_nodes();
        }
        let wall_ns = trace::elapsed_ns(started);

        if let Some(sink) = self.trace.as_mut() {
            let (interface, method, args, reply_summary, error) = match &result {
                Ok(info) => (
                    info.interface.clone(),
                    info.method.clone(),
                    info.args.clone(),
                    info.reply.clone(),
                    None,
                ),
                Err(e) => (
                    self.binder_descriptors
                        .get(&binder.0)
                        .copied()
                        .unwrap_or("<unknown>")
                        .to_string(),
                    format!("code {code}"),
                    String::new(),
                    String::new(),
                    Some(e.code()),
                ),
            };
            sink.record(&CallTrace {
                seq: self.seq.fetch_add(1, Ordering::Relaxed),
                interface,
                method,
                code,
                oneway,
                args,
                reply: reply_summary,
                wall_ns,
                error,
            });
        }
        if let Err(error) = &result {
            if let ServiceError::ModuleUnavailable {
                service, module, ..
            } = error
            {
                if let Some(prompts) = self.prompts.as_ref() {
                    let (attach_mode, default_profile) =
                        crate::module::module_attach_hint(module);
                    if let Ok(mut prompts) = prompts.lock() {
                        prompts.record_tombstone_hit(
                            service,
                            module,
                            attach_mode,
                            default_profile,
                            crate::intents::now_ms(),
                        );
                    }
                }
            }
            write_error_reply(reply, error);
        }
        result.map(|_| ())
    }

    fn transact_inner(
        &mut self,
        binder: BinderId,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
        oneway: bool,
    ) -> Result<CallInfo> {
        if !self.binder_descriptors.contains_key(&binder.0) {
            if let Some(module) = self.dead.get(&binder.0).copied() {
                let interface = data
                    .peek_interface_token()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "<unknown>".to_string());
                return Err(ServiceError::ModuleUnavailable {
                    service: format!("binder {:#x}", binder.0),
                    interface,
                    module,
                    attach: crate::module::attach_call(module, crate::module::Profile::Scripted),
                });
            }
            return Err(ServiceError::UnknownBinder { handle: binder.0 });
        }
        let binder_descriptor = self
            .binder_descriptors
            .get(&binder.0)
            .copied()
            .unwrap_or("<unknown>")
            .to_string();

        if code == DUMP_TRANSACTION {
            let fd = data.read_file_descriptor()?;
            let args = data.read_string16_array()?;
            if let Some(fd) = fd {
                if let Some(borrowed) = data.borrowed_file_descriptor(fd) {
                    self.dump_binder_output(binder_descriptor.as_str(), borrowed);
                }
            }
            if !oneway {
                reply.reset();
                write_no_exception(reply);
            }
            return Ok(CallInfo {
                interface: binder_descriptor,
                method: "dump".into(),
                args: format!("{} arg(s)", args.map_or(0, |a| a.len())),
                reply: "<dump>".into(),
            });
        }

        // The interface token is authoritative (it is what `enforceInterface`
        // checks). A missing token is a malformed request.
        let tokenless = self
            .dynamic
            .get(&binder.0)
            .is_some_and(|object| object.tokenless());
        let descriptor = if tokenless {
            binder_descriptor
        } else {
            match data.peek_interface_token()? {
                Some(d) => d,
                None => {
                    return Err(ServiceError::BadRequest {
                        interface: binder_descriptor,
                        method: format!("code {code}"),
                        detail: "missing interface token".into(),
                    })
                }
            }
        };

        if let Some(owner) = crate::registry::owner_of(&descriptor) {
            // The ownership table is a marker for "another component owns this
            // policy", not a lock: when that component has installed a real
            // node on this host (the `window` service's `IWindowManager`, W1's
            // `IWindowSession`), the node is what must answer. Only a
            // descriptor with no node at all reports the owner.
            let served = self.entries.contains_key(descriptor.as_str())
                || self.dynamic.contains_key(&binder.0);
            if !served {
                let method = raydo_aidl::lookup(&descriptor, code)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| format!("code {code}"));
                return Err(ServiceError::NotOwned {
                    interface: descriptor,
                    method,
                    owner,
                });
            }
        }

        // A dynamically registered object (the `IBulkCursor` handed back by a
        // `query`) is not in the decoded `raydo-aidl` tables: it is a
        // hand-written `Binder` subclass in the framework. Its transactions are
        // answered by the object itself, in the framework's own reply shape.
        if self.dynamic.contains_key(&binder.0) {
            if !tokenless {
                data.enforce_interface(&descriptor)?;
            }
            if descriptor == "android.content.IContentProvider" && code == 1 {
                let cursor = {
                    let object = self.dynamic.get_mut(&binder.0).expect("checked above");
                    object.content_query(&descriptor, data)?
                };
                if let Some(cursor) = cursor {
                    let summary = format!(
                        "rows={} columns={}",
                        cursor.rows.len(),
                        cursor.columns.len()
                    );
                    let cursor_binder = self.register_dynamic(
                        crate::cursor::BULK_CURSOR_DESCRIPTOR,
                        Box::new(crate::cursor::BulkCursorService::new(cursor.clone())),
                    );
                    if oneway {
                        return Ok(CallInfo {
                            interface: descriptor,
                            method: "query".into(),
                            args: summary,
                            reply: "<oneway>".into(),
                        });
                    }
                    reply.reset();
                    write_no_exception(reply);
                    cursor.write_query_reply(reply, cursor_binder)?;
                    return Ok(CallInfo {
                        interface: descriptor,
                        method: "query".into(),
                        args: summary.clone(),
                        reply: summary,
                    });
                }
            }
            let object = self.dynamic.get_mut(&binder.0).expect("checked above");
            let handled = object.raw_transact(&descriptor, code, data, reply)?;
            let finished = object.finished();
            let mut raw_deliveries = object.drain_raw_deliveries();
            let raw_broadcasts = object.drain_broadcasts();
            let raw_protected = object.drain_protected_broadcasts();
            let mut raw_retained = object.drain_retained();
            let mut raw_released = object.drain_released();
            let raw_unsupported = object.drain_unsupported();
            let mut finished_refs = if finished {
                object.release_all_refs()
            } else {
                Vec::new()
            };
            self.unsupported_notes.extend(raw_unsupported);
            if finished {
                self.drop_dynamic_node(binder);
            }
            for job_bind in self.job_binds() {
                let stale = {
                    let mut guard = job_bind
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.drain_stale_tokens()
                };
                for token in stale {
                    self.drop_dynamic_node(token);
                }
            }
            self.deliveries.append(&mut raw_deliveries);
            for id in raw_retained.drain(..) {
                self.retain_binder(id);
            }
            for id in raw_released.drain(..).chain(finished_refs.drain(..)) {
                self.release_binder(id);
            }
            // A broadcast nobody registered for is `Ok(0)` (Android's own rule);
            // an `Err` means this host has no activity manager at all, which a
            // reply that is already written cannot report, so it is dropped.
            for intent in raw_broadcasts {
                let _ = self.broadcast_intent(&intent);
            }
            for broadcast in raw_protected {
                let _ = self.broadcast_from_with_required_permissions(
                    &crate::ams::BroadcastSender::system(),
                    &broadcast.intent,
                    &broadcast.required_permissions,
                );
            }
            if !handled {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: descriptor,
                    code,
                    method: format!("code {code}"),
                });
            }
            return Ok(CallInfo {
                interface: descriptor,
                method: format!("code {code}"),
                args: "<raw>".into(),
                reply: "<raw>".into(),
            });
        }

        let method = raydo_aidl::lookup(&descriptor, code).ok_or_else(|| {
            ServiceError::UnsupportedAndroidApi {
                interface: descriptor.clone(),
                code,
                method: format!("code {code}"),
            }
        })?;

        // IServiceManager is answered by the host itself so it can construct
        // other services lazily.
        if descriptor == "android.os.IServiceManager" {
            let (info, values) = self.service_manager(method, data)?;
            if !oneway {
                reply.reset();
                write_no_exception(reply);
                codec::write_reply(reply, &method.reply, &values, &descriptor, &method.name)?;
            }
            return Ok(info);
        }

        // Advance past the interface token now that dispatch is chosen.
        data.enforce_interface(&descriptor)?;

        // `publishService` is the reply to a **system-initiated** or a
        // guest-initiated bind, and both are answered here before the decoded
        // dispatch because the state they need is cross-service:
        //
        // * the accessibility module owns its own bind token (MODA11Y2): the
        //   app reports the binder `Service.onBind` returned, and the module
        //   answers with `IAccessibilityServiceClient.init`;
        // * MPROC8: a bind a guest started (`bindService` for a service in
        //   another app's package) is recorded by the host's `ActiveServices`
        //   table, which answers every waiting `IServiceConnection`.
        //
        // The token decides which one it is (a token is opaque and unique), so
        // there is exactly one owner per bind and no guessing.
        if descriptor == "android.app.IActivityManager" && method.name == "publishService" {
            let args = codec::read_args(data, &method.args, &descriptor, &method.name)?;
            let token = args
                .first()
                .and_then(crate::value::Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            // The accessibility module owns its token whenever it has a bind in
            // flight: a token that is not that one is *its* refusal ("does not
            // match the pending bind"), so the check runs before the general
            // table can claim the call.
            let account_owns = self
                .account
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .is_some_and(|state| {
                    state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .owns_token(token)
                });
            let sync_owns = if account_owns {
                false
            } else {
                self.sync
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .is_some_and(|state| {
                        state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .owns_token(token)
                    })
            };
            let job_owner = if account_owns || sync_owns {
                None
            } else {
                self.job_binds().into_iter().find(|bind| {
                    bind.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .owns_token(token)
                })
            };
            let a11y_pending = if job_owner.is_some() {
                None
            } else {
                self.a11y
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .and_then(|state| {
                        state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pending_bind
                            .as_ref()
                            .map(|pending| pending.token)
                    })
            };
            let mut reply_note = "<guest bind>";
            if account_owns {
                let account = self
                    .account
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .expect("checked above");
                let outcome = {
                    let mut state = account
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.on_publish_service(&args)?
                };
                for node in outcome.drop_nodes {
                    self.drop_dynamic_node(node);
                }
                for binder in outcome.retained {
                    self.retain_binder(binder);
                }
                for binder in outcome.released {
                    self.release_binder(binder);
                }
                self.deliveries.extend(outcome.deliveries);
                for intent in outcome.broadcasts {
                    let _ = self.broadcast_intent(&intent);
                }
                reply_note = "<account bind>";
            } else if sync_owns {
                let sync = self
                    .sync
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .expect("checked above");
                let outcome = {
                    let mut state = sync
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.on_publish_service(&args)?
                };
                for node in outcome.drop_nodes {
                    self.drop_dynamic_node(node);
                }
                for binder in outcome.retained {
                    self.retain_binder(binder);
                }
                for binder in outcome.released {
                    self.release_binder(binder);
                }
                self.deliveries.extend(outcome.deliveries);
                reply_note = "<sync bind>";
            } else if let Some(bind) = job_owner {
                let (result, stale_tokens, stale_binders) = {
                    let mut guard = bind
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let res = crate::job_bind::on_publish_service(&mut guard, &args);
                    let stale = guard.drain_stale_tokens();
                    let stale_binders = guard.drain_stale_service_binders();
                    (res, stale, stale_binders)
                };
                for tok in stale_tokens {
                    self.drop_dynamic_node(tok);
                }
                for binder in stale_binders {
                    self.release_binder(binder);
                }
                let outcome = result?;
                if let Some(binder) = outcome.retain {
                    self.retain_binder(binder);
                }
                if let Some(binder) = outcome.release {
                    self.release_binder(binder);
                }
                self.deliveries.extend(outcome.deliveries);
                reply_note = "<job bind>";
            } else if a11y_pending.is_some() {
                let connection = self.accessibility_connection_node();
                let window_token = self.accessibility_window_token();
                let a11y = self
                    .a11y
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .expect("checked above");
                let mut state = a11y
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let delivery = crate::a11y_bind::on_publish_service(
                    &mut state,
                    connection,
                    window_token,
                    &args,
                )?;
                drop(state);
                if let Some(delivery) = delivery {
                    self.deliveries.push(delivery);
                }
                reply_note = "<accessibility bind>";
            } else if self.host_side_services {
                let binder = args
                    .get(2)
                    .and_then(crate::value::Value::as_binder)
                    .map(|b| b.0)
                    .unwrap_or(0);
                let intent = args
                    .get(1)
                    .and_then(crate::value::Value::as_parcelable)
                    .map(crate::ams::IntentFacts::from_parcelable)
                    .unwrap_or_default();
                if let Some(state) = self.ams_state() {
                    let published = {
                        let mut state = state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.ams.host_services.publish_service(token, &intent, binder)?
                    };
                    if let Some(deliveries) = published {
                        self.deliveries.extend(deliveries);
                    }
                }
            }
            if !oneway {
                reply.reset();
                write_no_exception(reply);
                codec::write_reply(reply, &method.reply, &[], &descriptor, &method.name)?;
            }
            return Ok(CallInfo {
                interface: descriptor,
                method: method.name.clone(),
                args: "<publishService>".into(),
                reply: reply_note.into(),
            });
        }

        // `IContentProvider.query` is the one decoded reply the generic codec
        // cannot express: `ContentProviderNative` writes a hand-rolled
        // `BulkCursorDescriptor` + `CursorWindow`, and the proxy writes the
        // projection as `writeInt(count)` + strings (the generated table records
        // a single `Str16`). The provider returns rows; the host allocates the
        // `IBulkCursor` binder and writes the framework reply.
        if descriptor == "android.content.IContentProvider" && method.name == "query" {
            let cursor = {
                let object = self.ensure_for_binder(binder, &descriptor)?;
                object.content_query(&descriptor, data)?
            };
            if let Some(cursor) = cursor {
                let summary = format!(
                    "rows={} columns={}",
                    cursor.rows.len(),
                    cursor.columns.len()
                );
                let cursor_binder = self.register_dynamic(
                    crate::cursor::BULK_CURSOR_DESCRIPTOR,
                    Box::new(crate::cursor::BulkCursorService::new(cursor.clone())),
                );
                if oneway {
                    return Ok(CallInfo {
                        interface: descriptor,
                        method: method.name.clone(),
                        args: summary,
                        reply: "<oneway>".into(),
                    });
                }
                reply.reset();
                write_no_exception(reply);
                cursor.write_query_reply(reply, cursor_binder)?;
                return Ok(CallInfo {
                    interface: descriptor,
                    method: method.name.clone(),
                    args: summary.clone(),
                    reply: summary,
                });
            }
        }

        // MODFILL: a decoded-table service may serve a method raw (a `ClipData`
        // argument/reply the codec has no model for). It writes its own reply.
        {
            let object = self.ensure_for_binder(binder, &descriptor)?;
            if object.serves_raw(&descriptor, &method.name) {
                let handled = object.raw_transact(&descriptor, code, data, reply)?;
                let mut raw_deliveries = object.drain_raw_deliveries();
                let mut raw_retained = object.drain_retained();
                let mut raw_released = object.drain_released();
                let raw_broadcasts = object.drain_broadcasts();
                let raw_protected = object.drain_protected_broadcasts();
                let raw_unsupported = object.drain_unsupported();
                self.unsupported_notes.extend(raw_unsupported);
                self.deliveries.append(&mut raw_deliveries);
                for id in raw_retained.drain(..) {
                    self.retain_binder(id);
                }
                for id in raw_released.drain(..) {
                    self.release_binder(id);
                }
                for intent in raw_broadcasts {
                    let _ = self.broadcast_intent(&intent);
                }
                for broadcast in raw_protected {
                    let _ = self.broadcast_from_with_required_permissions(
                        &crate::ams::BroadcastSender::system(),
                        &broadcast.intent,
                        &broadcast.required_permissions,
                    );
                }
                if !handled {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: descriptor,
                        code,
                        method: method.name.clone(),
                    });
                }
                return Ok(CallInfo {
                    interface: descriptor,
                    method: method.name.clone(),
                    args: "<raw>".into(),
                    reply: "<raw>".into(),
                });
            }
        }

        // W26: a handful of methods have an image-verified argument layout that
        // differs from the generated table (the scan could not follow a `Map`
        // writer). Prefer the verified layout; `None` means the table is right.
        let args = match codec::read_args_override(&descriptor, method.code, data)? {
            Some(args) => args,
            None => codec::read_args(data, &method.args, &descriptor, &method.name)?,
        };
        let args_summary = trace::summary_args(&args);

        if descriptor == "android.app.IActivityManager"
            && matches!(method.name.as_str(), "bindService" | "bindServiceInstance")
        {
            if let Some(bound) = self.handle_synthetic_gms_bind(method, &args)? {
                let result = crate::value::Value::Int(i32::from(bound));
                if !oneway {
                    reply.reset();
                    write_no_exception(reply);
                    codec::write_reply(
                        reply,
                        &method.reply,
                        std::slice::from_ref(&result),
                        &descriptor,
                        &method.name,
                    )?;
                }
                return Ok(CallInfo {
                    interface: descriptor,
                    method: method.name.clone(),
                    args: args_summary,
                    reply: format!("synthetic gms bind {bound}"),
                });
            }
        }

        let object = self.ensure_for_binder(binder, &descriptor)?;
        let mut call = object.call(&descriptor, method, &args)?;
        // The reference model is the same on both dispatch paths: a handler
        // that stores a callback binder reports it here, whether its interface
        // is decoded or hand-rolled.
        let mut retained = object.drain_retained();
        let mut released = object.drain_released();
        // A decoded-path service may also ask the host to originate a broadcast
        // (`AlarmManagerService` sends ACTION_NEXT_ALARM_CLOCK_CHANGED).
        let call_broadcasts = object.drain_broadcasts();
        let call_protected = object.drain_protected_broadcasts();
        let call_unsupported = object.drain_unsupported();
        self.unsupported_notes.extend(call_unsupported);
        self.deliveries.append(&mut call.deliveries);
        for id in retained.drain(..) {
            self.retain_binder(id);
        }
        for id in released.drain(..) {
            self.release_binder(id);
        }
        if descriptor == "android.app.IActivityManager" && method.name == "unbindService" {
            self.handle_synthetic_gms_unbind(&args, &mut call.reply);
        }

        // MODA11Y2: two system services are wired here rather than inside a
        // `ServiceObject`, because the state they need is cross-service:
        //
        // * `attachApplication` names the app's `IApplicationThread`, which is
        //   the target of every `system -> app` delivery (the accessibility
        //   bind has no target before it);
        // * `publishService` is the reply to a system-initiated bind: the app
        //   reports the binder its `Service.onBind` returned arm, and the
        //   accessibility module answers with `IAccessibilityServiceClient.init`.
        if let Some(a11y) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) {
            if descriptor == "android.app.IActivityManager" {
                match method.name.as_str() {
                    "attachApplication" => {
                        if let Some(thread) = args.first().and_then(crate::value::Value::as_binder)
                        {
                            let package = self.ams_state().and_then(|state| {
                                let state = state
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                state
                                    .processes
                                    .iter()
                                    .find(|p| p.app_thread == Some(thread.0))
                                    .map(|p| p.package_name.clone())
                                    .filter(|pkg| !pkg.is_empty())
                            });
                            let mut a11y = a11y
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(package) = package {
                                a11y.set_app_thread_for_package(&package, thread.0);
                            } else {
                                a11y.set_app_thread(thread.0);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if descriptor == "android.app.IActivityManager" && method.name == "attachApplication" {
            if let Some(thread) = args.first().and_then(crate::value::Value::as_binder) {
                let attached = self.ams_state().and_then(|state| {
                    let state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state
                        .processes
                        .iter()
                        .find(|p| p.app_thread == Some(thread.0))
                        .map(|p| {
                            let package = p.package_name.clone();
                            let process = if p.process_name.is_empty() {
                                package.clone()
                            } else {
                                p.process_name.clone()
                            };
                            (package, process)
                        })
                        .filter(|(package, _)| !package.is_empty())
                });
                if let Some(account) = self.account.as_ref().and_then(std::sync::Weak::upgrade) {
                    let deliveries = {
                        let mut state = account
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        match attached.as_ref() {
                            Some((package, _)) => state.on_app_attached(package, thread.0),
                            None => state.on_primary_app_attached(thread.0),
                        }
                    };
                    self.deliveries.extend(deliveries);
                }
                if let Some(sync) = self.sync.as_ref().and_then(std::sync::Weak::upgrade) {
                    let sync_deliveries = {
                        let mut state = sync
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        match attached.as_ref() {
                            Some((package, process)) => {
                                state.on_app_attached(package, process, thread.0)
                            }
                            None => state.on_primary_app_attached(thread.0),
                        }
                    };
                    self.deliveries.extend(sync_deliveries);
                }
            }
        }
        // MPROC8: AOSP's `ActiveServices` for a guest-initiated bind. Every step
        // runs here, on the thread that owns the service table, and produces the
        // `system -> app` deliveries the peer routes (create/bind to the
        // service's own process, `connected` to the caller's
        // `IServiceConnection`).
        if descriptor == "android.app.IActivityManager"
            && matches!(
                method.name.as_str(),
                "cancelIntentSender" | "getIntentSender" | "getIntentSenderWithFeature"
            )
        {
            self.drain_alarm_released_refs();
        }
        if descriptor == "android.app.IActivityManager" && self.host_side_services {
            self.host_service_hook(&method.name, &args);
        }
        if descriptor == crate::modules::widgets::DESCRIPTOR
            && method.name == "bindRemoteViewsService"
        {
            let requests = self
                .ensure(crate::modules::widgets::DESCRIPTOR)
                .ok()
                .and_then(|object| object.as_any_mut())
                .and_then(|any| any.downcast_mut::<crate::modules::widgets::WidgetService>())
                .map(crate::modules::widgets::WidgetService::take_remote_bind_requests)
                .unwrap_or_default();
            let handled = if self.host_side_services {
                let mut handled = false;
                for request in requests {
                    handled |= self.handle_widget_remote_views_bind(request);
                }
                handled
            } else {
                false
            };
            if let Some(first) = call.reply.first_mut() {
                *first = crate::value::Value::Bool(handled);
            } else {
                call.reply.push(crate::value::Value::Bool(handled));
            }
        }

        if oneway {
            return Ok(CallInfo {
                interface: descriptor,
                method: method.name.clone(),
                args: args_summary,
                reply: "<oneway>".into(),
            });
        }

        reply.reset();
        write_no_exception(reply);
        codec::write_reply(reply, &method.reply, &call.reply, &descriptor, &method.name)?;
        // Delivered after the reply is written; a broadcast nobody registered
        // for is not an error.
        for intent in call_broadcasts {
            let _ = self.broadcast_intent(&intent);
        }
        for broadcast in call_protected {
            let _ = self.broadcast_from_with_required_permissions(
                &crate::ams::BroadcastSender::system(),
                &broadcast.intent,
                &broadcast.required_permissions,
            );
        }

        Ok(CallInfo {
            interface: descriptor,
            method: method.name.clone(),
            args: args_summary,
            reply: trace::summary_args(&call.reply),
        })
    }

    fn ensure_for_binder(
        &mut self,
        binder: BinderId,
        _descriptor: &str,
    ) -> Result<&mut dyn ServiceObject> {
        let descriptor = self
            .binder_descriptors
            .get(&binder.0)
            .copied()
            .ok_or(ServiceError::UnknownBinder { handle: binder.0 })?;
        if self.entries.contains_key(descriptor) {
            return self.ensure(descriptor);
        }
        Err(ServiceError::UnsupportedAndroidApi {
            interface: descriptor.to_string(),
            code: 0,
            method: "<aux binder is not a service>".into(),
        })
    }

    fn service_manager(
        &mut self,
        method: &MethodInfo,
        data: &mut Parcel,
    ) -> Result<(CallInfo, Vec<crate::value::Value>)> {
        let descriptor = "android.os.IServiceManager".to_string();
        data.enforce_interface(&descriptor)?;
        let args = codec::read_args(data, &method.args, &descriptor, &method.name)?;
        let args_summary = trace::summary_args(&args);

        let mut reply_values = Vec::new();
        match method.name.as_str() {
            "getService" | "checkService" => {
                let name = args.first().and_then(|v| v.as_str()).unwrap_or_default();
                let binder = self.check_service(name)?;
                reply_values.push(crate::value::Value::Binder(binder));
            }
            "listServices" => {
                let mut names = self.service_names();
                names.sort_unstable();
                reply_values.push(crate::value::Value::StringArray(Some(
                    names.into_iter().map(|n| Some(n.to_string())).collect(),
                )));
            }
            "isDeclared" => {
                let name = args.first().and_then(|v| v.as_str()).unwrap_or_default();
                reply_values.push(crate::value::Value::Bool(self.is_declared(name)));
            }
            // `registerForNotifications(String, IServiceCallback)`: AOSP stores
            // the callback and calls it at once when the service already exists
            // (`servicemanager/ServiceManager.cpp:527-570`, including the
            // `mNameToService.find(name) != end` immediate `onRegistration`).
            // **Intentional Raydo deviation** (keep it; `docs/FINDINGS.md`
            // F-0015): a name that is neither registered nor declared by a
            // shipped module can never appear here
            // (there is no VINTF manifest and no lazy service start), so the
            // registration is refused with `EX_ILLEGAL_ARGUMENT` and the reason.
            // AOSP would accept it and never fire, which is exactly the endless
            // `waitForService` sleep an agent hit on a module name (the
            // guest-side complaint travels back as the exception message, which
            // libbinder logs as "Failed to registerForNotifications ...").
            "registerForNotifications" => {
                let name = args
                    .first()
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let Some(callback) = args.get(1).and_then(crate::value::Value::as_binder) else {
                    return Err(ServiceError::BadRequest {
                        interface: descriptor,
                        method: method.name.clone(),
                        detail: "registerForNotifications needs an IServiceCallback binder"
                            .to_string(),
                    });
                };
                if name.trim().is_empty() {
                    return Err(ServiceError::BadRequest {
                        interface: descriptor,
                        method: method.name.clone(),
                        detail: "registerForNotifications needs a non-empty service name"
                            .to_string(),
                    });
                }
                if !self.is_declared(&name) {
                    return Err(ServiceError::BadRequest {
                        interface: descriptor,
                        method: method.name.clone(),
                        detail: format!(
                            "no service {name:?} is registered or declared by any module; it can never appear, so waiting for it would never return (AOSP's servicemanager would accept this registration and never fire it)"
                        ),
                    });
                }
                self.notifications.push(PendingNotification {
                    name: name.clone(),
                    callback,
                });
                // AOSP fires immediately for an already-registered name.
                self.notify_registered(&name);
            }
            "unregisterForNotifications" => {
                let name = args
                    .first()
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let callback = args.get(1).and_then(crate::value::Value::as_binder);
                let before = self.notifications.len();
                self.notifications.retain(|notification| {
                    !(notification.name == name && Some(notification.callback) == callback)
                });
                if self.notifications.len() == before {
                    // AOSP: EX_ILLEGAL_STATE, "Nothing to unregister."
                    return Err(ServiceError::IllegalState {
                        component: "servicemanager",
                        detail: format!(
                            "Trying to unregister callback, but none exists for {name:?} (AOSP: \"Nothing to unregister\")"
                        ),
                    });
                }
            }
            "addService" => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: descriptor,
                    code: method.code,
                    method: method.name.clone(),
                })
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: descriptor,
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        }
        let info = CallInfo {
            interface: descriptor,
            method: method.name.clone(),
            args: args_summary,
            reply: trace::summary_args(&reply_values),
        };
        Ok((info, reply_values))
    }

    /// Drain the raw (`raw_transact`-owned) deliveries of **every** live
    /// service object.
    ///
    /// The binder peer calls this on its idle tick so a delivery that was not
    /// caused by a transaction still reaches the guest — the in-process IME's
    /// hide is driven by a key on the input channel, and its `IWindow` insets
    /// callbacks are what make the app relayout for that key.
    pub fn drain_raw_deliveries_all(&mut self) -> Vec<PendingDelivery> {
        let mut out = Vec::new();
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                out.extend(object.drain_raw_deliveries());
            }
        }
        for object in self.dynamic.values_mut() {
            out.extend(object.drain_raw_deliveries());
        }
        out
    }

    /// Drain `system -> app` deliveries queued by service handlers.
    pub fn take_deliveries(&mut self) -> Vec<PendingDelivery> {
        self.start_ready_download_jobs();
        let mut out = std::mem::take(&mut self.deliveries);
        let mut added_accounts = Vec::new();
        if let Some(account) = self.account.as_ref().and_then(std::sync::Weak::upgrade) {
            let (deliveries, stale_nodes, added) = {
                let mut state = account
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    state.take_deliveries(),
                    state.take_stale_nodes(),
                    state.take_added_accounts(),
                )
            };
            for node in stale_nodes {
                self.drop_dynamic_node(node);
            }
            out.extend(deliveries);
            added_accounts = added;
        }
        if let Some(sync) = self.sync.as_ref().and_then(std::sync::Weak::upgrade) {
            let (deliveries, stale_nodes, retained, released) = {
                let mut state = sync
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (name, kind) in &added_accounts {
                    state.on_account_added(name, kind);
                }
                (
                    state.take_deliveries(),
                    state.take_stale_nodes(),
                    state.take_retained(),
                    state.take_released(),
                )
            };
            for node in stale_nodes {
                self.drop_dynamic_node(node);
            }
            for binder in retained {
                self.retain_binder(binder);
            }
            for binder in released {
                self.release_binder(binder);
            }
            out.extend(deliveries);
        }
        out.extend(self.take_ams_receiver_deliveries());
        out.extend(self.take_settings_deliveries());
        if let Some(notif) = &self.notification {
            if let Ok(mut st) = notif.lock() {
                out.extend(st.drain_toast_deliveries());
            }
        }
        out
    }

    /// Drain non-fatal unsupported-API notes produced while answering calls.
    pub fn take_unsupported_notes(&mut self) -> Vec<UnsupportedNote> {
        std::mem::take(&mut self.unsupported_notes)
    }

    /// Queue non-fatal unsupported-API notes from a direct dispatch call.
    pub fn extend_unsupported_notes(&mut self, notes: Vec<UnsupportedNote>) {
        self.unsupported_notes.extend(notes);
    }

    /// The `IIntentReceiver.performReceive` deliveries the session's AMS state
    /// queued but no AMS transaction drained.
    ///
    /// `IIntentSender.send` is served by a **dynamic** object, so a fired
    /// `getBroadcast` sender's matches never pass through
    /// [`crate::atms::AtmsService::call`]. The peer drains the host after every
    /// transaction and control op, so the same drain carries them — one
    /// delivery path for host-originated broadcasts, module broadcasts and a
    /// fired `PendingIntent`.
    fn take_ams_receiver_deliveries(&mut self) -> Vec<PendingDelivery> {
        let missing = self
            .entries
            .get("android.app.IActivityManager")
            .map_or(true, |entry| entry.object.is_none());
        if missing {
            if let Some(state) = self.atms.as_ref() {
                let expired = state
                    .lock()
                    .map(|mut state| {
                        state
                            .ams
                            .expire_ordered_broadcasts(std::time::Instant::now())
                    })
                    .unwrap_or(false);
                if expired {
                    let _ = self.ensure("android.app.IActivityManager");
                }
            }
        }
        let mut out = Vec::new();
        loop {
            if let Some(service) = self.activity_service() {
                out.extend(service.take_receiver_deliveries());
            }
            out.extend(self.take_manifest_receiver_deliveries());
            let more = self
                .activity_service()
                .is_some_and(|service| service.has_receiver_deliveries());
            if !more {
                break;
            }
        }
        if let Some(state) = self.atms.as_ref() {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            out.extend(std::mem::take(&mut state.ams.pending_intent_deliveries));
            state.refresh_uid_observers();
            out.extend(std::mem::take(&mut state.pending_uid_deliveries));
        }
        out.extend(self.take_accessibility_deliveries());
        out.extend(self.take_started_service_deliveries());
        out
    }

    pub fn take_accessibility_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        let Some(a11y) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) else {
            return Vec::new();
        };
        let requests = a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_spawn_requests();
        requests
            .into_iter()
            .map(|(package, class)| crate::ams::ProcessSpawnRequest {
                process_name: package.clone(),
                component: format!("{package}/{class}"),
                package,
                reason: "bindService".into(),
                isolated: false,
            })
            .collect()
    }

    fn take_started_service_deliveries(&mut self) -> Vec<PendingDelivery> {
        if !self.host_side_services {
            return Vec::new();
        }
        let Some(state) = self.ams_state() else {
            return Vec::new();
        };
        let now = std::time::Instant::now();
        let (processes, work, retired) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let retired = state.ams.host_services.take_retired_tokens();
            if state.ams.host_services.starts.is_idle() && retired.is_empty() {
                return Vec::new();
            }
            let processes: Vec<crate::service_start::ProcessHandle> = state
                .processes
                .iter()
                .filter_map(|p| {
                    p.app_thread.map(|thread| crate::service_start::ProcessHandle {
                        tag: p.tag,
                        package: p.package_name.clone(),
                        process_name: p.process_name.clone(),
                        thread,
                    })
                })
                .collect();
            let work = state.ams.host_services.plan_starts(&processes, now);
            (processes, work, retired)
        };
        for token in retired {
            self.drop_dynamic_node(BinderId(token));
        }
        let mut services = std::collections::BTreeMap::new();
        let mut tokens = std::collections::BTreeMap::new();
        for item in &work {
            let key = format!("{}/{}", item.package, item.class);
            let Some(record) = self.service_record(&item.package, &item.class) else {
                continue;
            };
            services.insert(key.clone(), record);
            if item.needs_token {
                let token = self.register_dynamic(
                    "android.app.ServiceToken",
                    Box::new(crate::service_bind::ServiceToken),
                );
                tokens.insert(key, token);
            }
        }
        let (deliveries, effects, unused_tokens) = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let deliveries = state
                .ams
                .host_services
                .apply_starts(&processes, &services, &tokens, now);
            let effects = state.ams.host_services.starts.take_effects();
            state.ams.drop_stopped_started_services();
            let unused: Vec<BinderId> = tokens
                .values()
                .copied()
                .filter(|token| state.ams.host_services.by_token(token.0).is_none())
                .collect();
            (deliveries, effects, unused)
        };
        for token in unused_tokens {
            self.drop_dynamic_node(token);
        }
        for effect in effects {
            self.apply_foreground_effect(effect);
        }
        deliveries
    }

    fn apply_foreground_effect(&mut self, effect: crate::service_start::ForegroundEffect) {
        use crate::service_start::ForegroundEffect;
        const NOTIFICATION_MANAGER: &str = "android.app.INotificationManager";
        let Ok(object) = self.ensure(NOTIFICATION_MANAGER) else {
            return;
        };
        match effect {
            ForegroundEffect::Post {
                package,
                id,
                notification,
            } => {
                let Some(method) =
                    raydo_aidl::lookup_by_name(NOTIFICATION_MANAGER, "enqueueNotificationWithTag")
                else {
                    return;
                };
                let args = [
                    crate::value::Value::Str(Some(package.clone())),
                    crate::value::Value::Str(Some(package.clone())),
                    crate::value::Value::Str(None),
                    crate::value::Value::Int(id),
                    crate::value::Value::Parcelable(notification),
                    crate::value::Value::Int(0),
                ];
                if let Err(error) = object.call(NOTIFICATION_MANAGER, method, &args) {
                    eprintln!(
                        "raydo-services: the foreground notification of {package} ({id}) was not posted: {error}"
                    );
                }
            }
            ForegroundEffect::Release {
                package,
                id,
                remove,
                clear_ongoing,
            } => {
                if let Some(service) = object.as_any_mut().and_then(|any| {
                    any.downcast_mut::<crate::modules::notifications::NotificationsService>()
                }) {
                    service.stop_foreground(&package, id, remove, clear_ongoing);
                    return;
                }
                if !remove {
                    return;
                }
                let Some(method) =
                    raydo_aidl::lookup_by_name(NOTIFICATION_MANAGER, "cancelNotificationWithTag")
                else {
                    return;
                };
                let args = [
                    crate::value::Value::Str(Some(package.clone())),
                    crate::value::Value::Str(Some(package)),
                    crate::value::Value::Str(None),
                    crate::value::Value::Int(id),
                    crate::value::Value::Int(0),
                ];
                let _ = object.call(NOTIFICATION_MANAGER, method, &args);
            }
        }
    }

    /// [`crate::ams::AmsState::protected_broadcast_warning`] of this Session.
    pub fn protected_broadcast_warning(&mut self) -> Option<serde_json::Value> {
        self.ams_state()?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ams
            .protected_broadcast_warning()
    }

    pub fn started_services_status(&mut self) -> Option<serde_json::Value> {
        if !self.host_side_services {
            return None;
        }
        let state = self.ams_state()?;
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let table = &state.ams.host_services;
        if table.starts.is_idle() && table.starts.events().is_empty() {
            return None;
        }
        Some(table.started_services_json(std::time::Instant::now()))
    }

    /// `AccessibilityManagerService`'s settings observer, as a pull.
    ///
    /// AOSP learns that `Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES` /
    /// `ACCESSIBILITY_ENABLED` changed from its `SettingsObserver` →
    /// `onUserStateChangedLocked` → `setEnabledServices` → `bindServices`, and
    /// binds or unbinds the affected service. Raydo's enable set is writable
    /// from two places that share only the settings table (a guest
    /// `ContentResolver` put and the module's own control op), so the same
    /// reconciliation runs where the session drains its deliveries — after
    /// every transaction and control op, exactly the point the settings write
    /// becomes visible to the system.
    fn take_accessibility_deliveries(&mut self) -> Vec<PendingDelivery> {
        let deliveries = self
            .entries
            .get_mut("android.view.accessibility.IAccessibilityManager")
            .and_then(|entry| entry.object.as_mut())
            .and_then(|object| object.as_any_mut())
            .and_then(|any| any.downcast_mut::<crate::misc::A11yService>())
            .map(crate::misc::A11yService::sync_from_settings)
            .unwrap_or_default();
        let stale = self
            .a11y
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|a11y| {
                std::mem::take(
                    &mut a11y
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .drop_connection_node,
                )
            });
        if stale {
            self.drop_accessibility_connection_node();
        }
        deliveries
    }

    /// `ActivityThread.handleReceiver` for every manifest `<receiver>` a
    /// broadcast matched.
    ///
    /// Stock `BroadcastQueue` copies the broadcast intent, sets the receiver's
    /// component on the copy, resolves the package's `ActivityInfo` and calls
    /// `IApplicationThread.scheduleReceiver` on the **owning process**, which
    /// instantiates the class and runs `onReceive` on its main thread. Raydo's
    /// host has no Java, so the same request is one `PendingDelivery`; the only
    /// case that cannot be served is a package with no running process (a
    /// device would start it, and starting processes is the launcher's
    /// decision — the ATMS reports that case instead of fabricating a receiver).
    fn take_manifest_receiver_deliveries(&mut self) -> Vec<PendingDelivery> {
        let matches = self
            .entries
            .get_mut("android.app.IActivityManager")
            .and_then(|entry| entry.object.as_mut())
            .and_then(|object| object.as_any_mut())
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
            .map(crate::atms::AtmsService::take_manifest_receiver_matches)
            .unwrap_or_default();
        self.encode_manifest_receiver_deliveries(matches)
    }

    fn encode_manifest_receiver_deliveries(
        &mut self,
        matches: Vec<crate::ams::PendingManifestReceiver>,
    ) -> Vec<PendingDelivery> {
        if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
            eprintln!(
                "RAYDOATMS manifest-matches drained={} ({:?})",
                matches.len(),
                matches
                    .iter()
                    .map(|m| format!("{}/{}", m.package, m.class))
                    .collect::<Vec<_>>()
            );
        }
        if matches.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for receiver in matches {
            let thread = self
                .entries
                .get_mut("android.app.IActivityManager")
                .and_then(|entry| entry.object.as_mut())
                .and_then(|object| object.as_any_mut())
                .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
                .and_then(|service| service.app_thread_for_package(&receiver.package));
            let Some(thread) = thread else {
                eprintln!("RAYDOATMS scheduleReceiver: no app thread for {}", receiver.package);
                self.manifest_receiver_undelivered(&receiver);
                continue;
            };
            if let Some(delivery) = self.manifest_delivery_for_thread(&receiver, thread) {
                if std::env::var_os("RAYDO_ATMS_TRACE").is_some() {
                    eprintln!(
                        "RAYDOATMS scheduleReceiver {}/{} thread={thread:#x} bytes={}",
                        receiver.package,
                        receiver.class,
                        delivery.data.data_size()
                    );
                }
                out.push(delivery);
            } else {
                eprintln!(
                    "raydo-services: manifest receiver {}/{} not delivered or not encodable",
                    receiver.package, receiver.class
                );
                self.manifest_receiver_undelivered(&receiver);
            }
        }
        out
    }

    /// Free the process of a manifest receiver that got no delivery, so the next
    /// receiver can start.
    fn manifest_receiver_undelivered(&mut self, receiver: &crate::ams::PendingManifestReceiver) {
        if let Some(service) = self.activity_service() {
            service.manifest_receiver_undelivered(receiver);
        }
    }

    fn activity_service(&mut self) -> Option<&mut crate::atms::AtmsService> {
        self.entries
            .get_mut("android.app.IActivityManager")
            .and_then(|entry| entry.object.as_mut())
            .and_then(|object| object.as_any_mut())
            .and_then(|any| any.downcast_mut::<crate::atms::AtmsService>())
    }

    fn manifest_delivery_for_thread(
        &mut self,
        receiver: &crate::ams::PendingManifestReceiver,
        thread: u64,
    ) -> Option<PendingDelivery> {
        let method = raydo_aidl::lookup_by_name(
            "android.app.IApplicationThread",
            "scheduleReceiver",
        )?;
        let info = self.manifest_activity_info(&receiver.package, &receiver.class)?;
        let args = manifest_schedule_receiver_args(receiver, &receiver.intent, &info);
        let data =
            crate::codec::build_request("android.app.IApplicationThread", &method, &args).ok()?;
        Some(PendingDelivery {
            target: raydo_parcel::BinderId(thread),
            interface: "android.app.IApplicationThread".into(),
            code: method.code,
            method: method.name.clone(),
            data,
        })
    }

    /// The `ActivityInfo` a manifest receiver is instantiated with, read from
    /// the installed package's own record (the same `ApplicationInfo` the
    /// process was bound with, so `ActivityThread.getPackageInfoNoCheck`
    /// reuses the bound `LoadedApk`: class loader, data dir and all).
    fn manifest_activity_info(
        &mut self,
        package: &str,
        class: &str,
    ) -> Option<crate::value::Parcelable> {
        let object = self.ensure("android.content.pm.IPackageManager").ok()?;
        let pms = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::pms::PmsService>())?;
        let installed = pms
            .shared_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages
            .iter()
            .find(|installed| installed.app.package_name == package)
            .cloned()?;
        Some(
            crate::pms::ActivityInfo {
                name: class.to_string(),
                package_name: package.to_string(),
                launch_mode: 0,
                document_launch_mode: 0,
                declared: Default::default(),
                max_recents: 0,
                flags: 0,
                theme: 0,
                label_res: 0,
                non_localized_label: None,
                exported: true,
                parent_activity_name: String::new(),
                meta_data: Vec::new(),
            }
            .to_parcelable(&installed.app),
        )
    }

    /// Drain the deliveries a **dynamic** object produced from its own thread
    /// (a module's timed feed: `location`'s `play_track`, a sensor or camera
    /// stream).
    ///
    /// Only the peer's idle tick calls this (`Peer::tick`), because a dynamic
    /// object's `drain_raw_deliveries` may take its own state lock: a caller
    /// that already holds that lock (a test scoring the compositor state, an
    /// action handler) would deadlock, which is exactly why this is not folded
    /// into [`Self::take_deliveries`].
    pub fn take_timed_deliveries(&mut self) -> Vec<PendingDelivery> {
        let now = std::time::Instant::now();
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                object.advance_timed(now);
            }
        }
        for object in self.dynamic.values_mut() {
            object.advance_timed(now);
        }
        let mut broadcasts = Vec::new();
        let mut protected = Vec::new();
        for object in self.dynamic.values_mut() {
            broadcasts.append(&mut object.drain_broadcasts());
            protected.append(&mut object.drain_protected_broadcasts());
        }
        for intent in broadcasts {
            let _ = self.broadcast_intent(&intent);
        }
        for broadcast in protected {
            let _ = self.broadcast_from_with_required_permissions(
                &crate::ams::BroadcastSender::system(),
                &broadcast.intent,
                &broadcast.required_permissions,
            );
        }
        self.start_ready_download_jobs();
        let mut out = std::mem::take(&mut self.deliveries);
        for entry in self.entries.values_mut() {
            if let Some(object) = entry.object.as_mut() {
                out.append(&mut object.drain_raw_deliveries());
            }
        }
        for object in self.dynamic.values_mut() {
            out.append(&mut object.drain_raw_deliveries());
        }
        out.extend(self.take_ams_receiver_deliveries());
        out.extend(self.take_settings_deliveries());
        // A control op that changed the accessibility enable set is drained by
        // the peer's idle tick, not by a transaction.
        out.extend(self.take_accessibility_deliveries());
        if let Some(notif) = &self.notification {
            crate::declared::drive_toasts(notif, now, false);
            if let Ok(mut st) = notif.lock() {
                out.extend(st.drain_toast_deliveries());
            }
        }
        out
    }

    /// The earliest instant at which a dynamic object's own schedule has a
    /// delivery ready (`None` = nothing scheduled, so the peer may sleep until
    /// a guest frame arrives).
    ///
    /// Read-only, and saturating: an object that is due *now* answers `now`.
    #[must_use]
    pub fn next_timed_deadline(&self) -> Option<std::time::Instant> {
        let modules = self
            .dynamic
            .values()
            .filter_map(|object| object.next_delivery_deadline())
            .min();
        let entries = self
            .entries
            .values()
            .filter_map(|entry| entry.object.as_ref())
            .filter_map(|object| object.next_delivery_deadline())
            .min();
        let ordered = self
            .entries
            .get("android.app.IActivityManager")
            .and_then(|entry| entry.object.as_ref())
            .and_then(|object| object.as_any())
            .and_then(|any| any.downcast_ref::<crate::atms::AtmsService>())
            .and_then(crate::atms::AtmsService::next_receiver_deadline)
            .or_else(|| {
                self.atms.as_ref().and_then(|state| {
                    let state = state.lock().ok()?;
                    state.ams.next_ordered_broadcast_deadline()
                })
            });
        let toast = self
            .notification
            .as_ref()
            .and_then(|n| n.lock().ok()?.next_toast_deadline());
        [modules, entries, ordered, toast, self.next_download_job_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Drain lifecycle/log events from every constructed service.
    pub fn drain_events(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for entry in self.entries.values_mut() {
            if let Some(obj) = entry.object.as_mut() {
                out.append(&mut obj.drain_events());
            }
        }
        out.sort_by_key(|e| e.seq);
        out
    }

    /// Register the Raydo standard service set.
    pub fn install_standard(&mut self) {
        crate::registry::install(self);
    }

    /// Convenience constructor with the standard service set.
    #[must_use]
    pub fn standard() -> Self {
        let mut host = Self::new();
        host.install_standard();
        host
    }

    /// W7b: the standard service set with an explicit app-window inset model.
    ///
    /// The process environment stays authoritative for [`Self::standard`];
    /// this constructor lets a test or replay driver pin the model without
    /// mutating process-global state.
    #[must_use]
    pub fn standard_with_insets(insets: crate::wms::InsetsMode) -> Self {
        let mut host = Self::new();
        crate::registry::install_with_handles_and_insets(&mut host, Some(insets));
        host
    }

    /// Run a request and return the reply values (used by the replay harness).
    pub fn invoke(
        &mut self,
        binder: BinderId,
        interface: &str,
        method_name: &str,
        args: &[crate::value::Value],
    ) -> Result<Vec<crate::value::Value>> {
        let info = raydo_aidl::lookup_by_name(interface, method_name).ok_or_else(|| {
            ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: 0,
                method: method_name.to_string(),
            }
        })?;
        let mut data = codec::build_request(interface, info, args)?;
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.transact(binder, info.code, &mut data, &mut reply, 0)?;
        reply.set_data_position(0);
        codec::parse_reply(interface, info, &mut reply)
    }

    /// The decoded interface table for an interface (test helper).
    #[must_use]
    pub fn interface(&self, descriptor: &str) -> Option<&'static InterfaceInfo> {
        raydo_aidl::interface_for_descriptor(descriptor)
    }

    /// The decoded method table for a `(descriptor, name)` pair.
    #[must_use]
    pub fn method(&self, descriptor: &str, name: &str) -> Option<&'static MethodInfo> {
        raydo_aidl::lookup_by_name(descriptor, name)
    }

    /// Render the decoded argument layout for evidence.
    #[must_use]
    pub fn layout(&self, descriptor: &str, name: &str) -> Option<Vec<WireOp>> {
        raydo_aidl::lookup_by_name(descriptor, name).map(|m| m.args.clone())
    }
}

struct CallInfo {
    interface: String,
    method: String,
    args: String,
    reply: String,
}

impl ServiceError {
    /// Render the structured error in the shape the agent evidence stream wants.
    #[must_use]
    pub fn evidence(&self) -> serde_json::Value {
        serde_json::json!({
            "code": self.code(),
            "message": self.to_string(),
            "exception_code": self.exception_code(),
            "exception": crate::exception::exception_class(self.exception_code()),
        })
    }
}

/// Write an error reply (exception header) for a failed `transact`.
pub fn write_error_reply(reply: &mut Parcel, error: &ServiceError) {
    reply.reset();
    let code = if error.exception_code() == crate::exception::EX_SERVICE_SPECIFIC {
        EX_SERVICE_SPECIFIC
    } else {
        error.exception_code()
    };
    // `write_exception` cannot fail on a fresh parcel unless the allocator does;
    // keep the signature infallible for the caller.
    let _ = write_exception(reply, code, &error.exception_message());
}

/// The error code for an interface that is deliberately not implemented here.
#[must_use]
pub fn not_owned(interface: &str, method: &str, owner: &'static str) -> ServiceError {
    ServiceError::NotOwned {
        interface: interface.to_string(),
        method: method.to_string(),
        owner,
    }
}

/// A stable error code used in tests.
pub const ERR_UNKNOWN: &str = codes::UNSUPPORTED_ANDROID_API;

fn app_ops_package_ops_json(reply: Vec<crate::value::Value>) -> Vec<serde_json::Value> {
    use crate::value::{Parcelable, Value};
    let mut out = Vec::new();
    for value in reply {
        let Value::List(Some(items)) = value else {
            continue;
        };
        for item in items {
            let Some(Parcelable::Ordered { class, values }) = item.as_parcelable() else {
                continue;
            };
            if class != crate::parcelable::PACKAGE_OPS_CLASS || values.len() != 3 {
                continue;
            }
            let package = match &values[0] {
                Value::Str(name) => name.clone(),
                _ => None,
            };
            let uid = values[1].as_int().unwrap_or(0);
            let mut entries = Vec::new();
            if let Value::List(Some(rows)) = &values[2] {
                for row in rows {
                    let Some(Parcelable::Ordered { class, values }) = row.as_parcelable() else {
                        continue;
                    };
                    if class != crate::parcelable::OP_ENTRY_CLASS || values.len() != 3 {
                        continue;
                    }
                    entries.push(serde_json::json!({
                        "op": values[0].as_int().unwrap_or(0),
                        "mode": values[1].as_int().unwrap_or(0),
                    }));
                }
            }
            out.push(serde_json::json!({
                "package": package,
                "uid": uid,
                "entries": entries,
            }));
        }
    }
    out
}

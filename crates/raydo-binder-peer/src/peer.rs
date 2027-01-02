//! The real `ServiceHost` behind the userspace binder driver.
//!
//! Responsibilities:
//!
//! * `servicemanager` (handle 0): `getService`/`checkService`/`listServices` go
//!   through [`ServiceHost::transact`] against the host's real service table;
//!   `addService` registers a Java-side local binder under a name.
//! * every other transaction: translate the driver's peer node id to the host's
//!   [`BinderId`], import the parcel (data + object table + fds), call
//!   [`ServiceHost::transact`], and export the reply parcel back.
//! * `system -> app` deliveries from [`ServiceHost::take_deliveries`] become
//!   `F_TXN` frames addressed at the Java local binder's driver handle.
//! * an unknown `(descriptor, code)` pair is logged as a structured
//!   `UNSUPPORTED_ANDROID_API` JSON line and answered with the host's exception
//!   reply. It is never turned into a success.
//!
//! # Binder id encoding across the driver
//!
//! `raydo-parcel` ids are process-local. The driver hands the peer two different
//! kinds of reference, and they must stay distinguishable:
//!
//! | peer sees | meaning | encoded [`BinderId`] |
//! |---|---|---|
//! | `BINDER_TYPE_HANDLE(W)` | a Java/local binder the driver exported (wire handle `W`) | `JAVA_TAG \| W` |
//! | `BINDER_TYPE_BINDER(N)` | one of this peer's service nodes | `N` (`NODE_TAG \| host_id`) |
//!
//! On the way back `BINDER(N)` becomes `BINDER_TYPE_HANDLE` in Java (a
//! `BinderProxy`) and `JAVA_TAG|W` becomes `BINDER_TYPE_HANDLE(W)` again so the
//! framework gets the *same* Java `Binder` object.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use raydo_parcel::binder::BINDER_TYPE_FD;
use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::{BinderId, BinderKind, FlatObject, Parcel};
use raydo_services::{codes, exception, registry, ServiceError, ServiceHost};

use crate::protocol::{
    Frame, F_DEATH, F_HELLO, F_KILL, F_REF, F_REP, F_REQ, F_RSP, F_TXN,
    F_UNREF,
    INTERFACE_TRANSACTION,
    PING_TRANSACTION, PROTOCOL_VERSION, REF_RELEASE, RSP_DEAD, SUI_BRIDGE_TRANSACTION, TF_ONE_WAY,
    TF_STATUS_CODE,
};

/// Bit 32 marks a driver wire handle (a Java local binder).
pub const JAVA_TAG: u64 = 1 << 32;
/// Bit 33 marks one of this peer's service nodes.
pub const NODE_TAG: u64 = 1 << 33;
/// Bits 34..40 of a `JAVA_TAG` id name the app **process** that owns the driver
/// wire handle in the low 32 bits (MPROC2 step 3a).
///
/// A driver wire handle is only unique inside one guest process (each process
/// has its own driver with `next_handle = 1`), so `JAVA_TAG | wire` alone would
/// make two processes collide on the same [`BinderId`] — the second process's
/// `IApplicationThread` would then receive the first process's deliveries. The
/// tag is part of the id, so a delivery is routed to the connection that owns
/// it without a separate lookup and without an ambiguous id ever existing.
pub const PROC_SHIFT: u32 = 34;
/// The tag field width (`0x3f` = tags 0..=63).
pub const PROC_MASK: u64 = 0x3f;
/// The `raydo.launch` peer node (P4a): the ART guest pushes the marshalled
/// `IApplicationThread.bindApplication` request here, and the peer delivers it
/// to the real `ApplicationThread` binder after `attachApplication`.
pub const LAUNCH_NODE: u64 = 1 << 40;
/// Bit 41 marks a **synthetic node for a binder that lives in another app
/// process** (MPROC3 step 3c).
///
/// A binder handle is only meaningful inside the process that owns it, so a
/// reply that carries another process's `BINDER_TYPE_HANDLE` would make the
/// receiver call a *different object*. The peer therefore hands the receiver a
/// node instead: `FOREIGN_FLAG | n` names `(owner_tag, owner_wire)`, and a
/// transaction addressed to it is forwarded to the owner's connection and its
/// reply relayed back. This is the routing ADR-0029 assigns to the Rust service
/// layer; the guest still sees one ordinary `IBinder` (`BinderProxy`), and its
/// `linkToDeath` works through [`crate::protocol::F_DEATH`].
pub const FOREIGN_FLAG: u64 = 1 << 41;
/// Foreign nodes one peer may allocate before it starts refusing (bounded, R1).
pub const MAX_FOREIGN_NODES: usize = 4096;

// --- bounded queues (R1 defence in depth) ---------------------------------
//
// Every structure below grows with what the *guest* does: a guest that retries a
// reverse delivery, registers binders, or asks for unsupported transactions in a
// loop would otherwise own an unbounded allocation in the host process. The
// ceilings are generous (a real launch is a few hundred transactions), and an
// overflow is a structured `ART_RESOURCE_LIMIT` outcome, never a silent drop.

/// Pending reverse deliveries held for the driver in one turn.
pub const MAX_PENDING_DELIVERIES: usize = 4096;
/// Recorded unsupported-transaction records (memory + the JSONL log).
pub const MAX_UNSUPPORTED_RECORDS: usize = 4096;
/// Recorded forwarded service transactions (the minimal-surface evidence).
pub const MAX_SERVICE_CALLS: usize = 8192;
/// Java binders the guest may register under one peer.
pub const MAX_JAVA_BINDERS: usize = 4096;
/// Framework-marshalled replies the guest may stash.
pub const MAX_LAUNCH_REPLIES: usize = 256;
/// `IServiceManager.getService` transaction codes seen on API 34 images.
/// (`getService`=1; the image build's `checkService`=2, which also returns the
/// binder for an existing name.)
const SM_GET_SERVICE: u32 = 1;
const SM_CHECK_SERVICE: u32 = 2;
/// `IApplicationThread.bindApplication` transaction code (API 34).
pub const BIND_APPLICATION_CODE: u32 = 5;
/// `raydo.launch` transaction codes: push the marshalled bind request, then
/// framework-marshalled reply parcels for service calls whose Raydo codec is not
/// API-34-exact yet (see [`Peer::launch_reply_for`]).
pub const LAUNCH_PUSH_BIND: u32 = 1;
/// Push `(descriptor, code, reply bytes)`; the reply is produced by the
/// framework's own `writeToParcel` in the guest.
pub const LAUNCH_PUSH_REPLY: u32 = 2;
/// Push a marshalled `ClientTransaction` request, to be delivered to the app
/// thread as `IApplicationThread.scheduleTransaction` (P4b). The bytes are
/// written by the framework's own `ClientTransaction.writeToParcel`.
pub const LAUNCH_PUSH_TRANSACTION: u32 = 3;
/// Mint a host-owned activity token (`register_activity_token`) and return it
/// as a strong binder. The guest uses it for an activity it launches itself,
/// so the framework keeps token identity (a `BinderProxy`, not a local
/// `Binder`, which `ActivityThread.scheduleRelaunchActivityIfPossible`
/// refuses).
pub const LAUNCH_MINT_TOKEN: u32 = 4;
/// `raydo.launch` transaction: an activity resumed that the guest did not start
/// itself, or the foreground one finished. The reply lists the live activities of
/// the process, top first ([`raydo_services::atms::AtmsState::foreground_chain`]).
pub const LAUNCH_FOREGROUND_CHAIN: u32 = 5;
/// `raydo.launch` transaction: whether the host recorded the activity token as
/// finished.
pub const LAUNCH_ACTIVITY_FINISHED: u32 = 6;
/// `IApplicationThread.scheduleTransaction` transaction code (API 34).
pub const SCHEDULE_TRANSACTION_CODE: u32 = 54;

/// One transaction the peer forwarded during the launch, for the minimal
/// service-surface report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceCall {
    /// AIDL descriptor from the request's interface token.
    pub descriptor: String,
    /// Transaction code.
    pub code: u32,
    /// AIDL method name (`code N` when the table has no entry).
    pub method: String,
}

const MASK32: u64 = 0xffff_ffff;

/// One `UNSUPPORTED_ANDROID_API` evidence record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedRecord {
    /// AIDL interface descriptor (`<unknown>` when the token was unreadable).
    pub descriptor: String,
    /// Transaction code.
    pub code: u32,
    /// Best-effort method name.
    pub method: String,
    /// Stable Raydo error code.
    pub error: String,
    /// Human-readable message.
    pub message: String,
}

impl UnsupportedRecord {
    fn to_json(&self) -> String {
        serde_json::json!({
            "kind": codes::UNSUPPORTED_ANDROID_API,
            "descriptor": self.descriptor,
            "code": self.code,
            "method": self.method,
            "error": self.error,
            "message": self.message,
        })
        .to_string()
    }
}

/// Per-connection launch state (the `raydo.launch` pushes).
///
/// Every app process performs its own `attachApplication`, pushes its own
/// `bindApplication` bytes and its own `ClientTransaction`, so this state is
/// per process and never shared.
#[derive(Debug, Default)]
struct LaunchState {
    /// `IApplicationThread.bindApplication` bytes stashed by the guest.
    bind: Option<Vec<u8>>,
    /// Where `bind` holds the null watcher and the null `UiAutomation` binder
    /// of an instrumented process.
    bind_nodes: Option<(usize, usize)>,
    /// The `IDisplayManager.getDisplayInfo` reply, marshalled by the
    /// framework's own `DisplayInfo.writeToParcel` in the guest.
    display_reply: Option<Vec<u8>>,
    /// Framework-marshalled reply parcels keyed by `(descriptor, code)`.
    replies: HashMap<(String, u32), Vec<u8>>,
    /// The `IApplicationThread` wire handle named by `attachApplication`.
    app_thread: Option<u32>,
    /// The launch delivery was queued (once).
    delivered: bool,
    /// The `IApplicationThread.scheduleTransaction` request bytes stashed by the
    /// guest (one `ClientTransaction`, framework-marshalled). The guest no
    /// longer pushes one; kept so an older guest still works.
    txn: Option<Vec<u8>>,
    /// MPROC7: the host-encoded launch request (`LaunchActivityItem` +
    /// `ResumeActivityItem`, ADR-0029 amendment) delivered to this process's
    /// app thread instead of a guest-marshalled transaction. A `Parcel` (not
    /// bytes) because its activity token is a binder object: the frame writer
    /// must emit the object table and stability record.
    host_txn: Option<Parcel>,
    /// The transaction delivery was queued (once).
    txn_delivered: bool,
}

/// One app process's connection to the peer.
///
/// Step 3a: a session accepts **N** tagged connections (one per app process).
/// Everything a connection owns that used to live on [`Peer`] — the Java binder
/// table, the launch state — lives here, because a wire handle is only unique
/// inside its own process.
#[derive(Debug)]
pub struct ProcessConn {
    /// The process tag (`0` = the primary process).
    pub tag: u32,
    /// The process name from the handshake (evidence / diagnostics).
    pub name: String,
    /// Driver wire handle -> service name registered with `addService`.
    java_binders: HashMap<u32, String>,
    /// The connection is still open.
    connected: bool,
    /// BINDERPID: the process's pid **in the host's pid namespace**, from
    /// `SO_PEERCRED` on the accepted socket. `0` until the serve loop records
    /// it (a peer driven directly by tests has no socket).
    pub pid: i32,
    /// The connection was admitted by the serve loop (a socket-backed caller).
    served: bool,
    /// The verified app uid bound by the launcher authority, when present.
    verified_uid: Option<u32>,
    guest_pid: u32,
    launch: LaunchState,
}

impl ProcessConn {
    fn new(tag: u32, name: impl Into<String>) -> Self {
        Self {
            tag,
            name: name.into(),
            java_binders: HashMap::new(),
            connected: true,
            pid: 0,
            served: false,
            verified_uid: None,
            guest_pid: 0,
            launch: LaunchState::default(),
        }
    }

    fn set_pid(&mut self, pid: i32) {
        self.pid = pid;
        self.guest_pid = guest_namespace_pid(pid).unwrap_or(0);
    }

    /// Driver wire handle -> service name registered with `addService`.
    #[must_use]
    pub fn java_binders(&self) -> &HashMap<u32, String> {
        &self.java_binders
    }

    /// True while the guest's connection is open.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.connected
    }
}

/// A caller identity verified by the session's process authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedProcess {
    /// The process tag the launcher bound to this package.
    pub tag: u32,
    /// The package the launcher assigned to the process.
    pub package: String,
    /// The app uid the package manager allocated for that package.
    pub uid: u32,
}

/// Why a connection handshake was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagRefusal {
    /// The tag is above [`crate::protocol::MAX_PROCESS_TAG`].
    OutOfRange(u32),
    /// Another live connection already claimed the tag.
    AlreadyConnected(u32),
    /// Every process slot is taken.
    TooManyProcesses(usize),
    /// No process authority entry authorizes this tag.
    Unauthorized(u32),
    /// The handshake named a different package than the authorized one.
    PackageMismatch {
        /// Tag the connection claimed.
        tag: u32,
        /// Name supplied by the handshake.
        claimed: String,
        /// Package bound to the process by the launcher.
        authorized: String,
    },
    /// The listener that accepted the connection is bound to another tag.
    ListenerMismatch {
        /// Listener's authorized tag.
        listener_tag: u32,
        /// Tag claimed by the handshake.
        claimed_tag: u32,
    },
    /// The peer process id does not match the spawned child or its descendants.
    PidMismatch {
        /// Expected spawned process id.
        expected: i32,
        /// Kernel-reported peer process id.
        observed: i32,
    },
    /// The connection sent no handshake while strict process authorization is on.
    HandshakeRequired,
    /// The process has no valid nonzero uid in the package manager.
    UnverifiedUid(u32),
}

impl TagRefusal {
    /// Stable machine-readable reason.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::OutOfRange(_) => "PROCESS_TAG_OUT_OF_RANGE",
            Self::AlreadyConnected(_) => "PROCESS_TAG_IN_USE",
            Self::TooManyProcesses(_) => "PROCESS_TABLE_FULL",
            Self::Unauthorized(_) => "PROCESS_NOT_AUTHORIZED",
            Self::PackageMismatch { .. } => "PROCESS_PACKAGE_MISMATCH",
            Self::ListenerMismatch { .. } => "PROCESS_LISTENER_MISMATCH",
            Self::PidMismatch { .. } => "PROCESS_PID_MISMATCH",
            Self::HandshakeRequired => "PROCESS_HANDSHAKE_REQUIRED",
            Self::UnverifiedUid(_) => "PROCESS_UID_UNVERIFIED",
        }
    }
}

impl std::fmt::Display for TagRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutOfRange(tag) => write!(
                f,
                "process tag {tag} is above the maximum {}",
                crate::protocol::MAX_PROCESS_TAG
            ),
            Self::AlreadyConnected(tag) => {
                write!(f, "process tag {tag} is already connected")
            }
            Self::TooManyProcesses(limit) => {
                write!(f, "the process table is full ({limit} processes)")
            }
            Self::Unauthorized(tag) => {
                write!(f, "process tag {tag} has no launcher authorization")
            }
            Self::PackageMismatch {
                tag,
                claimed,
                authorized,
            } => write!(
                f,
                "process tag {tag} claimed package {claimed:?}, authorized for {authorized:?}"
            ),
            Self::ListenerMismatch {
                listener_tag,
                claimed_tag,
            } => write!(
                f,
                "connection on listener for tag {listener_tag} claimed tag {claimed_tag}"
            ),
            Self::PidMismatch { expected, observed } => write!(
                f,
                "peer pid {observed} is not spawned process {expected} or a descendant"
            ),
            Self::HandshakeRequired => {
                write!(f, "connection sent no handshake for an authorized process")
            }
            Self::UnverifiedUid(tag) => write!(
                f,
                "process tag {tag} has no matching nonzero package uid"
            ),
        }
    }
}

/// Empty table returned for a process that never connected.
static EMPTY_BINDERS: std::sync::LazyLock<HashMap<u32, String>> =
    std::sync::LazyLock::new(HashMap::new);

/// One synthetic node the peer allocated for a binder owned by another process
/// (MPROC3 step 3c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignNode {
    /// The process whose driver wire handle this node stands for.
    pub owner_tag: u32,
    /// That process's driver wire handle.
    pub wire: u32,
    /// Processes this node was written to. The node lives while it has holders;
    /// each holder is released when its connection closes (a per-handle release
    /// needs the driver's `BC_RELEASE` path, see `docs`/`STATUS` note).
    pub holders: Vec<u32>,
}

/// Name the primary connection carries until its own handshake arrives.
const DEFAULT_PRIMARY_NAME: &str = "primary";

/// The peer. One instance serves one session (N tagged driver connections).
pub struct Peer {
    host: ServiceHost,
    log_path: Option<PathBuf>,
    log: Option<File>,
    /// One entry per app process, indexed by tag.
    conns: Vec<Option<ProcessConn>>,
    /// Deliveries produced by the direct-dispatch path (the host owns the rest).
    local_deliveries: Vec<raydo_services::PendingDelivery>,
    next_txn_seq: u32,
    /// Records written (also kept in memory for tests/evidence).
    pub unsupported: Vec<UnsupportedRecord>,
    /// Every request transaction the peer forwarded (the service surface).
    service_calls: Vec<ServiceCall>,
    /// Records/queues refused because a ceiling was reached (bounded queues).
    resource_limits: u64,
    /// Unsupported records dropped from the in-memory log once it was full.
    unsupported_dropped: u64,
    /// JSONL log lines written (`MAX_UNSUPPORTED_RECORDS` worth, at most).
    log_lines: usize,
    /// Reverse replies received from Java (peer-initiated transactions are
    /// two-way here, matching the runtime's `BinderDelivery`).
    pub reverse_replies: u64,
    /// The wire protocol version the driver announced in its `F_HELLO`.
    /// `None` means an older driver that never sent one: such a peer must not
    /// send `F_REF` (the driver would reject the frame) and keeps its nodes
    /// alive for the session, which is exactly what an old pair assumes.
    driver_protocol: Option<u32>,
    /// `F_REF` operations refused because the driver cannot be told about them.
    ref_frames_suppressed: u64,
    /// How many of those replies were `TF_STATUS_CODE` failures, i.e. libbinder
    /// never dispatched the transaction to `onTransact` (typically
    /// `UNKNOWN_TRANSACTION` from a node that was not rooted). Counting these
    /// separately is what stops "20 replies" from being read as "20 deliveries".
    pub reverse_failed: u64,
    /// Synthetic nodes for binders owned by another process, by node id.
    foreign: HashMap<u64, ForeignNode>,
    /// `(owner_tag, wire)` -> synthetic node, so one binder has one node.
    foreign_index: HashMap<(u32, u32), u64>,
    /// Next synthetic node number (1-based; [`FOREIGN_FLAG`] is the tag bit).
    foreign_next: u64,
    /// Transactions the peer forwarded to an owner, keyed by
    /// `(owner_tag, forwarded seq)` -> `(caller tag, caller seq, node)`.
    pending_foreign: HashMap<(u32, u32), (u32, u32, u64)>,
    /// Death notifications waiting for the serve loop to write them.
    pending_deaths: Vec<(u32, Frame)>,
    /// Cross-process transactions forwarded to their owner and relayed back.
    pub foreign_forwards: u64,
    /// Cross-process transactions that found no live owner (structured refusals).
    pub foreign_dead: u64,
    /// Synthetic nodes freed because no holder process is left.
    pub foreign_released: u64,
    /// Launcher-bound process identities, keyed by tag.
    authorized: HashMap<u32, AuthorizedProcess>,
    /// When true, connections must present a launcher-authorized identity.
    enforce_authorized_processes: bool,
    /// The FUSE mounts of shared storage that the serve loop watches.
    shared_mounts: Option<std::sync::Arc<raydo_services::shared_storage::SharedMounts>>,
    /// The `am instrument` run of this session, when it has one.
    instrumentation: Option<InstrumentationSeat>,
}

/// The peer half of one instrumentation run: its nodes and the injections
/// whose caller still waits for the window.
struct InstrumentationSeat {
    run: raydo_services::instrumentation::Instrumentation,
    injector: raydo_services::instrumentation::Injector,
    watcher: BinderId,
    ui_automation: BinderId,
    ui_automation_status:
        std::sync::Arc<std::sync::Mutex<raydo_services::ui_automation::ConnectionState>>,
    waiting: Vec<WaitingInjection>,
    held: Vec<HeldInjection>,
}

/// One `WAIT_FOR_FINISHED` injection without an answer.
struct WaitingInjection {
    caller_seq: u32,
    token: BinderId,
    seq: u32,
    deadline: Instant,
}

/// One injection held until the focused guest window finishes its relayout.
struct HeldInjection {
    caller_seq: u32,
    request: raydo_services::instrumentation::InjectRequest,
    target: Option<(BinderId, (i32, i32))>,
    deadline: Instant,
}

/// How long an injection waits for the focused window to report visible.
const HELD_INJECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// How often the peer reads the acks while a test waits for its input event.
const INJECTION_POLL: std::time::Duration = std::time::Duration::from_millis(2);

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("host", &self.host)
            .field("processes", &self.tags())
            .field("java_binders", &self.java_binders())
            .field("unsupported", &self.unsupported.len())
            .field("reverse_replies", &self.reverse_replies)
            .field("reverse_failed", &self.reverse_failed)
            .finish()
    }
}

impl Peer {
    /// A peer with the Raydo standard service set and no unsupported log.
    #[must_use]
    pub fn new() -> Self {
        Self::with_host(ServiceHost::standard(), None)
    }

    /// A peer whose unsupported records are appended to `path` as JSON lines.
    #[must_use]
    pub fn with_log(path: impl AsRef<Path>) -> Self {
        Self::with_host(ServiceHost::standard(), Some(path.as_ref().to_path_buf()))
    }

    /// A peer around an existing host.
    #[must_use]
    pub fn with_host(host: ServiceHost, log_path: Option<PathBuf>) -> Self {
        let log = log_path
            .as_ref()
            .and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok());
        let mut conns: Vec<Option<ProcessConn>> =
            (0..crate::protocol::MAX_PROCESSES).map(|_| None).collect();
        conns[crate::protocol::TAG_PRIMARY as usize] = Some(ProcessConn::new(
            crate::protocol::TAG_PRIMARY,
            DEFAULT_PRIMARY_NAME,
        ));
        Self {
            host,
            log_path,
            log,
            conns,
            local_deliveries: Vec::new(),
            next_txn_seq: 1,
            unsupported: Vec::new(),
            service_calls: Vec::new(),
            resource_limits: 0,
            unsupported_dropped: 0,
            log_lines: 0,
            reverse_replies: 0,
            reverse_failed: 0,
            driver_protocol: None,
            ref_frames_suppressed: 0,
            foreign: HashMap::new(),
            foreign_index: HashMap::new(),
            foreign_next: 1,
            pending_foreign: HashMap::new(),
            pending_deaths: Vec::new(),
            foreign_forwards: 0,
            foreign_dead: 0,
            foreign_released: 0,
            authorized: HashMap::new(),
            enforce_authorized_processes: false,
            shared_mounts: None,
            instrumentation: None,
        }
    }

    /// Make the primary process an instrumented one: its `bindApplication`
    /// carries the run's watcher and `UiAutomation` nodes, and it may inject
    /// input through `IInputManager`.
    pub fn set_instrumentation(
        &mut self,
        run: raydo_services::instrumentation::Instrumentation,
        input: raydo_services::window_session::input_dispatch::InputHost,
        runner: Option<raydo_services::shell::ShellRunnerHandle>,
    ) {
        use raydo_services::instrumentation as instr;
        let watcher = self
            .host
            .register_dynamic(instr::WATCHER_DESCRIPTOR, run.watcher());
        let a11y = self.host.accessibility_state().unwrap_or_else(|| {
            std::sync::Arc::new(std::sync::Mutex::new(
                raydo_services::misc::A11yState::new(),
            ))
        });
        let ui_automation_connection = self.host.register_dynamic(
            raydo_services::a11y_bind::SERVICE_CONNECTION,
            Box::new(raydo_services::a11y_bind::A11yConnectionNode::new_automation(
                std::sync::Arc::clone(&a11y),
            )),
        );
        let window_token = self.host.accessibility_window_token();
        let ui_automation_status = std::sync::Arc::new(std::sync::Mutex::new(
            raydo_services::ui_automation::ConnectionState::default(),
        ));
        let ui_automation = self.host.register_dynamic(
            raydo_services::ui_automation::UI_AUTOMATION_DESCRIPTOR,
            Box::new(
                raydo_services::ui_automation::UiAutomationConnection::with_status(
                    a11y,
                    ui_automation_connection,
                    window_token,
                    std::sync::Arc::clone(&ui_automation_status),
                )
                .with_runner(runner),
            ),
        );
        self.instrumentation = Some(InstrumentationSeat {
            run,
            injector: instr::Injector::new(input),
            watcher,
            ui_automation,
            ui_automation_status,
            waiting: Vec::new(),
            held: Vec::new(),
        });
    }

    /// The host (tests/inspection).
    #[must_use]
    pub fn host(&self) -> &ServiceHost {
        &self.host
    }

    /// The host, mutably: a live session's module attach/detach is a service
    /// table mutation and the peer thread is the table's owner.
    #[must_use]
    pub fn host_mut(&mut self) -> &mut ServiceHost {
        &mut self.host
    }

    /// Path of the JSON-lines unsupported log, when enabled.
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
    }

    /// The live process tags, ascending (tag 0 first when connected).
    #[must_use]
    pub fn tags(&self) -> Vec<u32> {
        self.conns
            .iter()
            .flatten()
            .filter(|c| c.connected)
            .map(|c| c.tag)
            .collect()
    }

    /// How many processes are connected.
    #[must_use]
    pub fn process_count(&self) -> usize {
        self.tags().len()
    }

    /// One process's connection state.
    #[must_use]
    pub fn process(&self, tag: u32) -> Option<&ProcessConn> {
        self.conns.get(tag as usize).and_then(Option::as_ref)
    }

    /// A process's name from the handshake.
    #[must_use]
    pub fn process_name(&self, tag: u32) -> Option<&str> {
        self.process(tag).map(|c| c.name.as_str())
    }

    /// Java binders registered through `addService` by the primary process
    /// (`wire handle -> name`).
    #[must_use]
    pub fn java_binders(&self) -> &HashMap<u32, String> {
        self.java_binders_for(crate::protocol::TAG_PRIMARY)
    }

    /// Java binders registered by process `tag` (`wire handle -> name`).
    #[must_use]
    pub fn java_binders_for(&self, tag: u32) -> &HashMap<u32, String> {
        self.process(tag)
            .map_or(&EMPTY_BINDERS, |c| c.java_binders())
    }

    /// Every `(tag, wire, service name)` the session registered, ascending.
    #[must_use]
    pub fn all_java_binders(&self) -> Vec<(u32, u32, String)> {
        let mut v = Vec::new();
        for conn in self.conns.iter().flatten() {
            for (wire, name) in conn.java_binders() {
                v.push((conn.tag, *wire, name.clone()));
            }
        }
        v.sort();
        v
    }

    /// Transactions forwarded to the `ServiceHost` so far, in order (at most
    /// [`MAX_SERVICE_CALLS`]: the oldest are dropped and counted).
    #[must_use]
    pub fn service_calls(&self) -> &[ServiceCall] {
        &self.service_calls
    }

    /// How many requests were refused/evicted because a peer queue was full
    /// (`ART_RESOURCE_LIMIT`).
    #[must_use]
    pub fn resource_limits(&self) -> u64 {
        self.resource_limits
    }

    /// How many unsupported records fell out of the bounded evidence log.
    #[must_use]
    pub fn unsupported_dropped(&self) -> u64 {
        self.unsupported_dropped
    }

    /// The guest pushed the `bindApplication` request bytes.
    #[must_use]
    pub fn launch_bind_len(&self) -> Option<usize> {
        self.launch_state(crate::protocol::TAG_PRIMARY)?
            .bind
            .as_ref()
            .map(Vec::len)
    }

    /// The `attachApplication` binder wire handle (primary process).
    #[must_use]
    pub fn launch_app_thread(&self) -> Option<u32> {
        self.launch_app_thread_for(crate::protocol::TAG_PRIMARY)
    }

    /// The `attachApplication` binder wire handle of process `tag`.
    #[must_use]
    pub fn launch_app_thread_for(&self, tag: u32) -> Option<u32> {
        self.launch_state(tag)?.app_thread
    }

    /// True when `bindApplication` was delivered to the app thread.
    #[must_use]
    pub fn launch_delivered(&self) -> bool {
        self.launch_delivered_for(crate::protocol::TAG_PRIMARY)
    }

    /// True when `bindApplication` was delivered to process `tag`.
    #[must_use]
    pub fn launch_delivered_for(&self, tag: u32) -> bool {
        self.launch_state(tag).is_some_and(|l| l.delivered)
    }

    /// The guest pushed a marshalled `ClientTransaction`.
    #[must_use]
    pub fn launch_txn_len(&self) -> Option<usize> {
        self.launch_state(crate::protocol::TAG_PRIMARY)?
            .txn
            .as_ref()
            .map(Vec::len)
    }

    /// True when the `scheduleTransaction` delivery was queued.
    #[must_use]
    pub fn launch_txn_delivered(&self) -> bool {
        self.launch_state(crate::protocol::TAG_PRIMARY)
            .is_some_and(|l| l.txn_delivered)
    }

    /// The framework-marshalled `getDisplayInfo` reply, if the guest pushed one.
    #[must_use]
    pub fn launch_display_reply(&self) -> Option<&[u8]> {
        self.launch_state(crate::protocol::TAG_PRIMARY)?
            .display_reply
            .as_deref()
    }

    /// A framework-marshalled reply pushed by the guest for `(descriptor, code)`.
    #[must_use]
    pub fn launch_reply_for(&self, descriptor: &str, code: u32) -> Option<&[u8]> {
        self.launch_reply_for_tag(crate::protocol::TAG_PRIMARY, descriptor, code)
    }

    /// A framework-marshalled reply pushed by process `tag`'s guest.
    #[must_use]
    pub fn launch_reply_for_tag(&self, tag: u32, descriptor: &str, code: u32) -> Option<&[u8]> {
        self.launch_state(tag)?
            .replies
            .get(&(descriptor.to_string(), code))
            .map(Vec::as_slice)
    }

    /// The wire protocol version the driver announced (`None` for a driver that
    /// predates the handshake).
    #[must_use]
    pub fn driver_protocol(&self) -> Option<u32> {
        self.driver_protocol
    }

    /// `F_REF` frames suppressed because the driver cannot receive them.
    #[must_use]
    pub fn ref_frames_suppressed(&self) -> u64 {
        self.ref_frames_suppressed
    }

    /// Take one strong reference on a guest binder (a service stored it).
    pub fn retain_binder(&mut self, id: BinderId) -> u32 {
        self.host_mut().retain_binder(id)
    }

    /// Drop one strong reference on a guest binder.
    pub fn release_binder(&mut self, id: BinderId) -> u32 {
        self.host_mut().release_binder(id)
    }

    /// Host-held references on `id` (tests and diagnostics).
    #[must_use]
    pub fn held_refs_of(&self, id: BinderId) -> u32 {
        self.host.held_refs(id)
    }

    /// Turn the host's dropped references into `F_REF` release frames, with the
    /// tag of the connection each must be written to.
    ///
    /// A node exists while the host references it: this is the message that
    /// tells the driver to unroot and free it (→ `BR_RELEASE` + `BR_DECREFS` on
    /// the guest). Drivers that did not announce protocol v2 never get one.
    ///
    /// A guest binder id carries its owning process ([`owner_process`]), so the
    /// release goes to the connection whose driver owns the node — the same
    /// routing a delivery uses.
    fn take_ref_frames(&mut self) -> Vec<(u32, Frame)> {
        let released = self.host.take_released_binders();
        if released.is_empty() {
            return Vec::new();
        }
        if self.driver_protocol.unwrap_or(0) < 2 {
            self.ref_frames_suppressed += released.len() as u64;
            return Vec::new();
        }
        released
            .into_iter()
            .filter_map(|id| {
                let wire = java_wire(id)?;
                let tag = owner_process(id).unwrap_or(crate::protocol::TAG_PRIMARY);
                Some((
                    tag,
                    Frame::plain(F_REF, 0, REF_RELEASE, 0, u64::from(wire), Vec::new()),
                ))
            })
            .collect()
    }

    /// Release the host-held references on binders **owned by process `tag`**
    /// (its connection closed; the nodes it exported are gone).
    ///
    /// Returns what was released. The frames this queues are for a driver that
    /// no longer exists, so the caller drains them with [`Self::take_ref_frames`]
    /// only to keep the accounting honest (a long-lived peer must not keep a
    /// reference table for a process that is gone).
    pub fn release_process_refs(&mut self, tag: u32) -> Vec<BinderId> {
        let owned: Vec<BinderId> = self
            .host
            .held_ref_ids()
            .into_iter()
            .filter(|id| owner_process(*id) == Some(tag))
            .collect();
        for id in &owned {
            while self.host.release_binder(*id) > 0 {}
        }
        owned
    }

    /// The whole session is gone (its last driver connection closed, or the
    /// runtime is being torn down): release every strong reference the host
    /// still holds.
    ///
    /// The point is that the host does not keep a reference table for a guest
    /// that no longer exists. What was released is returned for the caller's
    /// log; the `F_REF` frames this queues have no live driver and are
    /// suppressed (`ref_frames_suppressed`) by the next drain.
    pub fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.host.release_all_refs()
    }

    fn launch_state(&self, tag: u32) -> Option<&LaunchState> {
        self.process(tag).map(|c| &c.launch)
    }

    fn launch_state_mut(&mut self, tag: u32) -> Option<&mut LaunchState> {
        self.conns
            .get_mut(tag as usize)
            .and_then(Option::as_mut)
            .map(|c| &mut c.launch)
    }

    /// Let the serve loop start the shared storage of a process on its first use.
    pub fn set_shared_mounts(
        &mut self,
        mounts: std::sync::Arc<raydo_services::shared_storage::SharedMounts>,
    ) {
        self.shared_mounts = Some(mounts);
    }

    /// The mounts that [`Self::set_shared_mounts`] attached.
    #[must_use]
    pub fn shared_mounts(
        &self,
    ) -> Option<&std::sync::Arc<raydo_services::shared_storage::SharedMounts>> {
        self.shared_mounts.as_ref()
    }

    /// Turn on strict process authorization. When enabled, a connection is
    /// admitted only through a launcher-authorized listener and identity, and
    /// `caller_identity` never trusts a frame-supplied uid.
    pub fn set_enforce_authorized_processes(&mut self, enforce: bool) {
        self.enforce_authorized_processes = enforce;
    }

    /// Whether strict process authorization is enabled.
    #[must_use]
    pub fn enforce_authorized_processes(&self) -> bool {
        self.enforce_authorized_processes
    }

    /// Bind `(package, uid)` to process `tag` from trusted launcher state.
    pub fn authorize_process(
        &mut self,
        tag: u32,
        package: impl Into<String>,
        uid: u32,
    ) -> Result<(), TagRefusal> {
        let package = package.into();
        if tag > crate::protocol::MAX_PROCESS_TAG {
            return Err(TagRefusal::OutOfRange(tag));
        }
        if package.is_empty() || uid == 0 || uid == raydo_parcel::UNAUTHENTICATED_UID {
            return Err(TagRefusal::UnverifiedUid(tag));
        }
        self.authorized.insert(
            tag,
            AuthorizedProcess {
                tag,
                package,
                uid,
            },
        );
        Ok(())
    }

    /// Remove a tag's launcher authorization (the process instance ended).
    pub fn revoke_authorized_process(&mut self, tag: u32) {
        self.authorized.remove(&tag);
    }

    /// The launcher authorization bound to `tag`, when present.
    #[must_use]
    pub fn authorized_process(&self, tag: u32) -> Option<&AuthorizedProcess> {
        self.authorized.get(&tag)
    }

    /// Mark the process connection admitted by the serve loop.
    pub fn mark_process_served(&mut self, tag: u32) {
        if let Some(conn) = self.conns.get_mut(tag as usize).and_then(Option::as_mut) {
            conn.served = true;
        }
    }

    /// Register a driver connection's process tag (the `F_HELLO` handshake).
    ///
    /// Tag 0 is the primary process and always exists; a hello for it only
    /// records the name. A duplicate, out-of-range or overflowing tag is a
    /// [`TagRefusal`] — the caller must refuse the connection, never silently
    /// fold it into another process.
    pub fn register_process(&mut self, tag: u32, name: &str) -> Result<(), TagRefusal> {
        self.register_process_with_pid(tag, name, 0)
    }

    /// [`Self::register_process`] for a connection whose peer pid the serve loop
    /// already read from `SO_PEERCRED` (BINDERPID).
    ///
    /// `pid` is the host-visible pid (the number `ps` and `ProcessRecord.pid`
    /// show), not the guest's namespace-local `getpid()`. `0` means "not known"
    /// and is recorded as such, never replaced by a guess.
    pub fn register_process_with_pid(
        &mut self,
        tag: u32,
        name: &str,
        pid: i32,
    ) -> Result<(), TagRefusal> {
        if tag > crate::protocol::MAX_PROCESS_TAG {
            return Err(TagRefusal::OutOfRange(tag));
        }
        let auth = if self.enforce_authorized_processes {
            let Some(auth) = self.authorized.get(&tag).cloned() else {
                return Err(TagRefusal::Unauthorized(tag));
            };
            if !name.is_empty() && name != auth.package {
                return Err(TagRefusal::PackageMismatch {
                    tag,
                    claimed: name.to_string(),
                    authorized: auth.package.clone(),
                });
            }
            if auth.uid == 0 || auth.uid == raydo_parcel::UNAUTHENTICATED_UID {
                return Err(TagRefusal::UnverifiedUid(tag));
            }
            if !self.host.package_uid_authorized(&auth.package, auth.uid) {
                return Err(TagRefusal::UnverifiedUid(tag));
            }
            Some(auth)
        } else {
            None
        };
        let resolved_name = match &auth {
            Some(auth) => auth.package.clone(),
            None if name.is_empty() => format!("process-{tag}"),
            None => name.to_string(),
        };
        if self.conns.len() < crate::protocol::MAX_PROCESSES {
            self.conns
                .resize_with(crate::protocol::MAX_PROCESSES, || None);
        }
        let slot = &mut self.conns[tag as usize];
        match slot {
            Some(conn) if conn.connected => {
                if auth.is_some() && conn.served {
                    return Err(TagRefusal::AlreadyConnected(tag));
                }
                if tag == crate::protocol::TAG_PRIMARY {
                    // The primary process re-announcing itself (a driver that
                    // reconnects after a restart) keeps its state and just
                    // updates the name / pid.
                    if !resolved_name.is_empty() {
                        conn.name = resolved_name.clone();
                    }
                    if pid != 0 {
                        conn.set_pid(pid);
                    }
                    if let Some(auth) = &auth {
                        conn.verified_uid = Some(auth.uid);
                    }
                    let package = conn.name.clone();
                    self.record_process_started(tag, &package, pid);
                    return Ok(());
                }
                Err(TagRefusal::AlreadyConnected(tag))
            }
            _ => {
                eprintln!(
                    "raydo-binder-peer: process tag {tag} connected ({resolved_name}, host pid {pid})"
                );
                let mut conn = ProcessConn::new(tag, resolved_name.clone());
                conn.set_pid(pid);
                if let Some(auth) = &auth {
                    conn.verified_uid = Some(auth.uid);
                }
                *slot = Some(conn);
                // MPROC4 step 3b: a process exists from the moment its guest
                // connects, exactly where `ActivityManagerService
                // .startProcessLocked` creates the record on a device. The
                // activity manager's `ProcessRecord` is per tag, so the attach
                // and the process list name the right package.
                self.record_process_started(tag, &resolved_name, pid);
                Ok(())
            }
        }
    }

    /// BINDERPID: record the host-visible pid of process `tag`'s connection.
    ///
    /// Called by the serve loop right after the handshake names the tag (the
    /// credential is read from the socket, so it is the kernel's answer, not
    /// the guest's claim), and again if the activity manager needs to know.
    pub fn set_process_pid(&mut self, tag: u32, pid: i32) {
        if pid == 0 {
            return;
        }
        if let Some(conn) = self.conns.get_mut(tag as usize).and_then(Option::as_mut) {
            conn.set_pid(pid);
            let package = conn.name.clone();
            self.record_process_started(tag, &package, pid);
        }
    }

    /// MPROC4 step 3b: tell the activity manager that process `tag` exists.
    ///
    /// The peer owns the handshake (the first thing a guest does) and the
    /// activity manager owns the `ProcessRecord`; the package name comes from the
    /// guest's own `RAYDO_PROCESS_NAME` and the pid from the accepted socket, so
    /// nothing is invented here. The uid is the one the package manager
    /// allocated for that package (`PmsState::uid_packages`), which is what
    /// differs per app in a multi-process session — the socket's uid is the
    /// sandbox's mapped 1000 and says nothing about the app.
    fn record_process_started(&mut self, tag: u32, package: &str, pid: i32) {
        let (uid, package) = if self.enforce_authorized_processes {
            let Some(auth) = self.authorized.get(&tag).cloned() else {
                return;
            };
            (auth.uid as i32, auth.package)
        } else {
            (self.host.package_uid(package).unwrap_or(0), package.to_string())
        };
        let Ok(object) = self.host.ensure("android.app.IActivityTaskManager") else {
            return;
        };
        if let Some(atms) = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
        {
            atms.note_process_started(tag, &package, uid, pid);
            if let Some(guest_pid) = guest_namespace_pid(pid) {
                atms.note_guest_pid(tag, guest_pid as i32);
            }
        }
    }

    /// The pid the activity manager recorded for process `tag` (BINDERPID).
    pub fn process_pid(&mut self, tag: u32) -> Option<i32> {
        let state = self.atms_service_mut()?.shared_state();
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.process(tag).map(|p| p.pid).filter(|pid| *pid != 0)
    }

    /// The uid the activity manager recorded for process `tag` (BINDERPID).
    pub fn process_uid(&mut self, tag: u32) -> Option<i32> {
        let state = self.atms_service_mut()?.shared_state();
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.process(tag).map(|p| p.uid).filter(|uid| *uid != 0)
    }

    fn effective_process_uid(&mut self, tag: u32) -> Option<u32> {
        if let Some(uid) = self.process(tag).and_then(|conn| conn.verified_uid) {
            if uid != 0 && uid != raydo_parcel::UNAUTHENTICATED_UID {
                return Some(uid);
            }
        }
        self.process_uid(tag)
            .and_then(|uid| u32::try_from(uid).ok())
            .filter(|uid| *uid != 0)
    }

    /// BINDERPID: the caller identity a transaction from process `tag` runs
    /// with, i.e. what `Binder.getCallingUid/Pid` must answer inside the host
    /// service that handles it.
    ///
    /// The connection is the authority: the pid is what `SO_PEERCRED` reported
    /// for that process's socket and the uid is the activity manager's
    /// `ProcessRecord`. Both are per process, never per transaction, so a
    /// process cannot claim someone else's identity. A connection the serve
    /// loop has not named (a unit test, a peer driven without a socket) falls
    /// back to the identity the frame carries, and a frame that carries none
    /// (a v3 driver, whose last header bytes were `reserved`) reports the
    /// unknown sender `(0, 0)` exactly as before — never a fabricated one.
    #[must_use]
    pub fn caller_identity(&mut self, tag: u32, frame: &Frame) -> (u32, i32) {
        let tracked = self
            .process(tag)
            .is_some_and(|c| c.connected && (c.served || self.enforce_authorized_processes));
        let conn_pid = self
            .process(tag)
            .map(|c| c.pid)
            .filter(|pid| *pid != 0);
        let serviced = self.process_uid(tag).map(|uid| uid as u32);
        let verified = self.process(tag).and_then(|c| c.verified_uid);
        if self.enforce_authorized_processes {
            // Strict authorization uses only the launcher-verified package UID;
            // an absent verified_uid never falls back to the ATMS record.
            let uid = verified
                .filter(|uid| *uid != 0 && *uid != raydo_parcel::UNAUTHENTICATED_UID)
                .unwrap_or(raydo_parcel::UNAUTHENTICATED_UID);
            let pid = conn_pid
                .or_else(|| self.process_pid(tag))
                .unwrap_or(0);
            return (uid, pid);
        }
        if tracked {
            // A socket-backed legacy connection has no frame fallback: an
            // unverified process is denied, never given uid 0/1000 or the
            // frame's claimed uid.
            let uid = verified
                .or(serviced)
                .filter(|uid| *uid != 0 && *uid != raydo_parcel::UNAUTHENTICATED_UID)
                .unwrap_or(raydo_parcel::UNAUTHENTICATED_UID);
            let pid = conn_pid
                .or_else(|| self.process_pid(tag))
                .unwrap_or(0);
            return (uid, pid);
        }
        let pid = conn_pid
            .or_else(|| self.process_pid(tag))
            .unwrap_or_else(|| frame.sender_pid as i32);
        let euid = verified
            .filter(|uid| *uid != 0 && *uid != raydo_parcel::UNAUTHENTICATED_UID)
            .or(serviced)
            .unwrap_or(frame.sender_euid);
        (euid, pid)
    }

    /// MPROC5c: close every window session a dead process owned.
    ///
    /// A session is closed when its recorded process tag is `tag` or when one
    /// of its windows is a binder the process owned. Returns
    /// `(sessions closed, windows dropped)`.
    fn close_process_window_sessions(
        &mut self,
        tag: u32,
        window_binders: &[BinderId],
    ) -> (usize, usize) {
        let Ok(object) = self.host.ensure("android.view.IWindowManager") else {
            return (0, 0);
        };
        let Some(wms) = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::wms::WmsService>())
            .map(|wms| wms.shared_state())
        else {
            return (0, 0);
        };
        let owners = self.host.node_registrar();
        let closed = wms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_process_sessions(tag, window_binders, |binder| owners.binder_owner(binder));
        for (session, binder, windows) in &closed {
            self.host.drop_dynamic_node(*binder);
            eprintln!(
                "raydo-binder-peer: process tag {tag} disconnected: window session {session} \
                 closed ({binder:#x}, {} window(s): {windows:?})",
                windows.len(),
                binder = binder.0
            );
        }
        (
            closed.len(),
            closed.iter().map(|(_, _, windows)| windows.len()).sum(),
        )
    }

    /// MPROC5c: tell the activity manager a process is gone.
    fn record_process_died(&mut self, tag: u32, owned_binders: &[BinderId]) {
        let Ok(object) = self.host.ensure("android.app.IActivityTaskManager") else {
            return;
        };
        let mut atms_deliveries = Vec::new();
        if let Some(atms) = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
        {
            atms.note_process_died(tag);
            atms_deliveries = atms.take_pending_reverse_deliveries();
        }
        for delivery in atms_deliveries {
            self.host.queue_delivery(delivery);
        }
        // MPROC8: a caller bound to one of this process's services gets
        // `onServiceDisconnected` (`IServiceConnection.connected(name, null,
        // true)`), exactly like a device whose service process was killed. The
        // deliveries are queued on the host and written by the next drain.
        self.host
            .service_process_died_with_binders(tag, owned_binders);
    }

    /// MPROC4 step 3b: drain the spawn requests the activity manager recorded
    /// while handling frames (`startActivity`, `startService`, `bindService` to a
    /// package with no process).
    pub fn take_spawn_requests(&mut self) -> Vec<raydo_services::ams::ProcessSpawnRequest> {
        let mut requests = self.host.take_accessibility_spawn_requests();
        requests.extend(self.host.take_account_spawn_requests());
        requests.extend(self.host.take_sync_spawn_requests());
        let Ok(object) = self.host.ensure("android.app.IActivityTaskManager") else {
            return requests;
        };
        requests.extend(
            object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
                .map(raydo_services::atms::AtmsService::take_spawn_requests)
                .unwrap_or_default(),
        );
        requests
    }

    /// MPROC4 step 3b: the activity manager's process list
    /// (`tag`, package, uid, pid, `IApplicationThread`, attached).
    pub fn process_list(&mut self) -> Vec<(u32, String, i32, i32, Option<u64>, bool)> {
        let Ok(object) = self.host.ensure("android.app.IActivityTaskManager") else {
            return Vec::new();
        };
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
            .map(|atms| atms.process_list())
            .unwrap_or_default()
    }

    /// Mark a process's connection closed and drop what it owned: its Java
    /// binder table and every binder the host recorded as owned by it (a
    /// delivery to a dead process must fail, not reach another process's
    /// handle).
    ///
    /// The launch state (whether `bindApplication` and the launch
    /// `ClientTransaction` were stashed and delivered, and the app-thread wire)
    /// is **kept**: it is the record of what the host already did for this
    /// process, and the launcher reads it after the guest has ended to classify
    /// the outcome (`PeerSummary`). Dropping it here made an ordinary launch
    /// whose guest exits right after `bindApplication` look like a launch whose
    /// bind never happened (`application_created=false`, `GUEST_EXITED`). A
    /// process that reconnects under the same tag gets a fresh
    /// [`ProcessConn`] from [`Self::register_process`], so nothing stale is
    /// ever delivered to a new guest.
    ///
    /// Returns `(jave binders dropped, host binder records dropped)`.
    pub fn disconnect_process(&mut self, tag: u32) -> (usize, usize) {
        let dead_pid = self
            .process(tag)
            .map(|c| c.pid)
            .filter(|pid| *pid > 0)
            .or_else(|| self.process_pid(tag));
        let mut binders = 0;
        if let Some(slot) = self.conns.get_mut(tag as usize) {
            if let Some(conn) = slot.as_mut() {
                conn.connected = false;
                binders = conn.java_binders.len();
                conn.java_binders.clear();
                eprintln!(
                    "raydo-binder-peer: process tag {tag} disconnected 
                     ({binders} java binders dropped)"
                );
            }
        }
        // MPROC5c: the process's window sessions die with it (stock
        // `Session.kill` when the client dies): their windows, their compositor
        // layers and their host nodes go, and a later call on a stale session
        // binder fails structurally. The window binders are read before the
        // owner records are dropped.
        let window_binders = self.host.binders_of_process(tag);
        let owners = self.host.drop_process_binders(tag);
        self.close_process_window_sessions(tag, &window_binders);
        self.host
            .release_process_compositor_buffers(tag, &window_binders);
        self.host.cleanup_process_alarms(tag, &window_binders);
        if let Some(pid) = dead_pid {
            self.host.objects_process_died(pid);
        }
        // MPROC5c: the activity manager's `ProcessRecord` for the tag goes too
        // (stock `ActivityManagerService.removeProcessLocked`), so an idle-killed
        // process is not reported as running and the next intent respawns it.
        self.record_process_died(tag, &window_binders);
        // MPROC3 step 3c: the process's binders that other processes hold as
        // synthetic nodes are dead now. Release them and queue one
        // `F_DEATH` per holder (plus a structured refusal for every forwarded
        // transaction still waiting for an answer), so `linkToDeath` fires in
        // the holders instead of their next call hanging or reaching a
        // recycled handle.
        let released = self.release_foreign_of(tag);
        let freed_as_holder = self.release_foreign_holders_of(tag);
        if released > 0 {
            eprintln!(
                "raydo-binder-peer: process tag {tag} disconnected ({released} foreign nodes \
                 released, {freed_as_holder} freed as holder, {} holders notified)",
                self.pending_deaths.len()
            );
        }
        (binders, owners)
    }

    /// Handle one incoming frame and return the frames to send back.
    ///
    /// This is the primary process's connection (tag 0): the one-guest fast
    /// path every pre-MPROC2 caller and test uses.
    pub fn handle(&mut self, frame: Frame) -> Vec<Frame> {
        // The one-guest path (every pre-MPROC2 caller and test): the frames are
        // written to the single connection, whatever tag they name. A session
        // with several processes serves them with `handle_tagged`, which keeps
        // the routing.
        self.handle_tagged(crate::protocol::TAG_PRIMARY, frame)
            .into_iter()
            .map(|(_, f)| f)
            .collect()
    }

    /// Handle one frame from process `tag`'s connection.
    ///
    /// The returned frames carry the tag of the connection they must be written
    /// to: a reply goes back on the caller's connection, a reverse delivery to
    /// the process that owns the target binder.
    pub fn handle_tagged(&mut self, tag: u32, frame: Frame) -> Vec<(u32, Frame)> {
        let mut out: Vec<(u32, Frame)> = Vec::new();
        match frame.ty {
            F_HELLO => {
                // The handshake carries three facts (protocol.rs F_HELLO):
                // `seq` = wire protocol version, `code` = process tag, `data` =
                // process name. Record the version first: a peer must never use
                // a frame the driver did not advertise (`F_REF`/`F_DEATH`), and
                // a newer driver than this peer must be recorded as evidence,
                // not guessed at.
                let version = frame.seq;
                self.driver_protocol = Some(version);
                if version > PROTOCOL_VERSION {
                    let record = UnsupportedRecord {
                        descriptor: "<wire>".into(),
                        code: version,
                        method: "hello".into(),
                        error: codes::UNSUPPORTED_ANDROID_API.into(),
                        message: format!(
                            "driver speaks wire protocol v{version}, this peer v{PROTOCOL_VERSION}"
                        ),
                    };
                    self.log_unsupported(&record);
                }
                // A handshake on an established connection never carries a
                // transaction; it either confirms the tag the launcher already
                // registered (and updates the name) or reports a mismatch.
                let (hello_tag, name) = frame.hello_of().unwrap_or((tag, String::new()));
                if hello_tag != tag {
                    self.log_unsupported(&UnsupportedRecord {
                        descriptor: "<peer>".into(),
                        code: 0,
                        method: "hello".into(),
                        error: codes::UNSUPPORTED_ANDROID_API.into(),
                        message: format!(
                            "handshake for tag {hello_tag} on the connection of tag {tag}"
                        ),
                    });
                } else if !name.is_empty() && !self.enforce_authorized_processes {
                    if let Some(conn) = self.conns.get_mut(tag as usize).and_then(Option::as_mut) {
                        conn.name = name;
                    }
                }
                return out;
            }
            F_KILL => {
                let pid = frame.code as i32;
                let sig = frame.flags as i32;
                let caller_uid = self.effective_process_uid(tag);
                let target = self.conns.iter().enumerate().find_map(|(index, conn)| {
                    conn.as_ref()
                        .filter(|conn| conn.connected && conn.guest_pid == frame.code)
                        .map(|conn| (index as u32, conn.pid))
                });
                let code = if pid <= 0 || !(0..=64).contains(&sig) {
                    libc::EINVAL as u32
                } else if let Some((target_tag, host_pid)) = target {
                    let target_uid = self.effective_process_uid(target_tag);
                    if caller_uid.is_none() || target_uid != caller_uid {
                        libc::EPERM as u32
                    } else {
                        let rc = unsafe { libc::kill(host_pid, sig) };
                        if rc == 0 {
                            0
                        } else {
                            std::io::Error::last_os_error()
                                .raw_os_error()
                                .unwrap_or(libc::EINVAL) as u32
                        }
                    }
                } else {
                    libc::ESRCH as u32
                };
                out.push((
                    tag,
                    Frame::plain(F_KILL, frame.seq, code, 0, 0, Vec::new()),
                ));
            }
            F_UNREF => {
                if frame.target & NODE_TAG != 0 {
                    self.host
                        .guest_released_node(BinderId(frame.target & !NODE_TAG));
                } else if frame.target & FOREIGN_FLAG != 0 {
                    self.release_foreign_holder(frame.target, tag);
                } else {
                    let record = UnsupportedRecord {
                        descriptor: "<unref>".into(),
                        code: frame.code,
                        method: "unref".into(),
                        error: codes::UNSUPPORTED_ANDROID_API.into(),
                        message: format!("unref target {:#x} is not a host node", frame.target),
                    };
                    self.log_unsupported(&record);
                }
            }
            F_REQ => {
                // A transaction addressed to a synthetic foreign node belongs to
                // another process (MPROC3 step 3c): forward it to the owner and
                // relay the owner's reply back. It has no immediate reply, so it
                // is never written to this connection.
                if frame.target & FOREIGN_FLAG != 0 {
                    let (dest, forwarded) = self.forward_foreign(tag, frame.target, &frame);
                    out.push((dest, forwarded));
                } else if let Some(reply) = self.handle_request(tag, &frame) {
                    if frame.flags & TF_ONE_WAY == 0 {
                        out.push((tag, reply));
                    }
                }
            }
            F_REP => {
                self.reverse_replies += 1;
                // A reply to a transaction this peer forwarded from another
                // process goes back to that process, with its own seq.
                if let Some(relay) = self.relay_foreign_reply(tag, &frame) {
                    out.push(relay);
                } else if frame.flags & TF_STATUS_CODE != 0 {
                    self.reverse_failed += 1;
                    // The guest's driver answers a transaction to a node it can
                    // no longer address with a `TF_STATUS_CODE` reply instead of
                    // dropping it (the kernel's `BR_DEAD_REPLY`). That is a
                    // *lost callback*, not a log line: record it in the
                    // evidence log so a verdict can see that the framework
                    // never reached `onTransact`, and name the status.
                    let status = frame
                        .data
                        .get(..4)
                        .and_then(|b| b.try_into().ok())
                        .map(i32::from_le_bytes);
                    eprintln!(
                        "raydo-binder-peer: process {tag}: reverse delivery seq={} was NOT \
                         dispatched (TF_STATUS_CODE reply: libbinder never reached \
                         onTransact, status={:?})",
                        frame.seq, status
                    );
                    let record = serde_json::json!({
                        "kind": "REVERSE_DELIVERY_DEAD_OBJECT",
                        "seq": frame.seq,
                        // -32 = DEAD_OBJECT: the node is gone, so the host must
                        // report the callback as undeliverable (the same answer a
                        // real binder gives a transaction to a dead node).
                        "status": status,
                    })
                    .to_string();
                    self.log_line(&record);
                } else if !frame.data.is_empty() {
                    // A non-empty reply body is the binder exception parcel
                    // (status word != 0): print its printable run so a guest
                    // exception is never mistaken for a silent delivery.
                    let text: String = frame
                        .data
                        .iter()
                        .filter(|b| (0x20..0x7f).contains(*b))
                        .map(|b| *b as char)
                        .collect();
                    eprintln!(
                        "raydo-binder-peer: process {tag}: reverse delivery seq={} reply {} bytes: {}",
                        frame.seq,
                        frame.data.len(),
                        text
                    );
                    // A `system -> app` delivery the app's `onTransact` rejected
                    // (a non-empty reply body is a binder exception parcel) is
                    // evidence, not a log line: record it next to the
                    // unsupported-transaction records so a verdict can see that
                    // the callback never ran.
                    let record = serde_json::json!({
                        "kind": "REVERSE_DELIVERY_EXCEPTION",
                        "seq": frame.seq,
                        "bytes": frame.data.len(),
                        "text": text,
                    })
                    .to_string();
                    self.log_line(&record);
                }
            }
            other => {
                eprintln!("raydo-binder-peer: ignoring frame type {other} from process {tag}");
            }
        }
        // Deliveries first, then reference frames. A release must never
        // overtake a delivery to the same node: the driver unroots the node on
        // `BR_RELEASE` + `BR_DECREFS`, so a `F_TXN` sent after it would answer
        // `DEAD_OBJECT` even though the callback was queued while the
        // registration (and its reference) still existed.
        //
        // MPROC8: **`bindApplication` goes first**. AOSP's
        // `ActivityManagerService.attachApplicationLocked` sends
        // `IApplicationThread.bindApplication` and only then does
        // `mServices.attachApplicationLocked` queue `scheduleCreateService` /
        // `scheduleBindService` for that app; everything the app receives is
        // ordered behind `BIND_APPLICATION` on its main looper because AMS sent
        // it first. A process started for a bound service gets both in the same
        // attach (there is no activity launch to spread them out), and the
        // service work in front of the app's own `Instrumentation` is a null
        // dereference inside `ActivityThread.handleCreateService` — measured,
        // the bind-only scenario failed with exactly that NPE before this
        // order was fixed.
        out.extend(self.take_launch_delivery(tag));
        out.extend(self.take_delivery_frames());
        out.extend(self.take_ref_frames());
        out.extend(self.take_host_transactions());
        out.extend(self.take_death_frames());
        out.extend(self.take_finished_injections());
        // BINDERPID: every frame leaving the peer carries its sender. A delivery
        // the peer originated is a `system_server` transaction (uid 1000); a
        // relayed guest -> guest transaction already stamped the real caller in
        // `forward_foreign`, and this keeps it.
        for (_, frame) in &mut out {
            self.stamp_sender(frame);
        }
        out
    }

    /// BINDERPID: fill a guest-bound frame's sender with this peer's identity.
    ///
    /// The peer plays the system here, so a `system -> app` transaction and the
    /// reply to a guest's call both come from `system_server`: uid 1000
    /// (`SYSTEM_UID`) and this process's pid. The guest's driver reports them as
    /// `binder_transaction_data.sender_pid` / `sender_euid`, which is what
    /// `Binder.getCallingUid()` / `getCallingPid()` answer inside the app.
    /// A frame that already names a sender (a relayed transaction from another
    /// guest process) is left alone.
    pub fn stamp_sender(&self, frame: &mut Frame) {
        if frame.sender_pid != 0 || frame.sender_euid != 0 {
            return;
        }
        if matches!(frame.ty, F_TXN | F_RSP) {
            frame.sender_euid = raydo_services::permissions::SYSTEM_UID;
            frame.sender_pid = std::process::id();
        }
    }

    // --- cross-process binder routing (MPROC3 step 3c) --------------------

    /// The synthetic node that stands for `(owner_tag, wire)` inside process
    /// `holder`, allocating it on first use.
    ///
    /// One node per `(owner, wire)` pair, whatever the number of holders: the
    /// pair *is* the object, and two holders must see two proxies to one object,
    /// not two objects. `None` means the bounded table is full, which the caller
    /// reports as `ART_RESOURCE_LIMIT` — never a fabricated handle.
    #[must_use]
    pub fn foreign_node(&mut self, owner_tag: u32, wire: u32, holder: u32) -> Option<u64> {
        let key = (owner_tag, wire);
        let node = match self.foreign_index.get(&key) {
            Some(node) => *node,
            None => {
                if self.foreign.len() >= MAX_FOREIGN_NODES {
                    self.resource_limits = self.resource_limits.saturating_add(1);
                    eprintln!(
                        "raydo-binder-peer: ART_RESOURCE_LIMIT: foreign node table is full \u{2014} \
                         refusing to proxy (owner tag {owner_tag}, wire {wire})"
                    );
                    return None;
                }
                let node = FOREIGN_FLAG | self.foreign_next;
                self.foreign_next = self.foreign_next.wrapping_add(1).max(1);
                self.foreign_index.insert(key, node);
                self.foreign.insert(
                    node,
                    ForeignNode {
                        owner_tag,
                        wire,
                        holders: Vec::new(),
                    },
                );
                node
            }
        };
        let owner_dead = !self.process(owner_tag).is_some_and(ProcessConn::connected);
        let entry = self.foreign.get_mut(&node).expect("just inserted");
        if !entry.holders.contains(&holder) {
            entry.holders.push(holder);
        }
        if owner_dead {
            // A proxy to an already-dead object: the death notification is due
            // as soon as the receiver holds it, exactly as a kernel driver
            // reports a dead binder on the first reference.
            self.queue_death(node, holder);
        }
        Some(node)
    }

    /// The `(owner tag, owner wire handle)` a synthetic node stands for.
    #[must_use]
    pub fn foreign_owner(&self, node: u64) -> Option<(u32, u32)> {
        self.foreign.get(&node).map(|n| (n.owner_tag, n.wire))
    }

    /// Every live foreign node, as `(node, owner tag, wire, holders)` — the
    /// evidence a reply/verdict carries.
    #[must_use]
    pub fn foreign_nodes(&self) -> Vec<(u64, u32, u32, Vec<u32>)> {
        let mut out: Vec<(u64, u32, u32, Vec<u32>)> = self
            .foreign
            .iter()
            .map(|(node, n)| (*node, n.owner_tag, n.wire, n.holders.clone()))
            .collect();
        out.sort_by_key(|x| x.0);
        out
    }

    /// How many synthetic nodes are live.
    #[must_use]
    pub fn foreign_node_count(&self) -> usize {
        self.foreign.len()
    }

    /// Rewrite a reply/delivery parcel so that process `dest` receives every
    /// binder as something that process can actually call.
    ///
    /// Public because it is the routing contract: every parcel the peer writes
    /// into a process's connection (host reply, reverse delivery, forwarded
    /// transaction, relayed reply) goes through here.
    ///
    /// A binder of `dest` itself stays a wire handle (its own handle space). A
    /// binder of another process becomes a synthetic node ([`FOREIGN_FLAG`]);
    /// the driver maps that node to a local handle, and a transaction on it comes
    /// back as an [`F_REQ`] with the node as `target`, which
    /// [`Self::forward_foreign`] forwards to the owner.
    /// Import a frame for process `tag`, resolving a synthetic foreign node back to its canonical Java binder id.
    #[must_use]
    pub fn import_parcel_for(&self, tag: u32, frame: &Frame) -> Parcel {
        import_parcel_raw(tag, frame, Some(&self.foreign))
    }

    pub fn export_for_process(&mut self, dest: u32, parcel: &Parcel) -> Parcel {
        let foreign: Vec<(BinderId, u32, u32)> = parcel
            .binder_ids()
            .into_iter()
            .filter_map(|id| {
                let owner = owner_process(id)?;
                if owner == dest {
                    return None;
                }
                let wire = java_wire(id)?;
                Some((id, owner, wire))
            })
            .collect();
        if foreign.is_empty() {
            return parcel.clone();
        }
        let mut nodes: HashMap<u64, u64> = HashMap::new();
        for (id, owner, wire) in &foreign {
            if let Some(node) = self.foreign_node(*owner, *wire, dest) {
                nodes.insert(id.0, node);
            }
        }
        if nodes.is_empty() {
            return parcel.clone();
        }
        // Rebuild the parcel with the node ids in place of the Java binder ids.
        // `frame_from_parcel` then writes `BINDER_TYPE_BINDER(node)` for a
        // `FOREIGN_FLAG` id (see its binder branch), which is what the driver
        // turns into a local handle for the receiver.
        let data = parcel.marshall();
        let mut out = data.clone();
        for &off in parcel.objects() {
            if off + 16 > out.len() {
                continue;
            }
            let id = u64::from_le_bytes(out[off + 8..off + 16].try_into().expect("id"));
            if let Some(node) = nodes.get(&id) {
                out[off..off + 4]
                    .copy_from_slice(&raydo_parcel::binder::BINDER_TYPE_BINDER.to_le_bytes());
                out[off + 8..off + 16].copy_from_slice(&node.to_le_bytes());
            }
        }
        let offsets = parcel.objects().to_vec();
        let mut rewritten = Parcel::new();
        rewritten.unmarshall_with_objects(&out, &offsets);
        rewritten.set_data_position(0);
        rewritten
    }

    /// Forward a transaction addressed to a synthetic foreign node to the
    /// process that owns the binder.
    ///
    /// The caller waits for the reply: the peer remembers
    /// `(owner, forwarded seq) -> (caller, caller seq, node)` and relays the
    /// owner's [`F_REP`] back as the caller's [`F_RSP`]. A one-way transaction is
    /// fire-and-forget (the owner sends no reply for it). A node whose owner has
    /// no live connection is a structured refusal, never a hang and never a
    /// fabricated success.
    fn forward_foreign(&mut self, tag: u32, node: u64, frame: &Frame) -> (u32, Frame) {
        let Some((owner, wire)) = self.foreign_owner(node) else {
            let record = UnsupportedRecord {
                descriptor: "<foreign-node>".into(),
                code: frame.code,
                method: format!("code {}", frame.code),
                error: codes::SERVICE_UNKNOWN_BINDER.into(),
                message: format!("target {node:#x} is not a synthetic foreign node"),
            };
            self.log_unsupported(&record);
            return (
                tag,
                self.error_reply(frame, &ServiceError::UnknownBinder { handle: node }),
            );
        };
        if !self.process(owner).is_some_and(ProcessConn::connected) {
            self.foreign_dead = self.foreign_dead.saturating_add(1);
            let record = UnsupportedRecord {
                descriptor: "<foreign-node>".into(),
                code: frame.code,
                method: format!("code {}", frame.code),
                error: codes::SERVICE_UNKNOWN_BINDER.into(),
                message: format!(
                    "transaction on node {node:#x} (process {tag}) but its owner process \
                     {owner} has no connection"
                ),
            };
            self.log_unsupported(&record);
            let mut reply = self.error_reply(frame, &ServiceError::UnknownBinder { handle: node });
            reply.flags |= crate::protocol::RSP_DEAD;
            return (tag, reply);
        }
        let data = self.import_parcel_for(tag, frame);
        self.host.share_layer_handles(&data.binder_ids());
        let exported = self.export_for_process(owner, &data);
        let one_way = frame.flags & TF_ONE_WAY != 0;
        let seq = self.next_txn_seq;
        self.next_txn_seq = self.next_txn_seq.wrapping_add(1).max(1);
        if !one_way {
            self.pending_foreign
                .insert((owner, seq), (tag, frame.seq, node));
        }
        self.foreign_forwards = self.foreign_forwards.saturating_add(1);
        // BINDERPID: a transaction between two app processes reaches the target
        // with the *caller's* identity, exactly as the kernel would deliver it.
        // The relay is the peer's, but the sender is not: the caller's uid and
        // pid come from its own connection, so a guest -> guest call reports the
        // real caller and not `system_server`. Each guest has its own PID
        // namespace, so the target must see the caller's namespace-local pid
        // (the value its driver wrote in the request), not the host pid in the
        // process record; `AttributionSource` compares the two inside the target.
        let (caller_euid, caller_pid) = self.caller_identity(tag, frame);
        let delivered_pid = if frame.sender_pid != 0 {
            frame.sender_pid
        } else {
            match self.process(tag) {
                Some(conn) if conn.guest_pid != 0 => conn.guest_pid,
                Some(conn) if conn.pid > 0 => caller_pid.max(0) as u32,
                _ => guest_namespace_pid(caller_pid).unwrap_or_else(|| caller_pid.max(0) as u32),
            }
        };
        let base = Frame {
            ty: F_TXN,
            seq,
            code: frame.code,
            flags: frame.flags,
            target: u64::from(wire),
            ..Default::default()
        }
        .sent_by(delivered_pid, caller_euid);
        (owner, frame_from_parcel(F_TXN, &base, &exported))
    }

    /// Relay an owner's [`F_REP`] back to the process that called into it.
    ///
    /// Returns `None` when the reply belongs to a reverse delivery instead (the
    /// pre-MPROC3 case, which keeps its existing logging path).
    fn relay_foreign_reply(&mut self, owner: u32, frame: &Frame) -> Option<(u32, Frame)> {
        let (caller, caller_seq, _node) = self.pending_foreign.remove(&(owner, frame.seq))?;
        if !self.process(caller).is_some_and(ProcessConn::connected) {
            return None;
        }
        if frame.flags & TF_STATUS_CODE != 0 {
            // The owner's libbinder wrote a status reply (for example an
            // uncaught RuntimeException becomes UNKNOWN_TRANSACTION and an
            // empty reply). Relay the status unchanged so the caller sees the
            // same BR_REPLY with TF_STATUS_CODE the kernel would deliver.
            self.reverse_failed = self.reverse_failed.saturating_add(1);
            let reply = Frame::plain(
                F_RSP,
                caller_seq,
                0,
                TF_STATUS_CODE,
                0,
                frame.data.clone(),
            );
            return Some((caller, reply));
        }
        let data = self.import_parcel_for(owner, frame);
        self.host.share_layer_handles(&data.binder_ids());
        let exported = self.export_for_process(caller, &data);
        let base = Frame::plain(F_RSP, caller_seq, 0, 0, 0, Vec::new());
        Some((caller, frame_from_parcel(F_RSP, &base, &exported)))
    }

    /// Queue a [`crate::protocol::F_DEATH`] for one holder of a node.
    fn queue_death(&mut self, node: u64, holder: u32) {
        let frame = Frame::plain(crate::protocol::F_DEATH, 0, 0, 0, node, Vec::new());
        self.pending_deaths.push((holder, frame));
    }

    /// The death notifications the serve loop must write now.
    pub fn take_death_frames(&mut self) -> Vec<(u32, Frame)> {
        std::mem::take(&mut self.pending_deaths)
    }

    /// The owner of every foreign node this process holds died: notify the
    /// holders and refuse the transactions still waiting for an answer.
    ///
    /// The nodes stay in the table (a dead proxy is still a proxy: a late call
    /// on it must fail, not resolve to whatever reuses the number), but their
    /// `(owner, wire)` index entry goes, so a restarted owner's reused wire
    /// handle becomes a *new* object with a new node. Called from
    /// [`Self::disconnect_process`]; the notifications are queued for the serve
    /// loop, which writes them to the holders' connections.
    pub fn release_foreign_of(&mut self, tag: u32) -> usize {
        let owned: Vec<(u64, u32, u32)> = self
            .foreign
            .iter()
            .filter(|(_, n)| n.owner_tag == tag)
            .map(|(node, n)| (*node, n.owner_tag, n.wire))
            .collect();
        for (node, owner, wire) in &owned {
            self.foreign_index.remove(&(*owner, *wire));
            let holders = self
                .foreign
                .get(node)
                .map(|n| n.holders.clone())
                .unwrap_or_default();
            for holder in holders {
                self.queue_death(*node, holder);
            }
            // A node nobody holds any more cannot be reached again.
            if let Some(n) = self.foreign.get(node) {
                if n.holders.is_empty() {
                    self.foreign.remove(node);
                }
            }
        }
        // Requests still waiting for this owner can never be answered.
        let waiting: Vec<(u32, u32)> = self
            .pending_foreign
            .iter()
            .filter(|((owner, _), _)| *owner == tag)
            .map(|(key, _)| *key)
            .collect();
        for key in waiting {
            if let Some((caller, caller_seq, node)) = self.pending_foreign.remove(&key) {
                self.foreign_dead = self.foreign_dead.saturating_add(1);
                if self.process(caller).is_some_and(ProcessConn::connected) {
                    let base = Frame::plain(F_RSP, caller_seq, 0, 0, 0, Vec::new());
                    let mut reply =
                        self.error_reply(&base, &ServiceError::UnknownBinder { handle: node });
                    // The owner is dead: the caller must see BR_DEAD_REPLY.
                    reply.flags |= crate::protocol::RSP_DEAD;
                    self.pending_deaths.push((caller, reply));
                }
            }
        }
        owned.len()
    }

    /// Drop every reference process `tag` holds to other processes' binders
    /// (its connection is gone, so it can never release them itself).
    ///
    /// Returns the number of nodes freed.
    pub fn release_foreign_holders_of(&mut self, tag: u32) -> usize {
        let held: Vec<u64> = self
            .foreign
            .iter()
            .filter(|(_, n)| n.holders.contains(&tag))
            .map(|(node, _)| *node)
            .collect();
        let mut freed = 0;
        for node in held {
            if self.release_foreign_holder(node, tag) {
                freed += 1;
            }
        }
        freed
    }

    /// Release one holder's reference to a node (the driver's `BC_RELEASE`
    /// path). The node is freed once no process holds it; while any holder is
    /// left the same node id keeps naming the same object.
    ///
    /// Returns true when the node was freed.
    pub fn release_foreign_holder(&mut self, node: u64, holder: u32) -> bool {
        let Some(entry) = self.foreign.get_mut(&node) else {
            return false;
        };
        entry.holders.retain(|h| *h != holder);
        if !entry.holders.is_empty() {
            return false;
        }
        let (owner_tag, wire) = (entry.owner_tag, entry.wire);
        self.foreign.remove(&node);
        self.foreign_index.remove(&(owner_tag, wire));
        self.foreign_released = self.foreign_released.saturating_add(1);
        true
    }

    /// Handle one transaction request, with the caller's identity pushed for the
    /// duration of the dispatch (BINDERPID).
    ///
    /// On a device every service runs inside `system_server` and answers
    /// `Binder.getCallingUid/Pid` from the transaction's `sender_euid`/
    /// `sender_pid`. Here the hosted service layer asks the same question through
    /// `raydo_parcel::calling_uid()/calling_pid()`, so the peer pushes the
    /// identity of the process that owns the connection (see
    /// [`Self::caller_identity`]) around the whole dispatch — service manager,
    /// direct dispatch and the host's `transact` alike, because all of them are
    /// reached from here. The pop is unconditional and runs on the error path
    /// too, so a failed call can never leave another process's identity on the
    /// stack.
    fn handle_request(&mut self, tag: u32, frame: &Frame) -> Option<Frame> {
        let (uid, pid) = self.caller_identity(tag, frame);
        push_calling_identity(uid, pid);
        let reply = self.handle_request_inner(tag, frame);
        pop_calling_identity();
        reply
    }

    fn handle_request_inner(&mut self, tag: u32, frame: &Frame) -> Option<Frame> {
        if frame.code == PING_TRANSACTION {
            // `IBinder::PING_TRANSACTION` is answered with an empty parcel; a
            // reply header here would make libbinder read garbage (E3G §0).
            return Some(Frame::plain(
                F_RSP,
                frame.seq,
                0,
                frame.flags,
                frame.target,
                Vec::new(),
            ));
        }
        if frame.code == SUI_BRIDGE_TRANSACTION
            && frame.target & NODE_TAG != 0
            && self
                .host
                .descriptor_of(BinderId(frame.target & !NODE_TAG))
                == Some("android.app.IActivityManager")
        {
            return Some(Frame::plain(
                F_RSP,
                frame.seq,
                0,
                frame.flags,
                frame.target,
                Vec::new(),
            ));
        }
        if frame.target == 0 {
            return Some(self.service_manager(tag, frame));
        }
        if frame.target & NODE_TAG != 0 {
            let host_id = frame.target & !NODE_TAG;
            if frame.code == INTERFACE_TRANSACTION {
                return Some(self.interface_transaction(frame, host_id));
            }
            if host_id == LAUNCH_NODE {
                return Some(self.launch_push(tag, frame));
            }
            if let Some(answer) = self.instrumentation_call(tag, frame) {
                return answer;
            }
            return Some(self.service_transaction(tag, frame, host_id));
        }
        // A transaction for a handle the driver never mapped to a peer node.
        let (descriptor, _) = peek(frame);
        let record = UnsupportedRecord {
            descriptor: descriptor.unwrap_or_else(|| "<unknown>".into()),
            code: frame.code,
            method: format!("code {}", frame.code),
            error: codes::UNSUPPORTED_ANDROID_API.into(),
            message: format!("no service node for target {:#x}", frame.target),
        };
        self.log_unsupported(&record);
        Some(self.error_reply(
            frame,
            &ServiceError::UnknownBinder {
                handle: frame.target,
            },
        ))
    }

    /// Serve the calls that only an instrumented process may make: input
    /// injection, `addInstrumentationResults` and `finishInstrumentation`.
    ///
    /// `None` means the call is not one of them. `Some(None)` means the reply
    /// follows later, from [`Self::take_finished_injections`]: the window that
    /// handles the event may call the system before it finishes the event, so
    /// the peer must not block here.
    fn instrumentation_call(&mut self, tag: u32, frame: &Frame) -> Option<Option<Frame>> {
        if tag != crate::protocol::TAG_PRIMARY {
            return None;
        }
        self.instrumentation.as_ref()?;
        let mut data = self.import_parcel_for(tag, frame);
        let descriptor = data.peek_interface_token().ok().flatten()?;
        let (method, answer) = if descriptor
            == raydo_services::ui_automation::UI_AUTOMATION_DESCRIPTOR
            && frame.code == 3
        {
            (
                "injectInputEvent".to_string(),
                self.automation_inject_input(frame, &mut data),
            )
        } else {
            let method = raydo_aidl::lookup(&descriptor, frame.code)?.name.clone();
            let answer = match (descriptor.as_str(), method.as_str()) {
                ("android.hardware.input.IInputManager", "injectInputEvent") => {
                    self.inject_input(frame, &mut data, false)
                }
                ("android.hardware.input.IInputManager", "injectInputEventToTarget") => {
                    self.inject_input(frame, &mut data, true)
                }
                ("android.app.IActivityManager", "addInstrumentationResults") => {
                    self.instrumentation_results(false, &mut data)
                }
                ("android.app.IActivityManager", "finishInstrumentation") => {
                    self.instrumentation_results(true, &mut data)
                }
                _ => return None,
            };
            (method, answer)
        };
        self.service_calls.push(ServiceCall {
            descriptor: descriptor.clone(),
            code: frame.code,
            method,
        });
        self.bound_service_calls();
        Some(match answer {
            Ok(reply) => reply.map(|parcel| frame_from_parcel(F_RSP, frame, &parcel)),
            Err(err) => {
                self.record_error_at(Some(&descriptor), frame.code, &err);
                Some(self.error_reply(frame, &err))
            }
        })
    }

    fn instrumentation_results(
        &mut self,
        finish: bool,
        data: &mut Parcel,
    ) -> Result<Option<Parcel>, ServiceError> {
        data.enforce_interface("android.app.IActivityManager")?;
        if let Some(seat) = &self.instrumentation {
            seat.run.activity_manager_call(finish, data)?;
        }
        let mut reply = Parcel::new();
        exception::write_no_exception(&mut reply);
        Ok(Some(reply))
    }

    /// Publish one injected event. `Ok(None)` parks the caller until the
    /// window finishes the event.
    fn inject_input(
        &mut self,
        frame: &Frame,
        data: &mut Parcel,
        to_target: bool,
    ) -> Result<Option<Parcel>, ServiceError> {
        use raydo_services::instrumentation::InjectRequest;
        data.enforce_interface("android.hardware.input.IInputManager")?;
        let request = InjectRequest::read(data, to_target)?;
        let target = self
            .instrumentation
            .as_mut()
            .and_then(|seat| seat.injector.target(&request));
        if let Some((token, _)) = target.filter(|_| request.target_uid != -1) {
            let owner = self
                .host
                .binder_owner(token)
                .and_then(|owner| self.process_uid(owner));
            if owner.is_some_and(|uid| uid != request.target_uid) {
                let mut reply = Parcel::new();
                exception::write_exception(
                    &mut reply,
                    exception::EX_ILLEGAL_ARGUMENT,
                    &format!(
                        "Targeted input event injection from pid {} was not directed at a window \
                         owned by uid {}.",
                        frame.sender_pid, request.target_uid
                    ),
                )?;
                return Ok(Some(reply));
            }
        }
        self.answer_injection(frame, &request, target)
    }

    /// `IUiAutomationConnection.injectInputEvent(event, sync,
    /// waitForAnimations)`: the connection checks the caller, then the event
    /// goes through the same injector as `IInputManager.injectInputEvent`.
    fn automation_inject_input(
        &mut self,
        frame: &Frame,
        data: &mut Parcel,
    ) -> Result<Option<Parcel>, ServiceError> {
        use raydo_services::instrumentation::InjectRequest;
        data.enforce_interface(raydo_services::ui_automation::UI_AUTOMATION_DESCRIPTOR)?;
        let caller = raydo_parcel::calling_uid() as i32;
        let status = self
            .instrumentation
            .as_ref()
            .map(|seat| std::sync::Arc::clone(&seat.ui_automation_status));
        let check = match status {
            Some(status) => status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_callable(caller),
            None => Ok(()),
        };
        if let Err((code, message)) = check {
            let mut reply = Parcel::new();
            exception::write_exception(&mut reply, code, message)?;
            return Ok(Some(reply));
        }
        let request = InjectRequest::read_automation(data)?;
        let target = self
            .instrumentation
            .as_mut()
            .and_then(|seat| seat.injector.target(&request));
        self.answer_injection(frame, &request, target)
    }

    fn answer_injection(
        &mut self,
        frame: &Frame,
        request: &raydo_services::instrumentation::InjectRequest,
        target: Option<(BinderId, (i32, i32))>,
    ) -> Result<Option<Parcel>, ServiceError> {
        use raydo_services::instrumentation::{Injected, INJECTION_TIMEOUT};
        const KEYCODE_HOME: i32 = 3;
        const META_META_MASK: i32 = 0x0007_0000;
        const KEYCODE_ENTER: i32 = 66;
        const KEYCODE_VIDEO_APP_1: i32 = 289;
        const KEYCODE_DEMO_APP_4: i32 = 304;
        if let Some(ev) = request.key_event() {
            if ev.key_code == KEYCODE_HOME
                || (ev.key_code == KEYCODE_ENTER && (ev.meta_state & META_META_MASK) != 0)
            {
                let injected = if ev.action == 0 {
                    self.host.launch_home().is_ok()
                } else {
                    true
                };
                let mut reply = Parcel::new();
                exception::write_no_exception(&mut reply);
                reply.write_int32(i32::from(injected));
                return Ok(Some(reply));
            }
            if (KEYCODE_VIDEO_APP_1..=KEYCODE_DEMO_APP_4).contains(&ev.key_code) {
                if ev.action == 0 {
                    self.log_unsupported(&UnsupportedRecord {
                        descriptor: "android.hardware.input.IInputManager".into(),
                        code: 0,
                        method: "injectInputEvent".into(),
                        error: codes::UNSUPPORTED_ANDROID_API.into(),
                        message: format!(
                            "app launch keycode {} has no target app",
                            ev.key_code
                        ),
                    });
                }
                let mut reply = Parcel::new();
                exception::write_no_exception(&mut reply);
                reply.write_int32(0);
                return Ok(Some(reply));
            }
        }
        if let (Some(seat), Some(target)) = (self.instrumentation.as_mut(), target) {
            if !seat.injector.target_ready(target.0) {
                seat.held.push(HeldInjection {
                    caller_seq: frame.seq,
                    request: request.clone(),
                    target: Some(target),
                    deadline: Instant::now() + HELD_INJECTION_TIMEOUT,
                });
                return Ok(None);
            }
        }
        let injected = match (self.instrumentation.as_mut(), target) {
            (Some(seat), Some(target)) => match seat.injector.publish(request, target) {
                Injected::Pending { token, seq } => {
                    seat.waiting.push(WaitingInjection {
                        caller_seq: frame.seq,
                        token,
                        seq,
                        deadline: Instant::now() + INJECTION_TIMEOUT,
                    });
                    return Ok(None);
                }
                Injected::Done(result) => result,
            },
            _ => false,
        };
        let mut reply = Parcel::new();
        exception::write_no_exception(&mut reply);
        reply.write_int32(i32::from(injected));
        Ok(Some(reply))
    }

    /// The replies of the injections that ended since the last turn: `true`
    /// when the window finished the event, `false` after the AOSP time limit.
    fn take_finished_injections(&mut self) -> Vec<(u32, Frame)> {
        let Some(seat) = self.instrumentation.as_mut() else {
            return Vec::new();
        };
        use raydo_services::instrumentation::{Injected, INJECTION_TIMEOUT};
        let mut out = Vec::new();
        let held = std::mem::take(&mut seat.held);
        for mut entry in held {
            let target = match seat.injector.target(&entry.request) {
                Some(target) if seat.injector.target_ready(target.0) => Some(target),
                _ if Instant::now() >= entry.deadline => None,
                _ => {
                    seat.held.push(entry);
                    continue;
                }
            };
            entry.target = target;
            let mut done = false;
            if let Some(target) = entry.target {
                match seat.injector.publish(&entry.request, target) {
                    Injected::Pending { token, seq } => {
                        seat.waiting.push(WaitingInjection {
                            caller_seq: entry.caller_seq,
                            token,
                            seq,
                            deadline: Instant::now() + INJECTION_TIMEOUT,
                        });
                        continue;
                    }
                    Injected::Done(result) => done = result,
                }
            }
            let mut reply = Parcel::new();
            exception::write_no_exception(&mut reply);
            reply.write_int32(i32::from(done));
            let request = Frame {
                seq: entry.caller_seq,
                ..Default::default()
            };
            out.push((
                crate::protocol::TAG_PRIMARY,
                frame_from_parcel(F_RSP, &request, &reply),
            ));
        }
        let injector = &seat.injector;
        seat.waiting.retain(|waiting| {
            let finished = injector.is_finished(waiting.token, waiting.seq);
            if !finished && Instant::now() < waiting.deadline {
                return true;
            }
            let mut reply = Parcel::new();
            exception::write_no_exception(&mut reply);
            reply.write_int32(i32::from(finished));
            let request = Frame {
                seq: waiting.caller_seq,
                ..Default::default()
            };
            out.push((
                crate::protocol::TAG_PRIMARY,
                frame_from_parcel(F_RSP, &request, &reply),
            ));
            false
        });
        out
    }

    /// `IBinder::INTERFACE_TRANSACTION`: answer the node's AIDL descriptor.
    ///
    /// A real `BBinder` writes exactly one `String16` (no status word, no
    /// exception header) and libbinder's generated `asInterface` for the
    /// untabled native interfaces (`android.gui.*`) reads exactly that. An
    /// unknown node answers the empty string, which is what a `BBinder` with no
    /// descriptor set does — never a fabricated descriptor.
    fn interface_transaction(&mut self, frame: &Frame, host_id: u64) -> Frame {
        let descriptor = self
            .host
            .descriptor_of(BinderId(host_id))
            .unwrap_or_default();
        let mut reply = Parcel::new();
        if let Err(err) = reply.write_string16(descriptor) {
            return self.error_reply(
                frame,
                &ServiceError::Internal(format!("INTERFACE_TRANSACTION reply: {err}")),
            );
        }
        frame_from_parcel(F_RSP, frame, &reply)
    }

    fn service_manager(&mut self, tag: u32, frame: &Frame) -> Frame {
        // addService is the one IServiceManager call the service host cannot
        // answer: it registers a binder that lives in the *app* process.
        if frame.code == 3 {
            return self.add_service(tag, frame);
        }
        // `raydo.launch` is a peer-owned node (the ART launch path needs one
        // binder the ServiceHost does not model); everything else is the host's.
        if frame.code == SM_GET_SERVICE || frame.code == SM_CHECK_SERVICE {
            let mut data = self.import_parcel_for(tag, frame);
            if let Ok(Some(name)) = data
                .enforce_interface("android.os.IServiceManager")
                .and_then(|()| data.read_string16())
            {
                if name == "raydo.launch" {
                    let mut reply = Parcel::new();
                    exception::write_no_exception(&mut reply);
                    reply.write_strong_binder(BinderId(NODE_TAG | LAUNCH_NODE));
                    return frame_from_parcel(F_RSP, frame, &reply);
                }
            }
        }
        let mut data = self.import_parcel_for(tag, frame);
        let mut reply = Parcel::new();
        let Some(sm) = self
            .host
            .binder_for_descriptor("android.os.IServiceManager")
        else {
            return self.error_reply(
                frame,
                &ServiceError::Internal("IServiceManager binder is not registered".into()),
            );
        };
        match self
            .host
            .transact(sm, frame.code, &mut data, &mut reply, frame.flags)
        {
            Ok(()) => frame_from_parcel(F_RSP, frame, &reply),
            Err(err) => {
                self.record_error(frame, &mut data, &err);
                // `ServiceHost::transact` has already written the exception
                // reply for the failing call.
                frame_from_parcel(F_RSP, frame, &reply)
            }
        }
    }

    fn add_service(&mut self, tag: u32, frame: &Frame) -> Frame {
        let mut data = self.import_parcel_for(tag, frame);
        let mut reply = Parcel::new();
        let parsed = (|| -> Result<(String, BinderId), ServiceError> {
            data.enforce_interface("android.os.IServiceManager")?;
            let name = data.read_string16()?.unwrap_or_default();
            let binder = data.read_strong_binder()?;
            let _isolated = data.read_bool()?;
            let _priority = data.read_int32()?;
            Ok((name, binder.unwrap_or(BinderId::NULL)))
        })();
        match parsed {
            Ok((name, binder)) => {
                if binder.0 & JAVA_TAG != 0 {
                    let wire = (binder.0 & MASK32) as u32;
                    let count = self.java_binders_for(tag).len();
                    if !self.java_binders_for(tag).contains_key(&wire) && count >= MAX_JAVA_BINDERS
                    {
                        let err = ServiceError::ResourceLimit {
                            what: "peer java binder table".into(),
                            limit: MAX_JAVA_BINDERS,
                        };
                        return self.limit_reply(frame, &err);
                    }
                    let id = java_binder_id(tag, wire);
                    self.host.set_binder_owner(id, tag);
                    self.host.register_guest_service(tag, name.clone(), id);
                    if let Some(conn) = self.conns.get_mut(tag as usize).and_then(Option::as_mut) {
                        conn.java_binders.insert(wire, name.clone());
                    }
                    eprintln!(
                        "raydo-binder-peer: process {tag}: addService({name:?}) -> java binder wire={wire} 
                         ({} registered)",
                        self.java_binders_for(tag).len()
                    );
                } else {
                    eprintln!(
                        "raydo-binder-peer: process {tag}: addService({name:?}) -> non-Java binder {:#x} recorded",
                        binder.0
                    );
                }
                exception::write_no_exception(&mut reply);
                frame_from_parcel(F_RSP, frame, &reply)
            }
            Err(err) => {
                self.record_error(frame, &mut data, &err);
                self.error_reply(frame, &err)
            }
        }
    }

    fn service_transaction(&mut self, tag: u32, frame: &Frame, host_id: u64) -> Frame {
        let binder = BinderId(host_id);
        let mut data = self.import_parcel_for(tag, frame);
        // Every Java binder this process hands the system in this transaction
        // is owned by this process: record that on the host, so a delivery to
        // it (or a later cleanup of the process) names the right connection.
        self.record_binder_owners(tag, &data);
        let mut reply = Parcel::new();
        let descriptor = data.peek_interface_token().ok().flatten();
        let method = descriptor
            .as_deref()
            .and_then(|d| raydo_aidl::lookup(d, frame.code))
            .cloned();
        self.service_calls.push(ServiceCall {
            descriptor: descriptor.clone().unwrap_or_else(|| "<unknown>".into()),
            code: frame.code,
            method: method
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| format!("code {}", frame.code)),
        });
        self.bound_service_calls();
        // A guest-pushed, framework-marshalled reply (see `launch_push`). The
        // service call is still recorded above, so the transaction stays
        // visible in the minimal-surface list; only the parcel writer is the
        // framework's instead of `raydo-services`'.
        if let (Some(d), Some(m)) = (descriptor.as_deref(), method.as_ref()) {
            if let Some(bytes) = self.launch_reply_for_tag(tag, d, frame.code) {
                eprintln!(
                    "raydo-binder-peer: process {tag}: {d}.{} answered from a framework-marshalled \
                     reply ({} bytes)",
                    m.name,
                    bytes.len()
                );
                return Frame::plain(F_RSP, frame.seq, 0, 0, 0, bytes.to_vec());
            }
        }
        // The attach handshake is where the launch path learns the real
        // `IApplicationThread` binder it must answer with `bindApplication`.
        let attach_thread = if method.as_ref().map(|m| m.name.as_str()) == Some("attachApplication")
        {
            let mut args_data = self.import_parcel_for(tag, frame);
            descriptor
                .as_deref()
                .zip(method.as_ref())
                .and_then(|(d, m)| {
                    args_data.enforce_interface(d).ok()?;
                    raydo_services::codec::read_args(&mut args_data, &m.args, d, &m.name).ok()
                })
                .and_then(|args| {
                    args.first()
                        .and_then(raydo_services::value::Value::as_binder)
                })
                .and_then(java_wire)
        } else {
            None
        };
        // `getDisplayInfo`: replay the reply the framework's own
        // `DisplayInfo.writeToParcel` produced in the guest. The service call is
        // still recorded above, so the transaction stays visible in the
        // minimal-surface list.
        if descriptor.as_deref() == Some("android.hardware.display.IDisplayManager")
            && method.as_ref().map(|m| m.name.as_str()) == Some("getDisplayInfo")
        {
            if let Some(bytes) = self.launch_state(tag).and_then(|l| l.display_reply.clone()) {
                eprintln!(
                    "raydo-binder-peer: process {tag}: IDisplayManager.getDisplayInfo answered from \
                     the framework-marshalled reply ({} bytes)",
                    bytes.len()
                );
                return Frame::plain(F_RSP, frame.seq, 0, 0, 0, bytes);
            }
        }
        // `IWindowManager` is listed as `raydo-wm`-owned in the registry, but the
        // host registers a real `WmsService` for the ServiceManager name
        // `window`; its scalar methods (`hasNavigationBar`, `useBLAST`, ...) are
        // answered by that object. Route those to the registered entry instead
        // of letting the ownership marker turn a real service into an error.
        let registered = descriptor.as_deref().and_then(|d| {
            if registry::owner_of(d).is_some() {
                self.host
                    .descriptors()
                    .into_iter()
                    .find(|x| *x == d)
                    .map(|d| (d.to_string(), true))
            } else {
                None
            }
        });
        let result = match registered {
            Some((descriptor, _)) => {
                self.direct_dispatch(binder, &descriptor, frame.code, &mut data, &mut reply)
            }
            None => self
                .host
                .transact(binder, frame.code, &mut data, &mut reply, frame.flags),
        };
        match result {
            Ok(()) => {
                for note in self.host.take_unsupported_notes() {
                    let record = UnsupportedRecord {
                        descriptor: note.interface,
                        code: note.code,
                        method: note.method,
                        error: codes::UNSUPPORTED_ANDROID_API.into(),
                        message: note.message,
                    };
                    self.log_unsupported(&record);
                }
                // MPROC5c: a node a service created while answering (the fresh
                // `IWindowSession` of `openSession`) must be routable before the
                // reply reaches the guest.
                self.host.install_pending_nodes();
                if let Some(wire) = attach_thread {
                    // The process told the system which binder answers its
                    // deliveries: record it as owned by this process, so the
                    // launch delivery and every later callback are addressed to
                    // the connection that can actually receive them.
                    self.host.set_binder_owner(java_binder_id(tag, wire), tag);
                    if let Some(state) = self.launch_state_mut(tag) {
                        state.app_thread = Some(wire);
                    }
                }
                // Every binder this reply carries reaches the caller as
                // something it can call: its own wire handle for its own
                // binders, a synthetic node for another process's (MPROC3
                // step 3c). No fabricated handle can be produced here.
                let exported = self.export_for_process(tag, &reply);
                frame_from_parcel(F_RSP, frame, &exported)
            }
            Err(err) => {
                // This parcel has already been decoded (the descriptor and
                // method are known), so record *those* instead of re-peeking a
                // consumed parcel — that is what left `<unknown>` in the
                // evidence for every failing service call (P4a §5).
                self.record_error_at(descriptor.as_deref(), frame.code, &err);
                let reply = if reply.data_size() == 0 {
                    self.error_reply(frame, &err)
                } else {
                    // `ServiceHost::transact` wrote the exception header.
                    frame_from_parcel(F_RSP, frame, &reply)
                };
                reply
            }
        }
    }

    /// Dispatch to a service object the host has registered, bypassing the
    /// registry's "owned elsewhere" marker. Mirrors `ServiceHost::transact_inner`
    /// after the ownership check.
    fn direct_dispatch(
        &mut self,
        binder: BinderId,
        descriptor: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> raydo_services::Result<()> {
        let method = raydo_aidl::lookup(descriptor, code).ok_or_else(|| {
            ServiceError::UnsupportedAndroidApi {
                interface: descriptor.to_string(),
                code,
                method: format!("code {code}"),
            }
        })?;
        data.enforce_interface(descriptor)?;
        let args = raydo_services::codec::read_args(data, &method.args, descriptor, &method.name)?;
        let object = self.host.ensure(
            self.host
                .descriptors()
                .into_iter()
                .find(|d| *d == descriptor)
                .ok_or_else(|| ServiceError::UnknownBinder { handle: binder.0 })?,
        )?;
        let call = object.call(descriptor, method, &args)?;
        let notes = object.drain_unsupported();
        self.host.extend_unsupported_notes(notes);
        // The host may have produced reverse deliveries; queueing them without a
        // ceiling is how a retry loop becomes a 36 GB host (R1).
        if self.local_deliveries.len() + call.deliveries.len() > MAX_PENDING_DELIVERIES {
            return Err(ServiceError::ResourceLimit {
                what: "peer delivery queue".into(),
                limit: MAX_PENDING_DELIVERIES,
            });
        }
        self.local_deliveries.extend(call.deliveries);
        reply.reset();
        exception::write_no_exception(reply);
        raydo_services::codec::write_reply(
            reply,
            &method.reply,
            &call.reply,
            descriptor,
            &method.name,
        )
    }

    fn error_reply(&self, frame: &Frame, err: &ServiceError) -> Frame {
        let mut reply = Parcel::new();
        raydo_services::host::write_error_reply(&mut reply, err);
        frame_from_parcel(F_RSP, frame, &reply)
    }

    fn record_error(&mut self, frame: &Frame, data: &mut Parcel, err: &ServiceError) {
        let descriptor = data.peek_interface_token().ok().flatten();
        self.record_error_at(descriptor.as_deref(), frame.code, err);
    }

    /// Record a failing transaction whose descriptor is already known.
    fn record_error_at(&mut self, descriptor: Option<&str>, code: u32, err: &ServiceError) {
        let descriptor = descriptor.map_or_else(|| "<unknown>".to_string(), str::to_string);
        let method = raydo_aidl::lookup(&descriptor, code)
            .map(|m| m.name.clone())
            .or_else(|| match err {
                ServiceError::UnsupportedAndroidApi { method, .. }
                    if !method.starts_with("tx_") =>
                {
                    Some(method.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| format!("code {code}"));
        let record = UnsupportedRecord {
            descriptor,
            code,
            method,
            error: err.code().to_string(),
            message: err.to_string(),
        };
        self.log_unsupported(&record);
    }

    fn log_line(&mut self, line: &str) {
        if let Some(log) = self.log.as_mut() {
            let _ = writeln!(log, "{line}");
        }
    }

    fn log_unsupported(&mut self, record: &UnsupportedRecord) {
        // Keep the *first* records (they are the diagnosis of what the launch
        // needed), bound the in-memory copy and the JSONL file, and count what
        // was refused. A guest cannot turn this log into unbounded memory/disk.
        if self.unsupported.len() >= MAX_UNSUPPORTED_RECORDS {
            self.unsupported_dropped = self.unsupported_dropped.saturating_add(1);
            self.resource_limits = self.resource_limits.saturating_add(1);
            if self.unsupported_dropped == 1 {
                eprintln!(
                    "raydo-binder-peer: ART_RESOURCE_LIMIT: unsupported-record log is full \
                     ({MAX_UNSUPPORTED_RECORDS} records); further records are counted only"
                );
            }
            return;
        }
        let line = record.to_json();
        eprintln!("raydo-binder-peer: UNSUPPORTED_ANDROID_API {line}");
        if let Some(file) = self.log.as_mut() {
            if self.log_lines < MAX_UNSUPPORTED_RECORDS {
                self.log_lines += 1;
                let _ = writeln!(file, "{line}");
                if self.log_lines == MAX_UNSUPPORTED_RECORDS {
                    let _ = writeln!(
                        file,
                        "{{\"kind\":\"ART_RESOURCE_LIMIT\",\"limit\":{MAX_UNSUPPORTED_RECORDS}}}"
                    );
                }
                let _ = file.flush();
            }
        }
        self.unsupported.push(record.clone());
    }

    /// Keep the forwarded-transaction evidence bounded (drop-oldest, counted).
    fn bound_service_calls(&mut self) {
        if self.service_calls.len() > MAX_SERVICE_CALLS {
            let drop_n = self.service_calls.len() - MAX_SERVICE_CALLS;
            self.service_calls.drain(..drop_n);
            self.resource_limits = self.resource_limits.saturating_add(drop_n as u64);
        }
    }

    /// A reply that refuses the request with `ART_RESOURCE_LIMIT`, recording it so
    /// the overflow is visible in the run's evidence (never a silent drop).
    fn limit_reply(&mut self, frame: &Frame, err: &ServiceError) -> Frame {
        self.resource_limits = self.resource_limits.saturating_add(1);
        eprintln!("raydo-binder-peer: {}: {err}", err.code());
        let record = UnsupportedRecord {
            descriptor: "<peer>".into(),
            code: frame.code,
            method: format!("code {}", frame.code),
            error: err.code().to_string(),
            message: err.to_string(),
        };
        self.log_unsupported(&record);
        self.error_reply(frame, err)
    }

    /// `raydo.launch` node: the guest pushes the marshalled `bindApplication`
    /// request (code 1) and framework-marshalled reply parcels (code 2). Both
    /// are replayed verbatim later; nothing is invented in Rust.
    fn launch_push(&mut self, tag: u32, frame: &Frame) -> Frame {
        let mut data = self.import_parcel_for(tag, frame);
        if frame.code == LAUNCH_MINT_TOKEN {
            if let Err(err) = data.enforce_interface("dev.acos.art.ILaunch") {
                let err: ServiceError = err.into();
                self.record_error(frame, &mut data, &err);
                return self.error_reply(frame, &err);
            }
            let token = self.host.register_activity_token(tag);
            let auto_pip = if let Some(atms) = self.atms_service_mut() {
                atms.note_host_minted_activity_token(token.0);
                atms.take_local_launch_auto_pip(tag)
            } else {
                false
            };
            let mut reply = Parcel::new();
            exception::write_no_exception(&mut reply);
            reply.write_strong_binder(token);
            reply.write_bool(auto_pip);
            let exported = self.export_for_process(tag, &reply);
            return frame_from_parcel(F_RSP, frame, &exported);
        }
        if frame.code == LAUNCH_FOREGROUND_CHAIN {
            let parsed = data
                .enforce_interface("dev.acos.art.ILaunch")
                .and_then(|()| data.read_strong_binder());
            let token = match parsed {
                Ok(token) => token,
                Err(err) => {
                    let err: ServiceError = err.into();
                    self.record_error(frame, &mut data, &err);
                    return self.error_reply(frame, &err);
                }
            };
            let chain = self
                .atms_service_mut()
                .map(|atms| atms.foreground_chain(tag, token.map_or(0, |token| token.0)))
                .unwrap_or_default();
            let mut reply = Parcel::new();
            exception::write_no_exception(&mut reply);
            reply.write_int32(i32::try_from(chain.len()).unwrap_or(0));
            for token in chain {
                reply.write_strong_binder(BinderId(token));
            }
            let exported = self.export_for_process(tag, &reply);
            return frame_from_parcel(F_RSP, frame, &exported);
        }
        if frame.code == LAUNCH_ACTIVITY_FINISHED {
            let parsed = data
                .enforce_interface("dev.acos.art.ILaunch")
                .and_then(|()| data.read_strong_binder());
            let token = match parsed {
                Ok(token) => token,
                Err(err) => {
                    let err: ServiceError = err.into();
                    self.record_error(frame, &mut data, &err);
                    return self.error_reply(frame, &err);
                }
            };
            let finished = self
                .atms_service_mut()
                .map(|atms| atms.is_activity_finished(token.map_or(0, |token| token.0)))
                .unwrap_or(false);
            let mut reply = Parcel::new();
            exception::write_no_exception(&mut reply);
            reply.write_bool(finished);
            let exported = self.export_for_process(tag, &reply);
            return frame_from_parcel(F_RSP, frame, &exported);
        }
        let mut reply = Parcel::new();
        let mut bind_nodes = None;
        let parsed = (|| -> Result<(Option<(String, u32)>, Vec<u8>), ServiceError> {
            let mut key = None;
            if frame.code == LAUNCH_PUSH_REPLY {
                // The request's interface token *is* the target descriptor:
                // strict-mode policy, work-source uid, token header, string16.
                let _policy = data.read_int32()?;
                let _work_source = data.read_int32()?;
                let _header = data.read_int32()?;
                let descriptor = data
                    .read_string16()?
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: "dev.acos.art.ILaunch".into(),
                        method: "pushReply".into(),
                        detail: "missing descriptor".into(),
                    })?;
                let code = data.read_int32()? as u32;
                key = Some((descriptor, code));
            } else {
                data.enforce_interface("dev.acos.art.ILaunch")?;
            }
            let bytes = data
                .read_byte_array()?
                .ok_or_else(|| ServiceError::BadRequest {
                    interface: "dev.acos.art.ILaunch".into(),
                    method: "pushBindApplication".into(),
                    detail: "missing parcel bytes".into(),
                })?;
            if self.instrumentation.is_some()
                && tag == crate::protocol::TAG_PRIMARY
                && frame.code != LAUNCH_PUSH_REPLY
                && frame.code != LAUNCH_PUSH_TRANSACTION
            {
                let watcher = data.read_int32()?;
                let ui_automation = data.read_int32()?;
                bind_nodes = usize::try_from(watcher)
                    .ok()
                    .zip(usize::try_from(ui_automation).ok());
            }
            Ok((key, bytes))
        })();
        match parsed {
            Ok((Some((descriptor, code)), bytes)) => {
                let used = self.launch_state(tag).map_or(0, |l| l.replies.len());
                let known = self
                    .launch_state(tag)
                    .is_some_and(|l| l.replies.contains_key(&(descriptor.clone(), code)));
                if used >= MAX_LAUNCH_REPLIES && !known {
                    let err = ServiceError::ResourceLimit {
                        what: "peer launch reply table".into(),
                        limit: MAX_LAUNCH_REPLIES,
                    };
                    return self.limit_reply(frame, &err);
                }
                eprintln!(
                    "raydo-binder-peer: process {tag}: launch reply template stashed for 
                     {descriptor} code {code} ({} bytes, framework-marshalled)",
                    bytes.len()
                );
                let is_display =
                    descriptor == "android.hardware.display.IDisplayManager" && code == 1;
                if let Some(state) = self.launch_state_mut(tag) {
                    if is_display {
                        state.display_reply = Some(bytes.clone());
                    }
                    state.replies.insert((descriptor, code), bytes);
                }
                exception::write_no_exception(&mut reply);
                frame_from_parcel(F_RSP, frame, &reply)
            }
            Ok((None, bytes)) => {
                let is_txn = frame.code == LAUNCH_PUSH_TRANSACTION;
                if is_txn {
                    eprintln!(
                        "raydo-binder-peer: process {tag}: launch ClientTransaction request stashed 
                         ({} bytes, framework-marshalled)",
                        bytes.len()
                    );
                } else {
                    eprintln!(
                        "raydo-binder-peer: process {tag}: launch bindApplication request stashed 
                         ({} bytes)",
                        bytes.len()
                    );
                }
                if let Some(state) = self.launch_state_mut(tag) {
                    if is_txn {
                        state.txn = Some(bytes);
                    } else {
                        state.bind = Some(bytes);
                        state.bind_nodes = bind_nodes;
                    }
                }
                exception::write_no_exception(&mut reply);
                frame_from_parcel(F_RSP, frame, &reply)
            }
            Err(err) => {
                self.record_error(frame, &mut data, &err);
                self.error_reply(frame, &err)
            }
        }
    }

    /// Queue the one `bindApplication` delivery for process `tag`, after its
    /// `attachApplication`, then its one launch `ClientTransaction` (P4b,
    /// MPROC7).
    ///
    /// The transaction the host delivers is its **own** encoding
    /// ([`Self::encode_host_launch`], ADR-0029: the host builds launch
    /// transactions) when the activity manager has a launch pending for this
    /// process. The guest-pushed `txn` is only a fallback for an older guest.
    fn take_launch_delivery(&mut self, tag: u32) -> Vec<(u32, Frame)> {
        let mut out = Vec::new();
        let Some(wire) = self.launch_state(tag).and_then(|s| s.app_thread) else {
            return out;
        };
        let bind = {
            let Some(state) = self.launch_state(tag) else {
                return out;
            };
            if state.delivered {
                None
            } else {
                state.bind.clone()
            }
        };
        if let Some(bytes) = bind {
            if let Some(state) = self.launch_state_mut(tag) {
                state.delivered = true;
            }
            let seq = self.next_launch_seq();
            eprintln!(
                "raydo-binder-peer: process {tag}: delivering bindApplication ({} bytes, code {}) to 
                 java binder wire={wire}",
                bytes.len(),
                BIND_APPLICATION_CODE
            );
            let mut frame = Frame::plain(
                F_TXN,
                seq,
                BIND_APPLICATION_CODE,
                0,
                u64::from(wire),
                bytes,
            );
            let offsets = self.launch_state(tag).and_then(|s| s.bind_nodes);
            if let (Some(seat), Some((watcher, ui_automation))) = (&self.instrumentation, offsets) {
                put_node(&mut frame, watcher, seat.watcher);
                put_node(&mut frame, ui_automation, seat.ui_automation);
            }
            out.push((tag, frame));
        }
        if !self.launch_state(tag).is_some_and(|s| s.delivered)
            || self.launch_state(tag).is_some_and(|s| s.txn_delivered)
        {
            return out;
        }
        // MPROC7: the host owns the first launch of a spawned process; encode it
        // once, then deliver it (the guest waits for it instead of building its
        // own).
        let host = match self.launch_state(tag).and_then(|s| s.host_txn.clone()) {
            Some(parcel) => Some(parcel),
            None => {
                let encoded = self.encode_host_launch(tag);
                if let (Some(parcel), Some(state)) = (encoded.clone(), self.launch_state_mut(tag)) {
                    state.host_txn = Some(parcel);
                }
                encoded
            }
        };
        if let Some(parcel) = host {
            out.extend(self.lifecycle_frames());
            if let Some(state) = self.launch_state_mut(tag) {
                state.txn_delivered = true;
            }
            let seq = self.next_launch_seq();
            let exported = self.export_for_process(tag, &parcel);
            let mut frame = frame_from_parcel(
                F_TXN,
                &Frame {
                    seq,
                    ..Default::default()
                },
                &exported,
            );
            frame.target = u64::from(wire);
            frame.code = SCHEDULE_TRANSACTION_CODE;
            frame.flags = crate::protocol::TF_RAYDO_ORDERED;
            eprintln!(
                "raydo-binder-peer: process {tag}: delivering ClientTransaction ({} bytes, \
                 IApplicationThread.scheduleTransaction code {}) to java binder wire={wire}",
                frame.data.len(),
                SCHEDULE_TRANSACTION_CODE
            );
            out.push((tag, frame));
            return out;
        }
        let Some(bytes) = self.launch_state(tag).and_then(|s| s.txn.clone()) else {
            return out;
        };
        if let Some(state) = self.launch_state_mut(tag) {
            state.txn_delivered = true;
        }
        let seq = self.next_launch_seq();
        eprintln!(
            "raydo-binder-peer: process {tag}: delivering guest-marshalled ClientTransaction \
             ({} bytes) to java binder wire={wire}",
            bytes.len()
        );
        out.push((
            tag,
            Frame::plain(
                F_TXN,
                seq,
                SCHEDULE_TRANSACTION_CODE,
                0,
                u64::from(wire),
                bytes,
            ),
        ));
        out
    }

    /// MPROC7: encode, with the host's one MPROC6 encoder, the launch the
    /// activity manager recorded for process `tag`'s package.
    ///
    /// This is the ADR-0029 shape: the `ActivityInfo`/`ApplicationInfo` come
    /// from the real PMS, the `ClientTransaction` from
    /// [`raydo_services::client_transaction`], and the activity token is a binder
    /// the host mints ([`ServiceHost::register_activity_token`]). Returns the
    /// `IApplicationThread.scheduleTransaction` request parcel bytes.
    fn encode_host_launch(&mut self, tag: u32) -> Option<Parcel> {
        let package = self.package_of(tag)?;
        let class = {
            let atms = self.atms_service_mut()?;
            atms.pending_launch_for(tag, &package)?.1
        };
        let (app, activity) = {
            let object = self
                .host
                .ensure("android.content.pm.IPackageManager")
                .ok()?;
            let pms = object
                .as_any_mut()?
                .downcast_mut::<raydo_services::pms::PmsService>()?;
            let state = pms.shared_state();
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let installed = state.lookup(Some(&package))?;
            let activity = installed
                .package
                .activities
                .iter()
                .find(|a| a.name == class)
                .cloned()
                .unwrap_or(raydo_services::pms::ActivityInfo {
                    name: class.clone(),
                    package_name: package.clone(),
                    launch_mode: 0,
                    document_launch_mode: 0,
                    declared: Default::default(),
                    max_recents: 0,
                    // ActivityInfo.FLAG_HARDWARE_ACCELERATED, the API default.
                    flags: 0x200,
                    theme: 0,
                    label_res: 0,
                    non_localized_label: None,
                    exported: true,
                    parent_activity_name: String::new(),
                    meta_data: Vec::new(),
                });
            (installed.app.clone(), activity)
        };
        let token = self.host.register_activity_token(tag);
        let transaction = {
            let atms = self.atms_service_mut()?;
            let state = atms.shared_state();
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match state.take_launch_for_process(tag, &package, &app, &activity, token) {
                Ok(Some(txn)) => txn,
                Ok(None) => return None,
                Err(err) => {
                    eprintln!(
                        "raydo-binder-peer: process {tag}: take_launch_for_process({package}/{class}) failed: {err}"
                    );
                    return None;
                }
            }
        };
        let parcel = raydo_services::client_transaction::schedule_transaction_request(&transaction)
            .map_err(|err| {
                eprintln!(
                    "raydo-binder-peer: process {tag}: host launch transaction could not be \
                     encoded: {err}"
                );
            })
            .ok()?;
        eprintln!(
            "raydo-binder-peer: process {tag}: host-built launch for {package}/{class} \
             (token={:#x}, {} bytes)",
            token.0,
            parcel.data_size()
        );
        Some(parcel)
    }

    /// The package the activity manager recorded for `tag`, else the handshake
    /// name (the guest names itself by its package).
    ///
    /// SYSUI3A: an **empty** recorded package is not an answer. The primary
    /// process's `attachApplication` carries no package, so the record could be
    /// created unnamed; returning that empty name made `pending_launch_for("")`
    /// miss the launch the running primary had been given (the shade's row tap).
    /// The launcher seeds the primary package now
    /// (`ServiceHost::seed_primary_package`), and this fallback still asks the
    /// handshake name rather than inventing one.
    fn package_of(&mut self, tag: u32) -> Option<String> {
        if let Some(atms) = self.atms_service_mut() {
            if let Some((_, package, ..)) = atms
                .process_list()
                .into_iter()
                .find(|(process_tag, ..)| *process_tag == tag)
                .filter(|(_, package, ..)| !package.is_empty())
            {
                return Some(package);
            }
        }
        self.process_name(tag)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    }

    fn atms_service_mut(&mut self) -> Option<&mut raydo_services::atms::AtmsService> {
        let object = self.host.ensure("android.app.IActivityTaskManager").ok()?;
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
    }

    /// MPROC7: deliver every host-owned transaction whose process is ready.
    ///
    /// Called after each handled frame: a `startActivity` into an
    /// **already-running** process records a launch (or an `onNewIntent`) with
    /// no spawn request, so this is what makes it reach the process's app
    /// thread. A process whose `bindApplication` has not been delivered yet is
    /// skipped; [`Self::take_launch_delivery`] sends the launch right after the
    /// bind.
    fn take_host_transactions(&mut self) -> Vec<(u32, Frame)> {
        let mut out = self.lifecycle_frames();
        let tags: Vec<u32> = self
            .conns
            .iter()
            .flatten()
            .filter(|c| c.connected)
            .map(|c| c.tag)
            .collect();
        for tag in tags {
            let Some(wire) = self.launch_state(tag).and_then(|s| s.app_thread) else {
                continue;
            };
            if !self.launch_state(tag).is_some_and(|s| s.delivered) {
                continue;
            }
            // A pending launch for this process's package (startActivity into a
            // running process). The first launch (bind time) is delivered by
            // `take_launch_delivery`; every later launch is a new transaction and
            // must not be gated on `txn_delivered`.
            let launch = self.encode_host_launch(tag);
            if let Some(parcel) = launch {
                out.extend(self.lifecycle_frames());
                if let Some(state) = self.launch_state_mut(tag) {
                    state.host_txn = Some(parcel.clone());
                    state.txn_delivered = true;
                }
                let seq = self.next_launch_seq();
                let exported = self.export_for_process(tag, &parcel);
                let mut frame = frame_from_parcel(
                    F_TXN,
                    &Frame {
                        seq,
                        ..Default::default()
                    },
                    &exported,
                );
                frame.target = u64::from(wire);
                frame.code = SCHEDULE_TRANSACTION_CODE;
                frame.flags = crate::protocol::TF_RAYDO_ORDERED;
                eprintln!(
                    "raydo-binder-peer: process {tag}: delivering host-built ClientTransaction \
                     ({} bytes, IApplicationThread.scheduleTransaction) to java binder wire={wire}",
                    frame.data.len()
                );
                out.push((tag, frame));
            }
            // An `onNewIntent` owed to this process's resumed activity.
            let new_intent = {
                let atms = self.atms_service_mut();
                atms.map(|atms| {
                    let state = atms.shared_state();
                    let mut state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.take_new_intent_for_tag(tag)
                })
                .flatten()
            };
            if let Some(transaction) = new_intent {
                out.extend(self.lifecycle_frames());
                if let Ok(parcel) =
                    raydo_services::client_transaction::schedule_transaction_request(&transaction)
                {
                    let exported = self.export_for_process(tag, &parcel);
                    let seq = self.next_launch_seq();
                    let mut frame = frame_from_parcel(
                        F_TXN,
                        &Frame {
                            seq,
                            ..Default::default()
                        },
                        &exported,
                    );
                    frame.target = u64::from(wire);
                    frame.code = SCHEDULE_TRANSACTION_CODE;
                    frame.flags = crate::protocol::TF_RAYDO_ORDERED;
                    eprintln!(
                        "raydo-binder-peer: process {tag}: delivering host-built NewIntentItem \
                         ({} bytes) to java binder wire={wire}",
                        frame.data.len()
                    );
                    out.push((tag, frame));
                }
            }
        }
        out
    }

    /// The lifecycle items queued so far. A launch or an `onNewIntent` queues the
    /// pause of the activity it covers, which must leave first.
    fn lifecycle_frames(&mut self) -> Vec<(u32, Frame)> {
        let lifecycle = self
            .atms_service_mut()
            .map(|atms| atms.take_lifecycle_deliveries())
            .unwrap_or_default();
        if lifecycle.is_empty() {
            return Vec::new();
        }
        self.frames_for_deliveries(lifecycle)
    }

    fn next_launch_seq(&mut self) -> u32 {
        let seq = self.next_txn_seq;
        self.next_txn_seq = self.next_txn_seq.wrapping_add(1).max(1);
        seq
    }

    /// Reverse deliveries with the tag of the connection each must be written
    /// to.
    ///
    /// The tag comes from the target binder id ([`owner_process`]), which is why
    /// a `JAVA_TAG` id carries its process: two processes can both have driver
    /// wire handle 7, and a delivery must reach the one the system meant.
    ///
    /// [`Self::tick`] is what the launcher calls after a control request and on
    /// the idle turn: a control op can park a delivery in the module's **own**
    /// object (that is where a scripted feed lives), and only the timed drain
    /// reaches it. This plain drain stays for the transaction path.
    fn take_delivery_frames(&mut self) -> Vec<(u32, Frame)> {
        let mut pending = std::mem::take(&mut self.local_deliveries);
        pending.extend(self.host.take_deliveries());
        self.frames_for_deliveries(pending)
    }

    /// Drain queued `system -> app` deliveries without an incoming frame.
    ///
    /// The IME's show/hide is driven by a **key** on the input channel, not by
    /// a binder transaction, so its `IWindow` insets callbacks would otherwise
    /// wait for the next guest transaction — which is itself waiting on those
    /// insets. The launcher calls this when the delivery wake fires (the
    /// producer signalled [`raydo_services::DeliveryWake`]) and on a timed
    /// deadline; an idle session never calls it at all.
    pub fn flush_deliveries(&mut self) -> Vec<(u32, Frame)> {
        let raw = self.host.drain_raw_deliveries_all();
        self.local_deliveries.extend(raw);
        let mut out = self.take_delivery_frames();
        for (_, frame) in &mut out {
            self.stamp_sender(frame);
        }
        out
    }

    /// Deliveries that became ready while the guest was idle.
    ///
    /// A scripted/timed module (`location`'s `play_track`, a sensor or camera
    /// feed) queues a `system -> app` delivery from its own thread. Without a
    /// tick the peer only drains deliveries after a guest transaction, so the
    /// app would see the feed only when it happened to call something. The peer
    /// loop asks [`Self::next_timed_deadline`] how long it may sleep and calls
    /// this when that deadline (or a guest frame) arrives.
    pub fn tick(&mut self) -> Vec<(u32, Frame)> {
        // `take_timed_deliveries` (not the plain queue): a module's feed lives in
        // the module's own object, which only this idle turn may lock, and it
        // advances a timed schedule (`Module::advance_timed`) to the instant the
        // peer slept until.
        let mut pending = std::mem::take(&mut self.local_deliveries);
        pending.extend(self.host.take_timed_deliveries());
        let mut out = self.frames_for_deliveries(pending);
        out.extend(self.take_ref_frames());
        // SYSUI1: a **host-initiated** launch (a module control op starting the
        // permission dialog or the shade) records a `PendingLaunch` with no
        // guest frame behind it. The idle turn is exactly when it must reach an
        // already-running process, so the host transactions are drained here
        // too (they are the same deliveries `handle_tagged` emits after a frame).
        out.extend(self.take_host_transactions());
        out.extend(self.take_finished_injections());
        // BINDERPID: one stamping step for the whole set, the same place and
        // order as `handle_tagged` (after the last source, so a host
        // transaction is stamped like any other delivery).
        for (_, frame) in &mut out {
            self.stamp_sender(frame);
        }
        out
    }

    /// The instant the earliest **module** delivery is due.
    ///
    /// `None` means no attached module has a timed feed, so the peer may sleep
    /// until the guest speaks: an idle session with no timed module has zero
    /// wakeups (the fixed 20 ms poll this replaces woke it 50 times a second).
    /// A delivery that is already queued answers `now`.
    #[must_use]
    pub fn next_timed_deadline(&self) -> Option<Instant> {
        if !self.local_deliveries.is_empty() {
            return Some(Instant::now());
        }
        let waiting = self
            .instrumentation
            .as_ref()
            .is_some_and(|seat| !seat.waiting.is_empty() || !seat.held.is_empty());
        let host = self.host.next_timed_deadline();
        if waiting {
            let poll = Instant::now() + INJECTION_POLL;
            return Some(host.map_or(poll, |deadline| deadline.min(poll)));
        }
        host
    }

    fn frames_for_deliveries(
        &mut self,
        mut pending: Vec<raydo_services::PendingDelivery>,
    ) -> Vec<(u32, Frame)> {
        // Defence in depth: even the frames produced in one turn are bounded, so a
        // single transaction that fans out into thousands of reverse deliveries
        // cannot grow this turn's `out` without limit.
        if pending.len() > MAX_PENDING_DELIVERIES {
            let dropped = pending.len() - MAX_PENDING_DELIVERIES;
            self.resource_limits = self.resource_limits.saturating_add(dropped as u64);
            self.unsupported_dropped = self.unsupported_dropped.saturating_add(dropped as u64);
            eprintln!(
                "raydo-binder-peer: ART_RESOURCE_LIMIT: {dropped} reverse deliveries dropped \
                 (cap {MAX_PENDING_DELIVERIES} per turn)"
            );
            for d in &pending[MAX_PENDING_DELIVERIES..] {
                self.host
                    .report_delivery_outcome(d, Err("ART_RESOURCE_LIMIT: per-turn delivery cap"));
            }
            pending.truncate(MAX_PENDING_DELIVERIES);
        }
        if std::env::var_os("RAYDO_SERVICE_CTL_LOG").is_some() && !pending.is_empty() {
            let path = std::env::var("RAYDO_SERVICE_CTL_LOG").unwrap_or_default();
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = writeln!(
                    file,
                    "deliveries={} targets={:?}",
                    pending.len(),
                    pending
                        .iter()
                        .map(|d| (d.interface.clone(), d.code, d.target.0))
                        .collect::<Vec<_>>()
                );
            }
        }
        let mut out = Vec::new();
        for d in pending {
            let Some(wire) = java_wire(d.target) else {
                let record = UnsupportedRecord {
                    descriptor: d.interface.clone(),
                    code: d.code,
                    method: d.method.clone(),
                    error: codes::UNSUPPORTED_ANDROID_API.into(),
                    message: format!(
                        "delivery target {:#x} is not a registered Java binder",
                        d.target.0
                    ),
                };
                self.host
                    .report_delivery_outcome(&d, Err(record.message.as_str()));
                self.log_unsupported(&record);
                continue;
            };
            let tag = owner_process(d.target).unwrap_or(crate::protocol::TAG_PRIMARY);
            if !self.process(tag).is_some_and(ProcessConn::connected) {
                let record = UnsupportedRecord {
                    descriptor: d.interface.clone(),
                    code: d.code,
                    method: d.method.clone(),
                    error: codes::UNSUPPORTED_ANDROID_API.into(),
                    message: format!(
                        "delivery target {:#x} belongs to process {tag}, which has no connection",
                        d.target.0
                    ),
                };
                self.host
                    .report_delivery_outcome(&d, Err(record.message.as_str()));
                self.log_unsupported(&record);
                continue;
            }
            let seq = self.next_txn_seq;
            self.next_txn_seq = self.next_txn_seq.wrapping_add(1).max(1);
            let exported = self.export_for_process(tag, &d.data);
            let mut frame = frame_from_parcel(
                F_TXN,
                &Frame {
                    seq,
                    ..Default::default()
                },
                &exported,
            );
            frame.target = u64::from(wire);
            frame.code = d.code;
            frame.flags = crate::protocol::TF_RAYDO_ORDERED;
            self.host.report_delivery_outcome(&d, Ok(()));
            out.push((tag, frame));
        }
        out
    }

    /// Record the host-side owner of every Java binder a process just handed to
    /// the system in this request parcel.
    fn record_binder_owners(&mut self, tag: u32, data: &Parcel) {
        for id in data.binder_ids() {
            if owner_process(id) == Some(tag) {
                self.host.set_binder_owner(id, tag);
            }
        }
    }
}

impl Default for Peer {
    fn default() -> Self {
        Self::new()
    }
}

/// `BinderId` of a Java local binder that belongs to app process `tag`.
#[must_use]
pub fn java_binder_id(tag: u32, wire: u32) -> BinderId {
    BinderId(JAVA_TAG | ((u64::from(tag) & PROC_MASK) << PROC_SHIFT) | u64::from(wire))
}

/// The app process that owns a Java local binder id (`None` for a host node).
#[must_use]
pub fn owner_process(id: BinderId) -> Option<u32> {
    if id.0 & JAVA_TAG == 0 {
        return None;
    }
    Some(((id.0 >> PROC_SHIFT) & PROC_MASK) as u32)
}

/// `BinderId` -> driver wire handle when it is a Java local binder.
#[must_use]
pub fn java_wire(id: BinderId) -> Option<u32> {
    if id.0 & JAVA_TAG != 0 {
        Some((id.0 & MASK32) as u32)
    } else {
        None
    }
}

/// `BinderId` -> peer node id. Host ids are tagged; already-tagged ids pass.
#[must_use]
pub fn peer_node(id: BinderId) -> u64 {
    if id.0 & NODE_TAG != 0 {
        id.0
    } else {
        NODE_TAG | id.0
    }
}

/// Replace the null binder at `offset` of a marshalled request with the peer
/// node `id`. An offset that does not hold a null binder is left alone.
fn put_node(frame: &mut Frame, offset: usize, id: BinderId) {
    const OBJECT: usize = 24;
    let null = frame.data.get(offset..offset + OBJECT).is_some_and(|obj| {
        let mut bytes = [0u8; OBJECT];
        bytes.copy_from_slice(obj);
        let object = FlatObject::from_bytes(&bytes);
        object.is_binder() && object.id == 0
    });
    if !null || frame.data.len() < offset + OBJECT + 4 {
        eprintln!("raydo-binder-peer: bindApplication has no null binder at offset {offset}");
        return;
    }
    let object = &mut frame.data[offset..offset + OBJECT + 4];
    object[0..4].copy_from_slice(&raydo_parcel::binder::BINDER_TYPE_BINDER.to_le_bytes());
    object[4..8].copy_from_slice(&raydo_parcel::binder::STRONG_BINDER_FLAGS.to_le_bytes());
    object[8..16].copy_from_slice(&peer_node(id).to_le_bytes());
    object[16..24].copy_from_slice(&0u64.to_le_bytes());
    object[24..28].copy_from_slice(&12i32.to_le_bytes());
    frame.offs.extend_from_slice(&(offset as u64).to_le_bytes());
}

fn peek(frame: &Frame) -> (Option<String>, usize) {
    let mut p = import_parcel_raw(crate::protocol::TAG_PRIMARY, frame, None);
    let d = p.peek_interface_token().ok().flatten();
    (d, p.data_size())
}

/// Import a frame's parcel into an `raydo-parcel` `Parcel` (primary process).
#[must_use]
pub fn import_parcel(frame: &Frame) -> Parcel {
    import_parcel_for(crate::protocol::TAG_PRIMARY, frame)
}

/// Import a frame's parcel for the connection of process `tag`.
///
/// Binder objects are rewritten from the driver's wire form to the peer's
/// `BinderId` form (`JAVA_TAG`/`NODE_TAG`), and `BINDER_TYPE_FD` objects get the
/// descriptor that arrived in `SCM_RIGHTS` (one per object, in order).
///
/// A `BINDER_TYPE_HANDLE` is a driver wire handle, which is only meaningful
/// inside the process that wrote it: the id carries `tag` so two processes'
/// handles never collide (MPROC2 step 3a).
#[must_use]
pub fn import_parcel_for(tag: u32, frame: &Frame) -> Parcel {
    import_parcel_raw(tag, frame, None)
}

fn import_parcel_raw(
    tag: u32,
    frame: &Frame,
    foreign: Option<&HashMap<u64, ForeignNode>>,
) -> Parcel {
    // libbinder writes a 4-byte stability record right after every
    // `flat_binder_object` (`Parcel::unflattenBinder` reads it back). The
    // in-process `raydo-parcel` format does not carry it, so strip it here and
    // rebase the object offsets. Without this every binder reads as null and
    // the following argument is misaligned.
    let mut out = Vec::with_capacity(frame.data.len());
    // Object offsets in the *rebased* stream, so the imported parcel keeps a
    // real object table (a caller can then ask which binders it carries).
    let mut offsets = Vec::with_capacity(frame.object_offsets().len());
    let mut cursor = 0usize;
    let mut fds = frame.fds.iter().copied();
    let mut owned_fds: Vec<raydo_parcel::ParcelFd> = Vec::new();
    // Offsets of the rewritten flat objects in `out`: the imported parcel has no
    // object table (`unmarshall` does not rebuild one), and both the reply
    // marshaller and the `writeValue` length accounting need it.
    let mut objects: Vec<usize> = Vec::new();
    for off in frame.object_offsets() {
        if off < cursor || off + 24 > frame.data.len() {
            continue;
        }
        out.extend_from_slice(&frame.data[cursor..off]);
        let ty = u32::from_le_bytes(frame.data[off..off + 4].try_into().expect("type"));
        let id = u64::from_le_bytes(frame.data[off + 8..off + 16].try_into().expect("id"));
        let new_id = match ty {
            raydo_parcel::binder::BINDER_TYPE_BINDER
            | raydo_parcel::binder::BINDER_TYPE_WEAK_BINDER => {
                if id == 0 {
                    0
                } else if id & FOREIGN_FLAG != 0 {
                    foreign
                        .and_then(|table| table.get(&id))
                        .map_or(id, |node| java_binder_id(node.owner_tag, node.wire).0)
                } else if id & NODE_TAG != 0 {
                    id & !NODE_TAG
                } else {
                    // A bare node id (older driver): a host id, never Java.
                    id
                }
            }
            raydo_parcel::binder::BINDER_TYPE_HANDLE
            | raydo_parcel::binder::BINDER_TYPE_WEAK_HANDLE => {
                if id == 0 {
                    0
                } else {
                    java_binder_id(tag, (id & MASK32) as u32).0
                }
            }
            BINDER_TYPE_FD => match fds.next() {
                Some(raw_fd) if raw_fd >= 0 => {
                    let dup = unsafe {
                        raydo_parcel::ParcelFd::dup(std::os::fd::BorrowedFd::borrow_raw(raw_fd))
                    };
                    match dup {
                        Ok(pfd) => {
                            let new_raw = pfd.as_raw_fd() as u64;
                            owned_fds.push(pfd);
                            new_raw
                        }
                        Err(error) => {
                            eprintln!(
                                "raydo-binder-peer: ART_FD_UNAVAILABLE: cannot import fd {raw_fd} \
                                 at offset {off}: {error}"
                            );
                            raydo_parcel::FD_IMPORT_FAILED
                        }
                    }
                }
                _ => {
                    eprintln!(
                        "raydo-binder-peer: ART_FD_UNAVAILABLE: no descriptor arrived for the fd \
                         object at offset {off}"
                    );
                    raydo_parcel::FD_IMPORT_FAILED
                }
            },
            _ => id,
        };
        let mut obj = [0u8; 24];
        obj.copy_from_slice(&frame.data[off..off + 24]);
        obj[8..16].copy_from_slice(&new_id.to_le_bytes());
        // The object table travels out of band in the frame, so the imported
        // parcel must be told where each rewritten object landed: a handler that
        // looks for a client binder in the request (`result_receiver` in the
        // bluetooth module) walks `Parcel::objects()`. Before this the imported
        // parcel answered zero objects for every guest request. MODNOTIF5 also
        // needs them for `writeValue` length accounting (a framework length
        // prefix still counts the 4-byte stability records import strips).
        //
        // A null binder is listed in the wire offsets here (the peer wrote it),
        // and `binder_ids` skips it; keeping the entry preserves the table.
        offsets.push(out.len());
        out.extend_from_slice(&obj);
        let mut next = off + 24;
        let binder = matches!(
            ty,
            raydo_parcel::binder::BINDER_TYPE_BINDER
                | raydo_parcel::binder::BINDER_TYPE_WEAK_BINDER
                | raydo_parcel::binder::BINDER_TYPE_HANDLE
                | raydo_parcel::binder::BINDER_TYPE_WEAK_HANDLE
        );
        if binder && next + 4 <= frame.data.len() {
            next += 4;
        }
        cursor = next;
    }
    out.extend_from_slice(&frame.data[cursor..]);
    let mut parcel = Parcel::new();
    parcel.unmarshall_with_objects(&out, &offsets);
    parcel.set_data_position(0);
    // The guest's libbinder wrote this parcel: a null binder carries the 4-byte
    // stability record but no object-table entry (L1 §3.6).
    parcel.set_wire_null_stability(true);
    for pfd in owned_fds {
        parcel.adopt_file_descriptor(pfd);
    }
    parcel
}

/// Serialise a host reply/delivery parcel into a frame with the driver's wire
/// encoding.
#[must_use]
pub fn frame_from_parcel(ty: u32, base: &Frame, parcel: &Parcel) -> Frame {
    let data = parcel.marshall();
    // Rebuild in wire form: every binder object is followed by its 4-byte
    // stability record, and later object offsets shift accordingly.
    let mut out = Vec::with_capacity(data.len() + parcel.objects().len() * 4);
    let mut offs = Vec::with_capacity(parcel.objects().len() * 8);
    let mut fds = Vec::new();
    let mut cursor = 0usize;
    for &o in parcel.objects() {
        if o < cursor || o + 24 > data.len() {
            continue;
        }
        out.extend_from_slice(&data[cursor..o]);
        let mut obj = [0u8; 24];
        obj.copy_from_slice(&data[o..o + 24]);
        let parsed = FlatObject::from_bytes(&obj);
        let mut add_stability = false;
        if parsed.is_file_descriptor() {
            if parsed.id != 0
                && parsed.id != raydo_parcel::FD_IMPORT_FAILED
                && fds.len() < crate::protocol::MAX_FDS
            {
                // The descriptor the object records is owned by `parcel`, which
                // the caller drops as soon as this frame exists (the reply
                // `Parcel` lives for one transaction). Handing that number to
                // `write_frame` closes nothing but the fd is **already gone** by
                // then: `sendmsg` fails with `EBADF` and the guest's
                // `transact` waits for a reply that can never arrive. Duplicate
                // it so the frame owns a live descriptor until it is written
                // (see `close_frame_fds`).
                let dup = unsafe { libc::fcntl(parsed.id as i32, libc::F_DUPFD_CLOEXEC, 0) };
                if dup >= 0 {
                    fds.push(dup);
                } else {
                    eprintln!(
                        "raydo-binder-peer: ART_FD_UNAVAILABLE: cannot duplicate fd {} for the 
                         reply frame: {}",
                        parsed.id,
                        std::io::Error::last_os_error()
                    );
                }
            }
        } else if parsed.is_binder() {
            add_stability = true;
            let (tag, id) = if parsed.id == 0 {
                (raydo_parcel::binder::BINDER_TYPE_BINDER, 0u64)
            } else if parsed.id & NODE_TAG != 0 {
                (raydo_parcel::binder::BINDER_TYPE_BINDER, parsed.id)
            } else if parsed.id & FOREIGN_FLAG != 0 {
                // A synthetic node for a binder that lives in another app
                // process (MPROC3 step 3c). It must reach the receiver as a
                // *node* (`BINDER_TYPE_BINDER`), never as a handle: its low
                // bits are the peer's node number, not a driver handle.
                (raydo_parcel::binder::BINDER_TYPE_BINDER, parsed.id)
            } else if let Some(wire) = java_wire(BinderId(parsed.id)) {
                (raydo_parcel::binder::BINDER_TYPE_HANDLE, u64::from(wire))
            } else {
                (
                    raydo_parcel::binder::BINDER_TYPE_BINDER,
                    peer_node(BinderId(parsed.id)),
                )
            };
            obj[0..4].copy_from_slice(&tag.to_le_bytes());
            obj[4..8].copy_from_slice(&raydo_parcel::binder::STRONG_BINDER_FLAGS.to_le_bytes());
            obj[8..16].copy_from_slice(&id.to_le_bytes());
            obj[16..24].copy_from_slice(&0u64.to_le_bytes());
        }
        // libbinder does not list a **null** binder in the offset table
        // (`Parcel::writeObject(obj, /*nullMetaData=*/false)` skips the entry when
        // `binder == 0`), although it still writes the 24-byte object and the
        // 4-byte stability record. Match that exactly: the guest reads a null
        // binder by position, not from the object table, and an extra entry
        // would make the table disagree with what the receiver walks.
        let null_binder = parsed.is_binder() && parsed.id == 0;
        if !null_binder {
            offs.extend_from_slice(&(out.len() as u64).to_le_bytes());
        }
        out.extend_from_slice(&obj);
        if add_stability {
            // Stability::Level::SYSTEM == 0b1100 (E3G §3.3) for a real binder,
            // but a **null** binder is always written with `UNDECLARED` (0):
            // libbinder's `finishUnflattenBinder` feeds this int to
            // `Stability::setRepr(nullptr, level, log=true)`, and any level
            // other than UNDECLARED makes it return `BAD_TYPE`. The whole
            // reply then fails to parse, which is why a `getService` miss
            // (a null binder) surfaced as
            // `Status(-129, EX_TRANSACTION_FAILED): 'BAD_TYPE: '` instead of
            // `null` (L1 §2).
            let stability: i32 = if parsed.id == 0 { 0 } else { 12 };
            out.extend_from_slice(&stability.to_le_bytes());
        }
        cursor = o + 24;
    }
    out.extend_from_slice(&data[cursor..]);

    // F_RSP's `code` is the driver's status word (0 = ok); it is *not* the
    // transaction code.  E3G's peer sent 0 here and a non-zero value makes
    // libbinder report BR_FAILED_REPLY (`!!! FAILED BINDER TRANSACTION !!!`).
    let (code, flags, target) = if ty == F_RSP {
        (0, 0, 0)
    } else {
        (base.code, base.flags, base.target)
    };
    Frame {
        ty,
        seq: base.seq,
        code,
        flags,
        target,
        data: out,
        offs,
        fds,
        sender_pid: base.sender_pid,
        sender_euid: base.sender_euid,
    }
}

/// The kind the driver should use for a host service binder.
#[must_use]
pub fn host_binder_kind(id: BinderId) -> BinderKind {
    if java_wire(id).is_some() {
        BinderKind::Proxy
    } else {
        BinderKind::Local
    }
}

fn guest_namespace_pid(host_pid: i32) -> Option<u32> {
    if host_pid <= 0 {
        return None;
    }
    let status = std::fs::read_to_string(format!("/proc/{host_pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("NSpid:") {
            let mut cols = rest.split_whitespace();
            let first = cols.next()?;
            let last = cols.last().unwrap_or(first);
            return last.parse::<u32>().ok().filter(|&p| p > 0);
        }
    }
    None
}

/// What an idle wait produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleWake {
    /// The guest wrote something: read a frame.
    Frame,
    /// A queued delivery is due: call [`Peer::flush_deliveries`].
    Deadline,
    /// The launcher woke the peer: it is stopping the session, or a producer
    /// queued a `system -> app` delivery that no transaction will carry
    /// ([`raydo_services::DeliveryWake`]). The queue is the state, the byte is
    /// only the edge.
    Wake,
}

/// Sleep until the guest has a frame to read (`fd`), the delivery deadline
/// elapses, or the delivery/stop wake (`wake_fd`) fires.
///
/// `deadline` is the **remaining** time (see [`Peer::next_timed_deadline`]);
/// `None` sleeps until a frame or a wake, i.e. forever when neither happens.
/// That is the whole idle policy: no fixed poll interval, no receive timeout as
/// the idle cadence, and therefore no wakeup a caller did not ask for.
///
/// # Errors
///
/// The `poll(2)` error, so a broken socket is reported instead of spun on.
pub fn wait_for_idle(
    fd: RawFd,
    wake_fd: RawFd,
    deadline: Option<Duration>,
) -> std::io::Result<IdleWake> {
    let timeout_ms: libc::c_int = match deadline {
        None => -1,
        Some(remaining) => {
            let micros = remaining.as_micros().min(i64::MAX as u128) as i64;
            // Round **up**: waking 1 ms early would tick before the deadline and
            // then sleep again, which is exactly the poll the deadline replaces.
            libc::c_int::try_from((micros + 999) / 1000).unwrap_or(libc::c_int::MAX)
        }
    };
    let mut fds = [
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[1].revents != 0 {
            return Ok(IdleWake::Wake);
        }
        if fds[0].revents != 0 {
            return Ok(IdleWake::Frame);
        }
        return Ok(IdleWake::Deadline);
    }
}

#[cfg(test)]
mod fd_import_tests {
    use super::*;

    fn fd_frame(fd_number: u64, fds: Vec<std::os::fd::RawFd>) -> Frame {
        let mut data = Vec::with_capacity(24);
        data.extend_from_slice(&BINDER_TYPE_FD.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&fd_number.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        Frame {
            data,
            offs: 0u64.to_le_bytes().to_vec(),
            fds,
            ..Default::default()
        }
    }

    #[test]
    fn missing_fd_surfaces_structured_import_error() {
        let mut parcel = import_parcel(&fd_frame(77, Vec::new()));
        let err = parcel
            .read_file_descriptor()
            .expect_err("an fd object without a descriptor must not read as the sender's number");
        assert!(matches!(err, raydo_parcel::ParcelError::Fd(_)));
        assert!(parcel.owned_file_descriptors().is_empty());
    }

    #[test]
    fn invalid_fd_surfaces_structured_import_error() {
        let mut parcel = import_parcel(&fd_frame(77, vec![1_000_000]));
        assert!(parcel.read_file_descriptor().is_err());
        let cloned = parcel.clone();
        assert!(cloned.owned_file_descriptors().is_empty());
    }

    #[test]
    fn imported_fd_is_owned_duplicate() {
        let memfd = raydo_parcel::ParcelFd::memfd("raydo-peer-fd-import").expect("memfd");
        let raw = memfd.as_raw_fd();
        let mut parcel = import_parcel(&fd_frame(raw as u64, vec![raw]));
        let got = parcel.read_file_descriptor().expect("read").expect("some fd");
        assert_ne!(got, raw);
        assert!(parcel.borrowed_file_descriptor(got).is_some());
        drop(memfd);
    }
}

#[cfg(test)]
mod strict_identity_tests {
    use super::*;

    #[test]
    fn strict_caller_identity_never_falls_back_to_atms_uid() {
        let mut peer = Peer::new();
        {
            let object = peer
                .host
                .ensure("android.content.pm.IPackageManager")
                .expect("standard PMS");
            let pms = object
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<raydo_services::pms::PmsService>())
                .expect("PmsService");
            let state = pms.shared_state();
            let mut state = state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.uid_packages.push((10192, "com.example.a".to_string()));
        }
        peer.set_enforce_authorized_processes(true);
        peer.authorize_process(0, "com.example.a", 10192)
            .expect("authorize");
        peer.register_process_with_pid(0, "com.example.a", 1234)
            .expect("register");
        assert_eq!(peer.process_uid(0), Some(10192), "ATMS has a uid record");
        peer.conns[0].as_mut().expect("primary").verified_uid = None;
        let (uid, pid) = peer.caller_identity(0, &Frame::default());
        assert_eq!(
            uid,
            raydo_parcel::UNAUTHENTICATED_UID,
            "strict caller identity must use only verified_uid, not the ATMS fallback"
        );
        assert_eq!(pid, 1234);
    }
    #[test]
    fn f_kill_routes_to_known_same_uid_process_and_reports_errors() {
        let mut peer = Peer::new();
        let self_pid = std::process::id() as i32;
        peer.register_process_with_pid(0, "com.example.a", 1111)
            .expect("caller");
        peer.register_process_with_pid(1, "com.example.a", self_pid)
            .expect("target");
        let own_pid = guest_namespace_pid(self_pid).expect("own pid");
        peer.conns[0].as_mut().expect("caller").verified_uid = Some(10192);
        peer.conns[1].as_mut().expect("target").verified_uid = Some(10192);

        let probe = peer.handle_tagged(0, Frame::plain(F_KILL, 7, own_pid, 0, 0, Vec::new()));
        assert_eq!(probe.len(), 1);
        assert_eq!((probe[0].0, probe[0].1.ty, probe[0].1.seq), (0, F_KILL, 7));
        assert_eq!(probe[0].1.code, 0, "signal 0 to a same-uid process succeeds");

        let unknown = peer.handle_tagged(0, Frame::plain(F_KILL, 8, 999999, 0, 0, Vec::new()));
        assert_eq!(unknown[0].1.code, libc::ESRCH as u32);

        let bad_sig = peer.handle_tagged(0, Frame::plain(F_KILL, 9, own_pid, 99, 0, Vec::new()));
        assert_eq!(bad_sig[0].1.code, libc::EINVAL as u32);

        peer.conns[1].as_mut().expect("target").verified_uid = Some(10193);
        let cross_uid = peer.handle_tagged(0, Frame::plain(F_KILL, 10, own_pid, 0, 0, Vec::new()));
        assert_eq!(cross_uid[0].1.code, libc::EPERM as u32);
    }
}

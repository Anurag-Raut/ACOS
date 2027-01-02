//! Structured errors for the in-process service layer.
//!
//! Every failure has a stable machine-readable [`ServiceError::code`]. The two
//! codes that matter to the agent contract are
//! [`codes::UNSUPPORTED_ANDROID_API`] (an `(interface, code)` pair has no
//! decoded handler — never a silent success) and
//! [`codes::SERVICE_NOT_OWNED`] (the interface belongs to another Raydo
//! component, e.g. `raydo-wm`).

use raydo_parcel::ParcelError;

/// Stable error codes surfaced to the agent evidence stream.
pub mod codes {
    /// The `(descriptor, code)` pair is not implemented.
    pub const UNSUPPORTED_ANDROID_API: &str = "UNSUPPORTED_ANDROID_API";
    /// A binder handle is not registered.
    pub const SERVICE_UNKNOWN_BINDER: &str = "SERVICE_UNKNOWN_BINDER";
    /// A `ServiceManager` name is not registered (real Android returns null).
    pub const SERVICE_UNKNOWN_NAME: &str = "SERVICE_UNKNOWN_NAME";
    /// The request `Parcel` did not match the decoded `WireOp` layout.
    pub const SERVICE_BAD_REQUEST: &str = "SERVICE_BAD_REQUEST";
    /// The service state machine rejected a transition.
    pub const SERVICE_ILLEGAL_STATE: &str = "SERVICE_ILLEGAL_STATE";
    /// The interface is implemented by another component (`raydo-wm`).
    pub const SERVICE_NOT_OWNED: &str = "SERVICE_NOT_OWNED";
    /// A service handler failed internally.
    pub const SERVICE_INTERNAL: &str = "SERVICE_INTERNAL";
    /// The `Parcel` codec failed.
    pub const SERVICE_PARCEL: &str = "SERVICE_PARCEL";
    /// A handler needed a type this crate does not encode yet.
    pub const SERVICE_UNSUPPORTED_PARCELABLE: &str = "SERVICE_UNSUPPORTED_PARCELABLE";
    /// A handler raised an explicit Android exception.
    pub const SERVICE_ANDROID_EXCEPTION: &str = "SERVICE_ANDROID_EXCEPTION";
    /// A host-side queue/buffer ceiling was reached (bounded peer queues, R1).
    ///
    /// The host refuses the work instead of growing without bound; the guest
    /// sees a remote exception, and the peer records this code, so an overflow is
    /// an observable outcome and never a silent drop.
    pub const ART_RESOURCE_LIMIT: &str = "ART_RESOURCE_LIMIT";
    /// A service module the request needs is not attached to the session
    /// (ADR-0029 tombstone: never a silent null, never a fake success).
    pub const SERVICE_MODULE_UNAVAILABLE: &str = "UNSUPPORTED_ANDROID_API";
    /// A service-module operation was refused (bad profile, unknown control op,
    /// live attach of an `at-launch` module).
    pub const SERVICE_MODULE_REJECTED: &str = "SERVICE_MODULE_REJECTED";
    /// A permission dialog would be shown here, but Raydo has no permission
    /// controller system app yet (MODNOTIF2, ADR-0029 amendment).
    pub const PERMISSION_UI_UNAVAILABLE: &str = "PERMISSION_UI_UNAVAILABLE";
    /// The session's network is not there (the relay is down, the session has no
    /// netns, the `network` module is not attached). Fail closed: a caller must
    /// never read this as "offline, keep going" (NET5).
    pub const NETWORK_UNAVAILABLE: &str = "NETWORK_UNAVAILABLE";
    /// The relay is up but has no session under this name (the module is
    /// attached and its relay session is gone: a real, addressable gap).
    pub const NETWORK_NO_SUCH_SESSION: &str = "NETWORK_NO_SUCH_SESSION";
    /// No installed activity's manifest `intent-filter` matched the requested
    /// deep link / implicit activity intent (`ActivityManager.START_INTENT_NOT_RESOLVED`).
    pub const START_NOT_FOUND: &str = "START_NOT_FOUND";
    pub const JOB_START_TIMEOUT: &str = "JOB_START_TIMEOUT";
    pub const JOB_STOP_TIMEOUT: &str = "JOB_STOP_TIMEOUT";
    pub const CONSTRAINT_UNSATISFIED: &str = "CONSTRAINT_UNSATISFIED";
    pub const UNSUPPORTED_ACTIVITY_NOT_RESIZABLE: &str = "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE";
}

/// Errors returned by [`crate::ServiceHost`] and the service state machines.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// A host-side ceiling was reached: a bounded queue (`what`) is full at
    /// `limit` entries. The host stops accepting work instead of growing.
    #[error("host resource limit: {what} is full at {limit} entries")]
    ResourceLimit {
        /// The bounded structure that overflowed (e.g. `peer delivery queue`).
        what: String,
        /// Its configured ceiling.
        limit: usize,
    },

    /// No decoded transaction for `(interface, code)`.
    #[error("unsupported Android API: {interface} code {code} ({method})")]
    UnsupportedAndroidApi {
        /// AIDL interface descriptor.
        interface: String,
        /// Transaction code.
        code: u32,
        /// Best-effort method name (`code N` when not decodable).
        method: String,
    },
    /// An interface this call needs belongs to a service module that is **not
    /// attached** to the session (ADR-0029 item 3).
    ///
    /// This is the tombstone answer: the `ServiceManager` name resolves to a
    /// binder that always reports this error, so the app (and the agent) see a
    /// structured gap naming the module and the exact attach call instead of a
    /// silent `null` that looks like a working phone, or a fake success.
    #[error(
        "{service:?} is provided by service module {module:?}, which is not attached — attach it: {attach}"
    )]
    ModuleUnavailable {
        /// `ServiceManager` name that was asked for (`wifi`, `vibrator_manager`).
        service: String,
        /// AIDL interface descriptor the caller transacted on.
        interface: String,
        /// Module id that owns the name.
        module: &'static str,
        /// The call that attaches it.
        attach: String,
    },
    /// A module refused an operation (unknown control op, unsupported profile,
    /// live attach of an `at-launch` module, unmet requirement).
    #[error("service module {module}: {detail}")]
    ModuleRejected {
        /// Module id.
        module: &'static str,
        /// What was refused and, where possible, the allowed alternative.
        detail: String,
    },
    /// The interface exists but is deliberately implemented elsewhere.
    #[error("interface {interface}::{method} is owned by {owner}")]
    NotOwned {
        /// AIDL interface descriptor.
        interface: String,
        /// Method name.
        method: String,
        /// Owning component.
        owner: &'static str,
    },
    /// A binder handle was not registered.
    #[error("unknown binder handle {handle:#x}")]
    UnknownBinder {
        /// Handle that was passed to `transact`.
        handle: u64,
    },
    /// The service name is unknown (Android returns `null`).
    #[error("unknown service name {name:?}")]
    UnknownService {
        /// Requested `ServiceManager` name.
        name: String,
    },
    /// A request `Parcel` could not be decoded by the decoded layout.
    #[error("bad request for {interface}::{method}: {detail}")]
    BadRequest {
        /// AIDL interface descriptor.
        interface: String,
        /// Method name.
        method: String,
        /// Human detail (field index, expected op, parcel error).
        detail: String,
    },
    /// The service state machine rejected the transition.
    #[error("illegal state in {component}: {detail}")]
    IllegalState {
        /// Component name (`atms`, `provider`, ...).
        component: &'static str,
        /// Human detail.
        detail: String,
    },
    /// A reply value did not match the decoded reply layout.
    #[error("bad reply for {interface}::{method}: {detail}")]
    BadReply {
        /// AIDL interface descriptor.
        interface: String,
        /// Method name.
        method: String,
        /// Human detail.
        detail: String,
    },
    /// A parcelable codec is not implemented for `class`.
    #[error("no parcelable codec for {class}")]
    UnsupportedParcelable {
        /// Dotted class name.
        class: String,
    },
    /// The `Parcel` codec failed.
    #[error(transparent)]
    Parcel(#[from] ParcelError),
    /// A handler raised an explicit Android `Parcel.EX_*` exception.
    #[error("android exception {code}: {message}")]
    Android {
        /// `Parcel.EX_*` code.
        code: i32,
        /// Message for `EX_SERVICE_SPECIFIC`.
        message: String,
    },
    /// `Activity.requestPermissions` needs the permission dialog, which is an
    /// Activity in the permission controller package
    /// (`PackageManager.buildRequestPermissionsIntent` +
    /// `Activity.requestPermissions`, `Activity.java:5673`). Raydo installs no
    /// system app for it yet (ADR-0029 amendment: system apps in the guest,
    /// multi-process work), so the request is refused with this structured
    /// error. It is never a silent grant and never a fake dialog.
    #[error(
        "permission UI unavailable: {detail} (system app needed: {needs}; configure the answer with the `system.permissions` control ops)"
    )]
    PermissionUiUnavailable {
        /// The permissions the app asked for.
        permissions: Vec<String>,
        /// The configured state's answer for them (`granted`/`denied`).
        state: String,
        /// The work that would make the dialog real.
        needs: String,
        /// One line an agent can act on.
        detail: String,
    },
    /// The session has no network: the relay is down, the session has no netns,
    /// or the `network` module is not attached (NET5, ADR-0030). Fail closed: a
    /// caller must never read this as "offline, keep going".
    #[error("network unavailable: {detail}")]
    NetworkUnavailable {
        /// What is missing, and the call that would fix it.
        detail: String,
    },
    /// The relay is up but this session has no row: its netns is gone.
    #[error("no such network session: {detail}")]
    NetworkNoSuchSession {
        /// The relay's answer, with the relay session name.
        detail: String,
    },
    /// No installed activity's manifest `intent-filter` matched the requested
    /// URI / implicit intent (`ActivityManager.START_INTENT_NOT_RESOLVED`).
    #[error("no activity found to handle intent: {detail}")]
    StartNotFound {
        /// Human-readable explanation naming the unmatched URI/action.
        detail: String,
    },
    #[error("activity {activity} is not resizable (android:resizeableActivity=\"false\"): {detail}")]
    ActivityNotResizable { activity: String, detail: String },
    #[error("job start timed out: {detail}")]
    JobStartTimeout { detail: String },
    #[error("job stop timed out: {detail}")]
    JobStopTimeout { detail: String },
    #[error("job constraints unsatisfied: {detail}")]
    ConstraintUnsatisfied {
        detail: String,
        unsatisfied: Vec<String>,
        unknown: Vec<String>,
    },
    /// Internal failure.
    #[error("internal service error: {0}")]
    Internal(String),
}

impl ServiceError {
    /// Stable machine-readable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedAndroidApi { .. } | Self::NotOwned { .. } => {
                codes::UNSUPPORTED_ANDROID_API
            }
            Self::ModuleUnavailable { .. } => codes::SERVICE_MODULE_UNAVAILABLE,
            Self::ModuleRejected { .. } => codes::SERVICE_MODULE_REJECTED,
            Self::UnknownBinder { .. } => codes::SERVICE_UNKNOWN_BINDER,
            Self::UnknownService { .. } => codes::SERVICE_UNKNOWN_NAME,
            Self::BadRequest { .. } | Self::BadReply { .. } => codes::SERVICE_BAD_REQUEST,
            Self::IllegalState { .. } => codes::SERVICE_ILLEGAL_STATE,
            Self::UnsupportedParcelable { .. } => codes::SERVICE_UNSUPPORTED_PARCELABLE,
            Self::Android { .. } => codes::SERVICE_ANDROID_EXCEPTION,
            Self::Parcel(e) => {
                let _ = e.code();
                codes::SERVICE_PARCEL
            }
            Self::PermissionUiUnavailable { .. } => codes::PERMISSION_UI_UNAVAILABLE,
            Self::NetworkUnavailable { .. } => codes::NETWORK_UNAVAILABLE,
            Self::NetworkNoSuchSession { .. } => codes::NETWORK_NO_SUCH_SESSION,
            Self::StartNotFound { .. } => codes::START_NOT_FOUND,
            Self::JobStartTimeout { .. } => codes::JOB_START_TIMEOUT,
            Self::JobStopTimeout { .. } => codes::JOB_STOP_TIMEOUT,
            Self::ConstraintUnsatisfied { .. } => codes::CONSTRAINT_UNSATISFIED,
            Self::ActivityNotResizable { .. } => codes::UNSUPPORTED_ACTIVITY_NOT_RESIZABLE,
            Self::Internal(_) => codes::SERVICE_INTERNAL,
            Self::ResourceLimit { .. } => codes::ART_RESOURCE_LIMIT,
        }
    }

    /// The Android `Parcel` exception code this error maps onto.
    ///
    /// `AIDL` stubs call `reply.writeException(e)`, whose first `int` is one of
    /// the `Parcel.EX_*` constants. Raydo mirrors that mapping so a real
    /// framework proxy's `readException` sees the right exception class.
    #[must_use]
    pub fn exception_code(&self) -> i32 {
        use crate::exception::*;
        match self {
            Self::UnsupportedAndroidApi { .. }
            | Self::NotOwned { .. }
            | Self::ModuleUnavailable { .. }
            | Self::UnsupportedParcelable { .. }
            | Self::PermissionUiUnavailable { .. }
            | Self::NetworkUnavailable { .. }
            | Self::NetworkNoSuchSession { .. }
            | Self::JobStartTimeout { .. }
            | Self::JobStopTimeout { .. }
            | Self::ActivityNotResizable { .. } => EX_UNSUPPORTED_OPERATION,
            Self::ModuleRejected { .. } => EX_ILLEGAL_ARGUMENT,
            Self::UnknownBinder { .. } | Self::UnknownService { .. } => EX_ILLEGAL_ARGUMENT,
            Self::BadRequest { .. } | Self::BadReply { .. } => EX_ILLEGAL_ARGUMENT,
            Self::ResourceLimit { .. } => EX_UNSUPPORTED_OPERATION,
            Self::IllegalState { .. }
            | Self::StartNotFound { .. }
            | Self::ConstraintUnsatisfied { .. } => EX_ILLEGAL_STATE,
            Self::Android { code, .. } => *code,
            Self::Parcel(_) | Self::Internal(_) => EX_ILLEGAL_ARGUMENT,
        }
    }

    #[must_use]
    pub fn constraint_unsatisfied_fields(&self) -> Option<(&[String], &[String])> {
        match self {
            Self::ConstraintUnsatisfied {
                unsatisfied,
                unknown,
                ..
            } => Some((unsatisfied.as_slice(), unknown.as_slice())),
            _ => None,
        }
    }

    /// The message written after an `EX_SERVICE_SPECIFIC` header.
    #[must_use]
    pub fn exception_message(&self) -> String {
        match self {
            Self::Android { message, .. } => message.clone(),
            _ => self.to_string(),
        }
    }

    /// Build an explicit Android exception (`Parcel.EX_*`).
    #[must_use]
    pub fn android(code: i32, message: impl Into<String>) -> Self {
        Self::Android {
            code,
            message: message.into(),
        }
    }
}

/// Convenience result alias.
pub type Result<T> = core::result::Result<T, ServiceError>;

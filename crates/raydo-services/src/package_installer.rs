//! `IPackageInstaller` and `IPackageInstallerSession` services.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use raydo_aidl::MethodInfo;
use raydo_apk::{AbiPolicy, Apk};
use raydo_parcel::{BinderId, Parcel};

use crate::ams::{BroadcastOptions, BroadcastSender, Extra, IntentFacts};
use crate::atms::AtmsState;
use crate::declared::{AppOpsState, USER_SYSTEM};
use crate::error::{Result, ServiceError};
use crate::exception::{
    write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_NULL_POINTER, EX_SECURITY,
};
use crate::host::{
    CallResult, DeliveryWake, FireSender, NodeRegistrar, PendingDelivery, ServiceObject,
};
use crate::parcelable;
use crate::permissions::PermissionStore;
use crate::pms::PmsState;
use crate::value::{Parcelable, Value};

/// AIDL descriptor for `android.content.pm.IPackageInstaller`.
pub const PACKAGE_INSTALLER_DESCRIPTOR: &str = "android.content.pm.IPackageInstaller";

/// AIDL descriptor for `android.content.pm.IPackageInstallerSession`.
pub const PACKAGE_INSTALLER_SESSION_DESCRIPTOR: &str =
    "android.content.pm.IPackageInstallerSession";

/// AIDL descriptor for `android.content.pm.IPackageInstallerCallback`.
pub const PACKAGE_INSTALLER_CALLBACK_DESCRIPTOR: &str =
    "android.content.pm.IPackageInstallerCallback";

/// AIDL descriptor for `android.content.pm.IPackageDeleteObserver2`.
pub const PACKAGE_DELETE_OBSERVER2_DESCRIPTOR: &str = "android.content.pm.IPackageDeleteObserver2";

const TX_CREATE_SESSION: u32 = 1;
const TX_UPDATE_SESSION_APP_ICON: u32 = 2;
const TX_UPDATE_SESSION_APP_LABEL: u32 = 3;
const TX_ABANDON_SESSION: u32 = 4;
const TX_OPEN_SESSION: u32 = 5;
const TX_GET_SESSION_INFO: u32 = 6;
const TX_GET_ALL_SESSIONS: u32 = 7;
const TX_GET_MY_SESSIONS: u32 = 8;
const TX_REGISTER_CALLBACK: u32 = 10;
const TX_UNREGISTER_CALLBACK: u32 = 11;
const TX_UNINSTALL: u32 = 12;
const TX_SET_PERMISSIONS_RESULT: u32 = 15;

const TX_SESSION_SET_CLIENT_PROGRESS: u32 = 1;
const TX_SESSION_ADD_CLIENT_PROGRESS: u32 = 2;
const TX_SESSION_GET_NAMES: u32 = 3;
const TX_SESSION_OPEN_WRITE: u32 = 4;
const TX_SESSION_OPEN_READ: u32 = 5;
const TX_SESSION_WRITE: u32 = 6;
const TX_SESSION_REMOVE_SPLIT: u32 = 10;
const TX_SESSION_CLOSE: u32 = 11;
const TX_SESSION_COMMIT: u32 = 12;
const TX_SESSION_ABANDON: u32 = 14;
const TX_SESSION_SEAL: u32 = 15;
const TX_SESSION_FETCH_PACKAGE_NAMES: u32 = 16;
const TX_SESSION_IS_MULTI_PACKAGE: u32 = 20;
const TX_SESSION_GET_CHILD_SESSION_IDS: u32 = 21;
const TX_SESSION_GET_PARENT_SESSION_ID: u32 = 24;
const TX_SESSION_IS_STAGED: u32 = 25;
const TX_SESSION_GET_INSTALL_FLAGS: u32 = 26;
const TX_SESSION_REQUEST_USER_PREAPPROVAL: u32 = 27;
const TX_SESSION_IS_APP_ENABLED_PERSISTENT: u32 = 28;
const TX_SESSION_IS_REQUEST_UPDATE_OWNERSHIP: u32 = 29;

const TX_CALLBACK_ON_SESSION_CREATED: u32 = 1;
const TX_CALLBACK_ON_SESSION_BADGING_CHANGED: u32 = 2;
const TX_CALLBACK_ON_SESSION_ACTIVE_CHANGED: u32 = 3;
const TX_CALLBACK_ON_SESSION_PROGRESS_CHANGED: u32 = 4;
const TX_CALLBACK_ON_SESSION_FINISHED: u32 = 5;

const TX_DELETE_OBSERVER_ON_USER_ACTION_REQUIRED: u32 = 1;
const TX_DELETE_OBSERVER_ON_PACKAGE_DELETED: u32 = 2;

const USER_ID_MULTIPLIER: u32 = 100_000;
const ROOT_UID: u32 = 0;
const SYSTEM_UID: u32 = 1000;
const SHELL_UID: u32 = 2000;

const MODE_FULL_INSTALL: i32 = 1;
const MODE_INHERIT_EXISTING: i32 = 2;

const INVALID_SESSION_ID: i32 = -1;
const VERSION_CODE_HIGHEST: i64 = -1;

const USER_ACTION_REQUIRED: i32 = 1;
const USER_ACTION_NOT_REQUIRED: i32 = 2;

const REASON_UNSPECIFIED: i32 = 0;
const REASON_CONFIRM_PACKAGE_CHANGE: i32 = 1;

const INSTALL_ALLOW_DOWNGRADE: i32 = 0x0000_0080;
const INSTALL_DONT_KILL_APP: i32 = 0x0000_1000;
const INSTALL_FORCE_PERMISSION_PROMPT: i32 = 0x0000_0400;
const INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS: i32 = 0x0000_0100;

const STATUS_PENDING_USER_ACTION: i32 = -1;
const STATUS_SUCCESS: i32 = 0;
const STATUS_FAILURE: i32 = 1;
const STATUS_FAILURE_BLOCKED: i32 = 2;
const STATUS_FAILURE_ABORTED: i32 = 3;
const STATUS_FAILURE_INVALID: i32 = 4;
const STATUS_FAILURE_CONFLICT: i32 = 5;
const STATUS_FAILURE_STORAGE: i32 = 6;
const STATUS_FAILURE_INCOMPATIBLE: i32 = 7;

const INSTALL_SUCCEEDED: i32 = 1;
const INSTALL_FAILED_INVALID_APK: i32 = -2;
const INSTALL_FAILED_INSUFFICIENT_STORAGE: i32 = -4;
const INSTALL_FAILED_UPDATE_INCOMPATIBLE: i32 = -7;
const INSTALL_FAILED_OLDER_SDK: i32 = -12;
const INSTALL_FAILED_DEPRECATED_SDK_VERSION: i32 = -29;
const INSTALL_FAILED_INTERNAL_ERROR: i32 = -110;
const INSTALL_FAILED_VERSION_DOWNGRADE: i32 = -25;
const INSTALL_PARSE_FAILED_NOT_APK: i32 = -100;
const INSTALL_PARSE_FAILED_NO_CERTIFICATES: i32 = -103;
const INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES: i32 = -104;
const INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME: i32 = -106;
const INSTALL_FAILED_ABORTED: i32 = -115;
const INSTALL_FAILED_WRONG_INSTALLED_VERSION: i32 = -121;
const INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE: i32 = -129;

const DELETE_SUCCEEDED: i32 = 1;
const DELETE_FAILED_INTERNAL_ERROR: i32 = -1;
const DELETE_FAILED_ABORTED: i32 = -5;

const PERMISSION_INSTALL_PACKAGES: &str = "android.permission.INSTALL_PACKAGES";
const PERMISSION_DELETE_PACKAGES: &str = "android.permission.DELETE_PACKAGES";
const PERMISSION_REQUEST_DELETE_PACKAGES: &str = "android.permission.REQUEST_DELETE_PACKAGES";
const PERMISSION_READ_INSTALL_SESSIONS: &str = "android.permission.READ_INSTALL_SESSIONS";
const PERMISSION_READ_INSTALLED_SESSION_PATHS: &str =
    "android.permission.READ_INSTALLED_SESSION_PATHS";
const PERMISSION_QUERY_ALL_PACKAGES: &str = "android.permission.QUERY_ALL_PACKAGES";
const PERMISSION_UPDATE_PACKAGES_WITHOUT_USER_ACTION: &str =
    "android.permission.UPDATE_PACKAGES_WITHOUT_USER_ACTION";

const ACTION_CONFIRM_INSTALL: &str = "android.content.pm.action.CONFIRM_INSTALL";
const ACTION_CONFIRM_PRE_APPROVAL: &str = "android.content.pm.action.CONFIRM_PRE_APPROVAL";
const ACTION_UNINSTALL_PACKAGE: &str = "android.intent.action.UNINSTALL_PACKAGE";
const ACTION_PACKAGE_ADDED: &str = "android.intent.action.PACKAGE_ADDED";
const ACTION_PACKAGE_REPLACED: &str = "android.intent.action.PACKAGE_REPLACED";
const ACTION_MY_PACKAGE_REPLACED: &str = "android.intent.action.MY_PACKAGE_REPLACED";
const ACTION_PACKAGE_REMOVED: &str = "android.intent.action.PACKAGE_REMOVED";
const ACTION_PACKAGE_FULLY_REMOVED: &str = "android.intent.action.PACKAGE_FULLY_REMOVED";
const ACTION_PACKAGE_REMOVED_INTERNAL: &str = "android.intent.action.PACKAGE_REMOVED_INTERNAL";
const ACTION_UID_REMOVED: &str = "android.intent.action.UID_REMOVED";

const EXTRA_SESSION_ID: &str = "android.content.pm.extra.SESSION_ID";
const EXTRA_STATUS: &str = "android.content.pm.extra.STATUS";
const EXTRA_STATUS_MESSAGE: &str = "android.content.pm.extra.STATUS_MESSAGE";
const EXTRA_LEGACY_STATUS: &str = "android.content.pm.extra.LEGACY_STATUS";
const EXTRA_PACKAGE_NAME: &str = "android.content.pm.extra.PACKAGE_NAME";
const EXTRA_PRE_APPROVAL: &str = "android.content.pm.extra.PRE_APPROVAL";
const EXTRA_CALLBACK: &str = "android.content.pm.extra.CALLBACK";
const EXTRA_DELETE_FLAGS: &str = "android.content.pm.extra.DELETE_FLAGS";
const EXTRA_INTENT: &str = "android.intent.extra.INTENT";
const EXTRA_UID: &str = "android.intent.extra.UID";
const EXTRA_REPLACING: &str = "android.intent.extra.REPLACING";
const EXTRA_DATA_REMOVED: &str = "android.intent.extra.DATA_REMOVED";
const EXTRA_SYSTEM_UPDATE_UNINSTALL: &str = "android.intent.extra.SYSTEM_UPDATE_UNINSTALL";
const EXTRA_DONT_KILL_APP: &str = "android.intent.extra.DONT_KILL_APP";
const EXTRA_USER_INITIATED: &str = "android.intent.extra.USER_INITIATED";
const EXTRA_REMOVED_FOR_ALL_USERS: &str = "android.intent.extra.REMOVED_FOR_ALL_USERS";
const PLATFORM_PACKAGE_NAME: &str = "android";

const FILE_BRIDGE_CMD_WRITE: i32 = 1;
const FILE_BRIDGE_CMD_FSYNC: i32 = 2;
const FILE_BRIDGE_CMD_CLOSE: i32 = 3;

const DEFAULT_MAX_SESSION_BYTES: u64 = 512 * 1024 * 1024;
const SESSION_INFO_CLASS: &str = "android.content.pm.PackageInstaller$SessionInfo";
const UNINSTALL_CALLBACK_CLASS: &str = "android.content.pm.PackageManager$UninstallCompleteCallback";

static NEXT_FALLBACK_DIR_ID: AtomicU64 = AtomicU64::new(1);

/// Runtime package lifecycle event emitted for the launcher's secondary pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageLifecycleEvent {
    Installed {
        package: String,
        uid: i32,
        base_apk: PathBuf,
        guest_base_apk: String,
        splits: Vec<(PathBuf, String)>,
        lib_root: PathBuf,
        layout: crate::native_libs::NativeLibLayout,
        replacing: bool,
        dont_kill_app: bool,
        old_install_dir: Option<PathBuf>,
    },
    Removed {
        package: String,
        uid: i32,
    },
}

/// Configuration for session staging, permanent install storage, and confirm UI.
#[derive(Debug, Clone)]
pub struct PackageInstallerConfig {
    pub stage_root: PathBuf,
    pub installed_root: PathBuf,
    pub guest_stage_root: String,
    pub guest_installed_root: String,
    pub abi_policy: AbiPolicy,
    pub installer_app_package: Option<String>,
    pub app_data_root: Option<PathBuf>,
    pub storage_root: Option<PathBuf>,
    pub max_session_bytes: u64,
}

impl Default for PackageInstallerConfig {
    fn default() -> Self {
        let id = NEXT_FALLBACK_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "raydo-pkginst-{}-{id}",
            std::process::id()
        ));
        Self {
            stage_root: root.join("stage"),
            installed_root: root.join("installed"),
            guest_stage_root: "/data/app-stage".to_string(),
            guest_installed_root: "/data/app-installed".to_string(),
            abi_policy: AbiPolicy::x86_64_only(),
            installer_app_package: None,
            app_data_root: None,
            storage_root: None,
            max_session_bytes: DEFAULT_MAX_SESSION_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct InstallerCallbackKey {
    uid: u32,
    pid: i32,
    binder: u64,
}

#[derive(Debug, Clone)]
struct SessionParamsData {
    mode: i32,
    install_flags: i32,
    install_location: i32,
    install_reason: i32,
    install_scenario: i32,
    size_bytes: i64,
    app_package_name: Option<String>,
    app_icon: Parcelable,
    app_label: Option<String>,
    originating_uri: Parcelable,
    originating_uid: i32,
    referrer_uri: Parcelable,
    _abi_override: Option<String>,
    _volume_uuid: Option<String>,
    permission_states: BTreeMap<String, i32>,
    whitelisted_restricted_permissions: Option<Vec<String>>,
    auto_revoke_permissions_mode: i32,
    installer_package_name: Option<String>,
    is_multi_package: bool,
    is_staged: bool,
    force_queryable_override: bool,
    required_installed_version_code: i64,
    rollback_data_policy: i32,
    require_user_action: i32,
    package_source: i32,
    application_enabled_setting_persistent: bool,
}

#[derive(Debug, Clone)]
struct PreapprovalDetailsData {
    icon: Parcelable,
    label: String,
    locale: String,
    package_name: String,
}

struct CommitGuard {
    state: Arc<Mutex<PackageInstallerState>>,
}

impl CommitGuard {
    fn new(state: Arc<Mutex<PackageInstallerState>>) -> Self {
        Self { state }
    }
}

impl Drop for CommitGuard {
    fn drop(&mut self) {
        let wake = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.active_commits = guard.active_commits.saturating_sub(1);
            guard.delivery_wake.clone()
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }
}

struct ActiveBridge {
    server_shutdown: Option<UnixStream>,
    closed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
}

impl ActiveBridge {
    fn is_open(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }

    fn force_close(&mut self) {
        if let Some(stream) = self.server_shutdown.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

#[derive(Debug, Clone)]
struct SessionCommitSnapshot {
    session_id: i32,
    installer_uid: u32,
    installer_package_name: Option<String>,
    initiating_package_name: Option<String>,
    params: SessionParamsData,
    stage_dir: PathBuf,
    guest_stage_dir: String,
    staged_files: BTreeMap<String, PathBuf>,
    removed_splits: BTreeSet<String>,
    status_receiver: Option<u64>,
    app_package_name: Option<String>,
}

struct ExistingPackageFacts {
    base_path: PathBuf,
    split_names: Vec<String>,
    split_paths: Vec<PathBuf>,
    is_primary: bool,
    version_code: i64,
    signatures: Vec<Vec<u8>>,
}

struct InstallSessionRecord {
    session_id: i32,
    user_id: i32,
    installer_uid: u32,
    installer_package_name: Option<String>,
    initiating_package_name: Option<String>,
    installer_attribution_tag: Option<String>,
    params: SessionParamsData,
    stage_dir: PathBuf,
    guest_stage_dir: String,
    staged_files: BTreeMap<String, PathBuf>,
    removed_splits: BTreeSet<String>,
    bridges: Vec<ActiveBridge>,
    active_writes: usize,
    bytes_written: Arc<AtomicU64>,
    open_handles: usize,
    client_progress: f32,
    internal_progress: f32,
    reported_progress: f32,
    sealed: bool,
    committed: bool,
    destroyed: bool,
    permissions_accepted: bool,
    pending_user_action_reason: i32,
    preapproval_requested: bool,
    preapproval_details: Option<PreapprovalDetailsData>,
    preapproval_receiver: Option<u64>,
    status_receiver: Option<u64>,
    resolved_base_code_path: Option<String>,
    app_package_name: Option<String>,
    created_millis: i64,
    session_applied: bool,
    session_ready: bool,
    session_failed: bool,
    session_error_code: i32,
    session_error_message: String,
}

impl InstallSessionRecord {
    fn compute_progress(&self) -> f32 {
        (self.client_progress.clamp(0.0, 1.0) * 0.8
            + self.internal_progress.clamp(0.0, 1.0) * 0.2)
            .clamp(0.0, 1.0)
    }

    fn has_open_bridges(&self) -> bool {
        self.bridges.iter().any(ActiveBridge::is_open)
    }

    fn take_bridge_error(&self) -> Option<String> {
        for bridge in &self.bridges {
            let guard = bridge
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(err) = guard.as_ref() {
                return Some(err.clone());
            }
        }
        None
    }

    fn force_close_bridges(&mut self) {
        for bridge in &mut self.bridges {
            bridge.force_close();
        }
        self.bridges.clear();
    }

    fn prune_closed_bridges(&mut self) {
        self.bridges.retain(|b| {
            b.is_open()
                || b.error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some()
        });
    }

    fn resolved_app_package_name(&self) -> Option<&str> {
        self.app_package_name
            .as_deref()
            .or(self.params.app_package_name.as_deref())
    }

    fn commit_snapshot(&self) -> SessionCommitSnapshot {
        SessionCommitSnapshot {
            session_id: self.session_id,
            installer_uid: self.installer_uid,
            installer_package_name: self.installer_package_name.clone(),
            initiating_package_name: self.initiating_package_name.clone(),
            params: self.params.clone(),
            stage_dir: self.stage_dir.clone(),
            guest_stage_dir: self.guest_stage_dir.clone(),
            staged_files: self.staged_files.clone(),
            removed_splits: self.removed_splits.clone(),
            status_receiver: self.status_receiver,
            app_package_name: self.app_package_name.clone(),
        }
    }
}

const MAX_SAFE_LABEL_LENGTH: usize = 1000;

fn normalize_app_label(raw: &str) -> String {
    raw.trim().chars().take(MAX_SAFE_LABEL_LENGTH).collect()
}

fn apk_app_label(apk: &Apk, label_ref: u32, fallback: &str, locale: &str) -> String {
    let label = if label_ref != 0 {
        apk.resources()
            .ok()
            .flatten()
            .and_then(|table| table.resolve_string_with_locale(label_ref, locale))
            .map(|text| text.trim().to_string())
    } else {
        None
    };
    normalize_app_label(label.as_deref().unwrap_or(fallback))
}

fn installed_package_app_label(pms: &Arc<Mutex<PmsState>>, package: &str) -> Option<String> {
    let (literal, label_res, apk_path) = {
        let guard = pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = guard.lookup(Some(package))?;
        (
            record.app.non_localized_label.clone(),
            record.app.label_res,
            record.apk_path.clone(),
        )
    };
    if let Some(label) = literal {
        return Some(normalize_app_label(&label));
    }
    if label_res != 0 {
        let resolved = Apk::open(&apk_path)
            .ok()
            .and_then(|apk| apk.resources().ok().flatten())
            .and_then(|table| table.resolve_string(label_res as u32));
        if let Some(label) = resolved {
            return Some(normalize_app_label(&label));
        }
    }
    Some(package.to_string())
}

fn existing_package_facts(
    pms: &Arc<Mutex<PmsState>>,
    package: &str,
) -> Option<ExistingPackageFacts> {
    let guard = pms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.lookup(Some(package)).map(|record| ExistingPackageFacts {
        base_path: record.apk_path.clone(),
        split_names: record.app.split_names.clone(),
        split_paths: record.split_apk_paths.clone(),
        is_primary: record.package.package_name == guard.primary().package.package_name,
        version_code: guard.long_version_code(package).unwrap_or(0),
        signatures: record.package.signatures.clone(),
    })
}

/// Shared state behind `IPackageInstaller`, active sessions, and delete observers.
pub struct PackageInstallerState {
    pms: Arc<Mutex<PmsState>>,
    atms: Option<Arc<Mutex<AtmsState>>>,
    _appops: Option<Arc<Mutex<AppOpsState>>>,
    permissions: Option<Arc<Mutex<PermissionStore>>>,
    nodes: NodeRegistrar,
    fire: Option<FireSender>,
    delivery_wake: Option<Arc<DeliveryWake>>,
    config: PackageInstallerConfig,
    next_session_id: i32,
    install_generation: u64,
    active_commits: usize,
    sessions: BTreeMap<i32, InstallSessionRecord>,
    callbacks: BTreeMap<InstallerCallbackKey, i32>,
    retained: Vec<BinderId>,
    released: Vec<BinderId>,
    deliveries: Vec<PendingDelivery>,
    lifecycle_events: VecDeque<PackageLifecycleEvent>,
}

impl PackageInstallerState {
    /// Construct shared state with the session's service handles.
    #[must_use]
    pub fn new(
        pms: Arc<Mutex<PmsState>>,
        atms: Option<Arc<Mutex<AtmsState>>>,
        appops: Option<Arc<Mutex<AppOpsState>>>,
        permissions: Option<Arc<Mutex<PermissionStore>>>,
        nodes: NodeRegistrar,
        fire: Option<FireSender>,
    ) -> Self {
        Self {
            pms,
            atms,
            _appops: appops,
            permissions,
            nodes,
            fire,
            delivery_wake: None,
            config: PackageInstallerConfig::default(),
            next_session_id: 1,
            install_generation: 1,
            active_commits: 0,
            sessions: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            retained: Vec::new(),
            released: Vec::new(),
            deliveries: Vec::new(),
            lifecycle_events: VecDeque::new(),
        }
    }

    /// Replace the staging, install storage, ABI policy, and installer-app configuration.
    pub fn configure(&mut self, config: PackageInstallerConfig) {
        self.config = config;
    }

    /// Set the fire-intent-sender callback after installation when created lazily.
    pub fn set_fire_sender(&mut self, fire: FireSender) {
        self.fire = Some(fire);
    }

    /// Attach the session's delivery wake for asynchronous install work.
    pub fn set_delivery_wake(&mut self, wake: Option<Arc<DeliveryWake>>) {
        self.delivery_wake = wake;
    }

    /// Whether no asynchronous commit worker is running.
    #[must_use]
    pub fn is_commit_idle(&self) -> bool {
        self.active_commits == 0
    }

    /// Set the stock package installer package name once staged.
    pub fn set_installer_app_package(&mut self, package: Option<String>) {
        self.config.installer_app_package = package;
    }

    /// Current configuration.
    #[must_use]
    pub fn config(&self) -> &PackageInstallerConfig {
        &self.config
    }

    /// Drain queued lifecycle events for the live runtime.
    pub fn drain_lifecycle_events(&mut self) -> Vec<PackageLifecycleEvent> {
        self.lifecycle_events.drain(..).collect()
    }

    fn drain_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }

    fn is_privileged_uid(uid: u32) -> bool {
        matches!(uid, ROOT_UID | SYSTEM_UID | SHELL_UID)
    }

    fn has_uid_permission(&self, uid: u32, permission: &str) -> bool {
        if Self::is_privileged_uid(uid) {
            return true;
        }
        if let Some(store) = self.permissions.as_ref() {
            let guard = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
        }
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_uid_permission(uid, permission)
    }

    fn enforce_system_user(method: &str, caller_uid: u32, user_id: i32) -> Result<()> {
        if user_id != USER_SYSTEM
            || caller_uid / USER_ID_MULTIPLIER != USER_SYSTEM as u32
        {
            return Err(ServiceError::android(
                EX_SECURITY,
                format!(
                    "{method}: cross-user access denied for uid {caller_uid} and user {user_id}"
                ),
            ));
        }
        Ok(())
    }

    fn check_package_belongs_to_uid(
        &self,
        method: &str,
        caller_uid: u32,
        package: Option<&str>,
    ) -> Result<String> {
        let pkg = package.filter(|p| !p.is_empty()).ok_or_else(|| {
            ServiceError::android(
                EX_SECURITY,
                format!("{method}: installerPackageName must not be empty"),
            )
        })?;
        let uid_i32 = i32::try_from(caller_uid).map_err(|_| {
            ServiceError::android(
                EX_SECURITY,
                format!("Package {pkg} does not belong to calling uid {caller_uid}"),
            )
        })?;
        let owned = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages_for_uid(uid_i32)
            .iter()
            .any(|name| name == pkg);
        if !owned {
            return Err(ServiceError::android(
                EX_SECURITY,
                format!("Package {pkg} does not belong to calling uid {caller_uid}"),
            ));
        }
        Ok(pkg.to_string())
    }

    fn can_view_session(&self, caller_uid: u32, session: &InstallSessionRecord) -> bool {
        if session.destroyed {
            return false;
        }
        if caller_uid == session.installer_uid
            || self.has_uid_permission(caller_uid, PERMISSION_INSTALL_PACKAGES)
            || self.has_uid_permission(caller_uid, PERMISSION_READ_INSTALL_SESSIONS)
            || self.has_uid_permission(caller_uid, PERMISSION_QUERY_ALL_PACKAGES)
        {
            return true;
        }
        if let Some(pkg) = session.resolved_app_package_name() {
            return self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .can_query_package(caller_uid, pkg, None, false);
        }
        false
    }

    fn can_read_session_paths(&self, caller_uid: u32, session: &InstallSessionRecord) -> bool {
        caller_uid == session.installer_uid
            || self.has_uid_permission(caller_uid, PERMISSION_INSTALL_PACKAGES)
            || self.has_uid_permission(caller_uid, PERMISSION_READ_INSTALLED_SESSION_PATHS)
    }

    fn enforce_session_owner(
        method: &str,
        caller_uid: u32,
        session: &InstallSessionRecord,
    ) -> Result<()> {
        if caller_uid == session.installer_uid
            || matches!(caller_uid, ROOT_UID | SYSTEM_UID)
        {
            return Ok(());
        }
        Err(ServiceError::android(
            EX_SECURITY,
            format!(
                "{method}: caller uid {caller_uid} does not own session {}",
                session.session_id
            ),
        ))
    }

    fn emit_callback(&mut self, session_id: i32, code: u32, method: &str, extra: CallbackPayload) {
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let installer_uid = session.installer_uid;
        let app_pkg = session.resolved_app_package_name().map(str::to_string);
        let recipients: Vec<BinderId> = self
            .callbacks
            .keys()
            .filter(|key| {
                if key.uid == installer_uid
                    || self.has_uid_permission(key.uid, PERMISSION_INSTALL_PACKAGES)
                    || self.has_uid_permission(key.uid, PERMISSION_QUERY_ALL_PACKAGES)
                {
                    return true;
                }
                if let Some(pkg) = app_pkg.as_deref() {
                    return self
                        .pms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .can_query_package(key.uid, pkg, None, false);
                }
                false
            })
            .map(|key| BinderId(key.binder))
            .collect();

        for target in recipients {
            let mut data = Parcel::new();
            let _ = data.write_interface_token(PACKAGE_INSTALLER_CALLBACK_DESCRIPTOR);
            data.write_int32(session_id);
            match extra {
                CallbackPayload::None => {}
                CallbackPayload::Bool(v) => data.write_int32(i32::from(v)),
                CallbackPayload::Float(v) => data.write_float(v),
            }
            self.deliveries.push(PendingDelivery {
                target,
                interface: PACKAGE_INSTALLER_CALLBACK_DESCRIPTOR.to_string(),
                code,
                method: method.to_string(),
                data,
            });
        }
    }

    fn fire_intent_sender(&self, binder: Option<u64>, fill_in: IntentFacts) {
        let Some(handle) = binder.filter(|id| *id != 0) else {
            return;
        };
        let Some(fire) = self.fire.as_ref() else {
            return;
        };
        let _ = fire(handle, 0, Some(fill_in));
    }

    fn send_install_status(
        &self,
        receiver: Option<u64>,
        session_id: i32,
        package_name: Option<&str>,
        legacy_status: i32,
        message: &str,
        preapproval: bool,
    ) {
        let mut fill_in = IntentFacts::default();
        if let Some(pkg) = package_name {
            fill_in
                .extras
                .insert(EXTRA_PACKAGE_NAME.to_string(), Extra::String(pkg.to_string()));
        }
        fill_in
            .extras
            .insert(EXTRA_SESSION_ID.to_string(), Extra::Int(session_id));
        fill_in.extras.insert(
            EXTRA_STATUS.to_string(),
            Extra::Int(install_status_to_public(legacy_status)),
        );
        fill_in.extras.insert(
            EXTRA_STATUS_MESSAGE.to_string(),
            Extra::String(format_install_status_message(legacy_status, message)),
        );
        fill_in.extras.insert(
            EXTRA_LEGACY_STATUS.to_string(),
            Extra::Int(legacy_status),
        );
        fill_in
            .extras
            .insert(EXTRA_PRE_APPROVAL.to_string(), Extra::Bool(preapproval));
        self.fire_intent_sender(receiver, fill_in);
    }

    fn send_user_action_required(
        &self,
        receiver: Option<u64>,
        session_id: i32,
        confirm_intent: &IntentFacts,
        preapproval: bool,
    ) {
        let mut fill_in = IntentFacts::default();
        fill_in
            .extras
            .insert(EXTRA_SESSION_ID.to_string(), Extra::Int(session_id));
        fill_in.extras.insert(
            EXTRA_STATUS.to_string(),
            Extra::Int(STATUS_PENDING_USER_ACTION),
        );
        fill_in
            .extras
            .insert(EXTRA_PRE_APPROVAL.to_string(), Extra::Bool(preapproval));
        fill_in.extras.insert(
            EXTRA_INTENT.to_string(),
            Extra::Parcelable(confirm_intent.to_parcelable()),
        );
        self.fire_intent_sender(receiver, fill_in);
    }

    fn send_delete_status(
        &self,
        receiver: Option<u64>,
        package_name: &str,
        legacy_status: i32,
        message: &str,
    ) {
        let mut fill_in = IntentFacts::default();
        fill_in.extras.insert(
            EXTRA_PACKAGE_NAME.to_string(),
            Extra::String(package_name.to_string()),
        );
        fill_in.extras.insert(
            EXTRA_STATUS.to_string(),
            Extra::Int(delete_status_to_public(legacy_status)),
        );
        fill_in.extras.insert(
            EXTRA_STATUS_MESSAGE.to_string(),
            Extra::String(format_delete_status_message(legacy_status, message)),
        );
        fill_in.extras.insert(
            EXTRA_LEGACY_STATUS.to_string(),
            Extra::Int(legacy_status),
        );
        self.fire_intent_sender(receiver, fill_in);
    }

    fn broadcast_package_event(&self, intent: &IntentFacts, allowed_uids: &BTreeSet<u32>) {
        let Some(atms) = self.atms.as_ref() else {
            return;
        };
        let mut guard = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = BroadcastOptions {
            share_identity: false,
            required_permissions: &[],
            excluded_permissions: &[],
            app_op: None,
            result_extras: None,
            allowed_uids: Some(allowed_uids),
        };
        let _ = guard.ams.broadcast_with_options(
            intent,
            0,
            0,
            None,
            &BroadcastSender::system(),
            options,
        );
    }

    fn broadcast_package_event_targeted(
        &self,
        intent: &IntentFacts,
        target_package: &str,
        target_uid: Option<u32>,
    ) {
        let Some(uid) = target_uid.or_else(|| {
            if target_package == PLATFORM_PACKAGE_NAME {
                Some(SYSTEM_UID)
            } else {
                self.pms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .lookup(Some(target_package))
                    .and_then(|record| u32::try_from(record.app.uid).ok())
            }
        }) else {
            return;
        };
        let mut allowed = BTreeSet::new();
        allowed.insert(uid);
        let mut targeted = intent.clone();
        targeted.package = Some(target_package.to_string());
        self.broadcast_package_event(&targeted, &allowed);
    }

    fn insert_removed_extras(
        intent: &mut IntentFacts,
        uid: i32,
        data_removed: bool,
        dont_kill_app: bool,
        replacing: bool,
        removed_for_all_users: bool,
    ) {
        intent.extras.insert(EXTRA_UID.to_string(), Extra::Int(uid));
        intent
            .extras
            .insert(EXTRA_DATA_REMOVED.to_string(), Extra::Bool(data_removed));
        intent.extras.insert(
            EXTRA_SYSTEM_UPDATE_UNINSTALL.to_string(),
            Extra::Bool(false),
        );
        intent.extras.insert(
            EXTRA_DONT_KILL_APP.to_string(),
            Extra::Bool(dont_kill_app),
        );
        intent
            .extras
            .insert(EXTRA_USER_INITIATED.to_string(), Extra::Bool(true));
        if replacing {
            intent
                .extras
                .insert(EXTRA_REPLACING.to_string(), Extra::Bool(true));
        }
        intent.extras.insert(
            EXTRA_REMOVED_FOR_ALL_USERS.to_string(),
            Extra::Bool(removed_for_all_users),
        );
    }

    fn send_removed_broadcasts(
        &self,
        package: &str,
        uid: i32,
        installer_package: Option<&str>,
        installer_uid: Option<u32>,
        visible_uids: &BTreeSet<u32>,
        data_removed: bool,
        dont_kill_app: bool,
        replacing: bool,
        removed_for_all_users: bool,
    ) {
        let pkg_uri = format!("package:{package}");
        let mut removed = IntentFacts::action(ACTION_PACKAGE_REMOVED);
        removed.data = Some(pkg_uri.clone());
        Self::insert_removed_extras(
            &mut removed,
            uid,
            data_removed,
            dont_kill_app,
            replacing,
            removed_for_all_users,
        );
        if let Some(installer) = installer_package {
            self.broadcast_package_event_targeted(&removed, installer, installer_uid);
        }
        self.broadcast_package_event(&removed, visible_uids);
        let mut internal = IntentFacts::action(ACTION_PACKAGE_REMOVED_INTERNAL);
        internal.data = Some(pkg_uri);
        Self::insert_removed_extras(
            &mut internal,
            uid,
            data_removed,
            dont_kill_app,
            replacing,
            removed_for_all_users,
        );
        self.broadcast_package_event_targeted(&internal, PLATFORM_PACKAGE_NAME, None);
        if data_removed && !replacing {
            let mut fully = IntentFacts::action(ACTION_PACKAGE_FULLY_REMOVED);
            fully.data = Some(format!("package:{package}"));
            Self::insert_removed_extras(
                &mut fully,
                uid,
                data_removed,
                dont_kill_app,
                replacing,
                removed_for_all_users,
            );
            self.broadcast_package_event(&fully, visible_uids);
            let mut uid_removed = IntentFacts::action(ACTION_UID_REMOVED);
            Self::insert_removed_extras(
                &mut uid_removed,
                uid,
                data_removed,
                dont_kill_app,
                replacing,
                removed_for_all_users,
            );
            self.broadcast_package_event(&uid_removed, visible_uids);
        }
    }

    fn cleanup_uninstalled_package_files(&self, package: &str) {
        if let Some(root) = self.config.app_data_root.as_ref() {
            let _ = fs::remove_dir_all(root.join(package));
            let _ = fs::remove_dir_all(root.join(".device-protected").join(package));
        }
        if let Some(root) = self.config.storage_root.as_ref() {
            let _ = fs::remove_dir_all(root.join(package));
        }
        let installed_root = &self.config.installed_root;
        let prefix = format!("{package}-");
        if let Ok(entries) = fs::read_dir(installed_root) {
            for entry in entries.flatten() {
                let is_dir = entry
                    .file_type()
                    .map(|kind| kind.is_dir() && !kind.is_symlink())
                    .unwrap_or(false);
                if !is_dir {
                    continue;
                }
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let Some(suffix) = name.strip_prefix(&prefix) else {
                    continue;
                };
                if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    fn should_require_user_action(
        &self,
        session: &InstallSessionRecord,
        target_package: &str,
        target_sdk: u32,
    ) -> bool {
        if session.permissions_accepted {
            return false;
        }
        let force_prompt = (session.params.install_flags & INSTALL_FORCE_PERMISSION_PROMPT) != 0
            || session.params.require_user_action == USER_ACTION_REQUIRED;
        let caller_uid = session.installer_uid;
        if matches!(caller_uid, ROOT_UID | SYSTEM_UID | SHELL_UID)
            || self.has_uid_permission(caller_uid, PERMISSION_INSTALL_PACKAGES)
        {
            return force_prompt;
        }
        if force_prompt {
            return true;
        }
        if session.params.require_user_action == USER_ACTION_NOT_REQUIRED
            && self.has_uid_permission(caller_uid, PERMISSION_UPDATE_PACKAGES_WITHOUT_USER_ACTION)
            && target_sdk >= 31
        {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = pms.lookup(Some(target_package)) {
                let installer_match = existing.installer_package.is_some()
                    && existing.installer_package == session.installer_package_name;
                let self_update = existing.app.uid as u32 == caller_uid;
                let can_install = session
                    .installer_package_name
                    .as_deref()
                    .is_some_and(|pkg| {
                        pms.can_request_package_installs(pkg, caller_uid)
                            .unwrap_or(false)
                    });
                if can_install && (installer_match || self_update) {
                    return false;
                }
            }
        }
        true
    }

    fn validate_staged_apks(
        pms: &Arc<Mutex<PmsState>>,
        session: &SessionCommitSnapshot,
    ) -> std::result::Result<ValidatedPackageSet, (i32, Option<String>, String)> {
        let mut candidate_files: Vec<(String, PathBuf)> = Vec::new();
        for (name, path) in &session.staged_files {
            if session.removed_splits.contains(name) {
                continue;
            }
            candidate_files.push((name.clone(), path.clone()));
        }

        if candidate_files.is_empty() && session.params.mode != MODE_INHERIT_EXISTING {
            return Err((
                INSTALL_FAILED_INVALID_APK,
                None,
                "No APK files were staged in session".to_string(),
            ));
        }

        if session.params.mode == MODE_INHERIT_EXISTING {
            let mut target_pkg = session.params.app_package_name.clone();
            if target_pkg.is_none() {
                for (_, path) in &candidate_files {
                    if let Ok(apk) = Apk::open(path) {
                        if let Ok(manifest) = apk.manifest() {
                            target_pkg = Some(manifest.package);
                            break;
                        }
                    }
                }
            }
            let pkg_name = target_pkg.ok_or_else(|| {
                (
                    INSTALL_FAILED_INVALID_APK,
                    None,
                    "MODE_INHERIT_EXISTING requires an installed package".to_string(),
                )
            })?;
            let existing = existing_package_facts(pms, &pkg_name).ok_or_else(|| {
                (
                    INSTALL_FAILED_INVALID_APK,
                    Some(pkg_name.clone()),
                    format!("Package {pkg_name} is not installed"),
                )
            })?;
            let mut staged_split_names: BTreeSet<Option<String>> = BTreeSet::new();
            for (_, path) in &candidate_files {
                if let Ok(apk) = Apk::open(path) {
                    if let Ok(manifest) = apk.manifest() {
                        staged_split_names.insert(manifest.split);
                    }
                }
            }
            if !staged_split_names.contains(&None) {
                if existing.base_path.exists() {
                    candidate_files.push(("base.apk".to_string(), existing.base_path.clone()));
                }
            }
            for (split_name, host_path) in existing
                .split_names
                .iter()
                .zip(existing.split_paths.iter())
            {
                if session.removed_splits.contains(split_name)
                    || staged_split_names.contains(&Some(split_name.clone()))
                {
                    continue;
                }
                if host_path.exists() {
                    candidate_files
                        .push((format!("split_{split_name}.apk"), host_path.clone()));
                }
            }
        }

        let mut base: Option<ValidatedApk> = None;
        let mut splits: Vec<ValidatedApk> = Vec::new();
        let mut seen_splits: BTreeSet<String> = BTreeSet::new();

        for (stage_name, path) in candidate_files {
            let apk = Apk::open(&path).map_err(|e| {
                (
                    INSTALL_PARSE_FAILED_NOT_APK,
                    None,
                    format!("Failed to parse {stage_name}: {e}"),
                )
            })?;
            let manifest = apk.manifest().map_err(|e| {
                (
                    INSTALL_PARSE_FAILED_NOT_APK,
                    None,
                    format!("Failed to read manifest of {stage_name}: {e}"),
                )
            })?;
            raydo_apk::validate_package_name(&manifest.package).map_err(|e| {
                (
                    INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME,
                    None,
                    format!("Invalid manifest package: {e}"),
                )
            })?;
            if let Some(split_name) = manifest.split.as_deref() {
                raydo_apk::validate_split_name(split_name).map_err(|e| {
                    (
                        INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME,
                        Some(manifest.package.clone()),
                        format!("Invalid manifest split: {e}"),
                    )
                })?;
            }
            if manifest.split.is_none() {
                if let Some((code, package, message)) = sdk_compat_error(
                    &manifest.package,
                    manifest.min_sdk,
                    manifest.target_sdk,
                ) {
                    return Err((code, Some(package), message));
                }
            }
            let target_sdk = manifest.target_sdk.or(manifest.min_sdk).unwrap_or(1);
            let verified = crate::apk_verify::verify_apk(&apk, target_sdk).map_err(|e| {
                (
                    INSTALL_PARSE_FAILED_NO_CERTIFICATES,
                    None,
                    format!("Signature verification failed for {stage_name}: {e}"),
                )
            })?;
            let long_version = ((manifest.version_code_major.unwrap_or(0) as u64) << 32) as i64
                | (manifest.version_code.unwrap_or(0) as u32 as i64);
            let item = ValidatedApk {
                stage_name,
                path,
                package: manifest.package.clone(),
                split: manifest.split.clone(),
                version_code: long_version,
                target_sdk,
                signatures: verified.signers,
            };
            if let Some(split_name) = item.split.as_ref() {
                if !seen_splits.insert(split_name.clone()) {
                    return Err((
                        INSTALL_FAILED_INVALID_APK,
                        Some(item.package.clone()),
                        format!("Duplicate split {split_name}"),
                    ));
                }
                splits.push(item);
            } else {
                if base.is_some() {
                    return Err((
                        INSTALL_FAILED_INVALID_APK,
                        Some(item.package.clone()),
                        "Multiple base APKs in session".to_string(),
                    ));
                }
                base = Some(item);
            }
        }

        let base = base.ok_or_else(|| {
            (
                INSTALL_FAILED_INVALID_APK,
                None,
                "Session is missing a base APK".to_string(),
            )
        })?;

        if let Some(expected_pkg) = session.params.app_package_name.as_deref() {
            if !expected_pkg.is_empty() && expected_pkg != base.package {
                return Err((
                    INSTALL_FAILED_INVALID_APK,
                    Some(base.package.clone()),
                    format!(
                        "APK package {} does not match session package {expected_pkg}",
                        base.package
                    ),
                ));
            }
        }

        for split in &splits {
            if split.package != base.package {
                return Err((
                    INSTALL_FAILED_INVALID_APK,
                    Some(base.package.clone()),
                    format!(
                        "Split {} package {} does not match base {}",
                        split.stage_name, split.package, base.package
                    ),
                ));
            }
            if split.version_code != base.version_code {
                return Err((
                    INSTALL_FAILED_INVALID_APK,
                    Some(base.package.clone()),
                    format!(
                        "Split {} version {} does not match base {}",
                        split.stage_name, split.version_code, base.version_code
                    ),
                ));
            }
            if !certificates_equal(&base.signatures, &split.signatures) {
                return Err((
                    INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES,
                    Some(base.package.clone()),
                    format!(
                        "Split {} certificates do not match base APK",
                        split.stage_name
                    ),
                ));
            }
        }

        let mut replacing = false;
        if let Some(existing) = existing_package_facts(pms, &base.package) {
            replacing = true;
            if existing.is_primary {
                return Err((
                    INSTALL_FAILED_UPDATE_INCOMPATIBLE,
                    Some(base.package.clone()),
                    format!("Cannot replace active primary package {}", base.package),
                ));
            }
            let existing_version = existing.version_code;
            if session.params.required_installed_version_code != VERSION_CODE_HIGHEST
                && session.params.required_installed_version_code != existing_version
            {
                return Err((
                    INSTALL_FAILED_WRONG_INSTALLED_VERSION,
                    Some(base.package.clone()),
                    format!(
                        "Required installed version {} does not match existing {}",
                        session.params.required_installed_version_code, existing_version
                    ),
                ));
            }
            if !certificates_equal(&existing.signatures, &base.signatures) {
                return Err((
                    INSTALL_FAILED_UPDATE_INCOMPATIBLE,
                    Some(base.package.clone()),
                    format!(
                        "Package {} signatures do not match previously installed version",
                        base.package
                    ),
                ));
            }
            if base.version_code < existing_version
                && (session.params.install_flags & INSTALL_ALLOW_DOWNGRADE) == 0
            {
                return Err((
                    INSTALL_FAILED_VERSION_DOWNGRADE,
                    Some(base.package.clone()),
                    format!(
                        "Version {} is older than installed version {}",
                        base.version_code, existing_version
                    ),
                ));
            }
        } else if session.params.required_installed_version_code != VERSION_CODE_HIGHEST {
            return Err((
                INSTALL_FAILED_WRONG_INSTALLED_VERSION,
                Some(base.package.clone()),
                format!(
                    "Package {} is not installed (required version {})",
                    base.package, session.params.required_installed_version_code
                ),
            ));
        }

        Ok(ValidatedPackageSet {
            base,
            splits,
            replacing,
        })
    }

    fn fail_session_flow(
        state: &Arc<Mutex<PackageInstallerState>>,
        session_id: i32,
        package_name: Option<&str>,
        legacy_code: i32,
        message: &str,
    ) -> Result<()> {
        let (receiver, preapproval, stage_dir) = {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get_mut(&session_id) else {
                return Ok(());
            };
            let preapproval = session.preapproval_requested && !session.committed;
            let receiver = if preapproval {
                session.preapproval_receiver
            } else {
                session.status_receiver
            };
            session.force_close_bridges();
            session.destroyed = true;
            session.session_failed = true;
            session.session_error_code = legacy_code;
            session.session_error_message = message.to_string();
            (receiver, preapproval, session.stage_dir.clone())
        };
        let _ = fs::remove_dir_all(&stage_dir);
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.send_install_status(
            receiver,
            session_id,
            package_name,
            legacy_code,
            message,
            preapproval,
        );
        guard.emit_callback(
            session_id,
            TX_CALLBACK_ON_SESSION_FINISHED,
            "onSessionFinished",
            CallbackPayload::Bool(false),
        );
        Ok(())
    }

    fn commit_session_flow(
        state: &Arc<Mutex<PackageInstallerState>>,
        session_id: i32,
        caller_uid: Option<u32>,
        status_receiver: Option<u64>,
        from_permissions_result: bool,
    ) -> Result<()> {
        let (snapshot, bridge_error, async_commit) = {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.sessions.get_mut(&session_id) else {
                return Err(ServiceError::android(
                    EX_ILLEGAL_STATE,
                    format!("Session {session_id} does not exist"),
                ));
            };
            if session.destroyed {
                return Err(ServiceError::android(
                    EX_ILLEGAL_STATE,
                    format!("Session {session_id} is destroyed"),
                ));
            }
            if let Some(uid) = caller_uid {
                Self::enforce_session_owner("commit", uid, session)?;
            }
            if !from_permissions_result {
                if session.committed {
                    return Err(ServiceError::android(
                        EX_SECURITY,
                        "Session is already committed",
                    ));
                }
                if session.has_open_bridges() || session.active_writes > 0 {
                    return Err(ServiceError::android(EX_SECURITY, "Files still open"));
                }
                session.sealed = true;
                session.committed = true;
                session.status_receiver = status_receiver;
                if session.open_handles > 0 {
                    session.open_handles -= 1;
                }
            }
            session.prune_closed_bridges();
            if let Some(err) = session.take_bridge_error() {
                let receiver = session.status_receiver;
                let pkg = session.resolved_app_package_name().map(str::to_string);
                session.force_close_bridges();
                session.destroyed = true;
                session.session_failed = true;
                session.session_error_code = INSTALL_FAILED_INSUFFICIENT_STORAGE;
                session.session_error_message = err.clone();
                let stage_dir = session.stage_dir.clone();
                (None, Some((receiver, pkg, err, stage_dir)), false)
            } else {
                let snapshot = session.commit_snapshot();
                let async_commit = guard.config.installer_app_package.is_some();
                if async_commit {
                    guard.active_commits += 1;
                }
                (Some(snapshot), None, async_commit)
            }
        };

        if let Some((receiver, pkg, err, stage_dir)) = bridge_error {
            let _ = fs::remove_dir_all(&stage_dir);
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.send_install_status(
                receiver,
                session_id,
                pkg.as_deref(),
                INSTALL_FAILED_INSUFFICIENT_STORAGE,
                &err,
                false,
            );
            guard.emit_callback(
                session_id,
                TX_CALLBACK_ON_SESSION_FINISHED,
                "onSessionFinished",
                CallbackPayload::Bool(false),
            );
            return Ok(());
        }
        let snapshot = snapshot.expect("commit snapshot after bridge check");

        if async_commit {
            let worker_state = Arc::clone(state);
            let worker_session = snapshot.session_id;
            let spawned = std::thread::Builder::new()
                .name("raydo-pkginstall".to_string())
                .spawn(move || {
                    let _guard = CommitGuard::new(Arc::clone(&worker_state));
                    if let Err(err) = Self::run_commit_flow(&worker_state, snapshot) {
                        let message = err.to_string();
                        let _ = Self::fail_session_flow(
                            &worker_state,
                            worker_session,
                            None,
                            INSTALL_FAILED_INTERNAL_ERROR,
                            &message,
                        );
                    }
                });
            if let Err(err) = spawned {
                let wake = {
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_commits = guard.active_commits.saturating_sub(1);
                    guard.delivery_wake.clone()
                };
                if let Some(wake) = wake {
                    wake.wake();
                }
                return Err(ServiceError::Internal(format!(
                    "commit worker spawn: {err}"
                )));
            }
            return Ok(());
        }
        Self::run_commit_flow(state, snapshot)
    }

    fn run_commit_flow(
        state: &Arc<Mutex<PackageInstallerState>>,
        snapshot: SessionCommitSnapshot,
    ) -> Result<()> {
        let session_id = snapshot.session_id;
        let pms = {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(&guard.pms)
        };
        let validated = match Self::validate_staged_apks(&pms, &snapshot) {
            Ok(validated) => validated,
            Err((legacy_code, package_name, msg)) => {
                let pkg = package_name.as_deref().or(snapshot
                    .app_package_name
                    .as_deref()
                    .or(snapshot.params.app_package_name.as_deref()));
                return Self::fail_session_flow(
                    state,
                    session_id,
                    pkg,
                    legacy_code,
                    &msg,
                );
            }
        };

        let preapproval = {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.sessions.get(&session_id).and_then(|session| {
                (session.preapproval_requested)
                    .then(|| session.preapproval_details.clone())
                    .flatten()
            })
        };
        if let Some(details) = preapproval {
            if details.package_name != validated.base.package {
                return Self::fail_session_flow(
                    state,
                    session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INTERNAL_ERROR,
                    &format!(
                        "PreapprovalDetails package {} inconsistent with {}",
                        details.package_name, validated.base.package
                    ),
                );
            }
            let existing_label =
                installed_package_app_label(&pms, &validated.base.package);
            let mut label_matched =
                existing_label.as_deref() == Some(details.label.as_str());
            if !label_matched {
                let base_apk = match Apk::open(&validated.base.path) {
                    Ok(apk) => apk,
                    Err(err) => {
                        return Self::fail_session_flow(
                            state,
                            session_id,
                            Some(&validated.base.package),
                            INSTALL_FAILED_INVALID_APK,
                            &format!(
                                "Failure to obtain package info from APK files: {err}"
                            ),
                        );
                    }
                };
                let base_manifest = match base_apk.manifest() {
                    Ok(manifest) => manifest,
                    Err(err) => {
                        return Self::fail_session_flow(
                            state,
                            session_id,
                            Some(&validated.base.package),
                            INSTALL_FAILED_INVALID_APK,
                            &format!(
                                "Failure to obtain package info from APK files: {err}"
                            ),
                        );
                    }
                };
                let label_ref = base_manifest.application.label_ref.unwrap_or(0);
                let fallback = base_manifest
                    .application
                    .label
                    .clone()
                    .unwrap_or_else(|| base_manifest.package.clone());
                let mut paths: Vec<&PathBuf> = vec![&validated.base.path];
                for split in &validated.splits {
                    paths.push(&split.path);
                }
                for path in paths.into_iter().rev() {
                    if path == &validated.base.path {
                        if apk_app_label(&base_apk, label_ref, &fallback, &details.locale)
                            == details.label
                        {
                            label_matched = true;
                            break;
                        }
                        continue;
                    }
                    let apk = match Apk::open(path) {
                        Ok(apk) => apk,
                        Err(err) => {
                            return Self::fail_session_flow(
                                state,
                                session_id,
                                Some(&validated.base.package),
                                INSTALL_FAILED_INVALID_APK,
                                &format!(
                                    "Failure to get resources from package archive {}: {err}",
                                    path.display()
                                ),
                            );
                        }
                    };
                    if apk_app_label(&apk, label_ref, &fallback, &details.locale)
                        == details.label
                    {
                        label_matched = true;
                        break;
                    }
                }
            }
            if !label_matched {
                return Self::fail_session_flow(
                    state,
                    session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INTERNAL_ERROR,
                    &format!(
                        "PreapprovalDetails label {} inconsistent with app label",
                        details.label
                    ),
                );
            }
        }

        let guest_staged_base = format!(
            "{}/{}",
            snapshot.guest_stage_dir.trim_end_matches('/'),
            validated
                .base
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("base.apk")
        );
        let needs_user_action = {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            {
                let Some(session) = guard.sessions.get_mut(&session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        format!("Session {session_id} does not exist"),
                    ));
                };
                session.app_package_name = Some(validated.base.package.clone());
                session.resolved_base_code_path = Some(guest_staged_base);
            }
            let Some(session) = guard.sessions.get(&session_id) else {
                return Ok(());
            };
            guard.should_require_user_action(
                session,
                &validated.base.package,
                validated.base.target_sdk,
            )
        };

        if needs_user_action {
            let installer_pkg = {
                let guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.config.installer_app_package.clone()
            };
            let Some(installer_pkg) = installer_pkg else {
                let stage_dir = {
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let stage_dir = guard
                        .sessions
                        .get_mut(&session_id)
                        .map(|session| {
                            session.force_close_bridges();
                            session.destroyed = true;
                            session.session_failed = true;
                            session.stage_dir.clone()
                        });
                    stage_dir
                };
                if let Some(stage_dir) = stage_dir {
                    let _ = fs::remove_dir_all(&stage_dir);
                }
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: PACKAGE_INSTALLER_SESSION_DESCRIPTOR.to_string(),
                    code: TX_SESSION_COMMIT,
                    method: "commit (user confirmation requires stock PackageInstaller app)"
                        .to_string(),
                });
            };
            let receiver = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = guard.sessions.get_mut(&session_id) else {
                    return Ok(());
                };
                session.pending_user_action_reason = REASON_CONFIRM_PACKAGE_CHANGE;
                session.status_receiver
            };
            let mut confirm = IntentFacts::action(ACTION_CONFIRM_INSTALL);
            confirm.package = Some(installer_pkg);
            confirm
                .extras
                .insert(EXTRA_SESSION_ID.to_string(), Extra::Int(session_id));
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.send_user_action_required(receiver, session_id, &confirm, false);
            return Ok(());
        }

        Self::install_validated_session_flow(state, snapshot, validated)
    }

    fn install_validated_session_flow(
        state: &Arc<Mutex<PackageInstallerState>>,
        snapshot: SessionCommitSnapshot,
        validated: ValidatedPackageSet,
    ) -> Result<()> {
        let (gen, installed_root, guest_installed_root, abi_policy, pms, atms) = {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let gen = guard.install_generation;
            guard.install_generation += 1;
            (
                gen,
                guard.config.installed_root.clone(),
                guard.config.guest_installed_root.clone(),
                guard.config.abi_policy.clone(),
                Arc::clone(&guard.pms),
                guard.atms.clone(),
            )
        };
        let (old_install_dir, prior_installer_package) = if validated.replacing {
            let guard = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .lookup(Some(&validated.base.package))
                .map(|record| {
                    let old_dir = record
                        .apk_path
                        .parent()
                        .map(|parent| parent.to_path_buf())
                        .filter(|dir| !dir.as_os_str().is_empty() && dir.starts_with(&installed_root));
                    (old_dir, record.installer_package.clone())
                })
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let dir_name = format!("{}-{gen}", validated.base.package);
        let install_dir = installed_root.join(&dir_name);
        let guest_dir = format!(
            "{}/{}",
            guest_installed_root.trim_end_matches('/'),
            dir_name
        );
        if let Err(err) = fs::create_dir_all(&install_dir) {
            return Self::fail_session_flow(
                state,
                snapshot.session_id,
                Some(&validated.base.package),
                INSTALL_FAILED_INSUFFICIENT_STORAGE,
                &format!("Cannot create install dir: {err}"),
            );
        }

        let base_dest = install_dir.join("base.apk");
        let guest_base = format!("{guest_dir}/base.apk");
        if let Err(err) = fs::copy(&validated.base.path, &base_dest) {
            let _ = fs::remove_dir_all(&install_dir);
            return Self::fail_session_flow(
                state,
                snapshot.session_id,
                Some(&validated.base.package),
                INSTALL_FAILED_INSUFFICIENT_STORAGE,
                &format!("Cannot copy base APK: {err}"),
            );
        }

        let mut split_pairs: Vec<(PathBuf, String)> = Vec::with_capacity(validated.splits.len());
        for split in &validated.splits {
            let split_name = split.split.as_deref().unwrap_or("split");
            let file_name = format!("split_{split_name}.apk");
            let dest = install_dir.join(&file_name);
            let guest_split = format!("{guest_dir}/{file_name}");
            if let Err(err) = fs::copy(&split.path, &dest) {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INSUFFICIENT_STORAGE,
                    &format!("Cannot copy split APK {split_name}: {err}"),
                );
            }
            split_pairs.push((dest, guest_split));
        }

        let base_open = match crate::apk_facts::open_shared(&base_dest) {
            Ok(apk) => apk,
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &format!("Cannot reopen copied base APK: {err}"),
                );
            }
        };
        let mut split_open: Vec<(PathBuf, Arc<Apk>, String)> =
            Vec::with_capacity(split_pairs.len());
        for (dest, guest) in &split_pairs {
            match crate::apk_facts::open_shared(dest) {
                Ok(apk) => split_open.push((dest.clone(), apk, guest.clone())),
                Err(err) => {
                    let _ = fs::remove_dir_all(&install_dir);
                    return Self::fail_session_flow(
                        state,
                        snapshot.session_id,
                        Some(&validated.base.package),
                        INSTALL_FAILED_INVALID_APK,
                        &format!("Cannot reopen copied split APK: {err}"),
                    );
                }
            }
        }
        let split_refs: Vec<(PathBuf, &Apk)> = split_open
            .iter()
            .map(|(path, apk, _)| (path.clone(), apk.as_ref()))
            .collect();

        let lib_root = install_dir.join("lib");
        let _ = fs::create_dir_all(&lib_root);
        let guest_lib_root = format!("{guest_dir}/lib");
        let layout = match crate::native_libs::install_package_with_policy(
            &base_open,
            &base_dest,
            &split_refs,
            &lib_root,
            &abi_policy,
        ) {
            Ok(crate::native_libs::NativeLibInstall::Installed { abi, .. }) => {
                let isa = crate::native_libs::instruction_set(&abi).to_string();
                let native_dir = if abi == raydo_apk::ARM64_ABI {
                    format!("{guest_lib_root}/{isa}")
                } else {
                    format!("{guest_lib_root}/{abi}")
                };
                crate::native_libs::NativeLibLayout {
                    primary_cpu_abi: Some(abi.clone()),
                    abi,
                    isa,
                    root_dir: guest_lib_root,
                    native_dir,
                }
            }
            Ok(_) => crate::native_libs::NativeLibLayout {
                abi: crate::native_libs::HOST_ABI.to_string(),
                primary_cpu_abi: None,
                isa: crate::native_libs::instruction_set(crate::native_libs::HOST_ABI).to_string(),
                root_dir: guest_lib_root.clone(),
                native_dir: format!("{guest_lib_root}/{}", crate::native_libs::HOST_ABI),
            },
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &format!("Unsupported native ABI: {err}"),
                );
            }
        };

        let base_manifest = match base_open.manifest() {
            Ok(manifest) => manifest,
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &format!("Cannot read copied base manifest: {err}"),
                );
            }
        };
        let base_dom = match base_open.manifest_dom() {
            Ok(dom) => dom,
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &format!("Cannot read copied base manifest dom: {err}"),
                );
            }
        };
        let base_resources = base_open.resources().ok().flatten();
        let mut prepared_splits = Vec::with_capacity(split_open.len());
        for (dest, apk, _) in &split_open {
            let manifest = match apk.manifest() {
                Ok(manifest) => manifest,
                Err(err) => {
                    let _ = fs::remove_dir_all(&install_dir);
                    return Self::fail_session_flow(
                        state,
                        snapshot.session_id,
                        Some(&validated.base.package),
                        INSTALL_FAILED_INVALID_APK,
                        &format!("Cannot read copied split manifest {}: {err}", dest.display()),
                    );
                }
            };
            let dom = match apk.manifest_dom() {
                Ok(dom) => dom,
                Err(err) => {
                    let _ = fs::remove_dir_all(&install_dir);
                    return Self::fail_session_flow(
                        state,
                        snapshot.session_id,
                        Some(&validated.base.package),
                        INSTALL_FAILED_INVALID_APK,
                        &format!(
                            "Cannot read copied split manifest dom {}: {err}",
                            dest.display()
                        ),
                    );
                }
            };
            prepared_splits.push((manifest, dom, apk.resources().ok().flatten()));
        }

        let record_split_refs: Vec<(PathBuf, &Apk, Option<String>)> = split_open
            .iter()
            .map(|(path, apk, guest)| (path.clone(), apk.as_ref(), Some(guest.clone())))
            .collect();
        let mut record = match crate::pms::InstalledPackage::from_opened_with_splits_policy(
            &base_dest,
            &base_open,
            &record_split_refs,
            crate::pms::FIXTURE_UID,
            &abi_policy,
        ) {
            Ok(record) => record,
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &err.to_string(),
                );
            }
        };
        record.set_guest_apk_path(&guest_base);
        record.set_guest_native_lib_dir(&layout.native_dir);
        record.set_guest_native_layout(&layout);

        let install_res: std::result::Result<(i32, BTreeSet<u32>), ServiceError> = {
            let mut guard = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.install_prepared_extra_package(
                record,
                &base_open,
                validated.replacing,
            ) {
                Ok(uid) => {
                    guard.set_install_source(
                        &validated.base.package,
                        snapshot.initiating_package_name.clone(),
                        snapshot.installer_package_name.clone(),
                        snapshot.params.package_source,
                        snapshot.params.force_queryable_override,
                    );
                    if (snapshot.params.install_flags & INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS) != 0
                    {
                        if let Some(rec) = guard.lookup(Some(&validated.base.package)) {
                            let req: Vec<String> =
                                rec.package.requested_permissions.clone();
                            let req_refs: Vec<&str> = req.iter().map(String::as_str).collect();
                            guard.grant_package_permissions(&validated.base.package, &req_refs);
                        }
                    }
                    let explicit_grants: Vec<String> = snapshot
                        .params
                        .permission_states
                        .iter()
                        .filter_map(|(perm, state)| (*state == 1).then_some(perm.clone()))
                        .collect();
                    if !explicit_grants.is_empty() {
                        let refs: Vec<&str> =
                            explicit_grants.iter().map(String::as_str).collect();
                        guard.grant_package_permissions(&validated.base.package, &refs);
                    }
                    let visible = guard.visible_uids_for_package(
                        &validated.base.package,
                        Some(snapshot.installer_uid),
                        snapshot.params.force_queryable_override,
                    );
                    Ok((uid, visible))
                }
                Err(err) => Err(err),
            }
        };

        let (uid, visible_uids) = match install_res {
            Ok(value) => value,
            Err(err) => {
                let _ = fs::remove_dir_all(&install_dir);
                return Self::fail_session_flow(
                    state,
                    snapshot.session_id,
                    Some(&validated.base.package),
                    INSTALL_FAILED_INVALID_APK,
                    &err.to_string(),
                );
            }
        };

        if let Some(atms) = atms.as_ref() {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if validated.replacing {
                guard.ams.manifests.remove_package(&validated.base.package);
            }
            guard.ams.manifests.add_manifest_dom(
                &base_manifest,
                &base_dom,
                base_resources.as_ref(),
                uid,
            );
            for (manifest, dom, resources) in &prepared_splits {
                guard
                    .ams
                    .manifests
                    .merge_split_manifest_dom(manifest, dom, resources.as_ref());
            }
        }

        let old_install_dir = match old_install_dir {
            Some(dir) => {
                let has_process = atms.as_ref().is_some_and(|atms| {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .processes
                        .iter()
                        .any(|process| process.package_name == validated.base.package)
                });
                if has_process {
                    Some(dir)
                } else {
                    let _ = fs::remove_dir_all(&dir);
                    None
                }
            }
            None => None,
        };
        let _ = fs::remove_dir_all(&snapshot.stage_dir);
        {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = guard.sessions.get_mut(&snapshot.session_id) {
                s.force_close_bridges();
                s.internal_progress = 1.0;
                s.client_progress = 1.0;
                s.reported_progress = 1.0;
                s.session_applied = true;
                s.session_ready = true;
                s.destroyed = true;
                s.resolved_base_code_path = Some(guest_base.clone());
            }
            guard
                .lifecycle_events
                .push_back(PackageLifecycleEvent::Installed {
                    package: validated.base.package.clone(),
                    uid,
                    base_apk: base_dest,
                    guest_base_apk: guest_base,
                    splits: split_pairs,
                    lib_root,
                    layout,
                    replacing: validated.replacing,
                    dont_kill_app: (snapshot.params.install_flags & INSTALL_DONT_KILL_APP) != 0,
                    old_install_dir: old_install_dir.clone(),
                });
            guard.emit_callback(
                snapshot.session_id,
                TX_CALLBACK_ON_SESSION_PROGRESS_CHANGED,
                "onSessionProgressChanged",
                CallbackPayload::Float(1.0),
            );
            let dont_kill_app = (snapshot.params.install_flags & INSTALL_DONT_KILL_APP) != 0;
            if validated.replacing {
                guard.send_removed_broadcasts(
                    &validated.base.package,
                    uid,
                    prior_installer_package.as_deref(),
                    None,
                    &visible_uids,
                    false,
                    dont_kill_app,
                    true,
                    false,
                );
            }
            let pkg_uri = format!("package:{}", validated.base.package);
            let mut added = IntentFacts::action(ACTION_PACKAGE_ADDED);
            added.data = Some(pkg_uri.clone());
            added.extras.insert(EXTRA_UID.to_string(), Extra::Int(uid));
            if validated.replacing {
                added
                    .extras
                    .insert(EXTRA_REPLACING.to_string(), Extra::Bool(true));
            }
            guard.broadcast_package_event(&added, &visible_uids);
            if let Some(installer) = snapshot.installer_package_name.as_deref() {
                guard.broadcast_package_event_targeted(&added, installer, None);
            }
            if let Some(required) = guard.config.installer_app_package.clone() {
                guard.broadcast_package_event_targeted(&added, &required, None);
            }
            if validated.replacing {
                let mut replaced = IntentFacts::action(ACTION_PACKAGE_REPLACED);
                replaced.data = Some(pkg_uri);
                replaced.extras.insert(EXTRA_UID.to_string(), Extra::Int(uid));
                replaced
                    .extras
                    .insert(EXTRA_REPLACING.to_string(), Extra::Bool(true));
                guard.broadcast_package_event(&replaced, &visible_uids);
                if let Some(installer) = snapshot.installer_package_name.as_deref() {
                    guard.broadcast_package_event_targeted(&replaced, installer, None);
                }
                let mut my_replaced = IntentFacts::action(ACTION_MY_PACKAGE_REPLACED);
                my_replaced.package = Some(validated.base.package.clone());
                guard.broadcast_package_event_targeted(
                    &my_replaced,
                    &validated.base.package,
                    Some(uid as u32),
                );
            }
            guard.send_install_status(
                snapshot.status_receiver,
                snapshot.session_id,
                Some(&validated.base.package),
                INSTALL_SUCCEEDED,
                "",
                false,
            );
            guard.emit_callback(
                snapshot.session_id,
                TX_CALLBACK_ON_SESSION_FINISHED,
                "onSessionFinished",
                CallbackPayload::Bool(true),
            );
        }
        Ok(())
    }

    fn perform_uninstall(
        &mut self,
        package_name: &str,
        version_code: i64,
        status_receiver: Option<u64>,
    ) {
        let lookup = {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pms.lookup(Some(package_name)).map(|rec| {
                let installer_package = rec.installer_package.clone();
                let installer_uid = installer_package
                    .as_deref()
                    .and_then(|package| pms.lookup(Some(package)))
                    .and_then(|record| u32::try_from(record.app.uid).ok());
                (
                    rec.app.uid,
                    pms.long_version_code(package_name).unwrap_or(0),
                    rec.package.package_name == pms.primary().package.package_name,
                    pms.visible_uids_for_package(package_name, None, rec.force_queryable),
                    installer_package,
                    installer_uid,
                )
            })
        };

        let Some((uid, existing_version, is_primary, visible_uids, installer_package, installer_uid)) =
            lookup
        else {
            self.send_delete_status(
                status_receiver,
                package_name,
                DELETE_FAILED_INTERNAL_ERROR,
                "Package not found",
            );
            return;
        };
        if is_primary {
            self.send_delete_status(
                status_receiver,
                package_name,
                DELETE_FAILED_INTERNAL_ERROR,
                "Cannot uninstall active primary package",
            );
            return;
        }
        if version_code != VERSION_CODE_HIGHEST && version_code != existing_version {
            self.send_delete_status(
                status_receiver,
                package_name,
                DELETE_FAILED_INTERNAL_ERROR,
                "Installed version code does not match",
            );
            return;
        }

        let removed = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_package(package_name);
        if !removed {
            self.send_delete_status(
                status_receiver,
                package_name,
                DELETE_FAILED_INTERNAL_ERROR,
                "Failed to remove package",
            );
            return;
        }
        if let Some(atms) = self.atms.as_ref() {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.force_stop_package(package_name);
            guard.ams.clear_package_stopped(package_name);
            guard.ams.manifests.remove_package(package_name);
        }
        if let Some(permissions) = self.permissions.as_ref() {
            permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove_package(package_name);
        }
        self.cleanup_uninstalled_package_files(package_name);

        self.lifecycle_events
            .push_back(PackageLifecycleEvent::Removed {
                package: package_name.to_string(),
                uid,
            });

        self.send_delete_status(status_receiver, package_name, DELETE_SUCCEEDED, "");

        self.send_removed_broadcasts(
            package_name,
            uid,
            installer_package.as_deref(),
            installer_uid,
            &visible_uids,
            true,
            false,
            false,
            true,
        );
    }

    fn abandon_session_inner(&mut self, caller_uid: u32, session_id: i32) -> Result<()> {
        let (stage_dir, already_destroyed) = {
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return Err(ServiceError::android(
                    EX_SECURITY,
                    format!("Session {session_id} does not exist"),
                ));
            };
            Self::enforce_session_owner("abandonSession", caller_uid, session)?;
            let was_destroyed = session.destroyed;
            session.force_close_bridges();
            session.destroyed = true;
            session.session_failed = true;
            (session.stage_dir.clone(), was_destroyed)
        };
        let _ = fs::remove_dir_all(&stage_dir);
        if !already_destroyed {
            self.emit_callback(
                session_id,
                TX_CALLBACK_ON_SESSION_FINISHED,
                "onSessionFinished",
                CallbackPayload::Bool(false),
            );
        }
        Ok(())
    }

    fn write_session_info(
        &self,
        parcel: &mut Parcel,
        caller_uid: u32,
        session: &InstallSessionRecord,
    ) -> Result<()> {
        let include_paths = self.can_read_session_paths(caller_uid, session);
        parcel.write_int32(session.session_id);
        parcel.write_int32(session.user_id);
        write_opt_str16(parcel, session.installer_package_name.as_deref())?;
        write_opt_str16(parcel, session.installer_attribution_tag.as_deref())?;
        let resolved_base_path = if include_paths {
            session.resolved_base_code_path.clone().or_else(|| {
                let name = session
                    .staged_files
                    .get("base.apk")
                    .map(|_| "base.apk")
                    .or_else(|| session.staged_files.keys().next().map(String::as_str))?;
                Some(format!(
                    "{}/{}",
                    session.guest_stage_dir.trim_end_matches('/'),
                    name
                ))
            })
        } else {
            None
        };
        write_opt_str16(parcel, resolved_base_path.as_deref())?;
        parcel.write_float(session.compute_progress());
        parcel.write_int32(i32::from(session.sealed));
        parcel.write_int32(i32::from(session.open_handles > 0));
        parcel.write_int32(session.params.mode);
        parcel.write_int32(session.params.install_reason);
        parcel.write_int32(session.params.install_scenario);
        parcel.write_int64(session.params.size_bytes);
        let preapproval = session.preapproval_details.as_ref();
        let app_package_name = preapproval
            .map(|details| details.package_name.as_str())
            .or_else(|| session.resolved_app_package_name());
        write_opt_str16(parcel, app_package_name)?;
        let app_icon = preapproval
            .map(|details| &details.icon)
            .filter(|icon| !matches!(icon, Parcelable::Null))
            .unwrap_or(&session.params.app_icon);
        write_named_parcelable_opt(parcel, app_icon)?;
        let app_label = preapproval
            .map(|details| details.label.as_str())
            .or(session.params.app_label.as_deref());
        write_opt_str16(parcel, app_label)?;
        parcel.write_int32(session.params.install_location);
        write_named_parcelable_opt(parcel, &session.params.originating_uri)?;
        parcel.write_int32(session.params.originating_uid);
        write_named_parcelable_opt(parcel, &session.params.referrer_uri)?;
        let granted_perms: Vec<String> = session
            .params
            .permission_states
            .iter()
            .filter_map(|(p, st)| (*st == 1).then_some(p.clone()))
            .collect();
        if granted_perms.is_empty() {
            parcel.write_int32(-1);
        } else {
            parcel.write_int32(granted_perms.len() as i32);
            for perm in &granted_perms {
                parcel.write_string16(perm)?;
            }
        }
        match session.params.whitelisted_restricted_permissions.as_ref() {
            None => parcel.write_int32(-1),
            Some(list) => {
                parcel.write_int32(list.len() as i32);
                for item in list {
                    parcel.write_string16(item)?;
                }
            }
        }
        parcel.write_int32(session.params.auto_revoke_permissions_mode);
        parcel.write_int32(session.params.install_flags);
        parcel.write_int32(i32::from(session.params.is_multi_package));
        parcel.write_int32(i32::from(session.params.is_staged));
        parcel.write_int32(i32::from(session.params.force_queryable_override));
        parcel.write_int32(INVALID_SESSION_ID);
        parcel.write_int32(0);
        parcel.write_int32(i32::from(session.session_applied));
        parcel.write_int32(i32::from(session.session_ready));
        parcel.write_int32(i32::from(session.session_failed));
        parcel.write_int32(session.session_error_code);
        write_opt_str16(
            parcel,
            (!session.session_error_message.is_empty())
                .then_some(session.session_error_message.as_str()),
        )?;
        parcel.write_int32(i32::from(session.committed));
        parcel.write_int32(i32::from(session.preapproval_requested));
        parcel.write_int32(session.params.rollback_data_policy);
        parcel.write_int64(session.created_millis);
        parcel.write_int32(session.params.require_user_action);
        parcel.write_int32(session.installer_uid as i32);
        parcel.write_int32(session.params.package_source);
        parcel.write_int32(i32::from(
            session.params.application_enabled_setting_persistent,
        ));
        parcel.write_int32(session.pending_user_action_reason);
        Ok(())
    }

    fn write_session_list(
        &self,
        parcel: &mut Parcel,
        caller_uid: u32,
        ids: &[i32],
    ) -> Result<()> {
        parcel.write_int32(1);
        parcel.write_int32(ids.len() as i32);
        if !ids.is_empty() {
            parcel.write_string16(SESSION_INFO_CLASS)?;
            for id in ids {
                if let Some(session) = self.sessions.get(id) {
                    parcel.write_int32(1);
                    self.write_session_info(parcel, caller_uid, session)?;
                }
            }
        }
        Ok(())
    }
}

impl Drop for PackageInstallerState {
    fn drop(&mut self) {
        for session in self.sessions.values_mut() {
            session.force_close_bridges();
        }
        let _ = fs::remove_dir_all(&self.config.stage_root);
        let _ = fs::remove_dir_all(&self.config.installed_root);
    }
}

#[derive(Clone, Copy)]
enum CallbackPayload {
    None,
    Bool(bool),
    Float(f32),
}

struct ValidatedApk {
    stage_name: String,
    path: PathBuf,
    package: String,
    split: Option<String>,
    version_code: i64,
    target_sdk: u32,
    signatures: Vec<Vec<u8>>,
}

struct ValidatedPackageSet {
    base: ValidatedApk,
    splits: Vec<ValidatedApk>,
    replacing: bool,
}

/// Service object serving `android.content.pm.IPackageInstaller`.
pub struct PackageInstallerService {
    state: Arc<Mutex<PackageInstallerState>>,
}

impl PackageInstallerService {
    /// Construct an `IPackageInstaller` service backed by shared state.
    #[must_use]
    pub fn with_state(state: Arc<Mutex<PackageInstallerState>>) -> Self {
        Self { state }
    }

    /// Construct a standalone `IPackageInstaller` service backed only by `pms`.
    #[must_use]
    pub fn new(pms: Arc<Mutex<PmsState>>) -> Self {
        let nodes = crate::host::Wiring::default().nodes;
        Self {
            state: Arc::new(Mutex::new(PackageInstallerState::new(
                pms, None, None, None, nodes, None,
            ))),
        }
    }

    /// Access the underlying shared state.
    #[must_use]
    pub fn state(&self) -> Arc<Mutex<PackageInstallerState>> {
        Arc::clone(&self.state)
    }
}

impl ServiceObject for PackageInstallerService {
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

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != PACKAGE_INSTALLER_DESCRIPTOR {
            return Ok(false);
        }
        let caller_uid = raydo_parcel::calling_uid();
        let caller_pid = raydo_parcel::calling_pid();
        let bad = |method: &'static str| {
            move |err: raydo_parcel::ParcelError| ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
                method: method.into(),
                detail: err.to_string(),
            }
        };

        match code {
            TX_CREATE_SESSION => {
                let present = data.read_int32().map_err(bad("createSession"))?;
                if present == 0 {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "createSession: params must not be null",
                    ));
                }
                let params = read_session_params(data)?;
                let installer_package_name =
                    data.read_string16().map_err(bad("createSession"))?;
                let attribution_tag = data.read_string16().map_err(bad("createSession"))?;
                let user_id = data.read_int32().map_err(bad("createSession"))?;
                PackageInstallerState::enforce_system_user("createSession", caller_uid, user_id)?;
                if params.mode != MODE_FULL_INSTALL && params.mode != MODE_INHERIT_EXISTING {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        format!("createSession: invalid mode {}", params.mode),
                    ));
                }
                if params.is_staged {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: PACKAGE_INSTALLER_DESCRIPTOR.to_string(),
                        code,
                        method: "createSession (staged sessions)".to_string(),
                    });
                }
                if params.is_multi_package {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: PACKAGE_INSTALLER_DESCRIPTOR.to_string(),
                        code,
                        method: "createSession (multi-package sessions)".to_string(),
                    });
                }

                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let initiating_pkg = if PackageInstallerState::is_privileged_uid(caller_uid) {
                    installer_package_name.clone()
                } else {
                    Some(state.check_package_belongs_to_uid(
                        "createSession",
                        caller_uid,
                        installer_package_name.as_deref(),
                    )?)
                };
                let effective_installer = if state.has_uid_permission(
                    caller_uid,
                    PERMISSION_INSTALL_PACKAGES,
                ) {
                    params
                        .installer_package_name
                        .clone()
                        .or_else(|| initiating_pkg.clone())
                } else {
                    initiating_pkg.clone()
                };
                if params.size_bytes > 0 && params.size_bytes as u64 > state.config.max_session_bytes
                {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        format!(
                            "createSession: sizeBytes {} exceeds cap {}",
                            params.size_bytes, state.config.max_session_bytes
                        ),
                    ));
                }

                let session_id = state.next_session_id;
                state.next_session_id = state.next_session_id.saturating_add(1);
                let stage_name = format!("vmdl{session_id}.tmp");
                let stage_dir = state.config.stage_root.join(&stage_name);
                fs::create_dir_all(&stage_dir).map_err(|e| {
                    ServiceError::Internal(format!(
                        "createSession: create stage dir {}: {e}",
                        stage_dir.display()
                    ))
                })?;
                let guest_stage_dir = format!(
                    "{}/{}",
                    state.config.guest_stage_root.trim_end_matches('/'),
                    stage_name
                );
                let app_pkg = params.app_package_name.clone();
                let record = InstallSessionRecord {
                    session_id,
                    user_id,
                    installer_uid: caller_uid,
                    installer_package_name: effective_installer,
                    initiating_package_name: initiating_pkg,
                    installer_attribution_tag: attribution_tag,
                    params,
                    stage_dir,
                    guest_stage_dir,
                    staged_files: BTreeMap::new(),
                    removed_splits: BTreeSet::new(),
                    bridges: Vec::new(),
                    active_writes: 0,
                    bytes_written: Arc::new(AtomicU64::new(0)),
                    open_handles: 0,
                    client_progress: 0.0,
                    internal_progress: 0.0,
                    reported_progress: 0.0,
                    sealed: false,
                    committed: false,
                    destroyed: false,
                    permissions_accepted: false,
                    pending_user_action_reason: REASON_UNSPECIFIED,
                    preapproval_requested: false,
                    preapproval_details: None,
                    preapproval_receiver: None,
                    status_receiver: None,
                    resolved_base_code_path: None,
                    app_package_name: app_pkg,
                    created_millis: now_millis(),
                    session_applied: false,
                    session_ready: false,
                    session_failed: false,
                    session_error_code: 0,
                    session_error_message: String::new(),
                };
                state.sessions.insert(session_id, record);
                state.emit_callback(
                    session_id,
                    TX_CALLBACK_ON_SESSION_CREATED,
                    "onSessionCreated",
                    CallbackPayload::None,
                );
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(session_id);
                Ok(true)
            }
            TX_UPDATE_SESSION_APP_ICON => {
                let session_id = data.read_int32().map_err(bad("updateSessionAppIcon"))?;
                let present = data.read_int32().map_err(bad("updateSessionAppIcon"))?;
                let icon = if present != 0 {
                    parcelable::read_payload(parcelable::BITMAP_CLASS, data)?
                } else {
                    Parcelable::Null
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                {
                    let Some(session) = state.sessions.get_mut(&session_id) else {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} does not exist"),
                        ));
                    };
                    if session.destroyed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} is destroyed"),
                        ));
                    }
                    PackageInstallerState::enforce_session_owner("updateSessionAppIcon", caller_uid, session)?;
                    session.params.app_icon = icon;
                }
                state.emit_callback(
                    session_id,
                    TX_CALLBACK_ON_SESSION_BADGING_CHANGED,
                    "onSessionBadgingChanged",
                    CallbackPayload::None,
                );
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_UPDATE_SESSION_APP_LABEL => {
                let session_id = data.read_int32().map_err(bad("updateSessionAppLabel"))?;
                let label = data.read_string16().map_err(bad("updateSessionAppLabel"))?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                {
                    let Some(session) = state.sessions.get_mut(&session_id) else {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} does not exist"),
                        ));
                    };
                    if session.destroyed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} is destroyed"),
                        ));
                    }
                    PackageInstallerState::enforce_session_owner("updateSessionAppLabel", caller_uid, session)?;
                    session.params.app_label = label;
                }
                state.emit_callback(
                    session_id,
                    TX_CALLBACK_ON_SESSION_BADGING_CHANGED,
                    "onSessionBadgingChanged",
                    CallbackPayload::None,
                );
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_ABANDON_SESSION => {
                let session_id = data.read_int32().map_err(bad("abandonSession"))?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.abandon_session_inner(caller_uid, session_id)?;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_OPEN_SESSION => {
                let session_id = data.read_int32().map_err(bad("openSession"))?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let became_active = {
                    let Some(session) = state.sessions.get_mut(&session_id) else {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} does not exist"),
                        ));
                    };
                    if session.destroyed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!("Session {session_id} is destroyed"),
                        ));
                    }
                    PackageInstallerState::enforce_session_owner("openSession", caller_uid, session)?;
                    let was_zero = session.open_handles == 0;
                    session.open_handles += 1;
                    was_zero
                };
                if became_active {
                    state.emit_callback(
                        session_id,
                        TX_CALLBACK_ON_SESSION_ACTIVE_CHANGED,
                        "onSessionActiveChanged",
                        CallbackPayload::Bool(true),
                    );
                }
                let shared = Arc::clone(&self.state);
                let session_binder = state.nodes.register(
                    PACKAGE_INSTALLER_SESSION_DESCRIPTOR,
                    Box::new(PackageInstallerSessionObject::new(shared, session_id)),
                );
                reply.reset();
                write_no_exception(reply);
                reply.write_strong_binder(session_binder);
                Ok(true)
            }
            TX_GET_SESSION_INFO => {
                let session_id = data.read_int32().map_err(bad("getSessionInfo"))?;
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                reply.reset();
                write_no_exception(reply);
                if let Some(session) = state
                    .sessions
                    .get(&session_id)
                    .filter(|s| state.can_view_session(caller_uid, s))
                {
                    reply.write_int32(1);
                    state.write_session_info(reply, caller_uid, session)?;
                } else {
                    reply.write_int32(0);
                }
                Ok(true)
            }
            TX_GET_ALL_SESSIONS => {
                let user_id = data.read_int32().map_err(bad("getAllSessions"))?;
                PackageInstallerState::enforce_system_user("getAllSessions", caller_uid, user_id)?;
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ids: Vec<i32> = state
                    .sessions
                    .values()
                    .filter(|s| s.user_id == user_id && state.can_view_session(caller_uid, s))
                    .map(|s| s.session_id)
                    .collect();
                reply.reset();
                write_no_exception(reply);
                state.write_session_list(reply, caller_uid, &ids)?;
                Ok(true)
            }
            TX_GET_MY_SESSIONS => {
                let package = data.read_string16().map_err(bad("getMySessions"))?;
                let user_id = data.read_int32().map_err(bad("getMySessions"))?;
                PackageInstallerState::enforce_system_user("getMySessions", caller_uid, user_id)?;
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let pkg = state.check_package_belongs_to_uid(
                    "getMySessions",
                    caller_uid,
                    package.as_deref(),
                )?;
                let ids: Vec<i32> = state
                    .sessions
                    .values()
                    .filter(|s| {
                        !s.destroyed
                            && s.user_id == user_id
                            && s.installer_package_name.as_deref() == Some(pkg.as_str())
                    })
                    .map(|s| s.session_id)
                    .collect();
                reply.reset();
                write_no_exception(reply);
                state.write_session_list(reply, caller_uid, &ids)?;
                Ok(true)
            }
            TX_REGISTER_CALLBACK => {
                let callback = data.read_strong_binder().map_err(bad("registerCallback"))?;
                let user_id = data.read_int32().map_err(bad("registerCallback"))?;
                let Some(binder) = callback.filter(|id| !id.is_null()) else {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "registerCallback: callback must not be null",
                    ));
                };
                PackageInstallerState::enforce_system_user(
                    "registerCallback",
                    caller_uid,
                    user_id,
                )?;
                let key = InstallerCallbackKey {
                    uid: caller_uid,
                    pid: caller_pid,
                    binder: binder.0,
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state
                    .callbacks
                    .keys()
                    .any(|existing| existing.binder == binder.0 && existing != &key)
                {
                    return Err(ServiceError::android(
                        EX_SECURITY,
                        "registerCallback: callback binder belongs to a different caller",
                    ));
                }
                if state.callbacks.insert(key, user_id).is_none() {
                    state.retained.push(binder);
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_UNREGISTER_CALLBACK => {
                let callback = data
                    .read_strong_binder()
                    .map_err(bad("unregisterCallback"))?;
                let Some(binder) = callback.filter(|id| !id.is_null()) else {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "unregisterCallback: callback must not be null",
                    ));
                };
                let key = InstallerCallbackKey {
                    uid: caller_uid,
                    pid: caller_pid,
                    binder: binder.0,
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.callbacks.remove(&key).is_some() {
                    state.released.push(binder);
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_UNINSTALL => {
                let vp_present = data.read_int32().map_err(bad("uninstall"))?;
                if vp_present == 0 {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "uninstall: versionedPackage must not be null",
                    ));
                }
                let target_pkg = data
                    .read_string8()
                    .map_err(bad("uninstall"))?
                    .unwrap_or_default();
                let target_version = data.read_int64().map_err(bad("uninstall"))?;
                let caller_pkg = data.read_string16().map_err(bad("uninstall"))?;
                let flags = data.read_int32().map_err(bad("uninstall"))?;
                let status_present = data.read_int32().map_err(bad("uninstall"))?;
                let status_receiver = if status_present != 0 {
                    data.read_strong_binder()
                        .map_err(bad("uninstall"))?
                        .filter(|id| !id.is_null())
                        .map(|id| id.0)
                } else {
                    None
                };
                let user_id = data.read_int32().map_err(bad("uninstall"))?;
                PackageInstallerState::enforce_system_user("uninstall", caller_uid, user_id)?;
                if target_pkg.is_empty() {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "uninstall: package name must not be empty",
                    ));
                }

                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !PackageInstallerState::is_privileged_uid(caller_uid) {
                    let _ = state.check_package_belongs_to_uid(
                        "uninstall",
                        caller_uid,
                        caller_pkg.as_deref(),
                    )?;
                }

                if state.has_uid_permission(caller_uid, PERMISSION_DELETE_PACKAGES) {
                    state.perform_uninstall(&target_pkg, target_version, status_receiver);
                } else {
                    let target_sdk = {
                        let pms = state
                            .pms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        caller_pkg
                            .as_deref()
                            .and_then(|p| pms.lookup(Some(p)))
                            .map(|r| r.app.target_sdk)
                            .unwrap_or(34)
                    };
                    if target_sdk >= 28
                        && !state.has_uid_permission(caller_uid, PERMISSION_REQUEST_DELETE_PACKAGES)
                    {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!(
                                "uninstall: uid {caller_uid} lacks {PERMISSION_REQUEST_DELETE_PACKAGES}"
                            ),
                        ));
                    }
                    let Some(installer_pkg) = state.config.installer_app_package.clone() else {
                        return Err(ServiceError::UnsupportedAndroidApi {
                            interface: PACKAGE_INSTALLER_DESCRIPTOR.to_string(),
                            code,
                            method: "uninstall (user confirmation requires stock PackageInstaller app)"
                                .to_string(),
                        });
                    };
                    let observer = state.nodes.register(
                        PACKAGE_DELETE_OBSERVER2_DESCRIPTOR,
                        Box::new(PackageDeleteObserverObject {
                            state: Arc::clone(&self.state),
                            target_package: target_pkg.clone(),
                            status_receiver,
                            done: false,
                        }),
                    );
                    let mut confirm = IntentFacts::action(ACTION_UNINSTALL_PACKAGE);
                    confirm.data = Some(format!("package:{target_pkg}"));
                    confirm.package = Some(installer_pkg);
                    confirm.extras.insert(
                        EXTRA_CALLBACK.to_string(),
                        Extra::Parcelable(Parcelable::ordered(
                            UNINSTALL_CALLBACK_CLASS,
                            vec![Value::Binder(Some(observer))],
                        )),
                    );
                    if flags != 0 {
                        confirm
                            .extras
                            .insert(EXTRA_DELETE_FLAGS.to_string(), Extra::Int(flags));
                    }
                    let mut fill_in = IntentFacts::default();
                    fill_in.extras.insert(
                        EXTRA_PACKAGE_NAME.to_string(),
                        Extra::String(target_pkg),
                    );
                    fill_in.extras.insert(
                        EXTRA_STATUS.to_string(),
                        Extra::Int(STATUS_PENDING_USER_ACTION),
                    );
                    fill_in.extras.insert(
                        EXTRA_INTENT.to_string(),
                        Extra::Parcelable(confirm.to_parcelable()),
                    );
                    state.fire_intent_sender(status_receiver, fill_in);
                }

                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SET_PERMISSIONS_RESULT => {
                let session_id = data.read_int32().map_err(bad("setPermissionsResult"))?;
                let accepted = data.read_int32().map_err(bad("setPermissionsResult"))? != 0;
                let (exists, preapproval_phase, preapproval_receiver, pkg) = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !state.has_uid_permission(caller_uid, PERMISSION_INSTALL_PACKAGES) {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            format!(
                                "setPermissionsResult: uid {caller_uid} lacks {PERMISSION_INSTALL_PACKAGES}"
                            ),
                        ));
                    }
                    match state
                        .sessions
                        .get_mut(&session_id)
                        .filter(|s| !s.destroyed)
                    {
                        Some(session) => {
                            if accepted {
                                session.permissions_accepted = true;
                                session.pending_user_action_reason = REASON_UNSPECIFIED;
                            }
                            let preapproval_phase = session.preapproval_requested && !session.committed;
                            let pkg = session
                                .preapproval_details
                                .as_ref()
                                .map(|details| details.package_name.clone())
                                .or_else(|| session.resolved_app_package_name().map(str::to_string));
                            (
                                true,
                                preapproval_phase,
                                session.preapproval_receiver,
                                pkg,
                            )
                        }
                        None => (false, false, None, None),
                    }
                };
                if exists {
                    if preapproval_phase {
                        if accepted {
                            let state = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            state.send_install_status(
                                preapproval_receiver,
                                session_id,
                                pkg.as_deref(),
                                INSTALL_SUCCEEDED,
                                "",
                                true,
                            );
                        } else {
                            PackageInstallerState::fail_session_flow(
                                &self.state,
                                session_id,
                                pkg.as_deref(),
                                INSTALL_FAILED_ABORTED,
                                "User rejected permissions",
                            )?;
                        }
                    } else if accepted {
                        PackageInstallerState::commit_session_flow(
                            &self.state,
                            session_id,
                            None,
                            None,
                            true,
                        )?;
                    } else {
                        PackageInstallerState::fail_session_flow(
                            &self.state,
                            session_id,
                            pkg.as_deref(),
                            INSTALL_FAILED_ABORTED,
                            "User rejected permissions",
                        )?;
                    }
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_deliveries()
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.retained)
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.released)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refs: Vec<BinderId> = state
            .callbacks
            .keys()
            .map(|key| BinderId(key.binder))
            .collect();
        state.callbacks.clear();
        state.retained.clear();
        state.released.clear();
        refs
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        if pid <= 0 {
            return Vec::new();
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut released = Vec::new();
        state.callbacks.retain(|key, _| {
            if key.pid == pid {
                released.push(BinderId(key.binder));
                false
            } else {
                true
            }
        });
        released
    }
}

struct PackageInstallerSessionObject {
    state: Arc<Mutex<PackageInstallerState>>,
    session_id: i32,
    closed: bool,
}

impl PackageInstallerSessionObject {
    fn new(state: Arc<Mutex<PackageInstallerState>>, session_id: i32) -> Self {
        Self {
            state,
            session_id,
            closed: false,
        }
    }
}

impl ServiceObject for PackageInstallerSessionObject {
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

    fn finished(&self) -> bool {
        self.closed
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != PACKAGE_INSTALLER_SESSION_DESCRIPTOR {
            return Ok(false);
        }
        let caller_uid = raydo_parcel::calling_uid();
        let bad = |method: &'static str| {
            move |err: raydo_parcel::ParcelError| ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_SESSION_DESCRIPTOR.into(),
                method: method.into(),
                detail: err.to_string(),
            }
        };

        match code {
            TX_SESSION_SET_CLIENT_PROGRESS | TX_SESSION_ADD_CLIENT_PROGRESS => {
                let value = data.read_float().map_err(bad("setClientProgress"))?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let maybe_progress = {
                    let Some(session) = state.sessions.get_mut(&self.session_id) else {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session does not exist",
                        ));
                    };
                    if session.destroyed {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session is destroyed",
                        ));
                    }
                    PackageInstallerState::enforce_session_owner(
                        "setClientProgress",
                        caller_uid,
                        session,
                    )?;
                    if code == TX_SESSION_SET_CLIENT_PROGRESS {
                        session.client_progress = value.clamp(0.0, 1.0);
                    } else {
                        session.client_progress = (session.client_progress + value).clamp(0.0, 1.0);
                    }
                    let next = session.compute_progress();
                    if (next - session.reported_progress).abs() >= 0.01 {
                        session.reported_progress = next;
                        Some(next)
                    } else {
                        None
                    }
                };
                if let Some(p) = maybe_progress {
                    state.emit_callback(
                        self.session_id,
                        TX_CALLBACK_ON_SESSION_PROGRESS_CHANGED,
                        "onSessionProgressChanged",
                        CallbackPayload::Float(p),
                    );
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_GET_NAMES => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = state.sessions.get(&self.session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session does not exist",
                    ));
                };
                if session.destroyed {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session is destroyed",
                    ));
                }
                PackageInstallerState::enforce_session_owner("getNames", caller_uid, session)?;
                let names: Vec<&str> = session.staged_files.keys().map(String::as_str).collect();
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(names.len() as i32);
                for name in names {
                    reply.write_string16(name)?;
                }
                Ok(true)
            }
            TX_SESSION_OPEN_WRITE => {
                let name = data
                    .read_string16()
                    .map_err(bad("openWrite"))?
                    .unwrap_or_default();
                let offset_bytes = data.read_int64().map_err(bad("openWrite"))?;
                let length_bytes = data.read_int64().map_err(bad("openWrite"))?;
                validate_stage_name("openWrite", &name)?;
                if offset_bytes < 0 || length_bytes < -1 {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "openWrite: negative offset or invalid length",
                    ));
                }
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let max_bytes = state.config.max_session_bytes;
                let (file, bytes_counter) = {
                    let Some(session) = state.sessions.get_mut(&self.session_id) else {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session does not exist",
                        ));
                    };
                    if session.destroyed || session.sealed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            "Session is already sealed or destroyed",
                        ));
                    }
                    PackageInstallerState::enforce_session_owner("openWrite", caller_uid, session)?;
                    if offset_bytes as u64 > max_bytes
                        || (length_bytes > 0
                            && (offset_bytes as u64)
                                .saturating_add(length_bytes as u64)
                                > max_bytes)
                    {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_ARGUMENT,
                            format!(
                                "openWrite: offset {offset_bytes} and length {length_bytes} exceed cap {max_bytes}"
                            ),
                        ));
                    }
                    let path = session.stage_dir.join(&name);
                    let mut opts = OpenOptions::new();
                    opts.create(true).write(true);
                    if offset_bytes == 0 {
                        opts.truncate(true);
                    }
                    let mut file = opts.open(&path).map_err(|e| {
                        ServiceError::Internal(format!("openWrite {}: {e}", path.display()))
                    })?;
                    if offset_bytes > 0 {
                        file.seek(SeekFrom::Start(offset_bytes as u64)).map_err(|e| {
                            ServiceError::Internal(format!("openWrite seek: {e}"))
                        })?;
                    }
                    session.staged_files.insert(name.clone(), path);
                    session.removed_splits.remove(&name);
                    (file, Arc::clone(&session.bytes_written))
                };

                let (server_sock, client_sock) = UnixStream::pair().map_err(|e| {
                    ServiceError::Internal(format!("openWrite socketpair: {e}"))
                })?;
                let shutdown_handle = server_sock.try_clone().ok();
                let closed_flag = Arc::new(AtomicBool::new(false));
                let error_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
                spawn_file_bridge(
                    server_sock,
                    file,
                    bytes_counter,
                    max_bytes,
                    Arc::clone(&closed_flag),
                    Arc::clone(&error_slot),
                )?;

                if let Some(session) = state.sessions.get_mut(&self.session_id) {
                    session.bridges.push(ActiveBridge {
                        server_shutdown: shutdown_handle,
                        closed: closed_flag,
                        error: error_slot,
                    });
                }

                reply.reset();
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_int32(0);
                reply
                    .write_dup_file_descriptor(client_sock.as_fd())
                    .map_err(|e| {
                        ServiceError::Internal(format!("openWrite write_dup_fd: {e}"))
                    })?;
                Ok(true)
            }
            TX_SESSION_OPEN_READ => {
                let name = data
                    .read_string16()
                    .map_err(bad("openRead"))?
                    .unwrap_or_default();
                validate_stage_name("openRead", &name)?;
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = state.sessions.get(&self.session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session does not exist",
                    ));
                };
                if session.destroyed {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session is destroyed",
                    ));
                }
                PackageInstallerState::enforce_session_owner("openRead", caller_uid, session)?;
                let Some(path) = session.staged_files.get(&name) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        format!("openRead: file {name} does not exist"),
                    ));
                };
                let file = File::open(path).map_err(|e| {
                    ServiceError::android(EX_ILLEGAL_ARGUMENT, format!("openRead {name}: {e}"))
                })?;
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_int32(0);
                reply
                    .write_dup_file_descriptor(file.as_fd())
                    .map_err(|e| ServiceError::Internal(format!("openRead write_dup_fd: {e}")))?;
                Ok(true)
            }
            TX_SESSION_WRITE => {
                let name = data
                    .read_string16()
                    .map_err(bad("write"))?
                    .unwrap_or_default();
                let offset_bytes = data.read_int64().map_err(bad("write"))?;
                let length_bytes = data.read_int64().map_err(bad("write"))?;
                let pfd_present = data.read_int32().map_err(bad("write"))?;
                if pfd_present == 0 {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "write: ParcelFileDescriptor must not be null",
                    ));
                }
                let has_comm = data.read_int32().map_err(bad("write"))?;
                let raw_fd = data
                    .read_file_descriptor()
                    .map_err(bad("write"))?
                    .ok_or_else(|| {
                        ServiceError::android(EX_ILLEGAL_ARGUMENT, "write: missing file descriptor")
                    })?;
                if has_comm != 0 {
                    let _ = data.read_file_descriptor();
                }
                let owned_fd = data
                    .borrowed_file_descriptor(raw_fd)
                    .ok_or_else(|| {
                        ServiceError::android(EX_ILLEGAL_ARGUMENT, "write: invalid file descriptor")
                    })?
                    .try_clone_to_owned()
                    .map_err(|e| ServiceError::Internal(format!("write dup fd: {e}")))?;
                let mut src = File::from(owned_fd);

                validate_stage_name("write", &name)?;
                if offset_bytes < 0 || length_bytes < -1 {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "write: negative offset or invalid length",
                    ));
                }

                let (path, mut dst, bytes_written, max_bytes) = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let max_bytes = state.config.max_session_bytes;
                    let Some(session) = state.sessions.get_mut(&self.session_id) else {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session does not exist",
                        ));
                    };
                    PackageInstallerState::enforce_session_owner("write", caller_uid, session)?;
                    if session.destroyed || session.sealed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            "Session is already sealed or destroyed",
                        ));
                    }
                    if !matches!(caller_uid, SHELL_UID | ROOT_UID | SYSTEM_UID) {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            "Reverse mode only supported from shell or system",
                        ));
                    }
                    if offset_bytes as u64 > max_bytes
                        || (length_bytes >= 0
                            && (offset_bytes as u64)
                                .saturating_add(length_bytes as u64)
                                > max_bytes)
                    {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_ARGUMENT,
                            format!(
                                "write: offset {offset_bytes} and length {length_bytes} exceed cap {max_bytes}"
                            ),
                        ));
                    }
                    let path = session.stage_dir.join(&name);
                    let mut opts = OpenOptions::new();
                    opts.create(true).write(true);
                    if offset_bytes == 0 {
                        opts.truncate(true);
                    }
                    let mut dst = opts.open(&path).map_err(|e| {
                        ServiceError::Internal(format!("write open {}: {e}", path.display()))
                    })?;
                    if offset_bytes > 0 {
                        dst.seek(SeekFrom::Start(offset_bytes as u64))
                            .map_err(|e| ServiceError::Internal(format!("write seek: {e}")))?;
                    }
                    session.staged_files.insert(name.clone(), path.clone());
                    session.removed_splits.remove(&name);
                    session.active_writes += 1;
                    (path, dst, Arc::clone(&session.bytes_written), max_bytes)
                };

                let copy_result = (|| -> Result<()> {
                    let mut remaining = if length_bytes >= 0 {
                        Some(length_bytes as u64)
                    } else {
                        None
                    };
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        let to_read = match remaining {
                            Some(0) => break,
                            Some(rem) => (rem as usize).min(buf.len()),
                            None => buf.len(),
                        };
                        let n = src.read(&mut buf[..to_read]).map_err(|e| {
                            ServiceError::Internal(format!("write read source: {e}"))
                        })?;
                        if n == 0 {
                            break;
                        }
                        if bytes_written
                            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                                current
                                    .checked_add(n as u64)
                                    .filter(|total| *total <= max_bytes)
                            })
                            .is_err()
                        {
                            return Err(ServiceError::android(
                                EX_ILLEGAL_ARGUMENT,
                                format!("write: session exceeded cap of {max_bytes} bytes"),
                            ));
                        }
                        dst.write_all(&buf[..n])
                            .map_err(|e| ServiceError::Internal(format!("write dst: {e}")))?;
                        if let Some(rem) = remaining.as_mut() {
                            *rem -= n as u64;
                        }
                    }
                    let _ = dst.sync_data();
                    Ok(())
                })();

                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let destroyed = match state.sessions.get_mut(&self.session_id) {
                    Some(session) => {
                        session.active_writes = session.active_writes.saturating_sub(1);
                        session.destroyed
                    }
                    None => true,
                };
                if copy_result.is_err() || destroyed {
                    if let Some(session) = state.sessions.get_mut(&self.session_id) {
                        if session.staged_files.get(&name) == Some(&path) {
                            session.staged_files.remove(&name);
                        }
                    }
                    let _ = fs::remove_file(&path);
                    if let Err(err) = copy_result {
                        return Err(err);
                    }
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session is destroyed",
                    ));
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_REMOVE_SPLIT => {
                let split_name = data
                    .read_string16()
                    .map_err(bad("removeSplit"))?
                    .unwrap_or_default();
                validate_stage_name("removeSplit", &split_name)?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = state.sessions.get_mut(&self.session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session does not exist",
                    ));
                };
                if session.destroyed || session.sealed {
                    return Err(ServiceError::android(
                        EX_SECURITY,
                        "Session is already sealed or destroyed",
                    ));
                }
                PackageInstallerState::enforce_session_owner("removeSplit", caller_uid, session)?;
                if let Some(removed_path) = session.staged_files.remove(&split_name) {
                    let _ = fs::remove_file(removed_path);
                }
                session.removed_splits.insert(split_name);
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_CLOSE => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let became_inactive = if let Some(session) = state.sessions.get_mut(&self.session_id)
                {
                    PackageInstallerState::enforce_session_owner("close", caller_uid, session)?;
                    if session.open_handles > 0 {
                        session.open_handles -= 1;
                    }
                    session.open_handles == 0 && !session.destroyed
                } else {
                    false
                };
                if became_inactive {
                    state.emit_callback(
                        self.session_id,
                        TX_CALLBACK_ON_SESSION_ACTIVE_CHANGED,
                        "onSessionActiveChanged",
                        CallbackPayload::Bool(false),
                    );
                }
                self.closed = true;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_COMMIT => {
                let sender_present = data.read_int32().map_err(bad("commit"))?;
                let status_receiver = if sender_present != 0 {
                    data.read_strong_binder()
                        .map_err(bad("commit"))?
                        .filter(|id| !id.is_null())
                        .map(|id| id.0)
                } else {
                    None
                };
                let _for_transfer = data.read_int32().map_err(bad("commit"))? != 0;
                if status_receiver.is_none() {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "commit: statusReceiver must not be null",
                    ));
                }
                PackageInstallerState::commit_session_flow(
                    &self.state,
                    self.session_id,
                    Some(caller_uid),
                    status_receiver,
                    false,
                )?;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_ABANDON => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.abandon_session_inner(caller_uid, self.session_id)?;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_SEAL => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = state.sessions.get_mut(&self.session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session does not exist",
                    ));
                };
                if session.destroyed {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session is destroyed",
                    ));
                }
                PackageInstallerState::enforce_session_owner("seal", caller_uid, session)?;
                if session.has_open_bridges() || session.active_writes > 0 {
                    return Err(ServiceError::android(EX_SECURITY, "Files still open"));
                }
                session.sealed = true;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_FETCH_PACKAGE_NAMES => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(session) = state.sessions.get(&self.session_id) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_STATE,
                        "Session does not exist",
                    ));
                };
                PackageInstallerState::enforce_session_owner(
                    "fetchPackageNames",
                    caller_uid,
                    session,
                )?;
                let pkg = session.resolved_app_package_name().map(str::to_string);
                reply.reset();
                write_no_exception(reply);
                match pkg {
                    Some(p) => {
                        reply.write_int32(1);
                        reply.write_string16(&p)?;
                    }
                    None => reply.write_int32(0),
                }
                Ok(true)
            }
            TX_SESSION_IS_MULTI_PACKAGE => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let is_multi = match state.sessions.get(&self.session_id) {
                    Some(session) => {
                        PackageInstallerState::enforce_session_owner(
                            "isMultiPackage",
                            caller_uid,
                            session,
                        )?;
                        session.params.is_multi_package
                    }
                    None => false,
                };
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::from(is_multi));
                Ok(true)
            }
            TX_SESSION_GET_CHILD_SESSION_IDS => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(session) = state.sessions.get(&self.session_id) {
                    PackageInstallerState::enforce_session_owner(
                        "getChildSessionIds",
                        caller_uid,
                        session,
                    )?;
                }
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            TX_SESSION_GET_PARENT_SESSION_ID => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(session) = state.sessions.get(&self.session_id) {
                    PackageInstallerState::enforce_session_owner(
                        "getParentSessionId",
                        caller_uid,
                        session,
                    )?;
                }
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(INVALID_SESSION_ID);
                Ok(true)
            }
            TX_SESSION_IS_STAGED => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let is_staged = match state.sessions.get(&self.session_id) {
                    Some(session) => {
                        PackageInstallerState::enforce_session_owner(
                            "isStaged",
                            caller_uid,
                            session,
                        )?;
                        session.params.is_staged
                    }
                    None => false,
                };
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::from(is_staged));
                Ok(true)
            }
            TX_SESSION_GET_INSTALL_FLAGS => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let flags = match state.sessions.get(&self.session_id) {
                    Some(session) => {
                        PackageInstallerState::enforce_session_owner(
                            "getInstallFlags",
                            caller_uid,
                            session,
                        )?;
                        session.params.install_flags
                    }
                    None => 0,
                };
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(flags);
                Ok(true)
            }
            TX_SESSION_REQUEST_USER_PREAPPROVAL => {
                let details_present = data.read_int32().map_err(bad("requestUserPreapproval"))?;
                if details_present == 0 {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "requestUserPreapproval: details must not be null",
                    ));
                }
                let icon_flag = data.read_byte().map_err(bad("requestUserPreapproval"))?;
                let icon = if icon_flag & 0x1 != 0 {
                    parcelable::read_bitmap(data)?
                } else {
                    Parcelable::Null
                };
                let label = parcelable::read_char_sequence(data)?
                    .ok_or_else(|| {
                        ServiceError::android(
                            EX_ILLEGAL_ARGUMENT,
                            "requestUserPreapproval: app label must not be empty",
                        )
                    })?;
                if label.is_empty() {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "requestUserPreapproval: app label must not be empty",
                    ));
                }
                let locale = data
                    .read_string8()
                    .map_err(bad("requestUserPreapproval"))?
                    .unwrap_or_default();
                if locale.is_empty() {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "requestUserPreapproval: locale must not be empty",
                    ));
                }
                let package_name = data
                    .read_string8()
                    .map_err(bad("requestUserPreapproval"))?
                    .unwrap_or_default();
                if package_name.is_empty() {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "requestUserPreapproval: package name must not be empty",
                    ));
                }
                let receiver_present = data.read_int32().map_err(bad("requestUserPreapproval"))?;
                let receiver = if receiver_present != 0 {
                    data.read_strong_binder()
                        .map_err(bad("requestUserPreapproval"))?
                        .filter(|id| !id.is_null())
                        .map(|id| id.0)
                } else {
                    None
                };
                let Some(receiver) = receiver else {
                    return Err(ServiceError::android(
                        EX_NULL_POINTER,
                        "requestUserPreapproval: statusReceiver must not be null",
                    ));
                };
                let details = PreapprovalDetailsData {
                    icon,
                    label,
                    locale,
                    package_name,
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                {
                    let Some(session) = state.sessions.get_mut(&self.session_id) else {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            format!("Session {} does not exist", self.session_id),
                        ));
                    };
                    if session.destroyed {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session is destroyed",
                        ));
                    }
                    PackageInstallerState::enforce_session_owner(
                        "requestUserPreapproval",
                        caller_uid,
                        session,
                    )?;
                    if session.params.is_multi_package {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "requestUserPreapproval on a multi-package session is not supported",
                        ));
                    }
                    if session.committed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            "Session is already committed",
                        ));
                    }
                    if session.sealed {
                        return Err(ServiceError::android(
                            EX_SECURITY,
                            "Session is already sealed",
                        ));
                    }
                    if session.preapproval_requested {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Session has already requested user preapproval",
                        ));
                    }
                    session.preapproval_details = Some(details.clone());
                    session.preapproval_receiver = Some(receiver);
                }
                let needs_user_action = {
                    let Some(session) = state.sessions.get(&self.session_id) else {
                        return Ok(true);
                    };
                    state.should_require_user_action(session, &details.package_name, 34)
                };
                if needs_user_action {
                    let installer_pkg = state.config.installer_app_package.clone();
                    if let Some(installer_pkg) = installer_pkg {
                        if let Some(session) = state.sessions.get_mut(&self.session_id) {
                            session.preapproval_requested = true;
                            session.pending_user_action_reason = REASON_CONFIRM_PACKAGE_CHANGE;
                        }
                        let mut confirm = IntentFacts::action(ACTION_CONFIRM_PRE_APPROVAL);
                        confirm.package = Some(installer_pkg);
                        confirm
                            .extras
                            .insert(EXTRA_SESSION_ID.to_string(), Extra::Int(self.session_id));
                        state.send_user_action_required(
                            Some(receiver),
                            self.session_id,
                            &confirm,
                            true,
                        );
                    } else {
                        state.send_install_status(
                            Some(receiver),
                            self.session_id,
                            Some(&details.package_name),
                            INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE,
                            "Request user pre-approval is currently not available.",
                            true,
                        );
                    }
                } else {
                    if let Some(session) = state.sessions.get_mut(&self.session_id) {
                        session.preapproval_requested = true;
                    }
                    state.send_install_status(
                        Some(receiver),
                        self.session_id,
                        Some(&details.package_name),
                        INSTALL_SUCCEEDED,
                        "",
                        true,
                    );
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_SESSION_IS_APP_ENABLED_PERSISTENT => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let persistent = match state.sessions.get(&self.session_id) {
                    Some(session) => {
                        PackageInstallerState::enforce_session_owner(
                            "isApplicationEnabledSettingPersistent",
                            caller_uid,
                            session,
                        )?;
                        session.params.application_enabled_setting_persistent
                    }
                    None => false,
                };
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::from(persistent));
                Ok(true)
            }
            TX_SESSION_IS_REQUEST_UPDATE_OWNERSHIP => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(session) = state.sessions.get(&self.session_id) {
                    PackageInstallerState::enforce_session_owner(
                        "isRequestUpdateOwnership",
                        caller_uid,
                        session,
                    )?;
                }
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_deliveries()
    }
}

struct PackageDeleteObserverObject {
    state: Arc<Mutex<PackageInstallerState>>,
    target_package: String,
    status_receiver: Option<u64>,
    done: bool,
}

impl ServiceObject for PackageDeleteObserverObject {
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

    fn finished(&self) -> bool {
        self.done
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != PACKAGE_DELETE_OBSERVER2_DESCRIPTOR {
            return Ok(false);
        }
        let bad = |method: &'static str| {
            move |err: raydo_parcel::ParcelError| ServiceError::BadRequest {
                interface: PACKAGE_DELETE_OBSERVER2_DESCRIPTOR.into(),
                method: method.into(),
                detail: err.to_string(),
            }
        };
        match code {
            TX_DELETE_OBSERVER_ON_USER_ACTION_REQUIRED => {
                let present = data.read_int32().map_err(bad("onUserActionRequired"))?;
                if present != 0 {
                    let intent_parcelable =
                        parcelable::read_payload("android.content.Intent", data)?;
                    let mut fill_in = IntentFacts::default();
                    fill_in.extras.insert(
                        EXTRA_PACKAGE_NAME.to_string(),
                        Extra::String(self.target_package.clone()),
                    );
                    fill_in.extras.insert(
                        EXTRA_STATUS.to_string(),
                        Extra::Int(STATUS_PENDING_USER_ACTION),
                    );
                    fill_in.extras.insert(
                        EXTRA_INTENT.to_string(),
                        Extra::Parcelable(intent_parcelable),
                    );
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.fire_intent_sender(self.status_receiver, fill_in);
                }
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            TX_DELETE_OBSERVER_ON_PACKAGE_DELETED => {
                let pkg = data
                    .read_string16()
                    .map_err(bad("onPackageDeleted"))?
                    .unwrap_or_else(|| self.target_package.clone());
                let return_code = data.read_int32().map_err(bad("onPackageDeleted"))?;
                let msg = data
                    .read_string16()
                    .map_err(bad("onPackageDeleted"))?
                    .unwrap_or_default();
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.send_delete_status(self.status_receiver, &pkg, return_code, &msg);
                self.done = true;
                reply.reset();
                write_no_exception(reply);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_deliveries()
    }
}

fn spawn_file_bridge(
    mut sock: UnixStream,
    mut file: File,
    bytes_written: Arc<AtomicU64>,
    max_bytes: u64,
    closed: Arc<AtomicBool>,
    error_slot: Arc<Mutex<Option<String>>>,
) -> Result<()> {
    std::thread::Builder::new()
        .name("raydo-filebridge".to_string())
        .spawn(move || {
            let mut header = [0u8; 8];
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if sock.read_exact(&mut header).is_err() {
                    break;
                }
                let cmd = i32::from_be_bytes([header[0], header[1], header[2], header[3]]);
                let arg = i32::from_be_bytes([header[4], header[5], header[6], header[7]]);
                match cmd {
                    FILE_BRIDGE_CMD_WRITE => {
                        if arg < 0 {
                            *error_slot
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                Some("FileBridge negative write length".to_string());
                            break;
                        }
                        let mut remaining = arg as usize;
                        if bytes_written
                            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                                current
                                    .checked_add(remaining as u64)
                                    .filter(|total| *total <= max_bytes)
                            })
                            .is_err()
                        {
                            *error_slot
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
                                format!("Session write exceeded cap of {max_bytes} bytes"),
                            );
                            break;
                        }
                        let mut failed = false;
                        while remaining > 0 {
                            let chunk = remaining.min(buf.len());
                            if let Err(e) = sock.read_exact(&mut buf[..chunk]) {
                                *error_slot
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                    Some(format!("FileBridge read error: {e}"));
                                failed = true;
                                break;
                            }
                            if let Err(e) = file.write_all(&buf[..chunk]) {
                                *error_slot
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                    Some(format!("FileBridge write error: {e}"));
                                failed = true;
                                break;
                            }
                            remaining -= chunk;
                        }
                        if failed {
                            break;
                        }
                    }
                    FILE_BRIDGE_CMD_FSYNC => {
                        if let Err(e) = file.sync_data() {
                            *error_slot
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                Some(format!("FileBridge fsync error: {e}"));
                            break;
                        }
                        if sock.write_all(&header).is_err() {
                            break;
                        }
                    }
                    FILE_BRIDGE_CMD_CLOSE => {
                        let _ = file.sync_all();
                        closed.store(true, Ordering::Release);
                        let _ = sock.write_all(&header);
                        break;
                    }
                    _ => break,
                }
            }
            closed.store(true, Ordering::Release);
        })
        .map_err(|e| ServiceError::Internal(format!("spawn FileBridge thread: {e}")))?;
    Ok(())
}

fn validate_stage_name(method: &str, name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.encode_utf16().count() > 255
    {
        return Err(ServiceError::android(
            EX_ILLEGAL_ARGUMENT,
            format!("{method}: invalid file name '{name}'"),
        ));
    }
    Ok(())
}

fn certificates_equal(a: &[Vec<u8>], b: &[Vec<u8>]) -> bool {
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    let set_a: BTreeSet<&[u8]> = a.iter().map(Vec::as_slice).collect();
    let set_b: BTreeSet<&[u8]> = b.iter().map(Vec::as_slice).collect();
    set_a == set_b
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sdk_compat_error(
    package: &str,
    min_sdk: Option<u32>,
    target_sdk: Option<u32>,
) -> Option<(i32, String, String)> {
    if let Some(min_sdk) = min_sdk.filter(|min| *min > 34) {
        return Some((
            INSTALL_FAILED_OLDER_SDK,
            package.to_string(),
            format!("Requires newer sdk version #{min_sdk} (current version is #34)"),
        ));
    }
    let target = target_sdk.or(min_sdk).unwrap_or(1);
    if target < 23 {
        return Some((
            INSTALL_FAILED_DEPRECATED_SDK_VERSION,
            package.to_string(),
            format!("App package must target at least SDK version 23, but found {target}"),
        ));
    }
    None
}

fn install_status_to_public(status: i32) -> i32 {
    match status {
        INSTALL_SUCCEEDED => STATUS_SUCCESS,
        INSTALL_FAILED_INSUFFICIENT_STORAGE => STATUS_FAILURE_STORAGE,
        INSTALL_FAILED_UPDATE_INCOMPATIBLE => STATUS_FAILURE_CONFLICT,
        INSTALL_FAILED_OLDER_SDK | INSTALL_FAILED_DEPRECATED_SDK_VERSION => {
            STATUS_FAILURE_INCOMPATIBLE
        }
        INSTALL_FAILED_ABORTED => STATUS_FAILURE_ABORTED,
        INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE => STATUS_FAILURE_BLOCKED,
        INSTALL_FAILED_INVALID_APK
        | INSTALL_FAILED_VERSION_DOWNGRADE
        | INSTALL_PARSE_FAILED_NOT_APK
        | INSTALL_PARSE_FAILED_NO_CERTIFICATES
        | INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES
        | INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME
        | INSTALL_FAILED_WRONG_INSTALLED_VERSION => STATUS_FAILURE_INVALID,
        _ => STATUS_FAILURE,
    }
}

fn format_install_status_message(status: i32, detail: &str) -> String {
    let code = match status {
        INSTALL_SUCCEEDED => "INSTALL_SUCCEEDED",
        INSTALL_FAILED_INVALID_APK => "INSTALL_FAILED_INVALID_APK",
        INSTALL_FAILED_INSUFFICIENT_STORAGE => "INSTALL_FAILED_INSUFFICIENT_STORAGE",
        INSTALL_FAILED_UPDATE_INCOMPATIBLE => "INSTALL_FAILED_UPDATE_INCOMPATIBLE",
        INSTALL_FAILED_VERSION_DOWNGRADE => "INSTALL_FAILED_VERSION_DOWNGRADE",
        INSTALL_FAILED_OLDER_SDK => "INSTALL_FAILED_OLDER_SDK",
        INSTALL_FAILED_DEPRECATED_SDK_VERSION => "INSTALL_FAILED_DEPRECATED_SDK_VERSION",
        INSTALL_PARSE_FAILED_NOT_APK => "INSTALL_PARSE_FAILED_NOT_APK",
        INSTALL_PARSE_FAILED_NO_CERTIFICATES => "INSTALL_PARSE_FAILED_NO_CERTIFICATES",
        INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES => {
            "INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES"
        }
        INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME => "INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME",
        INSTALL_FAILED_ABORTED => "INSTALL_FAILED_ABORTED",
        INSTALL_FAILED_WRONG_INSTALLED_VERSION => "INSTALL_FAILED_WRONG_INSTALLED_VERSION",
        INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE => "INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE",
        INSTALL_FAILED_INTERNAL_ERROR => "INSTALL_FAILED_INTERNAL_ERROR",
        _ => "INSTALL_FAILED_INTERNAL_ERROR",
    };
    if detail.is_empty() || detail == code {
        code.to_string()
    } else {
        format!("{code}: {detail}")
    }
}

fn delete_status_to_public(status: i32) -> i32 {
    match status {
        DELETE_SUCCEEDED => STATUS_SUCCESS,
        DELETE_FAILED_ABORTED => STATUS_FAILURE_ABORTED,
        -4..=-2 => STATUS_FAILURE_BLOCKED,
        _ => STATUS_FAILURE,
    }
}

fn format_delete_status_message(status: i32, detail: &str) -> String {
    let code = match status {
        DELETE_SUCCEEDED => "DELETE_SUCCEEDED",
        DELETE_FAILED_ABORTED => "DELETE_FAILED_ABORTED",
        _ => "DELETE_FAILED_INTERNAL_ERROR",
    };
    if detail.is_empty() || detail == code {
        code.to_string()
    } else {
        format!("{code}: {detail}")
    }
}

fn write_opt_str16(parcel: &mut Parcel, value: Option<&str>) -> Result<()> {
    match value {
        Some(s) => parcel.write_string16(s)?,
        None => parcel.write_int32(-1),
    }
    Ok(())
}

fn read_named_parcelable_opt(parcel: &mut Parcel) -> Result<Parcelable> {
    let class = parcel.read_string16()?;
    let Some(class) = class else {
        return Ok(Parcelable::Null);
    };
    if class == "android.content.pm.DataLoaderParamsParcel" {
        let start = parcel.data_position();
        let size = parcel.read_int32()? as usize;
        if size < 4 {
            return Err(ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
                method: "createSession".into(),
                detail: "invalid DataLoaderParamsParcel size".into(),
            });
        }
        let target = start.saturating_add(size);
        if target > parcel.data_size() {
            return Err(ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
                method: "createSession".into(),
                detail: "truncated DataLoaderParamsParcel".into(),
            });
        }
        parcel.set_data_position(target);
        return Ok(Parcelable::Null);
    }
    parcelable::read_payload(&class, parcel)
}

fn write_named_parcelable_opt(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    match value {
        Parcelable::Null => {
            parcel.write_int32(-1);
            Ok(())
        }
        Parcelable::Ordered { class, .. } => {
            parcel.write_string16(class)?;
            parcelable::write_payload(parcel, value)
        }
        Parcelable::Opaque { body, .. } => {
            parcel.write_raw_bytes(body);
            Ok(())
        }
        Parcelable::Fd(_) => {
            parcel.write_int32(-1);
            Ok(())
        }
    }
}

fn read_permission_states_map(parcel: &mut Parcel) -> Result<BTreeMap<String, i32>> {
    let mut out = BTreeMap::new();
    let count = parcel.read_int32()?;
    if count <= 0 {
        return Ok(out);
    }
    for _ in 0..count {
        let key_tag = parcel.read_int32()?;
        let key = if key_tag == 0 {
            parcel.read_string16()?
        } else if key_tag == -1 {
            None
        } else {
            return Err(ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
                method: "createSession".into(),
                detail: format!("unexpected permissionStates key tag {key_tag}"),
            });
        };
        let val_tag = parcel.read_int32()?;
        let val = if val_tag == 1 {
            parcel.read_int32()?
        } else if val_tag == -1 {
            0
        } else {
            return Err(ServiceError::BadRequest {
                interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
                method: "createSession".into(),
                detail: format!("unexpected permissionStates value tag {val_tag}"),
            });
        };
        if let Some(k) = key {
            out.insert(k, val);
        }
    }
    Ok(out)
}

fn read_string_list_opt(parcel: &mut Parcel) -> Result<Option<Vec<String>>> {
    let count = parcel.read_int32()?;
    if count < 0 {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        if let Some(s) = parcel.read_string16()? {
            out.push(s);
        }
    }
    Ok(Some(out))
}

fn read_session_params(parcel: &mut Parcel) -> Result<SessionParamsData> {
    let bad = |err: raydo_parcel::ParcelError| ServiceError::BadRequest {
        interface: PACKAGE_INSTALLER_DESCRIPTOR.into(),
        method: "createSession".into(),
        detail: err.to_string(),
    };
    let mode = parcel.read_int32().map_err(bad)?;
    let install_flags = parcel.read_int32().map_err(bad)?;
    let install_location = parcel.read_int32().map_err(bad)?;
    let install_reason = parcel.read_int32().map_err(bad)?;
    let install_scenario = parcel.read_int32().map_err(bad)?;
    let size_bytes = parcel.read_int64().map_err(bad)?;
    let app_package_name = parcel.read_string16().map_err(bad)?;
    let app_icon = read_named_parcelable_opt(parcel)?;
    let app_label = parcel.read_string16().map_err(bad)?;
    let originating_uri = read_named_parcelable_opt(parcel)?;
    let originating_uid = parcel.read_int32().map_err(bad)?;
    let referrer_uri = read_named_parcelable_opt(parcel)?;
    let abi_override = parcel.read_string16().map_err(bad)?;
    let volume_uuid = parcel.read_string16().map_err(bad)?;
    let permission_states = read_permission_states_map(parcel)?;
    let whitelisted_restricted_permissions = read_string_list_opt(parcel)?;
    let auto_revoke_permissions_mode = parcel.read_int32().map_err(bad)?;
    let installer_package_name = parcel.read_string16().map_err(bad)?;
    let is_multi_package = parcel.read_int32().map_err(bad)? != 0;
    let is_staged = parcel.read_int32().map_err(bad)? != 0;
    let force_queryable_override = parcel.read_int32().map_err(bad)? != 0;
    let required_installed_version_code = parcel.read_int64().map_err(bad)?;
    let _data_loader_params = read_named_parcelable_opt(parcel)?;
    let rollback_data_policy = parcel.read_int32().map_err(bad)?;
    let require_user_action = parcel.read_int32().map_err(bad)?;
    let package_source = parcel.read_int32().map_err(bad)?;
    let application_enabled_setting_persistent = parcel.read_int32().map_err(bad)? != 0;

    Ok(SessionParamsData {
        mode,
        install_flags,
        install_location,
        install_reason,
        install_scenario,
        size_bytes,
        app_package_name,
        app_icon,
        app_label,
        originating_uri,
        originating_uid,
        referrer_uri,
        _abi_override: abi_override,
        _volume_uuid: volume_uuid,
        permission_states,
        whitelisted_restricted_permissions,
        auto_revoke_permissions_mode,
        installer_package_name,
        is_multi_package,
        is_staged,
        force_queryable_override,
        required_installed_version_code,
        rollback_data_policy,
        require_user_action,
        package_source,
        application_enabled_setting_persistent,
    })
}

#[cfg(test)]
mod sdk_compat_tests {
    use super::*;

    #[test]
    fn sdk_limits_and_status_mapping_match_android() {
        let (code, package, message) =
            sdk_compat_error("com.example.app", Some(35), Some(34)).expect("min sdk 35");
        assert_eq!(code, INSTALL_FAILED_OLDER_SDK);
        assert_eq!(package, "com.example.app");
        assert!(message.contains("#35"));
        let (code, _, message) =
            sdk_compat_error("com.example.app", Some(22), None).expect("target sdk 22");
        assert_eq!(code, INSTALL_FAILED_DEPRECATED_SDK_VERSION);
        assert!(message.contains("at least SDK version 23"));
        assert!(sdk_compat_error("com.example.app", Some(23), Some(23)).is_none());
        assert!(sdk_compat_error("com.example.app", None, None).is_some());
        assert_eq!(
            install_status_to_public(INSTALL_FAILED_OLDER_SDK),
            STATUS_FAILURE_INCOMPATIBLE
        );
        assert_eq!(
            install_status_to_public(INSTALL_FAILED_DEPRECATED_SDK_VERSION),
            STATUS_FAILURE_INCOMPATIBLE
        );
        assert_eq!(
            format_install_status_message(INSTALL_FAILED_OLDER_SDK, ""),
            "INSTALL_FAILED_OLDER_SDK"
        );
        assert_eq!(
            format_install_status_message(INSTALL_FAILED_DEPRECATED_SDK_VERSION, ""),
            "INSTALL_FAILED_DEPRECATED_SDK_VERSION"
        );
    }
}

//! Services every Android process is guaranteed to resolve, and which a real
//! offline single-user device answers without asking anyone: storage, shortcuts,
//! power and accounts.
//!
//! These exist because an app dereferences `getSystemService(...)` without a
//! null check (Android never returns null for a published service). The ACOS
//! answer is the device's real state, not a fabricated success:
//!
//! * **storage** — one primary emulated volume at `/storage/emulated/0`, mounted,
//!   with no UUID, exactly what `StorageManagerService` builds for user 0 on an
//!   emulated device (`StorageVolume.Builder(...).setStorageUuid(null)`).
//! * **shortcuts** — no dynamic shortcuts exist yet, the per-activity limit is
//!   the platform's 5 for a normal app, and the mutators are accepted (the
//!   service stores them; nothing is rendered because ACOS has no launcher).
//! * **jobs / alarms** — moved to `job_scheduler.rs` / `alarm_manager.rs`.
//! * **power** — interactive, not in power save, no device-idle, wake locks are
//!   recorded and acquired as no-ops (the host never suspends).
//! * **accounts** — one user, no accounts installed, so every query is empty.
//!   Adding an account is reported unsupported (it would mutate device state).
//!
//! Everything else is a structured [`ServiceError::UnsupportedAndroidApi`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use acos_aidl::MethodInfo;

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceObject};
use crate::value::{Parcelable, Value};

/// Process-global registry of provisioned package storage views.
///
/// The ART launcher provisions `<session>/<pkg>` and registers the host view
/// root mounted at the guest's `/storage/emulated/0`. The storage service uses
/// this map to advertise `mounted` only for a provisioned package and to map
/// `mkdirs`/`fixupAppDir` onto the host tree without exposing another package.
static STORAGE_VIEWS: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();

fn storage_views() -> &'static Mutex<HashMap<String, PathBuf>> {
    STORAGE_VIEWS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record the host directory mounted as the package's `/storage/emulated/0`.
pub fn register_storage_view(package: &str, view_root: &Path) {
    let mut views = storage_views()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    views.insert(package.to_string(), view_root.to_path_buf());
}

/// Remove a package's storage registration (used by tests and session reset).
pub fn unregister_storage_view(package: &str) {
    let mut views = storage_views()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    views.remove(package);
}

/// The host view root for `package`, only when it is still a real directory.
#[must_use]
pub fn storage_view_for(package: &str) -> Option<PathBuf> {
    let path = {
        let views = storage_views()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        views.get(package)?.clone()
    };
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => Some(path),
        _ => None,
    }
}

/// Whether `package` has a provisioned private storage view on this host.
#[must_use]
pub fn is_storage_view_provisioned(package: &str) -> bool {
    storage_view_for(package).is_some()
}

/// `ShortcutManager`'s platform cap for a normal application
/// (`ShortcutService.getMaxShortcutCountPerActivity`).
pub const MAX_SHORTCUTS_PER_ACTIVITY: i32 = 5;

fn unsupported(interface: &str, method: &MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

fn str_arg(args: &[Value], i: usize) -> Option<String> {
    args.get(i).and_then(Value::as_str).map(str::to_string)
}

fn int_arg(args: &[Value], i: usize) -> i32 {
    args.get(i).and_then(Value::as_int).unwrap_or(0)
}

fn empty_typed_array(class: &str) -> Value {
    let _ = class;
    Value::List(Some(Vec::new()))
}

fn typed_null() -> Value {
    Value::TypedObject(Parcelable::Null)
}

// ---------------------------------------------------------------------------
// IStorageManager ("mount")
// ---------------------------------------------------------------------------

/// The one emulated volume user 0 sees on an offline single-user device.
///
/// Built from the image's `StorageVolume(Parcel)` field order (the codec in
/// `parcelable.rs`): id, path, internal path, description, five flags, max file
/// size, owner `UserHandle`, nullable UUID, fsUuid, state. The UUID is `null`
/// because an emulated volume has none (`StorageManagerService` passes null for
/// `sPrimaryStorageUuid` on emulated devices); the fs label is absent.
fn emulated_volume(state: &str) -> Value {
    Value::Parcelable(Parcelable::ordered(
        "android.os.storage.StorageVolume",
        vec![
            Value::Str8(Some("emulated;0".into())),
            Value::Str8(Some("/storage/emulated/0".into())),
            Value::Str8(Some("/storage/emulated/0".into())),
            Value::Str8(Some("Internal shared storage".into())),
            Value::Int(1), // primary
            Value::Int(0), // removable
            Value::Int(1), // emulated
            Value::Int(0), // externallyManaged
            Value::Int(0), // allowMassStorage
            Value::Long(0),
            Value::NamedParcelable(Parcelable::ordered(
                "android.os.UserHandle",
                vec![Value::Int(0)],
            )),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
            Value::Str8(None), // fsUuid
            Value::Str8(Some(state.into())),
        ],
    ))
}

/// The one emulated volume in its mounted state (the historic public helper).
#[must_use]
pub fn primary_emulated_volume() -> Value {
    emulated_volume("mounted")
}

fn storage_error(message: impl Into<String>) -> ServiceError {
    ServiceError::android(crate::exception::EX_SECURITY, message)
}

fn valid_storage_package(package: &str) -> bool {
    !package.is_empty()
        && package.len() <= 255
        && !package.starts_with('.')
        && package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Parse a guest path below `/storage/emulated/0/Android/data/<pkg>/` into the
/// package name and the relative components beginning at `files` or `cache`.
fn parse_app_storage_path(raw: &str) -> std::result::Result<(String, Vec<String>), String> {
    if raw.contains('\0') {
        return Err(format!("Invalid app storage path: {raw}"));
    }
    let Some(rest) = raw.strip_prefix("/storage/emulated/0/") else {
        return Err(format!(
            "Invalid app storage path: {raw} is outside /storage/emulated/0"
        ));
    };
    let trimmed = rest.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(format!("Invalid app storage path: {raw}"));
    }
    let mut parts = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("Invalid app storage path: {raw}"));
        }
        parts.push(part);
    }
    if parts.len() < 4 || parts[0] != "Android" || parts[1] != "data" {
        return Err(format!("Invalid app storage path: {raw}"));
    }
    let package = parts[2];
    if !valid_storage_package(package) {
        return Err(format!("Invalid app storage path: {raw}"));
    }
    if !matches!(parts[3], "files" | "cache") {
        return Err(format!(
            "Invalid app storage path: {raw} is not under files or cache"
        ));
    }
    Ok((
        package.to_string(),
        parts[3..].iter().map(|p| (*p).to_string()).collect(),
    ))
}

fn ensure_real_dir(path: &Path, create: bool) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is not a real directory", path.display()),
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
        }
        Err(error) => Err(error),
    }
}

/// Walk `<view_root>/Android/data/<package>/<rel...>` without following
/// symlinks; create missing directories only when `create` is true.
fn host_app_dir(
    view_root: &Path,
    package: &str,
    rel: &[String],
    create: bool,
) -> Result<PathBuf> {
    ensure_real_dir(view_root, false)
        .map_err(|error| storage_error(format!("storage view is invalid: {error}")))?;
    let mut current = view_root.to_path_buf();
    for component in ["Android", "data", package]
        .into_iter()
        .map(str::to_string)
        .chain(rel.iter().cloned())
    {
        current.push(&component);
        ensure_real_dir(&current, create).map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                storage_error(format!(
                    "refusing app storage path through {}: {error}",
                    current.display()
                ))
            } else {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    format!("cannot prepare {}: {error}", current.display()),
                )
            }
        })?;
    }
    Ok(current)
}

/// `IStorageManager` handler.
#[derive(Debug, Default)]
pub struct StorageService;

impl StorageService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for StorageService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.os.storage.IStorageManager" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            // `StorageManager.getVolumeList` is called on almost every app
            // start. A real device returns exactly one primary emulated volume
            // for user 0; `getPrimaryStorageVolume()[0]` would NPE on an empty
            // array, so the array is never empty here.
            "getVolumeList" => {
                let _ = (int_arg(args, 0), int_arg(args, 2));
                let mounted = str_arg(args, 1)
                    .as_deref()
                    .is_some_and(is_storage_view_provisioned);
                vec![Value::List(Some(vec![emulated_volume(if mounted {
                    "mounted"
                } else {
                    "unmounted"
                })]))]
            }
            "getPrimaryStorageUuid" => vec![Value::Str(Some("primary_physical".into()))],
            "getDisks" | "getVolumes" | "getVolumeRecords" => {
                vec![empty_typed_array("android.os.storage.VolumeInfo")]
            }
            "lastMaintenance" => vec![Value::Long(0)],
            "isObbMounted" => vec![Value::Bool(false)],
            "getMountedObbPath" => vec![Value::Str(None)],
            "mkdirs" => {
                let Some(calling) = str_arg(args, 0) else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 0 (callingPkg) must be a string".into(),
                    });
                };
                let Some(path) = str_arg(args, 1) else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 1 (path) must be a string".into(),
                    });
                };
                let (package, rel) = parse_app_storage_path(&path).map_err(storage_error)?;
                if package != calling {
                    return Err(storage_error(format!(
                        "Invalid mkdirs path: {path} does not contain calling package {calling}"
                    )));
                }
                let view = storage_view_for(&calling).ok_or_else(|| {
                    storage_error(format!(
                        "storage view for package {calling} is not provisioned"
                    ))
                })?;
                host_app_dir(&view, &package, &rel, true)?;
                Vec::new()
            }
            "fixupAppDir" => {
                let Some(path) = str_arg(args, 0) else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 0 (path) must be a string".into(),
                    });
                };
                let (package, rel) = parse_app_storage_path(&path).map_err(storage_error)?;
                let view = storage_view_for(&package).ok_or_else(|| {
                    storage_error(format!(
                        "storage view for package {package} is not provisioned"
                    ))
                })?;
                let host = host_app_dir(&view, &package, &rel, false)?;
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o700))
                    .map_err(|error| {
                        ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("cannot fix permissions on {}: {error}", host.display()),
                        )
                    })?;
                Vec::new()
            }
            "registerListener" | "unregisterListener" => Vec::new(),
            // Privileged device mutations: report honestly instead of a
            // fabricated success.
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IThermalService ("thermalservice")
// ---------------------------------------------------------------------------

/// `IThermalService` handler: a cool device. `PowerManager`'s constructor
/// fetches this binder, so a null here fails resolution of `PowerManager`
/// itself (`com.fsck.k9`'s Koin graph).
#[derive(Debug, Default)]
pub struct ThermalService;

impl ThermalService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for ThermalService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.os.IThermalService" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            // `PowerManager.THERMAL_STATUS_NONE`.
            "getCurrentThermalStatus" => vec![Value::Int(0)],
            "getThermalHeadroom" => vec![Value::Float(1.0)],
            "getCurrentTemperatures" | "getCurrentTemperaturesWithType" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "getCurrentCoolingDevices" | "getCurrentCoolingDevicesWithType" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "registerThermalEventListener"
            | "registerThermalEventListenerWithType"
            | "unregisterThermalEventListener"
            | "registerThermalStatusListener"
            | "unregisterThermalStatusListener" => vec![Value::Bool(true)],
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IShortcutService ("shortcut")
// ---------------------------------------------------------------------------

/// `IShortcutService` state: the dynamic shortcuts an app published this
/// session. ACOS has no launcher, so nothing is rendered; the service still
/// keeps the platform's rate/limit answers honest.
#[derive(Debug, Default)]
pub struct ShortcutState {
    /// `(package, shortcut id)` pairs the app set.
    pub shortcuts: Vec<(String, String)>,
    /// `(package, shortcut id)` pairs representing immutable manifest shortcuts.
    pub immutable_shortcuts: Vec<(String, String)>,
}

fn remove_shortcuts(state: &mut ShortcutState, package: &str, ids: &[String]) {
    state
        .shortcuts
        .retain(|(pkg, id)| pkg != package || !ids.iter().any(|wanted| wanted == id));
}

impl ShortcutState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IShortcutService` handler.
pub struct ShortcutService {
    state: std::sync::Arc<std::sync::Mutex<ShortcutState>>,
}

impl ShortcutService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: std::sync::Arc<std::sync::Mutex<ShortcutState>>) -> Self {
        Self { state }
    }

    /// Validate and execute `IShortcutService.disableShortcuts` (code 8).
    ///
    /// Matches AOSP `ShortcutService.disableShortcuts` (lines 2385-2425) for
    /// unpinned dynamic shortcuts: validates package, user 0, non-null ID
    /// list, optional `disabledMessage` and resource ID, non-empty IDs, and
    /// immutable manifest IDs before removing matching entries for `package`.
    /// Leaves state untouched if any check fails.
    fn disable_shortcuts(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<()> {
        let bad_request = |detail: String| ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail,
        };
        let package = match args.first() {
            Some(Value::Str(Some(pkg))) if !pkg.is_empty() => pkg.clone(),
            Some(Value::Str(_)) => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "packageName must not be empty",
                ));
            }
            _ => return Err(bad_request("arg 0 (packageName) must be a string".into())),
        };
        let user_id = match args.get(4) {
            Some(Value::Int(user_id)) => *user_id,
            _ => return Err(bad_request("arg 4 (userId) must be an int".into())),
        };
        let caller_uid = acos_parcel::calling_uid();
        if user_id != crate::declared::USER_SYSTEM
            || caller_uid / 100_000 != crate::declared::USER_SYSTEM as u32
        {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Invalid user-ID {user_id}"),
            ));
        }
        let raw_ids = match args.get(1) {
            Some(Value::StringList(Some(list))) => list,
            Some(Value::StringList(None)) => {
                return Err(ServiceError::android(
                    crate::exception::EX_NULL_POINTER,
                    "shortcutIds must be provided",
                ));
            }
            _ => {
                return Err(bad_request(
                    "arg 1 (shortcutIds) must be a string list".into(),
                ));
            }
        };
        match args.get(2) {
            Some(Value::Cond { present: false, .. }) => {}
            Some(Value::Cond {
                present: true,
                values,
            }) => match values.first() {
                Some(Value::Cond {
                    present: true,
                    values: inner,
                }) if matches!(inner.first(), Some(Value::Str8(_))) => {}
                Some(Value::Cond { present: false, .. }) => {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: interface.to_string(),
                        code: method.code,
                        method: "disableShortcuts(Spanned disabledMessage)".to_string(),
                    });
                }
                _ => {
                    return Err(bad_request(
                        "arg 2 (disabledMessage) malformed CharSequence".into(),
                    ));
                }
            },
            _ => {
                return Err(bad_request(
                    "arg 2 (disabledMessage) must be a nullable CharSequence".into(),
                ));
            }
        }
        if !matches!(args.get(3), Some(Value::Int(_))) {
            return Err(bad_request(
                "arg 3 (disabledMessageResId) must be an int".into(),
            ));
        }

        let mut ids = Vec::with_capacity(raw_ids.len());
        for item in raw_ids {
            match item {
                Some(id) if !id.is_empty() => ids.push(id.clone()),
                _ => {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "shortcut ID must not be empty",
                    ));
                }
            }
        }
        if ids.is_empty() {
            return Ok(());
        }

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for id in &ids {
            if st
                .immutable_shortcuts
                .iter()
                .any(|(pkg, imm_id)| pkg == &package && imm_id == id)
            {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!("Manifest shortcut ID={id} may not be manipulated via APIs"),
                ));
            }
        }
        remove_shortcuts(&mut st, &package, &ids);
        Ok(())
    }
}

impl ServiceObject for ShortcutService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.content.pm.IShortcutService" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "getMaxShortcutCountPerActivity" => vec![Value::Int(MAX_SHORTCUTS_PER_ACTIVITY)],
            // A fresh app has the full budget; the reset time is only
            // meaningful once the budget is exhausted.
            "getRemainingCallCount" => vec![Value::Int(MAX_SHORTCUTS_PER_ACTIVITY)],
            "getRateLimitResetTime" => vec![Value::Long(0)],
            // `ShortcutManager.getIconMaxWidth/Height` is 96 dp on a normal
            // device (`ShortcutService.mMaxIconDimension`).
            "getIconMaxDimensions" => vec![Value::Int(96)],
            "getBackupPayload" => vec![Value::ByteArray(Some(Vec::new()))],
            "getShareTargets" | "getShortcuts" => vec![Value::TypedObject(
                crate::parcelable::parceled_list_of(Vec::new()),
            )],
            "hasShareTargets" | "isRequestPinItemSupported" => vec![Value::Bool(false)],
            "setDynamicShortcuts" | "addDynamicShortcuts" | "updateShortcuts" => {
                let package = str_arg(args, 0).unwrap_or_default();
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slice) = args.get(1).and_then(Value::as_parcelable) {
                    for item in crate::parcelable::parceled_list_items(slice).unwrap_or(&[]) {
                        if let Some(shortcut) = item.as_parcelable() {
                            // The shortcut's id is its first string field; a
                            // payload ACOS cannot read simply contributes no id.
                            if let Some(id) = shortcut
                                .field(0)
                                .and_then(Value::as_str)
                                .map(str::to_string)
                            {
                                st.shortcuts.push((package.clone(), id));
                            }
                        }
                    }
                }
                // `ShortcutService` accepts the call on a fresh app; an app
                // that exceeds the cap gets `false`, which ACOS does not model
                // (it has no rate limiter yet).
                vec![Value::Bool(true)]
            }
            "removeDynamicShortcuts"
            | "removeAllDynamicShortcuts"
            | "removeLongLivedShortcuts"
            | "enableShortcuts" => {
                let package = str_arg(args, 0).unwrap_or_default();
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match method.name.as_str() {
                    "removeAllDynamicShortcuts" => {
                        st.shortcuts.retain(|(pkg, _)| pkg != &package);
                    }
                    _ => {
                        let ids: Vec<String> = args
                            .get(1)
                            .and_then(|v| match v {
                                Value::StringList(Some(list)) => {
                                    Some(list.iter().filter_map(|s| s.clone()).collect::<Vec<_>>())
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        remove_shortcuts(&mut st, &package, &ids);
                    }
                }
                Vec::new()
            }
            "disableShortcuts" => {
                self.disable_shortcuts(interface, method, args)?;
                Vec::new()
            }
            "reportShortcutUsed" | "resetThrottling" | "onApplicationActive" | "applyRestore" => {
                Vec::new()
            }
            // Pinning needs a launcher UI; the platform reports false for a
            // device without a pinning-capable launcher.
            "requestPinShortcut" | "createShortcutResultIntent" => {
                return Err(unsupported(interface, method))
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IPowerManager ("power")
// ---------------------------------------------------------------------------

/// `IPowerManager` handler: the power state of an awake, mains-powered,
/// non-idle device. Wake locks are recorded and never actually suspend the
/// host.
#[derive(Debug, Default)]
pub struct PowerState {
    /// Wake locks acquired by the app: `(tag, level_and_flags)`.
    pub wake_locks: Vec<(String, i32)>,
}

impl PowerState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IPowerManager` handler.
pub struct PowerService {
    state: std::sync::Arc<std::sync::Mutex<PowerState>>,
}

impl PowerService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: std::sync::Arc<std::sync::Mutex<PowerState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for PowerService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.os.IPowerManager" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "acquireWakeLock" | "acquireWakeLockAsync" => {
                let tag = str_arg(args, 2).unwrap_or_default();
                let level = int_arg(args, 1);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .wake_locks
                    .push((tag, level));
                Vec::new()
            }
            "acquireWakeLockWithUid" => {
                let tag = str_arg(args, 2).unwrap_or_default();
                let level = int_arg(args, 1);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .wake_locks
                    .push((tag, level));
                Vec::new()
            }
            "releaseWakeLock"
            | "releaseWakeLockAsync"
            | "updateWakeLockUids"
            | "updateWakeLockUidsAsync"
            | "updateWakeLockWorkSource"
            | "updateWakeLockCallback"
            | "boostScreenBrightness"
            | "userActivity" => Vec::new(),
            // `PowerManager.isWakeLockLevelSupported` on an always-awake host:
            // the partial/screen levels exist, doze/proximity do not.
            "isWakeLockLevelSupported" => {
                let level = int_arg(args, 0) & 0x0f;
                vec![Value::Bool(matches!(level, 1 | 6 | 10))]
            }
            "isInteractive" | "isDisplayInteractive" => vec![Value::Bool(true)],
            "isPowerSaveMode"
            | "areAutoPowerSaveModesEnabled"
            | "isDeviceIdleMode"
            | "isLightDeviceIdleMode"
            | "isLowPowerStandbySupported"
            | "isLowPowerStandbyEnabled"
            | "isExemptFromLowPowerStandby"
            | "isScreenBrightnessBoosted"
            | "isAmbientDisplayAvailable"
            | "isAmbientDisplaySuppressed"
            | "isBatteryDischargePredictionPersonalized" => {
                vec![Value::Bool(false)]
            }
            // Apps commonly ask whether they are exempt from battery
            // optimisations; on a device with no whitelist the answer is no.
            "isIgnoringBatteryOptimizations" => vec![Value::Bool(false)],
            "getBrightnessConstraint" => vec![Value::Float(0.0)],
            "getPowerSaveModeTrigger" | "getLastShutdownReason" | "getLastSleepReason" => {
                vec![Value::Int(0)]
            }
            "getPowerSaveState" => vec![typed_null()],
            "setPowerModeChecked"
            | "setPowerSaveModeEnabled"
            | "setDynamicPowerSaveHint"
            | "setAdaptivePowerSaveEnabled" => vec![Value::Bool(false)],
            "setPowerBoost"
            | "setPowerMode"
            | "setStayOnSetting"
            | "setDozeAfterScreenOff"
            | "suppressAmbientDisplay"
            | "setAttentionLight"
            | "nap" => Vec::new(),
            // Real device-state changes (sleep, reboot, shutdown, suspend) are
            // not something a guest may perform.
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IAccountManager ("account")
// ---------------------------------------------------------------------------

/// `IAccountManager` handler: one user, no accounts.
#[derive(Debug, Default)]
pub struct AccountService;

impl AccountService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

fn empty_accounts() -> Value {
    empty_typed_array("android.accounts.Account")
}

impl ServiceObject for AccountService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.accounts.IAccountManager" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "getAuthenticatorTypes" => vec![empty_typed_array(
                "android.accounts.AuthenticatorDescription",
            )],
            "getAccountsForPackage" | "getAccountsByTypeForPackage" | "getAccountsAsUser" => {
                vec![empty_accounts()]
            }
            "getPassword" | "getUserData" | "peekAuthToken" | "getPreviousName" => {
                vec![Value::Str(None)]
            }
            "getAccountVisibility" => vec![Value::Int(0)],
            "someUserHasAccount" | "accountAuthenticated" | "hasAccountAccess" => {
                vec![Value::Bool(false)]
            }
            "invalidateAuthToken"
            | "setAuthToken"
            | "setPassword"
            | "clearPassword"
            | "setUserData"
            | "registerAccountListener"
            | "unregisterAccountListener"
            | "onAccountAccessed" => Vec::new(),
            // Adding/removing an account, and the callback-driven auth flows,
            // mutate device state or need an authenticator UI ACOS does not
            // have. Report them instead of pretending.
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IRestrictionsManager ("restrictions")
// ---------------------------------------------------------------------------

/// Descriptor of `android.content.IRestrictionsManager`.
pub const RESTRICTIONS_DESCRIPTOR: &str = "android.content.IRestrictionsManager";
const RESTRICTIONS_GET_APPLICATION: u32 = 1;
const RESTRICTIONS_GET_APPLICATION_PER_ADMIN: u32 = 2;
const RESTRICTIONS_HAS_PROVIDER: u32 = 3;
const RESTRICTIONS_REQUEST_PERMISSION: u32 = 4;
const RESTRICTIONS_NOTIFY_PERMISSION_RESPONSE: u32 = 5;
const RESTRICTIONS_CREATE_LOCAL_APPROVAL_INTENT: u32 = 6;

/// `android.content.IRestrictionsManager`: an unmanaged device.
///
/// `Context.getSystemService(Context.RESTRICTIONS_SERVICE)` returns a
/// `RestrictionsManager` on every device (the service always exists). ACOS
/// published none, so `getSystemService("restrictions")` returned null and
/// `com.tailscale.ipn`'s `App.initializeApp` died calling `.getClass()` on it
/// before its UI could start.
///
/// There is no device-owner/MDM on ACOS, which is exactly the state
/// `RestrictionsManagerService` reports when no restrictions provider is
/// configured: `hasRestrictionsProvider=false` and an **empty** `Bundle` of
/// application restrictions (Tailscale then uses its default
/// `HardwareAttestation=true` from `Bundle.getBoolean`'s default, unchanged).
#[derive(Debug, Default)]
pub struct RestrictionsService;

impl RestrictionsService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for RestrictionsService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(unsupported(interface, method))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut acos_parcel::Parcel,
        reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != RESTRICTIONS_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            RESTRICTIONS_GET_APPLICATION => {
                // The image's proxy reads this reply with
                // `Parcel.readTypedObject(Bundle.CREATOR)` (not `readBundle`),
                // so the presence int comes first, then the Bundle payload.
                // Getting this wrong is visible in the app: presence read as 0
                // returns a **null** Bundle (`getBoolean` NPE) and a payload
                // without the presence marker makes `Bundle.CREATOR` read the
                // `BNDL` magic as a length ("Bundle length is not aligned").
                crate::exception::write_no_exception(reply);
                reply.write_int32(1);
                crate::parcelable::write_bundle(reply, Some(&crate::value::Bundle::new()))?;
                Ok(true)
            }
            RESTRICTIONS_HAS_PROVIDER => {
                crate::exception::write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            RESTRICTIONS_REQUEST_PERMISSION => {
                // The API-34 proxy is `requestPermission(String, String,
                // String, PersistableBundle)V`: after `readException()` it
                // reads **nothing** (verified in the boot image's
                // `IRestrictionsManager$Stub$Proxy`; the method returns void
                // and the answer arrives through the listener). Writing the
                // old null-IntentSender presence word here desynchronised
                // nothing only because the proxy stopped reading; the correct
                // shape has no payload.
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            RESTRICTIONS_NOTIFY_PERMISSION_RESPONSE => {
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            RESTRICTIONS_CREATE_LOCAL_APPROVAL_INTENT => {
                // `requestPermission`'s no-provider path: `null` IntentSender,
                // read with `readTypedObject` (presence word 0).
                crate::exception::write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

// ---------------------------------------------------------------------------
// ILocationManager ("location")
// ---------------------------------------------------------------------------

/// `ILocationManager.Stub.TRANSACTION_geocoderIsPresent` (image class
/// `android.location.ILocationManager$Stub`, constant value 12).
pub const LOCATION_TRANSACTION_GEOCODER_IS_PRESENT: u32 = 12;

/// Descriptor of the platform location service.
///
/// A real device always publishes `ILocationManager`, with no location hardware
/// and no geocoder provider. The **node** is not here: `core` publishes it and
/// the `location` module fills it (`core_module::FILLED_BY_MODULE`, ADR-0029
/// note MODSENS), because `LocationManager` caches the `ILocationManager` proxy
/// for the process's life; a hot attach must reuse the binder.
///
/// `Geocoder.isPresent()` is a static helper that asks this binder
/// (`geocoderIsPresent`, code [`LOCATION_TRANSACTION_GEOCODER_IS_PRESENT`])
/// without a null check:
///
/// ```text
/// ServiceManager.getService("location") -> null
///   -> Objects.requireNonNull(null) -> NullPointerException
/// ```
///
/// (measured from the API-34 `android.location.Geocoder` dex, line 73/74), which
/// is what killed `com.dot.gallery` in `GalleryApp.onCreate` after its keystore
/// wall was removed. A device without a geocoder answers `false`
/// (`crate::modules::location::LocationService::off()` is that disabled-device
/// answer now); ACOS has no geocoder provider and no network to reach one.

// ---------------------------------------------------------------------------
// ITrustManager ("trust")
// ---------------------------------------------------------------------------

/// Descriptor of `android.app.trust.ITrustManager`.
pub const TRUST_DESCRIPTOR: &str = "android.app.trust.ITrustManager";
const TRUST_REPORT_UNLOCK_ATTEMPT: u32 = 1;
const TRUST_REPORT_USER_REQUESTED_UNLOCK: u32 = 2;
const TRUST_REPORT_USER_MAY_REQUEST_UNLOCK: u32 = 3;
const TRUST_REPORT_UNLOCK_LOCKOUT: u32 = 4;
const TRUST_REPORT_ENABLED_AGENTS_CHANGED: u32 = 5;
const TRUST_REGISTER_LISTENER: u32 = 6;
const TRUST_UNREGISTER_LISTENER: u32 = 7;
const TRUST_REPORT_KEYGUARD_SHOWING_CHANGED: u32 = 8;
const TRUST_SET_DEVICE_LOCKED_FOR_USER: u32 = 9;
const TRUST_IS_DEVICE_LOCKED: u32 = 10;
const TRUST_IS_DEVICE_SECURE: u32 = 11;
const TRUST_IS_TRUST_USUALLY_MANAGED: u32 = 12;
const TRUST_UNLOCKED_BY_BIOMETRIC: u32 = 13;
const TRUST_CLEAR_ALL_BIOMETRIC_RECOGNIZED: u32 = 14;
const TRUST_IS_ACTIVE_UNLOCK_RUNNING: u32 = 15;

/// `android.app.trust.ITrustManager`: a device with no credential and no
/// keyguard.
///
/// `new KeyguardManager(context)` (API 34) resolves the `"trust"` service with
/// `ServiceManager.getServiceOrThrow` in its constructor; when the lookup
/// throws, `SystemServiceRegistry` turns the fetcher failure into a **null**
/// `getSystemService` result. `io.element.android.x`'s
/// `DefaultBiometricAuthenticatorManager.<init>` then calls
/// `keyguardManager.getClass()` and dies with an NPE — a *system* branch, since
/// a device always publishes `trust`.
///
/// Answers are the device's real state for a fresh single-user AOSP instance:
/// no device credential (`isDeviceSecure=false`), no keyguard shown
/// (`isDeviceLocked=false`), trust agents not managed, no active unlock. The
/// Read paths answer the device state. Setters and listener registration are
/// **rejected** with `UnsupportedOperationException`: a no-op would let a client
/// believe it changed lock/biometric state that the read paths still deny.
#[derive(Debug, Default)]
pub struct TrustService;

impl TrustService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for TrustService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(unsupported(interface, method))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut acos_parcel::Parcel,
        reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != TRUST_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            TRUST_IS_DEVICE_LOCKED
            | TRUST_IS_DEVICE_SECURE
            | TRUST_IS_TRUST_USUALLY_MANAGED
            | TRUST_IS_ACTIVE_UNLOCK_RUNNING => {
                crate::exception::write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            // Setters and listener registration are not implemented. Accepting
            // them silently would claim lock/biometric state changed when the
            // read paths above still answer the fixed no-credential state.
            // They fail explicitly instead; the app sees the platform's
            // UnsupportedOperationException on the binder call.
            TRUST_REPORT_UNLOCK_ATTEMPT
            | TRUST_REPORT_USER_REQUESTED_UNLOCK
            | TRUST_REPORT_USER_MAY_REQUEST_UNLOCK
            | TRUST_REPORT_UNLOCK_LOCKOUT
            | TRUST_REPORT_ENABLED_AGENTS_CHANGED
            | TRUST_REGISTER_LISTENER
            | TRUST_UNREGISTER_LISTENER
            | TRUST_REPORT_KEYGUARD_SHOWING_CHANGED
            | TRUST_SET_DEVICE_LOCKED_FOR_USER
            | TRUST_UNLOCKED_BY_BIOMETRIC
            | TRUST_CLEAR_ALL_BIOMETRIC_RECOGNIZED => {
                crate::exception::write_exception(
                    reply,
                    crate::exception::EX_UNSUPPORTED_OPERATION,
                    "trust mutation/listener registration is not supported on ACOS",
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acos_aidl::lookup_by_name;
    use acos_parcel::Parcel;

    fn method(interface: &str, name: &str) -> &'static MethodInfo {
        lookup_by_name(interface, name).expect("table entry")
    }

    fn call(
        service: &mut dyn ServiceObject,
        interface: &str,
        name: &str,
        args: &[Value],
    ) -> Vec<Value> {
        service
            .call(interface, method(interface, name), args)
            .expect("supported")
            .reply
    }

    /// R1: the reply is a non-null one-element array whose element round-trips
    /// through the same codec the framework's `StorageVolume(Parcel)` uses.
    #[test]
    fn storage_get_volume_list_is_one_mounted_emulated_volume() {
        let package = format!("com.acos.volume.{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("acos-extras-volume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        register_storage_view(&package, &dir);
        let mut service = StorageService::new();
        let reply = call(
            &mut service,
            "android.os.storage.IStorageManager",
            "getVolumeList",
            &[Value::Int(0), Value::Str(Some(package.clone())), Value::Int(0)],
        );
        let Value::List(Some(items)) = &reply[0] else {
            panic!("getVolumeList must answer an array, got {:?}", reply[0]);
        };
        let volume = items[0].as_parcelable().expect("a StorageVolume");
        assert_eq!(volume.class(), Some("android.os.storage.StorageVolume"));
        assert_eq!(
            volume.field(1).and_then(Value::as_str),
            Some("/storage/emulated/0")
        );
        assert_eq!(volume.field(13).and_then(Value::as_str), Some("mounted"));
        assert_eq!(
            volume
                .field(10)
                .and_then(Value::as_parcelable)
                .map(Parcelable::class),
            Some(Some("android.os.UserHandle"))
        );

        // Unprovisioned packages never see the volume as mounted.
        let unprovisioned = format!("com.acos.unprovisioned.{}", std::process::id());
        unregister_storage_view(&unprovisioned);
        let unmounted = call(
            &mut service,
            "android.os.storage.IStorageManager",
            "getVolumeList",
            &[Value::Int(0), Value::Str(Some(unprovisioned)), Value::Int(0)],
        );
        let Value::List(Some(items)) = &unmounted[0] else {
            panic!("getVolumeList must answer an array");
        };
        let volume = items[0].as_parcelable().expect("a StorageVolume");
        assert_eq!(volume.field(13).and_then(Value::as_str), Some("unmounted"));

        // Write the one-element array exactly as `writeTypedArray` does, then
        // read it back through the codec: count, presence marker, payload.
        let mut parcel = Parcel::new();
        crate::codec::write_reply(
            &mut parcel,
            &method("android.os.storage.IStorageManager", "getVolumeList").reply,
            &reply,
            "android.os.storage.IStorageManager",
            "getVolumeList",
        )
        .expect("reply encodes");
        parcel.set_data_position(0);
        let n = parcel.read_int32().expect("count");
        assert_eq!(n, 1);
        assert_eq!(parcel.read_int32().expect("presence"), 1);
        let decoded =
            crate::parcelable::read_payload("android.os.storage.StorageVolume", &mut parcel)
                .expect("decodes");
        assert_eq!(decoded.class(), Some("android.os.storage.StorageVolume"));
        unregister_storage_view(&package);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_mkdirs_and_fixup_map_only_registered_packages_without_links() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let key = format!("{}-{}", std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos());
        let package = format!("com.acos.storage.{key}");
        let other = format!("com.acos.other.{key}");
        let root = std::env::temp_dir().join(format!("acos-extras-storage-{key}"));
        let view = root.join("view");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .unwrap();
        for dir in [
            view.clone(),
            view.join("Android"),
            view.join("Android/data"),
            view.join("Android/data").join(&package),
        ] {
            std::fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        let package_dir = view.join("Android/data").join(&package);
        for leaf in ["files", "cache"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(package_dir.join(leaf))
                .unwrap();
        }
        let outside = root.join("outside");
        std::fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        register_storage_view(&package, &view);
        let mut service = StorageService::new();
        let iface = "android.os.storage.IStorageManager";

        let files_deep = format!("/storage/emulated/0/Android/data/{package}/files/sub/deep");
        call(
            &mut service,
            iface,
            "mkdirs",
            &[Value::Str(Some(package.clone())), Value::Str(Some(files_deep.clone()))],
        );
        let host_deep = package_dir.join("files/sub/deep");
        assert!(host_deep.is_dir(), "mkdirs must create the mapped host dir");
        assert_eq!(
            std::fs::metadata(&host_deep).unwrap().permissions().mode() & 0o777,
            0o700
        );
        std::fs::set_permissions(&host_deep, std::fs::Permissions::from_mode(0o755)).unwrap();
        call(
            &mut service,
            iface,
            "fixupAppDir",
            &[Value::Str(Some(files_deep.clone()))],
        );
        assert_eq!(
            std::fs::metadata(&host_deep).unwrap().permissions().mode() & 0o777,
            0o700
        );

        // Wrong calling package, traversal, a non-files/cache path, an
        // unprovisioned package and a symlinked component are all refused.
        let other_path = format!("/storage/emulated/0/Android/data/{other}/files/sub");
        let wrong_leaf = format!("/storage/emulated/0/Android/data/{package}/other");
        for (calling, path) in [
            (&other, files_deep.as_str()),
            (
                &package,
                "/storage/emulated/0/Android/data/com.acos.storage/../files",
            ),
            (&package, wrong_leaf.as_str()),
            (&other, other_path.as_str()),
        ] {
            let error = service
                .call(
                    iface,
                    method(iface, "mkdirs"),
                    &[Value::Str(Some(calling.clone())), Value::Str(Some(path.to_string()))],
                )
                .expect_err("invalid mkdir request must fail");
            assert!(matches!(error, ServiceError::Android { .. }), "{error}");
        }
        let link = package_dir.join("files/escape");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let escaped = format!("/storage/emulated/0/Android/data/{package}/files/escape/sub");
        assert!(
            service
                .call(
                    iface,
                    method(iface, "mkdirs"),
                    &[
                        Value::Str(Some(package.clone())),
                        Value::Str(Some(escaped.clone())),
                    ],
                )
                .is_err(),
            "symlink component must be refused"
        );
        assert!(
            service
                .call(
                    iface,
                    method(iface, "fixupAppDir"),
                    &[Value::Str(Some(escaped))],
                )
                .is_err(),
            "symlink component must be refused for fixup"
        );
        assert!(!outside.join("sub").exists(), "symlink target was modified");

        unregister_storage_view(&package);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shortcut_limits_are_the_platform_answers() {
        let mut shortcuts = ShortcutService::new(std::sync::Arc::new(std::sync::Mutex::new(
            ShortcutState::new(),
        )));
        assert_eq!(
            call(
                &mut shortcuts,
                "android.content.pm.IShortcutService",
                "getMaxShortcutCountPerActivity",
                &[Value::Str(Some("pkg".into())), Value::Int(0)],
            )[0],
            Value::Int(MAX_SHORTCUTS_PER_ACTIVITY)
        );
    }

    #[test]
    fn power_is_awake_and_accounts_are_empty() {
        let mut power = PowerService::new(std::sync::Arc::new(std::sync::Mutex::new(
            PowerState::new(),
        )));
        let reply = call(&mut power, "android.os.IPowerManager", "isInteractive", &[]);
        assert_eq!(reply, vec![Value::Bool(true)]);
        let mut accounts = AccountService::new();
        let reply = call(
            &mut accounts,
            "android.accounts.IAccountManager",
            "getAccountsAsUser",
            &[Value::Str(None), Value::Int(0), Value::Str(None)],
        );
        assert!(matches!(&reply[0], Value::List(Some(items)) if items.is_empty()));
    }
}

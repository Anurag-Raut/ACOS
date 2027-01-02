//! Services every Android process is guaranteed to resolve, and which a real
//! offline single-user device answers without asking anyone: storage, shortcuts,
//! power and accounts.
//!
//! These exist because an app dereferences `getSystemService(...)` without a
//! null check (Android never returns null for a published service). The Raydo
//! answer is the device's real state, not a fabricated success:
//!
//! * **storage** — one primary emulated volume at `/storage/emulated/0`, mounted,
//!   with no UUID, exactly what `StorageManagerService` builds for user 0 on an
//!   emulated device (`StorageVolume.Builder(...).setStorageUuid(null)`).
//! * **shortcuts** — no dynamic shortcuts exist yet, the per-activity limit is
//!   the platform's 5 for a normal app, and the mutators are accepted (the
//!   service stores them; nothing is rendered because Raydo has no launcher).
//! * **jobs / alarms** — moved to `job_scheduler.rs` / `alarm_manager.rs`.
//! * **power** — interactive, not in power save, no device-idle, wake locks are
//!   recorded and acquired as no-ops (the host never suspends).
//! * **accounts** — one user, no accounts installed, so every query is empty.
//!   Adding an account is reported unsupported (it would mutate device state).
//!
//! Everything else is a structured [`ServiceError::UnsupportedAndroidApi`].

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel};
use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::ams::{Extra, HostBroadcast, IntentFacts, FLAG_RECEIVER_REGISTERED_ONLY};
use crate::error::{Result, ServiceError};
use crate::exception::{
    write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY,
};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::permissions::PermissionStore;
use crate::pms::PmsState;
use crate::provider::{Namespace, SettingsState};
use crate::refs::GuestRefs;
use crate::value::{Parcelable, Value};
use crate::wms::WmsState;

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

/// Whether `calling_uid()` owns `package` in the session's package table.
///
/// Root/system uids get no implicit authority: the caller must have a valid
/// nonzero verified uid that the package manager maps to `package` in user 0.
pub(crate) fn caller_owns_package(pms: Option<&Arc<Mutex<PmsState>>>, package: &str) -> bool {
    let Some(pms) = pms else {
        return false;
    };
    let caller_uid = raydo_parcel::calling_uid();
    if caller_uid == 0 || caller_uid == raydo_parcel::UNAUTHENTICATED_UID {
        return false;
    }
    if caller_uid / 100_000 != crate::declared::USER_SYSTEM as u32 {
        return false;
    }
    let Ok(uid) = i32::try_from(caller_uid) else {
        return false;
    };
    pms.lock()
        .unwrap_or_else(|error| error.into_inner())
        .packages_for_uid(uid)
        .iter()
        .any(|name| name == package)
}

fn mark_appwidget_provider_inherited(
    pms: &Arc<Mutex<PmsState>>,
    caller_uid: u32,
    package: &str,
    component: &str,
) -> bool {
    let Ok(uid) = i32::try_from(caller_uid) else {
        return false;
    };
    let mut state = pms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut changed = false;
    for record in &mut state.packages {
        if record.app.uid != uid {
            continue;
        }
        for provider in &mut record.widget_providers {
            if provider.package != package || provider.component != component {
                continue;
            }
            if let Parcelable::Ordered { values, .. } = &mut provider.info {
                if let Some(field) = values.get_mut(23) {
                    *field = Value::Bool(true);
                    changed = true;
                }
            }
        }
    }
    changed
}

/// `AppWidgetServiceImpl.notifyProviderInheritance`: refuse the call when the
/// caller does not own a listed component's package, and otherwise mark the
/// matching installed providers as extended from `AppWidgetProvider`.
pub(crate) fn notify_provider_inheritance(
    pms: Option<&Arc<Mutex<PmsState>>>,
    args: &[Value],
) -> Result<()> {
    let Some(Value::List(Some(items))) = args.first() else {
        return Ok(());
    };
    let mut components = Vec::with_capacity(items.len());
    for item in items {
        let parcelable = match item {
            Value::Parcelable(parcelable) => parcelable,
            _ => {
                return Err(ServiceError::BadRequest {
                    interface: "com.android.internal.appwidget.IAppWidgetService".into(),
                    method: "notifyProviderInheritance".into(),
                    detail: "notifyProviderInheritance expects ComponentName[]".into(),
                })
            }
        };
        let Parcelable::Ordered { class, values } = parcelable else {
            return Ok(());
        };
        if class != "android.content.ComponentName" || values.len() != 2 {
            return Err(ServiceError::BadRequest {
                interface: "com.android.internal.appwidget.IAppWidgetService".into(),
                method: "notifyProviderInheritance".into(),
                detail: "notifyProviderInheritance expects ComponentName[]".into(),
            });
        }
        let (Some(package), Some(component)) = (
            values[0].as_str(),
            values[1].as_str(),
        ) else {
            return Ok(());
        };
        components.push((package.to_string(), component.to_string()));
    }
    let caller_uid = raydo_parcel::calling_uid();
    for (package, _) in &components {
        if !caller_owns_package(pms, package) {
            return Err(ServiceError::Android {
                code: crate::exception::EX_SECURITY,
                message: format!("Package {package} does not belong to {caller_uid}"),
            });
        }
    }
    let Some(pms) = pms else {
        return Ok(());
    };
    for (package, component) in &components {
        mark_appwidget_provider_inherited(pms, caller_uid, package, component);
    }
    Ok(())
}

/// Authenticate a Binder caller for operations on `package`.
fn caller_may_act_for_package(pms: Option<&Arc<Mutex<PmsState>>>, package: &str) -> bool {
    caller_owns_package(pms, package)
}

enum StorageWalkError {
    InvalidRoot,
    SymlinkOrNotDirectory,
    Missing,
    Failed,
}

fn verify_owned_directory(fd: &OwnedFd) -> bool {
    rustix::fs::fstat(fd).is_ok_and(|stat| {
        FileType::from_raw_mode(stat.st_mode).is_dir()
            && stat.st_uid == rustix::process::geteuid().as_raw()
    })
}

/// Open the trusted Session storage root without following a final symlink and
/// verify that it is a real directory owned by this Session Controller user.
fn open_storage_root(view_root: &Path) -> std::result::Result<OwnedFd, StorageWalkError> {
    let fd = rustix::fs::open(
        view_root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| StorageWalkError::InvalidRoot)?;
    if !verify_owned_directory(&fd) {
        return Err(StorageWalkError::InvalidRoot);
    }
    Ok(fd)
}

/// Walk one validated path component relative to the open parent directory.
/// Creation and verification stay descriptor-relative, so a replaced symlink
/// cannot redirect the operation outside the authorized tree.
fn step_storage_directory(
    parent: &OwnedFd,
    component: &str,
    create: bool,
) -> std::result::Result<OwnedFd, StorageWalkError> {
    let mut created = false;
    if create {
        match rustix::fs::mkdirat(parent, component, Mode::from_raw_mode(0o700)) {
            Ok(()) => created = true,
            Err(Errno::EXIST) => {}
            Err(_) => return Err(StorageWalkError::Failed),
        }
    }
    let fd = match rustix::fs::openat(
        parent,
        component,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) if !create => return Err(StorageWalkError::Missing),
        Err(Errno::LOOP) | Err(Errno::NOTDIR) | Err(Errno::PERM) | Err(Errno::ACCESS) => {
            return Err(StorageWalkError::SymlinkOrNotDirectory);
        }
        Err(_) => return Err(StorageWalkError::Failed),
    };
    if !verify_owned_directory(&fd) {
        return Err(StorageWalkError::SymlinkOrNotDirectory);
    }
    if created {
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))
            .map_err(|_| StorageWalkError::Failed)?;
    }
    Ok(fd)
}

fn storage_walk_error(op: &str, error: StorageWalkError) -> ServiceError {
    match error {
        StorageWalkError::InvalidRoot => {
            storage_error(format!("{op} rejected: storage view is not a real directory"))
        }
        StorageWalkError::SymlinkOrNotDirectory => storage_error(format!(
            "{op} rejected: symlink or non-directory component in external app path"
        )),
        StorageWalkError::Missing => ServiceError::android(
            crate::exception::EX_ILLEGAL_STATE,
            format!("{op} rejected: guest app directory does not exist"),
        ),
        StorageWalkError::Failed => ServiceError::android(
            crate::exception::EX_ILLEGAL_STATE,
            format!("{op} rejected: cannot prepare guest app directory"),
        ),
    }
}

/// Walk `<view_root>/Android/data/<package>/<rel...>` descriptor-relative
/// without following symlinks; create missing directories only when `create`
/// is true. Returns the verified directory descriptor.
fn host_app_dir(
    view_root: &Path,
    package: &str,
    rel: &[String],
    create: bool,
    op: &str,
) -> Result<OwnedFd> {
    let mut current =
        open_storage_root(view_root).map_err(|error| storage_walk_error(op, error))?;
    for component in ["Android", "data", package]
        .into_iter()
        .map(str::to_string)
        .chain(rel.iter().cloned())
    {
        current = step_storage_directory(&current, &component, create)
            .map_err(|error| storage_walk_error(op, error))?;
    }
    Ok(current)
}

/// `StorageManager.getStorageLowBytes`.
const STORAGE_LOW_PERCENT: u64 = 5;
const STORAGE_LOW_MAX_BYTES: u64 = 500 * 1024 * 1024;

fn allocatable_bytes(package: &str) -> Result<i64> {
    let view = storage_view_for(package).ok_or_else(|| {
        storage_error(format!("storage view for package {package} is not provisioned"))
    })?;
    let stat = rustix::fs::statvfs(&view)
        .map_err(|error| ServiceError::Internal(format!("statvfs of the app storage: {error}")))?;
    let low = (stat.f_blocks * stat.f_frsize * STORAGE_LOW_PERCENT / 100).min(STORAGE_LOW_MAX_BYTES);
    let free = (stat.f_bavail * stat.f_frsize).saturating_sub(low);
    Ok(i64::try_from(free).unwrap_or(i64::MAX))
}

/// `IStorageManager` handler.
#[derive(Debug, Default)]
pub struct StorageService {
    pms: Option<Arc<Mutex<PmsState>>>,
}

impl StorageService {
    /// New handler without a package table; mutations fail closed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// New handler authenticated against the Session's package table.
    #[must_use]
    pub fn with_pms(pms: Arc<Mutex<PmsState>>) -> Self {
        Self { pms: Some(pms) }
    }
}

impl ServiceObject for StorageService {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        interface == "android.os.storage.IStorageManager" && method == "allocateBytes"
    }

    /// Only `allocateBytes` arrives here: its refusal is a `ParcelableException`
    /// that carries an `IOException`.
    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        let is_allocate = interface == "android.os.storage.IStorageManager"
            && raydo_aidl::lookup(interface, code).is_some_and(|m| m.name == "allocateBytes");
        if !is_allocate {
            return Ok(false);
        }
        data.read_string16()?;
        let bytes = data.read_int64()?;
        data.read_int32()?;
        let package = data.read_string16()?.unwrap_or_default();
        let available = allocatable_bytes(&package)?;
        if bytes <= available {
            crate::exception::write_no_exception(reply);
        } else {
            crate::exception::write_parcelable_exception(
                reply,
                "java.io.IOException",
                &format!("Failed to allocate {bytes} because only {available} allocatable"),
            )?;
        }
        Ok(true)
    }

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
            "getAllocatableBytes" => {
                let package = str_arg(args, 2).unwrap_or_default();
                vec![Value::Long(allocatable_bytes(&package)?)]
            }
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
                if !caller_may_act_for_package(self.pms.as_ref(), &calling) {
                    return Err(storage_error(
                        "mkdirs rejected: caller is not authorized for calling package",
                    ));
                }
                let view = storage_view_for(&calling).ok_or_else(|| {
                    storage_error(format!(
                        "storage view for package {calling} is not provisioned"
                    ))
                })?;
                let _fd = host_app_dir(&view, &package, &rel, true, "mkdirs")?;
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
                let writes_every_app_dir = self.pms.as_ref().is_some_and(|pms| {
                    pms.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .has_uid_permission(
                            raydo_parcel::calling_uid(),
                            "android.permission.WRITE_MEDIA_STORAGE",
                        )
                });
                if !writes_every_app_dir
                    && !caller_may_act_for_package(self.pms.as_ref(), &package)
                {
                    return Err(storage_error(
                        "fixupAppDir rejected: caller is not authorized for target package",
                    ));
                }
                let view = storage_view_for(&package).ok_or_else(|| {
                    storage_error(format!(
                        "storage view for package {package} is not provisioned"
                    ))
                })?;
                let fd = host_app_dir(&view, &package, &rel, false, "fixupAppDir")?;
                rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700)).map_err(|_| {
                    ServiceError::android(
                        crate::exception::EX_ILLEGAL_STATE,
                        "fixupAppDir rejected: cannot update guest app directory permissions",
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

/// Descriptor of `android.os.IThermalStatusListener`.
pub const THERMAL_STATUS_LISTENER_DESCRIPTOR: &str = "android.os.IThermalStatusListener";

/// `IThermalService` shared state: the current thermal status and the
/// registered status listeners (`PowerManager.addThermalStatusListener`).
#[derive(Debug, Default)]
pub struct ThermalState {
    /// `PowerManager.THERMAL_STATUS_NONE` until overridden by shell control.
    pub status: i32,
    /// Registered listeners, in registration order.
    listeners: Vec<BinderId>,
    refs: GuestRefs,
}

impl ThermalState {
    /// New state at `THERMAL_STATUS_NONE`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current status.
    #[must_use]
    pub fn status(&self) -> i32 {
        self.status
    }

    /// One `IThermalStatusListener.onStatusChange(int)` delivery.
    fn status_delivery(&self, listener: BinderId) -> PendingDelivery {
        let mut data = Parcel::new();
        data.write_interface_token(THERMAL_STATUS_LISTENER_DESCRIPTOR)
            .expect("parcel token");
        data.write_int32(self.status);
        PendingDelivery {
            target: listener,
            interface: THERMAL_STATUS_LISTENER_DESCRIPTOR.to_string(),
            code: 1,
            method: "onStatusChange".to_string(),
            data,
        }
    }

    /// Set the status and return one callback per registered listener.
    pub fn set_status(&mut self, status: i32) -> Vec<PendingDelivery> {
        self.status = status;
        self.listeners
            .iter()
            .map(|listener| self.status_delivery(*listener))
            .collect()
    }
}

/// `IThermalService` handler: a cool device whose status can be overridden by
/// the shell (`cmd thermalservice override-status`). `PowerManager`'s
/// constructor fetches this binder, so a null here fails resolution of
/// `PowerManager` itself (`com.fsck.k9`'s Koin graph).
pub struct ThermalService {
    state: Arc<Mutex<ThermalState>>,
}

impl ThermalService {
    /// New handler over a private state.
    #[must_use]
    pub fn new() -> Self {
        Self::with_state(Arc::new(Mutex::new(ThermalState::new())))
    }

    /// Wrap the session's shared thermal state.
    #[must_use]
    pub fn with_state(state: Arc<Mutex<ThermalState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for ThermalService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.os.IThermalService" {
            return Err(unsupported(interface, method));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            // `PowerManager.THERMAL_STATUS_NONE`.
            "getCurrentThermalStatus" => {
                let status = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .status;
                vec![Value::Int(status)]
            }
            "getThermalHeadroom" => vec![Value::Float(1.0)],
            "getCurrentTemperatures" | "getCurrentTemperaturesWithType" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "getCurrentCoolingDevices" | "getCurrentCoolingDevicesWithType" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "registerThermalStatusListener" => {
                let Some(listener) = args.first().and_then(Value::as_binder) else {
                    return Ok(CallResult {
                        reply: vec![Value::Bool(false)],
                        deliveries,
                    });
                };
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.refs.hold(listener);
                if !state.listeners.contains(&listener) {
                    state.listeners.push(listener);
                }
                deliveries.push(state.status_delivery(listener));
                vec![Value::Bool(true)]
            }
            "unregisterThermalStatusListener" => {
                let Some(listener) = args.first().and_then(Value::as_binder) else {
                    return Ok(CallResult {
                        reply: vec![Value::Bool(false)],
                        deliveries,
                    });
                };
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.listeners.retain(|id| *id != listener);
                vec![Value::Bool(state.refs.release(listener))]
            }
            "registerThermalEventListener"
            | "registerThermalEventListenerWithType"
            | "unregisterThermalEventListener" => vec![Value::Bool(true)],
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult { reply, deliveries })
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refs
            .drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refs
            .drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refs
            .release_all()
    }
}

// ---------------------------------------------------------------------------
// IShortcutService ("shortcut")
// ---------------------------------------------------------------------------

/// `IShortcutService` state: the dynamic shortcuts an app published this
/// session. Raydo has no launcher, so nothing is rendered; the service still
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

    /// Drop all shortcuts owned by an uninstalled package.
    pub fn remove_package(&mut self, package: &str) {
        self.shortcuts.retain(|(entry_package, _)| entry_package != package);
        self.immutable_shortcuts
            .retain(|(entry_package, _)| entry_package != package);
    }
}

/// `IShortcutService` handler.
pub struct ShortcutService {
    state: Arc<Mutex<ShortcutState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
}

impl ShortcutService {
    /// Wrap shared state without a package table; mutating calls fail closed
    /// for non-system callers.
    #[must_use]
    pub fn new(state: Arc<Mutex<ShortcutState>>) -> Self {
        Self { state, pms: None }
    }

    /// Wrap shared state authenticated against the Session's package table.
    #[must_use]
    pub fn with_pms(state: Arc<Mutex<ShortcutState>>, pms: Arc<Mutex<PmsState>>) -> Self {
        Self {
            state,
            pms: Some(pms),
        }
    }

    /// Verify the Binder caller owns `package` or is root/system.
    fn authorize_package(&self, package: &str) -> Result<()> {
        if caller_may_act_for_package(self.pms.as_ref(), package) {
            return Ok(());
        }
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            "caller is not authorized for shortcut package",
        ))
    }

    /// Validate and execute `IShortcutService.disableShortcuts` (code 8).
    ///
    /// Matches AOSP `ShortcutService.disableShortcuts` (lines 2385-2425) for
    /// unpinned dynamic shortcuts: validates package, user 0, publisher
    /// ownership, non-null ID list, optional `disabledMessage` and resource ID,
    /// non-empty IDs, and immutable manifest IDs before removing matching
    /// entries for `package`. Leaves state untouched if any check fails.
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
        let caller_uid = raydo_parcel::calling_uid();
        if caller_uid == 0
            || caller_uid == raydo_parcel::UNAUTHENTICATED_UID
            || user_id != crate::declared::USER_SYSTEM
            || caller_uid / 100_000 != crate::declared::USER_SYSTEM as u32
        {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Invalid user-ID {user_id}"),
            ));
        }
        self.authorize_package(&package)?;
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
                self.authorize_package(&package)?;
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slice) = args.get(1).and_then(Value::as_parcelable) {
                    for item in crate::parcelable::parceled_list_items(slice).unwrap_or(&[]) {
                        if let Some(shortcut) = item.as_parcelable() {
                            // The shortcut's id is its first string field; a
                            // payload Raydo cannot read simply contributes no id.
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
                // that exceeds the cap gets `false`, which Raydo does not model
                // (it has no rate limiter yet).
                vec![Value::Bool(true)]
            }
            "pushDynamicShortcut" => {
                let package = str_arg(args, 0).unwrap_or_default();
                self.authorize_package(&package)?;
                let shortcut = args.get(1).and_then(Value::as_parcelable);
                let id = match shortcut
                    .and_then(|s| s.field(0))
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    Some(id) => id.to_string(),
                    None => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            "shortcut ID must not be empty",
                        ));
                    }
                };
                let declared_package = shortcut
                    .and_then(|s| s.field(1))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if declared_package != package {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "shortcut package does not match packageName",
                    ));
                }
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st
                    .immutable_shortcuts
                    .iter()
                    .any(|(pkg, immutable)| pkg == &package && immutable == &id)
                {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Manifest shortcut ID={id} may not be manipulated via APIs"),
                    ));
                }
                remove_shortcuts(&mut st, &package, std::slice::from_ref(&id));
                st.shortcuts.push((package, id));
                Vec::new()
            }
            "removeDynamicShortcuts"
            | "removeAllDynamicShortcuts"
            | "removeLongLivedShortcuts"
            | "enableShortcuts" => {
                let package = str_arg(args, 0).unwrap_or_default();
                self.authorize_package(&package)?;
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

/// Descriptor of `android.os.IWakeLockCallback`.
pub const WAKE_LOCK_CALLBACK_DESCRIPTOR: &str = "android.os.IWakeLockCallback";
/// `PowerManager.ACTION_ENHANCED_DISCHARGE_PREDICTION_CHANGED`.
pub const ACTION_ENHANCED_DISCHARGE_PREDICTION_CHANGED: &str =
    "android.os.action.ENHANCED_DISCHARGE_PREDICTION_CHANGED";
/// Fallback estimate for an unplugged device before an app sets a prediction
/// (4 hours).
const DEFAULT_DISCHARGE_PREDICTION: (i64, i32) = (4 * 60 * 60, 0);
const PERMISSION_REBOOT: &str = "android.permission.REBOOT";
const PERMISSION_DEVICE_POWER: &str = "android.permission.DEVICE_POWER";
const PERMISSION_BATTERY_PREDICTION: &str = "android.permission.BATTERY_PREDICTION";
const PERMISSION_POWER_SAVER: &str = "android.permission.POWER_SAVER";

/// `IPowerManager` handler: the power state of an awake, mains-powered,
/// non-idle device. Wake locks are recorded and never actually suspend the
/// host.
#[derive(Debug, Default)]
pub struct PowerState {
    /// Wake locks acquired by the app: `(tag, level_and_flags)`.
    pub wake_locks: Vec<(String, i32)>,
    /// Whether the battery is plugged in (from the battery module).
    pub charging: bool,
    /// Whether the device has a battery (false until `system.battery` attaches).
    pub battery_present: bool,
    /// The app's battery discharge prediction `(seconds, nanos)`.
    pub discharge_prediction: Option<(i64, i32)>,
    /// Whether the stored prediction is personalized.
    pub discharge_prediction_personalized: bool,
    /// Wake lock token (`IBinder` id) -> current `IWakeLockCallback` binder.
    wake_lock_callbacks: HashMap<u64, BinderId>,
    /// Wake lock tokens currently held (state `true` has been delivered).
    held_wake_locks: std::collections::HashSet<u64>,
    refs: GuestRefs,
}

impl PowerState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sync the battery module's presence and plug state into the power state.
    pub fn set_battery(&mut self, present: bool, charging: bool) {
        self.battery_present = present;
        self.charging = present && charging;
        if !present {
            self.discharge_prediction = None;
            self.discharge_prediction_personalized = false;
        }
    }
}

fn wake_lock_delivery(target: BinderId, enabled: bool) -> PendingDelivery {
    let mut data = Parcel::new();
    data.write_interface_token(WAKE_LOCK_CALLBACK_DESCRIPTOR)
        .expect("parcel token");
    data.write_bool(enabled);
    PendingDelivery {
        target,
        interface: WAKE_LOCK_CALLBACK_DESCRIPTOR.to_string(),
        code: 1,
        method: "onStateChanged".to_string(),
        data,
    }
}

/// `IPowerManager` handler.
pub struct PowerService {
    state: std::sync::Arc<std::sync::Mutex<PowerState>>,
    permissions: Option<std::sync::Arc<std::sync::Mutex<PermissionStore>>>,
    settings: Option<std::sync::Arc<std::sync::Mutex<SettingsState>>>,
    pending_broadcasts: Vec<IntentFacts>,
}

impl PowerService {
    /// Wrap shared state without permission or settings tables.
    #[must_use]
    pub fn new(state: std::sync::Arc<std::sync::Mutex<PowerState>>) -> Self {
        Self {
            state,
            permissions: None,
            settings: None,
            pending_broadcasts: Vec::new(),
        }
    }

    /// Wrap shared state with the session's permission and settings tables.
    #[must_use]
    pub fn with_dependencies(
        state: std::sync::Arc<std::sync::Mutex<PowerState>>,
        permissions: std::sync::Arc<std::sync::Mutex<PermissionStore>>,
        settings: std::sync::Arc<std::sync::Mutex<SettingsState>>,
    ) -> Self {
        Self {
            state,
            permissions: Some(permissions),
            settings: Some(settings),
            pending_broadcasts: Vec::new(),
        }
    }

    fn has_permission(&self, permission: &str) -> bool {
        let Some(permissions) = self.permissions.as_ref() else {
            return false;
        };
        let store = permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.check_uid_permission(raydo_parcel::calling_uid(), permission)
            == crate::permissions::PERMISSION_GRANTED
    }

    fn require_permission(&self, call: &str, permission: &str) -> Result<()> {
        if self.has_permission(permission) {
            return Ok(());
        }
        Err(ServiceError::android(
            EX_SECURITY,
            permission_denied_message(call, raydo_parcel::calling_uid(), permission),
        ))
    }

    fn require_any_permission(&self, call: &str, permissions: &[&str]) -> Result<()> {
        if permissions.iter().any(|permission| self.has_permission(permission)) {
            return Ok(());
        }
        let permission = permissions.first().copied().unwrap_or("");
        Err(ServiceError::android(
            EX_SECURITY,
            permission_denied_message(call, raydo_parcel::calling_uid(), permission),
        ))
    }

    fn global_int(&self, key: &str, default: i32) -> Result<i32> {
        let settings = self
            .settings
            .as_ref()
            .ok_or_else(|| ServiceError::Internal("no settings provider state".into()))?;
        let settings = settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(settings
            .get(Namespace::Global, key)
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(default))
    }

    fn set_global_int(&self, key: &str, value: i32) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .ok_or_else(|| ServiceError::Internal("no settings provider state".into()))?;
        settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(Namespace::Global, key, &value.to_string());
        Ok(())
    }
}

impl ServiceObject for PowerService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.os.IPowerManager" {
            return Err(unsupported(interface, method));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "acquireWakeLock" | "acquireWakeLockAsync" | "acquireWakeLockWithUid" => {
                let tag = str_arg(args, 2).unwrap_or_default();
                let level = int_arg(args, 1);
                let has_callback_arg = matches!(
                    method.name.as_str(),
                    "acquireWakeLock" | "acquireWakeLockWithUid"
                );
                let callback = if !has_callback_arg {
                    None
                } else if method.name == "acquireWakeLockWithUid" {
                    args.get(6).and_then(Value::as_binder)
                } else {
                    args.get(7).and_then(Value::as_binder)
                };
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .map_or(0, |binder| binder.0);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut notify = false;
                if token != 0 {
                    let newly_held = state.held_wake_locks.insert(token);
                    if has_callback_arg {
                        let previous = state.wake_lock_callbacks.get(&token).copied();
                        let changed = previous != callback;
                        if changed {
                            if let Some(old) = previous {
                                state.refs.release(old);
                            }
                            if let Some(new) = callback {
                                state.refs.hold(new);
                            }
                            match callback {
                                Some(new) => {
                                    state.wake_lock_callbacks.insert(token, new);
                                }
                                None => {
                                    state.wake_lock_callbacks.remove(&token);
                                }
                            }
                        }
                        notify = callback.is_some() && (newly_held || changed);
                    }
                } else if has_callback_arg && callback.is_some() {
                    notify = true;
                }
                state.wake_locks.push((tag, level));
                if let Some(callback) = callback {
                    if notify {
                        deliveries.push(wake_lock_delivery(callback, true));
                    }
                }
                Vec::new()
            }
            "releaseWakeLock" | "releaseWakeLockAsync" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .map_or(0, |binder| binder.0);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if token != 0 {
                    state.held_wake_locks.remove(&token);
                    if let Some(callback) = state.wake_lock_callbacks.remove(&token) {
                        state.refs.release(callback);
                        deliveries.push(wake_lock_delivery(callback, false));
                    }
                }
                Vec::new()
            }
            "updateWakeLockCallback" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .map_or(0, |binder| binder.0);
                let callback = args.get(1).and_then(Value::as_binder);
                if token != 0 {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let previous = state.wake_lock_callbacks.get(&token).copied();
                    if previous != callback {
                        if let Some(old) = previous {
                            state.refs.release(old);
                        }
                        if let Some(new) = callback {
                            state.refs.hold(new);
                        }
                        match callback {
                            Some(new) => {
                                state.wake_lock_callbacks.insert(token, new);
                            }
                            None => {
                                state.wake_lock_callbacks.remove(&token);
                            }
                        }
                    }
                    if let Some(callback) = callback {
                        if state.held_wake_locks.contains(&token) {
                            deliveries.push(wake_lock_delivery(callback, true));
                        }
                    }
                }
                Vec::new()
            }
            "updateWakeLockUids"
            | "updateWakeLockUidsAsync"
            | "updateWakeLockWorkSource"
            | "boostScreenBrightness"
            | "userActivity" => Vec::new(),
            // `PowerManager.isWakeLockLevelSupported` on an always-awake host:
            // the partial/screen levels exist, doze/proximity do not.
            "isWakeLockLevelSupported" => {
                let level = int_arg(args, 0) & 0x0f;
                vec![Value::Bool(matches!(level, 1 | 6 | 10))]
            }
            "isInteractive" | "isDisplayInteractive" => vec![Value::Bool(true)],
            "isPowerSaveMode" => vec![Value::Bool(self.global_int("low_power", 0)? != 0)],
            "areAutoPowerSaveModesEnabled"
            | "isDeviceIdleMode"
            | "isLightDeviceIdleMode"
            | "isLowPowerStandbySupported"
            | "isLowPowerStandbyEnabled"
            | "isExemptFromLowPowerStandby"
            | "isReasonAllowedInLowPowerStandby"
            | "isFeatureAllowedInLowPowerStandby"
            | "isScreenBrightnessBoosted"
            | "isAmbientDisplayAvailable"
            | "isAmbientDisplaySuppressed" => vec![Value::Bool(false)],
            // Low power standby is unsupported, so its setters have no effect.
            "setLowPowerStandbyEnabled"
            | "setLowPowerStandbyActiveDuringMaintenance"
            | "forceLowPowerStandbyActive"
            | "setLowPowerStandbyPolicy" => Vec::new(),
            "getLowPowerStandbyPolicy" => vec![typed_null()],
            // Apps commonly ask whether they are exempt from battery
            // optimisations; on a device with no whitelist the answer is no.
            "isIgnoringBatteryOptimizations" => vec![Value::Bool(false)],
            "getBrightnessConstraint" => vec![Value::Float(0.0)],
            "getPowerSaveModeTrigger" => {
                vec![Value::Int(self.global_int("automatic_power_save_mode", 0)?)]
            }
            "getLastShutdownReason" | "getLastSleepReason" => vec![Value::Int(0)],
            "getPowerSaveState" => vec![typed_null()],
            "setPowerSaveModeEnabled" => {
                self.require_any_permission(
                    "setPowerSaveModeEnabled",
                    &[PERMISSION_DEVICE_POWER, PERMISSION_POWER_SAVER],
                )?;
                let mode = args.first().and_then(Value::as_bool).unwrap_or(false);
                self.set_global_int("low_power", i32::from(mode))?;
                vec![Value::Bool(true)]
            }
            "setPowerModeChecked" | "setAdaptivePowerSaveEnabled" => {
                vec![Value::Bool(false)]
            }
            "setDynamicPowerSaveHint" => {
                self.require_permission("setDynamicPowerSaveHint", PERMISSION_POWER_SAVER)?;
                let hint = args.first().and_then(Value::as_bool).unwrap_or(false);
                let threshold = int_arg(args, 1);
                self.set_global_int("dynamic_power_savings_enabled", i32::from(hint))?;
                self.set_global_int("dynamic_power_savings_disable_threshold", threshold)?;
                vec![Value::Bool(true)]
            }
            "setBatteryDischargePrediction" => {
                self.require_any_permission(
                    "setBatteryDischargePrediction",
                    &[PERMISSION_BATTERY_PREDICTION, PERMISSION_DEVICE_POWER],
                )?;
                let duration = args.first().and_then(Value::as_parcelable);
                let Some(duration) = duration else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "time remaining must not be null",
                    ));
                };
                let seconds = duration.field(0).and_then(Value::as_long).unwrap_or(-1);
                let nanos = duration.field(1).and_then(Value::as_int).unwrap_or(-1);
                if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        "time remaining must be a non-negative duration",
                    ));
                }
                let personalized = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.charging {
                        return Err(ServiceError::android(
                            EX_ILLEGAL_STATE,
                            "Device is currently charging",
                        ));
                    }
                    state.discharge_prediction = Some((seconds, nanos));
                    state.discharge_prediction_personalized = personalized;
                }
                self.pending_broadcasts.push(IntentFacts {
                    action: Some(ACTION_ENHANCED_DISCHARGE_PREDICTION_CHANGED.to_string()),
                    flags: FLAG_RECEIVER_REGISTERED_ONLY,
                    ..IntentFacts::default()
                });
                Vec::new()
            }
            "getBatteryDischargePrediction" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !state.battery_present || state.charging {
                    vec![typed_null()]
                } else {
                    let (seconds, nanos) =
                        state.discharge_prediction.unwrap_or(DEFAULT_DISCHARGE_PREDICTION);
                    vec![Value::TypedObject(Parcelable::ordered(
                        "android.os.ParcelDuration",
                        vec![Value::Long(seconds), Value::Int(nanos)],
                    ))]
                }
            }
            "isBatteryDischargePredictionPersonalized" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Bool(state.discharge_prediction_personalized)]
            }
            "reboot" | "rebootSafeMode" => {
                self.require_permission(method.name.as_str(), PERMISSION_REBOOT)?;
                return Err(unsupported(interface, method));
            }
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
        Ok(CallResult { reply, deliveries })
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refs
            .drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refs
            .drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.wake_lock_callbacks.clear();
        state.held_wake_locks.clear();
        state.refs.release_all()
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        std::mem::take(&mut self.pending_broadcasts)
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
/// `RestrictionsManager` on every device (the service always exists). Raydo
/// published none, so `getSystemService("restrictions")` returned null and
/// `com.tailscale.ipn`'s `App.initializeApp` died calling `.getClass()` on it
/// before its UI could start.
///
/// There is no device-owner/MDM on Raydo, which is exactly the state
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
        _data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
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
// ILocaleManager ("locale")
// ---------------------------------------------------------------------------

/// Descriptor of `android.app.ILocaleManager`.
pub const LOCALE_DESCRIPTOR: &str = "android.app.ILocaleManager";
const LOCALE_SET_APPLICATION_LOCALES: u32 = 1;
const LOCALE_GET_APPLICATION_LOCALES: u32 = 2;
const LOCALE_GET_SYSTEM_LOCALES: u32 = 3;
const LOCALE_SET_OVERRIDE_LOCALE_CONFIG: u32 = 4;
const LOCALE_GET_OVERRIDE_LOCALE_CONFIG: u32 = 5;
const LOCALE_SYSTEM_LOCALES: &str = "en-US";
const LOCALE_PERMISSION_CHANGE_CONFIGURATION: &str = "android.permission.CHANGE_CONFIGURATION";
const LOCALE_PERMISSION_READ_APP_SPECIFIC: &str = "android.permission.READ_APP_SPECIFIC_LOCALES";
const LOCALE_PERMISSION_SET_APP_SPECIFIC: &str = "android.permission.SET_APP_SPECIFIC_LOCALECONFIG";
const LOCALE_ACTION_CHANGED: &str = "android.intent.action.LOCALE_CHANGED";
const LOCALE_ACTION_APPLICATION_CHANGED: &str = "android.intent.action.APPLICATION_LOCALE_CHANGED";
const LOCALE_EXTRA_PACKAGE_NAME: &str = "android.intent.extra.PACKAGE_NAME";
const LOCALE_EXTRA_LOCALE_LIST: &str = "android.intent.extra.LOCALE_LIST";
const LOCALE_RECEIVER_INCLUDE_BACKGROUND: i32 = 0x0100_0000;
const LOCALE_RECEIVER_FOREGROUND: i32 = 0x1000_0000;
const LOCALE_RECEIVER_VISIBLE_TO_INSTANT_APPS: i32 = 0x0020_0000;

/// File name of the persisted per-app locale and override config state.
pub const LOCALE_STATE_FILE_NAME: &str = ".raydo-app-locales.json";

/// Per-app locale choices and override `LocaleConfig`s of one session.
#[derive(Default)]
pub struct LocaleState {
    application_locales: HashMap<(String, i32), String>,
    override_configs: HashMap<(String, i32), (i32, Option<String>)>,
    pending: Vec<String>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    persist_path: Option<PathBuf>,
}

impl std::fmt::Debug for LocaleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocaleState")
            .field("application_locales", &self.application_locales)
            .field("override_configs", &self.override_configs)
            .field("pending", &self.pending)
            .field("persist_path", &self.persist_path)
            .finish()
    }
}

impl LocaleState {
    /// An empty locale state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Load persisted locale state and write later mutations back to `path`.
    pub fn attach_state_file(&mut self, path: PathBuf) -> std::io::Result<()> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("locale state {} is not JSON: {error}", path.display()),
                    )
                })?;
                let mut application_locales = HashMap::new();
                if let Some(items) = doc
                    .get("application_locales")
                    .and_then(serde_json::Value::as_array)
                {
                    for item in items {
                        let Some(package) = item.get("package").and_then(serde_json::Value::as_str)
                        else {
                            continue;
                        };
                        let Some(tags) = item.get("tags").and_then(serde_json::Value::as_str)
                        else {
                            continue;
                        };
                        if tags.is_empty() {
                            continue;
                        }
                        let user = item
                            .get("user")
                            .and_then(serde_json::Value::as_i64)
                            .and_then(|value| i32::try_from(value).ok())
                            .unwrap_or(0);
                        application_locales.insert((package.to_string(), user), tags.to_string());
                    }
                }
                let mut override_configs = HashMap::new();
                if let Some(items) = doc
                    .get("override_configs")
                    .and_then(serde_json::Value::as_array)
                {
                    for item in items {
                        let Some(package) = item.get("package").and_then(serde_json::Value::as_str)
                        else {
                            continue;
                        };
                        let status = item
                            .get("status")
                            .and_then(serde_json::Value::as_i64)
                            .and_then(|value| i32::try_from(value).ok())
                            .unwrap_or(0);
                        let tags = item
                            .get("tags")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string);
                        let user = item
                            .get("user")
                            .and_then(serde_json::Value::as_i64)
                            .and_then(|value| i32::try_from(value).ok())
                            .unwrap_or(0);
                        override_configs.insert((package.to_string(), user), (status, tags));
                    }
                }
                self.application_locales = application_locales;
                self.override_configs = override_configs;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.persist_path = Some(path);
        Ok(())
    }

    fn persist_state(&self) {
        let Some(path) = self.persist_path.as_deref() else {
            return;
        };
        let application_locales: Vec<serde_json::Value> = self
            .application_locales
            .iter()
            .map(|((package, user), tags)| {
                serde_json::json!({"package": package, "user": user, "tags": tags})
            })
            .collect();
        let override_configs: Vec<serde_json::Value> = self
            .override_configs
            .iter()
            .map(|((package, user), (status, tags))| {
                serde_json::json!({
                    "package": package,
                    "user": user,
                    "status": status,
                    "tags": tags,
                })
            })
            .collect();
        let doc = serde_json::json!({
            "application_locales": application_locales,
            "override_configs": override_configs,
        });
        if let Ok(bytes) = serde_json::to_vec(&doc) {
            if let Err(error) = std::fs::write(path, bytes) {
                eprintln!("raydo: write locale state {}: {error}", path.display());
            }
        }
    }

    /// Set the callback that wakes the launcher for a pending locale change.
    pub fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
    }

    /// The stored app-specific locale list of `package` for `user`.
    #[must_use]
    pub fn application_locales(&self, package: &str, user: i32) -> Option<&str> {
        self.application_locales
            .get(&(package.to_string(), user))
            .map(String::as_str)
    }

    /// Every stored app-specific locale list for user 0.
    #[must_use]
    pub fn all_app_locales(&self) -> Vec<(String, String)> {
        self.application_locales
            .iter()
            .filter(|((_, user), _)| *user == 0)
            .map(|((package, _), tags)| (package.clone(), tags.clone()))
            .collect()
    }

    /// Store a new app-specific locale list. Returns `true` when the effective
    /// stored list changed and the launcher must reconfigure the app.
    pub fn set_application_locales(&mut self, package: &str, user: i32, locales: String) -> bool {
        let key = (package.to_string(), user);
        let previous = self.application_locales.get(&key).cloned();
        if locales.is_empty() {
            if previous.is_none() {
                return false;
            }
            self.application_locales.remove(&key);
        } else {
            if previous.as_deref() == Some(locales.as_str()) {
                return false;
            }
            self.application_locales.insert(key, locales);
        }
        self.persist_state();
        if !self.pending.iter().any(|pending| pending == package) {
            self.pending.push(package.to_string());
        }
        if let Some(wake) = &self.wake {
            wake();
        }
        true
    }

    /// Drain the packages whose locale changed since the last call.
    pub fn take_pending(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    /// The stored override `LocaleConfig` of `package` for `user`.
    #[must_use]
    pub fn override_config(&self, package: &str, user: i32) -> Option<(i32, Option<String>)> {
        self.override_configs
            .get(&(package.to_string(), user))
            .cloned()
    }

    /// Store or remove an override `LocaleConfig`; an equal config is ignored.
    pub fn set_override_config(
        &mut self,
        package: &str,
        user: i32,
        config: Option<(i32, Option<String>)>,
    ) {
        let key = (package.to_string(), user);
        match config {
            None => {
                if self.override_configs.remove(&key).is_some() {
                    self.persist_state();
                }
            }
            Some(new) => {
                if self.override_configs.get(&key) == Some(&new) {
                    return;
                }
                self.override_configs.insert(key, new);
                self.persist_state();
            }
        }
    }
}

/// `android.app.ILocaleManager`: per-app locale choices, override configs and
/// the AOSP permission and broadcast rules.
pub struct LocaleService {
    state: Arc<Mutex<LocaleState>>,
    pms: Arc<Mutex<PmsState>>,
    permissions: Arc<Mutex<PermissionStore>>,
    wms: Arc<Mutex<WmsState>>,
    pending_broadcasts: Vec<HostBroadcast>,
}

impl std::fmt::Debug for LocaleService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocaleService")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl LocaleService {
    /// New handler over the session's shared locale, package, permission and
    /// window states.
    #[must_use]
    pub fn with_deps(
        state: Arc<Mutex<LocaleState>>,
        pms: Arc<Mutex<PmsState>>,
        permissions: Arc<Mutex<PermissionStore>>,
        wms: Arc<Mutex<WmsState>>,
    ) -> Self {
        Self {
            state,
            pms,
            permissions,
            wms,
            pending_broadcasts: Vec::new(),
        }
    }

    fn package_uid(&self, package: &str) -> Option<i32> {
        if package.is_empty() {
            return None;
        }
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lookup(Some(package))
            .map(|record| record.app.uid)
    }

    fn installer_package(&self, package: &str) -> Option<String> {
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lookup(Some(package))
            .and_then(|record| record.installer_package.clone())
    }

    fn has_permission(&self, uid: u32, permission: &str) -> bool {
        self.permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .check_uid_permission(uid, permission)
            == crate::permissions::PERMISSION_GRANTED
    }

    fn is_installer(&self, package: &str, calling_uid: u32) -> bool {
        let Some(installer) = self.installer_package(package) else {
            return false;
        };
        self.package_uid(&installer)
            .is_some_and(|uid| is_same_app(calling_uid, uid))
    }

    fn queue_locale_broadcasts(&mut self, package: &str, installer: Option<&str>, tags: &str) {
        let locale_list = Parcelable::ordered(
            "android.os.LocaleList",
            vec![Value::Str8(Some(tags.to_string()))],
        );
        let intent = |action: &str, flags: i32, target: Option<String>| {
            let mut intent = IntentFacts::action(action);
            intent.flags = flags;
            intent.package = target;
            intent.extras.insert(
                LOCALE_EXTRA_PACKAGE_NAME.to_string(),
                Extra::String(package.to_string()),
            );
            intent.extras.insert(
                LOCALE_EXTRA_LOCALE_LIST.to_string(),
                Extra::Parcelable(locale_list.clone()),
            );
            intent
        };
        self.pending_broadcasts.push(HostBroadcast {
            intent: intent(
                LOCALE_ACTION_CHANGED,
                LOCALE_RECEIVER_INCLUDE_BACKGROUND
                    | LOCALE_RECEIVER_FOREGROUND
                    | LOCALE_RECEIVER_VISIBLE_TO_INSTANT_APPS,
                Some(package.to_string()),
            ),
            required_permissions: Vec::new(),
        });
        if let Some(installer) = installer {
            self.pending_broadcasts.push(HostBroadcast {
                intent: intent(
                    LOCALE_ACTION_APPLICATION_CHANGED,
                    LOCALE_RECEIVER_INCLUDE_BACKGROUND | LOCALE_RECEIVER_FOREGROUND,
                    Some(installer.to_string()),
                ),
                required_permissions: Vec::new(),
            });
        }
        self.pending_broadcasts.push(HostBroadcast {
            intent: intent(
                LOCALE_ACTION_APPLICATION_CHANGED,
                LOCALE_RECEIVER_INCLUDE_BACKGROUND | LOCALE_RECEIVER_FOREGROUND,
                None,
            ),
            required_permissions: vec![LOCALE_PERMISSION_READ_APP_SPECIFIC.to_string()],
        });
    }
}

fn is_same_app(calling_uid: u32, target_uid: i32) -> bool {
    i32::try_from(calling_uid)
        .ok()
        .is_some_and(|uid| uid % 100_000 == target_uid % 100_000)
}

fn unknown_package_message(package: &str, user: i32) -> String {
    format!("Unknown package: {package} for user {user}")
}

fn permission_denied_message(call: &str, uid: u32, permission: &str) -> String {
    format!("{call}: Neither user {uid} nor current process has {permission}.")
}

impl ServiceObject for LocaleService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(unsupported(interface, method))
    }

    fn drain_protected_broadcasts(&mut self) -> Vec<HostBroadcast> {
        std::mem::take(&mut self.pending_broadcasts)
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != LOCALE_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            LOCALE_SET_APPLICATION_LOCALES => {
                let package = data.read_string16()?.unwrap_or_default();
                let user = data.read_int32()?;
                let locales = if data.read_int32()? != 0 {
                    data.read_string8()?.unwrap_or_default()
                } else {
                    String::new()
                };
                let _from_delegate = data.read_bool()?;
                let Some(target_uid) = self.package_uid(&package).filter(|_| user == 0) else {
                    write_exception(
                        reply,
                        EX_ILLEGAL_ARGUMENT,
                        &unknown_package_message(&package, user),
                    )?;
                    return Ok(true);
                };
                let calling_uid = raydo_parcel::calling_uid();
                if !is_same_app(calling_uid, target_uid)
                    && !self.has_permission(calling_uid, LOCALE_PERMISSION_CHANGE_CONFIGURATION)
                {
                    write_exception(
                        reply,
                        EX_SECURITY,
                        &permission_denied_message(
                            "setApplicationLocales",
                            calling_uid,
                            LOCALE_PERMISSION_CHANGE_CONFIGURATION,
                        ),
                    )?;
                    return Ok(true);
                }
                let changed = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_application_locales(&package, user, locales.clone());
                if changed {
                    let app_locale = if locales.is_empty() {
                        None
                    } else {
                        Some(locales.clone())
                    };
                    self.wms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .set_app_locale(&package, app_locale);
                    let installer = self.installer_package(&package);
                    self.queue_locale_broadcasts(&package, installer.as_deref(), &locales);
                }
                write_no_exception(reply);
                Ok(true)
            }
            LOCALE_GET_APPLICATION_LOCALES => {
                let package = data.read_string16()?.unwrap_or_default();
                let user = data.read_int32()?;
                let Some(target_uid) = self.package_uid(&package).filter(|_| user == 0) else {
                    write_exception(
                        reply,
                        EX_ILLEGAL_ARGUMENT,
                        &unknown_package_message(&package, user),
                    )?;
                    return Ok(true);
                };
                let calling_uid = raydo_parcel::calling_uid();
                let allowed = is_same_app(calling_uid, target_uid)
                    || self.is_installer(&package, calling_uid)
                    || self.has_permission(calling_uid, LOCALE_PERMISSION_READ_APP_SPECIFIC);
                if !allowed {
                    write_exception(
                        reply,
                        EX_SECURITY,
                        &permission_denied_message(
                            "getApplicationLocales",
                            calling_uid,
                            LOCALE_PERMISSION_READ_APP_SPECIFIC,
                        ),
                    )?;
                    return Ok(true);
                }
                let locales = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .application_locales(&package, user)
                    .unwrap_or("")
                    .to_string();
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_string8(&locales)?;
                Ok(true)
            }
            LOCALE_GET_SYSTEM_LOCALES => {
                let locales = self
                    .wms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .locale()
                    .unwrap_or(LOCALE_SYSTEM_LOCALES)
                    .to_string();
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_string8(&locales)?;
                Ok(true)
            }
            LOCALE_SET_OVERRIDE_LOCALE_CONFIG => {
                let package = data.read_string16()?.unwrap_or_default();
                let user = data.read_int32()?;
                let config = if data.read_int32()? != 0 {
                    let status = data.read_int32()?;
                    let locales = if data.read_int32()? != 0 {
                        data.read_string8()?
                    } else {
                        None
                    };
                    Some((status, locales))
                } else {
                    None
                };
                let Some(target_uid) = self.package_uid(&package).filter(|_| user == 0) else {
                    write_exception(
                        reply,
                        EX_ILLEGAL_ARGUMENT,
                        &unknown_package_message(&package, user),
                    )?;
                    return Ok(true);
                };
                let calling_uid = raydo_parcel::calling_uid();
                if !is_same_app(calling_uid, target_uid)
                    && !self.has_permission(calling_uid, LOCALE_PERMISSION_SET_APP_SPECIFIC)
                {
                    write_exception(
                        reply,
                        EX_SECURITY,
                        &permission_denied_message(
                            "setOverrideLocaleConfig",
                            calling_uid,
                            LOCALE_PERMISSION_SET_APP_SPECIFIC,
                        ),
                    )?;
                    return Ok(true);
                }
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_override_config(&package, user, config);
                write_no_exception(reply);
                Ok(true)
            }
            LOCALE_GET_OVERRIDE_LOCALE_CONFIG => {
                let package = data.read_string16()?.unwrap_or_default();
                let user = data.read_int32()?;
                let config = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .override_config(&package, user);
                write_no_exception(reply);
                if let Some((status, locales)) = config {
                    reply.write_int32(1);
                    reply.write_int32(status);
                    match locales {
                        Some(tags) => {
                            reply.write_int32(1);
                            reply.write_string8(&tags)?;
                        }
                        None => reply.write_int32(0),
                    }
                } else {
                    reply.write_int32(0);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

// ---------------------------------------------------------------------------
// IDeviceIdleController ("deviceidle")
// ---------------------------------------------------------------------------

/// Descriptor of `android.os.IDeviceIdleController`.
pub const DEVICEIDLE_DESCRIPTOR: &str = "android.os.IDeviceIdleController";
const DEVICEIDLE_ADD_POWER_SAVE_WHITELIST_APP: u32 = 1;
const DEVICEIDLE_ADD_POWER_SAVE_WHITELIST_APPS: u32 = 2;
const DEVICEIDLE_REMOVE_POWER_SAVE_WHITELIST_APP: u32 = 3;
const DEVICEIDLE_REMOVE_SYSTEM_POWER_WHITELIST_APP: u32 = 4;
const DEVICEIDLE_RESTORE_SYSTEM_POWER_WHITELIST_APP: u32 = 5;
const DEVICEIDLE_GET_REMOVED_SYSTEM_POWER_WHITELIST_APPS: u32 = 6;
const DEVICEIDLE_GET_SYSTEM_POWER_WHITELIST_EXCEPT_IDLE: u32 = 7;
const DEVICEIDLE_GET_SYSTEM_POWER_WHITELIST: u32 = 8;
const DEVICEIDLE_GET_USER_POWER_WHITELIST: u32 = 9;
const DEVICEIDLE_GET_FULL_POWER_WHITELIST_EXCEPT_IDLE: u32 = 10;
const DEVICEIDLE_GET_FULL_POWER_WHITELIST: u32 = 11;
const DEVICEIDLE_GET_APP_ID_WHITELIST_EXCEPT_IDLE: u32 = 12;
const DEVICEIDLE_GET_APP_ID_WHITELIST: u32 = 13;
const DEVICEIDLE_GET_APP_ID_USER_WHITELIST: u32 = 14;
const DEVICEIDLE_GET_APP_ID_TEMP_WHITELIST: u32 = 15;
const DEVICEIDLE_IS_POWER_SAVE_WHITELIST_EXCEPT_IDLE_APP: u32 = 16;
const DEVICEIDLE_IS_POWER_SAVE_WHITELIST_APP: u32 = 17;
const DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP: u32 = 18;
const DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP_FOR_MMS: u32 = 19;
const DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP_FOR_SMS: u32 = 20;
const DEVICEIDLE_WHITELIST_APP_TEMPORARILY: u32 = 21;
const DEVICEIDLE_EXIT_IDLE: u32 = 22;
const DEVICEIDLE_SET_PRE_IDLE_TIMEOUT_MODE: u32 = 23;
const DEVICEIDLE_RESET_PRE_IDLE_TIMEOUT_MODE: u32 = 24;

/// `android.os.IDeviceIdleController`: a fresh device with no power-save
/// whitelist entries and no idle restriction active.
#[derive(Debug, Default)]
pub struct DeviceIdleService;

impl DeviceIdleService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for DeviceIdleService {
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
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != DEVICEIDLE_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            DEVICEIDLE_GET_REMOVED_SYSTEM_POWER_WHITELIST_APPS
            | DEVICEIDLE_GET_SYSTEM_POWER_WHITELIST_EXCEPT_IDLE
            | DEVICEIDLE_GET_SYSTEM_POWER_WHITELIST
            | DEVICEIDLE_GET_USER_POWER_WHITELIST
            | DEVICEIDLE_GET_FULL_POWER_WHITELIST_EXCEPT_IDLE
            | DEVICEIDLE_GET_FULL_POWER_WHITELIST => {
                crate::exception::write_no_exception(reply);
                reply.write_string16_array(Some(&[]))?;
                Ok(true)
            }
            DEVICEIDLE_GET_APP_ID_WHITELIST_EXCEPT_IDLE
            | DEVICEIDLE_GET_APP_ID_WHITELIST
            | DEVICEIDLE_GET_APP_ID_USER_WHITELIST
            | DEVICEIDLE_GET_APP_ID_TEMP_WHITELIST => {
                crate::exception::write_no_exception(reply);
                reply.write_int32_array(Some(&[]))?;
                Ok(true)
            }
            DEVICEIDLE_IS_POWER_SAVE_WHITELIST_EXCEPT_IDLE_APP
            | DEVICEIDLE_IS_POWER_SAVE_WHITELIST_APP => {
                let _ = data.read_string16_lenient();
                crate::exception::write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            DEVICEIDLE_ADD_POWER_SAVE_WHITELIST_APP
            | DEVICEIDLE_ADD_POWER_SAVE_WHITELIST_APPS
            | DEVICEIDLE_REMOVE_POWER_SAVE_WHITELIST_APP
            | DEVICEIDLE_REMOVE_SYSTEM_POWER_WHITELIST_APP
            | DEVICEIDLE_RESTORE_SYSTEM_POWER_WHITELIST_APP
            | DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP
            | DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP_FOR_MMS
            | DEVICEIDLE_ADD_POWER_SAVE_TEMP_WHITELIST_APP_FOR_SMS
            | DEVICEIDLE_WHITELIST_APP_TEMPORARILY
            | DEVICEIDLE_EXIT_IDLE
            | DEVICEIDLE_SET_PRE_IDLE_TIMEOUT_MODE
            | DEVICEIDLE_RESET_PRE_IDLE_TIMEOUT_MODE => {
                crate::exception::write_exception(
                    reply,
                    crate::exception::EX_UNSUPPORTED_OPERATION,
                    "device idle whitelist and mode changes are not supported on Raydo",
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// Descriptor of `android.os.IDeviceIdentifiersPolicyService`.
pub const DEVICE_IDENTIFIERS_DESCRIPTOR: &str = "android.os.IDeviceIdentifiersPolicyService";
const DEVICE_IDENTIFIERS_GET_SERIAL: u32 = 1;
const DEVICE_IDENTIFIERS_GET_SERIAL_FOR_PACKAGE: u32 = 2;
const DEVICE_IDENTIFIERS_UNKNOWN: &str = "unknown";

/// `android.os.IDeviceIdentifiersPolicyService`: no app on Raydo holds the
/// privileged `READ_PRIVILEGED_PHONE_STATE` permission, so every serial query
/// answers `Build.UNKNOWN` (`"unknown"`) exactly like stock Android.
#[derive(Debug, Default)]
pub struct DeviceIdentifiersService;

impl DeviceIdentifiersService {
    /// New handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl ServiceObject for DeviceIdentifiersService {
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
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != DEVICE_IDENTIFIERS_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            DEVICE_IDENTIFIERS_GET_SERIAL => {
                crate::exception::write_no_exception(reply);
                reply.write_string16_opt(Some(DEVICE_IDENTIFIERS_UNKNOWN))?;
                Ok(true)
            }
            DEVICE_IDENTIFIERS_GET_SERIAL_FOR_PACKAGE => {
                let _ = data.read_string16_lenient();
                let _ = data.read_string16_lenient();
                crate::exception::write_no_exception(reply);
                reply.write_string16_opt(Some(DEVICE_IDENTIFIERS_UNKNOWN))?;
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
/// answer now); Raydo has no geocoder provider and no network to reach one.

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
        _data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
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
                    "trust mutation/listener registration is not supported on Raydo",
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// `appwidget`: a device whose home screen holds no widget.
///
/// Raydo has no widget host, so no widget id was ever allocated and every
/// per-id or per-provider lookup has AOSP's "nothing placed" answer.
/// `notifyAppWidgetViewDataChanged` with a null or empty id array is AOSP's
/// early-return no-op; any non-empty id list stays unsupported, as do
/// allocating, binding, pinning, updating and listening.
/// `getInstalledProvidersForProfile` answers from the installed packages'
/// manifest receivers that declare `ACTION_APPWIDGET_UPDATE` and the
/// `android.appwidget.provider` metadata resource.
#[derive(Debug, Default)]
pub struct AppWidgetService {
    pms: Option<Arc<Mutex<PmsState>>>,
}

impl AppWidgetService {
    /// Answer widget provider queries from the Session's package table.
    #[must_use]
    pub fn with_pms(pms: Arc<Mutex<PmsState>>) -> Self {
        Self { pms: Some(pms) }
    }
}

fn manifest_label(
    label: Option<&String>,
    label_ref: Option<u32>,
    resources: Option<&raydo_apk::ResourceTable>,
) -> Option<String> {
    if let Some(text) = label {
        return Some(text.clone());
    }
    resources?.resolve_string(label_ref?)
}

fn widget_dimension(node: &raydo_apk::XmlNode, name: &str) -> Option<i32> {
    let attribute = node.attribute(name)?;
    Some(match &attribute.value {
        raydo_apk::TypedValue::Dimension { raw, .. } => *raw as i32,
        raydo_apk::TypedValue::IntDec(value) => *value,
        raydo_apk::TypedValue::IntHex(value) => *value as i32,
        raydo_apk::TypedValue::Reference(value) | raydo_apk::TypedValue::Attribute(value) => {
            *value as i32
        }
        raydo_apk::TypedValue::ColorArgb8(value)
        | raydo_apk::TypedValue::ColorRgb8(value)
        | raydo_apk::TypedValue::ColorArgb4(value)
        | raydo_apk::TypedValue::ColorRgb4(value) => *value as i32,
        raydo_apk::TypedValue::Boolean(value) => i32::from(*value),
        raydo_apk::TypedValue::Unknown { data, .. } => *data as i32,
        _ => 0,
    })
}

fn widget_int(
    node: &raydo_apk::XmlNode,
    name: &str,
    default: i32,
    resources: Option<&raydo_apk::ResourceTable>,
) -> i32 {
    let Some(attribute) = node.attribute(name) else {
        return default;
    };
    match &attribute.value {
        raydo_apk::TypedValue::IntDec(value) => *value,
        raydo_apk::TypedValue::IntHex(value) => *value as i32,
        raydo_apk::TypedValue::Boolean(value) => {
            if *value {
                -1
            } else {
                0
            }
        }
        raydo_apk::TypedValue::ColorArgb8(value)
        | raydo_apk::TypedValue::ColorRgb8(value)
        | raydo_apk::TypedValue::ColorArgb4(value)
        | raydo_apk::TypedValue::ColorRgb4(value) => *value as i32,
        raydo_apk::TypedValue::Unknown { data, .. } => *data as i32,
        raydo_apk::TypedValue::Reference(id) => match resources
            .and_then(|table| table.resolve_value(*id))
        {
            Some(raydo_apk::ResValue::IntDec(value)) => *value,
            Some(raydo_apk::ResValue::IntHex(value)) => *value as i32,
            Some(raydo_apk::ResValue::Color(value)) => *value as i32,
            Some(raydo_apk::ResValue::Boolean(value)) => i32::from(*value),
            _ => default,
        },
        _ => default,
    }
}

fn widget_resource(node: &raydo_apk::XmlNode, name: &str, default: i32) -> i32 {
    match node.attribute(name).map(|attribute| &attribute.value) {
        Some(raydo_apk::TypedValue::Reference(id)) => *id as i32,
        _ => default,
    }
}

fn widget_string(
    node: &raydo_apk::XmlNode,
    name: &str,
    resources: Option<&raydo_apk::ResourceTable>,
) -> Option<String> {
    let attribute = node.attribute(name)?;
    match &attribute.value {
        raydo_apk::TypedValue::String(text) => Some(text.clone()),
        raydo_apk::TypedValue::Reference(id) => {
            resources.and_then(|table| table.resolve_string(*id))
        }
        _ => attribute.raw_value.clone(),
    }
}

fn appwidget_provider_info(
    root: &raydo_apk::XmlNode,
    resources: Option<&raydo_apk::ResourceTable>,
    package: &str,
    receiver_class: &str,
    receiver_info: &crate::pms::ActivityInfo,
    app: &crate::pms::AppInfo,
    label: &str,
) -> Option<Parcelable> {
    if root.name != "appwidget-provider" {
        return None;
    }
    let min_width = widget_dimension(root, "minWidth").unwrap_or(0);
    let min_height = widget_dimension(root, "minHeight").unwrap_or(0);
    let min_resize_width = widget_dimension(root, "minResizeWidth").unwrap_or(min_width);
    let min_resize_height = widget_dimension(root, "minResizeHeight").unwrap_or(min_height);
    let max_resize_width = widget_dimension(root, "maxResizeWidth").unwrap_or(0);
    let max_resize_height = widget_dimension(root, "maxResizeHeight").unwrap_or(0);
    let target_cell_width = widget_int(root, "targetCellWidth", 0, resources);
    let target_cell_height = widget_int(root, "targetCellHeight", 0, resources);
    let update_period_millis = widget_int(root, "updatePeriodMillis", 0, resources);
    let initial_layout = widget_resource(root, "initialLayout", 0);
    let initial_keyguard_layout = widget_resource(root, "initialKeyguardLayout", 0);
    let configure = widget_string(root, "configure", resources)
        .map(|raw| {
            let class = if raw.starts_with('.') {
                format!("{package}{raw}")
            } else {
                raw
            };
            Value::TypedObject(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.to_string())),
                    Value::Str(Some(class)),
                ],
            ))
        })
        .unwrap_or(Value::TypedObject(Parcelable::Null));
    let preview_image = widget_resource(root, "previewImage", 0);
    let preview_layout = widget_resource(root, "previewLayout", 0);
    let auto_advance_view_id = widget_resource(root, "autoAdvanceViewId", -1);
    let resize_mode = widget_int(root, "resizeMode", 0, resources);
    let widget_category = widget_int(root, "widgetCategory", 1, resources);
    let widget_features = widget_int(root, "widgetFeatures", 0, resources);
    let description_res = widget_resource(root, "description", 0);
    Some(Parcelable::ordered(
        "android.appwidget.AppWidgetProviderInfo",
        vec![
            Value::TypedObject(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.to_string())),
                    Value::Str(Some(receiver_class.to_string())),
                ],
            )),
            Value::Int(min_width),
            Value::Int(min_height),
            Value::Int(min_resize_width),
            Value::Int(min_resize_height),
            Value::Int(max_resize_width),
            Value::Int(max_resize_height),
            Value::Int(target_cell_width),
            Value::Int(target_cell_height),
            Value::Int(update_period_millis),
            Value::Int(initial_layout),
            Value::Int(initial_keyguard_layout),
            configure,
            Value::Str(Some(label.to_string())),
            Value::Int(0),
            Value::Int(preview_image),
            Value::Int(preview_layout),
            Value::Int(auto_advance_view_id),
            Value::Int(resize_mode),
            Value::Int(widget_category),
            Value::TypedObject(
                receiver_info.to_parcelable_with_flags(app, crate::pms::GET_META_DATA),
            ),
            Value::Int(widget_features),
            Value::Int(description_res),
            Value::Bool(false),
        ],
    ))
}

fn partial_appwidget_provider_info(
    package: &str,
    receiver_class: &str,
    receiver_info: &crate::pms::ActivityInfo,
    app: &crate::pms::AppInfo,
) -> Parcelable {
    let mut values = vec![Value::TypedObject(Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.to_string())),
            Value::Str(Some(receiver_class.to_string())),
        ],
    ))];
    values.extend((0..11).map(|_| Value::Int(0)));
    values.push(Value::TypedObject(Parcelable::Null));
    values.push(Value::Str(None));
    values.extend((0..6).map(|_| Value::Int(0)));
    values.push(Value::TypedObject(
        receiver_info.to_parcelable_with_flags(app, crate::pms::GET_META_DATA),
    ));
    values.extend((0..2).map(|_| Value::Int(0)));
    values.push(Value::Bool(false));
    Parcelable::ordered("android.appwidget.AppWidgetProviderInfo", values)
}

pub(crate) fn app_widget_providers_from_apk(
    manifest: &raydo_apk::manifest::Manifest,
    apk: &raydo_apk::Apk,
    app: &crate::pms::AppInfo,
) -> Vec<crate::pms::WidgetProvider> {
    let resources = apk.resources().ok().flatten();
    let app_label = manifest_label(
        manifest.application.label.as_ref(),
        manifest.application.label_ref,
        resources.as_ref(),
    );
    let mut providers = Vec::new();
    for receiver in &manifest.receivers {
        if !receiver
            .intent_filters
            .iter()
            .any(|filter| filter.has_action("android.appwidget.action.APPWIDGET_UPDATE"))
        {
            continue;
        }
        let Some(resource_id) = receiver.meta_data.iter().find_map(|entry| {
            if entry.name != "android.appwidget.provider" {
                return None;
            }
            match entry.value {
                raydo_apk::manifest::MetaDataValue::Reference(id) if id != 0 => Some(id),
                _ => None,
            }
        }) else {
            continue;
        };
        let class = raydo_apk::manifest::fq_name(&manifest.package, &receiver.name);
        let label_spec = crate::pms::LabelSpec::from_parts(receiver.label.as_ref(), receiver.label_ref);
        let receiver_info = crate::pms::ActivityInfo {
            name: class.clone(),
            package_name: manifest.package.clone(),
            launch_mode: 0,
            document_launch_mode: 0,
            declared: Default::default(),
            max_recents: 0,
            flags: 0,
            theme: receiver.theme.unwrap_or(0) as i32,
            label_res: label_spec.res,
            non_localized_label: label_spec.literal,
            exported: receiver.exported.unwrap_or(!receiver.intent_filters.is_empty()),
            parent_activity_name: String::new(),
            meta_data: receiver.meta_data.clone(),
        };
        let label = manifest_label(
            receiver.label.as_ref(),
            receiver.label_ref,
            resources.as_ref(),
        )
        .or_else(|| app_label.clone())
        .unwrap_or_else(|| manifest.package.clone());
        let info = resources
            .as_ref()
            .and_then(|table| table.resolve_value(resource_id))
            .and_then(|value| match value {
                raydo_apk::ResValue::String(path) => Some(path.clone()),
                _ => None,
            })
            .and_then(|path| apk.entry_bytes(&path))
            .and_then(|bytes| raydo_apk::axml::parse(&bytes).ok())
            .and_then(|document| {
                appwidget_provider_info(
                    &document.root,
                    resources.as_ref(),
                    &manifest.package,
                    &class,
                    &receiver_info,
                    app,
                    &label,
                )
            })
            .unwrap_or_else(|| {
                partial_appwidget_provider_info(&manifest.package, &class, &receiver_info, app)
            });
        let category = info.field(19).and_then(Value::as_int).unwrap_or(0);
        providers.push(crate::pms::WidgetProvider {
            package: manifest.package.clone(),
            component: class,
            category,
            info,
        });
    }
    providers
}

impl ServiceObject for AppWidgetService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if method.name == "notifyAppWidgetViewDataChanged" {
            let empty_ids = match args.get(1) {
                Some(Value::IntArray(None)) => true,
                Some(Value::IntArray(Some(ids))) => ids.is_empty(),
                _ => false,
            };
            if !empty_ids {
                return Err(unsupported(interface, method));
            }
            return Ok(CallResult {
                reply: Vec::new(),
                deliveries: Vec::new(),
            });
        }
        if method.name == "notifyProviderInheritance" {
            notify_provider_inheritance(self.pms.as_ref(), args)?;
            return Ok(CallResult {
                reply: Vec::new(),
                deliveries: Vec::new(),
            });
        }
        if method.name == "getInstalledProvidersForProfile" {
            let [Value::Int(category_filter), Value::Int(profile_id), Value::Str(package)] = args
            else {
                return Err(ServiceError::BadRequest {
                    interface: interface.to_string(),
                    method: method.name.clone(),
                    detail:
                        "getInstalledProvidersForProfile expects (int categoryFilter, int profileId, String packageName)"
                            .into(),
                });
            };
            if *profile_id != 0 {
                return Ok(CallResult {
                    reply: vec![Value::TypedObject(Parcelable::Null)],
                    deliveries: Vec::new(),
                });
            }
            let items = match self.pms.as_ref() {
                Some(pms) => {
                    let state = pms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut items = Vec::new();
                    for record in &state.packages {
                        for provider in &record.widget_providers {
                            if package
                                .as_deref()
                                .is_some_and(|name| name != provider.package)
                            {
                                continue;
                            }
                            if (*category_filter & provider.category) == 0 {
                                continue;
                            }
                            if !state.is_component_enabled(&provider.package, &provider.component)
                            {
                                continue;
                            }
                            items.push(Value::Parcelable(provider.info.clone()));
                        }
                    }
                    items
                }
                None => Vec::new(),
            };
            return Ok(CallResult {
                reply: vec![Value::TypedObject(crate::parcelable::parceled_list_of(items))],
                deliveries: Vec::new(),
            });
        }
        let reply = match method.name.as_str() {
            "getAppWidgetIds" => Value::IntArray(Some(Vec::new())),
            "getAppWidgetInfo" => Value::TypedObject(Parcelable::Null),
            "getAppWidgetOptions" => {
                Value::TypedObject(crate::value::Bundle::new().parcelable())
            }
            "isRequestPinAppWidgetSupported" => Value::Bool(false),
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply: vec![reply],
            deliveries: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_aidl::lookup_by_name;
    use raydo_parcel::Parcel;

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
        let package = format!("com.raydo.volume.{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("raydo-extras-volume-{}", std::process::id()));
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
        let unprovisioned = format!("com.raydo.unprovisioned.{}", std::process::id());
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

    struct CallingGuard;

    impl CallingGuard {
        fn enter(uid: u32, pid: i32) -> Self {
            raydo_parcel::registry::push_calling_identity(uid, pid);
            Self
        }
    }

    impl Drop for CallingGuard {
        fn drop(&mut self) {
            let _ = raydo_parcel::registry::pop_calling_identity();
        }
    }

    fn pms_with_uid_packages(entries: &[(i32, &str)]) -> Arc<Mutex<crate::pms::PmsState>> {
        let mut pms = crate::pms::PmsState::new();
        pms.uid_packages = entries
            .iter()
            .map(|(uid, package)| (*uid, (*package).to_string()))
            .collect();
        Arc::new(Mutex::new(pms))
    }

    fn create_storage_view(root: &Path, label: &str, package: &str) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let view = root.join(label);
        for dir in [
            view.clone(),
            view.join("Android"),
            view.join("Android/data"),
            view.join("Android/data").join(package),
        ] {
            std::fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        for leaf in ["files", "cache"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(view.join("Android/data").join(package).join(leaf))
                .unwrap();
        }
        view
    }

    fn test_key() -> String {
        format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn assert_no_host_path(error: &ServiceError, forbidden: &[String]) {
        let message = error.exception_message();
        let display = error.to_string();
        let debug = format!("{error:?}");
        for path in forbidden {
            assert!(!message.contains(path), "message leaked {path}: {message}");
            assert!(!display.contains(path), "display leaked {path}: {display}");
            assert!(!debug.contains(path), "debug leaked {path}: {debug}");
        }
    }

    #[test]
    fn storage_mkdirs_and_fixup_authenticate_single_package_and_reject_links() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let key = test_key();
        let package = format!("com.raydo.storage.{key}");
        let other = format!("com.raydo.other.{key}");
        let root = std::env::temp_dir().join(format!("raydo-extras-storage-{key}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .unwrap();
        let view = create_storage_view(&root, "view", &package);
        let package_dir = view.join("Android/data").join(&package);
        let outside = root.join("outside");
        std::fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        register_storage_view(&package, &view);
        let pms = pms_with_uid_packages(&[(10192, &package)]);
        let mut service = StorageService::with_pms(pms);
        let iface = "android.os.storage.IStorageManager";
        let _guard = CallingGuard::enter(10192, 2);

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
                "/storage/emulated/0/Android/data/com.raydo.storage/../files",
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
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY, "{error}");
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
    fn storage_cross_package_calls_are_denied_with_two_registered_packages() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let key = test_key();
        let package_a = format!("com.raydo.storage-a.{key}");
        let package_b = format!("com.raydo.storage-b.{key}");
        let root = std::env::temp_dir().join(format!("raydo-extras-storage-pair-{key}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .unwrap();
        let view_a = create_storage_view(&root, "view-a", &package_a);
        let view_b = create_storage_view(&root, "view-b", &package_b);
        register_storage_view(&package_a, &view_a);
        register_storage_view(&package_b, &view_b);
        let pms = pms_with_uid_packages(&[(10192, &package_a), (10193, &package_b)]);
        let mut service = StorageService::with_pms(pms);
        let iface = "android.os.storage.IStorageManager";
        let a_files = view_a.join("Android/data").join(&package_a).join("files");
        let b_files = view_b.join("Android/data").join(&package_b).join("files");
        std::fs::set_permissions(&a_files, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&b_files, std::fs::Permissions::from_mode(0o755)).unwrap();
        let guest_a_files = format!("/storage/emulated/0/Android/data/{package_a}/files");
        let guest_b_files = format!("/storage/emulated/0/Android/data/{package_b}/files");

        {
            let _guard = CallingGuard::enter(10192, 2);
            let guest_b_sub = format!("{guest_b_files}/sub");
            let error = service
                .call(
                    iface,
                    method(iface, "mkdirs"),
                    &[
                        Value::Str(Some(package_b.clone())),
                        Value::Str(Some(guest_b_sub)),
                    ],
                )
                .expect_err("cross-package mkdirs must fail");
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY, "{error}");
            assert!(!b_files.join("sub").exists(), "cross-package mkdirs created a directory");

            let guest_b_other = format!("{guest_b_files}/other");
            let error = service
                .call(
                    iface,
                    method(iface, "mkdirs"),
                    &[
                        Value::Str(Some(package_a.clone())),
                        Value::Str(Some(guest_b_other)),
                    ],
                )
                .expect_err("mismatched calling package must fail");
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY, "{error}");
            assert!(!b_files.join("other").exists());

            let error = service
                .call(
                    iface,
                    method(iface, "fixupAppDir"),
                    &[Value::Str(Some(guest_b_files.clone()))],
                )
                .expect_err("cross-package fixupAppDir must fail");
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY, "{error}");
            assert_eq!(
                std::fs::metadata(&b_files).unwrap().permissions().mode() & 0o777,
                0o755,
                "cross-package fixupAppDir changed permissions"
            );
        }
        {
            let _guard = CallingGuard::enter(10193, 3);
            call(
                &mut service,
                iface,
                "fixupAppDir",
                &[Value::Str(Some(guest_b_files.clone()))],
            );
            assert_eq!(
                std::fs::metadata(&b_files).unwrap().permissions().mode() & 0o777,
                0o700,
                "owner fixupAppDir must succeed"
            );
            let guest_b_own = format!("{guest_b_files}/own");
            call(
                &mut service,
                iface,
                "mkdirs",
                &[
                    Value::Str(Some(package_b.clone())),
                    Value::Str(Some(guest_b_own)),
                ],
            );
            assert!(b_files.join("own").is_dir(), "owner mkdirs must succeed");

            let error = service
                .call(
                    iface,
                    method(iface, "fixupAppDir"),
                    &[Value::Str(Some(guest_a_files))],
                )
                .expect_err("sibling fixupAppDir must fail");
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY, "{error}");
            assert_eq!(
                std::fs::metadata(&a_files).unwrap().permissions().mode() & 0o777,
                0o755,
                "sibling fixupAppDir changed permissions"
            );
        }

        unregister_storage_view(&package_a);
        unregister_storage_view(&package_b);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn storage_rejections_never_disclose_host_paths() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let key = test_key();
        let package_a = format!("com.raydo.storage-leak-a.{key}");
        let package_b = format!("com.raydo.storage-leak-b.{key}");
        let root = std::env::temp_dir().join(format!("raydo-extras-storage-leak-{key}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .unwrap();
        let view_a = create_storage_view(&root, "view-a", &package_a);
        let view_b = create_storage_view(&root, "view-b", &package_b);
        let outside = root.join("outside");
        std::fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        let a_files = view_a.join("Android/data").join(&package_a).join("files");
        let b_files = view_b.join("Android/data").join(&package_b).join("files");
        std::fs::set_permissions(&b_files, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&outside, a_files.join("escape")).unwrap();
        register_storage_view(&package_a, &view_a);
        register_storage_view(&package_b, &view_b);
        let pms = pms_with_uid_packages(&[(10192, &package_a), (10193, &package_b)]);
        let mut service = StorageService::with_pms(pms);
        let iface = "android.os.storage.IStorageManager";
        let guest_a = format!("/storage/emulated/0/Android/data/{package_a}");
        let guest_b = format!("/storage/emulated/0/Android/data/{package_b}");
        let forbidden = vec![
            root.to_string_lossy().to_string(),
            view_a.to_string_lossy().to_string(),
            view_b.to_string_lossy().to_string(),
        ];
        let _guard = CallingGuard::enter(10192, 2);

        let symlink_mkdirs = service
            .call(
                iface,
                method(iface, "mkdirs"),
                &[
                    Value::Str(Some(package_a.clone())),
                    Value::Str(Some(format!("{guest_a}/files/escape/sub"))),
                ],
            )
            .expect_err("symlink mkdirs must fail");
        assert_no_host_path(&symlink_mkdirs, &forbidden);

        let symlink_fixup = service
            .call(
                iface,
                method(iface, "fixupAppDir"),
                &[Value::Str(Some(format!("{guest_a}/files/escape/sub")))],
            )
            .expect_err("symlink fixup must fail");
        assert_no_host_path(&symlink_fixup, &forbidden);

        let missing_fixup = service
            .call(
                iface,
                method(iface, "fixupAppDir"),
                &[Value::Str(Some(format!("{guest_a}/files/missing")))],
            )
            .expect_err("missing fixup must fail");
        assert_no_host_path(&missing_fixup, &forbidden);
        assert_eq!(
            missing_fixup.exception_code(),
            crate::exception::EX_ILLEGAL_STATE,
            "{missing_fixup}"
        );

        let traversal = service
            .call(
                iface,
                method(iface, "mkdirs"),
                &[
                    Value::Str(Some(package_a.clone())),
                    Value::Str(Some(format!("{guest_a}/files/../x"))),
                ],
            )
            .expect_err("traversal mkdirs must fail");
        assert_no_host_path(&traversal, &forbidden);

        let unauthorized_mkdirs = service
            .call(
                iface,
                method(iface, "mkdirs"),
                &[
                    Value::Str(Some(package_b.clone())),
                    Value::Str(Some(format!("{guest_b}/files/x"))),
                ],
            )
            .expect_err("unauthorized mkdirs must fail");
        assert_eq!(
            unauthorized_mkdirs.exception_code(),
            crate::exception::EX_SECURITY,
            "{unauthorized_mkdirs}"
        );
        assert_no_host_path(&unauthorized_mkdirs, &forbidden);

        let unauthorized_fixup = service
            .call(
                iface,
                method(iface, "fixupAppDir"),
                &[Value::Str(Some(format!("{guest_b}/files")))],
            )
            .expect_err("unauthorized fixup must fail");
        assert_eq!(
            unauthorized_fixup.exception_code(),
            crate::exception::EX_SECURITY,
            "{unauthorized_fixup}"
        );
        assert_no_host_path(&unauthorized_fixup, &forbidden);
        assert_eq!(
            std::fs::metadata(&b_files).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!outside.join("sub").exists());

        unregister_storage_view(&package_a);
        unregister_storage_view(&package_b);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn storage_mkdirs_does_not_follow_a_swapped_symlink_component() {
        use std::os::unix::fs::DirBuilderExt;
        let key = test_key();
        let package = format!("com.raydo.storage-race.{key}");
        let root = std::env::temp_dir().join(format!("raydo-extras-storage-race-{key}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .unwrap();
        let view = create_storage_view(&root, "view", &package);
        let outside = root.join("outside");
        std::fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        let package_dir = view.join("Android/data").join(&package);
        let race = package_dir.join("files/race");
        std::fs::DirBuilder::new().mode(0o700).create(&race).unwrap();
        register_storage_view(&package, &view);
        let pms = pms_with_uid_packages(&[(10192, &package)]);
        let mut service = StorageService::with_pms(pms);
        let iface = "android.os.storage.IStorageManager";
        let _guard = CallingGuard::enter(10192, 2);

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let race_thread = race.clone();
        let outside_thread = outside.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = std::fs::remove_file(&race_thread);
                let _ = std::fs::remove_dir_all(&race_thread);
                let _ = std::os::unix::fs::symlink(&outside_thread, &race_thread);
                let _ = std::fs::remove_file(&race_thread);
                let _ = std::fs::create_dir(&race_thread);
            }
        });
        let mut escaped = false;
        for i in 0..500 {
            let path = format!(
                "/storage/emulated/0/Android/data/{package}/files/race/p{i}/d0/d1/d2/d3/d4/d5"
            );
            let _ = service.call(
                iface,
                method(iface, "mkdirs"),
                &[
                    Value::Str(Some(package.clone())),
                    Value::Str(Some(path)),
                ],
            );
            if outside.join(format!("p{i}")).exists() {
                escaped = true;
                break;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        handle.join().unwrap();
        unregister_storage_view(&package);
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            !escaped,
            "a swapped symlink component escaped the authorized storage tree"
        );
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

    fn locale_pms() -> Arc<Mutex<crate::pms::PmsState>> {
        let mut pms = crate::pms::PmsState::new();
        let primary = pms.packages[0].app.package_name.clone();
        pms.packages[0].app.uid = 10123;
        pms.packages[0].package.application.uid = 10123;
        pms.packages[0].manifest.uid = 10123;
        pms.uid_packages = vec![(10123, primary)];
        let mut other = pms.packages[0].clone();
        other.app.package_name = "dev.raydo.other".to_string();
        other.app.uid = 10124;
        other.package.package_name = "dev.raydo.other".to_string();
        other.package.application.package_name = "dev.raydo.other".to_string();
        other.package.application.uid = 10124;
        other.manifest.package = "dev.raydo.other".to_string();
        other.manifest.uid = 10124;
        other.installer_package = Some("dev.raydo.installer".to_string());
        pms.packages.push(other);
        let mut installer = pms.packages[0].clone();
        installer.app.package_name = "dev.raydo.installer".to_string();
        installer.app.uid = 10125;
        installer.package.package_name = "dev.raydo.installer".to_string();
        installer.package.application.package_name = "dev.raydo.installer".to_string();
        installer.package.application.uid = 10125;
        installer.manifest.package = "dev.raydo.installer".to_string();
        installer.manifest.uid = 10125;
        pms.packages.push(installer);
        pms.uid_packages
            .push((10124, "dev.raydo.other".to_string()));
        pms.uid_packages
            .push((10125, "dev.raydo.installer".to_string()));
        Arc::new(Mutex::new(pms))
    }

    fn locale_service() -> (
        LocaleService,
        Arc<Mutex<LocaleState>>,
        Arc<Mutex<crate::wms::WmsState>>,
    ) {
        let state = Arc::new(Mutex::new(LocaleState::new()));
        let pms = locale_pms();
        let permissions = Arc::new(Mutex::new(PermissionStore::new()));
        let wms = Arc::new(Mutex::new(crate::wms::WmsState::new()));
        let service = LocaleService::with_deps(
            Arc::clone(&state),
            pms,
            permissions,
            Arc::clone(&wms),
        );
        (service, state, wms)
    }

    fn locale_call(
        service: &mut LocaleService,
        code: u32,
        build: impl FnOnce(&mut Parcel),
    ) -> Parcel {
        let mut data = Parcel::new();
        build(&mut data);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        assert!(service
            .raw_transact(LOCALE_DESCRIPTOR, code, &mut data, &mut reply)
            .unwrap());
        reply.set_data_position(0);
        reply
    }

    fn locale_exception(reply: &mut Parcel) -> (i32, String) {
        let code = reply.read_int32().unwrap();
        if code == 0 {
            return (0, String::new());
        }
        let message = reply.read_string16().unwrap().unwrap_or_default();
        let _stack = reply.read_int32().unwrap();
        (code, message)
    }

    fn locale_get(service: &mut LocaleService, package: &str, user: i32) -> (i32, String) {
        let mut reply = locale_call(service, LOCALE_GET_APPLICATION_LOCALES, |data| {
            data.write_string16(package).unwrap();
            data.write_int32(user);
        });
        let (code, message) = locale_exception(&mut reply);
        if code != 0 {
            return (code, message);
        }
        assert_eq!(reply.read_int32().unwrap(), 1);
        (0, reply.read_string8().unwrap().unwrap_or_default())
    }

    fn locale_set(
        service: &mut LocaleService,
        package: &str,
        user: i32,
        locales: &str,
    ) -> (i32, String) {
        let mut reply = locale_call(service, LOCALE_SET_APPLICATION_LOCALES, |data| {
            data.write_string16(package).unwrap();
            data.write_int32(user);
            data.write_int32(1);
            data.write_string8(locales).unwrap();
            data.write_bool(false);
        });
        locale_exception(&mut reply)
    }

    fn locale_set_override(
        service: &mut LocaleService,
        package: &str,
        user: i32,
        config: Option<(i32, Option<&str>)>,
    ) -> (i32, String) {
        let mut reply = locale_call(service, LOCALE_SET_OVERRIDE_LOCALE_CONFIG, |data| {
            data.write_string16(package).unwrap();
            data.write_int32(user);
            match config {
                None => data.write_int32(0),
                Some((status, tags)) => {
                    data.write_int32(1);
                    data.write_int32(status);
                    match tags {
                        Some(tags) => {
                            data.write_int32(1);
                            data.write_string8(tags).unwrap();
                        }
                        None => data.write_int32(0),
                    }
                }
            }
        });
        locale_exception(&mut reply)
    }

    fn locale_get_override(
        service: &mut LocaleService,
        package: &str,
        user: i32,
    ) -> Option<(i32, Option<String>)> {
        let mut reply = locale_call(service, LOCALE_GET_OVERRIDE_LOCALE_CONFIG, |data| {
            data.write_string16(package).unwrap();
            data.write_int32(user);
        });
        assert_eq!(locale_exception(&mut reply).0, 0);
        if reply.read_int32().unwrap() == 0 {
            return None;
        }
        let status = reply.read_int32().unwrap();
        let tags = if reply.read_int32().unwrap() != 0 {
            reply.read_string8().unwrap()
        } else {
            None
        };
        Some((status, tags))
    }

    #[test]
    fn locale_service_round_trips_app_locales_and_override_config() {
        let (mut service, state, wms) = locale_service();
        let package = "dev.acos.fixtures.helloviews";
        let _guard = CallingGuard::enter(10123, 2);

        assert_eq!(locale_get(&mut service, package, 0), (0, String::new()));
        let mut system = locale_call(&mut service, LOCALE_GET_SYSTEM_LOCALES, |_| {});
        assert_eq!(locale_exception(&mut system).0, 0);
        assert_eq!(system.read_int32().unwrap(), 1);
        assert_eq!(system.read_string8().unwrap().as_deref(), Some("en-US"));
        wms.lock().unwrap().set_locale(Some("fr-FR".to_string()));
        let mut system = locale_call(&mut service, LOCALE_GET_SYSTEM_LOCALES, |_| {});
        assert_eq!(locale_exception(&mut system).0, 0);
        assert_eq!(system.read_int32().unwrap(), 1);
        assert_eq!(system.read_string8().unwrap().as_deref(), Some("fr-FR"));

        assert_eq!(locale_set(&mut service, package, 0, "de-DE"), (0, String::new()));
        assert_eq!(locale_get(&mut service, package, 0), (0, "de-DE".to_string()));
        assert_eq!(
            state
                .lock()
                .unwrap()
                .application_locales(package, 0),
            Some("de-DE")
        );
        assert_eq!(
            wms.lock().unwrap().wm.app_locales.get(package).map(String::as_str),
            Some("de-DE")
        );
        assert_eq!(state.lock().unwrap().take_pending(), vec![package.to_string()]);
        let broadcasts = service.drain_protected_broadcasts();
        assert_eq!(broadcasts.len(), 2);
        assert_eq!(
            broadcasts[0].intent.action.as_deref(),
            Some("android.intent.action.LOCALE_CHANGED")
        );
        assert_eq!(broadcasts[0].intent.package.as_deref(), Some(package));
        assert_eq!(broadcasts[0].intent.flags, 0x1120_0000);
        assert_eq!(
            broadcasts[0].intent.extras.get(LOCALE_EXTRA_PACKAGE_NAME),
            Some(&Extra::String(package.to_string()))
        );
        assert_eq!(
            broadcasts[0].intent.extras.get(LOCALE_EXTRA_LOCALE_LIST),
            Some(&Extra::Parcelable(Parcelable::ordered(
                "android.os.LocaleList",
                vec![Value::Str8(Some("de-DE".to_string()))],
            )))
        );
        assert!(broadcasts[0].required_permissions.is_empty());
        assert_eq!(
            broadcasts[1].intent.action.as_deref(),
            Some("android.intent.action.APPLICATION_LOCALE_CHANGED")
        );
        assert_eq!(broadcasts[1].intent.package, None);
        assert_eq!(broadcasts[1].intent.flags, 0x1100_0000);
        assert_eq!(
            broadcasts[1].required_permissions,
            vec![LOCALE_PERMISSION_READ_APP_SPECIFIC.to_string()]
        );

        assert_eq!(locale_set(&mut service, package, 0, "de-DE"), (0, String::new()));
        assert!(state.lock().unwrap().take_pending().is_empty());
        assert!(service.drain_protected_broadcasts().is_empty());

        assert_eq!(locale_set(&mut service, package, 0, ""), (0, String::new()));
        assert_eq!(locale_get(&mut service, package, 0), (0, String::new()));
        assert_eq!(wms.lock().unwrap().wm.app_locales.get(package), None);
        let broadcasts = service.drain_protected_broadcasts();
        assert_eq!(broadcasts.len(), 2);
        assert_eq!(
            broadcasts[0].intent.extras.get(LOCALE_EXTRA_LOCALE_LIST),
            Some(&Extra::Parcelable(Parcelable::ordered(
                "android.os.LocaleList",
                vec![Value::Str8(Some(String::new()))],
            )))
        );
        assert_eq!(locale_set(&mut service, package, 0, ""), (0, String::new()));
        assert!(service.drain_protected_broadcasts().is_empty());

        assert_eq!(locale_get_override(&mut service, package, 0), None);
        assert_eq!(
            locale_set_override(&mut service, package, 0, Some((0, Some("en,de,ar")))),
            (0, String::new())
        );
        assert_eq!(
            locale_get_override(&mut service, package, 0),
            Some((0, Some("en,de,ar".to_string())))
        );
        assert_eq!(
            locale_set_override(&mut service, package, 0, Some((0, Some("en,de,ar")))),
            (0, String::new())
        );
        assert_eq!(
            locale_set_override(&mut service, package, 0, None),
            (0, String::new())
        );
        assert_eq!(locale_get_override(&mut service, package, 0), None);
    }

    #[test]
    fn locale_service_enforces_aosp_permissions_and_unknown_packages() {
        let (mut service, _state, _wms) = locale_service();
        let package = "dev.acos.fixtures.helloviews";

        {
            let _guard = CallingGuard::enter(10124, 3);
            assert_eq!(
                locale_set(&mut service, package, 0, "de-DE"),
                (
                    EX_SECURITY,
                    "setApplicationLocales: Neither user 10124 nor current process has \
                     android.permission.CHANGE_CONFIGURATION."
                        .to_string()
                )
            );
            assert_eq!(
                locale_get(&mut service, package, 0),
                (
                    EX_SECURITY,
                    "getApplicationLocales: Neither user 10124 nor current process has \
                     android.permission.READ_APP_SPECIFIC_LOCALES."
                        .to_string()
                )
            );
            assert_eq!(
                locale_set_override(&mut service, package, 0, Some((0, Some("en,de")))),
                (
                    EX_SECURITY,
                    "setOverrideLocaleConfig: Neither user 10124 nor current process has \
                     android.permission.SET_APP_SPECIFIC_LOCALECONFIG."
                        .to_string()
                )
            );
            assert_eq!(locale_get_override(&mut service, package, 0), None);
        }

        {
            let _guard = CallingGuard::enter(10123, 4);
            assert_eq!(
                locale_set(&mut service, "dev.raydo.missing", 0, "de-DE"),
                (
                    EX_ILLEGAL_ARGUMENT,
                    "Unknown package: dev.raydo.missing for user 0".to_string()
                )
            );
            assert_eq!(
                locale_get(&mut service, "dev.raydo.missing", 0),
                (
                    EX_ILLEGAL_ARGUMENT,
                    "Unknown package: dev.raydo.missing for user 0".to_string()
                )
            );
            assert_eq!(
                locale_set_override(&mut service, "dev.raydo.missing", 0, None),
                (
                    EX_ILLEGAL_ARGUMENT,
                    "Unknown package: dev.raydo.missing for user 0".to_string()
                )
            );
            assert_eq!(
                locale_get(&mut service, package, 1),
                (
                    EX_ILLEGAL_ARGUMENT,
                    format!("Unknown package: {package} for user 1")
                )
            );
        }

        {
            let _guard = CallingGuard::enter(10125, 5);
            assert_eq!(locale_get(&mut service, "dev.raydo.other", 0), (0, String::new()));
        }

        {
            let _guard = CallingGuard::enter(crate::permissions::SYSTEM_UID, 6);
            assert_eq!(
                locale_set(&mut service, package, 0, "de-DE"),
                (0, String::new())
            );
            assert_eq!(
                locale_get(&mut service, package, 0),
                (0, "de-DE".to_string())
            );
            assert_eq!(
                locale_set_override(&mut service, package, 0, Some((0, Some("en,de")))),
                (0, String::new())
            );
        }
    }

    #[test]
    fn locale_state_persists_and_reloads() {
        let dir = std::env::temp_dir().join(format!("raydo-locale-state-{}", test_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LOCALE_STATE_FILE_NAME);
        let mut state = LocaleState::new();
        state.attach_state_file(path.clone()).unwrap();
        assert!(!state.set_application_locales("dev.raydo.app", 0, String::new()));
        assert!(state.set_application_locales("dev.raydo.app", 0, "de-DE".to_string()));
        assert!(!state.set_application_locales("dev.raydo.app", 0, "de-DE".to_string()));
        state.set_override_config(
            "dev.raydo.app",
            0,
            Some((0, Some("en,de,ar".to_string()))),
        );
        drop(state);

        let mut loaded = LocaleState::new();
        loaded.attach_state_file(path).unwrap();
        assert_eq!(loaded.application_locales("dev.raydo.app", 0), Some("de-DE"));
        assert_eq!(
            loaded.override_config("dev.raydo.app", 0),
            Some((0, Some("en,de,ar".to_string())))
        );
        assert!(loaded.set_application_locales("dev.raydo.app", 0, String::new()));
        assert_eq!(loaded.application_locales("dev.raydo.app", 0), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn power_is_awake() {
        let mut power = PowerService::new(std::sync::Arc::new(std::sync::Mutex::new(
            PowerState::new(),
        )));
        let reply = call(&mut power, "android.os.IPowerManager", "isInteractive", &[]);
        assert_eq!(reply, vec![Value::Bool(true)]);
    }

    fn decode_wake_lock(delivery: PendingDelivery) -> (u64, bool) {
        assert_eq!(delivery.interface, WAKE_LOCK_CALLBACK_DESCRIPTOR);
        assert_eq!(delivery.code, 1);
        assert_eq!(delivery.method, "onStateChanged");
        let mut parcel = delivery.data;
        parcel.set_data_position(0);
        parcel
            .enforce_interface(WAKE_LOCK_CALLBACK_DESCRIPTOR)
            .expect("token");
        let enabled = parcel.read_bool().expect("enabled");
        (delivery.target.0, enabled)
    }

    #[test]
    fn power_prediction_settings_and_permissions() {
        let settings = Arc::new(Mutex::new(SettingsState::new()));
        let permissions = Arc::new(Mutex::new(PermissionStore::new()));
        let state = Arc::new(Mutex::new(PowerState::new()));
        let mut power = PowerService::with_dependencies(
            Arc::clone(&state),
            Arc::clone(&permissions),
            Arc::clone(&settings),
        );
        let iface = "android.os.IPowerManager";

        let _guard = CallingGuard::enter(10123, 77);
        let err = power
            .call(
                iface,
                method(iface, "reboot"),
                &[
                    Value::Bool(false),
                    Value::Str(Some("test".into())),
                    Value::Bool(false),
                ],
            )
            .expect_err("reboot without REBOOT must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
        let err = power
            .call(
                iface,
                method(iface, "setDynamicPowerSaveHint"),
                &[Value::Bool(true), Value::Int(80)],
            )
            .expect_err("setDynamicPowerSaveHint without POWER_SAVER must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
        let err = power
            .call(
                iface,
                method(iface, "setBatteryDischargePrediction"),
                &[
                    Value::TypedObject(Parcelable::ordered(
                        "android.os.ParcelDuration",
                        vec![Value::Long(2), Value::Int(0)],
                    )),
                    Value::Bool(false),
                ],
            )
            .expect_err("setBatteryDischargePrediction without permission must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
        assert!(matches!(
            call(&mut power, iface, "getBatteryDischargePrediction", &[])[0],
            Value::TypedObject(Parcelable::Null)
        ));

        permissions
            .lock()
            .unwrap()
            .adopt_shell_identity(10123, "com.android.shell".into(), None);
        assert_eq!(
            call(
                &mut power,
                iface,
                "setDynamicPowerSaveHint",
                &[Value::Bool(true), Value::Int(80)]
            ),
            vec![Value::Bool(true)]
        );
        assert_eq!(
            settings
                .lock()
                .unwrap()
                .get(Namespace::Global, "dynamic_power_savings_enabled")
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            settings
                .lock()
                .unwrap()
                .get(Namespace::Global, "dynamic_power_savings_disable_threshold")
                .as_deref(),
            Some("80")
        );
        assert_eq!(
            call(&mut power, iface, "getPowerSaveModeTrigger", &[]),
            vec![Value::Int(0)]
        );
        settings
            .lock()
            .unwrap()
            .put(Namespace::Global, "automatic_power_save_mode", "1");
        assert_eq!(
            call(&mut power, iface, "getPowerSaveModeTrigger", &[]),
            vec![Value::Int(1)]
        );

        state.lock().unwrap().set_battery(true, false);
        let reply = call(&mut power, iface, "getBatteryDischargePrediction", &[]);
        let prediction = reply[0].as_parcelable().expect("ParcelDuration");
        assert_eq!(prediction.class(), Some("android.os.ParcelDuration"));
        assert_eq!(prediction.field(0), Some(&Value::Long(14_400)));
        assert_eq!(prediction.field(1), Some(&Value::Int(0)));

        let duration = Value::TypedObject(Parcelable::ordered(
            "android.os.ParcelDuration",
            vec![Value::Long(2), Value::Int(0)],
        ));
        assert!(call(
            &mut power,
            iface,
            "setBatteryDischargePrediction",
            &[duration.clone(), Value::Bool(true)]
        )
        .is_empty());
        assert_eq!(
            call(
                &mut power,
                iface,
                "isBatteryDischargePredictionPersonalized",
                &[]
            ),
            vec![Value::Bool(true)]
        );
        let reply = call(&mut power, iface, "getBatteryDischargePrediction", &[]);
        let prediction = reply[0].as_parcelable().expect("ParcelDuration");
        assert_eq!(prediction.field(0), Some(&Value::Long(2)));
        let broadcasts = power.drain_broadcasts();
        assert_eq!(broadcasts.len(), 1);
        assert_eq!(
            broadcasts[0].action.as_deref(),
            Some(ACTION_ENHANCED_DISCHARGE_PREDICTION_CHANGED)
        );
        assert_eq!(
            broadcasts[0].flags & FLAG_RECEIVER_REGISTERED_ONLY,
            FLAG_RECEIVER_REGISTERED_ONLY
        );

        state.lock().unwrap().set_battery(true, true);
        assert!(matches!(
            call(&mut power, iface, "getBatteryDischargePrediction", &[])[0],
            Value::TypedObject(Parcelable::Null)
        ));
        let err = power
            .call(
                iface,
                method(iface, "setBatteryDischargePrediction"),
                &[duration, Value::Bool(false)],
            )
            .expect_err("set while charging must fail");
        assert_eq!(err.exception_code(), EX_ILLEGAL_STATE);
    }

    #[test]
    fn power_wake_lock_callbacks_follow_acquire_update_release() {
        let mut power = PowerService::new(Arc::new(Mutex::new(PowerState::new())));
        let iface = "android.os.IPowerManager";
        let token = Value::Binder(Some(BinderId(0x100)));
        let cb1 = BinderId(0x200);
        let cb2 = BinderId(0x300);
        let acquire_args = |callback: Option<BinderId>| {
            vec![
                token.clone(),
                Value::Int(1),
                Value::Str(Some("tag".into())),
                Value::Str(Some("pkg".into())),
                Value::TypedObject(Parcelable::Null),
                Value::Str(None),
                Value::Int(0),
                Value::Binder(callback),
            ]
        };

        let result = power
            .call(iface, method(iface, "acquireWakeLock"), &acquire_args(Some(cb1)))
            .expect("acquire");
        assert_eq!(
            result.deliveries.into_iter().map(decode_wake_lock).collect::<Vec<_>>(),
            vec![(cb1.0, true)]
        );
        assert_eq!(power.drain_retained(), vec![cb1]);

        let result = power
            .call(
                iface,
                method(iface, "updateWakeLockCallback"),
                &[token.clone(), Value::Binder(Some(cb2))],
            )
            .expect("update callback");
        assert_eq!(
            result.deliveries.into_iter().map(decode_wake_lock).collect::<Vec<_>>(),
            vec![(cb2.0, true)]
        );
        assert_eq!(power.drain_retained(), vec![cb2]);
        assert_eq!(power.drain_released(), vec![cb1]);

        let result = power
            .call(
                iface,
                method(iface, "releaseWakeLock"),
                &[token.clone(), Value::Int(0)],
            )
            .expect("release");
        assert_eq!(
            result.deliveries.into_iter().map(decode_wake_lock).collect::<Vec<_>>(),
            vec![(cb2.0, false)]
        );
        assert_eq!(power.drain_released(), vec![cb2]);

        let result = power
            .call(iface, method(iface, "acquireWakeLock"), &acquire_args(Some(cb2)))
            .expect("re-acquire");
        assert_eq!(
            result.deliveries.into_iter().map(decode_wake_lock).collect::<Vec<_>>(),
            vec![(cb2.0, true)]
        );
        assert_eq!(power.drain_retained(), vec![cb2]);
        let result = power
            .call(iface, method(iface, "acquireWakeLock"), &acquire_args(Some(cb2)))
            .expect("acquire while held");
        assert!(result.deliveries.is_empty());
        let result = power
            .call(
                iface,
                method(iface, "updateWakeLockCallback"),
                &[token.clone(), Value::Binder(Some(cb2))],
            )
            .expect("update to same callback while held");
        assert_eq!(
            result.deliveries.into_iter().map(decode_wake_lock).collect::<Vec<_>>(),
            vec![(cb2.0, true)]
        );
        let result = power
            .call(
                iface,
                method(iface, "updateWakeLockCallback"),
                &[token.clone(), Value::Binder(None)],
            )
            .expect("clear callback");
        assert!(result.deliveries.is_empty());
        assert_eq!(power.drain_released(), vec![cb2]);
        let result = power
            .call(
                iface,
                method(iface, "releaseWakeLock"),
                &[token, Value::Int(0)],
            )
            .expect("release after clearing callback");
        assert!(result.deliveries.is_empty());
    }

    fn decode_thermal_status(delivery: PendingDelivery) -> (u64, i32) {
        assert_eq!(delivery.interface, THERMAL_STATUS_LISTENER_DESCRIPTOR);
        assert_eq!(delivery.code, 1);
        assert_eq!(delivery.method, "onStatusChange");
        let mut parcel = delivery.data;
        parcel.set_data_position(0);
        parcel
            .enforce_interface(THERMAL_STATUS_LISTENER_DESCRIPTOR)
            .expect("token");
        let status = parcel.read_int32().expect("status");
        (delivery.target.0, status)
    }

    #[test]
    fn thermal_status_listeners_receive_current_and_override_status() {
        let state = Arc::new(Mutex::new(ThermalState::new()));
        let mut thermal = ThermalService::with_state(Arc::clone(&state));
        let iface = "android.os.IThermalService";
        let listener = BinderId(0x400);
        let result = thermal
            .call(
                iface,
                method(iface, "registerThermalStatusListener"),
                &[Value::Binder(Some(listener))],
            )
            .expect("register");
        assert_eq!(result.reply, vec![Value::Bool(true)]);
        assert_eq!(
            result
                .deliveries
                .into_iter()
                .map(decode_thermal_status)
                .collect::<Vec<_>>(),
            vec![(listener.0, 0)]
        );
        assert_eq!(thermal.drain_retained(), vec![listener]);

        let mut host = crate::host::ServiceHost::new();
        host.set_thermal_state(Some(Arc::clone(&state)));
        host.shell_thermal_status(3).expect("override status");
        assert_eq!(
            host.take_deliveries()
                .into_iter()
                .map(decode_thermal_status)
                .collect::<Vec<_>>(),
            vec![(listener.0, 3)]
        );
        assert_eq!(
            call(&mut thermal, iface, "getCurrentThermalStatus", &[]),
            vec![Value::Int(3)]
        );

        let result = thermal
            .call(
                iface,
                method(iface, "unregisterThermalStatusListener"),
                &[Value::Binder(Some(listener))],
            )
            .expect("unregister");
        assert_eq!(result.reply, vec![Value::Bool(true)]);
        assert_eq!(thermal.drain_released(), vec![listener]);
        host.shell_thermal_status(1).expect("override after unregister");
        assert!(host.take_deliveries().is_empty());
    }
}

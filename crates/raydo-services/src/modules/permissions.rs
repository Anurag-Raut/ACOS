//! `system.permissions` — the runtime-permission store, as a module (MODNOTIF2).
//!
//! Every option in the ADR-0029 amendment (system apps in the guest, host
//! system UI, or the service layer alone) needs the same thing: one table that
//! answers "is this permission granted?" for the framework's own check paths,
//! plus control ops an agent/scenario can drive. This module owns that table's
//! `IPermissionManager` face and takes the `permission` name over from `core`.
//!
//! ## What is real here, and what is not
//!
//! `real` is honest for the state and for the check paths:
//!
//! * `PackageManager.checkPermission` / `ActivityManager.checkPermission` (and
//!   `Context.checkSelfPermission`, which uses them) read the same
//!   [`crate::permissions::PermissionStore`] this module writes. `grant` in a
//!   scenario changes what the app sees; `revoke` changes it back.
//! * `getPermissionFlags` answers the real `FLAG_PERMISSION_USER_SET` /
//!   `FLAG_PERMISSION_USER_FIXED` bits, and
//!   `shouldShowRequestPermissionRationale` answers the documented contract
//!   ("true only after the user denied it and did not choose 'don't ask
//!   again'").
//! * `grantRuntimePermission` / `revokeRuntimePermission` /
//!   `updatePermissionFlags` succeed and change the table, exactly as the
//!   system service does.
//!
//! ## The dialog (SYSUI1)
//!
//! `Activity.requestPermissions` builds an `Intent` addressed to the permission
//! controller package (`PackageManager.buildRequestPermissionsIntent`,
//! `base/core/java/android/content/pm/PackageManager.java:7049`) and starts it
//! for a result. ADR-0029 amendment: that system app is a guest app. This module
//! declares it (`system_apps: ["com.android.permissioncontroller"]`), the
//! launcher installs it before the guest boots (`module::system_apks`), and the
//! host routes the framework's own intent to its `GrantPermissionsActivity` —
//! lazily spawning the controller's process, launching the dialog with a
//! host-built `ClientTransaction`, and delivering the activity result back
//! (MPROC7) so the requesting app's `onRequestPermissionsResult` runs with the
//! AOSP shape.
//!
//! `config: {"system_ui": "dialogs" | "off"}` selects it. The `real` profile's
//! default is **dialogs on**: a request that the scenario did not pre-decide
//! shows the dialog; with `off` (or the app's own package when the controller
//! APK is not installed) the framework answer is MODNOTIF2's structured
//! `PERMISSION_UI_UNAVAILABLE`, never a silent grant.
//!
//! A request whose permissions are all pre-decided never draws: pre-granted ones
//! are skipped and pre-denied `deny_never_ask_again` ones are answered denied,
//! which is `GrantPermissionsActivity`'s own short-circuit
//! (`allRequestedPermissionsGranted`). The dialog app is launched with
//! `raydo.permission.GRANTED`/`raydo.permission.FIXED` so it can do the same.
//!
//! `control` ops: `grant {permission}`, `deny {permission, never_ask_again?}`,
//! `revoke {permission}`, `state` (every permission, its flags and rationale).
//!
//! Launch config: `{"grant": [...], "deny": [...],
//! "deny_never_ask_again": [...], "system_ui": "dialogs"}` — pre-grant or
//! pre-deny before the app starts, which is how the conformance fixture is
//! driven from a scenario.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use raydo_parcel::Parcel;

use crate::declared::{AppOpsService, AppOpsState};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable::{read_attribution_source_state, AttributionSourceData};
use crate::permissions::{PermissionStore, PERMISSION_GRANTED};
use crate::value::{Parcelable, Value as WireValue};

/// The `ServiceManager` name this module takes over from `core`.
pub const SERVICE_NAME: &str = "permission";
/// The AIDL descriptor of the interface it serves.
pub const DESCRIPTOR: &str = "android.permission.IPermissionManager";
/// The permission-checker service descriptor used by `PermissionChecker`.
pub const CHECKER_DESCRIPTOR: &str = "android.permission.IPermissionChecker";
/// The module id.
pub const MODULE_ID: &str = "system.permissions";
/// The guest system app that answers `ACTION_REQUEST_PERMISSIONS`
/// (`PackageManager.PERMISSION_CONTROLLER_PACKAGE`), installed by
/// `module::system_apks` for this module's `real` profile.
pub const PERMISSION_CONTROLLER_PACKAGE: &str =
    crate::permissions::PERMISSION_CONTROLLER_PACKAGE;
/// Where the controller APK is, when the caller names one.
pub const CONFIG_APK: &str = "apk";
/// The controller APK's environment override.
pub const APK_ENV: &str = "RAYDO_PERMISSION_CONTROLLER_APK";
/// Installed image-relative system-app APK (`tools/release/install.sh`).
pub const APK_IMAGE_REL: &str =
    ".cache/boot/android-34/system-apps/com.android.permissioncontroller.apk";
/// Workspace-relative default build output (`tools/build/build-apps.sh`).
pub const APK_REL: &str = "fixtures/build/apps/permissioncontroller.apk";
/// `config: {"system_ui": "dialogs" | "off"}`.
pub const CONFIG_SYSTEM_UI: &str = "system_ui";
pub const CONFIG_KEYS: [&str; 5] = [
    "grant",
    "deny",
    "deny_never_ask_again",
    CONFIG_SYSTEM_UI,
    CONFIG_APK,
];

/// The `ServiceManager` name -> descriptor pairs this module serves.
///
/// `permissionmgr` is `core`'s second name for the same descriptor
/// (`registry::install` aliases it), so it follows this module's registration
/// and core's on detach without a second entry here.
pub const SERVICES: &[ServiceProvide] = &[
    ServiceProvide {
        name: SERVICE_NAME,
        descriptor: DESCRIPTOR,
    },
    ServiceProvide {
        name: "permission_checker",
        descriptor: CHECKER_DESCRIPTOR,
    },
];

/// `PermissionCheckerManager` results. The two refusals have the same numbers as
/// `AppOpsManager.MODE_IGNORED` and `MODE_ERRORED`.
const CHECKER_GRANTED: i32 = 0;
const CHECKER_SOFT_DENIED: i32 = 1;
const CHECKER_HARD_DENIED: i32 = 2;

fn attribution_chain(
    source: &AttributionSourceData,
) -> impl Iterator<Item = &AttributionSourceData> {
    std::iter::successors(Some(source), |hop| hop.next.as_deref())
}

struct PermissionCheckerNode {
    store: Arc<Mutex<PermissionStore>>,
    appops: Arc<Mutex<AppOpsState>>,
}

impl ServiceObject for PermissionCheckerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != CHECKER_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            1 => {
                let permission = data.read_string16()?.unwrap_or_default();
                let source = read_attribution_source_state(data)?;
                let store = self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let granted = attribution_chain(&source).all(|hop| {
                    u32::try_from(hop.uid).is_ok_and(|uid| {
                        store.check_uid_permission(uid, &permission) == PERMISSION_GRANTED
                    })
                });
                write_no_exception(reply);
                reply.write_int32(if granted { CHECKER_GRANTED } else { CHECKER_HARD_DENIED });
                Ok(true)
            }
            2 => {
                write_no_exception(reply);
                Ok(true)
            }
            3 => {
                let op = data.read_int32()?;
                let source = read_attribution_source_state(data)?;
                let store = self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let appops = self
                    .appops
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut result = CHECKER_GRANTED;
                for hop in attribution_chain(&source) {
                    let package = hop.package_name.as_deref().unwrap_or_default();
                    let mode = AppOpsService::mode_for_checker(
                        &store,
                        Some(&appops),
                        op,
                        hop.uid,
                        package,
                    )?;
                    if matches!(mode, CHECKER_SOFT_DENIED | CHECKER_HARD_DENIED) {
                        result = mode;
                        break;
                    }
                }
                write_no_exception(reply);
                reply.write_int32(result);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

const CONTROL_OPS: [ControlOp; 4] = [
    ControlOp {
        name: "grant",
        args: "{permission} — grant a runtime permission (the app's checkSelfPermission answers granted)",
    },
    ControlOp {
        name: "deny",
        args: "{permission, never_ask_again?} — deny it; `never_ask_again: true` also sets FLAG_PERMISSION_USER_FIXED",
    },
    ControlOp {
        name: "revoke",
        args: "{permission} — clear the runtime state, back to the install-time answer",
    },
    ControlOp {
        name: "state",
        args: "none — every permission with granted/never_ask_again/rationale/flags, the requests and the mutations",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "runtime permissions: one shared store behind both checkPermission paths, flags, rationale, grant/deny/revoke, and the permission dialog served by the com.android.permissioncontroller system app",
        services: SERVICES,
        replaces: &[SERVICE_NAME],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        // SYSUI1: the permission dialog is this module's system app (ADR-0029
        // amendment: system UI comes from system apps in the guest).
        system_apps: &[PERMISSION_CONTROLLER_PACKAGE],
        requires: &[],
        requires_host_tools: &[],
        // `real` for the state and every check path; the dialog is the
        // `system_apps` work named in the report, not a profile lie.
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 2,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// A string field from a control-op/launch-config object.
fn string_arg(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("{key:?} is a required string"),
        })
}

/// The module.
pub struct PermissionsModule {
    profile: Profile,
    store: Option<Arc<Mutex<PermissionStore>>>,
    /// The pre-grant/pre-deny config applied at attach, so the report can name
    /// what the scenario configured.
    configured: Option<Value>,
}

impl PermissionsModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            store: None,
            configured: None,
        }
    }

    /// The manifest (tests and the registry).
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for PermissionsModule {
    fn default() -> Self {
        Self::new()
    }
}

/// The `IPermissionManager` face, over the shared store.
struct PermissionsService {
    store: Arc<Mutex<PermissionStore>>,
}

impl PermissionsService {
    fn store(&self) -> std::sync::MutexGuard<'_, PermissionStore> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ServiceObject for PermissionsService {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        args: &[WireValue],
    ) -> Result<CallResult> {
        if interface != DESCRIPTOR {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let string = |index: usize| -> String {
            args.get(index)
                .and_then(WireValue::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let int =
            |index: usize| -> i32 { args.get(index).and_then(WireValue::as_int).unwrap_or(0) };
        let reply = match method.name.as_str() {
            // `getPermissionFlags(String packageName, String permissionName, int userId)`
            "getPermissionFlags" => {
                let permission = string(1);
                vec![WireValue::Int(self.store().flags(&permission))]
            }
            // `shouldShowRequestPermissionRationale(String packageName, String permissionName, int userId)`
            "shouldShowRequestPermissionRationale" => {
                let permission = string(1);
                vec![WireValue::Bool(
                    self.store().should_show_rationale(&permission),
                )]
            }
            // `checkPermission(String packageName, String permissionName, int userId)`
            "checkPermission" => {
                let permission = string(1);
                vec![WireValue::Int(self.store().check(&permission))]
            }
            // `getPermissionInfo(String permissionName, String packageName, int userId)`
            // (code 3). SYSUI1 measured the dialog's `PackageManager.
            // getPermissionInfo` landing here, not on `IPackageManager`:
            // `PackageManager` -> `PermissionManager` -> `IPermissionManager`.
            // The reply is a `PermissionInfo` whose `nonLocalizedLabel` /
            // `nonLocalizedDescription` carry AOSP's English text, so the
            // framework's own `PermissionInfo.loadLabel` answers the real label
            // with no resource resolution. `null` for a permission Raydo cannot
            // describe (`NameNotFoundException` on the guest side).
            "getPermissionInfo" => {
                let permission = string(0);
                let info = self.store().permission_description(&permission);
                vec![WireValue::TypedObject(match info {
                    Some(info) => info.to_parcelable(),
                    None => Parcelable::Null,
                })]
            }
            // `getPermissionGroupInfo(String groupName, int flags)` (code 2):
            // a `PermissionGroupInfo` from the same catalog, `null` for an
            // unknown group.
            "getPermissionGroupInfo" => {
                let group = string(0);
                let info = self.store().group_description(&group);
                vec![WireValue::TypedObject(match info {
                    Some(info) => info.to_parcelable(),
                    None => Parcelable::Null,
                })]
            }
            // `queryPermissionsByGroup(String groupName, int userId)` (code 4):
            // `ParceledListSlice<PermissionInfo>`; a known group always answers
            // a (possibly empty) list, an unknown one `null`.
            "queryPermissionsByGroup" => {
                let group = string(0);
                // One guard, one answer: `permissions_in_group` builds owned
                // rows, so the lock is released before the reply is written.
                let (known, items) = {
                    let store = self.store();
                    let known = store.group_description(&group).is_some();
                    let items: Vec<WireValue> = store
                        .permissions_in_group(&group)
                        .iter()
                        .map(|info| WireValue::Parcelable(info.to_parcelable()))
                        .collect();
                    (known, items)
                };
                if !known && items.is_empty() {
                    return Ok(CallResult {
                        reply: vec![WireValue::TypedObject(Parcelable::Null)],
                        deliveries: Vec::new(),
                    });
                }
                vec![WireValue::TypedObject(
                    crate::parcelable::parceled_list_of(items),
                )]
            }
            // `getAllPermissionGroups(int flags)` (code 1):
            // `ParceledListSlice<PermissionGroupInfo>`.
            "getAllPermissionGroups" => {
                let items = self
                    .store()
                    .group_descriptions()
                    .iter()
                    .map(|info| WireValue::Parcelable(info.to_parcelable()))
                    .collect();
                vec![WireValue::TypedObject(
                    crate::parcelable::parceled_list_of(items),
                )]
            }
            // `checkUidPermission(int uid, String permissionName, int deviceId)`:
            // the framework's `Context.checkCallingPermission` path — the caller
            // is a **uid** (`Binder.getCallingUid()`), and BINDERPID is what
            // makes that uid the calling app's real one instead of 0.
            "checkUidPermission" => {
                let uid = int(0);
                let permission = string(1);
                vec![WireValue::Int(
                    self.store().check_uid_permission(uid as u32, &permission),
                )]
            }
            // `isPermissionRevokedByPolicy(...)`: no device policy on Raydo.
            "registerAttributionSource" => {
                let source = args
                    .first()
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "missing AttributionSourceState".to_string(),
                    })
                    .and_then(|value| {
                        crate::parcelable::attribution_source_state_data(value).map_err(|detail| {
                            ServiceError::BadRequest {
                                interface: interface.to_string(),
                                method: method.name.clone(),
                                detail,
                            }
                        })
                    })?;
                let token = source.token.map(|binder| binder.0);
                let identity = crate::declared::attribution_source_identity(&source);
                self.store().register_attribution_source(token, identity);
                Vec::new()
            }
            "isRegisteredAttributionSource" => {
                let source = args
                    .first()
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "missing AttributionSourceState".to_string(),
                    })
                    .and_then(|value| {
                        crate::parcelable::attribution_source_state_data(value).map_err(|detail| {
                            ServiceError::BadRequest {
                                interface: interface.to_string(),
                                method: method.name.clone(),
                                detail,
                            }
                        })
                    })?;
                let token = source.token.map(|binder| binder.0);
                let identity = crate::declared::attribution_source_identity(&source);
                vec![WireValue::Bool(
                    self.store()
                        .is_attribution_source_registered(token, &identity),
                )]
            }
            "isPermissionRevokedByPolicy" => vec![WireValue::Bool(false)],
            "getAllowlistedRestrictedPermissions"
            | "getAutoRevokeExemptionRequestedPackages"
            | "getAutoRevokeExemptionGrantedPackages"
            | "getEnabledNotificationListenerPackages" => {
                vec![WireValue::List(Some(Vec::new()))]
            }
            "isAutoRevokeExempted" => vec![WireValue::Bool(false)],
            // `grantRuntimePermission(String packageName, String permissionName, int userId)`
            "grantRuntimePermission" => {
                let package = string(0);
                let permission = string(1);
                self.store().grant_runtime(&package, &permission);
                Vec::new()
            }
            // `revokePostNotificationPermissionWithoutKillForTest(String packageName, int userId)`
            "revokePostNotificationPermissionWithoutKillForTest" => {
                let package = string(0);
                self.store()
                    .revoke_post_notification_without_kill(&package);
                Vec::new()
            }
            // `revokeRuntimePermission(String packageName, String permissionName, int userId, String reason)`
            "revokeRuntimePermission" => {
                let package = string(0);
                let permission = string(1);
                let reason = args
                    .get(3)
                    .and_then(WireValue::as_str)
                    .filter(|text| !text.is_empty());
                self.store()
                    .revoke_runtime(&package, &permission, reason);
                Vec::new()
            }
            // `updatePermissionFlags(String packageName, String permissionName,
            //  int flagMask, int flagValues, int userId)` and the legacy
            // 3-arg form. Only the two flags this store models are applied;
            // a mask bit Raydo does not model (`POLICY_FIXED`, `SYSTEM_FIXED`)
            // is refused instead of silently dropped.
            "updatePermissionFlags" | "updatePermissionFlagsForAllApps" => {
                let permission = string(1);
                let mask = int(2);
                let values = int(3);
                let modelled = crate::permissions::FLAG_PERMISSION_USER_SET
                    | crate::permissions::FLAG_PERMISSION_USER_FIXED;
                if mask & !modelled != 0 {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: DESCRIPTOR.to_string(),
                        code: method.code,
                        method: format!(
                            "updatePermissionFlags mask {mask:#x}: only USER_SET/USER_FIXED are modelled"
                        ),
                    });
                }
                let mut store = self.store();
                if mask & crate::permissions::FLAG_PERMISSION_USER_SET != 0 {
                    store.set_user_set(
                        &permission,
                        values & crate::permissions::FLAG_PERMISSION_USER_SET != 0,
                    );
                }
                if mask & crate::permissions::FLAG_PERMISSION_USER_FIXED != 0 {
                    store.set_user_fixed(
                        &permission,
                        values & crate::permissions::FLAG_PERMISSION_USER_FIXED != 0,
                    );
                }
                Vec::new()
            }
            "getSplitPermissions" => vec![crate::value::Value::List(Some(Vec::new()))],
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

pub fn validate_config(config: &ModuleConfig) -> Result<()> {
    let value = config.to_json();
    let Some(map) = value.as_object() else {
        return Ok(());
    };
    for (key, value) in map {
        if !CONFIG_KEYS.contains(&key.as_str()) {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown config key {key:?}; accepted keys: {}",
                    CONFIG_KEYS.join(", ")
                ),
            });
        }
        match key.as_str() {
            "grant" | "deny" | "deny_never_ask_again" => {
                let valid = value
                    .as_array()
                    .is_some_and(|items| items.iter().all(Value::is_string));
                if !valid {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "config key {key:?} must be an array of permission name strings"
                        ),
                    });
                }
            }
            CONFIG_SYSTEM_UI | CONFIG_APK => {
                if !value.is_string() {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("config key {key:?} must be a string"),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Apply a launch-config `grant`/`deny`/`deny_never_ask_again` list.
fn apply_config(store: &mut PermissionStore, config: &ModuleConfig) -> Result<Value> {
    let mut granted: Vec<String> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut never: Vec<String> = Vec::new();
    for permission in config.string_array("grant") {
        store.grant(&permission);
        granted.push(permission);
    }
    for permission in config.string_array("deny") {
        store.deny(&permission, false);
        denied.push(permission);
    }
    for permission in config.string_array("deny_never_ask_again") {
        store.deny(&permission, true);
        never.push(permission);
    }
    Ok(json!({
        "granted": granted,
        "denied": denied,
        "denied_never_ask_again": never,
    }))
}

/// Resolve the host APK path for `system.permissions`'s controller app.
///
/// Order: `config: {"apk": ...}`, then `RAYDO_PERMISSION_CONTROLLER_APK`, then
/// the installed image path (`APK_IMAGE_REL` via `workspace_path`, checking
/// `$RAYDO_HOME` first), then the workspace fixture build (`APK_REL`).
#[must_use]
pub fn controller_apk(config: &ModuleConfig) -> std::path::PathBuf {
    if let Some(path) = config.string(CONFIG_APK).filter(|path| !path.is_empty()) {
        return std::path::PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os(APK_ENV) {
        if !path.is_empty() {
            return std::path::PathBuf::from(path);
        }
    }
    if let Some(image) = crate::workspace_path(APK_IMAGE_REL) {
        return image;
    }
    crate::workspace_path(APK_REL).unwrap_or_else(|| std::path::PathBuf::from(APK_REL))
}

/// The host APK this module's declared **system app** installs
/// (`crate::module::system_apks`).
///
/// `config: {"apk": …}` first, then `RAYDO_PERMISSION_CONTROLLER_APK`, then the
/// installed image path (`APK_IMAGE_REL`), then the workspace build output.
/// `None` when `module`/`app` is not this module's.
#[must_use]
pub fn system_app_apk(module: &str, app: &str, config: &ModuleConfig) -> Option<std::path::PathBuf> {
    (module == MODULE_ID && app == PERMISSION_CONTROLLER_PACKAGE).then(|| controller_apk(config))
}

impl Module for PermissionsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "{profile} is not implemented: the runtime-permission store is the real implementation; use `real`"
                ),
            });
        }
        validate_config(config)?;
        // The session's table, when `core` published one, so `checkPermission`
        // (ATMS/PMS) and this module cannot disagree. A bare host (the
        // conformance kit) gets a fresh table, published for the same reason.
        let store = match host.permission_store() {
            Some(store) => store,
            None => {
                let store = Arc::new(Mutex::new(PermissionStore::new()));
                host.set_permission_store(Arc::clone(&store));
                store
            }
        };
        let appops = match host.appops_state() {
            Some(state) => state,
            None => {
                let state = Arc::new(Mutex::new(AppOpsState::new()));
                host.set_appops_state(Arc::clone(&state));
                state
            }
        };
        let dialogs = match config.string(CONFIG_SYSTEM_UI) {
            None | Some("dialogs" | "on" | "true") => true,
            Some("off" | "false" | "none") => false,
            Some(other) => {
                return Err(ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!(
                        "system_ui {other:?} is not a value: use \"dialogs\" (the real profile's default) or \"off\""
                    ),
                })
            }
        };
        {
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.set_dialogs(dialogs);
        }
        self.configured = Some({
            let mut configured = apply_config(
                &mut store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                config,
            )?;
            configured["system_ui"] = json!(if dialogs { "dialogs" } else { "off" });
            configured
        });
        // Registered through the factory path (`IPermissionManager` is in the
        // decoded `raydo-aidl` tables), so the decoded argument list reaches
        // `call` and the reply is written through the same codec the framework's
        // proxy reads. The descriptor is the one `core` registered, which is what
        // makes the takeover an *overwrite* `end_scope` can restore.
        let service_store = Arc::clone(&store);
        host.register(SERVICE_NAME, DESCRIPTOR, move |_wiring| {
            Box::new(PermissionsService {
                store: Arc::clone(&service_store),
            }) as Box<dyn ServiceObject>
        });
        host.register_dynamic_named(
            "permission_checker",
            CHECKER_DESCRIPTOR,
            Box::new(PermissionCheckerNode {
                store: Arc::clone(&store),
                appops: Arc::clone(&appops),
            }),
        );
        self.store = Some(store);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        // `end_scope` restores core's `IPermissionManager` registration and the
        // host's previous store slot. The table itself is *not* dropped: it is
        // the session's permission state, and `core`'s check paths keep reading
        // it, which is what "detach restores the core answer" means. Dialogs go
        // off with the module: a request must not be routed to a controller
        // whose service layer is detached.
        if let Some(store) = self.store.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_dialogs(false);
        }
        self.store = None;
        self.configured = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(store) = self.store.as_ref() else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        };
        let mut store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match op {
            "grant" => {
                let permission = string_arg(args, "permission")?;
                store.grant(&permission);
                Ok(json!({"granted": permission, "state": store.check(&permission)}))
            }
            "deny" => {
                let permission = string_arg(args, "permission")?;
                let never = args
                    .get("never_ask_again")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                store.deny(&permission, never);
                Ok(json!({
                    "denied": permission,
                    "never_ask_again": never,
                    "state": store.check(&permission),
                    "rationale": store.should_show_rationale(&permission),
                }))
            }
            "revoke" => {
                let permission = string_arg(args, "permission")?;
                store.revoke(&permission);
                Ok(json!({"revoked": permission, "state": store.check(&permission)}))
            }
            "state" => {
                let mut state = store.to_json();
                state["attached"] = json!(true);
                state["configuration"] = self.configured.clone().unwrap_or(Value::Null);
                Ok(state)
            }
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module implements {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            let granted = self
                .store
                .as_ref()
                .map(|store| {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .to_json()
                })
                .unwrap_or(Value::Null);
            let granted_count = granted
                .get("permissions")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter(|row| row.get("granted").and_then(Value::as_bool) == Some(true))
                        .count()
                })
                .unwrap_or(0);
            let dialogs = self.store.as_ref().is_some_and(|store| {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dialogs_enabled()
            });
            report.reason = Some(format!(
                "real runtime-permission store: {granted_count} granted permission(s) seen by both checkPermission paths; system UI {}",
                if dialogs {
                    "dialogs: requestPermissions is answered by the com.android.permissioncontroller guest system app"
                } else {
                    "off: requestPermissions answers the structured PERMISSION_UI_UNAVAILABLE"
                }
            ));
        }
        report
    }
}

/// `PERMISSION_GRANTED` is re-exported so a caller reading this module's JSON
/// can compare against the same constant the services use.
pub const GRANTED: i32 = PERMISSION_GRANTED;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_unknown_keys_and_names_accepted_keys() {
        let valid = ModuleConfig::from_json(
            MODULE_ID,
            &json!({
                "grant": ["android.permission.CAMERA"],
                "deny": ["android.permission.RECORD_AUDIO"],
                "deny_never_ask_again": ["android.permission.POST_NOTIFICATIONS"],
                "system_ui": "off",
                "apk": "/tmp/controller.apk"
            }),
        )
        .unwrap();
        validate_config(&valid).expect("known keys accepted");

        for (value, needle) in [
            (json!({"grant": ["android.permission.CAMERA"], "extra": true}), "unknown config key"),
            (json!({"grants": []}), "unknown config key"),
            (json!({"grant": "android.permission.CAMERA"}), "array"),
            (json!({"deny": [1]}), "array"),
            (json!({"system_ui": 1}), "string"),
            (json!({"apk": false}), "string"),
        ] {
            let config = ModuleConfig::from_json(MODULE_ID, &value).unwrap();
            let error = validate_config(&config).expect_err("bad config refused");
            let ServiceError::ModuleRejected { module, detail } = &error else {
                panic!("expected ModuleRejected, got {error:?}");
            };
            assert_eq!(*module, MODULE_ID);
            assert!(detail.contains(needle), "{detail}");
            if needle == "unknown config key" {
                for key in CONFIG_KEYS {
                    assert!(detail.contains(key), "{detail}");
                }
            }
        }

        let mut spec = crate::module::ModuleSpec::new(MODULE_ID, Profile::Real);
        spec.config = ModuleConfig::from_json(MODULE_ID, &json!({"extra": 1})).unwrap();
        let error = crate::module::validate_specs(&[spec]).expect_err("unknown key before attach");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
    }

    #[test]
    fn permission_checker_answers_permission_checks_from_the_shared_store() {
        const PACKAGE: &str = "dev.acos.fixtures.audiorecordprobe";
        const OP_RECORD_AUDIO: i32 = 27;
        fn ask(
            node: &mut PermissionCheckerNode,
            code: u32,
            package: &str,
            head: impl Fn(&mut Parcel),
        ) -> i32 {
            let mut request = Parcel::new();
            head(&mut request);
            request.write_int32(1);
            let start = request.data_position();
            request.write_int32(0);
            request.write_int32(42);
            request.write_int32(10_192);
            request.write_string16(package).unwrap();
            request.write_string16_opt(None).unwrap();
            request.write_strong_binder_opt(None);
            request.write_int32(-1);
            request.write_int32(-1);
            let end = request.data_position();
            request.set_data_position(start);
            request.write_int32((end - start) as i32);
            request.set_data_position(0);
            let mut reply = Parcel::new();
            assert!(node
                .raw_transact(CHECKER_DESCRIPTOR, code, &mut request, &mut reply)
                .unwrap());
            reply.set_data_position(0);
            assert_eq!(reply.read_int32().unwrap(), 0);
            reply.read_int32().unwrap()
        }
        let permission = |p: &mut Parcel| {
            p.write_string16("android.permission.RECORD_AUDIO").unwrap();
        };
        let op = |p: &mut Parcel| {
            p.write_int32(OP_RECORD_AUDIO);
        };
        let store = Arc::new(Mutex::new(PermissionStore::for_package(PACKAGE, &[])));
        store
            .lock()
            .unwrap()
            .set_uid_grants(vec![(10_192, PACKAGE.to_string(), Vec::new())]);
        let mut node = PermissionCheckerNode {
            store: Arc::clone(&store),
            appops: Arc::new(Mutex::new(AppOpsState::new())),
        };
        assert_eq!(ask(&mut node, 1, PACKAGE, permission), CHECKER_HARD_DENIED);
        assert_eq!(ask(&mut node, 3, PACKAGE, op), CHECKER_HARD_DENIED);
        store.lock().unwrap().grant("android.permission.RECORD_AUDIO");
        assert_eq!(ask(&mut node, 1, PACKAGE, permission), CHECKER_GRANTED);
        assert_eq!(ask(&mut node, 3, PACKAGE, op), CHECKER_GRANTED);
        assert_eq!(ask(&mut node, 3, "com.example.other", op), CHECKER_HARD_DENIED);
    }

    #[test]
    fn the_manifest_is_valid_and_declares_the_takeover() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().replaces, &["permission"]);
    }

    #[test]
    fn resolves_installed_prefix_before_checkout_and_respects_overrides() {
        let env = crate::test_env::EnvGuard::new(&["RAYDO_HOME", APK_ENV]);
        let home = crate::test_env::TempDir::new("permissions-home");
        let installed_apk = home.path().join(APK_IMAGE_REL);
        std::fs::create_dir_all(installed_apk.parent().expect("parent"))
            .expect("create system-apps dir");
        std::fs::write(&installed_apk, b"fake-apk")
            .expect("write installed permissioncontroller apk");

        env.set("RAYDO_HOME", home.path());
        env.remove(APK_ENV);

        let default_cfg = ModuleConfig::default();
        assert_eq!(controller_apk(&default_cfg), installed_apk);
        assert_eq!(
            system_app_apk(MODULE_ID, PERMISSION_CONTROLLER_PACKAGE, &default_cfg),
            Some(installed_apk.clone())
        );
        assert_eq!(system_app_apk(MODULE_ID, "com.other", &default_cfg), None);

        let empty_cfg =
            ModuleConfig::from_json(MODULE_ID, &json!({ CONFIG_APK: "" })).expect("empty cfg");
        env.set(APK_ENV, "");
        assert_eq!(controller_apk(&empty_cfg), installed_apk);

        let env_override = home.path().join("env-override.apk");
        env.set(APK_ENV, &env_override);
        assert_eq!(controller_apk(&default_cfg), env_override);

        let cfg_override = home.path().join("cfg-override.apk");
        let cfg = ModuleConfig::from_json(
            MODULE_ID,
            &json!({ CONFIG_APK: cfg_override.to_string_lossy() }),
        )
        .expect("cfg");
        assert_eq!(controller_apk(&cfg), cfg_override);
    }
}

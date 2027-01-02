use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;
use serde_json::Value as Json;

use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable;
use crate::pms::PmsState;
use crate::value::{Parcelable, Value};

pub const MODULE_ID: &str = "system.launcherapps";
pub const SERVICE_NAME: &str = "launcherapps";
pub const DESCRIPTOR: &str = "android.content.pm.ILauncherApps";

const TX_ADD_LISTENER: u32 = 1;
const TX_REMOVE_LISTENER: u32 = 2;
const TX_GET_LAUNCHER_ACTIVITIES: u32 = 3;
const TX_RESOLVE_LAUNCHER_ACTIVITY: u32 = 4;
const TX_START_ACTIVITY_AS_USER: u32 = 6;
const TX_GET_ACTIVITY_LAUNCH_INTENT: u32 = 7;
const TX_SHOW_APP_DETAILS_AS_USER: u32 = 8;
const TX_IS_PACKAGE_ENABLED: u32 = 9;
const TX_GET_SUSPENDED_LAUNCHER_EXTRAS: u32 = 10;
const TX_IS_ACTIVITY_ENABLED: u32 = 11;
const TX_GET_APPLICATION_INFO: u32 = 12;
const TX_GET_APP_USAGE_LIMIT: u32 = 13;
const TX_GET_SHORTCUTS: u32 = 14;
const TX_HAS_SHORTCUT_HOST_PERMISSION: u32 = 20;
const TX_GET_SHORTCUT_CONFIG_ACTIVITIES: u32 = 22;
const TX_GET_SHORTCUT_CONFIG_ACTIVITY_INTENT: u32 = 23;
const TX_GET_ALL_SESSIONS: u32 = 26;

const NO_CONTROLS: [ControlOp; 0] = [];

static MANIFEST: ModuleManifest = ModuleManifest {
    id: MODULE_ID,
    version: "1.0.0",
    summary: "launcher apps: installed launcher activities and package state from the session package table",
    process_initializers: &[],
    features: &[],
    services: &[ServiceProvide {
        name: SERVICE_NAME,
        descriptor: DESCRIPTOR,
    }],
    providers: &[],
    broadcasts: &[],
    windows: &[],
    system_apps: &[],
    requires: &[],
    requires_host_tools: &[],
    replaces: &[],
    profiles: &[Profile::Real],
    budget: Budget {
        ram_mib: 2,
        startup_ms: 5,
    },
    attach: AttachMode::Hot,
    controls: &NO_CONTROLS,
    security: SecurityClass::InProcess,
};

pub struct LauncherAppsModule {
    profile: Profile,
}

impl LauncherAppsModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
        }
    }

    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        &MANIFEST
    }
}

impl Default for LauncherAppsModule {
    fn default() -> Self {
        Self::new()
    }
}

struct LauncherAppsService {
    pms: Arc<Mutex<PmsState>>,
}

fn bad(method: &str, error: impl ToString) -> ServiceError {
    ServiceError::BadRequest {
        interface: DESCRIPTOR.to_string(),
        method: method.to_string(),
        detail: error.to_string(),
    }
}

fn read_user(data: &mut Parcel, method: &str) -> Result<i32> {
    let present = data.read_int32().map_err(|e| bad(method, e))?;
    if present == 0 {
        return Ok(0);
    }
    data.read_int32().map_err(|e| bad(method, e))
}

fn read_component(data: &mut Parcel, method: &str) -> Result<Option<(String, String)>> {
    let present = data.read_int32().map_err(|e| bad(method, e))?;
    if present == 0 {
        return Ok(None);
    }
    let package = data.read_string16().map_err(|e| bad(method, e))?;
    let class = data.read_string16().map_err(|e| bad(method, e))?;
    match (package, class) {
        (Some(package), Some(class)) => Ok(Some((package, class))),
        _ => Ok(None),
    }
}

fn write_typed(reply: &mut Parcel, value: Option<&Parcelable>) -> Result<()> {
    write_no_exception(reply);
    match value {
        Some(value) => {
            reply.write_int32(1);
            parcelable::write_payload(reply, value)?;
        }
        None => reply.write_int32(0),
    }
    Ok(())
}

fn write_slice(reply: &mut Parcel, items: Vec<Value>) -> Result<()> {
    write_no_exception(reply);
    reply.write_int32(1);
    parcelable::write_payload(reply, &parcelable::parceled_list_of(items))?;
    Ok(())
}

fn launcher_info(
    activity: &crate::pms::ActivityInfo,
    app: &crate::pms::AppInfo,
    enabled: bool,
    user_id: i32,
) -> Parcelable {
    Parcelable::ordered(
        "android.content.pm.LauncherActivityInfoInternal",
        vec![
            Value::Parcelable(activity.to_parcelable_with_flags_and_enabled(
                app,
                0,
                enabled,
            )),
            Value::Parcelable(Parcelable::ordered(
                "android.content.pm.IncrementalStatesInfo",
                vec![Value::Bool(false), Value::Float(0.0), Value::Long(0)],
            )),
            Value::Parcelable(Parcelable::ordered(
                "android.os.UserHandle",
                vec![Value::Int(user_id)],
            )),
        ],
    )
}

impl LauncherAppsService {
    fn launcher_activities(&self, package_name: Option<&str>, user_id: i32) -> Vec<Parcelable> {
        let state = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let intent = crate::ams::IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.LAUNCHER".into()],
            package: package_name.filter(|p| !p.is_empty()).map(str::to_string),
            ..Default::default()
        };
        let db = crate::ams::ManifestDb {
            packages: state.packages.iter().map(|r| r.manifest.clone()).collect(),
            ..Default::default()
        };
        let mut items = Vec::new();
        for declared in db.matching_activities(&intent) {
            if !state.is_component_enabled(&declared.package, &declared.class) {
                continue;
            }
            let Some(record) = state.lookup(Some(&declared.package)) else {
                continue;
            };
            if !record.app_enabled {
                continue;
            }
            let Some(activity) = record
                .package
                .activities
                .iter()
                .find(|activity| activity.name == declared.class)
            else {
                continue;
            };
            items.push(launcher_info(activity, &record.app, true, user_id));
        }
        items
    }

    fn resolve_activity(
        &self,
        component: Option<(String, String)>,
        user_id: i32,
    ) -> Option<Parcelable> {
        let (package, class) = component?;
        let state = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = state.lookup(Some(&package))?;
        if !record.app_enabled || !state.is_component_enabled(&package, &class) {
            return None;
        }
        let declared = record
            .manifest
            .activities
            .iter()
            .find(|activity| activity.class == class)?;
        let intent = crate::ams::IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.LAUNCHER".into()],
            ..Default::default()
        };
        if !declared.filters.iter().any(|filter| filter.matches(&intent)) {
            return None;
        }
        let activity = record
            .package
            .activities
            .iter()
            .find(|activity| activity.name == class)?;
        Some(launcher_info(activity, &record.app, true, user_id))
    }
}

impl ServiceObject for LauncherAppsService {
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

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        match code {
            TX_ADD_LISTENER => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("addOnAppsChangedListener", e))?;
                let _listener = data
                    .read_strong_binder()
                    .map_err(|e| bad("addOnAppsChangedListener", e))?;
                write_no_exception(reply);
                Ok(true)
            }
            TX_REMOVE_LISTENER => {
                let _listener = data
                    .read_strong_binder()
                    .map_err(|e| bad("removeOnAppsChangedListener", e))?;
                write_no_exception(reply);
                Ok(true)
            }
            TX_GET_LAUNCHER_ACTIVITIES => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getLauncherActivities", e))?;
                let package = data
                    .read_string16()
                    .map_err(|e| bad("getLauncherActivities", e))?;
                let user = read_user(data, "getLauncherActivities")?;
                let items = self.launcher_activities(package.as_deref(), user);
                write_slice(reply, items.into_iter().map(Value::Parcelable).collect())?;
                Ok(true)
            }
            TX_RESOLVE_LAUNCHER_ACTIVITY => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("resolveLauncherActivityInternal", e))?;
                let component = read_component(data, "resolveLauncherActivityInternal")?;
                let user = read_user(data, "resolveLauncherActivityInternal")?;
                let resolved = self.resolve_activity(component, user);
                write_typed(reply, resolved.as_ref())?;
                Ok(true)
            }
            TX_IS_PACKAGE_ENABLED => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("isPackageEnabled", e))?;
                let package = data
                    .read_string16()
                    .map_err(|e| bad("isPackageEnabled", e))?
                    .unwrap_or_default();
                let _user = read_user(data, "isPackageEnabled")?;
                let state = self
                    .pms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let enabled = state
                    .lookup(Some(&package))
                    .is_some_and(|record| record.app_enabled);
                write_no_exception(reply);
                reply.write_int32(i32::from(enabled));
                Ok(true)
            }
            TX_IS_ACTIVITY_ENABLED => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("isActivityEnabled", e))?;
                let component = read_component(data, "isActivityEnabled")?;
                let _user = read_user(data, "isActivityEnabled")?;
                let enabled = component.is_some_and(|(package, class)| {
                    let state = self
                        .pms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(record) = state.lookup(Some(&package)) else {
                        return false;
                    };
                    record.app_enabled
                        && record
                            .package
                            .activities
                            .iter()
                            .any(|activity| activity.name == class)
                        && state.is_component_enabled(&package, &class)
                });
                write_no_exception(reply);
                reply.write_int32(i32::from(enabled));
                Ok(true)
            }
            TX_GET_APPLICATION_INFO => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getApplicationInfo", e))?;
                let package = data
                    .read_string16()
                    .map_err(|e| bad("getApplicationInfo", e))?
                    .unwrap_or_default();
                let flags = data
                    .read_int32()
                    .map_err(|e| bad("getApplicationInfo", e))?;
                let _user = read_user(data, "getApplicationInfo")?;
                let state = self
                    .pms
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let info = state
                    .lookup(Some(&package))
                    .filter(|record| record.app_enabled)
                    .map(|record| record.app.to_parcelable_with_flags(i64::from(flags)));
                write_typed(reply, info.as_ref())?;
                Ok(true)
            }
            TX_GET_ALL_SESSIONS => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getAllSessions", e))?;
                write_slice(reply, Vec::new())?;
                Ok(true)
            }
            TX_GET_SUSPENDED_LAUNCHER_EXTRAS => {
                let _package = data
                    .read_string16()
                    .map_err(|e| bad("getSuspendedPackageLauncherExtras", e))?;
                let _user = read_user(data, "getSuspendedPackageLauncherExtras")?;
                write_typed(reply, None)?;
                Ok(true)
            }
            TX_GET_APP_USAGE_LIMIT => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getAppUsageLimit", e))?;
                let _package = data
                    .read_string16()
                    .map_err(|e| bad("getAppUsageLimit", e))?;
                let _user = read_user(data, "getAppUsageLimit")?;
                write_typed(reply, None)?;
                Ok(true)
            }
            TX_GET_SHORTCUTS => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getShortcuts", e))?;
                let _ = data
                    .read_int32()
                    .map_err(|e| bad("getShortcuts", e))?;
                write_slice(reply, Vec::new())?;
                Ok(true)
            }
            TX_HAS_SHORTCUT_HOST_PERMISSION => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("hasShortcutHostPermission", e))?;
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            TX_GET_SHORTCUT_CONFIG_ACTIVITIES => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getShortcutConfigActivities", e))?;
                let _package = data
                    .read_string16()
                    .map_err(|e| bad("getShortcutConfigActivities", e))?;
                let _user = read_user(data, "getShortcutConfigActivities")?;
                write_slice(reply, Vec::new())?;
                Ok(true)
            }
            TX_GET_SHORTCUT_CONFIG_ACTIVITY_INTENT => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getShortcutConfigActivityIntent", e))?;
                let _component = read_component(data, "getShortcutConfigActivityIntent")?;
                let _user = read_user(data, "getShortcutConfigActivityIntent")?;
                write_typed(reply, None)?;
                Ok(true)
            }
            TX_GET_ACTIVITY_LAUNCH_INTENT => {
                let _calling = data
                    .read_string16()
                    .map_err(|e| bad("getActivityLaunchIntent", e))?;
                let _component = read_component(data, "getActivityLaunchIntent")?;
                let _user = read_user(data, "getActivityLaunchIntent")?;
                write_typed(reply, None)?;
                Ok(true)
            }
            TX_START_ACTIVITY_AS_USER | TX_SHOW_APP_DETAILS_AS_USER => {
                crate::exception::write_exception(
                    reply,
                    crate::exception::EX_UNSUPPORTED_OPERATION,
                    "launcher activity starts are not supported on Raydo",
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl Module for LauncherAppsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        &MANIFEST
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        _config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "profile real is required for launcher apps".into(),
            });
        }
        let pms = host.pms_state().ok_or_else(|| ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: "package manager state is unavailable".into(),
        })?;
        host.register_dynamic_named(
            SERVICE_NAME,
            DESCRIPTOR,
            Box::new(LauncherAppsService { pms }),
        );
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, _args: &Json) -> Result<Json> {
        Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("module is off, so {op:?} was not applied"),
        })
    }

    fn report(&self) -> ModuleReport {
        ModuleReport::of(&MANIFEST, self.profile)
    }
}

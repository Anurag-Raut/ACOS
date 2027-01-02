use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, OffNode,
    Profile, SecurityClass, ServiceProvide,
};
use crate::projection::{
    ProjectionManagerNode, MANAGER_DESCRIPTOR, SERVICE_NAME, SYSTEMUI_PACKAGE,
};

pub const MODULE_ID: &str = "system.media-projection";
pub const FOREGROUND_SERVICE_PERMISSION: &str =
    "android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION";
pub const CONFIG_APK: &str = "apk";
pub const APK_ENV: &str = "RAYDO_SYSTEMUI_APK";
pub const APK_IMAGE_REL: &str = ".cache/boot/android-34/system-apps/com.android.systemui.apk";
pub const APK_REL: &str = "fixtures/build/apps/systemui.apk";

const CONTROL_OPS: [ControlOp; 1] = [ControlOp {
    name: "status",
    args: "none — whether the media projection service and system UI consent app are staged",
}];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "MediaProjection consent and token service (`IMediaProjectionManager`) backed by the system UI consent activity (`com.android.systemui.media.MediaProjectionPermissionActivity`), the Android 14 foreground-service and one-use token rules, and projection virtual displays that deliver Session frames to the app's Surface",
        services: &[ServiceProvide {
            name: SERVICE_NAME,
            descriptor: MANAGER_DESCRIPTOR,
        }],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[SYSTEMUI_PACKAGE],
        requires: &[],
        requires_host_tools: &[],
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

#[must_use]
pub fn systemui_apk(config: &ModuleConfig) -> PathBuf {
    if let Some(path) = config.string(CONFIG_APK).filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os(APK_ENV) {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    if let Some(image) = crate::workspace_path(APK_IMAGE_REL) {
        return image;
    }
    crate::workspace_path(APK_REL).unwrap_or_else(|| PathBuf::from(APK_REL))
}

#[must_use]
pub fn system_app_apk(module: &str, app: &str, config: &ModuleConfig) -> Option<PathBuf> {
    (module == MODULE_ID && app == SYSTEMUI_PACKAGE).then(|| systemui_apk(config))
}

pub struct MediaProjectionModule {
    profile: Profile,
    apk: Option<PathBuf>,
}

impl MediaProjectionModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            apk: None,
        }
    }

    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for MediaProjectionModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for MediaProjectionModule {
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
                detail: format!("profile {profile} is not supported; use `real` or `off`"),
            });
        }
        let state = host.projection_state().ok_or_else(|| ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: "media projection state is not published by this host".to_string(),
        })?;
        host.register_dynamic_named(
            SERVICE_NAME,
            MANAGER_DESCRIPTOR,
            Box::new(ProjectionManagerNode::new(Arc::clone(&state))),
        );
        self.apk = Some(systemui_apk(config));
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        self.apk = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, _args: &Value) -> Result<Value> {
        if !self.profile.is_attached() {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        }
        match op {
            "status" => Ok(json!({
                "attached": true,
                "service": SERVICE_NAME,
                "systemui_package": SYSTEMUI_PACKAGE,
                "apk": self.apk.as_ref().map(|path| path.display().to_string()),
            })),
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("unknown control op {other:?}; supported: status"),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            report.reason = Some(format!(
                "real MediaProjection service `{SERVICE_NAME}` with Android 14 token rules and system UI consent activity in `{SYSTEMUI_PACKAGE}`; projection virtual displays deliver Session frames to the app Surface"
            ));
        }
        report
    }

    fn off_nodes(&self) -> Vec<OffNode> {
        vec![OffNode {
            service: SERVICE_NAME,
            descriptor: MANAGER_DESCRIPTOR,
            node: Box::new(OffMediaProjection),
        }]
    }
}

struct OffMediaProjection;

impl ServiceObject for OffMediaProjection {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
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
        _data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != MANAGER_DESCRIPTOR {
            return Ok(false);
        }
        crate::exception::write_exception(
            reply,
            crate::exception::EX_UNSUPPORTED_OPERATION,
            &format!("media_projection is off; transaction code {code} was not handled"),
        )?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_valid_and_hot() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().attach, AttachMode::Hot);
        assert_eq!(manifest_ref().system_apps, &[SYSTEMUI_PACKAGE]);
        assert_eq!(manifest_ref().services.len(), 1);
    }

    #[test]
    fn module_owns_the_systemui_apk() {
        let config = ModuleConfig::default();
        let path = system_app_apk(MODULE_ID, SYSTEMUI_PACKAGE, &config).expect("path");
        assert!(path.ends_with("systemui.apk"));
        assert_eq!(system_app_apk(MODULE_ID, "com.other", &config), None);
        assert_eq!(system_app_apk("system.wallpaper", SYSTEMUI_PACKAGE, &config), None);
    }

    #[test]
    fn attach_registers_manager_and_off_reports_honest_error() {
        let mut host = ServiceHost::standard();
        let mut registry = crate::ModuleRegistry::standard();
        registry
            .attach(
                &mut host,
                MODULE_ID,
                Profile::Real,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let binder = host
            .check_service(SERVICE_NAME)
            .expect("check")
            .expect("media_projection service registered");
        let mut data = raydo_parcel::Parcel::new();
        data.write_interface_token(MANAGER_DESCRIPTOR).expect("token");
        let method = 4u32;
        data.write_strong_binder_opt(Some(raydo_parcel::BinderId(1)));
        data.set_data_position(0);
        let mut reply = raydo_parcel::Parcel::new();
        host.transact(binder, method, &mut data, &mut reply, 0)
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
        assert_eq!(reply.read_int32().expect("bool"), 0);
        registry.detach(&mut host, MODULE_ID).expect("detach");
        let off = host
            .check_service(SERVICE_NAME)
            .expect("check")
            .expect("tombstone");
        let mut data = raydo_parcel::Parcel::new();
        data.write_interface_token(MANAGER_DESCRIPTOR).expect("token");
        data.set_data_position(0);
        let mut reply = raydo_parcel::Parcel::new();
        host.transact(off, method, &mut data, &mut reply, 0)
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(
            reply.read_int32().expect("exception"),
            crate::exception::EX_UNSUPPORTED_OPERATION
        );
    }

    #[test]
    fn systemui_fixture_declares_the_consent_activity() {
        let apk_path = crate::workspace_path(APK_REL).expect("systemui fixture path");
        assert!(apk_path.exists(), "the systemui fixture is built: {}", apk_path.display());
        let apk = raydo_apk::Apk::open(&apk_path).expect("open systemui apk");
        let manifest = apk.manifest().expect("parse manifest");
        assert_eq!(manifest.package, SYSTEMUI_PACKAGE);
        let activity = manifest
            .activities
            .iter()
            .find(|component| {
                component.name == "com.android.systemui.media.MediaProjectionPermissionActivity"
            })
            .expect("consent activity declared");
        assert_eq!(activity.exported, Some(true));
        assert_eq!(activity.launch_mode.as_deref(), Some("singleTop"));
    }
}

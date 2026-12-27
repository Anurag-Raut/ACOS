use std::path::PathBuf;

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, OffNode,
    Profile, SecurityClass, ServiceProvide,
};

pub const MODULE_ID: &str = "system.wallpaper";
pub const LIVEPICKER_PACKAGE: &str = "com.android.wallpaper.livepicker";
pub const SERVICE_NAME: &str = "wallpaper";
pub const DESCRIPTOR: &str = "android.app.IWallpaperManager";
pub const CONFIG_APK: &str = "apk";
pub const APK_ENV: &str = "ACOS_LIVEPICKER_APK";
pub const APK_IMAGE_REL: &str =
    ".cache/boot/android-34/system-apps/com.android.wallpaper.livepicker.apk";
pub const APK_REL: &str = "fixtures/build/apps/livepicker.apk";

const CONTROL_OPS: [ControlOp; 1] = [ControlOp {
    name: "status",
    args: "none — whether the live wallpaper chooser system app is staged",
}];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "live wallpaper chooser system app (`com.android.wallpaper.livepicker`) answering ACTION_LIVE_WALLPAPER_CHOOSER, ACTION_CHANGE_LIVE_WALLPAPER and ACTION_SET_WALLPAPER with the real WallpaperService.Engine preview; no wallpaper is persisted and setWallpaperComponent stays unsupported",
        services: &[ServiceProvide {
            name: SERVICE_NAME,
            descriptor: DESCRIPTOR,
        }],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[LIVEPICKER_PACKAGE],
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
pub fn livepicker_apk(config: &ModuleConfig) -> PathBuf {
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
    (module == MODULE_ID && app == LIVEPICKER_PACKAGE).then(|| livepicker_apk(config))
}

struct WallpaperServiceObject;

impl ServiceObject for WallpaperServiceObject {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        _args: &[crate::value::Value],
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
        data: &mut acos_parcel::Parcel,
        reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        let Some(method) = acos_aidl::lookup(interface, code) else {
            return Ok(false);
        };
        let answer = match method.name.as_str() {
            "getWallpaperColors"
            | "getWallpaperInfo"
            | "getWallpaperInfoWithFlags"
            | "isWallpaperSupported"
            | "isSetWallpaperAllowed" => Some(0),
            "getWallpaperIdForUser" => Some(-1),
            "registerWallpaperColorsCallback" | "unregisterWallpaperColorsCallback" => None,
            name => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code,
                    method: name.to_string(),
                })
            }
        };
        crate::codec::read_args(data, &method.args, interface, &method.name)?;
        write_no_exception(reply);
        if let Some(value) = answer {
            reply.write_int32(value);
        }
        Ok(true)
    }
}

pub struct WallpaperModule {
    profile: Profile,
    apk: Option<PathBuf>,
}

impl WallpaperModule {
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

impl Default for WallpaperModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for WallpaperModule {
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
        host.register_dynamic_named(
            SERVICE_NAME,
            DESCRIPTOR,
            Box::new(WallpaperServiceObject),
        );
        self.apk = Some(livepicker_apk(config));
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
                "package": LIVEPICKER_PACKAGE,
                "apk": self.apk.as_ref().map(|p| p.display().to_string()),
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
                "real live wallpaper chooser app `{LIVEPICKER_PACKAGE}` staged for ACTION_LIVE_WALLPAPER_CHOOSER / ACTION_CHANGE_LIVE_WALLPAPER / ACTION_SET_WALLPAPER; preview binds the real WallpaperService.Engine; setWallpaperComponent stays UNSUPPORTED_ANDROID_API"
            ));
        }
        report
    }

    fn off_nodes(&self) -> Vec<OffNode> {
        vec![OffNode {
            service: SERVICE_NAME,
            descriptor: DESCRIPTOR,
            node: Box::new(WallpaperServiceObject),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_valid_and_hot() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().attach, AttachMode::Hot);
        assert_eq!(manifest_ref().system_apps, &[LIVEPICKER_PACKAGE]);
    }

    #[test]
    fn resolves_installed_prefix_before_checkout_and_respects_overrides() {
        let env = crate::test_env::EnvGuard::new(&["ACOS_HOME", APK_ENV]);
        let home = crate::test_env::TempDir::new("wallpaper-home");
        let installed_apk = home.path().join(APK_IMAGE_REL);
        std::fs::create_dir_all(installed_apk.parent().expect("parent"))
            .expect("create system-apps dir");
        std::fs::write(&installed_apk, b"fake-apk").expect("write installed livepicker apk");

        env.set("ACOS_HOME", home.path());
        env.remove(APK_ENV);

        let default_cfg = ModuleConfig::default();
        assert_eq!(livepicker_apk(&default_cfg), installed_apk);
        assert_eq!(
            system_app_apk(MODULE_ID, LIVEPICKER_PACKAGE, &default_cfg),
            Some(installed_apk.clone())
        );
        assert_eq!(system_app_apk(MODULE_ID, "com.other", &default_cfg), None);

        let env_override = home.path().join("env-override.apk");
        env.set(APK_ENV, &env_override);
        assert_eq!(livepicker_apk(&default_cfg), env_override);

        let cfg_override = home.path().join("cfg-override.apk");
        let cfg = ModuleConfig::from_json(
            MODULE_ID,
            &json!({ CONFIG_APK: cfg_override.to_string_lossy() }),
        )
        .expect("cfg");
        assert_eq!(livepicker_apk(&cfg), cfg_override);
    }
}

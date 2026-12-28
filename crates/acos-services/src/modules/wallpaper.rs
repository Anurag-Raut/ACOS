use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::exception::{write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT};
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::pms::PmsState;
use crate::value::Parcelable;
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
        summary: "live wallpaper chooser system app (`com.android.wallpaper.livepicker`) answering ACTION_LIVE_WALLPAPER_CHOOSER, ACTION_CHANGE_LIVE_WALLPAPER and ACTION_SET_WALLPAPER with the real WallpaperService.Engine preview; setWallpaperComponent stores the selected component and getWallpaperInfo reports it truthfully (no home-screen wallpaper is drawn)",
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

#[derive(Debug, Default)]
struct WallpaperState {
    component: Option<(String, String)>,
}

#[derive(Clone)]
struct WallpaperServiceObject {
    state: Arc<Mutex<WallpaperState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
    enabled: bool,
}

impl WallpaperServiceObject {
    fn new(
        state: Arc<Mutex<WallpaperState>>,
        pms: Option<Arc<Mutex<PmsState>>>,
        enabled: bool,
    ) -> Self {
        Self {
            state,
            pms,
            enabled,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WallpaperState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn info_parcelable(&self, component: &(String, String)) -> Parcelable {
        let resolve_info = self.pms.as_ref().and_then(|pms| {
            crate::pms::service_resolve_info(
                &pms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                &component.0,
                &component.1,
            )
        });
        let values = vec![
            crate::value::Value::Str(None),
            crate::value::Value::Int(-1),
            crate::value::Value::Int(-1),
            crate::value::Value::Int(-1),
            crate::value::Value::Int(0),
            crate::value::Value::Int(0),
            crate::value::Value::Bool(false),
            crate::value::Value::Bool(false),
            crate::value::Value::Str(None),
            crate::value::Value::Bool(false),
            crate::value::Value::Bool(false),
            match resolve_info {
                Some(info) => crate::value::Value::Parcelable(info),
                None => crate::value::Value::Parcelable(Parcelable::Null),
            },
        ];
        Parcelable::ordered("android.app.WallpaperInfo", values)
    }

    fn write_wallpaper_info(
        &self,
        reply: &mut acos_parcel::Parcel,
        component: &Option<(String, String)>,
    ) -> Result<()> {
        write_no_exception(reply);
        match component {
            Some(component) => {
                reply.write_int32(1);
                crate::parcelable::write_payload(reply, &self.info_parcelable(component))?;
            }
            None => {
                reply.write_int32(0);
            }
        }
        Ok(())
    }

    fn parse_component(
        value: Option<&crate::value::Value>,
    ) -> Option<(String, String)> {
        let value = value?.as_parcelable()?;
        let fields = value.fields()?;
        let package = fields.first()?.as_str()?.to_string();
        let class = fields.get(1)?.as_str()?.to_string();
        if package.is_empty() || class.is_empty() {
            return None;
        }
        Some((package, class))
    }

    fn validate_component(
        &self,
        component: &(String, String),
    ) -> std::result::Result<(), String> {
        let Some(pms) = self.pms.as_ref() else {
            return Ok(());
        };
        let pms = pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pms.service_declaration(&component.0, &component.1).is_some() {
            Ok(())
        } else {
            Err(format!(
                "Unable to find service: {}/{}",
                component.0, component.1
            ))
        }
    }
}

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
        let name = method.name.as_str();
        let supported = matches!(
            name,
            "getWallpaperColors"
                | "isWallpaperSupported"
                | "isSetWallpaperAllowed"
                | "getWallpaperIdForUser"
                | "registerWallpaperColorsCallback"
                | "unregisterWallpaperColorsCallback"
                | "getWallpaperInfo"
                | "getWallpaperInfoWithFlags"
        ) || (self.enabled
            && matches!(name, "setWallpaperComponentChecked" | "setWallpaperComponent"));
        if !supported {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code,
                method: name.to_string(),
            });
        }
        let args = crate::codec::read_args(data, &method.args, interface, &method.name)?;
        match name {
            "getWallpaperColors"
            | "isWallpaperSupported"
            | "isSetWallpaperAllowed" => {
                write_no_exception(reply);
                reply.write_int32(0);
            }
            "getWallpaperIdForUser" => {
                write_no_exception(reply);
                reply.write_int32(-1);
            }
            "registerWallpaperColorsCallback" | "unregisterWallpaperColorsCallback" => {
                write_no_exception(reply);
            }
            "getWallpaperInfo" => {
                let component = self.lock().component.clone();
                self.write_wallpaper_info(reply, &component)?;
            }
            "getWallpaperInfoWithFlags" => {
                let which = args.first().and_then(crate::value::Value::as_int).unwrap_or(0);
                let component = if which & 1 != 0 {
                    self.lock().component.clone()
                } else {
                    None
                };
                self.write_wallpaper_info(reply, &component)?;
            }
            "setWallpaperComponentChecked" => {
                let component = Self::parse_component(args.first());
                let Some(component) = component else {
                    write_exception(
                        reply,
                        EX_ILLEGAL_ARGUMENT,
                        "ComponentName must not be null",
                    )?;
                    return Ok(true);
                };
                if let Err(message) = self.validate_component(&component) {
                    write_exception(reply, EX_ILLEGAL_ARGUMENT, &message)?;
                    return Ok(true);
                }
                let which = args.get(2).and_then(crate::value::Value::as_int).unwrap_or(3);
                if which & 1 != 0 {
                    self.lock().component = Some(component);
                }
                write_no_exception(reply);
            }
            "setWallpaperComponent" => {
                let component = Self::parse_component(args.first());
                let Some(component) = component else {
                    write_exception(
                        reply,
                        EX_ILLEGAL_ARGUMENT,
                        "ComponentName must not be null",
                    )?;
                    return Ok(true);
                };
                if let Err(message) = self.validate_component(&component) {
                    write_exception(reply, EX_ILLEGAL_ARGUMENT, &message)?;
                    return Ok(true);
                }
                self.lock().component = Some(component);
                write_no_exception(reply);
            }
            _ => unreachable!("unsupported method rejected above"),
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
        let pms = host.pms_state();
        host.register_dynamic_named(
            SERVICE_NAME,
            DESCRIPTOR,
            Box::new(WallpaperServiceObject::new(
                Arc::new(Mutex::new(WallpaperState::default())),
                pms,
                true,
            )),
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
                "real live wallpaper chooser app `{LIVEPICKER_PACKAGE}` staged for ACTION_LIVE_WALLPAPER_CHOOSER / ACTION_CHANGE_LIVE_WALLPAPER / ACTION_SET_WALLPAPER; preview binds the real WallpaperService.Engine; setWallpaperComponent stores the component and getWallpaperInfo reports it (no home-screen wallpaper is drawn)"
            ));
        }
        report
    }

    fn off_nodes(&self) -> Vec<OffNode> {
        vec![OffNode {
            service: SERVICE_NAME,
            descriptor: DESCRIPTOR,
            node: Box::new(WallpaperServiceObject::new(
                Arc::new(Mutex::new(WallpaperState::default())),
                None,
                false,
            )),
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

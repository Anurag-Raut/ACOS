//! The shipped modules (ADR-0029). `core` lives in [`crate::core_module`].

pub mod accessibility;
pub mod auto_attach;
pub mod battery;
pub mod biometric;
pub mod camera;
pub mod camera_metadata;
pub mod bluetooth;
pub mod downloads;
pub mod gms;
pub mod jobs;
pub mod keystore;
pub mod launcher;
pub mod launcher_apps;
pub mod location;
pub mod media_playback;
pub mod media_projection;
pub mod media_session;
pub mod multiwindow;
pub mod network;
pub mod notifications;
pub mod permissions;
pub mod sensors;
pub mod settings;
pub mod tail_stubs;
pub mod telephony;
pub mod time;
pub mod vibrator;
pub mod webview;
pub mod widgets;
pub mod wallpaper;
pub mod wifi;

/// The host APK a module's declared `system_app` installs (ADR-0029: the
/// launcher stages it before the guest boots, `module::system_apks`).
///
/// One dispatch point, so a manifest's `system_apps` entry is resolved by the
/// module that owns it and `module::system_apks` stays a pure function of the
/// specs. `None` when the module does not own `app`.
#[must_use]
pub fn system_app_apk(
    module: &str,
    app: &str,
    config: &crate::module::ModuleConfig,
) -> Option<std::path::PathBuf> {
    system_app_apk_for_profile(module, crate::module::Profile::Real, app, config)
}

/// The host APK a module's declared `system_app` installs for `profile`.
///
/// Only a real module implementation and the opt-in `microg` backend declare
/// system APKs; every other profile resolves none.
#[must_use]
pub fn system_app_apk_for_profile(
    module: &str,
    profile: crate::module::Profile,
    app: &str,
    config: &crate::module::ModuleConfig,
) -> Option<std::path::PathBuf> {
    match profile {
        crate::module::Profile::Real => webview::system_app_apk(module, app, config)
            .or_else(|| permissions::system_app_apk(module, app, config))
            .or_else(|| notifications::system_app_apk(module, app, config))
            .or_else(|| launcher::system_app_apk(module, app, config))
            .or_else(|| widgets::system_app_apk(module, app, config))
            .or_else(|| settings::system_app_apk(module, app, config))
            .or_else(|| wallpaper::system_app_apk(module, app, config))
            .or_else(|| media_projection::system_app_apk(module, app, config))
            .or_else(|| downloads::system_app_apk(module, app, config)),
        crate::module::Profile::Microg => gms::system_app_apk(module, app, config),
        _ => None,
    }
}

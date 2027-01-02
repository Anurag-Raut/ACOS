use raydo_apk::manifest::Manifest;
use raydo_apk::Apk;

use crate::module::{ModuleConfig, ModuleSpec, Profile};
use crate::capability_prompts::SETTINGS_ACTIONS;
use crate::modules::{
    accessibility, downloads, launcher, location, media_projection, permissions, settings, wallpaper,
    webview,
};
use crate::permissions::{protection_bits, PermissionStore};

/// The exact `auto` reason recorded when `media.session` attaches on its first
/// valid `ISessionManager.createSession` transaction.
pub const MEDIA_FIRST_USE_AUTO: &str = "first media.session transaction";

/// The exact `auto` reason recorded when `security.keystore` attaches on its
/// first authenticated `raydo.keystore` transaction.
pub const KEYSTORE_FIRST_USE_AUTO: &str = "first security.keystore transaction";

/// The exact `auto` reason recorded when `media.playback` attaches on the first
/// call that needs audio output, focus, a codec, an extractor or a player.
pub const PLAYBACK_FIRST_USE_AUTO: &str = "first media.playback transaction";

/// The exact `auto` reason recorded when `net.wifi` attaches on its first
/// `wifi` or `servicediscovery` service lookup.
pub const WIFI_FIRST_USE_AUTO: &str = "first wifi service lookup";

/// The exact `auto` reason recorded when `system.launcherapps` attaches on its
/// first `launcherapps` service lookup.
pub const LAUNCHER_APPS_FIRST_USE_AUTO: &str = "first launcher apps service lookup";

/// The exact `auto` reason recorded when `net.telephony` attaches on its first
/// telephony service lookup.
pub const TELEPHONY_FIRST_USE_AUTO: &str = "first telephony service lookup";

/// The exact `auto` reason recorded when `hw.bluetooth` attaches on its first
/// Bluetooth service lookup.
pub const BLUETOOTH_FIRST_USE_AUTO: &str = "first bluetooth service lookup";

pub fn dangerous_permission_reason(manifest: &Manifest) -> Option<String> {
    let declared_dangerous: Vec<&str> = manifest
        .permissions
        .iter()
        .filter(|permission| {
            permission
                .protection_level
                .as_deref()
                .is_some_and(|level| (protection_bits(level) & 0x0f) == 1)
        })
        .map(|permission| permission.name.as_str())
        .collect();
    manifest
        .uses_permissions
        .iter()
        .find(|used| {
            PermissionStore::is_dangerous(&used.name)
                || declared_dangerous.contains(&used.name.as_str())
        })
        .map(|used| format!("manifest declares {}", used.name))
}

pub fn webview_reason(manifest: &Manifest, has_dex_webview: bool) -> Option<String> {
    if let Some(feature) = manifest
        .uses_features
        .iter()
        .find(|feature| feature.name == "android.software.webview")
    {
        return Some(format!("manifest declares {}", feature.name));
    }
    has_dex_webview.then(|| "dex references android.webkit.WebView".to_string())
}

fn dex_bytes_reference_webview(bytes: &[u8]) -> bool {
    dex_name(
        bytes,
        "Landroid/webkit/Web",
        &[
            "Landroid/webkit/WebView;",
            "Landroid/webkit/WebViewClient;",
            "Landroid/webkit/WebChromeClient;",
            "Landroid/webkit/WebSettings;",
        ],
    )
    .is_some()
}

fn dex_settings_action(bytes: &[u8]) -> Option<&'static str> {
    dex_name(bytes, "android.settings.", SETTINGS_ACTIONS)
}

/// The first of `names` in the DEX, found in one pass over their common prefix.
/// This runs at each launch and an app can have tens of megabytes of DEX.
fn dex_name(bytes: &[u8], prefix: &str, names: &[&'static str]) -> Option<&'static str> {
    memchr::memmem::find_iter(bytes, prefix).find_map(|at| {
        names
            .iter()
            .copied()
            .find(|name| bytes[at..].starts_with(name.as_bytes()))
    })
}

/// The auto-attached `system.settings` spec when the DEX names a handled
/// settings action and the caller did not choose a profile for it.
#[must_use]
pub fn choose_settings_spec(
    settings_action: Option<&'static str>,
    existing: &[ModuleSpec],
) -> Option<ModuleSpec> {
    let action = settings_action?;
    if existing
        .iter()
        .any(|spec| spec.id == settings::MODULE_ID)
    {
        return None;
    }
    let mut spec = ModuleSpec::new(settings::MODULE_ID, Profile::Real);
    spec.auto = Some(format!("dex references {action}"));
    Some(spec)
}

pub fn wallpaper_reason(
    manifest: &Manifest,
    dex_reference: Option<&'static str>,
) -> Option<String> {
    if let Some(feature) = manifest
        .uses_features
        .iter()
        .find(|feature| feature.name == "android.software.live_wallpaper")
    {
        return Some(format!("manifest declares {}", feature.name));
    }
    dex_reference.map(|name| format!("dex references {name}"))
}

const WALLPAPER_NAMES: &[&str] = &[
    "Landroid/service/wallpaper/WallpaperService;",
    "android.service.wallpaper.CHANGE_LIVE_WALLPAPER",
    "android.service.wallpaper.LIVE_WALLPAPER_CHOOSER",
];

fn dex_live_wallpaper_reference(bytes: &[u8]) -> Option<&'static str> {
    WALLPAPER_NAMES
        .iter()
        .copied()
        .find(|name| memchr::memmem::find(bytes, name.as_bytes()).is_some())
}

fn choose_wallpaper_spec(reason: Option<String>, existing: &[ModuleSpec]) -> Option<ModuleSpec> {
    let reason = reason?;
    if existing.iter().any(|spec| spec.id == wallpaper::MODULE_ID) {
        return None;
    }
    let mut spec = ModuleSpec::new(wallpaper::MODULE_ID, Profile::Real);
    spec.auto = Some(reason);
    Some(spec)
}

pub fn media_projection_reason(
    manifest: &Manifest,
    dex_reference: Option<&'static str>,
) -> Option<String> {
    if manifest
        .uses_permissions
        .iter()
        .any(|used| used.name == media_projection::FOREGROUND_SERVICE_PERMISSION)
    {
        return Some(format!(
            "manifest declares {}",
            media_projection::FOREGROUND_SERVICE_PERMISSION
        ));
    }
    dex_reference.map(|name| format!("dex references {name}"))
}

const MEDIA_PROJECTION_NAMES: &[&str] = &[
    "Landroid/media/projection/MediaProjection;",
    "Landroid/media/projection/MediaProjectionManager;",
    "android.media.projection.ACTION_SCREEN_CAPTURE",
];

fn dex_media_projection_reference(bytes: &[u8]) -> Option<&'static str> {
    MEDIA_PROJECTION_NAMES
        .iter()
        .copied()
        .find(|name| memchr::memmem::find(bytes, name.as_bytes()).is_some())
}

fn choose_media_projection_spec(
    reason: Option<String>,
    existing: &[ModuleSpec],
) -> Option<ModuleSpec> {
    let reason = reason?;
    if existing
        .iter()
        .any(|spec| spec.id == media_projection::MODULE_ID)
    {
        return None;
    }
    let mut spec = ModuleSpec::new(media_projection::MODULE_ID, Profile::Real);
    spec.auto = Some(reason);
    Some(spec)
}

const MOCK_LOCATION_PERMISSION: &str = "android.permission.ACCESS_MOCK_LOCATION";
const TEST_PROVIDER_METHODS: &[&str] = &[
    "addTestProvider",
    "removeTestProvider",
    "setTestProviderLocation",
    "setTestProviderEnabled",
];

fn dex_test_provider_reference(bytes: &[u8]) -> Option<&'static str> {
    TEST_PROVIDER_METHODS
        .iter()
        .copied()
        .find(|name| memchr::memmem::find(bytes, name.as_bytes()).is_some())
}

pub fn location_reason(
    manifest: &Manifest,
    dex_reference: Option<&'static str>,
) -> Option<String> {
    if manifest
        .uses_permissions
        .iter()
        .any(|used| used.name == MOCK_LOCATION_PERMISSION)
    {
        return Some(format!("manifest declares {MOCK_LOCATION_PERMISSION}"));
    }
    dex_reference.map(|name| format!("dex references {name}"))
}

fn choose_location_spec(reason: Option<String>, existing: &[ModuleSpec]) -> Option<ModuleSpec> {
    let reason = reason?;
    if existing.iter().any(|spec| spec.id == location::MODULE_ID) {
        return None;
    }
    let mut spec = ModuleSpec::new(location::MODULE_ID, Profile::Scripted);
    spec.auto = Some(reason);
    Some(spec)
}

pub fn choose_auto_specs(
    manifest: &Manifest,
    has_dex_webview: bool,
    existing: &[ModuleSpec],
) -> Vec<ModuleSpec> {
    let mut out = Vec::new();
    if let Some(reason) = dangerous_permission_reason(manifest) {
        if !existing
            .iter()
            .any(|spec| spec.id == permissions::MODULE_ID)
        {
            let mut spec = ModuleSpec::new(permissions::MODULE_ID, Profile::Real);
            spec.auto = Some(reason);
            out.push(spec);
        }
    }
    if let Some(reason) = webview_reason(manifest, has_dex_webview) {
        if !existing.iter().any(|spec| spec.id == webview::MODULE_ID) {
            let mut spec = ModuleSpec::new(webview::MODULE_ID, Profile::Real);
            spec.auto = Some(reason);
            out.push(spec);
        }
    }
    out
}

pub fn flutter_engine_reason(apk: &Apk) -> Option<String> {
    for abi in [raydo_apk::HOST_ABI, raydo_apk::ARM64_ABI] {
        if apk.find_native_lib(abi, "libflutter.so").is_some() {
            return Some(format!("APK bundles lib/{abi}/libflutter.so"));
        }
    }
    None
}

fn choose_flutter_introspection_spec(
    reason: Option<String>,
    existing: &[ModuleSpec],
) -> Option<ModuleSpec> {
    let reason = reason?;
    if existing
        .iter()
        .any(|spec| spec.id == accessibility::MODULE_ID)
    {
        return None;
    }
    let mut spec = ModuleSpec::new(accessibility::MODULE_ID, Profile::Real);
    spec.config = ModuleConfig::from_json(
        accessibility::MODULE_ID,
        &serde_json::json!({"introspection": true}),
    )
    .ok()?;
    spec.auto = Some(reason);
    Some(spec)
}

const DOWNLOAD_MANAGER: &str = "Landroid/app/DownloadManager;";

fn skip_if_system_apk_missing(
    spec: &mut ModuleSpec,
    missing: impl Fn(&ModuleSpec) -> Option<crate::module::MissingSystemApk>,
) {
    let Some(missing) = missing(spec) else {
        return;
    };
    let reason = spec.auto.take().unwrap_or_default();
    spec.profile = Profile::Off;
    spec.auto = Some(format!(
        "{reason}; auto-attach skipped: system APK {} for {} is missing at {} ({})",
        missing.app,
        missing.module,
        missing.path.display(),
        missing.staging
    ));
}

fn auto_attach_specs_with(
    apk: &Apk,
    specs: &mut Vec<ModuleSpec>,
    missing: impl Fn(&ModuleSpec) -> Option<crate::module::MissingSystemApk>,
) {
    let Ok(manifest) = apk.manifest() else {
        return;
    };
    let has_dex_webview = apk
        .dex_files
        .iter()
        .any(|dex| dex_bytes_reference_webview(&dex.bytes));
    let mut additions = choose_auto_specs(&manifest, has_dex_webview, specs);
    for spec in &mut additions {
        skip_if_system_apk_missing(spec, &missing);
    }
    specs.extend(additions);
    let settings_action = apk
        .dex_files
        .iter()
        .find_map(|dex| dex_settings_action(&dex.bytes));
    if let Some(mut spec) = choose_settings_spec(settings_action, specs) {
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
    if let Some(mut spec) =
        choose_flutter_introspection_spec(flutter_engine_reason(apk), specs)
    {
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
    let wallpaper_dex = apk
        .dex_files
        .iter()
        .find_map(|dex| dex_live_wallpaper_reference(&dex.bytes));
    if let Some(mut spec) =
        choose_wallpaper_spec(wallpaper_reason(&manifest, wallpaper_dex), specs)
    {
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
    let projection_dex = apk
        .dex_files
        .iter()
        .find_map(|dex| dex_media_projection_reference(&dex.bytes));
    if let Some(mut spec) =
        choose_media_projection_spec(media_projection_reason(&manifest, projection_dex), specs)
    {
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
    let location_dex = apk
        .dex_files
        .iter()
        .find_map(|dex| dex_test_provider_reference(&dex.bytes));
    if let Some(mut spec) =
        choose_location_spec(location_reason(&manifest, location_dex), specs)
    {
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
    let uses_downloads = !specs.iter().any(|spec| spec.id == downloads::MODULE_ID)
        && apk
            .dex_files
            .iter()
            .any(|dex| memchr::memmem::find(&dex.bytes, DOWNLOAD_MANAGER.as_bytes()).is_some());
    if uses_downloads {
        let mut spec = ModuleSpec::new(downloads::MODULE_ID, Profile::Real);
        spec.auto = Some(format!("dex references {DOWNLOAD_MANAGER}"));
        skip_if_system_apk_missing(&mut spec, &missing);
        specs.push(spec);
    }
}

pub fn auto_attach_specs(apk: &Apk, specs: &mut Vec<ModuleSpec>) {
    auto_attach_specs_with(apk, specs, |spec| {
        crate::module::missing_system_apk(std::slice::from_ref(spec))
    })
}

pub fn auto_attach_instrumentation_launcher(specs: &mut Vec<ModuleSpec>) {
    if specs.iter().any(|spec| spec.id == launcher::MODULE_ID) {
        return;
    }
    let mut spec = ModuleSpec::new(launcher::MODULE_ID, Profile::Real);
    spec.auto = Some("instrumentation session".to_string());
    skip_if_system_apk_missing(&mut spec, |spec| {
        crate::module::missing_system_apk(std::slice::from_ref(spec))
    });
    specs.push(spec);
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_apk::manifest::{
        ApplicationInfo, DeclaredPermission, UsesFeature, UsesPermission,
    };

    fn manifest() -> Manifest {
        Manifest {
            package: "dev.raydo.probe".into(),
            version_code: None,
            version_code_major: None,
            version_name: None,
            min_sdk: None,
            target_sdk: None,
            max_sdk: None,
            compile_sdk: None,
            uses_permissions: Vec::new(),
            uses_features: Vec::new(),
            uses_libraries: Vec::new(),
            uses_native_libraries: Vec::new(),
            permissions: Vec::new(),
            application: ApplicationInfo::default(),
            activities: Vec::new(),
            services: Vec::new(),
            receivers: Vec::new(),
            providers: Vec::new(),
            instrumentations: Vec::new(),
            protected_broadcasts: Vec::new(),
            split: None,
            revision_code: 0,
            is_feature_split: false,
            config_for_split: None,
            uses_split_names: Vec::new(),
            is_split_required: false,
            required_split_types: Vec::new(),
            split_types: Vec::new(),
            isolated_splits: false,
            queries_packages: Vec::new(),
            queries_intents: Vec::new(),
            queries_providers: Vec::new(),
            force_queryable: false,
        }
    }

    #[test]
    fn dangerous_permission_declaration_is_auto_attached() {
        let mut m = manifest();
        m.uses_permissions.push(UsesPermission {
            name: "android.permission.CAMERA".into(),
            max_sdk: None,
        });
        assert_eq!(
            dangerous_permission_reason(&m).as_deref(),
            Some("manifest declares android.permission.CAMERA")
        );
        let specs = choose_auto_specs(&m, false, &[]);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "system.permissions");
        assert_eq!(specs[0].profile, Profile::Real);
        assert_eq!(
            specs[0].auto.as_deref(),
            Some("manifest declares android.permission.CAMERA")
        );
    }

    #[test]
    fn non_dangerous_permission_does_not_auto_attach() {
        let mut m = manifest();
        m.uses_permissions.push(UsesPermission {
            name: "android.permission.INTERNET".into(),
            max_sdk: None,
        });
        assert_eq!(dangerous_permission_reason(&m), None);
        assert!(choose_auto_specs(&m, false, &[]).is_empty());
    }

    #[test]
    fn app_declared_dangerous_permission_is_auto_attached() {
        let mut m = manifest();
        m.permissions.push(DeclaredPermission {
            name: "dev.raydo.probe.permission.READ_THING".into(),
            label: None,
            description: None,
            group: None,
            protection_level: Some("dangerous".into()),
            background_permission: None,
        });
        m.uses_permissions.push(UsesPermission {
            name: "dev.raydo.probe.permission.READ_THING".into(),
            max_sdk: None,
        });
        assert_eq!(
            dangerous_permission_reason(&m).as_deref(),
            Some("manifest declares dev.raydo.probe.permission.READ_THING")
        );
    }

    #[test]
    fn webview_feature_or_dex_reference_is_auto_attached() {
        let mut m = manifest();
        m.uses_features.push(UsesFeature {
            name: "android.software.webview".into(),
            required: Some(true),
            version: None,
        });
        assert_eq!(
            webview_reason(&m, false).as_deref(),
            Some("manifest declares android.software.webview")
        );
        let plain = manifest();
        assert_eq!(
            webview_reason(&plain, true).as_deref(),
            Some("dex references android.webkit.WebView")
        );
        assert_eq!(webview_reason(&plain, false), None);
        let specs = choose_auto_specs(&plain, true, &[]);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "webview");
        assert_eq!(
            specs[0].auto.as_deref(),
            Some("dex references android.webkit.WebView")
        );
        assert!(dex_bytes_reference_webview(b"\x01Landroid/webkit/WebView;\x02"));
        assert!(dex_bytes_reference_webview(b"\x01Landroid/webkit/WebViewClient;\x02"));
        assert!(!dex_bytes_reference_webview(b"android.webkit.WebView"));
        assert!(!dex_bytes_reference_webview(b"android.webkit.WebViewClient"));
    }

    #[test]
    fn flutter_engine_auto_attaches_introspection() {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file("lib/x86_64/libflutter.so", opts).unwrap();
            std::io::Write::write_all(&mut writer, b"engine").unwrap();
            writer.finish().unwrap();
        }
        let apk = Apk::from_bytes(cursor.into_inner()).expect("apk");
        let reason = flutter_engine_reason(&apk);
        assert_eq!(reason.as_deref(), Some("APK bundles lib/x86_64/libflutter.so"));
        let spec = choose_flutter_introspection_spec(reason, &[]).expect("spec");
        assert_eq!(spec.id, accessibility::MODULE_ID);
        assert_eq!(spec.profile, Profile::Real);
        assert_eq!(spec.auto.as_deref(), Some("APK bundles lib/x86_64/libflutter.so"));
        assert_eq!(
            spec.config.get("introspection").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        let explicit_off = vec![ModuleSpec::new(accessibility::MODULE_ID, Profile::Off)];
        assert!(choose_flutter_introspection_spec(
            Some("APK bundles lib/x86_64/libflutter.so".into()),
            &explicit_off
        )
        .is_none());
        let plain = Apk::from_bytes({
            let mut cursor = std::io::Cursor::new(Vec::new());
            {
                let mut writer = zip::ZipWriter::new(&mut cursor);
                let opts = zip::write::SimpleFileOptions::default();
                writer.start_file("classes.dex", opts).unwrap();
                std::io::Write::write_all(&mut writer, b"dex").unwrap();
                writer.finish().unwrap();
            }
            cursor.into_inner()
        })
        .expect("apk");
        assert_eq!(flutter_engine_reason(&plain), None);
    }

    #[test]
    fn explicit_off_or_any_profile_wins_over_auto_attach() {
        let mut m = manifest();
        m.uses_permissions.push(UsesPermission {
            name: "android.permission.CAMERA".into(),
            max_sdk: None,
        });
        let mut explicit = ModuleSpec::new("system.permissions", Profile::Off);
        explicit.auto = None;
        let specs = choose_auto_specs(&m, true, std::slice::from_ref(&explicit));
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "webview");
        let both = vec![
            ModuleSpec::new("system.permissions", Profile::Off),
            ModuleSpec::new("webview", Profile::Stub),
        ];
        assert!(choose_auto_specs(&m, true, &both).is_empty());
    }

    #[test]
    fn dex_settings_action_auto_attaches_settings() {
        assert_eq!(
            dex_settings_action(b"\x01android.settings.MANAGE_DEFAULT_APPS_SETTINGS\x02"),
            Some("android.settings.MANAGE_DEFAULT_APPS_SETTINGS")
        );
        assert_eq!(dex_settings_action(b"settings"), None);
        let spec = choose_settings_spec(
            Some("android.settings.MANAGE_DEFAULT_APPS_SETTINGS"),
            &[],
        )
        .expect("spec");
        assert_eq!(spec.id, settings::MODULE_ID);
        assert_eq!(spec.profile, Profile::Real);
        assert_eq!(
            spec.auto.as_deref(),
            Some("dex references android.settings.MANAGE_DEFAULT_APPS_SETTINGS")
        );
        let explicit = vec![ModuleSpec::new(settings::MODULE_ID, Profile::Off)];
        assert!(choose_settings_spec(
            Some("android.settings.MANAGE_DEFAULT_APPS_SETTINGS"),
            &explicit
        )
        .is_none());
    }

    #[test]
    fn auto_attached_webview_with_missing_provider_is_skipped_and_reported() {
        let mut m = manifest();
        m.uses_features.push(UsesFeature {
            name: "android.software.webview".into(),
            required: Some(true),
            version: None,
        });
        let mut specs = choose_auto_specs(&m, false, &[]);
        assert_eq!(specs.len(), 1);
        for spec in &mut specs {
            skip_if_system_apk_missing(spec, |spec| {
                (spec.id == "webview").then(|| crate::module::MissingSystemApk {
                    module: "webview",
                    app: "com.android.webview",
                    path: std::path::PathBuf::from("/nonexistent/webview-provider.apk"),
                    staging: "stage it".into(),
                })
            });
        }
        assert_eq!(specs[0].profile, Profile::Off);
        let reason = specs[0].auto.as_deref().expect("reason");
        assert!(reason.starts_with("manifest declares android.software.webview; "));
        assert!(reason.contains("auto-attach skipped: system APK com.android.webview"));
        assert!(reason.contains("/nonexistent/webview-provider.apk"));
        assert!(crate::module::missing_system_apk(&specs).is_none());
    }
    #[test]
    fn live_wallpaper_feature_auto_attaches_wallpaper_module() {
        let mut m = manifest();
        m.uses_features.push(UsesFeature {
            name: "android.software.live_wallpaper".into(),
            required: Some(true),
            version: None,
        });
        let reason = wallpaper_reason(&m, None);
        assert_eq!(
            reason.as_deref(),
            Some("manifest declares android.software.live_wallpaper")
        );
        let specs = choose_wallpaper_spec(reason, &[]).expect("spec");
        assert_eq!(specs.id, "system.wallpaper");
        assert_eq!(specs.profile, Profile::Real);
    }

    #[test]
    fn live_wallpaper_dex_reference_auto_attaches_wallpaper_module() {
        let m = manifest();
        assert_eq!(wallpaper_reason(&m, Some("android.service.wallpaper.CHANGE_LIVE_WALLPAPER")).as_deref(), Some("dex references android.service.wallpaper.CHANGE_LIVE_WALLPAPER"));
        assert_eq!(wallpaper_reason(&m, None), None);
    }

    #[test]
    fn media_projection_permission_auto_attaches_media_projection_module() {
        let mut m = manifest();
        m.uses_permissions.push(UsesPermission {
            name: media_projection::FOREGROUND_SERVICE_PERMISSION.into(),
            max_sdk: None,
        });
        let reason = media_projection_reason(&m, None);
        assert_eq!(
            reason.as_deref(),
            Some("manifest declares android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION")
        );
        let spec = choose_media_projection_spec(reason, &[]).expect("spec");
        assert_eq!(spec.id, "system.media-projection");
        assert_eq!(spec.profile, Profile::Real);
    }

    #[test]
    fn media_projection_dex_reference_auto_attaches_media_projection_module() {
        let m = manifest();
        assert_eq!(
            media_projection_reason(&m, Some("Landroid/media/projection/MediaProjectionManager;"))
                .as_deref(),
            Some("dex references Landroid/media/projection/MediaProjectionManager;")
        );
        assert_eq!(media_projection_reason(&m, None), None);
        let explicit = vec![ModuleSpec::new(media_projection::MODULE_ID, Profile::Off)];
        assert!(choose_media_projection_spec(
            Some("manifest declares x".into()),
            &explicit
        )
        .is_none());
    }

    #[test]
    fn mock_location_permission_or_test_provider_dex_auto_attaches_location() {
        let mut m = manifest();
        m.uses_permissions.push(UsesPermission {
            name: "android.permission.ACCESS_MOCK_LOCATION".into(),
            max_sdk: None,
        });
        let reason = location_reason(&m, None);
        assert_eq!(
            reason.as_deref(),
            Some("manifest declares android.permission.ACCESS_MOCK_LOCATION")
        );
        let spec = choose_location_spec(reason, &[]).expect("spec");
        assert_eq!(spec.id, "location");
        assert_eq!(spec.profile, Profile::Scripted);
        assert_eq!(
            spec.auto.as_deref(),
            Some("manifest declares android.permission.ACCESS_MOCK_LOCATION")
        );
        let plain = manifest();
        assert_eq!(
            location_reason(&plain, Some("addTestProvider")).as_deref(),
            Some("dex references addTestProvider")
        );
        assert_eq!(location_reason(&plain, None), None);
        assert_eq!(dex_test_provider_reference(b"addTestProvider"), Some("addTestProvider"));
        assert_eq!(dex_test_provider_reference(b"LocationManager"), None);
        let explicit = vec![ModuleSpec::new("location", Profile::Off)];
        assert!(choose_location_spec(
            Some("manifest declares android.permission.ACCESS_MOCK_LOCATION".into()),
            &explicit
        )
        .is_none());
    }
}

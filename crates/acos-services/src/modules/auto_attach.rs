use acos_apk::manifest::Manifest;
use acos_apk::Apk;

use crate::module::{ModuleSpec, Profile};
use crate::modules::{permissions, webview};
use crate::permissions::{protection_bits, PermissionStore};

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
    const DESCRIPTORS: [&[u8]; 4] = [
        b"Landroid/webkit/WebView;",
        b"Landroid/webkit/WebViewClient;",
        b"Landroid/webkit/WebChromeClient;",
        b"Landroid/webkit/WebSettings;",
    ];
    DESCRIPTORS.iter().any(|descriptor| {
        bytes
            .windows(descriptor.len())
            .any(|window| window == *descriptor)
    })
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

pub fn auto_attach_specs(apk: &Apk, specs: &mut Vec<ModuleSpec>) {
    let Ok(manifest) = apk.manifest() else {
        return;
    };
    let has_dex_webview = apk
        .dex_files
        .iter()
        .any(|dex| dex_bytes_reference_webview(&dex.bytes));
    let additions = choose_auto_specs(&manifest, has_dex_webview, specs);
    specs.extend(additions);
}

#[cfg(test)]
mod tests {
    use super::*;
    use acos_apk::manifest::{
        ApplicationInfo, DeclaredPermission, UsesFeature, UsesPermission,
    };

    fn manifest() -> Manifest {
        Manifest {
            package: "dev.acos.probe".into(),
            version_code: None,
            version_code_major: None,
            version_name: None,
            min_sdk: None,
            target_sdk: None,
            max_sdk: None,
            compile_sdk: None,
            uses_permissions: Vec::new(),
            uses_features: Vec::new(),
            permissions: Vec::new(),
            application: ApplicationInfo::default(),
            activities: Vec::new(),
            services: Vec::new(),
            receivers: Vec::new(),
            providers: Vec::new(),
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
            name: "dev.acos.probe.permission.READ_THING".into(),
            label: None,
            description: None,
            group: None,
            protection_level: Some("dangerous".into()),
            background_permission: None,
        });
        m.uses_permissions.push(UsesPermission {
            name: "dev.acos.probe.permission.READ_THING".into(),
            max_sdk: None,
        });
        assert_eq!(
            dangerous_permission_reason(&m).as_deref(),
            Some("manifest declares dev.acos.probe.permission.READ_THING")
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
}

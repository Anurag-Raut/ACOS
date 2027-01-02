//! T1: the activity `android:theme` data layer.
//!
//! The synthetic manifest covers two activity overrides, an alias inheriting
//! its target's theme, an absent activity theme (kept `None`/`0` so
//! `ActivityInfo.getThemeResource()` falls back to `ApplicationInfo.theme`),
//! and the application theme. The real-APK half compares VLC and Gotify with
//! the declarations pinned by T0 before either crash is attributed to them.

use std::path::{Path, PathBuf};

use raydo_apk::axml::{TypedValue, XmlAttribute, XmlDocument, XmlNode};
use raydo_apk::manifest::{ComponentKind, Manifest};
use raydo_apk::Apk;
use raydo_services::manifest_resolve::resolve_from_dom;
use raydo_services::pms::InstalledPackage;

const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

fn attr(name: &str, value: TypedValue) -> XmlAttribute {
    XmlAttribute {
        namespace: Some(ANDROID_NS.to_string()),
        name: name.to_string(),
        raw_value: None,
        value,
        resource_id: None,
        name_index: 0,
    }
}

fn node(name: &str, attributes: Vec<XmlAttribute>, children: Vec<XmlNode>) -> XmlNode {
    XmlNode {
        namespace: None,
        name: name.to_string(),
        line: 0,
        attributes,
        children,
    }
}

fn s(value: &str) -> TypedValue {
    TypedValue::String(value.to_string())
}

fn main_launcher_filter() -> XmlNode {
    node(
        "intent-filter",
        Vec::new(),
        vec![
            node(
                "action",
                vec![attr("name", s("android.intent.action.MAIN"))],
                Vec::new(),
            ),
            node(
                "category",
                vec![attr("name", s("android.intent.category.LAUNCHER"))],
                Vec::new(),
            ),
        ],
    )
}

#[test]
fn binary_manifest_activity_themes_overrides_alias_and_application_fallback() {
    const APP_THEME: u32 = 0x7f14_02f9;
    const FIRST: u32 = 0x7f14_02ec;
    const SECOND: u32 = 0x7f14_02fa;
    let doc = XmlDocument {
        strings: Vec::new(),
        resource_ids: Vec::new(),
        root: node(
            "manifest",
            vec![attr("package", s("dev.raydo.themes"))],
            vec![node(
                "application",
                vec![
                    attr("name", s(".App")),
                    attr("theme", TypedValue::Reference(APP_THEME)),
                ],
                vec![
                    node(
                        "activity",
                        vec![
                            attr("name", s(".OnboardingActivity")),
                            attr("theme", TypedValue::Reference(FIRST)),
                        ],
                        Vec::new(),
                    ),
                    node(
                        "activity",
                        vec![
                            attr("name", s(".SecondActivity")),
                            attr("theme", TypedValue::Reference(SECOND)),
                        ],
                        Vec::new(),
                    ),
                    node(
                        "activity",
                        vec![attr("name", s(".AppThemeActivity"))],
                        Vec::new(),
                    ),
                    node(
                        "activity-alias",
                        vec![
                            attr("name", s(".Alias")),
                            attr("targetActivity", s(".OnboardingActivity")),
                        ],
                        vec![main_launcher_filter()],
                    ),
                ],
            )],
        ),
    };

    let manifest = Manifest::parse(&doc).expect("manifest parses");
    assert_eq!(manifest.application.theme, Some(APP_THEME));
    let theme_of = |name: &str| {
        manifest
            .activities
            .iter()
            .find(|c| c.name == format!("dev.raydo.themes.{name}"))
            .unwrap_or_else(|| panic!("missing component {name}"))
            .theme
    };
    assert_eq!(theme_of("OnboardingActivity"), Some(FIRST));
    assert_eq!(theme_of("SecondActivity"), Some(SECOND));
    assert_eq!(
        theme_of("AppThemeActivity"),
        None,
        "absent activity theme has no per-activity override"
    );
    assert_eq!(
        (theme_of("AppThemeActivity"), manifest.application.theme),
        (None, Some(APP_THEME)),
        "absent activity theme falls back to the application theme"
    );
    let alias = manifest
        .activities
        .iter()
        .find(|c| c.name == "dev.raydo.themes.Alias")
        .expect("alias");
    assert_eq!(alias.kind, ComponentKind::ActivityAlias);
    assert_eq!(
        alias.theme,
        Some(FIRST),
        "activity-alias carries its target's theme"
    );

    let resolved = resolve_from_dom(&doc).expect("launcher resolves");
    assert_eq!(resolved.component, "dev.raydo.themes.Alias");
    assert_eq!(
        resolved.target.as_deref(),
        Some("dev.raydo.themes.OnboardingActivity")
    );
    assert_eq!(resolved.theme, FIRST);
    assert_eq!(
        resolved.activity_themes,
        vec![
            ("dev.raydo.themes.OnboardingActivity".to_string(), FIRST),
            ("dev.raydo.themes.SecondActivity".to_string(), SECOND),
            ("dev.raydo.themes.AppThemeActivity".to_string(), 0),
        ]
    );

    // Without a per-activity override, the launcher theme stays 0 so
    // `ActivityInfo.getThemeResource()` falls back to `ApplicationInfo.theme`.
    let plain = XmlDocument {
        strings: Vec::new(),
        resource_ids: Vec::new(),
        root: node(
            "manifest",
            vec![attr("package", s("dev.raydo.themes"))],
            vec![node(
                "application",
                vec![attr("theme", TypedValue::Reference(APP_THEME))],
                vec![node(
                    "activity",
                    vec![attr("name", s(".AppThemeActivity"))],
                    vec![main_launcher_filter()],
                )],
            )],
        ),
    };
    let plain_manifest = Manifest::parse(&plain).expect("plain manifest parses");
    assert_eq!(plain_manifest.application.theme, Some(APP_THEME));
    assert_eq!(
        activity_theme(&plain_manifest, "dev.raydo.themes.AppThemeActivity"),
        None
    );
    let plain_resolved = resolve_from_dom(&plain).expect("plain launcher resolves");
    assert_eq!(plain_resolved.theme, 0);
}

fn compat_apk(file: &str) -> Option<PathBuf> {
    let dirs = [
        std::env::var_os("RAYDO_COMPAT_APKS").map(PathBuf::from),
        Some(raydo_test_support::main_checkout().join(".cache/compat-apks")),
        Some(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.cache/compat-apks"),
        ),
    ];
    dirs.into_iter()
        .flatten()
        .map(|dir| dir.join(file))
        .find(|path| path.is_file())
}

fn activity_theme<'a>(
    manifest: &'a Manifest,
    name: &str,
) -> Option<u32> {
    manifest
        .activities
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("activity {name} is declared"))
        .theme
}

fn installed_activity_theme(package: &InstalledPackage, name: &str) -> i32 {
    package
        .package
        .activities
        .iter()
        .find(|a| a.name == name)
        .unwrap_or_else(|| panic!("ActivityInfo for {name}"))
        .theme
}

/// T0 pinned declarations: VLC app `0x7f1402f9`, `OnboardingActivity`
/// `0x7f1402ec`; Gotify app `0x7f120012`, `LoginActivity` `0x7f120010`.
#[test]
fn actual_vlc_and_gotify_declarations_match_t0() {
    let cases = [
        (
            "org.videolan.vlc_13070208.apk",
            "org.videolan.vlc",
            0x7f14_02f9_u32,
            "org.videolan.vlc.gui.onboarding.OnboardingActivity",
            0x7f14_02ec_u32,
            "org.videolan.vlc.StartActivity",
            0x7f14_02fa_u32,
        ),
        (
            "com.github.gotify_36.apk",
            "com.github.gotify",
            0x7f12_0012_u32,
            "com.github.gotify.login.LoginActivity",
            0x7f12_0010_u32,
            "com.github.gotify.init.InitializationActivity",
            0x7f12_0012_u32,
        ),
    ];

    for (file, package_name, app_theme, failing_activity, failing_theme, launcher, launcher_theme) in
        cases
    {
        let Some(path) = compat_apk(file) else {
            raydo_test_support::require_prereq(
                false,
                "actual_vlc_and_gotify_declarations_match_t0",
                &format!(
                    "{file} is absent — place the pinned APK under RAYDO_COMPAT_APKS, \
                     the main checkout's .cache/compat-apks, or .cache/compat-apks"
                ),
            );
            return;
        };
        let apk = Apk::open(&path).expect("open pinned APK");
        let manifest = apk.manifest().expect("parse binary manifest");
        assert_eq!(manifest.package, package_name);
        assert_eq!(manifest.application.theme, Some(app_theme));
        assert_eq!(activity_theme(&manifest, failing_activity), Some(failing_theme));
        assert_eq!(activity_theme(&manifest, launcher), Some(launcher_theme));

        let dom = apk.manifest_dom().expect("parse manifest DOM");
        let resolved = resolve_from_dom(&dom).expect("resolve launcher");
        assert_eq!(resolved.component, launcher);
        assert_eq!(resolved.theme, launcher_theme);
        assert!(
            resolved
                .activity_themes
                .contains(&(failing_activity.to_string(), failing_theme)),
            "resolver per-class table must carry {failing_activity}={failing_theme:#x}"
        );

        let installed =
            InstalledPackage::from_opened(&path, &apk, 10_000).expect("build package record");
        assert_eq!(installed.app.theme, app_theme as i32);
        assert_eq!(
            installed_activity_theme(&installed, failing_activity),
            failing_theme as i32
        );
        assert_eq!(
            installed_activity_theme(&installed, launcher),
            launcher_theme as i32
        );
    }
}

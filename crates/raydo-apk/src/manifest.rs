//! The typed Android manifest model, built on the AXML DOM.

use crate::arsc::{ResValue, ResourceTable};
use crate::axml::{TypedValue, XmlAttribute, XmlDocument, XmlNode};
use crate::error::Result;

// `ApplicationInfo` flag bits, from the API-34 image's `ApplicationInfo`
// (`.cache/aosp/base/core/java/android/content/pm/ApplicationInfo.java`).
pub const FLAG_DEBUGGABLE: i32 = 1 << 1;
pub const FLAG_HAS_CODE: i32 = 1 << 2;
pub const FLAG_ALLOW_TASK_REPARENTING: i32 = 1 << 5;
pub const FLAG_ALLOW_CLEAR_USER_DATA: i32 = 1 << 6;
pub const FLAG_TEST_ONLY: i32 = 1 << 8;
pub const FLAG_SUPPORTS_SMALL_SCREENS: i32 = 1 << 9;
pub const FLAG_SUPPORTS_NORMAL_SCREENS: i32 = 1 << 10;
pub const FLAG_SUPPORTS_LARGE_SCREENS: i32 = 1 << 11;
pub const FLAG_RESIZEABLE_FOR_SCREENS: i32 = 1 << 12;
pub const FLAG_SUPPORTS_SCREEN_DENSITIES: i32 = 1 << 13;
pub const FLAG_VM_SAFE_MODE: i32 = 1 << 14;
pub const FLAG_ALLOW_BACKUP: i32 = 1 << 15;
pub const FLAG_SUPPORTS_XLARGE_SCREENS: i32 = 1 << 19;
pub const FLAG_LARGE_HEAP: i32 = 1 << 20;
pub const FLAG_MULTIARCH: i32 = 1 << 31;
pub const FLAG_SUPPORTS_RTL: i32 = 1 << 22;
/// Set by the package manager on an installed package, not by `PackageParser`.
pub const FLAG_INSTALLED: i32 = 1 << 23;
pub const FLAG_IS_GAME: i32 = 1 << 25;
pub const FLAG_USES_CLEARTEXT_TRAFFIC: i32 = 1 << 27;
pub const FLAG_EXTRACT_NATIVE_LIBS: i32 = 1 << 28;
pub const FLAG_HARDWARE_ACCELERATED: i32 = 1 << 29;
pub const PRIVATE_FLAG_ISOLATED_SPLIT_LOADING: i32 = 1 << 15;

/// validateName package rule from `FrameworkParsingPackageUtils`.
pub fn validate_package_name(name: &str) -> std::result::Result<(), String> {
    if name == "android" {
        return Ok(());
    }
    validate_manifest_name(name, true, true)
}

/// validateName split rule from `FrameworkParsingPackageUtils`.
pub fn validate_split_name(name: &str) -> std::result::Result<(), String> {
    validate_manifest_name(name, false, false)
}

fn validate_manifest_name(
    name: &str,
    require_separator: bool,
    require_filename: bool,
) -> std::result::Result<(), String> {
    let mut has_separator = false;
    let mut front = true;
    for c in name.chars() {
        if c.is_ascii_alphabetic() {
            front = false;
            continue;
        }
        if !front && (c.is_ascii_digit() || c == '_') {
            continue;
        }
        if c == '.' {
            has_separator = true;
            front = true;
            continue;
        }
        return Err(format!("bad character '{c}'"));
    }
    if require_filename {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('\0')
            || name.contains('/')
        {
            return Err("Invalid filename".to_string());
        }
        if name.encode_utf16().count() > 223 {
            return Err("the length of the name is greater than 223".to_string());
        }
    }
    if has_separator || !require_separator {
        Ok(())
    } else {
        Err("must have at least one '.' separator".to_string())
    }
}

/// `<uses-permission>`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UsesPermission {
    pub name: String,
    pub max_sdk: Option<u32>,
}

/// `<uses-feature>`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UsesFeature {
    pub name: String,
    pub required: Option<bool>,
    pub version: Option<u32>,
}

/// `<uses-library>` and `<uses-native-library>`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UsesLibrary {
    pub name: String,
    pub required: bool,
}

impl UsesLibrary {
    /// Apply one declaration with `PackageImpl.addUsesLibrary` /
    /// `addUsesOptionalLibrary` semantics: a required declaration upgrades and
    /// moves an optional one to the required list.
    pub fn declare(list: &mut Vec<UsesLibrary>, name: String, required: bool) {
        if required {
            if let Some(index) = list
                .iter()
                .position(|entry| !entry.required && entry.name == name)
            {
                list.remove(index);
            }
            list.push(UsesLibrary { name, required: true });
        } else if !list.iter().any(|entry| entry.required && entry.name == name) {
            list.push(UsesLibrary { name, required: false });
        }
    }
}

/// One `<permission>` the package **declares** (SYSUI3B).
///
/// `PackageParser.parsePermission` (`base/core/java/android/content/pm/PackageParser.java`,
/// tag android-14.0.0_r75) turns the element into a `PermissionInfo`; the
/// fields here are the ones an `IPermissionManager.getPermissionInfo` answer
/// needs. `label`/`description` keep a literal string attribute as written; a
/// `@string/...` reference stays unset (`None`), because resolving it would
/// need the declaring package's resource table — the store reports the gap
/// rather than inventing a label.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DeclaredPermission {
    /// `android:name` (already normalised by `PackageParser`: a bare class name
    /// gets the package prefix, exactly as the platform does).
    pub name: String,
    /// A literal `android:label` string, when the manifest gives one.
    pub label: Option<String>,
    /// A literal `android:description` string, when the manifest gives one.
    pub description: Option<String>,
    /// `android:permissionGroup` (fully qualified, as written).
    pub group: Option<String>,
    /// `android:protectionLevel` as written (`"dangerous"`, `"signature|privileged"`).
    pub protection_level: Option<String>,
    /// `android:backgroundPermission`.
    pub background_permission: Option<String>,
}

/// A typed `<meta-data>` value, stored exactly as `PackageParser.parseMetaData`
/// (`.cache/aosp/base/core/java/android/content/pm/PackageParser.java`, tag
/// android-14.0.0_r75) writes it into the owning `PackageItemInfo`'s `Bundle`:
///
/// ```text
/// v = sa.peekValue(android:resource);
/// if (v != null && v.resourceId != 0)         data.putInt(name, v.resourceId);
/// else if (v.type == TYPE_STRING)             data.putString(name, v.coerceToString());
/// else if (v.type == TYPE_INT_BOOLEAN)        data.putBoolean(name, v.data != 0);
/// else if (TYPE_FIRST_INT <= v.type <= TYPE_LAST_INT) data.putInt(name, v.data);
/// else if (v.type == TYPE_FLOAT)              data.putFloat(name, v.getFloat());
/// else                                        warn (RIGID_PARSER off: not stored)
/// ```
///
/// `TYPE_FIRST_INT..=TYPE_LAST_INT` is `0x10..=0x1f`, i.e. int dec, int hex and
/// the four colour types; all of them are `putInt`. Stock `TypedArray.peekValue`
/// resolves resource references in `android:value` (such as
/// `android:value="@integer/google_play_services_version"`) through the APK's
/// `resources.arsc` table before checking the resulting value type; only
/// `android:resource` stores the raw resource id (`MetaDataValue::Reference`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MetaDataValue {
    /// `android:value="text"` -> `Bundle.putString`.
    String(String),
    /// `android:value="3"` (int dec/hex, colour) -> `Bundle.putInt`.
    Int(i32),
    /// `android:value="true"` -> `Bundle.putBoolean`.
    Boolean(bool),
    /// `android:value="1.5"` -> `Bundle.putFloat`.
    Float(f32),
    /// `android:resource="@xml/x"` -> `Bundle.putInt(name, resourceId)`.
    Reference(u32),
}

/// One `<meta-data android:name="…" android:value|android:resource="…"/>`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MetaDataEntry {
    /// `android:name` (the `Bundle` key).
    pub name: String,
    /// The typed value `PackageParser` stores under that key.
    pub value: MetaDataValue,
}

/// One `<supports-screens>` attribute value for the accepted AXML forms.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SupportsScreensValue {
    /// aapt2 writes an explicit `true` as `TYPE_INT_BOOLEAN` data `-1`; AOSP's
    /// `v < 0` branch makes this bypass the targetSdk gates.
    True,
    /// aapt2 writes an explicit `false` as data `0`.
    False,
    /// An `@bool/...` reference. Stock `Resources.obtainAttributes` resolves
    /// references through `AssetManager` before `getInteger` sees the value,
    /// but Raydo has no `resources.arsc` handle in `Manifest::parse` /
    /// `application_flags` (plumbing it needs `Apk::manifest` + PMS changes),
    /// so this is recorded but the flag is conservatively left clear.
    Reference(u32),
}

/// `<supports-screens>` attributes, as `PackageParser.parseBaseApkCommon` reads
/// them (`.cache/aosp/base/core/java/android/content/pm/PackageParser.java`,
/// tag android-14.0.0_r75: defaults `:1993-1998`, parsing `:2244-2274`, flag
/// derivation `:2476-2503`).
///
/// AOSP starts every value at the "unknown" sentinel `1`, which is why `None`
/// (absent) is not `false`: the stock condition is
/// `v < 0 || (v > 0 && targetSdk >= gate)`, with gates DONUT (4) for
/// small/large/resizeable/anyDensity and GINGERBREAD (9) for xlarge;
/// `normalScreens` has no gate. Explicit `true` (`-1`) bypasses a gate and
/// explicit `false` (`0`) clears the bit. Integer-typed attributes are
/// malformed for these boolean declarations and are not modelled.
///
/// The parser's effective screen SDK is `targetSdkVersion`, which AOSP defaults
/// to `minSdkVersion` inside `<uses-sdk>` and to `0` when `<uses-sdk>` is
/// absent. [`Manifest::application_flags`] therefore uses
/// `target_sdk.or(min_sdk).unwrap_or(0)`, not the API-34 fallback used by
/// unrelated application attributes (`usesCleartextTraffic` etc.).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct SupportsScreens {
    pub small_screens: Option<SupportsScreensValue>,
    pub normal_screens: Option<SupportsScreensValue>,
    pub large_screens: Option<SupportsScreensValue>,
    pub xlarge_screens: Option<SupportsScreensValue>,
    pub resizeable: Option<SupportsScreensValue>,
    pub any_density: Option<SupportsScreensValue>,
}

/// The `<application>` element's attributes.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct ApplicationInfo {
    pub name: Option<String>,
    pub resizeable_activity: Option<bool>,
    pub label: Option<String>,
    pub label_ref: Option<u32>,
    pub debuggable: Option<bool>,
    pub allow_backup: Option<bool>,
    pub extract_native_libs: Option<bool>,
    /// `android:hardwareAccelerated` (absent = application default, see PMS).
    pub hardware_accelerated: Option<bool>,
    /// W31: the rest of `ParsingPackageUtils.parseBaseApplication`'s
    /// `ApplicationInfo.flags` inputs. `None` means "attribute absent"; the
    /// stock default is applied in [`Manifest::application_flags`], never here.
    pub has_code: Option<bool>,
    pub uses_cleartext_traffic: Option<bool>,
    /// `android:requestLegacyExternalStorage`.
    pub request_legacy_external_storage: Option<bool>,
    pub large_heap: Option<bool>,
    pub supports_rtl: Option<bool>,
    pub is_game: Option<bool>,
    pub vm_safe_mode: Option<bool>,
    pub allow_clear_user_data: Option<bool>,
    pub allow_task_reparenting: Option<bool>,
    pub test_only: Option<bool>,
    pub multi_arch: Option<bool>,
    /// `<supports-screens>` is a `<manifest>` child, but AOSP stores the parsed
    /// density/screen flags in `ApplicationInfo`; keeping it here also keeps
    /// `ApplicationInfo`'s `Default` the single "all attributes absent" value.
    pub supports_screens: SupportsScreens,
    pub theme: Option<u32>,
    pub network_security_config_res: Option<u32>,
    pub process: Option<String>,
    /// `android:permission` on `<application>` (effective for components).
    pub permission: Option<String>,
    /// `android:enabled` on `<application>`: `false` disables every component
    /// (``PackageParser.parseBaseApplication`` -> `ApplicationInfo.enabled`;
    /// `false` means none of them can be the launcher entry).
    pub enabled: Option<bool>,
    /// `android:classLoaderName` on `<application>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_loader_name: Option<String>,
    /// `<meta-data>` children of `<application>`, in declaration order
    /// (`PackageParser.mAppMetaData`).
    pub meta_data: Vec<MetaDataEntry>,
}

/// The kind of a manifest component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    Activity,
    /// `<activity-alias>`: a launcher entry that points at an `<activity>`
    /// through `android:targetActivity`. `PackageParser.parseActivityAlias`
    /// stores it in the same activity list as a plain `<activity>`, which is
    /// why it lives in [`Manifest::activities`] here.
    ActivityAlias,
    Service,
    Receiver,
    Provider,
}

/// A `<data>` element inside an `<intent-filter>`.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct IntentData {
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub port: Option<String>,
    pub path: Option<String>,
    pub path_prefix: Option<String>,
    pub path_pattern: Option<String>,
    pub path_suffix: Option<String>,
    pub path_advanced_pattern: Option<String>,
    pub mime_type: Option<String>,
}

/// An `<intent-filter>`.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct IntentFilter {
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub data: Vec<IntentData>,
    /// `android:priority` (`IntentFilter.getPriority()`), default 0.
    pub priority: i32,
}

impl IntentFilter {
    pub fn has_action(&self, action: &str) -> bool {
        self.actions.iter().any(|a| a == action)
    }

    pub fn has_category(&self, category: &str) -> bool {
        self.categories.iter().any(|c| c == category)
    }

    pub fn is_launcher(&self) -> bool {
        self.has_action("android.intent.action.MAIN")
            && self.has_category("android.intent.category.LAUNCHER")
    }
}

/// An activity/service/receiver/provider declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Component {
    pub kind: ComponentKind,
    pub name: String,
    /// `android:authorities` (`<provider>` only), split on `;`.
    pub authorities: Vec<String>,
    pub exported: Option<bool>,
    pub launch_mode: Option<String>,
    pub process: Option<String>,
    #[serde(default)]
    pub isolated_process: Option<bool>,
    pub permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_permission: Option<String>,
    pub foreground_service_type: Option<i32>,
    /// `android:grantUriPermissions` (`<provider>` only); `None` when absent,
    /// which is the platform default `false`.
    pub grant_uri_permissions: Option<bool>,
    /// `android:initOrder` (`<provider>` only); `None` when absent (platform
    /// default `0`). Higher values are installed first.
    pub init_order: Option<i32>,
    pub label: Option<String>,
    pub label_ref: Option<u32>,
    /// `android:theme` resource ID; `None` when absent (the platform falls back
    /// to `ApplicationInfo.theme`). For `<activity-alias>`, the target
    /// activity's theme (`PackageParser.parseActivityAlias`: `info.theme =
    /// target.info.theme`).
    pub theme: Option<u32>,
    pub intent_filters: Vec<IntentFilter>,
    /// `<activity-alias android:targetActivity>` as a fully qualified class
    /// name (`ActivityInfo.targetActivity`, which `ActivityThread` loads);
    /// `None` for a plain `<activity>` and for a `service`/`receiver`/`provider`.
    pub target_activity: Option<String>,
    /// `android:enabled` on the component; `None` when absent (default `true`).
    pub enabled: Option<bool>,
    /// `<meta-data>` children of this component (`PackageParser`'s
    /// `Component.metaData`, which `generateProviderInfo`/`generateActivityInfo`
    /// copy into the parcelable `metaData` field only under `GET_META_DATA`).
    pub meta_data: Vec<MetaDataEntry>,
    pub resizeable_activity: Option<bool>,
    /// `android:noHistory` on an `<activity>` (`ActivityInfo.FLAG_NO_HISTORY`).
    pub no_history: Option<bool>,
    /// `android:excludeFromRecents` on an `<activity>`
    /// (`ActivityInfo.FLAG_EXCLUDE_FROM_RECENTS`).
    pub exclude_from_recents: Option<bool>,
    /// `android:documentLaunchMode` on an `<activity>` as the `ActivityInfo`
    /// constant (`DOCUMENT_LAUNCH_*`, 0 when absent or invalid).
    pub document_launch_mode: Option<i32>,
    /// `android:lockTaskMode` on an `<activity>` as the `ActivityInfo`
    /// constant (`LOCK_TASK_LAUNCH_MODE_*`), `None` when absent.
    pub lock_task_mode: Option<i32>,
    /// `android:maxRecents` on an `<activity>`.
    pub max_recents: Option<i32>,
    /// `android:autoRemoveFromRecents` on an `<activity>`
    /// (`ActivityInfo.FLAG_AUTO_REMOVE_FROM_RECENTS`).
    pub auto_remove_from_recents: Option<bool>,
    /// `android:supportsPictureInPicture` on an activity declaration; `None`
    /// when absent (platform default `false`).
    pub supports_picture_in_picture: Option<bool>,
    /// `android:configChanges` on an `<activity>`, as declared.
    pub config_changes: Option<i32>,
    /// `android:windowSoftInputMode` on an `<activity>`, as declared.
    pub soft_input_mode: Option<i32>,
    /// `android:screenOrientation` on an `<activity>`.
    pub screen_orientation: Option<i32>,
    /// `android:taskAffinity` on an `<activity>`; an empty value stays empty.
    pub task_affinity: Option<String>,
    /// `android:parentActivityName` as a fully qualified class name.
    pub parent_activity_name: Option<String>,
    /// `android:splitName` or the declaring split APK's `split` attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_tags: Option<Vec<String>>,
}

/// The typed `AndroidManifest.xml` model.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Manifest {
    pub package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<String>,
    #[serde(default)]
    pub revision_code: i32,
    #[serde(default)]
    pub is_feature_split: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_for_split: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses_split_names: Vec<String>,
    #[serde(default)]
    pub is_split_required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_split_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_types: Vec<String>,
    #[serde(default)]
    pub isolated_splits: bool,
    pub version_code: Option<i64>,
    pub version_code_major: Option<i32>,
    pub version_name: Option<String>,
    pub min_sdk: Option<u32>,
    pub target_sdk: Option<u32>,
    pub max_sdk: Option<u32>,
    pub compile_sdk: Option<u32>,
    pub uses_permissions: Vec<UsesPermission>,
    pub uses_features: Vec<UsesFeature>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses_libraries: Vec<UsesLibrary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses_native_libraries: Vec<UsesLibrary>,
    /// Every `<permission>` the package itself declares, in manifest order.
    pub permissions: Vec<DeclaredPermission>,
    /// `<protected-broadcast>` names declared by the package.
    pub protected_broadcasts: Vec<String>,
    pub application: ApplicationInfo,
    pub activities: Vec<Component>,
    pub services: Vec<Component>,
    pub receivers: Vec<Component>,
    pub providers: Vec<Component>,
    /// Every `<instrumentation>` of the package, in manifest order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub instrumentations: Vec<Instrumentation>,
    /// `<queries><package android:name="..."/>` declarations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries_packages: Vec<String>,
    /// `<queries><intent>...</intent>` declarations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries_intents: Vec<IntentFilter>,
    /// `<queries><provider android:authorities="..."/>` declarations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries_providers: Vec<String>,
    /// `android:forceQueryable` on `<application>`.
    #[serde(default)]
    pub force_queryable: bool,
}

/// One `<instrumentation>` declaration (`ParsedInstrumentationUtils`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Instrumentation {
    /// Fully qualified runner class.
    pub name: String,
    /// `android:targetPackage`.
    pub target_package: String,
    /// `android:targetProcesses`, when declared.
    pub target_processes: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
}

impl Manifest {
    /// Build the typed model from an AXML DOM without resolving resource
    /// references inside `<meta-data android:value="@...">`.
    pub fn parse(doc: &XmlDocument) -> Result<Manifest> {
        Self::parse_with_resources(doc, None)
    }

    /// True if any `<meta-data>` under `<application>` or its components has a
    /// `TypedValue::Reference` in `android:value` (so parsing `resources.arsc`
    /// is worth doing).
    #[must_use]
    pub fn has_meta_data_value_reference(doc: &XmlDocument) -> bool {
        fn node_has_ref(parent: &XmlNode) -> bool {
            parent.children_named("meta-data").any(|md| {
                // `android:resource` takes precedence over `android:value`.
                if let Some(TypedValue::Reference(id)) = md.attribute("resource").map(|a| &a.value)
                {
                    if *id != 0 {
                        return false;
                    }
                }
                matches!(
                    md.attribute("value").map(|a| &a.value),
                    Some(TypedValue::Reference(id)) if *id != 0
                )
            })
        }
        let Some(app) = doc.root.children_named("application").next() else {
            return false;
        };
        if node_has_ref(app) {
            return true;
        }
        app.children.iter().any(|child| {
            matches!(
                child.name.as_str(),
                "activity" | "activity-alias" | "service" | "receiver" | "provider"
            ) && node_has_ref(child)
        })
    }

    /// Whether any `<provider>` declares a reference-typed `android:initOrder`
    /// (e.g. `@integer/provider_init_order`), which needs `resources.arsc` to
    /// resolve.
    #[must_use]
    pub fn has_provider_init_order_reference(doc: &XmlDocument) -> bool {
        doc.root.children_named("application").any(|app| {
            app.children_named("provider").any(|provider| {
                matches!(
                    provider.attribute("initOrder").map(|a| &a.value),
                    Some(TypedValue::Reference(id)) if *id != 0
                )
            })
        })
    }

    #[must_use]
    pub fn has_component_string_reference(doc: &XmlDocument) -> bool {
        let is_ref = |node: &XmlNode, name: &str| {
            matches!(
                node.attribute(name).map(|a| &a.value),
                Some(TypedValue::Reference(id)) if *id != 0
            )
        };
        doc.root.children_named("application").any(|app| {
            is_ref(app, "name")
                || is_ref(app, "process")
                || app.children.iter().any(|child| {
                    matches!(
                        child.name.as_str(),
                        "activity" | "activity-alias" | "service" | "receiver" | "provider"
                    ) && [
                        "name",
                        "authorities",
                        "launchMode",
                        "process",
                        "permission",
                        "readPermission",
                        "writePermission",
                        "targetActivity",
                        "attributionTags",
                    ]
                    .iter()
                    .any(|name| is_ref(child, name))
                })
        })
    }

    /// Whether a boolean manifest attribute this model reads is a resource
    /// reference (e.g. `android:enabled="@bool/..."`), which needs
    /// `resources.arsc` to resolve.
    #[must_use]
    pub fn has_boolean_reference(doc: &XmlDocument) -> bool {
        let any_ref = |node: &XmlNode, names: &[&str]| {
            names.iter().any(|name| {
                matches!(
                    node.attribute(name).map(|a| &a.value),
                    Some(TypedValue::Reference(id)) if *id != 0
                )
            })
        };
        doc.root.children.iter().any(|child| match child.name.as_str() {
            "uses-feature" => any_ref(child, &["required"]),
            "application" => {
                any_ref(child, APPLICATION_BOOLS)
                    || child.children.iter().any(|node| {
                        matches!(
                            node.name.as_str(),
                            "activity" | "activity-alias" | "service" | "receiver" | "provider"
                        ) && any_ref(node, COMPONENT_BOOLS)
                    })
                    || child.children.iter().any(|node| {
                        matches!(node.name.as_str(), "uses-library" | "uses-native-library")
                            && any_ref(node, &["required"])
                    })
            }
            _ => false,
        })
    }

    /// Build the typed model from an AXML DOM, resolving resource references
    /// (`<meta-data android:value>`, component strings, boolean attributes)
    /// against `res` when supplied.
    pub fn parse_with_resources(
        doc: &XmlDocument,
        res: Option<&ResourceTable>,
    ) -> Result<Manifest> {
        let root = &doc.root;
        let package = attr_string(root, "package").unwrap_or_default();
        let split = attr_string(root, "split").filter(|s| !s.is_empty());
        let revision_code = attr_i32(root, "revisionCode").unwrap_or(0);
        let is_feature_split = bool_attr_resolved(root, "isFeatureSplit", res).unwrap_or(false);
        let config_for_split = attr_string(root, "configForSplit").filter(|s| !s.is_empty());
        let is_split_required = bool_attr_resolved(root, "isSplitRequired", res).unwrap_or(false);
        let required_split_types = parse_split_type_list(attr_string(root, "requiredSplitTypes"));
        let split_types = parse_split_type_list(attr_string(root, "splitTypes"));
        let isolated_splits = bool_attr_resolved(root, "isolatedSplits", res).unwrap_or(false);
        let version_code = attr_i64(root, "versionCode");
        let version_code_major = attr_i32(root, "versionCodeMajor");
        let version_name = attr_string(root, "versionName");
        let compile_sdk = attr_u32(root, "compileSdkVersion");

        let mut min_sdk = None;
        let mut target_sdk = None;
        let mut max_sdk = None;
        let mut uses_split_names = Vec::new();
        let mut uses_permissions = Vec::new();
        let mut uses_features = Vec::new();
        let mut uses_libraries = Vec::new();
        let mut uses_native_libraries = Vec::new();
        let mut permissions = Vec::new();
        let mut protected_broadcasts = Vec::new();
        let mut instrumentations = Vec::new();
        let mut queries_packages = Vec::new();
        let mut queries_intents = Vec::new();
        let mut queries_providers = Vec::new();
        let mut force_queryable = false;
        let mut application = ApplicationInfo::default();
        let mut supports_screens = SupportsScreens::default();

        for child in &root.children {
            match child.name.as_str() {
                "uses-sdk" => {
                    min_sdk = attr_u32(child, "minSdkVersion");
                    target_sdk = attr_u32(child, "targetSdkVersion");
                    max_sdk = attr_u32(child, "maxSdkVersion");
                }
                "uses-split" => {
                    if let Some(name) = attr_string(child, "name").filter(|n| !n.is_empty()) {
                        uses_split_names.push(name);
                    }
                }
                "uses-permission" | "uses-permission-sdk-23" => {
                    if let Some(name) = attr_string(child, "name") {
                        uses_permissions.push(UsesPermission {
                            name,
                            max_sdk: attr_u32(child, "maxSdkVersion"),
                        });
                    }
                }
                "uses-feature" => {
                    if let Some(name) = attr_string(child, "name") {
                        uses_features.push(UsesFeature {
                            name,
                            required: bool_attr_resolved(child, "required", res),
                            version: attr_u32(child, "version"),
                        });
                    }
                }
                "permission" => {
                    if let Some(name) = attr_string(child, "name") {
                        // `PackageParser.parsePermissionName`: a bare name is
                        // prefixed with the package, a leading dot is resolved
                        // against it; a fully qualified name is kept.
                        permissions.push(DeclaredPermission {
                            name: fq_name(&package, &name),
                            label: attr_string(child, "label"),
                            description: attr_string(child, "description"),
                            group: attr_string(child, "permissionGroup"),
                            protection_level: attr_string(child, "protectionLevel"),
                            background_permission: attr_string(child, "backgroundPermission"),
                        });
                    }
                }
                "protected-broadcast" => {
                    if let Some(name) = attr_string(child, "name") {
                        protected_broadcasts.push(name);
                    }
                }
                "instrumentation" => {
                    if let (Some(name), Some(target_package)) = (
                        attr_string(child, "name"),
                        attr_string(child, "targetPackage"),
                    ) {
                        instrumentations.push(Instrumentation {
                            name: fq_name(&package, &name),
                            target_package,
                            target_processes: attr_string(child, "targetProcesses"),
                            handle_profiling: bool_attr_resolved(child, "handleProfiling", res)
                                .unwrap_or(false),
                            functional_test: bool_attr_resolved(child, "functionalTest", res)
                                .unwrap_or(false),
                        });
                    }
                }
                "queries" => {
                    for q in &child.children {
                        match q.name.as_str() {
                            "package" => {
                                if let Some(name) = attr_string(q, "name").filter(|n| !n.is_empty())
                                {
                                    queries_packages.push(name);
                                }
                            }
                            "intent" => {
                                queries_intents.push(parse_intent_filter(q, res));
                            }
                            "provider" => {
                                if let Some(auths) = attr_string(q, "authorities") {
                                    for a in auths.split(';').filter(|s| !s.is_empty()) {
                                        queries_providers.push(a.to_string());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "supports-screens" => parse_supports_screens(child, &mut supports_screens),
                "application" => {
                    application = parse_application(child, &package, res);
                    force_queryable =
                        bool_attr_resolved(child, "forceQueryable", res).unwrap_or(false);
                    for lib in child.children_named("uses-library") {
                        if let Some(name) = attr_string(lib, "name") {
                            let required = bool_attr_resolved(lib, "required", res)
                                .unwrap_or(true);
                            UsesLibrary::declare(&mut uses_libraries, name, required);
                        }
                    }
                    for lib in child.children_named("uses-native-library") {
                        if let Some(name) = attr_string(lib, "name") {
                            let required = bool_attr_resolved(lib, "required", res)
                                .unwrap_or(true);
                            UsesLibrary::declare(&mut uses_native_libraries, name, required);
                        }
                    }
                }
                _ => {}
            }
        }

        let app_permission = application.permission.as_deref();
        let manifest_split = split.as_deref();
        let (activities, services, receivers, providers) =
            match root.children_named("application").next() {
                Some(app) => (
                    parse_activities(app, &package, res, app_permission, manifest_split),
                    parse_components(app, ComponentKind::Service, &package, res, app_permission, manifest_split),
                    parse_components(app, ComponentKind::Receiver, &package, res, app_permission, manifest_split),
                    parse_components(app, ComponentKind::Provider, &package, res, app_permission, manifest_split),
                ),
                None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            };

        application.supports_screens = supports_screens;

        Ok(Manifest {
            package,
            split,
            revision_code,
            is_feature_split,
            config_for_split,
            uses_split_names,
            is_split_required,
            required_split_types,
            split_types,
            isolated_splits,
            version_code,
            version_code_major,
            version_name,
            min_sdk,
            target_sdk,
            max_sdk,
            compile_sdk,
            uses_permissions,
            uses_features,
            uses_libraries,
            uses_native_libraries,
            permissions,
            protected_broadcasts,
            application,
            activities,
            services,
            receivers,
            providers,
            instrumentations,
            queries_packages,
            queries_intents,
            queries_providers,
            force_queryable,
        })
    }

    /// The `MAIN`/`LAUNCHER` component, if declared.
    ///
    /// Candidates are `<activity>` **and** `<activity-alias>` declarations whose
    /// `<intent-filter>` names both `android.intent.action.MAIN` and
    /// `android.intent.category.LAUNCHER` — the same set
    /// `PackageParser.parseBaseApplication` puts in `mActivities`. RefApp is the
    /// reason this exists: its launcher entries are `<activity-alias>` elements
    /// (`LauncherIconLight`/`LauncherIconSystem`/`LauncherIconDark`) targeting
    /// `LauncherActivity`, so a scan of `<activity>` alone finds no launcher and
    /// `raydo inspect` reported `launcher_activity: null`.
    ///
    /// Resolution is deterministic and matches `PackageParser` +
    /// `LauncherApps` semantics:
    ///
    /// 1. a component with `android:enabled="false"` (or an application with
    ///    `android:enabled="false"`) is never the entry;
    /// 2. enabled aliases come first, then enabled activities — an alias exists
    ///    specifically to be the launcher entry (themed icons), and the target
    ///    activity usually carries no launcher filter at all;
    /// 3. within a group, manifest declaration order wins.
    ///
    /// The returned component is the one a launcher `Intent` names: for an
    /// alias that is the **alias**, and `target_activity` holds the class the
    /// framework actually instantiates.
    pub fn launcher_activity(&self) -> Option<&Component> {
        let app_enabled = self.application.enabled.unwrap_or(true);
        let enabled = |c: &&Component| app_enabled && c.enabled.unwrap_or(true);
        let launchers = || {
            self.activities
                .iter()
                .filter(|c| c.intent_filters.iter().any(IntentFilter::is_launcher))
        };
        launchers()
            .filter(|c| c.kind == ComponentKind::ActivityAlias && enabled(&c))
            .chain(launchers().filter(|c| c.kind == ComponentKind::Activity && enabled(&c)))
            .next()
    }

    /// The resolved application label (literal first, then resource lookup).
    pub fn app_label(&self, res: Option<&ResourceTable>) -> Option<String> {
        self.application.label.clone().or_else(|| {
            self.application
                .label_ref
                .and_then(|id| res.and_then(|r| r.resolve_string(id)))
        })
    }

    /// The resolved label of a component (falls back to nothing).
    pub fn component_label(&self, c: &Component, res: Option<&ResourceTable>) -> Option<String> {
        c.label.clone().or_else(|| {
            c.label_ref
                .and_then(|id| res.and_then(|r| r.resolve_string(id)))
        })
    }

    /// The `<application>` `ApplicationInfo.flags` **as `PackageParser` computes
    /// them**, transcribed from `.cache/aosp/base/core/java/android/content/pm/
    /// PackageParser.java::parseBaseApplication` (tag android-14.0.0_r75) and
    /// checked against the API-34 image's `ApplicationInfo` constants.
    ///
    /// `FLAG_INSTALLED` is **not** a parser flag: the package manager sets it on
    /// an installed package after parsing, so it is applied separately by
    /// [`Self::application_flags_installed`].
    ///
    /// Attributes this model does not carry yet (backupAgent, `killAfterRestore`,
    /// `restoreAnyVersion`, `fullBackupOnly`) are documented as unmodelled: their
    /// bits are only set when a backup agent is declared, and no corpus APK
    /// declares one.
    #[must_use]
    pub fn application_flags(&self) -> i32 {
        // `usesCleartextTraffic` and `hardwareAccelerated` default from
        // targetSdkVersion, so an absent `<uses-sdk>` keeps the launcher's
        // previous assumption (API 34).
        let target_sdk = self.target_sdk.unwrap_or(34) as i32;
        let app = &self.application;
        let mut flags = 0i32;
        // PackageParser.parseBaseApplication, in its own order.
        if app.allow_backup.unwrap_or(true) {
            flags |= FLAG_ALLOW_BACKUP;
        }
        if app.debuggable.unwrap_or(false) {
            flags |= FLAG_DEBUGGABLE;
        }
        if app.vm_safe_mode.unwrap_or(false) {
            flags |= FLAG_VM_SAFE_MODE;
        }
        if app.hardware_accelerated.unwrap_or(target_sdk >= 14) {
            flags |= FLAG_HARDWARE_ACCELERATED;
        }
        if app.has_code.unwrap_or(true) {
            flags |= FLAG_HAS_CODE;
        }
        if app.allow_task_reparenting.unwrap_or(false) {
            flags |= FLAG_ALLOW_TASK_REPARENTING;
        }
        if app.allow_clear_user_data.unwrap_or(true) {
            flags |= FLAG_ALLOW_CLEAR_USER_DATA;
        }
        if app.test_only.unwrap_or(false) {
            flags |= FLAG_TEST_ONLY;
        }
        if app.large_heap.unwrap_or(false) {
            flags |= FLAG_LARGE_HEAP;
        }
        // `sa.getBoolean(usesCleartextTraffic, targetSdkVersion < P)`: an app
        // targeting API 27 or lower may talk cleartext by default; an app
        // targeting 28+ must ask for `android:usesCleartextTraffic="true"`.
        if app.uses_cleartext_traffic.unwrap_or(target_sdk < 28) {
            flags |= FLAG_USES_CLEARTEXT_TRAFFIC;
        }
        if app.supports_rtl.unwrap_or(false) {
            flags |= FLAG_SUPPORTS_RTL;
        }
        if app.multi_arch.unwrap_or(false) {
            flags |= FLAG_MULTIARCH;
        }
        if app.extract_native_libs.unwrap_or(true) {
            flags |= FLAG_EXTRACT_NATIVE_LIBS;
        }
        if app.is_game.unwrap_or(false) {
            flags |= FLAG_IS_GAME;
        }
        // `<supports-screens>` (`PackageParser.parseBaseApkCommon` r75:2476-2503).
        // Screen flags use the parser's effective target SDK
        // (`targetSdkVersion`, defaulting to `minSdkVersion` inside
        // `<uses-sdk>` and to 0 when `<uses-sdk>` is absent), NOT the API-34
        // fallback used by unrelated application attributes above.
        let screen_sdk = self.target_sdk.or(self.min_sdk).unwrap_or(0) as i32;
        let screens = &app.supports_screens;
        if screen_flag(screens.small_screens, screen_sdk, Some(4)) {
            flags |= FLAG_SUPPORTS_SMALL_SCREENS;
        }
        if screen_flag(screens.normal_screens, screen_sdk, None) {
            flags |= FLAG_SUPPORTS_NORMAL_SCREENS;
        }
        if screen_flag(screens.large_screens, screen_sdk, Some(4)) {
            flags |= FLAG_SUPPORTS_LARGE_SCREENS;
        }
        if screen_flag(screens.xlarge_screens, screen_sdk, Some(9)) {
            flags |= FLAG_SUPPORTS_XLARGE_SCREENS;
        }
        if screen_flag(screens.resizeable, screen_sdk, Some(4)) {
            flags |= FLAG_RESIZEABLE_FOR_SCREENS;
        }
        if screen_flag(screens.any_density, screen_sdk, Some(4)) {
            flags |= FLAG_SUPPORTS_SCREEN_DENSITIES;
        }
        flags
    }

    /// The flags a **stock package manager leaves on an installed package**:
    /// the parser's flags plus `FLAG_INSTALLED` (`PackageManagerService`).
    #[must_use]
    pub fn application_flags_installed(&self) -> i32 {
        self.application_flags() | FLAG_INSTALLED
    }

    /// All components as `(kind, &Component)`.
    pub fn all_components(&self) -> Vec<(ComponentKind, &Component)> {
        let mut out = Vec::new();
        for c in &self.activities {
            out.push((c.kind, c));
        }
        for c in &self.services {
            out.push((ComponentKind::Service, c));
        }
        for c in &self.receivers {
            out.push((ComponentKind::Receiver, c));
        }
        for c in &self.providers {
            out.push((ComponentKind::Provider, c));
        }
        out
    }
}

/// The boolean `<application>` attributes [`parse_application`] reads.
const APPLICATION_BOOLS: &[&str] = &[
    "debuggable",
    "allowBackup",
    "extractNativeLibs",
    "hardwareAccelerated",
    "enabled",
    "resizeableActivity",
    "hasCode",
    "usesCleartextTraffic",
    "requestLegacyExternalStorage",
    "largeHeap",
    "supportsRtl",
    "isGame",
    "vmSafeMode",
    "allowClearUserData",
    "allowTaskReparenting",
    "testOnly",
    "multiArch",
];
/// The boolean component attributes [`parse_component`] reads.
const COMPONENT_BOOLS: &[&str] = &[
    "exported",
    "grantUriPermissions",
    "enabled",
    "resizeableActivity",
    "supportsPictureInPicture",
];

fn parse_application(app: &XmlNode, package: &str, res: Option<&ResourceTable>) -> ApplicationInfo {
    let (label, label_ref) = label_of(app);
    ApplicationInfo {
        name: attr_string_resolved(app, "name", res).map(|n| fq_name(package, &n)),
        label,
        label_ref,
        debuggable: bool_attr_resolved(app, "debuggable", res),
        allow_backup: bool_attr_resolved(app, "allowBackup", res),
        extract_native_libs: bool_attr_resolved(app, "extractNativeLibs", res),
        hardware_accelerated: bool_attr_resolved(app, "hardwareAccelerated", res),
        enabled: bool_attr_resolved(app, "enabled", res),
        resizeable_activity: bool_attr_resolved(app, "resizeableActivity", res),
        has_code: bool_attr_resolved(app, "hasCode", res),
        uses_cleartext_traffic: bool_attr_resolved(app, "usesCleartextTraffic", res),
        request_legacy_external_storage: bool_attr_resolved(
            app,
            "requestLegacyExternalStorage",
            res,
        ),
        large_heap: bool_attr_resolved(app, "largeHeap", res),
        supports_rtl: bool_attr_resolved(app, "supportsRtl", res),
        is_game: bool_attr_resolved(app, "isGame", res),
        vm_safe_mode: bool_attr_resolved(app, "vmSafeMode", res),
        allow_clear_user_data: bool_attr_resolved(app, "allowClearUserData", res),
        allow_task_reparenting: bool_attr_resolved(app, "allowTaskReparenting", res),
        test_only: bool_attr_resolved(app, "testOnly", res),
        multi_arch: bool_attr_resolved(app, "multiArch", res),
        supports_screens: SupportsScreens::default(),
        theme: attr_ref(app, "theme"),
        network_security_config_res: attr_ref(app, "networkSecurityConfig"),
        process: attr_string_resolved(app, "process", res),
        permission: attr_string_resolved(app, "permission", res).filter(|name| !name.is_empty()),
        class_loader_name: attr_string_resolved(app, "classLoaderName", res)
            .filter(|name| !name.is_empty()),
        meta_data: parse_meta_data(app, res),
    }
}

fn parse_split_type_list(raw: Option<String>) -> Vec<String> {
    raw.map(|text| {
        text.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// `v < 0 || (v > 0 && sdk >= gate)`, with `getInteger`'s absent sentinel
/// `1` for `None`. `gate == None` is the ungated `normalScreens != 0` case.
/// An unresolved reference is conservative: keep the bit clear rather than
/// granting density support the app did not literally ask for.
fn screen_flag(value: Option<SupportsScreensValue>, screen_sdk: i32, gate: Option<i32>) -> bool {
    let gated = gate.map_or(true, |threshold| screen_sdk >= threshold);
    match value {
        None => gated,
        Some(SupportsScreensValue::True) => true,
        Some(SupportsScreensValue::False) => false,
        Some(SupportsScreensValue::Reference(_)) => false,
    }
}

fn parse_supports_screens(node: &XmlNode, screens: &mut SupportsScreens) {
    // `sa.getInteger(attr, current)` keeps the current value for an absent
    // attribute, so later `<supports-screens>` tags merge into earlier ones
    // instead of resetting the group.
    if let Some(value) = parse_screen_value(node, "smallScreens") {
        screens.small_screens = Some(value);
    }
    if let Some(value) = parse_screen_value(node, "normalScreens") {
        screens.normal_screens = Some(value);
    }
    if let Some(value) = parse_screen_value(node, "largeScreens") {
        screens.large_screens = Some(value);
    }
    if let Some(value) = parse_screen_value(node, "xlargeScreens") {
        screens.xlarge_screens = Some(value);
    }
    if let Some(value) = parse_screen_value(node, "resizeable") {
        screens.resizeable = Some(value);
    }
    if let Some(value) = parse_screen_value(node, "anyDensity") {
        screens.any_density = Some(value);
    }
}

/// Our AXML decoder collapses `TYPE_INT_BOOLEAN` to a bool, and aapt2 encodes
/// `true` as `-1`, so `Boolean(true)` is the bypassing `True` state. Stock
/// resolves `@bool` references before `getInteger`; Raydo has no resource table
/// here, so references are recorded as unsupported rather than resolved.
/// Malformed boolean input is likewise left unsupported.
fn parse_screen_value(node: &XmlNode, name: &str) -> Option<SupportsScreensValue> {
    match &node.attribute(name)?.value {
        TypedValue::Boolean(true) => Some(SupportsScreensValue::True),
        TypedValue::Boolean(false) => Some(SupportsScreensValue::False),
        TypedValue::Reference(id) => Some(SupportsScreensValue::Reference(*id)),
        _ => None,
    }
}

/// `<activity>` and `<activity-alias>` declarations, in manifest order.
///
/// An alias is kept in the activity list (§`PackageParser.parseActivityAlias`
/// adds it to `owner.activities`) and carries its `targetActivity`, so the
/// launcher filter on an alias is visible to [`Manifest::launcher_activity`].
fn parse_activities(
    parent: &XmlNode,
    package: &str,
    res: Option<&ResourceTable>,
    app_permission: Option<&str>,
    manifest_split: Option<&str>,
) -> Vec<Component> {
    let mut out = Vec::new();
    for node in &parent.children {
        let kind = match node.name.as_str() {
            "activity" => ComponentKind::Activity,
            "activity-alias" => ComponentKind::ActivityAlias,
            _ => continue,
        };
        if let Some(component) = parse_component(node, kind, package, res, app_permission, manifest_split) {
            out.push(component);
        }
    }
    // `parseActivityAlias` copies the target's `theme`; an alias has no
    // `android:theme` of its own in the manifest schema.
    let alias_themes: Vec<(usize, Option<u32>)> = out
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == ComponentKind::ActivityAlias)
        .map(|(i, c)| {
            let theme = c
                .target_activity
                .as_deref()
                .and_then(|target| {
                    out.iter()
                        .find(|t| t.kind == ComponentKind::Activity && t.name == target)
                })
                .and_then(|t| t.theme);
            (i, theme)
        })
        .collect();
    for (i, theme) in alias_themes {
        out[i].theme = theme;
    }
    out
}

fn parse_components(
    parent: &XmlNode,
    kind: ComponentKind,
    package: &str,
    res: Option<&ResourceTable>,
    app_permission: Option<&str>,
    manifest_split: Option<&str>,
) -> Vec<Component> {
    let tag = match kind {
        ComponentKind::Activity | ComponentKind::ActivityAlias => "activity",
        ComponentKind::Service => "service",
        ComponentKind::Receiver => "receiver",
        ComponentKind::Provider => "provider",
    };
    let mut out = Vec::new();
    for node in parent.children_named(tag) {
        if let Some(component) = parse_component(node, kind, package, res, app_permission, manifest_split) {
            out.push(component);
        }
    }
    out
}

fn parse_component(
    node: &XmlNode,
    kind: ComponentKind,
    package: &str,
    res: Option<&ResourceTable>,
    app_permission: Option<&str>,
    manifest_split: Option<&str>,
) -> Option<Component> {
    let raw_name = attr_string_resolved(node, "name", res).unwrap_or_default();
    if raw_name.is_empty() {
        return None;
    }
    let (label, label_ref) = label_of(node);
    let mut intent_filters = Vec::new();
    for f in node.children_named("intent-filter") {
        intent_filters.push(parse_intent_filter(f, res));
    }
    let authorities = attr_string_resolved(node, "authorities", res)
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let permission = match attr_string_resolved(node, "permission", res) {
        None => app_permission.map(str::to_string),
        Some(value) if value.is_empty() => None,
        Some(value) => Some(value),
    };
    let read_permission = attr_string_resolved(node, "readPermission", res)
        .filter(|value| !value.is_empty());
    let write_permission = attr_string_resolved(node, "writePermission", res)
        .filter(|value| !value.is_empty());
    Some(Component {
        kind,
        name: fq_name(package, &raw_name),
        authorities,
        exported: bool_attr_resolved(node, "exported", res),
        launch_mode: launch_mode_attr(node, res),
        process: attr_string_resolved(node, "process", res),
        isolated_process: bool_attr_resolved(node, "isolatedProcess", res),
        permission,
        read_permission,
        write_permission,
        foreground_service_type: (kind == ComponentKind::Service)
            .then(|| attr_i32(node, "foregroundServiceType"))
            .flatten(),
        grant_uri_permissions: bool_attr_resolved(node, "grantUriPermissions", res),
        init_order: init_order_of(node, res),
        label,
        label_ref,
        theme: (kind == ComponentKind::Activity)
            .then(|| attr_ref(node, "theme"))
            .flatten(),
        intent_filters,
        target_activity: attr_string_resolved(node, "targetActivity", res)
            .map(|t| fq_name(package, &t)),
        enabled: bool_attr_resolved(node, "enabled", res),
        meta_data: parse_meta_data(node, res),
        resizeable_activity: bool_attr_resolved(node, "resizeableActivity", res),
        no_history: bool_attr_resolved(node, "noHistory", res),
        exclude_from_recents: bool_attr_resolved(node, "excludeFromRecents", res),
        document_launch_mode: document_launch_mode_attr(node, res),
        lock_task_mode: int_attr_resolved(node, "lockTaskMode", res),
        max_recents: int_attr_resolved(node, "maxRecents", res),
        auto_remove_from_recents: bool_attr_resolved(node, "autoRemoveFromRecents", res),
        supports_picture_in_picture: bool_attr_resolved(node, "supportsPictureInPicture", res),
        config_changes: int_attr_resolved(node, "configChanges", res),
        soft_input_mode: int_attr_resolved(node, "windowSoftInputMode", res),
        screen_orientation: int_attr_resolved(node, "screenOrientation", res),
        task_affinity: attr_string_resolved(node, "taskAffinity", res),
        parent_activity_name: attr_string_resolved(node, "parentActivityName", res)
            .filter(|parent| !parent.is_empty())
            .map(|parent| fq_name(package, &parent)),
        split_name: attr_string_resolved(node, "splitName", res)
            .filter(|name| !name.is_empty())
            .or_else(|| manifest_split.map(str::to_string)),
        attribution_tags: attr_string_resolved(node, "attributionTags", res)
            .filter(|s| !s.is_empty())
            .map(|s| s.split('|').map(str::to_string).collect()),
    })
}

/// `<meta-data>` children of a node, as `PackageParser.parseMetaData` stores
/// them. An entry without `android:name` is skipped (stock rejects the manifest;
/// Raydo keeps the rest of the declaration rather than failing the whole parse),
/// and an entry whose value type the platform does not support is not stored
/// (`parseMetaData` logs it when `RIGID_PARSER` is off).
fn parse_meta_data(node: &XmlNode, res: Option<&ResourceTable>) -> Vec<MetaDataEntry> {
    let mut out = Vec::new();
    for md in node.children_named("meta-data") {
        let Some(name) = attr_string(md, "name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let Some(value) = meta_data_value(md, res) else {
            continue;
        };
        out.push(MetaDataEntry { name, value });
    }
    out
}

fn meta_data_value(node: &XmlNode, res: Option<&ResourceTable>) -> Option<MetaDataValue> {
    // `parseMetaData` reads `android:resource` first and prefers it whenever
    // the typed value carries a non-zero resource id.
    if let Some(TypedValue::Reference(id)) = node.attribute("resource").map(|a| &a.value) {
        if *id != 0 {
            return Some(MetaDataValue::Reference(*id));
        }
    }
    match node.attribute("value").map(|a| &a.value)? {
        TypedValue::String(text) => Some(MetaDataValue::String(text.clone())),
        TypedValue::Boolean(flag) => Some(MetaDataValue::Boolean(*flag)),
        TypedValue::IntDec(value) => Some(MetaDataValue::Int(*value)),
        TypedValue::IntHex(value) => Some(MetaDataValue::Int(*value as i32)),
        TypedValue::ColorArgb8(colour)
        | TypedValue::ColorRgb8(colour)
        | TypedValue::ColorArgb4(colour)
        | TypedValue::ColorRgb4(colour) => Some(MetaDataValue::Int(*colour as i32)),
        TypedValue::Float(value) => Some(MetaDataValue::Float(*value)),
        // `TypedArray.peekValue` resolves resource references in `android:value`
        // (e.g. `@integer/google_play_services_version`) against the APK's
        // `resources.arsc` before `PackageParser.parseMetaData` stores them.
        TypedValue::Reference(id) => {
            let resolved = res?.resolve_value(*id)?;
            match resolved {
                ResValue::String(text) => Some(MetaDataValue::String(text.clone())),
                ResValue::Boolean(flag) => Some(MetaDataValue::Boolean(*flag)),
                ResValue::IntDec(value) => Some(MetaDataValue::Int(*value)),
                ResValue::IntHex(value) => Some(MetaDataValue::Int(*value as i32)),
                ResValue::Color(colour) => Some(MetaDataValue::Int(*colour as i32)),
                ResValue::Float(value) => Some(MetaDataValue::Float(*value)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_intent_filter(node: &XmlNode, res: Option<&ResourceTable>) -> IntentFilter {
    let mut filter = IntentFilter {
        priority: int_attr_resolved(node, "priority", res).unwrap_or(0),
        ..IntentFilter::default()
    };
    for child in &node.children {
        match child.name.as_str() {
            "action" => {
                if let Some(name) = attr_string(child, "name") {
                    filter.actions.push(name);
                }
            }
            "category" => {
                if let Some(name) = attr_string(child, "name") {
                    filter.categories.push(name);
                }
            }
            "data" => {
                filter.data.push(IntentData {
                    scheme: attr_string(child, "scheme"),
                    host: attr_string(child, "host"),
                    port: attr_string(child, "port"),
                    path: attr_string(child, "path"),
                    path_prefix: attr_string(child, "pathPrefix"),
                    path_pattern: attr_string(child, "pathPattern"),
                    path_suffix: attr_string(child, "pathSuffix"),
                    path_advanced_pattern: attr_string(child, "pathAdvancedPattern"),
                    mime_type: attr_string(child, "mimeType"),
                });
            }
            _ => {}
        }
    }
    filter
}

/// Resolve a manifest component name to a fully-qualified name.
pub fn fq_name(package: &str, name: &str) -> String {
    if name.starts_with('.') {
        format!("{package}{name}")
    } else if !name.contains('.') && !package.is_empty() {
        format!("{package}.{name}")
    } else {
        name.to_string()
    }
}

fn attribute<'a>(node: &'a XmlNode, name: &str) -> Option<&'a XmlAttribute> {
    node.attribute(name)
}

fn attr_string_resolved(
    node: &XmlNode,
    name: &str,
    res: Option<&ResourceTable>,
) -> Option<String> {
    match &attribute(node, name)?.value {
        TypedValue::Reference(id) => res?.resolve_string(*id),
        _ => attr_string(node, name),
    }
}

fn attr_string(node: &XmlNode, name: &str) -> Option<String> {
    match &attribute(node, name)?.value {
        TypedValue::String(s) => Some(s.clone()),
        TypedValue::Boolean(b) => Some(b.to_string()),
        TypedValue::IntDec(i) => Some(i.to_string()),
        TypedValue::IntHex(h) => Some(format!("{h:#x}")),
        _ => None,
    }
}

fn attr_u32(node: &XmlNode, name: &str) -> Option<u32> {
    match &attribute(node, name)?.value {
        TypedValue::IntDec(i) if *i >= 0 => Some(*i as u32),
        TypedValue::IntHex(h) => Some(*h),
        _ => None,
    }
}

fn attr_i32(node: &XmlNode, name: &str) -> Option<i32> {
    match &attribute(node, name)?.value {
        TypedValue::IntDec(i) => Some(*i),
        TypedValue::IntHex(h) => Some(*h as i32),
        _ => None,
    }
}

/// `android:initOrder`: a literal integer, or an `@integer/...` reference
/// resolved through `res` the way `TypedArray.getInt` resolves it.
fn init_order_of(node: &XmlNode, res: Option<&ResourceTable>) -> Option<i32> {
    match &attribute(node, "initOrder")?.value {
        TypedValue::Reference(id) => match res?.resolve_value(*id)? {
            ResValue::IntDec(value) => Some(*value),
            ResValue::IntHex(value) => Some(*value as i32),
            _ => None,
        },
        _ => attr_i32(node, "initOrder"),
    }
}

/// `android:launchMode` by name. `aapt2` compiles the enum to its number
/// (`ActivityInfo.LAUNCH_*`), so an APK carries `2` for `singleTask`.
fn launch_mode_attr(node: &XmlNode, res: Option<&ResourceTable>) -> Option<String> {
    const NAMES: [&str; 5] = [
        "standard",
        "singleTop",
        "singleTask",
        "singleInstance",
        "singleInstancePerTask",
    ];
    match int_attr_resolved(node, "launchMode", res) {
        Some(mode) => NAMES.get(usize::try_from(mode).ok()?).map(|name| (*name).to_string()),
        None => attr_string_resolved(node, "launchMode", res),
    }
}

/// `android:documentLaunchMode`: a literal enum value or a resource reference
/// resolved through `res` as `TypedArray.getInt` resolves it. Values follow
/// `ActivityInfo.DOCUMENT_LAUNCH_*` (`none` 0, `intoExisting` 1, `always` 2,
/// `never` 3); an unknown value is `None`.
fn document_launch_mode_attr(node: &XmlNode, res: Option<&ResourceTable>) -> Option<i32> {
    let from_string = |value: &str| -> Option<i32> {
        match value.trim() {
            "none" => Some(0),
            "intoExisting" => Some(1),
            "always" => Some(2),
            "never" => Some(3),
            _ => value.parse::<i32>().ok().filter(|v| (0..=3).contains(v)),
        }
    };
    match &attribute(node, "documentLaunchMode")?.value {
        TypedValue::IntDec(value) => (0..=3).contains(value).then_some(*value),
        TypedValue::IntHex(value) => i32::try_from(*value).ok().filter(|v| (0..=3).contains(v)),
        TypedValue::String(value) => from_string(value),
        TypedValue::Reference(id) => match res?.resolve_value(*id)? {
            ResValue::IntDec(value) => (0..=3).contains(value).then_some(*value),
            ResValue::IntHex(value) => {
                i32::try_from(*value).ok().filter(|v| (0..=3).contains(v))
            }
            ResValue::String(value) => from_string(value),
            _ => None,
        },
        _ => attribute(node, "documentLaunchMode")?
            .raw_value
            .as_deref()
            .and_then(from_string),
    }
}

/// An integer attribute, with an `@integer/...` reference resolved through
/// `res` the way `TypedArray.getInt` resolves it.
fn int_attr_resolved(node: &XmlNode, name: &str, res: Option<&ResourceTable>) -> Option<i32> {
    match &attribute(node, name)?.value {
        TypedValue::IntDec(value) => Some(*value),
        TypedValue::IntHex(value) => i32::try_from(*value).ok(),
        TypedValue::Reference(id) => match res?.resolve_value(*id)? {
            ResValue::IntDec(value) => Some(*value),
            ResValue::IntHex(value) => i32::try_from(*value).ok(),
            ResValue::String(value) => value.trim().parse::<i32>().ok(),
            _ => None,
        },
        _ => attribute(node, name)?
            .raw_value
            .as_deref()
            .and_then(|value| value.trim().parse::<i32>().ok()),
    }
}

/// A boolean attribute, with a `@bool/...` reference resolved through `res` as
/// `TypedArray.getBoolean` does. `None` when it is absent or does not resolve;
/// the caller applies the platform default.
#[must_use]
pub fn bool_attr_resolved(node: &XmlNode, name: &str, res: Option<&ResourceTable>) -> Option<bool> {
    match &attribute(node, name)?.value {
        TypedValue::Boolean(b) => Some(*b),
        TypedValue::IntDec(i) => Some(*i != 0),
        TypedValue::Reference(id) => res?.resolve_bool(*id),
        _ => None,
    }
}

fn attr_i64(node: &XmlNode, name: &str) -> Option<i64> {
    match &attribute(node, name)?.value {
        TypedValue::IntDec(i) => Some(*i as i64),
        TypedValue::IntHex(h) => Some(*h as i64),
        _ => None,
    }
}

fn attr_ref(node: &XmlNode, name: &str) -> Option<u32> {
    match &attribute(node, name)?.value {
        TypedValue::Reference(r) => Some(*r),
        _ => None,
    }
}

fn label_of(node: &XmlNode) -> (Option<String>, Option<u32>) {
    match node.attribute("label") {
        Some(a) => match &a.value {
            TypedValue::String(s) => (Some(s.clone()), None),
            TypedValue::Reference(r) => (None, Some(*r)),
            other => (Some(other.display()), None),
        },
        None => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

    pub(crate) fn attr(name: &str, value: TypedValue) -> XmlAttribute {
        XmlAttribute {
            namespace: Some(ANDROID_NS.to_string()),
            name: name.to_string(),
            raw_value: None,
            value,
            resource_id: None,
            name_index: 0,
        }
    }

    pub(crate) fn node(
        name: &str,
        attributes: Vec<XmlAttribute>,
        children: Vec<XmlNode>,
    ) -> XmlNode {
        XmlNode {
            namespace: None,
            name: name.to_string(),
            line: 0,
            attributes,
            children,
        }
    }

    fn meta(name: &str, attribute: XmlAttribute) -> XmlNode {
        node(
            "meta-data",
            vec![
                attr("name", TypedValue::String(name.to_string())),
                attribute,
            ],
            Vec::new(),
        )
    }

    fn value(v: TypedValue) -> XmlNode {
        meta("k", attr("value", v))
    }

    pub(crate) fn document(application_children: Vec<XmlNode>) -> XmlDocument {
        XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    vec![attr("name", TypedValue::String(".App".into()))],
                    application_children,
                )],
            ),
        }
    }

    /// A manifest with optional `<uses-sdk>` (min/target) and extra
    /// `<manifest>` children (`<supports-screens>`).
    fn document_with_sdk(
        min_sdk: Option<i32>,
        target_sdk: Option<i32>,
        manifest_children: Vec<XmlNode>,
    ) -> XmlDocument {
        let mut children = Vec::new();
        if min_sdk.is_some() || target_sdk.is_some() {
            let mut attrs = Vec::new();
            if let Some(api) = min_sdk {
                attrs.push(attr("minSdkVersion", TypedValue::IntDec(api)));
            }
            if let Some(api) = target_sdk {
                attrs.push(attr("targetSdkVersion", TypedValue::IntDec(api)));
            }
            children.push(node("uses-sdk", attrs, Vec::new()));
        }
        children.extend(manifest_children);
        children.push(node(
            "application",
            vec![attr("name", TypedValue::String(".App".into()))],
            Vec::new(),
        ));
        XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                children,
            ),
        }
    }

    fn document_with(target_sdk: Option<i32>, manifest_children: Vec<XmlNode>) -> XmlDocument {
        document_with_sdk(None, target_sdk, manifest_children)
    }

    #[test]
    fn an_instrumentation_is_part_of_the_model_with_a_full_class_name() {
        let declared = node(
            "instrumentation",
            vec![
                attr("name", TypedValue::String(".Runner".into())),
                attr("targetPackage", TypedValue::String("pkg.app".into())),
            ],
            Vec::new(),
        );
        let manifest = Manifest::parse(&document_with(Some(34), vec![declared])).expect("parse");
        assert_eq!(
            manifest.instrumentations,
            [Instrumentation {
                name: "pkg.Runner".into(),
                target_package: "pkg.app".into(),
                target_processes: None,
                handle_profiling: false,
                functional_test: false,
            }]
        );
        let plain = Manifest::parse(&document_with(Some(34), Vec::new())).expect("parse");
        assert!(plain.instrumentations.is_empty());
    }

    /// SYSUI3B: `<permission>` declarations are part of the typed model, with
    /// the platform's name normalisation (`PackageParser.parsePermissionName`).
    #[test]
    fn a_declared_permission_keeps_its_label_group_and_protection_level() {
        let document = document_with_sdk(
            None,
            Some(34),
            vec![
                node(
                    "permission",
                    vec![
                        attr("name", TypedValue::String(".permission.PROBE".into())),
                        attr("label", TypedValue::String("probe permission".into())),
                        attr(
                            "description",
                            TypedValue::String("a declared permission".into()),
                        ),
                        attr(
                            "permissionGroup",
                            TypedValue::String("pkg.permission-group.PROBE".into()),
                        ),
                        attr(
                            "protectionLevel",
                            TypedValue::String("dangerous|instant".into()),
                        ),
                        attr(
                            "backgroundPermission",
                            TypedValue::String("pkg.permission.PROBE_BACKGROUND".into()),
                        ),
                    ],
                    Vec::new(),
                ),
                node(
                    "permission",
                    vec![
                        attr("name", TypedValue::String("Bare".into())),
                        attr("protectionLevel", TypedValue::String("signature".into())),
                    ],
                    Vec::new(),
                ),
            ],
        );
        let manifest = Manifest::parse(&document).expect("manifest parses");
        assert_eq!(manifest.permissions.len(), 2);
        let probe = &manifest.permissions[0];
        assert_eq!(probe.name, "pkg.permission.PROBE");
        assert_eq!(probe.label.as_deref(), Some("probe permission"));
        assert_eq!(probe.description.as_deref(), Some("a declared permission"));
        assert_eq!(probe.group.as_deref(), Some("pkg.permission-group.PROBE"));
        assert_eq!(probe.protection_level.as_deref(), Some("dangerous|instant"));
        assert_eq!(
            probe.background_permission.as_deref(),
            Some("pkg.permission.PROBE_BACKGROUND")
        );
        // A bare name gets the package prefix, and an absent label stays absent
        // (a `@string/...` reference would too: resolving it needs the app's
        // resource table).
        assert_eq!(manifest.permissions[1].name, "pkg.Bare");
        assert_eq!(manifest.permissions[1].label, None);
    }

    /// One `<activity>`/`<activity-alias>` with an optional MAIN/LAUNCHER
    /// `<intent-filter>` and an optional `android:enabled`.
    pub(crate) fn component_node(
        tag: &str,
        name: &str,
        target: Option<&str>,
        enabled: Option<bool>,
        launcher: bool,
    ) -> XmlNode {
        let mut attrs = vec![attr("name", TypedValue::String(name.to_string()))];
        if let Some(target) = target {
            attrs.push(attr(
                "targetActivity",
                TypedValue::String(target.to_string()),
            ));
        }
        if let Some(enabled) = enabled {
            attrs.push(attr("enabled", TypedValue::Boolean(enabled)));
        }
        let mut children = Vec::new();
        if launcher {
            children.push(node(
                "intent-filter",
                Vec::new(),
                vec![
                    node(
                        "action",
                        vec![attr(
                            "name",
                            TypedValue::String("android.intent.action.MAIN".to_string()),
                        )],
                        Vec::new(),
                    ),
                    node(
                        "category",
                        vec![attr(
                            "name",
                            TypedValue::String("android.intent.category.LAUNCHER".to_string()),
                        )],
                        Vec::new(),
                    ),
                ],
            ));
        }
        node(tag, attrs, children)
    }

    fn supports_screens(attributes: Vec<XmlAttribute>) -> XmlNode {
        node("supports-screens", attributes, Vec::new())
    }

    const ALL_SCREEN_FLAGS: i32 = FLAG_SUPPORTS_SMALL_SCREENS
        | FLAG_SUPPORTS_NORMAL_SCREENS
        | FLAG_SUPPORTS_LARGE_SCREENS
        | FLAG_RESIZEABLE_FOR_SCREENS
        | FLAG_SUPPORTS_SCREEN_DENSITIES
        | FLAG_SUPPORTS_XLARGE_SCREENS;

    fn screen_flags(manifest: &Manifest) -> i32 {
        manifest.application_flags() & ALL_SCREEN_FLAGS
    }

    /// `PackageParser.parseBaseApkCommon` (r75:1993-1998, 2476-2503) starts
    /// every value at the "unknown" sentinel `1`. The screen effective SDK is
    /// `targetSdkVersion`, defaulting to `minSdkVersion` inside `<uses-sdk>`
    /// and to `0` when `<uses-sdk>` is absent; it must not inherit the API-34
    /// fallback used by unrelated application attributes.
    #[test]
    fn supports_screens_absent_uses_screen_effective_sdk_defaults() {
        let cases = [
            // (min, target, expected) — no <uses-sdk> means SDK 0: only the
            // ungated normalScreens default survives.
            (None, None, FLAG_SUPPORTS_NORMAL_SCREENS),
            (Some(3), None, FLAG_SUPPORTS_NORMAL_SCREENS),
            (
                Some(4),
                None,
                ALL_SCREEN_FLAGS & !FLAG_SUPPORTS_XLARGE_SCREENS,
            ),
            (Some(9), None, ALL_SCREEN_FLAGS),
            (Some(26), Some(3), FLAG_SUPPORTS_NORMAL_SCREENS),
            (
                None,
                Some(8),
                ALL_SCREEN_FLAGS & !FLAG_SUPPORTS_XLARGE_SCREENS,
            ),
            (Some(26), Some(34), ALL_SCREEN_FLAGS),
        ];
        for (min_sdk, target_sdk, expected) in cases {
            let doc = document_with_sdk(min_sdk, target_sdk, Vec::new());
            let manifest = Manifest::parse(&doc).expect("manifest");
            assert_eq!(
                screen_flags(&manifest),
                expected,
                "minSdk {min_sdk:?}, targetSdk {target_sdk:?}"
            );
        }
    }

    /// Each explicit `false` clears exactly its own bit; all six false leave
    /// the compatibility mask empty. This is how an app intentionally opts out
    /// of a screen class or of density scaling (`anyDensity=false` is the
    /// legacy mode `ActivityThread` reads).
    #[test]
    fn supports_screens_explicit_false_clears_only_its_flag() {
        for (attribute, bit) in [
            ("smallScreens", FLAG_SUPPORTS_SMALL_SCREENS),
            ("normalScreens", FLAG_SUPPORTS_NORMAL_SCREENS),
            ("largeScreens", FLAG_SUPPORTS_LARGE_SCREENS),
            ("xlargeScreens", FLAG_SUPPORTS_XLARGE_SCREENS),
            ("resizeable", FLAG_RESIZEABLE_FOR_SCREENS),
            ("anyDensity", FLAG_SUPPORTS_SCREEN_DENSITIES),
        ] {
            let doc = document_with_sdk(
                None,
                Some(34),
                vec![supports_screens(vec![attr(
                    attribute,
                    TypedValue::Boolean(false),
                )])],
            );
            let manifest = Manifest::parse(&doc).expect("manifest");
            assert_eq!(
                screen_flags(&manifest),
                ALL_SCREEN_FLAGS & !bit,
                "{attribute}=false must clear only its bit"
            );
        }

        let doc = document_with_sdk(
            None,
            Some(34),
            vec![supports_screens(
                [
                    ("smallScreens", FLAG_SUPPORTS_SMALL_SCREENS),
                    ("normalScreens", FLAG_SUPPORTS_NORMAL_SCREENS),
                    ("largeScreens", FLAG_SUPPORTS_LARGE_SCREENS),
                    ("xlargeScreens", FLAG_SUPPORTS_XLARGE_SCREENS),
                    ("resizeable", FLAG_RESIZEABLE_FOR_SCREENS),
                    ("anyDensity", FLAG_SUPPORTS_SCREEN_DENSITIES),
                ]
                .into_iter()
                .map(|(name, _)| attr(name, TypedValue::Boolean(false)))
                .collect(),
            )],
        );
        let manifest = Manifest::parse(&doc).expect("manifest");
        assert_eq!(screen_flags(&manifest), 0, "all six explicit false");
    }

    /// aapt2 stores an explicit `true` as `-1`, which hits AOSP's `v < 0`
    /// branch and bypasses the DONUT/GINGERBREAD gates; an absent attribute
    /// (`1`) does not.
    #[test]
    fn supports_screens_explicit_true_bypasses_target_sdk_gates() {
        for (min_sdk, target_sdk) in [(None, None), (Some(1), Some(3)), (Some(26), Some(34))] {
            let attrs = [
                "smallScreens",
                "normalScreens",
                "largeScreens",
                "xlargeScreens",
                "resizeable",
                "anyDensity",
            ]
            .into_iter()
            .map(|name| attr(name, TypedValue::Boolean(true)))
            .collect();
            let doc = document_with_sdk(min_sdk, target_sdk, vec![supports_screens(attrs)]);
            let manifest = Manifest::parse(&doc).expect("manifest");
            assert_eq!(
                screen_flags(&manifest),
                ALL_SCREEN_FLAGS,
                "minSdk {min_sdk:?}, targetSdk {target_sdk:?}: explicit true bypasses gates"
            );
        }
    }

    /// A resource reference is recorded but cannot be resolved: Raydo has no
    /// `resources.arsc` handle in `Manifest::parse` / `application_flags`
    /// (plumbing it needs `Apk::manifest` + PMS changes, deferred), so the
    /// density bit stays clear rather than being granted by the
    /// absent-attribute default. Stock resolves `@bool` before `getInteger`;
    /// this under-grants `@bool/true` but matches `@bool/false`.
    #[test]
    fn supports_screens_reference_is_recorded_and_not_granted() {
        let doc = document_with_sdk(
            None,
            Some(34),
            vec![supports_screens(vec![attr(
                "anyDensity",
                TypedValue::Reference(0x7f05_0001),
            )])],
        );
        let manifest = Manifest::parse(&doc).expect("manifest");
        assert_eq!(
            manifest.application.supports_screens.any_density,
            Some(SupportsScreensValue::Reference(0x7f05_0001))
        );
        assert_eq!(
            manifest.application_flags() & FLAG_SUPPORTS_SCREEN_DENSITIES,
            0,
            "an unresolved @bool reference must not grant density support"
        );
        assert_eq!(
            screen_flags(&manifest),
            ALL_SCREEN_FLAGS & !FLAG_SUPPORTS_SCREEN_DENSITIES,
            "the other absent defaults are unaffected"
        );
    }

    /// Every typed value kind `PackageParser.parseMetaData` stores, exactly as
    /// it stores it (`putString`/`putInt`/`putBoolean`/`putFloat`, and the
    /// `android:resource` reference as `putInt(name, resourceId)`).
    #[test]
    fn meta_data_typed_values_follow_parse_meta_data() {
        let doc = document(vec![
            value(TypedValue::String("text".into())),
            value(TypedValue::IntDec(-7)),
            value(TypedValue::IntHex(0x7f0b_0001)),
            value(TypedValue::Boolean(true)),
            value(TypedValue::Float(1.5)),
            value(TypedValue::ColorArgb8(0xffff_0000)),
            value(TypedValue::ColorRgb4(0x0f00)),
            meta("res", attr("resource", TypedValue::Reference(0x7f0b_0002))),
        ]);
        let manifest = Manifest::parse(&doc).expect("manifest");
        let entries = &manifest.application.meta_data;
        assert_eq!(
            entries
                .iter()
                .map(|e| e.value.clone())
                .collect::<Vec<MetaDataValue>>(),
            vec![
                MetaDataValue::String("text".into()),
                MetaDataValue::Int(-7),
                MetaDataValue::Int(0x7f0b_0001),
                MetaDataValue::Boolean(true),
                MetaDataValue::Float(1.5),
                MetaDataValue::Int(0xffff_0000u32 as i32),
                MetaDataValue::Int(0x0f00),
                MetaDataValue::Reference(0x7f0b_0002),
            ],
            "typed values in declaration order"
        );
        assert!(entries.iter().all(|e| e.name == "k" || e.name == "res"));
    }

    /// `android:resource` wins over `android:value` (`parseMetaData` peeks the
    /// reference first), a reference in `android:value` is not a stored type,
    /// and an entry with neither attribute is dropped.
    #[test]
    fn meta_data_reference_rules_match_parse_meta_data() {
        let doc = document(vec![
            node(
                "meta-data",
                vec![
                    attr("name", TypedValue::String("both".into())),
                    attr("value", TypedValue::String("ignored".into())),
                    attr("resource", TypedValue::Reference(0x7f01_0000)),
                ],
                Vec::new(),
            ),
            value(TypedValue::Reference(0x7f01_0001)),
            node(
                "meta-data",
                vec![attr("name", TypedValue::String("empty".into()))],
                Vec::new(),
            ),
            node(
                "meta-data",
                vec![attr("value", TypedValue::IntDec(1))],
                Vec::new(),
            ),
        ]);
        let manifest = Manifest::parse(&doc).expect("manifest");
        assert_eq!(
            manifest.application.meta_data,
            vec![MetaDataEntry {
                name: "both".into(),
                value: MetaDataValue::Reference(0x7f01_0000),
            }],
            "resource wins; a reference in android:value is not stored; \
             nameless and valueless entries are dropped"
        );
    }

    /// Components carry their own `<meta-data>` (`Component.metaData`), which is
    /// what PMS copies into `ProviderInfo`/`ServiceInfo`/`ActivityInfo` only
    /// when `GET_META_DATA` is requested.
    #[test]
    fn component_meta_data_is_carried_per_component() {
        let doc = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    Vec::new(),
                    vec![
                        node(
                            "provider",
                            vec![
                                attr("name", TypedValue::String(".P".into())),
                                attr("authorities", TypedValue::String("pkg".into())),
                            ],
                            vec![meta(
                                "android.support.FILE_PROVIDER_PATHS",
                                attr("resource", TypedValue::Reference(0x7f0b_0000)),
                            )],
                        ),
                        node(
                            "service",
                            vec![attr("name", TypedValue::String(".S".into()))],
                            vec![value(TypedValue::Boolean(false))],
                        ),
                        node(
                            "activity",
                            vec![attr("name", TypedValue::String(".A".into()))],
                            vec![value(TypedValue::String("shortcut".into()))],
                        ),
                    ],
                )],
            ),
        };
        let manifest = Manifest::parse(&doc).expect("manifest");
        assert!(manifest.application.meta_data.is_empty());
        assert_eq!(
            manifest.providers[0].meta_data,
            vec![MetaDataEntry {
                name: "android.support.FILE_PROVIDER_PATHS".into(),
                value: MetaDataValue::Reference(0x7f0b_0000),
            }]
        );
        assert_eq!(
            manifest.services[0].meta_data,
            vec![MetaDataEntry {
                name: "k".into(),
                value: MetaDataValue::Boolean(false),
            }]
        );
        assert_eq!(
            manifest.activities[0].meta_data,
            vec![MetaDataEntry {
                name: "k".into(),
                value: MetaDataValue::String("shortcut".into()),
            }]
        );
    }

    /// A real corpus APK: `org.billthefarmer.editor` declares
    /// `<provider android:name="androidx.core.content.FileProvider">` with
    /// `android.support.FILE_PROVIDER_PATHS` = `@xml/…` (aapt2 dump xmltree,
    /// build-tools 35.0.0). FileProvider resolves exactly that entry through
    /// `resolveContentProvider(authority, GET_META_DATA)`.
    #[test]
    fn corpus_editor_provider_meta_data_is_a_reference() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/corpus/k1/apks/org.billthefarmer.editor_196_1.96.apk");
        if raydo_test_support::require_prereq(
            path.is_file(),
            "corpus_editor_provider_meta_data_is_a_reference",
            &format!(
                "{} is absent — put the corpus APK under .cache/corpus/k1/apks",
                path.display()
            ),
        )
        .is_none()
        {
            return;
        }
        let apk = crate::Apk::open(&path).expect("open editor APK");
        let manifest = apk.manifest().expect("parse editor manifest");
        let provider = manifest
            .providers
            .iter()
            .find(|c| c.name.ends_with("FileProvider"))
            .expect("editor declares androidx FileProvider");
        let entry = provider
            .meta_data
            .iter()
            .find(|e| e.name == "android.support.FILE_PROVIDER_PATHS")
            .expect("FILE_PROVIDER_PATHS metadata");
        match entry.value {
            MetaDataValue::Reference(id) => assert_ne!(id, 0, "a resolved @xml resource id"),
            ref other => panic!("expected a resource reference, got {other:?}"),
        }
    }

    #[test]
    fn activity_themes_parse_overrides_inherit_through_alias_and_keep_absent_none() {
        const APP_THEME: u32 = 0x7f14_02f9;
        const FIRST: u32 = 0x7f14_02ec;
        const SECOND: u32 = 0x7f14_02fa;
        let dom = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    vec![
                        attr("name", TypedValue::String(".App".into())),
                        attr("theme", TypedValue::Reference(APP_THEME)),
                    ],
                    vec![
                        node(
                            "activity",
                            vec![
                                attr("name", TypedValue::String(".First".into())),
                                attr("theme", TypedValue::Reference(FIRST)),
                            ],
                            Vec::new(),
                        ),
                        node(
                            "activity",
                            vec![
                                attr("name", TypedValue::String(".Second".into())),
                                attr("theme", TypedValue::Reference(SECOND)),
                            ],
                            Vec::new(),
                        ),
                        node(
                            "activity",
                            vec![attr("name", TypedValue::String(".NoTheme".into()))],
                            Vec::new(),
                        ),
                        node(
                            "activity-alias",
                            vec![
                                attr("name", TypedValue::String(".Alias".into())),
                                attr(
                                    "targetActivity",
                                    TypedValue::String(".First".into()),
                                ),
                            ],
                            Vec::new(),
                        ),
                    ],
                )],
            ),
        };
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(manifest.application.theme, Some(APP_THEME));
        let theme_of = |name: &str| {
            manifest
                .activities
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .theme
        };
        assert_eq!(theme_of("pkg.First"), Some(FIRST));
        assert_eq!(theme_of("pkg.Second"), Some(SECOND));
        assert_eq!(theme_of("pkg.NoTheme"), None);
        assert_eq!(
            (theme_of("pkg.NoTheme"), manifest.application.theme),
            (None, Some(APP_THEME)),
            "absent activity theme keeps app-theme fallback"
        );
        assert_eq!(
            theme_of("pkg.Alias"),
            Some(FIRST),
            "activity-alias inherits its target's theme"
        );
        let alias = manifest
            .activities
            .iter()
            .find(|c| c.name == "pkg.Alias")
            .expect("alias");
        assert_eq!(alias.kind, ComponentKind::ActivityAlias);
        assert_eq!(alias.target_activity.as_deref(), Some("pkg.First"));
    }

    #[test]
    fn a_compiled_launch_mode_number_becomes_its_name() {
        let mode = |value: TypedValue| {
            let dom = document(vec![node(
                "activity",
                vec![attr("name", TypedValue::String(".A".into())), attr("launchMode", value)],
                Vec::new(),
            )]);
            Manifest::parse(&dom).expect("manifest").activities[0].launch_mode.clone()
        };
        for (number, name) in [
            (0, "standard"),
            (1, "singleTop"),
            (2, "singleTask"),
            (3, "singleInstance"),
            (4, "singleInstancePerTask"),
        ] {
            assert_eq!(mode(TypedValue::IntDec(number)).as_deref(), Some(name));
            assert_eq!(mode(TypedValue::IntHex(number as u32)).as_deref(), Some(name));
        }
        assert_eq!(mode(TypedValue::String("singleTask".into())).as_deref(), Some("singleTask"));
        assert_eq!(mode(TypedValue::IntDec(9)), None);
    }

    #[test]
    fn recents_and_document_attributes_parse_on_activities_and_aliases() {
        let dom = document(vec![
            node(
                "activity",
                vec![
                    attr("name", TypedValue::String(".Doc".into())),
                    attr("noHistory", TypedValue::IntDec(1)),
                    attr("excludeFromRecents", TypedValue::IntDec(1)),
                    attr("documentLaunchMode", TypedValue::IntDec(2)),
                    attr("lockTaskMode", TypedValue::IntDec(2)),
                    attr("maxRecents", TypedValue::IntDec(5)),
                    attr("autoRemoveFromRecents", TypedValue::IntDec(1)),
                ],
                Vec::new(),
            ),
            node(
                "activity",
                vec![
                    attr("name", TypedValue::String(".Strings".into())),
                    attr(
                        "documentLaunchMode",
                        TypedValue::String("intoExisting".into()),
                    ),
                ],
                Vec::new(),
            ),
            node(
                "activity-alias",
                vec![
                    attr("name", TypedValue::String(".Alias".into())),
                    attr(
                        "targetActivity",
                        TypedValue::String(".Doc".into()),
                    ),
                    attr("maxRecents", TypedValue::IntDec(9)),
                ],
                Vec::new(),
            ),
        ]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        let activity = |name: &str| {
            manifest
                .activities
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        let doc = activity("pkg.Doc");
        assert_eq!(doc.no_history, Some(true));
        assert_eq!(doc.exclude_from_recents, Some(true));
        assert_eq!(doc.document_launch_mode, Some(2));
        assert_eq!(doc.lock_task_mode, Some(2));
        assert_eq!(doc.max_recents, Some(5));
        assert_eq!(doc.auto_remove_from_recents, Some(true));
        assert_eq!(activity("pkg.Strings").document_launch_mode, Some(1));
        let alias = activity("pkg.Alias");
        assert_eq!(alias.max_recents, Some(9));
        assert_eq!(alias.no_history, None);
        match alias.kind {
            ComponentKind::ActivityAlias => {}
            other => panic!("unexpected kind {other:?}"),
        }
    }
}

/// F6: intent filters on `<activity-alias>` (RefApp's launcher entries) must be
/// parsed, reported, and used to resolve `launcher_activity`.
#[cfg(test)]
mod launcher_tests {
    use super::tests::*;
    use super::*;

    /// RefApp's real shape: three themed aliases target one `LauncherActivity`,
    /// only the light one is enabled, and no `<activity>` carries a launcher
    /// filter at all. The alias is the component a launcher Intent names.
    #[test]
    fn enabled_alias_is_the_launcher_and_filters_are_reported() {
        let dom = document(vec![
            component_node("activity", ".MainActivity", None, None, false),
            component_node("activity", ".LauncherActivity", None, None, false),
            component_node(
                "activity-alias",
                ".LauncherIconSystem",
                Some(".LauncherActivity"),
                Some(false),
                true,
            ),
            component_node(
                "activity-alias",
                ".LauncherIconLight",
                Some(".LauncherActivity"),
                Some(true),
                true,
            ),
            component_node(
                "activity-alias",
                ".LauncherIconDark",
                Some(".LauncherActivity"),
                Some(false),
                true,
            ),
        ]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        // Aliases live in the activity list, in declaration order (AOSP
        // `parseActivityAlias` adds them to `owner.activities`).
        assert_eq!(manifest.activities.len(), 5);
        let launcher = manifest.launcher_activity().expect("a launcher");
        assert_eq!(launcher.name, "pkg.LauncherIconLight");
        assert_eq!(launcher.kind, ComponentKind::ActivityAlias);
        assert_eq!(
            launcher.target_activity.as_deref(),
            Some("pkg.LauncherActivity")
        );
        // The filter that made it a launcher is reported, not dropped.
        assert_eq!(launcher.intent_filters.len(), 1);
        assert!(launcher.intent_filters[0].is_launcher());
        // The disabled aliases still carry their filters (an agent must be able
        // to see them), they just are not the entry.
        for alias in ["LauncherIconSystem", "LauncherIconDark"] {
            let component = manifest
                .activities
                .iter()
                .find(|c| c.name == format!("pkg.{alias}"))
                .expect("alias");
            assert_eq!(component.enabled, Some(false));
            assert!(component.intent_filters[0].is_launcher());
        }
        // The plain activities have no filter and are still declared.
        let main = manifest
            .activities
            .iter()
            .find(|c| c.name == "pkg.MainActivity")
            .expect("MainActivity");
        assert!(main.intent_filters.is_empty());
        assert_eq!(main.target_activity, None);
    }

    /// With no alias in play, a plain launcher `<activity>` still resolves.
    #[test]
    fn plain_launcher_activity_still_resolves() {
        let dom = document(vec![
            component_node("activity", ".OtherActivity", None, None, false),
            component_node("activity", ".MainActivity", None, None, true),
        ]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        let launcher = manifest.launcher_activity().expect("launcher");
        assert_eq!(launcher.name, "pkg.MainActivity");
        assert_eq!(launcher.kind, ComponentKind::Activity);
    }

    /// A disabled activity is not the entry; a disabled `<application>` makes
    /// every component ineligible.
    #[test]
    fn disabled_components_are_never_the_launcher() {
        let dom = document(vec![component_node(
            "activity",
            ".MainActivity",
            None,
            Some(false),
            true,
        )]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert!(manifest.launcher_activity().is_none());

        let dom = document(vec![
            component_node("activity", ".MainActivity", None, None, true),
            component_node(
                "activity-alias",
                ".Alias",
                Some(".MainActivity"),
                None,
                true,
            ),
        ]);
        let mut manifest = Manifest::parse(&dom).expect("manifest");
        // Enabled alias wins over the enabled activity (declaration order is
        // within a group, not across the alias/activity groups).
        assert_eq!(
            manifest.launcher_activity().map(|c| c.name.clone()),
            Some("pkg.Alias".to_string())
        );
        manifest.application.enabled = Some(false);
        assert!(
            manifest.launcher_activity().is_none(),
            "<application android:enabled=\"false\"> disables every component"
        );
    }

    #[test]
    fn intent_filter_data_keeps_suffix_and_advanced_path_patterns() {
        let data = node(
            "data",
            vec![
                attr("pathSuffix", TypedValue::String(".pdf".into())),
                attr(
                    "pathAdvancedPattern",
                    TypedValue::String("/item/[0-9]+".into()),
                ),
            ],
            Vec::new(),
        );
        let filter = parse_intent_filter(&node("intent-filter", Vec::new(), vec![data]), None);
        assert_eq!(filter.data[0].path_suffix.as_deref(), Some(".pdf"));
        assert_eq!(
            filter.data[0].path_advanced_pattern.as_deref(),
            Some("/item/[0-9]+")
        );
    }

    #[test]
    fn intent_filter_priority_is_parsed() {
        let filter = parse_intent_filter(
            &node(
                "intent-filter",
                vec![attr("priority", TypedValue::IntDec(100))],
                Vec::new(),
            ),
            None,
        );
        assert_eq!(filter.priority, 100);
        assert_eq!(IntentFilter::default().priority, 0);
    }

    #[test]
    fn provider_init_order_is_parsed() {
        let dom = document(vec![
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".First".into())),
                    attr("authorities", TypedValue::String("pkg.first".into())),
                    attr("initOrder", TypedValue::IntDec(100)),
                ],
                Vec::new(),
            ),
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".Default".into())),
                    attr("authorities", TypedValue::String("pkg.default".into())),
                ],
                Vec::new(),
            ),
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".Late".into())),
                    attr("authorities", TypedValue::String("pkg.late".into())),
                    attr("initOrder", TypedValue::IntDec(-10)),
                ],
                Vec::new(),
            ),
        ]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(manifest.providers.len(), 3);
        assert_eq!(manifest.providers[0].init_order, Some(100));
        assert_eq!(manifest.providers[1].init_order, None);
        assert_eq!(manifest.providers[2].init_order, Some(-10));
    }

    #[test]
    fn provider_init_order_references_resolve_against_resource_table() {
        use crate::arsc::{Config, ResourceEntry, ResourcePackage};

        let table = ResourceTable {
            global_strings: Vec::new(),
            packages: vec![ResourcePackage {
                id: 0x7f,
                name: "pkg".into(),
                type_names: vec!["integer".into()],
                key_names: Vec::new(),
                type_specs: Vec::new(),
                entries: vec![ResourceEntry {
                    id: 0x7f01_0001,
                    type_id: 1,
                    entry_id: 1,
                    type_name: "integer".into(),
                    key: "early_init_order".into(),
                    config: Config::default(),
                    value: ResValue::IntDec(500),
                }],
            }],
        };
        let dom = document(vec![
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".Literal".into())),
                    attr("authorities", TypedValue::String("pkg.literal".into())),
                    attr("initOrder", TypedValue::IntDec(100)),
                ],
                Vec::new(),
            ),
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".Referenced".into())),
                    attr("authorities", TypedValue::String("pkg.referenced".into())),
                    attr("initOrder", TypedValue::Reference(0x7f01_0001)),
                ],
                Vec::new(),
            ),
        ]);
        assert!(Manifest::has_provider_init_order_reference(&dom));
        assert!(!Manifest::has_meta_data_value_reference(&dom));

        // Without the table the reference cannot resolve: platform default.
        let unresolved = Manifest::parse(&dom).expect("manifest");
        assert_eq!(unresolved.providers[1].init_order, None);

        let manifest = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
        assert_eq!(manifest.providers[0].init_order, Some(100));
        assert_eq!(manifest.providers[1].init_order, Some(500));

        // Descending initOrder (PMS / launcher order) puts the resolved
        // `@integer/...` provider ahead of the lower literal one.
        let mut ordered: Vec<_> = manifest.providers.iter().collect();
        ordered.sort_by(|a, b| b.init_order.unwrap_or(0).cmp(&a.init_order.unwrap_or(0)));
        assert_eq!(ordered[0].name, "pkg.Referenced");
        assert_eq!(ordered[1].name, "pkg.Literal");
    }

    #[test]
    fn provider_authorities_references_resolve_against_resource_table() {
        use crate::arsc::{Config, ResourceEntry, ResourcePackage};

        let table = ResourceTable {
            global_strings: Vec::new(),
            packages: vec![ResourcePackage {
                id: 0x7f,
                name: "pkg".into(),
                type_names: vec!["string".into()],
                key_names: Vec::new(),
                type_specs: Vec::new(),
                entries: vec![ResourceEntry {
                    id: 0x7f03_0001,
                    type_id: 3,
                    entry_id: 1,
                    type_name: "string".into(),
                    key: "authorities".into(),
                    config: Config::default(),
                    value: ResValue::String("pkg.first;pkg.second".into()),
                }],
            }],
        };
        let dom = document(vec![
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".Referenced".into())),
                    attr("authorities", TypedValue::Reference(0x7f03_0001)),
                    attr("permission", TypedValue::Reference(0x7f03_0001)),
                ],
                Vec::new(),
            ),
        ]);
        assert!(Manifest::has_component_string_reference(&dom));
        let unresolved = Manifest::parse(&dom).expect("manifest");
        assert!(unresolved.providers[0].authorities.is_empty());
        let manifest = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
        assert_eq!(
            manifest.providers[0].authorities,
            vec!["pkg.first".to_string(), "pkg.second".to_string()]
        );
        assert_eq!(
            manifest.providers[0].permission.as_deref(),
            Some("pkg.first;pkg.second")
        );
    }

    #[test]
    fn resizeable_activity_bool_references_resolve_against_resource_table() {
        use crate::arsc::{Config, ResourceEntry, ResourcePackage};

        let bool_entry = |id: u32, entry_id: u16, key: &str, value: bool| ResourceEntry {
            id,
            type_id: 1,
            entry_id,
            type_name: "bool".into(),
            key: key.into(),
            config: Config::default(),
            value: ResValue::Boolean(value),
        };
        let table = ResourceTable {
            global_strings: Vec::new(),
            packages: vec![ResourcePackage {
                id: 0x7f,
                name: "pkg".into(),
                type_names: vec!["bool".into()],
                key_names: Vec::new(),
                type_specs: Vec::new(),
                entries: vec![
                    bool_entry(0x7f01_0001, 1, "app_resizeable", false),
                    bool_entry(0x7f01_0002, 2, "activity_resizeable", true),
                ],
            }],
        };
        let dom = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    vec![
                        attr("name", TypedValue::String(".App".into())),
                        attr("resizeableActivity", TypedValue::Reference(0x7f01_0001)),
                    ],
                    vec![
                        node(
                            "activity",
                            vec![
                                attr("name", TypedValue::String(".Referenced".into())),
                                attr("resizeableActivity", TypedValue::Reference(0x7f01_0002)),
                            ],
                            Vec::new(),
                        ),
                        node(
                            "activity",
                            vec![
                                attr("name", TypedValue::String(".LiteralFalse".into())),
                                attr("resizeableActivity", TypedValue::Boolean(false)),
                            ],
                            Vec::new(),
                        ),
                        node(
                            "activity",
                            vec![
                                attr("name", TypedValue::String(".LiteralTrue".into())),
                                attr("resizeableActivity", TypedValue::Boolean(true)),
                            ],
                            Vec::new(),
                        ),
                    ],
                )],
            ),
        };
        assert!(Manifest::has_boolean_reference(&dom));

        let unresolved = Manifest::parse(&dom).expect("manifest");
        assert_eq!(unresolved.application.resizeable_activity, None);
        assert_eq!(unresolved.activities[0].resizeable_activity, None);
        assert_eq!(unresolved.activities[1].resizeable_activity, Some(false));
        assert_eq!(unresolved.activities[2].resizeable_activity, Some(true));

        let manifest = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
        assert_eq!(manifest.application.resizeable_activity, Some(false));
        assert_eq!(manifest.activities[0].resizeable_activity, Some(true));
        assert_eq!(manifest.activities[1].resizeable_activity, Some(false));
        assert_eq!(manifest.activities[2].resizeable_activity, Some(true));
    }

    /// `@bool/...` ids of a table: 1 = false, 2 = true, 3 -> 4 -> 1 (chain),
    /// 5 -> 6 -> 5 (cycle), 7 = false with `true` in `values-v23` and `false` in
    /// `values-v35`, 8 = false with `true` in `values-v23-port`, 10 = false only in
    /// `values-v35`, 11 -> 10, 12 = false only in `values-v35-port`, 13 -> 1 in
    /// `values-v35` and -> 2 in `values-port`.
    fn bool_table() -> ResourceTable {
        use crate::arsc::{Config, ResourceEntry, ResourcePackage};

        let config = |sdk: u16, orientation: u8| {
            let mut raw = vec![0u8; 64];
            raw[0] = 64;
            raw[12] = orientation;
            raw[24..26].copy_from_slice(&sdk.to_le_bytes());
            Config {
                raw,
                ..Config::default()
            }
        };
        let entry = |entry_id: u16, config: Config, value: ResValue| ResourceEntry {
            id: 0x7f01_0000 | u32::from(entry_id),
            type_id: 1,
            entry_id,
            type_name: "bool".into(),
            key: format!("b{entry_id}"),
            config,
            value,
        };
        let plain = |entry_id, value| entry(entry_id, config(0, 0), value);
        ResourceTable {
            global_strings: Vec::new(),
            packages: vec![ResourcePackage {
                id: 0x7f,
                name: "pkg".into(),
                type_names: vec!["bool".into()],
                key_names: Vec::new(),
                type_specs: Vec::new(),
                entries: vec![
                    plain(1, ResValue::Boolean(false)),
                    plain(2, ResValue::Boolean(true)),
                    plain(3, ResValue::Reference(0x7f01_0004)),
                    plain(4, ResValue::Reference(0x7f01_0001)),
                    plain(5, ResValue::Reference(0x7f01_0006)),
                    plain(6, ResValue::Reference(0x7f01_0005)),
                    plain(7, ResValue::Boolean(false)),
                    entry(7, config(23, 0), ResValue::Boolean(true)),
                    entry(7, config(35, 0), ResValue::Boolean(false)),
                    plain(8, ResValue::Boolean(false)),
                    entry(8, config(23, 1), ResValue::Boolean(true)),
                    entry(10, config(35, 0), ResValue::Boolean(false)),
                    plain(11, ResValue::Reference(0x7f01_000a)),
                    entry(12, config(35, 1), ResValue::Boolean(false)),
                    entry(13, config(35, 0), ResValue::Reference(0x7f01_0001)),
                    entry(13, config(0, 1), ResValue::Reference(0x7f01_0002)),
                ],
            }],
        }
    }

    #[test]
    fn bool_resources_follow_chains_and_platform_version() {
        let table = bool_table();
        for (id, expected) in [
            (1, Some(false)),
            (2, Some(true)),
            (3, Some(false)),
            (5, None),
            (7, Some(true)),
            (8, Some(false)),
            (9, None),
            (10, None),
            (11, None),
            (12, None),
            (13, Some(true)),
        ] {
            assert_eq!(table.resolve_bool(0x7f01_0000 | id), expected, "bool {id}");
        }
    }

    #[test]
    fn boolean_attribute_references_resolve_against_resource_table() {
        let reference = |id: u32| TypedValue::Reference(0x7f01_0000 | id);
        let launcher = || {
            node(
                "intent-filter",
                Vec::new(),
                vec![
                    node(
                        "action",
                        vec![attr("name", TypedValue::String("android.intent.action.MAIN".into()))],
                        Vec::new(),
                    ),
                    node(
                        "category",
                        vec![attr(
                            "name",
                            TypedValue::String("android.intent.category.LAUNCHER".into()),
                        )],
                        Vec::new(),
                    ),
                ],
            )
        };
        let dom = |alias_enabled: u32| {
            document(vec![
                node(
                    "activity",
                    vec![attr("name", TypedValue::String(".Real".into()))],
                    vec![launcher()],
                ),
                node(
                    "activity-alias",
                    vec![
                        attr("name", TypedValue::String(".Alias".into())),
                        attr("targetActivity", TypedValue::String(".Real".into())),
                        attr("enabled", reference(alias_enabled)),
                        attr("exported", reference(1)),
                    ],
                    vec![launcher()],
                ),
                node(
                    "provider",
                    vec![
                        attr("name", TypedValue::String(".Files".into())),
                        attr("exported", reference(1)),
                        attr("grantUriPermissions", reference(2)),
                    ],
                    Vec::new(),
                ),
            ])
        };
        let table = bool_table();
        // (alias enabled, resolved value, launcher). A cycle and a `values-v35`
        // only entry do not resolve, so the platform default (enabled) applies.
        for (id, enabled, launcher) in [
            (1, Some(false), "pkg.Real"),
            (2, Some(true), "pkg.Alias"),
            (3, Some(false), "pkg.Real"),
            (5, None, "pkg.Alias"),
            (10, None, "pkg.Alias"),
            (11, None, "pkg.Alias"),
        ] {
            let dom = dom(id);
            assert!(Manifest::has_boolean_reference(&dom));
            let manifest = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
            assert_eq!(manifest.activities[1].enabled, enabled, "bool {id}");
            assert_eq!(manifest.activities[1].exported, Some(false));
            assert_eq!(manifest.providers[0].exported, Some(false));
            assert_eq!(manifest.providers[0].grant_uri_permissions, Some(true));
            assert_eq!(manifest.launcher_activity().expect("launcher").name, launcher);
        }
        let unresolved = Manifest::parse(&dom(1)).expect("manifest");
        assert_eq!(unresolved.activities[1].enabled, None);
        assert_eq!(unresolved.providers[0].grant_uri_permissions, None);
    }

    #[test]
    fn application_enabled_reference_disables_the_launcher() {
        let table = bool_table();
        let mut dom = document(vec![node(
            "activity",
            vec![attr("name", TypedValue::String(".Real".into()))],
            Vec::new(),
        )]);
        dom.root.children[0]
            .attributes
            .push(attr("enabled", TypedValue::Reference(0x7f01_0001)));
        assert!(Manifest::has_boolean_reference(&dom));
        let manifest = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
        assert_eq!(manifest.application.enabled, Some(false));
    }

    #[test]
    fn meta_data_value_references_resolve_against_resource_table() {
        use crate::arsc::{Config, ResourceEntry, ResourcePackage};

        let meta = |name: &str, attribute: XmlAttribute| {
            node(
                "meta-data",
                vec![
                    attr("name", TypedValue::String(name.to_string())),
                    attribute,
                ],
                Vec::new(),
            )
        };

        let table = ResourceTable {
            global_strings: Vec::new(),
            packages: vec![ResourcePackage {
                id: 0x7f,
                name: "pkg".into(),
                type_names: vec![
                    "integer".into(),
                    "string".into(),
                    "bool".into(),
                    "dimen".into(),
                ],
                key_names: Vec::new(),
                type_specs: Vec::new(),
                entries: vec![
                    ResourceEntry {
                        id: 0x7f01_0001,
                        type_id: 1,
                        entry_id: 1,
                        type_name: "integer".into(),
                        key: "google_play_services_version".into(),
                        config: Config::default(),
                        value: ResValue::IntDec(12_451_000),
                    },
                    ResourceEntry {
                        id: 0x7f02_0001,
                        type_id: 2,
                        entry_id: 1,
                        type_name: "string".into(),
                        key: "api_endpoint".into(),
                        config: Config::default(),
                        value: ResValue::String("https://example.invalid".into()),
                    },
                    ResourceEntry {
                        id: 0x7f03_0001,
                        type_id: 3,
                        entry_id: 1,
                        type_name: "bool".into(),
                        key: "feature_enabled".into(),
                        config: Config::default(),
                        value: ResValue::Boolean(true),
                    },
                    ResourceEntry {
                        id: 0x7f04_0001,
                        type_id: 4,
                        entry_id: 1,
                        type_name: "dimen".into(),
                        key: "scale".into(),
                        config: Config::default(),
                        value: ResValue::Float(1.5),
                    },
                    ResourceEntry {
                        id: 0x7f01_0002,
                        type_id: 1,
                        entry_id: 2,
                        type_name: "integer".into(),
                        key: "version_alias".into(),
                        config: Config::default(),
                        value: ResValue::Reference(0x7f01_0001),
                    },
                ],
            }],
        };

        let dom = document(vec![
            meta(
                "com.google.android.gms.version",
                attr("value", TypedValue::Reference(0x7f01_0001)),
            ),
            meta(
                "api.endpoint",
                attr("value", TypedValue::Reference(0x7f02_0001)),
            ),
            meta(
                "feature.enabled",
                attr("value", TypedValue::Reference(0x7f03_0001)),
            ),
            meta(
                "scale.factor",
                attr("value", TypedValue::Reference(0x7f04_0001)),
            ),
            meta(
                "version.alias",
                attr("value", TypedValue::Reference(0x7f01_0002)),
            ),
            meta(
                "xml.config",
                attr("resource", TypedValue::Reference(0x7f09_0001)),
            ),
            node(
                "provider",
                vec![
                    attr("name", TypedValue::String(".InitProvider".into())),
                    attr("authorities", TypedValue::String("pkg.init".into())),
                ],
                vec![meta(
                    "provider.version",
                    attr("value", TypedValue::Reference(0x7f01_0001)),
                )],
            ),
        ]);

        assert!(Manifest::has_meta_data_value_reference(&dom));

        // Without resources, value references are skipped while android:resource stays.
        let without_res = Manifest::parse(&dom).expect("manifest without res");
        assert_eq!(
            without_res.application.meta_data,
            vec![MetaDataEntry {
                name: "xml.config".into(),
                value: MetaDataValue::Reference(0x7f09_0001),
            }]
        );

        // With resources, value references resolve to typed values while android:resource stays a Reference.
        let with_res = Manifest::parse_with_resources(&dom, Some(&table)).expect("manifest");
        assert_eq!(
            with_res.application.meta_data,
            vec![
                MetaDataEntry {
                    name: "com.google.android.gms.version".into(),
                    value: MetaDataValue::Int(12_451_000),
                },
                MetaDataEntry {
                    name: "api.endpoint".into(),
                    value: MetaDataValue::String("https://example.invalid".into()),
                },
                MetaDataEntry {
                    name: "feature.enabled".into(),
                    value: MetaDataValue::Boolean(true),
                },
                MetaDataEntry {
                    name: "scale.factor".into(),
                    value: MetaDataValue::Float(1.5),
                },
                MetaDataEntry {
                    name: "version.alias".into(),
                    value: MetaDataValue::Int(12_451_000),
                },
                MetaDataEntry {
                    name: "xml.config".into(),
                    value: MetaDataValue::Reference(0x7f09_0001),
                },
            ]
        );
        assert_eq!(
            with_res.providers[0].meta_data,
            vec![MetaDataEntry {
                name: "provider.version".into(),
                value: MetaDataValue::Int(12_451_000),
            }]
        );
    }

    #[test]
    fn application_permission_is_inherited_and_empty_component_permission_clears_it() {
        let dom = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![
                    node(
                        "application",
                        vec![attr(
                            "permission",
                            TypedValue::String("pkg.permission.APP".into()),
                        )],
                        vec![
                            node(
                                "receiver",
                                vec![attr("name", TypedValue::String(".Inherited".into()))],
                                Vec::new(),
                            ),
                            node(
                                "receiver",
                                vec![
                                    attr("name", TypedValue::String(".Own".into())),
                                    attr(
                                        "permission",
                                        TypedValue::String("pkg.permission.OWN".into()),
                                    ),
                                ],
                                Vec::new(),
                            ),
                            node(
                                "receiver",
                                vec![
                                    attr("name", TypedValue::String(".Cleared".into())),
                                    attr("permission", TypedValue::String(String::new())),
                                ],
                                Vec::new(),
                            ),
                        ],
                    ),
                ],
            ),
        };
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(
            manifest.application.permission.as_deref(),
            Some("pkg.permission.APP")
        );
        assert_eq!(manifest.receivers[0].permission.as_deref(), Some("pkg.permission.APP"));
        assert_eq!(manifest.receivers[1].permission.as_deref(), Some("pkg.permission.OWN"));
        assert_eq!(manifest.receivers[2].permission, None);

        let blank = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    vec![attr("permission", TypedValue::String(String::new()))],
                    vec![node(
                        "receiver",
                        vec![attr("name", TypedValue::String(".Plain".into()))],
                        Vec::new(),
                    )],
                )],
            ),
        };
        let blank = Manifest::parse(&blank).expect("manifest");
        assert_eq!(blank.application.permission, None);
        assert_eq!(blank.receivers[0].permission, None);
    }

    #[test]
    fn window_soft_input_mode_is_parsed_from_the_manifest_int() {
        let dom = document(vec![
            node(
                "activity",
                vec![
                    attr("name", TypedValue::String(".Resize".into())),
                    attr("windowSoftInputMode", TypedValue::IntDec(0x12)),
                ],
                Vec::new(),
            ),
            node(
                "activity",
                vec![attr("name", TypedValue::String(".Plain".into()))],
                Vec::new(),
            ),
        ]);
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(manifest.activities[0].soft_input_mode, Some(0x12));
        assert_eq!(manifest.activities[1].soft_input_mode, None);
    }

    #[test]
    fn protected_broadcast_children_are_parsed_from_manifest_root() {
        let dom = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("framework".into()))],
                vec![
                    node(
                        "protected-broadcast",
                        vec![attr(
                            "name",
                            TypedValue::String("android.intent.action.BOOT_COMPLETED".into()),
                        )],
                        Vec::new(),
                    ),
                    node(
                        "protected-broadcast",
                        vec![attr(
                            "name",
                            TypedValue::String("android.intent.action.SCREEN_ON".into()),
                        )],
                        Vec::new(),
                    ),
                    node("application", Vec::new(), Vec::new()),
                ],
            ),
        };
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(
            manifest.protected_broadcasts,
            vec![
                "android.intent.action.BOOT_COMPLETED".to_string(),
                "android.intent.action.SCREEN_ON".to_string(),
            ]
        );
    }

    #[test]
    fn multi_arch_uses_the_application_info_bit_31() {
        assert_eq!(FLAG_MULTIARCH, 1 << 31);
        let dom = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr("package", TypedValue::String("pkg".into()))],
                vec![node(
                    "application",
                    vec![attr("multiArch", TypedValue::IntDec(1))],
                    Vec::new(),
                )],
            ),
        };
        let manifest = Manifest::parse(&dom).expect("manifest");
        assert_eq!(manifest.application.multi_arch, Some(true));
        assert_ne!(manifest.application_flags() & FLAG_MULTIARCH, 0);
    }

    #[test]
    fn manifest_names_follow_android_validate_name_rules() {
        for good in ["com.example.app", "com.example.app_2", "android"] {
            assert!(validate_package_name(good).is_ok(), "{good}");
        }
        let long = "a".repeat(224);
        for bad in [
            "",
            ".",
            "..",
            "nodot",
            "1com.example",
            "com.example-app",
            "/home/x",
            "../../../x",
            "com.example/a",
            "com.example\0x",
            long.as_str(),
        ] {
            assert!(validate_package_name(bad).is_err(), "{bad:?}");
        }
        for good in ["", "feat", "config.arm64_v8a", "config.x86_64"] {
            assert!(validate_split_name(good).is_ok(), "{good}");
        }
        for bad in ["../x", "a/b", "1feat", "feat-name", "feat x", "feat:1"] {
            assert!(validate_split_name(bad).is_err(), "{bad:?}");
        }
    }
}

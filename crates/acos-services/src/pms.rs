//! Mini `PackageManagerService` built from the fixture APK.
//!
//! The typed values come from `acos-apk`'s manifest parser plus the ACOS VFS
//! layout (`uid=10192` is MEASURED in `display.txt` as `A=10192`). The parcelable
//! field order comes from [`crate::parcelable`] (scanned from the framework
//! `writeToParcel`), never from memory.
//!
//! Owned methods (measured): `getApplicationInfo`, `getPackageInfo`,
//! `hasSystemFeature`, `getPackagesForUid`, `notifyDexLoad`, plus
//! `checkPermission`/`getPackageUid`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_apk::manifest::DeclaredPermission;
use acos_parcel::Parcel;
use sha2::{Digest, Sha256};

/// The parsed `<meta-data>` model, re-exported so a crate that only depends on
/// `acos-services` (the ART launcher building the guest's `ProviderInfo`s) can
/// name the entries without a second manifest parser.
pub use acos_apk::manifest::{MetaDataEntry, MetaDataValue};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceObject};
use crate::parcelable;
use crate::shared_libraries::{SharedLibraryInfo, SystemLibraries};
use crate::value::{Bundle, Parcelable, Value};

/// `PackageManager.GET_META_DATA` (API 34 `PackageManager.java`): the caller is
/// asking for the `PackageItemInfo.metaData` `Bundle`.
///
/// `PackageParser` keeps the parsed `<meta-data>` off the installed
/// `ApplicationInfo` (`Package.mAppMetaData`) and off the installed component
/// infos (`Component.metaData`); `generateApplicationInfo`/
/// `generateActivityInfo`/`generateServiceInfo`/`generateProviderInfo` copy it
/// into the reply only when this flag is set (`PackageParser.copyNeeded`).
/// `PackageManager.GET_ACTIVITIES`: include `PackageInfo.activities`.
pub const GET_ACTIVITIES: i64 = 0x0000_0001;
pub const GET_RECEIVERS: i64 = 0x0000_0002;
pub const GET_SERVICES: i64 = 0x0000_0004;
pub const GET_PROVIDERS: i64 = 0x0000_0008;
pub const GET_META_DATA: i64 = 0x0000_0080;
pub const GET_RESOLVED_FILTER: i64 = 0x0000_0040;
pub const MATCH_DISABLED_COMPONENTS: i64 = 0x0000_0200;
/// `ApplicationInfo.FLAG_STOPPED`: the package is in the stopped state.
pub const FLAG_STOPPED: i32 = 1 << 21;

/// The typed PMS description most recently produced by the service.
///
/// `acos-services` cannot see the VM, so the runtime-side materialiser needs a
/// way to obtain the *typed* values (not the prefix wire form) when it builds a
/// real `ApplicationInfo`/`PackageInfo` through the Java bridge. The dispatcher
/// is synchronous and single threaded, so the service stashes the description
/// it just served and `acos-runtime::pms_java` reads it back immediately.
#[derive(Debug, Clone, PartialEq)]
pub struct PmsDescription {
    /// The installed application.
    pub app: AppInfo,
    /// The package record (activities, version, ...).
    pub package: PackageInfo,
}

thread_local! {
    static LAST_DESCRIPTION: RefCell<Option<PmsDescription>> = const { RefCell::new(None) };
    static LAST_ACTIVITY: RefCell<Option<(AppInfo, ActivityInfo)>> = const { RefCell::new(None) };
    static LAST_PROVIDER: RefCell<Option<(AppInfo, ProviderInfo)>> = const { RefCell::new(None) };
    static LAST_PROVIDER_LIST: RefCell<Vec<(AppInfo, ProviderInfo)>> = const { RefCell::new(Vec::new()) };
    static LAST_INTENT_ACTIVITIES: RefCell<Vec<ResolvedActivity>> = const { RefCell::new(Vec::new()) };
}

/// One activity a `queryIntentActivities`/`resolveIntent` call matched, with
/// the package it belongs to.
///
/// A session installs more than one package, so the materialiser cannot use
/// "the" installed application: each match carries its own `AppInfo` (uid,
/// `sourceDir`) and the declared filters the `ResolveInfo.filter` is built
/// from.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedActivity {
    /// The application record of the package that declares the activity.
    pub app: AppInfo,
    /// The activity record.
    pub activity: ActivityInfo,
    /// The declared component (`ams::DeclaredComponent`): the intent filters.
    pub declared: crate::ams::DeclaredComponent,
}

/// Record the provider a `resolveContentProvider` call resolved (or `None`).
pub fn cache_provider_info(provider: Option<(AppInfo, ProviderInfo)>) {
    LAST_PROVIDER.with(|slot| *slot.borrow_mut() = provider);
}

/// The provider recorded by the last `resolveContentProvider` call, with its
/// owning package's application record.
#[must_use]
pub fn cached_provider_info() -> Option<(AppInfo, ProviderInfo)> {
    LAST_PROVIDER.with(|slot| slot.borrow().clone())
}

/// Record the providers a `queryContentProviders` call returned.
pub fn cache_provider_list(providers: Vec<(AppInfo, ProviderInfo)>) {
    LAST_PROVIDER_LIST.with(|slot| *slot.borrow_mut() = providers);
}

/// The providers recorded by the last `queryContentProviders` call.
#[must_use]
pub fn cached_provider_list() -> Vec<(AppInfo, ProviderInfo)> {
    LAST_PROVIDER_LIST.with(|slot| slot.borrow().clone())
}

/// Record the activities the last `queryIntentActivities`/`resolveIntent`
/// call matched.
pub fn cache_intent_activities(activities: Vec<ResolvedActivity>) {
    LAST_INTENT_ACTIVITIES.with(|slot| *slot.borrow_mut() = activities);
}

/// The activities recorded by the last intent query.
#[must_use]
pub fn cached_intent_activities() -> Vec<ResolvedActivity> {
    LAST_INTENT_ACTIVITIES.with(|slot| slot.borrow().clone())
}

/// Record the description a handler just served.
pub fn cache_description(desc: PmsDescription) {
    LAST_DESCRIPTION.with(|slot| *slot.borrow_mut() = Some(desc));
}

/// The description recorded by the last PMS handler call, if any.
#[must_use]
pub fn cached_description() -> Option<PmsDescription> {
    LAST_DESCRIPTION.with(|slot| slot.borrow().clone())
}

/// Record the activity a `getActivityInfo` call resolved (or `None`), with the
/// application record of the package that declares it.
pub fn cache_activity_info(activity: Option<(AppInfo, ActivityInfo)>) {
    LAST_ACTIVITY.with(|slot| *slot.borrow_mut() = activity);
}

/// The activity recorded by the last `getActivityInfo` call.
#[must_use]
pub fn cached_activity_info() -> Option<(AppInfo, ActivityInfo)> {
    LAST_ACTIVITY.with(|slot| slot.borrow().clone())
}

/// ACOS fixture uid (MEASURED `display.txt`: `A=10192`).
///
/// It is the uid the package manager allocates to the **first** package of a
/// session (AOSP allocates 10000+ per installed package); a second package gets
/// the next free uid, so a multi-process session has one uid per app.
pub const FIXTURE_UID: i32 = 10192;
/// `Process.FIRST_APPLICATION_UID`: the first uid the package manager allocates.
pub const FIRST_APPLICATION_UID: u32 = 10_000;
/// `Process.LAST_APPLICATION_UID`: the last application uid (`Process`'s range).
pub const LAST_APPLICATION_UID: u32 = 19_999;
/// User id used in the `/data/user/<id>/` path.
pub const FIXTURE_USER: i32 = 0;

/// Whether `uid` is an **application** uid, i.e. a uid the package manager
/// allocates for an installed package (`Process.isApplicationUid`).
///
/// The guest must carry one of these: uid 1000 is `SYSTEM_UID` (the host caller,
/// and the uid the framework takes privileged branches on).
#[must_use]
pub fn is_application_uid(uid: u32) -> bool {
    (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&uid)
}

fn pms_bad_request(method: &str, detail: impl Into<String>) -> ServiceError {
    ServiceError::BadRequest {
        interface: "android.content.pm.IPackageManager".into(),
        method: method.into(),
        detail: detail.into(),
    }
}

/// Typed `ApplicationInfo` values ACOS serves.
#[derive(Debug, Clone, PartialEq)]
pub struct AppInfo {
    /// Package name.
    pub package_name: String,
    /// `PackageItemInfo.name` (empty for the application).
    pub name: String,
    /// Application class name, when declared.
    pub class_name: String,
    /// `sourceDir` (the APK path).
    pub source_dir: String,
    /// `publicSourceDir`.
    pub public_source_dir: String,
    /// `dataDir`.
    pub data_dir: String,
    /// `deviceProtectedDataDir` (`/data/user_de/<user>/<pkg>`).
    pub device_protected_data_dir: String,
    /// `credentialProtectedDataDir` (`/data/user/<user>/<pkg>`).
    pub credential_protected_data_dir: String,
    /// `nativeLibraryDir`.
    pub native_library_dir: String,
    /// `ApplicationInfo.secondaryNativeLibraryDir`.
    pub secondary_native_library_dir: Option<String>,
    /// `ApplicationInfo.nativeLibraryRootDir`.
    pub native_library_root_dir: Option<String>,
    /// `ApplicationInfo.nativeLibraryRootRequiresIsa`.
    pub native_library_root_requires_isa: bool,
    /// uid.
    pub uid: i32,
    /// flags.
    pub flags: i32,
    /// private flags.
    pub private_flags: i32,
    /// targetSdkVersion.
    pub target_sdk: i32,
    /// minSdkVersion.
    pub min_sdk: i32,
    /// processName.
    pub process_name: String,
    /// theme resource id.
    pub theme: i32,
    /// label resource id.
    pub label_res: i32,
    /// literal `PackageItemInfo.nonLocalizedLabel`, when the manifest gave text
    /// rather than a `@string/` resource id.
    pub non_localized_label: Option<String>,
    /// `PackageItemInfo.icon` resource id.
    pub icon: i32,
    /// `ApplicationInfo.resourceDirs`.
    pub resource_dirs: Vec<String>,
    /// `ApplicationInfo.splitNames`.
    pub split_names: Vec<String>,
    /// `ApplicationInfo.splitSourceDirs`.
    pub split_source_dirs: Vec<String>,
    /// `ApplicationInfo.splitPublicSourceDirs`.
    pub split_public_source_dirs: Vec<String>,
    /// `ApplicationInfo.splitDependencies` (`SparseArray<int[]>`).
    pub split_dependencies: Option<Vec<(i32, Vec<i32>)>>,
    /// `ApplicationInfo.splitClassLoaderNames`.
    pub split_class_loader_names: Option<Vec<Option<String>>>,
    /// `ApplicationInfo.primaryCpuAbi`.
    pub primary_cpu_abi: Option<String>,
    /// `ApplicationInfo.secondaryCpuAbi`.
    pub secondary_cpu_abi: Option<String>,
    /// `ApplicationInfo.sharedLibraryFiles`.
    pub shared_library_files: Vec<String>,
    /// `ApplicationInfo.sharedLibraryInfos`.
    pub shared_library_infos: Vec<SharedLibraryInfo>,
    /// `targetSandboxVersion`.
    pub target_sandbox_version: i32,
    /// `networkSecurityConfigRes`.
    pub network_security_config_res: i32,
    /// `<application>` `<meta-data>`, exactly as `PackageParser.parseMetaData`
    /// parsed it (`Package.mAppMetaData`). Sent in the `metaData` Bundle only
    /// when the caller passes [`GET_META_DATA`].
    pub meta_data: Vec<MetaDataEntry>,
}

impl AppInfo {
    /// Build from a manifest + VFS layout.
    #[must_use]
    pub fn from_manifest(
        manifest: &acos_apk::manifest::Manifest,
        apk_path: &Path,
        uid: i32,
    ) -> Self {
        let package = manifest.package.clone();
        let source_dir = apk_path.to_string_lossy().into_owned();
        // `nativeLibraryDir` must be a *guest* path: Android framework code
        // (`SoLoader`'s `ApplicationSoSource`/`DirectorySoSource`) resolves and
        // canonicalizes it through `java.io.File`, i.e. through the sandbox
        // VFS. `NativeBridge::prepare` extracts the APK's `lib/<abi>/*.so` into
        // exactly `<dataDir>/lib/<abi>` inside that VFS, so point there. (A
        // host build path can never be canonicalized by the confined guest and
        // made the first `SoLoader.loadLibrary` fail with an `ENOENT`.)
        let native_library_dir = format!(
            "/data/user/{FIXTURE_USER}/{package}/lib/{}",
            acos_apk::HOST_ABI
        );
        let process_name = manifest
            .application
            .process
            .clone()
            .unwrap_or_else(|| package.clone());
        let class_name = manifest.application.name.clone().unwrap_or_default();
        let theme = manifest.application.theme.unwrap_or(0) as i32;
        let app_label = LabelSpec::from_parts(
            manifest.application.label.as_ref(),
            manifest.application.label_ref,
        );
        let label_res = app_label.res;
        let non_localized_label = app_label.literal;
        let target_sdk = manifest.target_sdk.unwrap_or(34) as i32;
        // W36 (W31 R1): the flag derivation lives in `acos-apk`, transcribed
        // from the image's `PackageParser.parseBaseApplication`
        // (android-14.0.0_r75): hasCode/extractNativeLibs/allowBackup/
        // supportsRtl/usesCleartextTraffic (targetSdk default)/largeHeap/
        // debuggable/vmSafeMode/isGame/testOnly, plus hardwareAccelerated
        // (targetSdk >= 14). Before this the default path received four
        // hand-computed bits (`0x10800004`: no debuggable, no backup, no RTL,
        // and — the measured wall — no cleartext), so a manifest-correct app
        // behaved differently from its own declaration.
        let flags = manifest.application_flags_installed();
        Self {
            package_name: package.clone(),
            name: String::new(),
            class_name,
            public_source_dir: source_dir.clone(),
            source_dir,
            data_dir: format!("/data/user/{FIXTURE_USER}/{package}"),
            device_protected_data_dir: format!("/data/user_de/{FIXTURE_USER}/{package}"),
            credential_protected_data_dir: format!("/data/user/{FIXTURE_USER}/{package}"),
            native_library_dir,
            secondary_native_library_dir: None,
            native_library_root_dir: None,
            native_library_root_requires_isa: false,
            uid,
            flags,
            private_flags: {
                let mut pf = 0;
                if manifest.application.request_legacy_external_storage == Some(true) {
                    pf |= PRIVATE_FLAG_REQUEST_LEGACY_EXTERNAL_STORAGE;
                }
                if manifest.isolated_splits {
                    pf |= acos_apk::manifest::PRIVATE_FLAG_ISOLATED_SPLIT_LOADING;
                }
                pf
            },
            target_sdk,
            min_sdk: manifest.min_sdk.unwrap_or(26) as i32,
            process_name,
            theme,
            label_res,
            non_localized_label,
            icon: 0,
            resource_dirs: Vec::new(),
            split_names: Vec::new(),
            split_source_dirs: Vec::new(),
            split_public_source_dirs: Vec::new(),
            split_dependencies: None,
            split_class_loader_names: None,
            primary_cpu_abi: None,
            secondary_cpu_abi: None,
            shared_library_files: Vec::new(),
            shared_library_infos: Vec::new(),
            target_sandbox_version: 2,
            network_security_config_res: manifest.application.network_security_config_res.unwrap_or(0) as i32,
            meta_data: manifest.application.meta_data.clone(),
        }
    }

    /// The fallback fixture (used when the APK is not built).
    #[must_use]
    pub fn hello_views_fallback(apk: &Path) -> Self {
        let source = apk.to_string_lossy().into_owned();
        Self {
            package_name: "dev.acos.fixtures.helloviews".into(),
            name: String::new(),
            class_name: "dev.acos.fixtures.helloviews.MainActivity".into(),
            public_source_dir: source.clone(),
            source_dir: source,
            data_dir: "/data/user/0/dev.acos.fixtures.helloviews".into(),
            device_protected_data_dir: "/data/user_de/0/dev.acos.fixtures.helloviews".into(),
            credential_protected_data_dir: "/data/user/0/dev.acos.fixtures.helloviews".into(),
            native_library_dir: "/data/app/lib/x86_64".into(),
            secondary_native_library_dir: None,
            native_library_root_dir: None,
            native_library_root_requires_isa: false,
            uid: FIXTURE_UID,
            flags: 0,
            private_flags: 0,
            target_sdk: 34,
            min_sdk: 26,
            process_name: "dev.acos.fixtures.helloviews".into(),
            theme: 0,
            label_res: 0,
            non_localized_label: None,
            icon: 0,
            resource_dirs: Vec::new(),
            split_names: Vec::new(),
            split_source_dirs: Vec::new(),
            split_public_source_dirs: Vec::new(),
            split_dependencies: None,
            split_class_loader_names: None,
            primary_cpu_abi: None,
            secondary_cpu_abi: None,
            shared_library_files: Vec::new(),
            shared_library_infos: Vec::new(),
            target_sandbox_version: 2,
            network_security_config_res: 0,
            meta_data: Vec::new(),
        }
    }

    /// Minimal `ApplicationInfo` for an installed package named by a manifest.
    ///
    /// Used when a provider holder only has the manifest record (a pending
    /// cross-process provider before the owning process publishes).
    #[must_use]
    pub fn for_package(package: &str, uid: i32, process_name: &str) -> Self {
        let source = format!("/data/app/{package}.apk");
        Self {
            package_name: package.to_string(),
            name: String::new(),
            class_name: String::new(),
            public_source_dir: source.clone(),
            source_dir: source,
            data_dir: format!("/data/user/0/{package}"),
            device_protected_data_dir: format!("/data/user_de/0/{package}"),
            credential_protected_data_dir: format!("/data/user/0/{package}"),
            native_library_dir: "/data/app/lib/x86_64".into(),
            secondary_native_library_dir: None,
            native_library_root_dir: None,
            native_library_root_requires_isa: false,
            uid,
            flags: 0,
            private_flags: 0,
            target_sdk: 34,
            min_sdk: 26,
            process_name: process_name.to_string(),
            theme: 0,
            label_res: 0,
            non_localized_label: None,
            icon: 0,
            resource_dirs: Vec::new(),
            split_names: Vec::new(),
            split_source_dirs: Vec::new(),
            split_public_source_dirs: Vec::new(),
            split_dependencies: None,
            split_class_loader_names: None,
            primary_cpu_abi: None,
            secondary_cpu_abi: None,
            shared_library_files: Vec::new(),
            shared_library_infos: Vec::new(),
            target_sandbox_version: 2,
            network_security_config_res: 0,
            meta_data: Vec::new(),
        }
    }

    /// Encode in the full `ApplicationInfo.writeToParcel` order (78 fields).
    ///
    /// `metaData` is present only when `flags` contains [`GET_META_DATA`], which
    /// is what `PackageParser.generateApplicationInfo` does.
    #[must_use]
    pub fn to_parcelable_with_flags(&self, flags: i64) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.ApplicationInfo",
            vec![
                Value::Int(0), // maybeWriteSquashed marker: not squashed
                // `PackageItemInfo.writeToParcel` (the image's shape):
                //   name, packageName, **labelRes**, label, icon, **logo**,
                //   metaData, banner, showUser.
                // The label resource comes *before* the inline label, and the
                // logo slot follows the icon; writing them in the other order
                // put `labelRes` into `logo` on the guest (MPROC7: proc-b's
                // window asked Drawable(R.string.app_name) because
                // `ComponentInfo.getLogoResource()` read `applicationInfo.logo`).
                Value::Str8(Some(self.name.clone())),
                Value::Str8(Some(self.package_name.clone())),
                Value::Int(self.label_res),              // labelRes
                Value::Str(self.non_localized_label.clone()), // label (TextUtils.writeToParcel)
                Value::Int(self.icon),                   // icon
                Value::Int(0),                           // logo
                meta_data_value(&self.meta_data, flags), // metaData
                Value::Int(0),                           // banner
                Value::Int(0),                           // showUser
                Value::Str8(None),                       // taskAffinity
                Value::Str8(None),                       // permission
                Value::Str8(Some(self.process_name.clone())),
                Value::Str8(opt(self.class_name.is_empty(), self.class_name.clone())),
                Value::Int(self.theme),
                Value::Int(self.flags),
                Value::Int(self.private_flags),
                Value::Int(0), // privateFlagsExt
                Value::Int(0), // requiresSmallestWidthDp
                Value::Int(0), // compatibleWidthLimitDp
                Value::Int(0), // largestWidthLimitDp
                Value::Cond {
                    present: true,
                    values: vec![
                        Value::Long(0x4121_7664_9172_527a),
                        Value::Long(-5488_2192_4914_8527_255),
                    ],
                }, // storageUuid
                Value::Str8(Some(self.source_dir.clone())), // scanSourceDir
                Value::Str8(Some(self.public_source_dir.clone())), // scanPublicSourceDir
                Value::Str8(Some(self.source_dir.clone())),
                Value::Str8(Some(self.public_source_dir.clone())),
                Value::StringArray(strings(&self.split_names)),
                Value::StringArray(strings(&self.split_source_dirs)),
                Value::StringArray(strings(&self.split_public_source_dirs)),
                match &self.split_dependencies {
                    Some(deps) => Value::SparseIntArray(Some(deps.clone())),
                    None => Value::Skipped,
                },
                Value::Str8(Some(self.native_library_dir.clone())),
                Value::Str8(self.secondary_native_library_dir.clone()),
                Value::Str8(self.native_library_root_dir.clone()),
                Value::Int(i32::from(self.native_library_root_requires_isa)),
                Value::Str8(self.primary_cpu_abi.clone()),
                Value::Str8(self.secondary_cpu_abi.clone()),
                Value::StringArray(strings(&self.resource_dirs)),
                Value::StringArray(None), // overlayPaths
                Value::Str8(None),        // seInfo
                Value::Str8(None),        // seInfoUser
                Value::StringArray(strings(&self.shared_library_files)),
                Value::List(if self.shared_library_infos.is_empty() {
                    None
                } else {
                    Some(
                        self.shared_library_infos
                            .iter()
                            .map(|info| Value::Parcelable(info.to_parcelable()))
                            .collect(),
                    )
                }), // sharedLibraryInfos (TypedList)
                Value::Str8(Some(self.data_dir.clone())),
                Value::Str8(Some(self.device_protected_data_dir.clone())),
                Value::Str8(Some(self.credential_protected_data_dir.clone())),
                Value::Int(self.uid),
                Value::Int(self.min_sdk),
                Value::Int(self.target_sdk),
                Value::Long(0),     // longVersionCode
                Value::Int(1),      // enabled
                Value::Int(0),      // enabledSetting
                Value::Int(0),      // installLocation
                Value::Str8(None),  // manageSpaceActivityName
                Value::Str8(None),  // backupAgentName
                Value::Int(0),      // descriptionRes
                Value::Int(0),      // uiOptions
                Value::Int(0),      // fullBackupContent
                Value::Int(0),      // dataExtractionRulesRes
                Value::Bool(false), // crossProfile
                Value::Int(self.network_security_config_res), // networkSecurityConfigRes
                Value::Int(0),      // category
                Value::Int(self.target_sandbox_version),
                Value::Str8(None), // classLoaderName
                Value::StringArray(self.split_class_loader_names.clone()),
                Value::Int(0),            // compileSdkVersion
                Value::Str8(None),        // compileSdkVersionCodename
                Value::Str8(None),        // appComponentFactory
                Value::Int(0),            // iconRes
                Value::Int(0),            // roundIconRes
                Value::Int(0),            // mHiddenApiPolicy
                Value::Int(0),            // hiddenUntilInstalled
                Value::Str8(None),        // zygotePreloadName
                Value::Int(0),            // gwpAsanMode
                Value::Int(0),            // memtagMode
                Value::Int(0),            // nativeHeapZeroInitialized
                Value::Int(1),            // requestRawExternalStorageAccess (null -> 1)
                Value::Long(0),           // createTimestamp
                Value::Cond {
                    present: false,
                    values: Vec::new(),
                }, // mAppClassNamesByProcess
                Value::Int(0),            // localeConfigRes
                Value::Int(-1),           // mKnownActivityEmbeddingCerts (null set -> -1)
            ],
        )
    }

    /// Encode without the metadata `Bundle` (the flags-off form).
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        self.to_parcelable_with_flags(0)
    }

    /// Decode a typed parcelable produced by [`AppInfo::to_parcelable`].
    #[must_use]
    pub fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        Some(Self {
            name: f.get(1)?.as_str()?.to_string(),
            package_name: f.get(2)?.as_str()?.to_string(),
            label_res: f.get(3)?.as_int()?,
            non_localized_label: f.get(4)?.as_str().map(str::to_string),
            icon: f.get(5)?.as_int()?,
            process_name: f.get(12)?.as_str()?.to_string(),
            class_name: f.get(13)?.as_str().unwrap_or_default().to_string(),
            theme: f.get(14)?.as_int()?,
            flags: f.get(15)?.as_int()?,
            private_flags: f.get(16)?.as_int()?,
            source_dir: f.get(24)?.as_str()?.to_string(),
            public_source_dir: f.get(25)?.as_str()?.to_string(),
            split_names: string_array(f.get(26)),
            split_source_dirs: string_array(f.get(27)),
            split_public_source_dirs: string_array(f.get(28)),
            split_dependencies: match f.get(29) {
                Some(Value::SparseIntArray(Some(deps))) => Some(deps.clone()),
                _ => None,
            },
            native_library_dir: f.get(30)?.as_str()?.to_string(),
            secondary_native_library_dir: f
                .get(31)
                .and_then(Value::as_str)
                .map(str::to_string),
            native_library_root_dir: f.get(32).and_then(Value::as_str).map(str::to_string),
            native_library_root_requires_isa: f.get(33)?.as_int()? != 0,
            primary_cpu_abi: f.get(34).and_then(Value::as_str).map(str::to_string),
            secondary_cpu_abi: f.get(35).and_then(Value::as_str).map(str::to_string),
            resource_dirs: string_array(f.get(36)),
            shared_library_files: string_array(f.get(40)),
            shared_library_infos: shared_library_infos_from_value(f.get(41)),
            data_dir: f.get(42)?.as_str()?.to_string(),
            device_protected_data_dir: f.get(43)?.as_str()?.to_string(),
            credential_protected_data_dir: f.get(44)?.as_str()?.to_string(),
            uid: f.get(45)?.as_int()?,
            min_sdk: f.get(46)?.as_int()?,
            target_sdk: f.get(47)?.as_int()?,
            target_sandbox_version: f.get(61)?.as_int()?,
            network_security_config_res: f.get(59).and_then(Value::as_int).unwrap_or(0),
            split_class_loader_names: match f.get(63) {
                Some(Value::StringArray(v)) => v.clone(),
                _ => None,
            },
            meta_data: Vec::new(),
        })
    }
}

/// Typed `ActivityInfo` values (the subset the fixture reads).
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityInfo {
    /// Fully-qualified class name.
    pub name: String,
    /// Owning package.
    pub package_name: String,
    /// Launch mode (`standard`=0, `singleTop`=1, ...).
    pub launch_mode: i32,
    /// `documentLaunchMode` manifest attribute (`none`=0, `intoExisting`=1, ...).
    pub document_launch_mode: i32,
    /// `maxRecents` manifest attribute (0 when unset).
    pub max_recents: i32,
    /// flags.
    pub flags: i32,
    /// theme resource id.
    pub theme: i32,
    /// `PackageItemInfo.labelRes`.
    pub label_res: i32,
    /// `PackageItemInfo.nonLocalizedLabel`.
    pub non_localized_label: Option<String>,
    /// `exported`.
    pub exported: bool,
    /// Parent activity (empty when none).
    pub parent_activity_name: String,
    /// `<activity>` `<meta-data>` (`Component.metaData`); see [`GET_META_DATA`].
    pub meta_data: Vec<MetaDataEntry>,
    /// What else the `<activity>` declares.
    pub declared: ActivityDeclaration,
}

/// `ActivityInfo` fields that most callers leave at the platform default.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityDeclaration {
    /// `configChanges`: what the activity handles itself. AppCompat reads it to
    /// decide between a new configuration and a new activity.
    pub config_changes: i32,
    /// `softInputMode`: the activity window's manifest `windowSoftInputMode`.
    pub soft_input_mode: i32,
    /// `screenOrientation` (`SCREEN_ORIENTATION_UNSPECIFIED` is -1).
    pub screen_orientation: i32,
    /// The permission a caller needs.
    pub permission: Option<String>,
    /// `taskAffinity`; `None` when the manifest sets it to nothing.
    pub task_affinity: Option<String>,
    /// The activity that an `<activity-alias>` stands for.
    pub target_activity: Option<String>,
    /// `ComponentInfo.splitName` when declared in a split APK.
    pub split_name: Option<String>,
    /// `ActivityInfo.lockTaskLaunchMode` (`LOCK_TASK_LAUNCH_MODE_*`).
    pub lock_task_launch_mode: i32,
}

impl Default for ActivityDeclaration {
    fn default() -> Self {
        Self {
            config_changes: 0,
            soft_input_mode: 0,
            screen_orientation: -1,
            permission: None,
            task_affinity: None,
            target_activity: None,
            split_name: None,
            lock_task_launch_mode: 0,
        }
    }
}

impl ActivityDeclaration {
    /// An alias takes over the `configChanges` and orientation of its target.
    fn from_manifest(
        component: &acos_apk::manifest::Component,
        manifest: &acos_apk::Manifest,
    ) -> Self {
        let target = component.target_activity.as_deref().and_then(|target| {
            manifest
                .activities
                .iter()
                .find(|c| c.target_activity.is_none() && c.name == target)
        });
        let source = target.unwrap_or(component);
        let affinity = source
            .task_affinity
            .clone()
            .unwrap_or_else(|| manifest.package.clone());
        Self {
            config_changes: crate::manifest_resolve::get_activity_config_changes(
                source.config_changes.unwrap_or(0),
            ),
            soft_input_mode: source.soft_input_mode.unwrap_or(0),
            screen_orientation: source.screen_orientation.unwrap_or(-1),
            permission: component.permission.clone(),
            task_affinity: (!affinity.is_empty()).then_some(affinity),
            target_activity: component.target_activity.clone(),
            split_name: component.split_name.clone().or_else(|| manifest.split.clone()),
            lock_task_launch_mode: component.lock_task_mode.unwrap_or(0),
        }
    }
}

impl ActivityInfo {
    /// Encode in the full `ActivityInfo.writeToParcel` order (43 fields).
    /// `metaData` follows the request flags, like
    /// `PackageParser.generateActivityInfo`.
    #[must_use]
    pub fn to_parcelable_with_flags(&self, app: &AppInfo, flags: i64) -> Parcelable {
        self.to_parcelable_with_flags_and_enabled(app, flags, true)
    }

    #[must_use]
    pub fn to_parcelable_with_flags_and_enabled(
        &self,
        app: &AppInfo,
        flags: i64,
        enabled: bool,
    ) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.ActivityInfo",
            vec![
                Value::Str8(Some(self.name.clone())),
                Value::Str8(Some(self.package_name.clone())),
                Value::Int(self.label_res),
                Value::Str(self.non_localized_label.clone()),
                Value::Int(0),    // icon
                Value::Int(0),    // logo
                meta_data_value(&self.meta_data, flags),
                Value::Int(0),                                          // banner
                Value::Int(0),                                          // showUser
                Value::Parcelable(app.to_parcelable_with_flags(flags)), // ComponentInfo.applicationInfo
                Value::Str8(Some(self.package_name.clone())),
                Value::Str8(self.declared.split_name.clone()),
                Value::StringArray(None),
                Value::Int(0),                                          // descriptionRes
                Value::Int(i32::from(enabled)),                         // enabled
                Value::Int(i32::from(self.exported)),
                Value::Int(0), // directBootAware
                Value::Int(self.theme),
                Value::Int(self.launch_mode),
                Value::Int(self.document_launch_mode),
                Value::Str8(self.declared.permission.clone()),
                Value::Str8(self.declared.task_affinity.clone()),
                Value::Str8(self.declared.target_activity.clone()),
                Value::Str8(None), // launchToken
                Value::Int(self.flags),
                Value::Int(0), // privateFlags
                Value::Int(self.declared.screen_orientation),
                Value::Int(self.declared.config_changes),
                Value::Int(self.declared.soft_input_mode),
                Value::Int(0), // uiOptions
                Value::Str8(opt(
                    self.parent_activity_name.is_empty(),
                    self.parent_activity_name.clone(),
                )),
                Value::Int(0), // persistableMode
                Value::Int(self.max_recents),
                Value::Int(self.declared.lock_task_launch_mode), // lockTaskLaunchMode
                Value::Cond {
                    present: false,
                    values: Vec::new(),
                }, // windowLayout
                Value::Int(0), // resizeMode
                Value::Str8(None), // requestedVrComponent
                Value::Int(0), // rotationAnimation
                Value::Int(0), // colorMode
                Value::Float(0.0), // mMaxAspectRatio
                Value::Float(0.0), // mMinAspectRatio
                Value::Bool(false), // supportsSizeChanges
                Value::Int(-1), // mKnownActivityEmbeddingCerts (null set -> -1)
                Value::Str8(None), // requiredDisplayCategory
            ],
        )
    }

    /// Encode without the metadata `Bundle` (the flags-off form).
    #[must_use]
    pub fn to_parcelable(&self, app: &AppInfo) -> Parcelable {
        self.to_parcelable_with_flags(app, 0)
    }
}

/// Typed `ProviderInfo` values (the subset the framework and the fixtures read).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderInfo {
    /// Fully-qualified provider class name.
    pub name: String,
    /// Owning package.
    pub package_name: String,
    /// `android:authorities` entry.
    pub authority: String,
    /// `processName`.
    pub process_name: String,
    /// `readPermission` (empty when the manifest declares none).
    pub read_permission: String,
    /// `writePermission`.
    pub write_permission: String,
    /// `exported`.
    pub exported: bool,
    /// `grantUriPermissions`.
    pub grant_uri_permissions: bool,
    /// `initOrder`.
    pub init_order: i32,
    /// `<provider>` `<meta-data>` (`Component.metaData`); see [`GET_META_DATA`].
    pub meta_data: Vec<MetaDataEntry>,
}

impl ProviderInfo {
    /// Encode in the full `ProviderInfo.writeToParcel` order (28 fields).
    ///
    /// `metaData` follows the request flags, like
    /// `PackageParser.generateProviderInfo`: `FileProvider` re-resolves its own
    /// authority with `GET_META_DATA` and reads
    /// `android.support.FILE_PROVIDER_PATHS` from this field, and
    /// `androidx.startup`'s `InitializationProvider` reads its initializer list
    /// from it the same way.
    #[must_use]
    pub fn to_parcelable_with_flags(&self, app: &AppInfo, flags: i64) -> Parcelable {
        self.to_parcelable_with_flags_and_split(app, flags, None)
    }

    /// Encode with an explicit `ComponentInfo.splitName`.
    #[must_use]
    pub fn to_parcelable_with_flags_and_split(
        &self,
        app: &AppInfo,
        flags: i64,
        split_name: Option<&str>,
    ) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.ProviderInfo",
            vec![
                Value::Str8(Some(self.name.clone())),
                Value::Str8(Some(self.package_name.clone())),
                Value::Int(0),    // banner
                Value::Str(None), // label
                Value::Int(0),    // icon
                Value::Int(0),    // labelRes
                meta_data_value(&self.meta_data, flags),
                Value::Int(0),                                          // showUser
                Value::Int(0),                                          // showBadge
                Value::Parcelable(app.to_parcelable_with_flags(flags)), // ComponentInfo.applicationInfo
                Value::Str8(Some(self.process_name.clone())),
                Value::Str8(split_name.map(str::to_string)),
                Value::StringArray(None), // attributionTags
                Value::Int(0),            // descriptionRes
                Value::Int(1),
                Value::Int(i32::from(self.exported)),
                Value::Int(0), // directBootAware
                Value::Str8(Some(self.authority.clone())),
                Value::Str8(opt(
                    self.read_permission.is_empty(),
                    self.read_permission.clone(),
                )),
                Value::Str8(opt(
                    self.write_permission.is_empty(),
                    self.write_permission.clone(),
                )),
                Value::Int(i32::from(self.grant_uri_permissions)),
                Value::Int(0),     // forceUriPermissions
                Value::List(None), // uriPermissionPatterns
                Value::List(None), // pathPermissions
                Value::Int(0),     // multiprocess
                Value::Int(self.init_order),
                Value::Int(0), // flags
                Value::Int(1), // isSyncable
            ],
        )
    }

    /// Decode a typed parcelable produced by [`ProviderInfo::to_parcelable`].
    #[must_use]
    pub fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        Some(Self {
            name: f.first()?.as_str()?.to_string(),
            package_name: f.get(1)?.as_str()?.to_string(),
            process_name: f.get(10)?.as_str()?.to_string(),
            authority: f.get(17)?.as_str()?.to_string(),
            read_permission: f.get(18)?.as_str().unwrap_or_default().to_string(),
            write_permission: f.get(19)?.as_str().unwrap_or_default().to_string(),
            exported: f.get(15)?.as_int()? != 0,
            grant_uri_permissions: f.get(20)?.as_int()? != 0,
            init_order: f.get(25)?.as_int()?,
            meta_data: Vec::new(),
        })
    }

    /// Encode without the metadata `Bundle` (the flags-off form).
    #[must_use]
    pub fn to_parcelable(&self, app: &AppInfo) -> Parcelable {
        self.to_parcelable_with_flags(app, 0)
    }
}

/// Typed `ServiceInfo` values (the subset the framework and the fixtures read).
pub const FLAG_ISOLATED_PROCESS: i32 = 0x0002;

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceInfo {
    /// Fully-qualified service class name.
    pub name: String,
    /// Owning package.
    pub package_name: String,
    /// `processName`.
    pub process_name: String,
    /// `permission` (empty when the manifest declares none).
    pub permission: String,
    /// `exported`.
    pub exported: bool,
    pub enabled: bool,
    /// `flags`.
    pub flags: i32,
    /// `mForegroundServiceType`.
    pub foreground_service_type: i32,
    /// `<service>` `<meta-data>` (`Component.metaData`); see [`GET_META_DATA`].
    pub meta_data: Vec<MetaDataEntry>,
}

impl ServiceInfo {
    /// Encode in the full `ServiceInfo.writeToParcel` order (20 fields).
    ///
    /// `metaData` follows the request flags, like
    /// `PackageParser.generateServiceInfo`.
    #[must_use]
    pub fn to_parcelable_with_flags(&self, app: &AppInfo, flags: i64) -> Parcelable {
        self.to_parcelable_with_flags_and_enabled(app, flags, self.enabled)
    }

    #[must_use]
    pub fn to_parcelable_with_flags_and_enabled(
        &self,
        app: &AppInfo,
        flags: i64,
        enabled: bool,
    ) -> Parcelable {
        self.to_parcelable_with_flags_enabled_and_split(app, flags, enabled, None)
    }

    /// Encode with explicit enabled state and `ComponentInfo.splitName`.
    #[must_use]
    pub fn to_parcelable_with_flags_enabled_and_split(
        &self,
        app: &AppInfo,
        flags: i64,
        enabled: bool,
        split_name: Option<&str>,
    ) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.ServiceInfo",
            vec![
                Value::Str8(Some(self.name.clone())),
                Value::Str8(Some(self.package_name.clone())),
                Value::Int(0),    // banner
                Value::Str(None), // label
                Value::Int(0),    // icon
                Value::Int(0),    // labelRes
                meta_data_value(&self.meta_data, flags),
                Value::Int(0), // showUser
                Value::Int(0), // showBadge
                Value::Parcelable(app.to_parcelable_with_flags(flags)),
                Value::Str8(Some(self.process_name.clone())),
                Value::Str8(split_name.map(str::to_string)),
                Value::StringArray(None), // attributionTags
                Value::Int(0),            // descriptionRes
                Value::Int(i32::from(enabled)),
                Value::Int(i32::from(self.exported)),
                Value::Int(0), // directBootAware
                // ServiceInfo
                Value::Str8(opt(self.permission.is_empty(), self.permission.clone())),
                Value::Int(self.flags),
                Value::Int(self.foreground_service_type),
            ],
        )
    }

    /// Decode a typed parcelable produced by [`ServiceInfo::to_parcelable`].
    #[must_use]
    pub fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        Some(Self {
            name: f.first()?.as_str()?.to_string(),
            package_name: f.get(1)?.as_str()?.to_string(),
            process_name: f.get(10)?.as_str()?.to_string(),
            permission: f.get(17)?.as_str().unwrap_or_default().to_string(),
            exported: f.get(15)?.as_int()? != 0,
            enabled: f.get(14)?.as_int()? != 0,
            flags: f.get(18)?.as_int()?,
            foreground_service_type: f.get(19)?.as_int()?,
            meta_data: Vec::new(),
        })
    }

    /// Encode without the metadata `Bundle` (the flags-off form).
    #[must_use]
    pub fn to_parcelable(&self, app: &AppInfo) -> Parcelable {
        self.to_parcelable_with_flags(app, 0)
    }
}

/// `ResolveInfo` for one declared service component, or `None` when the
/// package or service is not installed.
#[must_use]
pub fn service_resolve_info(state: &PmsState, package: &str, class: &str) -> Option<Parcelable> {
    let (record, service) = state.service_declaration(package, class)?;
    let enabled = state.is_component_enabled(package, class);
    let split = record
        .manifest
        .component_splits
        .get(&service.name)
        .map(String::as_str);
    let system = i32::from((record.app.flags & 1) != 0);
    let component = service.to_parcelable_with_flags_enabled_and_split(
        &record.app,
        0,
        enabled,
        split,
    );
    Some(resolve_info_parcelable(component, system))
}

/// A `ResolveInfo` wrapping one component (`ActivityInfo` or `ServiceInfo`) in
/// the `ResolveInfo.writeToParcel` order, with no intent filter and the
/// default match metadata a query result has.
fn resolve_info_parcelable(component: Parcelable, system: i32) -> Parcelable {
    resolve_info_parcelable_with(component, system, None, -1)
}

fn synthetic_resolve_info(class: &str) -> Parcelable {
    let mut app = AppInfo::for_package("android", 1000, "android");
    app.flags = FLAG_SYSTEM;
    let activity = ActivityInfo {
        name: class.to_string(),
        package_name: "android".to_string(),
        launch_mode: 0,
        document_launch_mode: 0,
        max_recents: 0,
        flags: 0,
        theme: 0,
        label_res: 0,
        non_localized_label: None,
        exported: true,
        parent_activity_name: String::new(),
        meta_data: Vec::new(),
        declared: ActivityDeclaration::default(),
    };
    resolve_info_parcelable(
        activity.to_parcelable_with_flags_and_enabled(&app, 0, true),
        1,
    )
}

fn resolve_info_parcelable_with(
    component: Parcelable,
    system: i32,
    filter: Option<&crate::ams::Filter>,
    specific_index: i32,
) -> Parcelable {
    let filter_value = match filter {
        Some(filter) => Value::Cond {
            present: true,
            values: vec![Value::Parcelable(filter_parcelable(filter))],
        },
        None => Value::Cond {
            present: false,
            values: Vec::new(),
        },
    };
    Parcelable::ordered(
        "android.content.pm.ResolveInfo",
        vec![
            Value::Cond {
                present: true,
                values: vec![Value::Parcelable(component)],
            },
            filter_value,
            Value::Int(0),         // priority
            Value::Int(0),         // preferredOrder
            Value::Int(0x10_0000), // match (MATCH_CATEGORY_EMPTY)
            Value::Int(specific_index),
            Value::Int(0),         // labelRes (defer to the component / application)
            Value::Str(None),      // nonLocalizedLabel
            Value::Int(0),         // icon
            Value::Str8(None),     // resolvePackageName
            Value::Int(0),         // targetUserId
            Value::Int(system),    // system
            Value::Int(0),         // noResourceId
            Value::Int(0),         // iconResourceId
            Value::Int(0),         // handleAllWebDataURI
            Value::Int(0),         // mAutoResolutionAllowed
            Value::Int(0),         // isInstantAppAvailable
            Value::Int(-2),        // userHandle (USER_CURRENT)
        ],
    )
}

fn filter_parcelable(filter: &crate::ams::Filter) -> Parcelable {
    let string_list = |values: &[String]| -> Value {
        if values.is_empty() {
            Value::Cond {
                present: false,
                values: Vec::new(),
            }
        } else {
            Value::Cond {
                present: true,
                values: vec![Value::StringList(Some(
                    values.iter().cloned().map(Some).collect(),
                ))],
            }
        }
    };
    let authorities: Vec<Value> = filter
        .authorities
        .iter()
        .map(|authority| {
            let original = authority.host.clone().unwrap_or_default();
            let host = if authority.wild {
                original.trim_start_matches('*').to_string()
            } else {
                original.clone()
            };
            Value::Parcelable(Parcelable::ordered(
                "android.content.IntentFilter$AuthorityEntry",
                vec![
                    Value::Str(Some(original)),
                    Value::Str(Some(host)),
                    Value::Int(i32::from(authority.wild)),
                    Value::Int(authority.port),
                ],
            ))
        })
        .collect();
    let paths: Vec<Value> = filter
        .paths
        .iter()
        .map(|path| {
            Value::Parcelable(Parcelable::ordered(
                "android.os.PatternMatcher",
                vec![
                    Value::Str(path.pattern.clone()),
                    Value::Int(path.kind),
                    Value::IntArray(None),
                ],
            ))
        })
        .collect();
    let types = string_list(&filter.mime_types);
    let has_partial_types = i32::from(filter.mime_types.iter().any(|t| t.contains('*')));
    Parcelable::ordered(
        "android.content.IntentFilter",
        vec![
            Value::StringArray(Some(
                filter.actions.iter().cloned().map(Some).collect(),
            )),
            string_list(&filter.categories),
            string_list(&filter.schemes),
            types.clone(),
            types,
            string_list(&[]),
            Value::List(Some(Vec::new())),
            Value::List(Some(authorities)),
            Value::List(Some(paths)),
            Value::Int(filter.priority),
            Value::Int(has_partial_types),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
        ],
    )
}

/// `IActivityManager.queryIntentComponentsForIntentSender`: resolve a pending
/// sender's request intent against the installed packages.
#[must_use]
pub fn query_intent_components_for_sender(
    state: &mut PmsState,
    kind: i32,
    intent: &crate::ams::IntentFacts,
    resolved_type: Option<&str>,
    flags: i64,
) -> crate::value::Parcelable {
    use crate::pending_intent::{
        TYPE_ACTIVITY, TYPE_BROADCAST, TYPE_FOREGROUND_SERVICE, TYPE_SERVICE,
    };
    let mut intent = intent.clone();
    if intent.component.is_none() && intent.mime_type.is_none() {
        intent.mime_type = resolved_type
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }
    let items = match kind {
        TYPE_ACTIVITY => {
            let matches = matching_activity_records(state, &intent, flags);
            matches
                .iter()
                .map(|matched| {
                    let enabled = state.is_component_enabled(
                        &matched.declared.package,
                        &matched.declared.class,
                    );
                    let component = matched.activity.to_parcelable_with_flags_and_enabled(
                        &matched.app,
                        flags,
                        enabled,
                    );
                    Value::Parcelable(resolve_info_parcelable(
                        component,
                        i32::from((matched.app.flags & 1) != 0),
                    ))
                })
                .collect()
        }
        TYPE_SERVICE | TYPE_FOREGROUND_SERVICE | TYPE_BROADCAST => {
            let receivers = kind == TYPE_BROADCAST;
            let db = crate::ams::ManifestDb {
                packages: state.packages.iter().map(|r| r.manifest.clone()).collect(),
                ..Default::default()
            };
            let declared = if receivers {
                db.matching_receivers(&intent)
            } else {
                db.matching_services(&intent)
            };
            let mut infos = Vec::new();
            for declared in declared {
                if intent.is_excluding_stopped() && state.is_package_stopped(&declared.package) {
                    continue;
                }
                let enabled = state.is_component_enabled(&declared.package, &declared.class);
                if !enabled && flags & MATCH_DISABLED_COMPONENTS == 0 {
                    continue;
                }
                let Some(record) = state.lookup(Some(&declared.package)) else {
                    continue;
                };
                let system = i32::from((record.app.flags & 1) != 0);
                let component = if receivers {
                    let split = record.manifest.component_splits.get(&declared.class).cloned();
                    ActivityInfo {
                        name: declared.class.clone(),
                        package_name: declared.package.clone(),
                        launch_mode: 0,
                        document_launch_mode: 0,
                        declared: ActivityDeclaration {
                            split_name: split,
                            ..Default::default()
                        },
                        max_recents: 0,
                        flags: 0,
                        theme: 0,
                        label_res: 0,
                        non_localized_label: None,
                        exported: declared.exported,
                        parent_activity_name: String::new(),
                        meta_data: Vec::new(),
                    }
                    .to_parcelable_with_flags_and_enabled(&record.app, flags, enabled)
                } else {
                    let Some(service) = record
                        .services
                        .iter()
                        .find(|service| service.name == declared.class)
                    else {
                        continue;
                    };
                    let split = record
                        .manifest
                        .component_splits
                        .get(&service.name)
                        .map(String::as_str);
                    service.to_parcelable_with_flags_enabled_and_split(
                        &record.app,
                        flags,
                        enabled,
                        split,
                    )
                };
                infos.push(Value::Parcelable(resolve_info_parcelable(component, system)));
            }
            infos
        }
        _ => Vec::new(),
    };
    parcelable::parceled_list_of(items)
}

fn matching_activity_records(
    state: &PmsState,
    intent: &crate::ams::IntentFacts,
    flags: i64,
) -> Vec<ResolvedActivity> {
    let db = crate::ams::ManifestDb {
        packages: state.packages.iter().map(|r| r.manifest.clone()).collect(),
        ..Default::default()
    };
    let mut resolved = Vec::new();
    for declared in db.matching_activities(intent) {
        if intent.is_excluding_stopped() && state.is_package_stopped(&declared.package) {
            continue;
        }
        if flags & MATCH_DISABLED_COMPONENTS == 0
            && !state.is_component_enabled(&declared.package, &declared.class)
        {
            continue;
        }
        let Some(record) = state.lookup(Some(&declared.package)) else {
            continue;
        };
        let Some(activity) = record
            .package
            .activities
            .iter()
            .find(|a| a.name == declared.class)
            .cloned()
        else {
            continue;
        };
        resolved.push(ResolvedActivity {
            app: record.app.clone(),
            activity,
            declared,
        });
    }
    resolved
}

fn opt(empty: bool, value: String) -> Option<String> {
    if empty {
        None
    } else {
        Some(value)
    }
}

/// The `metaData` field of a `PackageItemInfo` reply.
///
/// `PackageParser.generate*Info` hands the parsed `Bundle` to the caller only
/// when the request carries [`GET_META_DATA`]; without the flag the parcelled
/// field is `null`. A component that declares no `<meta-data>` also replies
/// `null` even with the flag (there is nothing to copy).
fn meta_data_value(entries: &[MetaDataEntry], flags: i64) -> Value {
    if flags & GET_META_DATA == 0 || entries.is_empty() {
        return Value::Bundle(None);
    }
    let mut bundle = Bundle::new();
    for entry in entries {
        // The `Bundle` value types `parseMetaData` writes: `putString`,
        // `putInt` (also for an `android:resource` id), `putBoolean`, `putFloat`.
        let value = match &entry.value {
            MetaDataValue::String(text) => Value::Str(Some(text.clone())),
            MetaDataValue::Int(number) => Value::Int(*number),
            MetaDataValue::Boolean(flag) => Value::Bool(*flag),
            MetaDataValue::Float(number) => Value::Float(*number),
            MetaDataValue::Reference(id) => Value::Int(*id as i32),
        };
        bundle.put(entry.name.clone(), value);
    }
    Value::Bundle(Some(bundle))
}

/// K4 diagnostic: `ACOS_PMS_TRACE=<path>` appends one line per
/// metadata-bearing query (method, key, the flags actually received, and how
/// many `<meta-data>` entries the reply carries). It is how the `GET_META_DATA`
/// gate is observed on the wire rather than assumed; unset (the default) it is
/// inert.
fn trace_query(method: &str, key: &str, flags: i64, entries: usize) {
    let Some(path) = std::env::var_os("ACOS_PMS_TRACE") else {
        return;
    };
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{method} key={key} flags={flags:#x} get_meta_data={} meta_entries={entries}",
            flags & GET_META_DATA != 0
        );
    }
}

/// WV2: `ACOS_PARCEL_DUMP=<path>` records the wire bytes of one typed reply
/// (the sibling of `ACOS_PMS_TRACE`, which records which query was answered).
/// It encodes the value with the Rust spec — the bytes a Rust-written reply
/// carries — so the provider/`webviewupdate` replies can be byte-diffed against
/// the AOSP `writeToParcel` order. Inert unless the hook is set.
fn dump_reply(tag: &str, value: &Parcelable) {
    if !crate::parcel_dump::enabled() {
        return;
    }
    let mut parcel = Parcel::new();
    if crate::parcelable::write_payload(&mut parcel, value).is_ok() {
        crate::parcel_dump::dump(tag, &parcel);
    }
}

/// The `flags` argument of a PMS query (`long` on API 34, `int` on older
/// signatures): `0` when the caller supplied none.
fn flags_arg(args: &[Value], index: usize) -> i64 {
    match args.get(index) {
        Some(Value::Long(flags)) => *flags,
        Some(Value::Int(flags)) => i64::from(*flags),
        _ => 0,
    }
}

fn strings(values: &[String]) -> Option<Vec<Option<String>>> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().cloned().map(Some).collect())
    }
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::StringArray(Some(items))) => items.iter().filter_map(Clone::clone).collect(),
        _ => Vec::new(),
    }
}

fn packages_using_library(
    state: &PmsState,
    platform: Option<&InstalledPackage>,
    library_name: &str,
) -> Option<Vec<crate::shared_libraries::VersionedPackage>> {
    let mut out = Vec::new();
    let mut collect = |record: &InstalledPackage| {
        if record
            .app
            .shared_library_infos
            .iter()
            .any(|info| info.name == library_name)
            && !out
                .iter()
                .any(|vp: &crate::shared_libraries::VersionedPackage| {
                    vp.package_name == record.package.package_name
                })
        {
            out.push(crate::shared_libraries::VersionedPackage {
                package_name: record.package.package_name.clone(),
                version_code: i64::from(record.package.version_code),
            });
        }
    };
    if let Some(record) = platform {
        collect(record);
    }
    for record in &state.packages {
        collect(record);
    }
    (!out.is_empty()).then_some(out)
}

fn shared_library_infos_from_value(value: Option<&Value>) -> Vec<SharedLibraryInfo> {
    let Some(Value::List(Some(items))) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let p = item.as_parcelable()?;
            let f = p.fields()?;
            let versioned = |value: Option<&Value>| {
                let p = value?.as_parcelable()?;
                let vf = p.fields()?;
                Some(crate::shared_libraries::VersionedPackage {
                    package_name: vf.first()?.as_str()?.to_string(),
                    version_code: vf.get(1)?.as_long()?,
                })
            };
            let code_paths = match f.get(2)? {
                Value::Cond { present: true, values } => match values.first()? {
                    Value::StringArray(Some(paths)) => {
                        Some(paths.iter().filter_map(Clone::clone).collect())
                    }
                    _ => None,
                },
                _ => None,
            };
            let dependent_packages = match f.get(7)? {
                Value::List(Some(deps)) => Some(
                    deps.iter()
                        .filter_map(|dep| match dep {
                            Value::Dynamic(crate::value::DynamicValue::Parcelable(p)) => {
                                let vf = p.fields()?;
                                Some(crate::shared_libraries::VersionedPackage {
                                    package_name: vf.first()?.as_str()?.to_string(),
                                    version_code: vf.get(1)?.as_long()?,
                                })
                            }
                            _ => None,
                        })
                        .collect(),
                ),
                _ => None,
            };
            let dependencies = match f.get(8)? {
                Value::List(Some(deps)) => Some(
                    deps.iter()
                        .filter_map(|dep| {
                            let p = dep.as_parcelable()?;
                            let df = p.fields()?;
                            Some(SharedLibraryInfo {
                                path: df.first().and_then(Value::as_str).map(str::to_string),
                                package_name: df.get(1).and_then(Value::as_str).map(str::to_string),
                                code_paths: None,
                                name: df.get(3)?.as_str()?.to_string(),
                                version: df.get(4)?.as_long()?,
                                library_type: df.get(5)?.as_int()?,
                                declaring_package: versioned(df.get(6)),
                                dependent_packages: None,
                                dependencies: None,
                                is_native: df.get(9)?.as_bool()?,
                            })
                        })
                        .collect(),
                ),
                _ => None,
            };
            Some(SharedLibraryInfo {
                path: f.first().and_then(Value::as_str).map(str::to_string),
                package_name: f.get(1).and_then(Value::as_str).map(str::to_string),
                code_paths,
                name: f.get(3)?.as_str()?.to_string(),
                version: f.get(4)?.as_long()?,
                library_type: f.get(5)?.as_int()?,
                declaring_package: versioned(f.get(6)),
                dependent_packages,
                dependencies,
                is_native: f.get(9)?.as_bool()?,
            })
        })
        .collect()
}

/// Typed `PackageInfo` values.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageInfo {
    /// Package name.
    pub package_name: String,
    /// `PackageInfo.splitNames`.
    pub split_names: Vec<String>,
    /// versionCode.
    pub version_code: i32,
    /// versionName.
    pub version_name: String,
    /// `PackageInfo.baseRevisionCode`.
    pub base_revision_code: i32,
    /// `PackageInfo.splitRevisionCodes`.
    pub split_revision_codes: Vec<i32>,
    /// The application info.
    pub application: AppInfo,
    /// Declared activities.
    pub activities: Vec<ActivityInfo>,
    /// Declared receivers.
    pub receivers: Vec<ActivityInfo>,
    /// Declared services.
    pub services: Vec<ServiceInfo>,
    /// Declared providers.
    pub providers: Vec<ProviderInfo>,
    /// Requested permissions.
    pub requested_permissions: Vec<String>,
    /// firstInstallTime.
    pub first_install_time: i64,
    /// lastUpdateTime.
    pub last_update_time: i64,
    /// The APK's signing certificates (DER X.509), as
    /// `PackageInfo.signatures` carries them under `GET_SIGNATURES`.
    pub signatures: Vec<Vec<u8>>,
    /// `SigningDetails.SignatureSchemeVersion` of those certificates: `3`
    /// (v3/v3.1 block), `2` (v2 block), `1` (JAR) or `0` (unknown). Read from
    /// the signing block `acos-apk` detects, never inferred.
    pub signature_scheme: i32,
}

/// `PackageManager.GET_SIGNATURES`.
pub const GET_SIGNATURES: i64 = 0x0000_0040;
/// `PackageManager.GET_SIGNING_CERTIFICATES`.
pub const GET_SIGNING_CERTIFICATES: i64 = 0x0800_0000;
/// `PackageManager.SIGNATURE_MATCH`.
pub const SIGNATURE_MATCH: i32 = 0;
/// `PackageManager.SIGNATURE_NEITHER_SIGNED`.
pub const SIGNATURE_NEITHER_SIGNED: i32 = 1;
/// `PackageManager.SIGNATURE_FIRST_NOT_SIGNED`.
pub const SIGNATURE_FIRST_NOT_SIGNED: i32 = -1;
/// `PackageManager.SIGNATURE_SECOND_NOT_SIGNED`.
pub const SIGNATURE_SECOND_NOT_SIGNED: i32 = -2;
/// `PackageManager.SIGNATURE_NO_MATCH`.
pub const SIGNATURE_NO_MATCH: i32 = -3;
/// `PackageManager.SIGNATURE_UNKNOWN_PACKAGE`.
pub const SIGNATURE_UNKNOWN_PACKAGE: i32 = -4;

/// `PackageManagerServiceUtils.compareSignatureArrays` over DER certificates:
/// both unsigned, one unsigned, equal length and the same set of signers, else
/// no match. An empty set stands for AOSP's `null` signature array.
#[must_use]
pub fn compare_signatures(first: &[Vec<u8>], second: &[Vec<u8>]) -> i32 {
    match (first.is_empty(), second.is_empty()) {
        (true, true) => return SIGNATURE_NEITHER_SIGNED,
        (true, false) => return SIGNATURE_FIRST_NOT_SIGNED,
        (false, true) => return SIGNATURE_SECOND_NOT_SIGNED,
        (false, false) => {}
    }
    if first.len() != second.len() {
        return SIGNATURE_NO_MATCH;
    }
    let a: std::collections::BTreeSet<&Vec<u8>> = first.iter().collect();
    let b: std::collections::BTreeSet<&Vec<u8>> = second.iter().collect();
    if a == b {
        SIGNATURE_MATCH
    } else {
        SIGNATURE_NO_MATCH
    }
}

impl PackageInfo {
    /// Encode in the full `PackageInfo.writeToParcel` order (41 fields).
    ///
    /// `PackageParser.generatePackageInfo` builds the nested `ApplicationInfo`
    /// with the same request flags, so the metadata `Bundle` follows them.
    #[must_use]
    pub fn to_parcelable_with_flags(&self, flags: i64) -> Parcelable {
        let empty = std::collections::BTreeMap::new();
        self.to_parcelable_with_flags_and_splits(flags, &empty)
    }

    /// Encode `PackageInfo` using `component_splits` for `ServiceInfo`/`ProviderInfo` `splitName`.
    #[must_use]
    pub fn to_parcelable_with_flags_and_splits(
        &self,
        flags: i64,
        component_splits: &std::collections::BTreeMap<String, String>,
    ) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.PackageInfo",
            vec![
                Value::Str8(Some(self.package_name.clone())),
                Value::StringArray(strings(&self.split_names)),
                Value::Int(self.version_code),
                Value::Int(0), // versionCodeMajor
                Value::Str8(Some(self.version_name.clone())),
                Value::Int(self.base_revision_code),
                Value::IntArray(
                    (!self.split_revision_codes.is_empty())
                        .then(|| self.split_revision_codes.clone()),
                ),
                Value::Str8(None),     // sharedUserId
                Value::Int(0),         // sharedUserLabel
                Value::Cond {
                    present: true,
                    values: vec![Value::Parcelable(
                        self.application.to_parcelable_with_flags(flags),
                    )],
                }, // applicationInfo
                Value::Long(self.first_install_time),
                Value::Long(self.last_update_time),
                Value::IntArray(None), // gids
                Value::List(if flags & GET_ACTIVITIES != 0 {
                    Some(
                        self.activities
                            .iter()
                            .map(|activity| {
                                Value::Parcelable(
                                    activity.to_parcelable_with_flags(&self.application, flags),
                                )
                            })
                            .collect(),
                    )
                } else {
                    None
                }),
                Value::List(if flags & GET_RECEIVERS != 0 {
                    Some(
                        self.receivers
                            .iter()
                            .map(|receiver| {
                                Value::Parcelable(
                                    receiver.to_parcelable_with_flags(&self.application, flags),
                                )
                            })
                            .collect(),
                    )
                } else {
                    None
                }),
                Value::List(if flags & GET_SERVICES != 0 {
                    Some(
                        self.services
                            .iter()
                            .map(|service| {
                                let split = component_splits.get(&service.name).map(String::as_str);
                                Value::Parcelable(
                                    service.to_parcelable_with_flags_enabled_and_split(
                                        &self.application,
                                        flags,
                                        service.enabled,
                                        split,
                                    ),
                                )
                            })
                            .collect(),
                    )
                } else {
                    None
                }),
                Value::List(if flags & GET_PROVIDERS != 0 {
                    Some(
                        self.providers
                            .iter()
                            .map(|provider| {
                                let split = component_splits.get(&provider.name).map(String::as_str);
                                Value::Parcelable(provider.to_parcelable_with_flags_and_split(
                                    &self.application,
                                    flags,
                                    split,
                                ))
                            })
                            .collect(),
                    )
                } else {
                    None
                }),
                Value::List(None),     // instrumentation
                Value::List(None),     // permissions
                Value::StringArray(Some(
                    self.requested_permissions
                        .iter()
                        .cloned()
                        .map(Some)
                        .collect(),
                )),
                Value::IntArray(None), // requestedPermissionsFlags
                // `PackageInfo.signatures`: `Signature[]`, each element a
                // `writeByteArray` (the image's `Signature.writeToParcel`).
                Value::List(Some(
                    self.signatures
                        .iter()
                        .map(|der| {
                            Value::Parcelable(Parcelable::ordered(
                                "android.content.pm.Signature",
                                vec![Value::ByteArray(Some(der.clone()))],
                            ))
                        })
                        .collect(),
                )),
                Value::List(None),  // configPreferences
                Value::List(None),  // reqFeatures
                Value::List(None),  // featureGroups
                Value::List(None),  // attributions
                Value::Int(0),      // installLocation
                Value::Int(0),      // isStub
                Value::Int(0),      // coreApp
                Value::Int(0),      // requiredForAllUsers
                Value::Str8(None),  // restrictedAccountType
                Value::Str8(None),  // requiredAccountType
                Value::Str8(None),  // overlayTarget
                Value::Str8(None),  // overlayCategory
                Value::Int(0),      // overlayPriority
                Value::Bool(false), // mOverlayIsStatic
                Value::Int(0),      // compileSdkVersion
                Value::Str8(None),  // compileSdkVersionCodename
                self.signing_info_value(flags), // signingInfo
                Value::Bool(false), // isApex
                Value::Bool(false), // isActiveApex
            ],
        )
    }

    /// Encode without the metadata `Bundle` (the flags-off form).
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        self.to_parcelable_with_flags(0)
    }

    /// `PackageInfo.signingInfo`: set only under `GET_SIGNING_CERTIFICATES`
    /// and only when the package has signing information to report
    /// (`PackageInfoUtils.generate`: `SigningDetails.UNKNOWN` -> `null`).
    /// The signer array is the same certificate list `signatures` carries, so
    /// the two views and `checkSignatures` cannot disagree.
    fn signing_info_value(&self, flags: i64) -> Value {
        if flags & GET_SIGNING_CERTIFICATES == 0 || self.signatures.is_empty() {
            return Value::Cond {
                present: false,
                values: Vec::new(),
            };
        }
        let signers = Value::List(Some(
            self.signatures
                .iter()
                .map(|der| {
                    Value::Parcelable(Parcelable::ordered(
                        "android.content.pm.Signature",
                        vec![Value::ByteArray(Some(der.clone()))],
                    ))
                })
                .collect(),
        ));
        let details = Parcelable::ordered(
            "android.content.pm.SigningDetails",
            vec![
                Value::Bool(false), // isUnknown
                signers,
                Value::Int(self.signature_scheme),
                Value::List(None), // mPublicKeys (null ArraySet)
                Value::List(None), // mPastSigningCertificates (no lineage parsed)
            ],
        );
        Value::Cond {
            present: true,
            values: vec![Value::Parcelable(Parcelable::ordered(
                "android.content.pm.SigningInfo",
                vec![Value::Parcelable(details)],
            ))],
        }
    }
}

const VULKAN_HARDWARE_LEVEL: i32 = 1;
const VULKAN_HARDWARE_VERSION: i32 = 0x0040_3000;

/// Typed feature answer.
#[derive(Debug, Clone)]
pub struct FeatureTable {
    features: Vec<(String, bool, i32)>,
}

impl Default for FeatureTable {
    fn default() -> Self {
        // Seeded from `research/ambient-state/features.tsv` (the names the
        // framework actually asks for) and `services.tsv`'s conservative rule:
        // touch is true, webview/widgets are false, everything else false.
        let mut t = Self {
            features: Vec::new(),
        };
        // `android.software.webview` is deliberately absent from this static
        // table: it is not a device constant but follows from whether the
        // session has a WebView provider package installed (`PmsState::
        // has_system_feature`, ADR-0031).
        for (name, enabled, version) in [
            ("android.hardware.touchscreen", true, 0),
            ("android.hardware.touchscreen.multitouch", true, 0),
            ("android.hardware.touchscreen.multitouch.distinct", true, 0),
            ("android.hardware.faketouch", true, 0),
            ("android.hardware.screen.portrait", true, 0),
            ("android.hardware.ram.normal", true, 0),
            ("android.hardware.location", true, 0),
            ("android.hardware.location.gps", true, 0),
            ("android.hardware.location.network", true, 0),
            ("android.hardware.bluetooth", true, 0),
            ("android.hardware.type.watch", false, 0),
            (
                "android.hardware.vulkan.level",
                false,
                VULKAN_HARDWARE_LEVEL,
            ),
            (
                "android.hardware.vulkan.version",
                false,
                VULKAN_HARDWARE_VERSION,
            ),
            ("android.software.companion_device_setup", false, 0),
            ("android.software.picture_in_picture", false, 0),
            ("android.software.app_widgets", false, 0),
            ("android.software.input_methods", false, 0),
            ("android.software.autofill", true, 0),
        ] {
            t.features.push((name.into(), enabled, version));
        }
        t
    }
}

impl FeatureTable {
    /// Answer `hasSystemFeature`.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.has_version(name, 0)
    }

    #[must_use]
    pub fn has_version(&self, name: &str, version: i32) -> bool {
        self.features
            .iter()
            .find(|(n, _, _)| n == name)
            .is_some_and(|(_, enabled, feature_version)| *enabled && *feature_version >= version)
    }

    /// Every feature the table declares, in declaration order.
    ///
    /// `android.software.webview` is not in the table: its answer is a package
    /// fact ([`PmsState::has_system_feature`]), so it never appears here.
    #[must_use]
    pub fn declared(&self) -> Vec<(&str, bool, i32)> {
        self.features
            .iter()
            .map(|(name, enabled, version)| (name.as_str(), *enabled, *version))
            .collect()
    }

    /// Override a feature (test/scenario hook).
    pub fn set(&mut self, name: impl Into<String>, enabled: bool) {
        let name = name.into();
        if let Some(slot) = self.features.iter_mut().find(|(n, _, _)| *n == name) {
            slot.1 = enabled;
        } else {
            self.features.push((name, enabled, 0));
        }
    }

    /// All names and answers.
    #[must_use]
    pub fn entries(&self) -> &[(String, bool, i32)] {
        &self.features
    }
}

// ------------------------------------------------------------ manifest labels

/// A `PackageItemInfo` label exactly as `PackageParser` stores it.
///
/// The framework never resolves a label to text at install time: it keeps the
/// two fields `PackageItemInfo.loadLabel` reads — `nonLocalizedLabel` for a
/// literal `android:label` string and `labelRes` for `android:label="@string/x"
/// (the two are mutually exclusive; `labelRes` is 0 when a literal was given).
/// Stock `ActivityThread.performLaunchActivity` then calls
/// `r.activityInfo.loadLabel(pm)` for the window title, which walks
/// activity label -> application label -> component name. A guest that leaves
/// both fields unset therefore shows the component FQN as the ActionBar title.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelSpec {
    /// `PackageItemInfo.labelRes` (0 = no resource label).
    pub res: i32,
    /// `PackageItemInfo.nonLocalizedLabel` (a literal `android:label` value).
    pub literal: Option<String>,
}

impl LabelSpec {
    /// `ParsingPackageUtils.parseBaseApplication`/`parseActivity` semantics:
    /// a literal string wins and clears the resource id; otherwise the
    /// resource reference is kept; neither leaves both unset.
    #[must_use]
    pub fn from_parts(literal: Option<&String>, res: Option<u32>) -> Self {
        match (literal, res) {
            (Some(text), _) => Self {
                res: 0,
                literal: Some(text.clone()),
            },
            (None, Some(id)) => Self {
                res: id as i32,
                literal: None,
            },
            (None, None) => Self::default(),
        }
    }

    /// True when the component has no label of its own, so `loadLabel` falls
    /// through to `applicationInfo.loadLabel(pm)`.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        self.res == 0 && self.literal.is_none()
    }
}

/// `PackageParser`'s label values for an APK: the application plus every
/// declared activity (fully-qualified class name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestLabels {
    /// `<application android:label>`.
    pub application: LabelSpec,
    /// `(fully-qualified activity class, <activity android:label>)`, declaration
    /// order. An activity without its own label has an unset [`LabelSpec`].
    pub activities: Vec<(String, LabelSpec)>,
}

impl ManifestLabels {
    /// The label spec for a fully-qualified activity name, or an unset spec when
    /// the APK does not declare it (stock falls back to the application label).
    #[must_use]
    pub fn activity(&self, fq_name: &str) -> LabelSpec {
        self.activities
            .iter()
            .find(|(name, _)| name == fq_name)
            .map(|(_, spec)| spec.clone())
            .unwrap_or_default()
    }
}

/// Read the label specs `PackageParser` would write into `ApplicationInfo` and
/// `ActivityInfo` for an APK. The manifest is the same one [`PmsState`] installs.
///
/// Served from [`crate::apk_facts`], so a launch that also resolves the launcher
/// does not open the APK again.
pub fn manifest_labels(apk: impl AsRef<Path>) -> Result<ManifestLabels> {
    let path = apk.as_ref();
    let facts = crate::apk_facts::launch_facts(path)
        .map_err(|e| ServiceError::Internal(format!("open {}: {e}", path.display())))?;
    facts.labels.clone().map_err(ServiceError::Internal)
}

/// The label values of an already-parsed manifest (see [`manifest_labels`]).
pub(crate) fn labels_from_manifest(manifest: &acos_apk::manifest::Manifest) -> ManifestLabels {
    let application = LabelSpec::from_parts(
        manifest.application.label.as_ref(),
        manifest.application.label_ref,
    );
    let activities = manifest
        .activities
        .iter()
        .map(|c| {
            (
                acos_apk::manifest::fq_name(&manifest.package, &c.name),
                LabelSpec::from_parts(c.label.as_ref(), c.label_ref),
            )
        })
        .collect();
    ManifestLabels {
        application,
        activities,
    }
}

/// `SigningDetails.SignatureSchemeVersion` for the strongest scheme the APK
/// carries (`SIGNING_BLOCK_V3` = 3, `SIGNING_BLOCK_V2` = 2, `JAR` = 1,
/// `UNKNOWN` = 0). v3.1 is a v3-family block.
fn signature_scheme_version(signing: &acos_apk::SigningInfo) -> i32 {
    if signing.v3 || signing.v3_1 {
        3
    } else if signing.v2 {
        2
    } else if signing.v1 {
        1
    } else {
        0
    }
}

/// One installed app widget provider derived from a receiver declaration and
/// its `android.appwidget.provider` XML resource.
#[derive(Debug, Clone, PartialEq)]
pub struct WidgetProvider {
    /// Package that declares the provider.
    pub package: String,
    /// Fully-qualified receiver class name.
    pub component: String,
    /// `AppWidgetProviderInfo.widgetCategory`, used by the profile query filter.
    pub category: i32,
    /// The encoded `android.appwidget.AppWidgetProviderInfo`.
    pub info: Parcelable,
}

/// One installed package: everything PMS knows about it.
///
/// A session installs the app under test (`primary`) plus any extra APK given
/// at launch, and the packages baked into the image. AOSP gives every package
/// its own uid (`PackageManagerService` allocates one per package unless a
/// shared `android:sharedUserId` says otherwise), so the uid lives on the
/// record.
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledPackage {
    /// The application record (`ApplicationInfo` source).
    pub app: AppInfo,
    /// The package record (activities, version, ...).
    pub package: PackageInfo,
    /// Declared content providers (`<provider>` + `android:authorities`).
    pub providers: Vec<ProviderInfo>,
    /// Declared services (`<service>`).
    pub services: Vec<ServiceInfo>,
    pub app_enabled: bool,
    /// Granted permissions (manifest + install `-g`).
    pub granted_permissions: Vec<String>,
    /// `<permission>` elements the package declares itself (SYSUI3B): the
    /// `PermissionInfo` an `IPermissionManager.getPermissionInfo` for a custom
    /// permission answers comes from here.
    pub declared_permissions: Vec<DeclaredPermission>,
    /// installer package (null = side-loaded).
    pub installer_package: Option<String>,
    /// initiating package recorded by `InstallSourceInfo`.
    pub initiating_package: Option<String>,
    /// `PackageInstaller.PACKAGE_SOURCE_*` recorded on install.
    pub package_source: i32,
    /// `<queries><package android:name="..."/>` declarations.
    pub queries_packages: Vec<String>,
    /// `<queries><intent>...</intent>` declarations.
    pub queries_intents: Vec<acos_apk::manifest::IntentFilter>,
    /// `<queries><provider android:authorities="..."/>` declarations.
    pub queries_providers: Vec<String>,
    /// `android:forceQueryable` on `<application>` or set by installer.
    pub force_queryable: bool,
    /// `android:versionCodeMajor` for full 64-bit longVersionCode comparisons.
    pub version_code_major: i32,
    /// `sourceDir` the state was built from.
    pub apk_path: PathBuf,
    /// Host paths of installed split APKs in AOSP sorted order.
    pub split_apk_paths: Vec<PathBuf>,
    /// SHA-256 of the exact APK bytes used to build this record. Set only for
    /// the microG package names ([`crate::modules::gms::is_microg_package`]),
    /// whose identity checks are the only consumer: hashing every APK slows
    /// each launch in proportion to APK size. `None` never matches a verified
    /// identity, so those checks fail closed.
    pub file_sha256: Option<[u8; 32]>,
    /// The reduced manifest (`ams::PackageRecord`): the intent filters the
    /// package declared. `queryIntentActivities`/`resolveIntent` match against
    /// this table, the same one ATMS resolves `startActivity` with.
    pub manifest: crate::ams::PackageRecord,
    /// Declared `<instrumentation>` elements.
    pub instrumentations: Vec<acos_apk::manifest::Instrumentation>,
    /// App widget providers declared by manifest receivers with
    /// `android.appwidget.action.APPWIDGET_UPDATE` and the
    /// `android.appwidget.provider` metadata resource.
    pub widget_providers: Vec<WidgetProvider>,
}

impl InstalledPackage {
    /// `InstrumentationInfo` as `PackageInfoUtils.generateInstrumentationInfo`
    /// fills it from the test package's own record.
    #[must_use]
    pub fn instrumentation_info(
        &self,
        declared: &acos_apk::manifest::Instrumentation,
    ) -> Parcelable {
        let app = &self.app;
        let text = |value: &str| Value::Str8(Some(value.to_string()));
        Parcelable::ordered(
            "android.content.pm.InstrumentationInfo",
            vec![
                text(&declared.name),
                text(&app.package_name),
                Value::Int(0),     // labelRes
                Value::Str8(None), // nonLocalizedLabel
                Value::Int(0),     // icon
                Value::Int(0),     // logo
                Value::Bundle(None),
                Value::Int(0),      // banner
                Value::Int(-10000), // showUserIcon (UserHandle.USER_NULL)
                text(&declared.target_package),
                Value::Str8(declared.target_processes.clone()),
                text(&app.source_dir),
                text(&app.public_source_dir),
                Value::StringArray(strings(&app.split_names)),
                Value::StringArray(strings(&app.split_source_dirs)),
                Value::StringArray(strings(&app.split_public_source_dirs)),
                match &app.split_dependencies {
                    Some(deps) => Value::SparseIntArray(Some(deps.clone())),
                    None => Value::Skipped,
                },
                text(&app.data_dir),
                text(&app.data_dir),
                text(&app.data_dir),
                Value::Str8(None),
                Value::Str8(None),
                text(&app.native_library_dir),
                Value::Str8(None),
                Value::Int(i32::from(declared.handle_profiling)),
                Value::Int(i32::from(declared.functional_test)),
            ],
        )
    }

    /// Build one package record from an APK that is already open. `uid` is the
    /// package's own uid (`PackageManagerService` allocates one per package).
    pub fn from_opened(path: impl AsRef<Path>, apk: &acos_apk::Apk, uid: i32) -> Result<Self> {
        Self::from_opened_with_splits(path, apk, &[], uid)
    }

    /// Build one package record from a base APK and zero or more split APKs.
    pub fn from_opened_with_splits(
        path: impl AsRef<Path>,
        apk: &acos_apk::Apk,
        splits: &[(PathBuf, &acos_apk::Apk, Option<String>)],
        uid: i32,
    ) -> Result<Self> {
        Self::from_opened_with_splits_policy(
            path,
            apk,
            splits,
            uid,
            &acos_apk::AbiPolicy::x86_64_only(),
        )
    }

    /// [`Self::from_opened_with_splits`] under the session's resolved ABI policy.
    pub fn from_opened_with_splits_policy(
        path: impl AsRef<Path>,
        apk: &acos_apk::Apk,
        splits: &[(PathBuf, &acos_apk::Apk, Option<String>)],
        uid: i32,
        policy: &acos_apk::AbiPolicy,
    ) -> Result<Self> {
        let path = path.as_ref();
        let manifest = apk
            .manifest()
            .map_err(|e| ServiceError::Internal(format!("manifest: {e}")))?;
        acos_apk::validate_package_name(&manifest.package).map_err(|e| {
            ServiceError::Internal(format!("Invalid manifest package: {e}"))
        })?;
        if let Some(split) = manifest.split.as_deref() {
            acos_apk::validate_split_name(split).map_err(|e| {
                ServiceError::Internal(format!("Invalid manifest split: {e}"))
            })?;
        }
        let file_sha256 = crate::modules::gms::is_microg_package(&manifest.package)
            .then(|| Sha256::digest(apk.raw_bytes()).into());
        let mut app = AppInfo::from_manifest(&manifest, path, uid);
        let mut package_abis: std::collections::BTreeSet<String> = apk
            .native_libs
            .iter()
            .filter(|(_, libs)| !libs.is_empty())
            .map(|(abi, _)| abi.clone())
            .collect();

        let mut split_entries: Vec<(PathBuf, &acos_apk::Apk, Option<String>, acos_apk::Manifest)> =
            Vec::with_capacity(splits.len());
        for (split_path, split_apk, guest_override) in splits {
            let split_manifest = split_apk
                .manifest()
                .map_err(|e| ServiceError::Internal(format!("split manifest {}: {e}", split_path.display())))?;
            acos_apk::validate_package_name(&split_manifest.package).map_err(|e| {
                ServiceError::Internal(format!("Invalid manifest package: {e}"))
            })?;
            if let Some(split) = split_manifest.split.as_deref() {
                acos_apk::validate_split_name(split).map_err(|e| {
                    ServiceError::Internal(format!("Invalid manifest split: {e}"))
                })?;
            }
            package_abis.extend(
                split_apk
                    .native_libs
                    .iter()
                    .filter(|(_, libs)| !libs.is_empty())
                    .map(|(abi, _)| abi.clone()),
            );
            split_entries.push((
                split_path.clone(),
                *split_apk,
                guest_override.clone(),
                split_manifest,
            ));
        }
        split_entries.sort_by(|a, b| {
            let an = a.3.split.as_deref().unwrap_or("");
            let bn = b.3.split.as_deref().unwrap_or("");
            an.encode_utf16().cmp(bn.encode_utf16())
        });

        let package_abi_list: Vec<String> = package_abis.into_iter().collect();
        if let Some(selected_abi) = policy.select(&package_abi_list) {
            app.primary_cpu_abi = Some(selected_abi);
        }

        let mut split_names = Vec::with_capacity(split_entries.len());
        let mut split_source_dirs = Vec::with_capacity(split_entries.len());
        let mut split_revision_codes = Vec::with_capacity(split_entries.len());
        let mut split_class_loader_names: Vec<Option<String>> =
            Vec::with_capacity(split_entries.len());
        let mut split_infos_for_deps = Vec::with_capacity(split_entries.len());
        let mut split_apk_paths = Vec::with_capacity(split_entries.len());

        for (split_path, _, guest_override, split_manifest) in &split_entries {
            let sname = split_manifest.split.clone().unwrap_or_default();
            let dir = guest_override
                .clone()
                .unwrap_or_else(|| split_path.to_string_lossy().into_owned());
            split_names.push(sname.clone());
            split_source_dirs.push(dir);
            split_revision_codes.push(split_manifest.revision_code);
            split_class_loader_names.push(split_manifest.application.class_loader_name.clone());
            split_infos_for_deps.push(acos_apk::SplitInfo {
                path: split_path.clone(),
                split_name: sname,
                revision_code: split_manifest.revision_code,
                is_feature_split: split_manifest.is_feature_split,
                config_for_split: split_manifest.config_for_split.clone(),
                uses_split_names: split_manifest.uses_split_names.clone(),
                class_loader_name: split_manifest.application.class_loader_name.clone(),
            });
            split_apk_paths.push(split_path.clone());
        }

        if !split_names.is_empty() {
            app.split_names = split_names.clone();
            app.split_public_source_dirs = split_source_dirs.clone();
            app.split_source_dirs = split_source_dirs;
            app.split_class_loader_names = Some(split_class_loader_names);
            if manifest.isolated_splits {
                let deps = acos_apk::build_split_dependencies(&split_infos_for_deps)
                    .map_err(|e| ServiceError::Internal(format!("split dependencies: {e}")))?;
                app.split_dependencies = Some(deps);
            }
        }

        let mut merged_manifest = manifest.clone();
        for (_, _, _, split_manifest) in &split_entries {
            for p in &split_manifest.uses_permissions {
                if !merged_manifest
                    .uses_permissions
                    .iter()
                    .any(|existing| existing.name == p.name)
                {
                    merged_manifest.uses_permissions.push(p.clone());
                }
            }
            for p in &split_manifest.permissions {
                if !merged_manifest
                    .permissions
                    .iter()
                    .any(|existing| existing.name == p.name)
                {
                    merged_manifest.permissions.push(p.clone());
                }
            }
            for md in &split_manifest.application.meta_data {
                if !merged_manifest
                    .application
                    .meta_data
                    .iter()
                    .any(|existing| existing.name == md.name)
                {
                    merged_manifest.application.meta_data.push(md.clone());
                }
            }
            for c in &split_manifest.activities {
                if !merged_manifest.activities.iter().any(|e| e.name == c.name) {
                    merged_manifest.activities.push(c.clone());
                }
            }
            for c in &split_manifest.services {
                if !merged_manifest.services.iter().any(|e| e.name == c.name) {
                    merged_manifest.services.push(c.clone());
                }
            }
            for c in &split_manifest.receivers {
                if !merged_manifest.receivers.iter().any(|e| e.name == c.name) {
                    merged_manifest.receivers.push(c.clone());
                }
            }
            for c in &split_manifest.providers {
                if !merged_manifest.providers.iter().any(|e| e.name == c.name) {
                    merged_manifest.providers.push(c.clone());
                }
            }
            for lib in &split_manifest.uses_libraries {
                acos_apk::manifest::UsesLibrary::declare(
                    &mut merged_manifest.uses_libraries,
                    lib.name.clone(),
                    lib.required,
                );
            }
            for lib in &split_manifest.uses_native_libraries {
                acos_apk::manifest::UsesLibrary::declare(
                    &mut merged_manifest.uses_native_libraries,
                    lib.name.clone(),
                    lib.required,
                );
            }
        }
        app.meta_data = merged_manifest.application.meta_data.clone();
        let resolved_libraries = crate::shared_libraries::resolve_for_manifest(&merged_manifest, false)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        app.shared_library_files = resolved_libraries.files;
        app.shared_library_infos = resolved_libraries.infos;

        let mut widget_providers =
            crate::extras::app_widget_providers_from_apk(&manifest, apk, &app);
        for (_, split_apk, _, split_manifest) in &split_entries {
            widget_providers.extend(crate::extras::app_widget_providers_from_apk(
                split_manifest,
                split_apk,
                &app,
            ));
        }

        let pip_activities: std::collections::BTreeSet<String> = merged_manifest
            .activities
            .iter()
            .filter(|c| c.supports_picture_in_picture == Some(true))
            .map(|c| acos_apk::manifest::fq_name(&merged_manifest.package, &c.name))
            .collect();
        let activities: Vec<ActivityInfo> = merged_manifest
            .activities
            .iter()
            .map(|c| {
                let label = LabelSpec::from_parts(c.label.as_ref(), c.label_ref);
                let mut info_flags = 0x200;
                if c.exclude_from_recents == Some(true) {
                    info_flags |= 0x0020;
                }
                if c.no_history == Some(true) {
                    info_flags |= 0x0080;
                }
                let supports_pip = c.supports_picture_in_picture == Some(true)
                    || c.target_activity.as_deref().is_some_and(|target| {
                        pip_activities.contains(&acos_apk::manifest::fq_name(
                            &merged_manifest.package,
                            target,
                        ))
                    });
                if supports_pip {
                    info_flags |= 0x0040_0000;
                }
                ActivityInfo {
                    name: acos_apk::manifest::fq_name(&merged_manifest.package, &c.name),
                    package_name: merged_manifest.package.clone(),
                    launch_mode: launch_mode_code(c.launch_mode.as_deref()),
                    document_launch_mode: c.document_launch_mode.unwrap_or(0),
                    max_recents: c.max_recents.unwrap_or(0),
                    flags: info_flags,
                    theme: c.theme.unwrap_or(0) as i32,
                    label_res: label.res,
                    non_localized_label: label.literal,
                    exported: c.exported.unwrap_or(false),
                    parent_activity_name: c.parent_activity_name.clone().unwrap_or_default(),
                    meta_data: c.meta_data.clone(),
                    declared: ActivityDeclaration::from_manifest(c, &merged_manifest),
                }
            })
            .collect();
        let receivers: Vec<ActivityInfo> = merged_manifest
            .receivers
            .iter()
            .map(|c| ActivityInfo {
                name: acos_apk::manifest::fq_name(&merged_manifest.package, &c.name),
                package_name: merged_manifest.package.clone(),
                launch_mode: 0,
                document_launch_mode: 0,
                max_recents: 0,
                flags: 0,
                theme: 0,
                label_res: 0,
                non_localized_label: None,
                exported: c.exported.unwrap_or(false),
                parent_activity_name: String::new(),
                meta_data: c.meta_data.clone(),
                declared: ActivityDeclaration {
                    permission: c.permission.clone(),
                    split_name: c.split_name.clone(),
                    ..Default::default()
                },
            })
            .collect();
        let requested_permissions: Vec<String> = merged_manifest
            .uses_permissions
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let provider_package = merged_manifest.package.clone();
        let mut providers: Vec<ProviderInfo> = Vec::new();
        for c in &merged_manifest.providers {
            let name = acos_apk::manifest::fq_name(&provider_package, &c.name);
            let process = resolve_process_name(&provider_package, c.process.as_deref());
            let read_permission = c
                .read_permission
                .clone()
                .or_else(|| c.permission.clone())
                .unwrap_or_default();
            let write_permission = c
                .write_permission
                .clone()
                .or_else(|| c.permission.clone())
                .unwrap_or_default();
            let exported = c.exported.unwrap_or(false);
            for authority in &c.authorities {
                providers.push(ProviderInfo {
                    name: name.clone(),
                    package_name: provider_package.clone(),
                    authority: authority.clone(),
                    process_name: process.clone(),
                    read_permission: read_permission.clone(),
                    write_permission: write_permission.clone(),
                    exported,
                    grant_uri_permissions: c.grant_uri_permissions.unwrap_or(false),
                    init_order: c.init_order.unwrap_or(0),
                    meta_data: c.meta_data.clone(),
                });
            }
        }
        providers.sort_by(|a, b| b.init_order.cmp(&a.init_order));
        let app_enabled = merged_manifest.application.enabled.unwrap_or(true);
        let services: Vec<ServiceInfo> = merged_manifest
            .services
            .iter()
            .map(|c| {
                let name = acos_apk::manifest::fq_name(&merged_manifest.package, &c.name);
                let process = resolve_process_name(&merged_manifest.package, c.process.as_deref());
                ServiceInfo {
                    name,
                    package_name: merged_manifest.package.clone(),
                    process_name: process,
                    permission: c.permission.clone().unwrap_or_default(),
                    exported: c.exported.unwrap_or(false),
                    enabled: c.enabled.unwrap_or(true),
                    flags: if c.isolated_process.unwrap_or(false) {
                        FLAG_ISOLATED_PROCESS
                    } else {
                        0
                    },
                    foreground_service_type: c.foreground_service_type.unwrap_or(0),
                    meta_data: c.meta_data.clone(),
                }
            })
            .collect();
        let granted_permissions: Vec<String> = if is_application_uid(uid as u32) {
            requested_permissions
                .iter()
                .filter(|p| {
                    crate::permissions::PermissionStore::is_install_time_grantable_with_declared(
                        p,
                        &merged_manifest.permissions,
                    )
                })
                .cloned()
                .collect()
        } else {
            requested_permissions
                .iter()
                .filter(|p| *p != crate::modules::gms::SEND_PERMISSION)
                .cloned()
                .collect()
        };
        let version_code = merged_manifest.version_code.unwrap_or(1) as i32;
        let version_code_major = merged_manifest.version_code_major.unwrap_or(0);
        let version_name = merged_manifest
            .version_name
            .clone()
            .unwrap_or_else(|| "1.0".into());
        let package = PackageInfo {
            package_name: app.package_name.clone(),
            split_names,
            version_code,
            version_name,
            base_revision_code: manifest.revision_code,
            split_revision_codes,
            application: app.clone(),
            activities,
            receivers,
            services: services.clone(),
            providers: providers.clone(),
            requested_permissions: requested_permissions.clone(),
            first_install_time: 0,
            last_update_time: 0,
            signatures: apk.signing_certificates.clone(),
            signature_scheme: signature_scheme_version(&apk.signing),
        };
        let mut ams_record = crate::ams::PackageRecord::from_manifest(&manifest, uid);
        for (_, _, _, split_manifest) in &split_entries {
            ams_record.merge_split_manifest(split_manifest);
        }
        Ok(Self {
            app,
            package,
            providers,
            services,
            app_enabled,
            granted_permissions,
            declared_permissions: merged_manifest.permissions.clone(),
            installer_package: None,
            initiating_package: None,
            package_source: 0,
            queries_packages: merged_manifest.queries_packages.clone(),
            queries_intents: merged_manifest.queries_intents.clone(),
            queries_providers: merged_manifest.queries_providers.clone(),
            force_queryable: merged_manifest.force_queryable,
            version_code_major,
            apk_path: path.to_path_buf(),
            split_apk_paths,
            file_sha256,
            manifest: ams_record,
            instrumentations: merged_manifest.instrumentations.clone(),
            widget_providers,
        })
    }

    /// Set the package's allocated uid on every copy of the record.
    pub fn rebind_uid(&mut self, uid: i32) {
        self.app.uid = uid;
        self.package.application.uid = uid;
        self.manifest.uid = uid;
    }

    /// Build the synthetic host-owned package record (`com.google.android.gms`).
    ///
    /// The record carries the synthetic manifest's service declaration, the
    /// SEND permission request and grant, no APK path and no signatures.
    pub fn from_synthetic_manifest(
        manifest: &acos_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<Self> {
        let path = Path::new("");
        let app = AppInfo::from_manifest(manifest, path, uid);
        let requested_permissions: Vec<String> = manifest
            .uses_permissions
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let services: Vec<ServiceInfo> = manifest
            .services
            .iter()
            .map(|c| {
                let name = acos_apk::manifest::fq_name(&manifest.package, &c.name);
                let process = resolve_process_name(&manifest.package, c.process.as_deref());
                ServiceInfo {
                    name,
                    package_name: manifest.package.clone(),
                    process_name: process,
                    permission: c.permission.clone().unwrap_or_default(),
                    exported: c.exported.unwrap_or(false),
                    enabled: c.enabled.unwrap_or(true),
                    flags: if c.isolated_process.unwrap_or(false) {
                        FLAG_ISOLATED_PROCESS
                    } else {
                        0
                    },
                    foreground_service_type: c.foreground_service_type.unwrap_or(0),
                    meta_data: c.meta_data.clone(),
                }
            })
            .collect();
        let version_code = manifest.version_code.unwrap_or(1) as i32;
        let version_name = manifest
            .version_name
            .clone()
            .unwrap_or_else(|| "1.0".into());
        let package = PackageInfo {
            package_name: app.package_name.clone(),
            split_names: Vec::new(),
            version_code,
            version_name,
            base_revision_code: 0,
            split_revision_codes: Vec::new(),
            application: app.clone(),
            activities: Vec::new(),
            receivers: Vec::new(),
            services: services.clone(),
            providers: Vec::new(),
            requested_permissions: requested_permissions.clone(),
            first_install_time: 0,
            last_update_time: 0,
            signatures: Vec::new(),
            signature_scheme: 0,
        };
        Ok(Self {
            app,
            package,
            providers: Vec::new(),
            services,
            app_enabled: manifest.application.enabled.unwrap_or(true),
            granted_permissions: requested_permissions,
            declared_permissions: manifest.permissions.clone(),
            installer_package: None,
            initiating_package: None,
            package_source: 0,
            queries_packages: manifest.queries_packages.clone(),
            queries_intents: manifest.queries_intents.clone(),
            queries_providers: manifest.queries_providers.clone(),
            force_queryable: manifest.force_queryable,
            version_code_major: manifest.version_code_major.unwrap_or(0),
            apk_path: PathBuf::new(),
            split_apk_paths: Vec::new(),
            file_sha256: None,
            manifest: crate::ams::PackageRecord::from_manifest(manifest, uid),
            instrumentations: Vec::new(),
            widget_providers: Vec::new(),
        })
    }

    /// Publish `guest` as this package's `sourceDir`/`publicSourceDir`.
    ///
    /// The record is built from the host file, but every
    /// `ApplicationInfo`/`PackageInfo` reply must name the path the caller can
    /// open. Both copies of the record (`app` and `package.application`) are
    /// updated: the parcelable hierarchy nests the second one in every
    /// `ComponentInfo` reply.
    pub fn set_guest_apk_path(&mut self, guest: &str) {
        for app in [&mut self.app, &mut self.package.application] {
            app.source_dir = guest.to_string();
            app.public_source_dir = guest.to_string();
        }
        for provider in &mut self.widget_providers {
            rewrite_widget_provider_app_paths(&mut provider.info, Some(guest), None, None);
        }
    }

    /// Publish `guest` as the installed package's `nativeLibraryDir`.
    ///
    /// MPROC1: an extra APK's libraries are installed into a **per-package**
    /// guest tree (`/data/app-lib-extra/<package>/<abi>`), so two packages that
    /// ship a library with the same name can never shadow each other. The path
    /// is the one `LoadedApk` puts on the class loader's native search path,
    /// exactly as for the launched package.
    pub fn set_guest_native_lib_dir(&mut self, guest: &str) {
        for app in [&mut self.app, &mut self.package.application] {
            app.native_library_dir = guest.to_string();
        }
        for provider in &mut self.widget_providers {
            rewrite_widget_provider_app_paths(&mut provider.info, None, Some(guest), None);
        }
    }

    pub fn set_guest_native_layout(&mut self, layout: &crate::native_libs::NativeLibLayout) {
        for app in [&mut self.app, &mut self.package.application] {
            app.primary_cpu_abi = layout.primary_cpu_abi.clone();
            app.secondary_cpu_abi = None;
            app.native_library_dir = layout.native_dir.clone();
            app.secondary_native_library_dir = None;
            app.native_library_root_dir = Some(layout.root_dir.clone());
            app.native_library_root_requires_isa = layout.requires_isa();
        }
        for provider in &mut self.widget_providers {
            rewrite_widget_provider_app_paths(&mut provider.info, None, None, Some(layout));
        }
    }

    /// Publish guest paths for every split APK on both `app` and `package.application`.
    pub fn set_guest_split_apk_paths(&mut self, guest_splits: &[String]) {
        for app in [&mut self.app, &mut self.package.application] {
            app.split_source_dirs = guest_splits.to_vec();
            app.split_public_source_dirs = guest_splits.to_vec();
        }
    }
}

fn rewrite_widget_provider_app_paths(
    info: &mut Parcelable,
    guest_source: Option<&str>,
    guest_native: Option<&str>,
    layout: Option<&crate::native_libs::NativeLibLayout>,
) {
    let Parcelable::Ordered { values, .. } = info else {
        return;
    };
    let Some(Value::TypedObject(activity)) = values.get_mut(20) else {
        return;
    };
    let Parcelable::Ordered {
        values: activity_values,
        ..
    } = activity
    else {
        return;
    };
    let Some(application) = activity_values.get_mut(9) else {
        return;
    };
    let app = match application {
        Value::Parcelable(app) | Value::TypedObject(app) | Value::NamedParcelable(app) => app,
        _ => return,
    };
    let Parcelable::Ordered {
        values: app_values, ..
    } = app
    else {
        return;
    };
    if let Some(source) = guest_source {
        for index in [22, 23, 24, 25] {
            if let Some(Value::Str8(slot)) = app_values.get_mut(index) {
                *slot = Some(source.to_string());
            }
        }
    }
    if let Some(native) = guest_native {
        if let Some(Value::Str8(slot)) = app_values.get_mut(30) {
            *slot = Some(native.to_string());
        }
    }
    if let Some(layout) = layout {
        if let Some(slot) = app_values.get_mut(30) {
            *slot = Value::Str8(Some(layout.native_dir.clone()));
        }
        if let Some(slot) = app_values.get_mut(31) {
            *slot = Value::Str8(None);
        }
        if let Some(slot) = app_values.get_mut(32) {
            *slot = Value::Str8(Some(layout.root_dir.clone()));
        }
        if let Some(slot) = app_values.get_mut(33) {
            *slot = Value::Int(i32::from(layout.requires_isa()));
        }
        if let Some(slot) = app_values.get_mut(34) {
            *slot = Value::Str8(layout.primary_cpu_abi.clone());
        }
        if let Some(slot) = app_values.get_mut(35) {
            *slot = Value::Str8(None);
        }
    }
}

/// Require an already-installed package record to carry the exact verified
/// microG identity: same exact APK bytes recorded at install, same single
/// stored signing certificate, and same UID. A reopened file at the old path
/// must never authorize a different installed record.
fn verify_installed_microg_record(
    record: &InstalledPackage,
    verified: &MicrogVerifiedPackage,
) -> std::result::Result<(), String> {
    if record.app.uid != verified.uid {
        return Err(format!(
            "microG package {} uid changed before activation (installed {} != verified {})",
            verified.package, record.app.uid, verified.uid
        ));
    }
    if record.file_sha256 != Some(verified.file_sha256) {
        return Err(format!(
            "installed microG APK {} record bytes do not match verified identity (sha256 {} != {})",
            verified.package,
            record
                .file_sha256
                .map_or_else(|| "none".to_string(), |digest| crate::modules::gms::hex_encode(&digest)),
            crate::modules::gms::hex_encode(&verified.file_sha256)
        ));
    }
    match record.package.signatures.as_slice() {
        [certificate] => {
            let digest: [u8; 32] = Sha256::digest(certificate).into();
            if digest != verified.signer_sha256 {
                return Err(format!(
                    "installed microG APK {} stored certificate does not match verified signer (sha256 {} != {})",
                    verified.package,
                    crate::modules::gms::hex_encode(&digest),
                    crate::modules::gms::hex_encode(&verified.signer_sha256)
                ));
            }
        }
        signatures => {
            return Err(format!(
                "installed microG APK {} must carry one stored certificate, found {}",
                verified.package,
                signatures.len()
            ));
        }
    }
    Ok(())
}

/// One microG APK verified against the pinned release identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrogVerifiedPackage {
    pub package: String,
    pub uid: i32,
    pub file_sha256: [u8; 32],
    pub signer_sha256: [u8; 32],
    pub location_permissions: Vec<String>,
    pub broker_permissions: Vec<String>,
}

/// Staged microG pair whose exact bytes must be installed before activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrogPending {
    pub identities: Vec<crate::modules::gms::MicrogApkIdentity>,
    pub verified: Vec<MicrogVerifiedPackage>,
}

/// Active microG identity verification and the grants it added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrogActivation {
    pub packages: Vec<MicrogVerifiedPackage>,
    /// Prior location-permission grant state per package, restored on detach.
    pub prior_location_grants: Vec<(String, Vec<String>)>,
}

/// `PackageManagerService.PLATFORM_PACKAGE_NAME`.
pub const PLATFORM_PACKAGE: &str = "android";
/// The guest path of the platform package (`ApplicationInfo.sourceDir`).
const PLATFORM_GUEST_APK: &str = "/system/framework/framework-res.apk";
const PLATFORM_HOST_APK: &str = ".cache/boot/android-34/framework-res.apk";
const FLAG_SYSTEM: i32 = 1;
const FLAG_USES_CLEARTEXT_TRAFFIC: i32 = 1 << 27;
const PRIVATE_FLAG_PRIVILEGED: i32 = 1 << 3;
/// `ApplicationInfo.PRIVATE_FLAG_REQUEST_LEGACY_EXTERNAL_STORAGE`.
const PRIVATE_FLAG_REQUEST_LEGACY_EXTERNAL_STORAGE: i32 = 1 << 29;
const PRIVATE_FLAG_SIGNED_WITH_PLATFORM_KEY: i32 = 1 << 20;
/// The package that hosts the `android.ext.shared` system library.
pub const EXT_SERVICES_PACKAGE: &str = "com.google.android.ext.services";
/// The platform package installer component package.
pub const PACKAGE_INSTALLER_PACKAGE: &str = "com.android.packageinstaller";
/// The shell package (`Shell.apk` on an Android image).
pub const SHELL_PACKAGE: &str = "com.android.shell";
/// The built-in DownloadProvider package.
pub const DOWNLOADS_PACKAGE: &str = "com.android.providers.downloads";
const PACKAGE_INSTALLER_CLASS: &str = "com.android.packageinstaller.InstallStart";
const ACTION_INSTALL_PACKAGE: &str = "android.intent.action.INSTALL_PACKAGE";
const CATEGORY_DEFAULT: &str = "android.intent.category.DEFAULT";
const PACKAGE_MIME_TYPE: &str = "application/vnd.android.package-archive";
/// `PackageManager.MATCH_SYSTEM_ONLY`.
const MATCH_SYSTEM_ONLY: i64 = 0x0010_0000;

fn synthetic_system_record(package: &str, uid: i32, privileged: bool) -> InstalledPackage {
    let mut app = AppInfo::for_package(package, uid, package);
    app.flags = FLAG_SYSTEM;
    if privileged {
        app.private_flags |= PRIVATE_FLAG_PRIVILEGED;
    }
    let source = if privileged {
        format!("/system/priv-app/{package}/{package}.apk")
    } else {
        format!("/system/app/{package}/{package}.apk")
    };
    app.source_dir = source.clone();
    app.public_source_dir = source;
    let package_info = PackageInfo {
        package_name: package.to_string(),
        split_names: Vec::new(),
        version_code: 1,
        version_name: "1.0".to_string(),
        base_revision_code: 0,
        split_revision_codes: Vec::new(),
        application: app.clone(),
        activities: Vec::new(),
        receivers: Vec::new(),
        services: Vec::new(),
        providers: Vec::new(),
        requested_permissions: Vec::new(),
        first_install_time: 0,
        last_update_time: 0,
        signatures: Vec::new(),
        signature_scheme: 0,
    };
    InstalledPackage {
        app,
        package: package_info,
        providers: Vec::new(),
        services: Vec::new(),
        app_enabled: true,
        granted_permissions: Vec::new(),
        declared_permissions: Vec::new(),
        installer_package: None,
        initiating_package: None,
        package_source: 0,
        queries_packages: Vec::new(),
        queries_intents: Vec::new(),
        queries_providers: Vec::new(),
        force_queryable: false,
        version_code_major: 0,
        apk_path: PathBuf::new(),
        split_apk_paths: Vec::new(),
        file_sha256: None,
        manifest: crate::ams::PackageRecord {
            package: package.to_string(),
            uid,
            ..crate::ams::PackageRecord::default()
        },
        instrumentations: Vec::new(),
        widget_providers: Vec::new(),
    }
}

fn synthetic_shell_record() -> InstalledPackage {
    let mut record = synthetic_system_record(SHELL_PACKAGE, crate::ams::SHELL_UID as i32, true);
    for app in [&mut record.app, &mut record.package.application] {
        app.source_dir = PLATFORM_GUEST_APK.into();
        app.public_source_dir = PLATFORM_GUEST_APK.into();
    }
    record.package.requested_permissions = crate::shell_permissions::SHELL_PERMISSIONS
        .iter()
        .map(|permission| (*permission).to_string())
        .collect();
    record
}

fn synthetic_installer_record() -> InstalledPackage {
    let mut record = synthetic_system_record(PACKAGE_INSTALLER_PACKAGE, 1000, true);
    let filter = crate::ams::Filter {
        actions: vec![ACTION_INSTALL_PACKAGE.to_string()],
        categories: vec![CATEGORY_DEFAULT.to_string()],
        schemes: vec!["content".to_string(), "file".to_string()],
        mime_types: vec![PACKAGE_MIME_TYPE.to_string()],
        ..crate::ams::Filter::default()
    };
    let declared = crate::ams::DeclaredComponent {
        package: PACKAGE_INSTALLER_PACKAGE.to_string(),
        class: PACKAGE_INSTALLER_CLASS.to_string(),
        exported: true,
        permission: None,
        launch_mode: 0,
        filters: vec![filter],
    };
    let activity = ActivityInfo {
        name: PACKAGE_INSTALLER_CLASS.to_string(),
        package_name: PACKAGE_INSTALLER_PACKAGE.to_string(),
        launch_mode: 0,
        document_launch_mode: 0,
        max_recents: 0,
        flags: 0,
        theme: 0,
        label_res: 0,
        non_localized_label: None,
        exported: true,
        parent_activity_name: String::new(),
        meta_data: Vec::new(),
        declared: ActivityDeclaration::default(),
    };
    record.manifest.activities.push(declared);
    record.package.activities.push(activity);
    record
}

fn synthetic_downloads_record() -> InstalledPackage {
    let mut record = synthetic_system_record(DOWNLOADS_PACKAGE, 1000, true);
    for app in [&mut record.app, &mut record.package.application] {
        app.flags |= FLAG_USES_CLEARTEXT_TRAFFIC;
        app.process_name = crate::download_provider::DOWNLOAD_PROCESS.to_string();
    }
    let provider = ProviderInfo {
        name: crate::download_provider::DOWNLOAD_CLASS.to_string(),
        package_name: DOWNLOADS_PACKAGE.to_string(),
        authority: crate::download_provider::DOWNLOAD_AUTHORITY.to_string(),
        process_name: crate::download_provider::DOWNLOAD_PROCESS.to_string(),
        read_permission: String::new(),
        write_permission: String::new(),
        exported: true,
        grant_uri_permissions: true,
        init_order: 0,
        meta_data: Vec::new(),
    };
    record.providers.push(provider.clone());
    record.package.providers.push(provider);
    record
}

/// Synthetic system packages that the framework expects to be installed on
/// every device: the shared-library host and the package installer.
fn synthetic_system_package(package: &str) -> Option<&'static InstalledPackage> {
    match package {
        EXT_SERVICES_PACKAGE => {
            static RECORD: std::sync::OnceLock<InstalledPackage> = std::sync::OnceLock::new();
            Some(RECORD.get_or_init(|| synthetic_system_record(EXT_SERVICES_PACKAGE, 1000, false)))
        }
        PACKAGE_INSTALLER_PACKAGE => {
            static RECORD: std::sync::OnceLock<InstalledPackage> = std::sync::OnceLock::new();
            Some(RECORD.get_or_init(synthetic_installer_record))
        }
        SHELL_PACKAGE => {
            static RECORD: std::sync::OnceLock<InstalledPackage> = std::sync::OnceLock::new();
            Some(RECORD.get_or_init(synthetic_shell_record))
        }
        DOWNLOADS_PACKAGE => {
            static RECORD: std::sync::OnceLock<InstalledPackage> = std::sync::OnceLock::new();
            Some(RECORD.get_or_init(synthetic_downloads_record))
        }
        _ => None,
    }
}

/// The image's own `android` package, read from its `framework-res.apk` on the
/// first query and cached. A Session that never asks never opens the file.
#[derive(Debug, Clone, Default)]
pub struct PlatformPackage {
    apk: Option<PathBuf>,
    record: Arc<std::sync::OnceLock<Option<InstalledPackage>>>,
}

impl PlatformPackage {
    /// Read the platform package from `apk` instead of the installed image.
    #[must_use]
    pub fn at(apk: impl Into<PathBuf>) -> Self {
        Self {
            apk: Some(apk.into()),
            ..Self::default()
        }
    }

    /// The parsed record. `None` when the image file is missing, unreadable, or
    /// not the `android` package: the caller then answers "not installed".
    pub fn record(&self) -> Option<&InstalledPackage> {
        self.record
            .get_or_init(|| {
                let apk = self
                    .apk
                    .clone()
                    .or_else(|| crate::workspace_path(PLATFORM_HOST_APK));
                let loaded = apk
                    .ok_or_else(|| format!("{PLATFORM_HOST_APK} is missing"))
                    .and_then(|path| Self::load(&path));
                loaded
                    .map_err(|e| eprintln!("acos-services: pms: no platform package: {e}"))
                    .ok()
            })
            .as_ref()
    }

    /// Build the record with the values the image's package manager gives its
    /// platform package: `Process.SYSTEM_UID`, a privileged system app signed
    /// with the platform key (`ScanPackageUtils`), `/data/system` as its data
    /// directory (`PackageInfoUtils`) and the bundled-app library directory
    /// (`PackageAbiHelperImpl`). The signer is the one the APK carries.
    fn load(path: &Path) -> std::result::Result<InstalledPackage, String> {
        let apk = crate::apk_facts::open_shared(path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut record =
            InstalledPackage::from_opened(path, &apk, crate::permissions::SYSTEM_UID as i32)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        if record.package.package_name != PLATFORM_PACKAGE {
            return Err(format!(
                "{} is package {}",
                path.display(),
                record.package.package_name
            ));
        }
        record.set_guest_apk_path(PLATFORM_GUEST_APK);
        record.set_guest_native_lib_dir("/system/lib64/framework-res");
        for app in [&mut record.app, &mut record.package.application] {
            app.flags |= FLAG_SYSTEM;
            app.private_flags |= PRIVATE_FLAG_PRIVILEGED | PRIVATE_FLAG_SIGNED_WITH_PLATFORM_KEY;
            app.data_dir = "/data/system".into();
        }
        Ok(record)
    }
}

fn resolve_process_name(package: &str, process: Option<&str>) -> String {
    match process {
        Some(p) if p.starts_with(':') => format!("{package}{p}"),
        Some(p) => p.to_string(),
        None => package.to_string(),
    }
}

/// The installed-package table of one session.
#[derive(Debug, Clone)]
pub struct PmsState {
    /// Every installed package; `primary` is the app under test.
    pub packages: Vec<InstalledPackage>,
    /// Index of the package under test. A `None`/`""` package lookup resolves
    /// here (the framework asks `getApplicationInfo(null)` for the calling
    /// process's own package).
    pub primary: usize,
    /// Feature answers.
    pub features: FeatureTable,
    /// The one runtime-permission table, shared with the ATMS and the
    /// `permissions` module (MODNOTIF2).
    pub runtime_permissions:
        Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>>,
    /// The session's AppOps state, shared with `IAppOpsService`.
    pub appops: Option<std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>>,
    /// uid -> package.
    pub uid_packages: Vec<(i32, String)>,
    /// dex-load notifications (oneway, recorded) as
    /// `(package, loaderIsa, classLoaderContextMap size)`.
    pub dex_loads: Vec<(String, String, usize)>,
    /// `setComponentEnabledSetting` overrides, keyed by
    /// `(package, class)` → `COMPONENT_ENABLED_STATE_*` (W32).
    ///
    /// The manifest's own `android:enabled` is **not** in here: on a device it
    /// is `ActivityInfo.enabled`/`ServiceInfo.enabled`, not a component
    /// *setting*, and `PackageManager.getComponentEnabledSetting` reports
    /// `COMPONENT_ENABLED_STATE_DEFAULT` (0) until an app calls the setter.
    pub component_settings: Vec<((String, String), i32)>,
    /// Package-level `setComponentEnabledSettings`/`setApplicationEnabledSetting`
    /// overrides keyed by package name.
    pub application_settings: Vec<(String, i32)>,
    /// Recorded `notifyPackageUse(package, reason)` observations.
    pub package_uses: Vec<(String, i32)>,
    /// The session's capability-prompt state: where a probe of Google Play
    /// services that this table answered "absent" is counted (`gms_probed`).
    /// `None` in a bare state machine; nothing is recorded then.
    pub prompts:
        Option<std::sync::Arc<std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>>>,
    /// Staged microG pair waiting for exact installed bytes.
    pub microg_pending: Option<MicrogPending>,
    /// Verified active microG pair and its prior location-grant state.
    pub microg_active: Option<MicrogActivation>,
    /// The image's `android` package, loaded on the first query for it.
    pub platform: PlatformPackage,
}

impl PmsState {
    /// An empty state (no package installed).
    #[must_use]
    pub fn new() -> Self {
        let apk = crate::workspace_path("fixtures/build/apps/hello-views.apk")
            .unwrap_or_else(|| PathBuf::from("fixtures/build/apps/hello-views.apk"));
        let app = AppInfo::hello_views_fallback(&apk);
        let package = PackageInfo {
            package_name: app.package_name.clone(),
            split_names: Vec::new(),
            version_code: 1,
            version_name: "1.0".into(),
            base_revision_code: 0,
            split_revision_codes: Vec::new(),
            application: app.clone(),
            activities: vec![ActivityInfo {
                name: app.class_name.clone(),
                package_name: app.package_name.clone(),
                launch_mode: 0,
                document_launch_mode: 0,
                declared: Default::default(),
                max_recents: 0,
                flags: 0,
                theme: 0,
                label_res: 0,
                non_localized_label: None,
                exported: true,
                parent_activity_name: String::new(),
                meta_data: Vec::new(),
            }],
            receivers: Vec::new(),
            services: Vec::new(),
            providers: Vec::new(),
            requested_permissions: Vec::new(),
            first_install_time: 0,
            last_update_time: 0,
            signatures: Vec::new(),
            signature_scheme: 0,
        };
        let manifest = crate::ams::PackageRecord {
            package: app.package_name.clone(),
            uid: app.uid,
            activities: vec![crate::ams::DeclaredComponent {
                package: app.package_name.clone(),
                class: app.class_name.clone(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            }],
            ..crate::ams::PackageRecord::default()
        };
        let uid_packages = vec![(app.uid, app.package_name.clone())];
        Self {
            packages: vec![InstalledPackage {
                app,
                package,
                providers: Vec::new(),
                services: Vec::new(),
                app_enabled: true,
                granted_permissions: vec!["android.permission.INTERNET".into()],
                declared_permissions: Vec::new(),
                installer_package: None,
                initiating_package: None,
                package_source: 0,
                queries_packages: Vec::new(),
                queries_intents: Vec::new(),
                queries_providers: Vec::new(),
                force_queryable: false,
                version_code_major: 0,
                apk_path: apk,
                split_apk_paths: Vec::new(),
                file_sha256: None,
                manifest,
                instrumentations: Vec::new(),
                widget_providers: Vec::new(),
            }],
            primary: 0,
            features: FeatureTable::default(),
            runtime_permissions: None,
            appops: None,
            uid_packages,
            dex_loads: Vec::new(),
            component_settings: Vec::new(),
            application_settings: Vec::new(),
            package_uses: Vec::new(),
            prompts: None,
            microg_pending: None,
            microg_active: None,
            platform: PlatformPackage::default(),
        }
    }

    /// S3: count a probe of a Google Play services package that this table
    /// answers "not installed". An installed package (a microG
    /// `--extra-apk`) is a real answer, never a probe of an absent one.
    pub fn note_gms_package_probe(&self, api: &str, package: Option<&str>) {
        let Some(package) = package else {
            return;
        };
        if !crate::capability_prompts::is_gms_package(package)
            || self.lookup(Some(package)).is_some()
        {
            return;
        }
        if let Some(prompts) = self.prompts.as_ref() {
            if let Ok(mut prompts) = prompts.lock() {
                prompts.record_gms_package_probe(api, package, crate::intents::now_ms());
            }
        }
    }

    /// S3: count a service/receiver/activity query aimed at Google Play
    /// services that matched nothing.
    pub fn note_gms_intent_probe(&self, intent: &crate::ams::IntentFacts) {
        if let Some(prompts) = self.prompts.as_ref() {
            if let Ok(mut prompts) = prompts.lock() {
                prompts.record_gms_intent_probe(intent, crate::intents::now_ms(), |package| {
                    self.lookup(Some(package)).is_some()
                });
            }
        }
    }

    /// S3: count a content-provider authority lookup of GMS / GSF that found
    /// no provider.
    pub fn note_gms_authority_probe(&self, authority: &str) {
        if let Some(prompts) = self.prompts.as_ref() {
            if let Ok(mut prompts) = prompts.lock() {
                prompts.record_gms_authority_probe(authority, crate::intents::now_ms());
            }
        }
    }

    /// Build from an APK on disk.
    pub fn from_apk(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_apks(path, &[])
    }

    /// Build from a base APK and zero or more `(host_path, guest_path)` split APKs.
    pub fn from_apks(
        base: impl AsRef<Path>,
        splits: &[(PathBuf, String)],
    ) -> Result<Self> {
        Self::from_apks_with_policy(base, splits, &acos_apk::AbiPolicy::x86_64_only())
    }

    /// [`Self::from_apks`] under the session's resolved ABI policy.
    pub fn from_apks_with_policy(
        base: impl AsRef<Path>,
        splits: &[(PathBuf, String)],
        policy: &acos_apk::AbiPolicy,
    ) -> Result<Self> {
        let base_path = base.as_ref();
        let base_apk = crate::apk_facts::open_shared(base_path)
            .map_err(|e| ServiceError::Internal(format!("open {}: {e}", base_path.display())))?;
        if splits.is_empty() {
            return Self::from_opened_with_uid_policy(base_path, &base_apk, FIXTURE_UID, policy);
        }
        let mut opened = Vec::with_capacity(splits.len());
        for (p, guest) in splits {
            let apk = crate::apk_facts::open_shared(p)
                .map_err(|e| ServiceError::Internal(format!("open {}: {e}", p.display())))?;
            opened.push((p.clone(), apk, Some(guest.clone())));
        }
        let split_refs: Vec<(PathBuf, &acos_apk::Apk, Option<String>)> = opened
            .iter()
            .map(|(p, a, g)| (p.clone(), a.as_ref(), g.clone()))
            .collect();
        let record = InstalledPackage::from_opened_with_splits_policy(
            base_path,
            &base_apk,
            &split_refs,
            FIXTURE_UID,
            policy,
        )?;
        let uid_packages = vec![(record.app.uid, record.app.package_name.clone())];
        Ok(Self {
            packages: vec![record],
            primary: 0,
            features: FeatureTable::default(),
            runtime_permissions: None,
            appops: None,
            uid_packages,
            dex_loads: Vec::new(),
            component_settings: Vec::new(),
            application_settings: Vec::new(),
            package_uses: Vec::new(),
            prompts: None,
            microg_pending: None,
            microg_active: None,
            platform: PlatformPackage::default(),
        })
    }

    /// [`PmsState::from_apk`] for a package whose uid the package manager has
    /// **already** allocated (AOSP allocates one uid per installed package).
    ///
    /// A package's `ApplicationInfo.uid` must be its own: building an extra
    /// package's facts with the fixture uid would describe a different app's uid
    /// while nothing else about the record changed.
    pub fn from_apk_with_uid(path: impl AsRef<Path>, uid: i32) -> Result<Self> {
        let path = path.as_ref();
        let apk = crate::apk_facts::open_shared(path)
            .map_err(|e| ServiceError::Internal(format!("open {}: {e}", path.display())))?;
        Self::from_opened_with_uid(path, &apk, uid)
    }

    /// [`PmsState::from_opened`] for an APK that is already open and a package
    /// uid the caller owns (see [`PmsState::from_apk_with_uid`]).
    pub fn from_opened_with_uid(path: impl AsRef<Path>, apk: &acos_apk::Apk, uid: i32) -> Result<Self> {
        Self::from_opened_with_uid_policy(path, apk, uid, &acos_apk::AbiPolicy::x86_64_only())
    }

    /// [`Self::from_opened_with_uid`] under `policy`.
    pub fn from_opened_with_uid_policy(
        path: impl AsRef<Path>,
        apk: &acos_apk::Apk,
        uid: i32,
        policy: &acos_apk::AbiPolicy,
    ) -> Result<Self> {
        let record = InstalledPackage::from_opened_with_splits_policy(
            path, apk, &[], uid, policy,
        )?;
        let uid_packages = vec![(record.app.uid, record.app.package_name.clone())];
        Ok(Self {
            packages: vec![record],
            primary: 0,
            features: FeatureTable::default(),
            runtime_permissions: None,
            appops: None,
            uid_packages,
            dex_loads: Vec::new(),
            component_settings: Vec::new(),
            application_settings: Vec::new(),
            package_uses: Vec::new(),
            prompts: None,
            microg_pending: None,
            microg_active: None,
            platform: PlatformPackage::default(),
        })
    }

    /// [`PmsState::from_apk`] for an APK that is already open (`apk` is the open of
    /// `path`). PERF-REL3c: a launch reads its source APK once.
    pub fn from_opened(path: impl AsRef<Path>, apk: &acos_apk::Apk) -> Result<Self> {
        Self::from_opened_with_uid(path, apk, FIXTURE_UID)
    }

    /// The approved fake certificate DER to return for `record` under `flags`.
    /// Returns `None` unless microG is active with both verified packages
    /// installed at their verified uids and release signer, the caller is the
    /// authenticated primary test UID, the target is one of the active pair,
    /// and the caller requested signing flags. Stored records never change.
    fn microg_reply_signature(
        &self,
        record: &InstalledPackage,
        flags: i64,
    ) -> Option<&'static [u8]> {
        if flags & (GET_SIGNATURES | GET_SIGNING_CERTIFICATES) == 0 {
            return None;
        }
        let primary_uid = u32::try_from(self.primary().app.uid)
            .ok()
            .filter(|uid| *uid != 0)?;
        if acos_parcel::calling_uid() != primary_uid {
            return None;
        }
        let active = self.microg_active.as_ref()?;
        if self.microg_pending.is_some() || active.packages.len() != 2 {
            return None;
        }
        let fake = crate::modules::gms::approved_microg_fake_signature_der()?;
        let name = record.package.package_name.as_str();
        if !crate::modules::gms::is_microg_package(name) {
            return None;
        }
        for expected in [
            crate::modules::gms::SYNTHETIC_PACKAGE,
            crate::modules::gms::VENDING_PACKAGE,
        ] {
            let verified = active
                .packages
                .iter()
                .find(|package| package.package == expected)?;
            if !crate::modules::gms::is_microg_release_signer(&verified.signer_sha256) {
                return None;
            }
            let installed = self
                .packages
                .iter()
                .find(|package| package.package.package_name == expected)?;
            if installed.app.uid != verified.uid {
                return None;
            }
            if installed.file_sha256 != Some(verified.file_sha256) {
                return None;
            }
            let [certificate] = installed.package.signatures.as_slice() else {
                return None;
            };
            let digest: [u8; 32] = Sha256::digest(certificate).into();
            if digest != verified.signer_sha256 {
                return None;
            }
        }
        let verified = active
            .packages
            .iter()
            .find(|package| package.package == name)?;
        let installed = self
            .packages
            .iter()
            .find(|package| package.package.package_name == name)?;
        if installed.app.uid != verified.uid || installed.file_sha256 != Some(verified.file_sha256) {
            return None;
        }
        Some(fake)
    }

    fn package_info_for_reply(&self, record: &InstalledPackage, flags: i64) -> Parcelable {
        let mut package = record.package.clone();
        if let Some(fake) = self.microg_reply_signature(record, flags) {
            package.signatures = vec![fake.to_vec()];
        }
        package.to_parcelable_with_flags_and_splits(flags, &record.manifest.component_splits)
    }

    /// Inspect the verified microG pair for this session. Installed packages
    /// must open the exact inspected bytes; activation is immediate only when
    /// both packages are already installed and verified, otherwise it waits
    /// for `install_extra_with`.
    pub fn prepare_microg(
        &mut self,
        identities: Vec<crate::modules::gms::MicrogApkIdentity>,
    ) -> Result<()> {
        let expected = [crate::modules::gms::SYNTHETIC_PACKAGE, crate::modules::gms::VENDING_PACKAGE];
        if identities.len() != expected.len()
            || expected
                .iter()
                .any(|package| !identities.iter().any(|identity| identity.package == *package))
        {
            return Err(pms_bad_request(
                "installPackage",
                "microG verification requires exactly the Services and Companion package pair",
            ));
        }
        let mut verified = Vec::new();
        for identity in &identities {
            let Some(record) = self
                .packages
                .iter()
                .find(|record| record.package.package_name == identity.package)
            else {
                continue;
            };
            let apk = acos_apk::Apk::open(&record.apk_path).map_err(|error| {
                pms_bad_request(
                    "installPackage",
                    format!(
                        "open installed microG APK {}: {error}",
                        record.apk_path.display()
                    ),
                )
            })?;
            let opened_digest: [u8; 32] = Sha256::digest(apk.raw_bytes()).into();
            if opened_digest != identity.file_sha256 {
                return Err(pms_bad_request(
                    "installPackage",
                    format!(
                        "installed microG APK {} bytes changed between inspection and install (sha256 {} != {})",
                        identity.package,
                        crate::modules::gms::hex_encode(&opened_digest),
                        identity.file_sha256_hex()
                    ),
                ));
            }
            let opened = crate::modules::gms::verify_microg_opened_apk(&apk, &identity.package)
                .map_err(|error| pms_bad_request("installPackage", error))?;
            if opened.signer_sha256 != identity.signer_sha256
                || opened.version_code != identity.version_code
                || opened.location_permissions != identity.location_permissions
                || opened.broker_permissions != identity.broker_permissions
            {
                return Err(pms_bad_request(
                    "installPackage",
                    format!(
                        "installed microG APK {} identity does not match inspected identity",
                        identity.package
                    ),
                ));
            }
            let verified_package = MicrogVerifiedPackage {
                package: identity.package.clone(),
                uid: record.app.uid,
                file_sha256: opened.file_sha256,
                signer_sha256: opened.signer_sha256,
                location_permissions: opened.location_permissions,
                broker_permissions: opened.broker_permissions,
            };
            verify_installed_microg_record(record, &verified_package)
                .map_err(|detail| pms_bad_request("installPackage", detail))?;
            verified.push(verified_package);
        }
        self.microg_active = None;
        self.microg_pending = Some(MicrogPending { identities, verified });
        self.try_activate_microg()?;
        self.publish_uid_grants();
        Ok(())
    }

    /// Pending microG identities, if activation is waiting for both installs.
    #[must_use]
    pub fn microg_pending(&self) -> Option<&MicrogPending> {
        self.microg_pending.as_ref()
    }

    /// Verified active microG identities, if the pair is active.
    #[must_use]
    pub fn microg_active(&self) -> Option<&MicrogActivation> {
        self.microg_active.as_ref()
    }

    /// Verified active microG packages as `(uid, package, allowed permissions)`.
    #[must_use]
    pub fn microg_verified_grants(&self) -> Vec<(i32, String, Vec<String>)> {
        self.microg_active
            .as_ref()
            .map(|active| {
                active
                    .packages
                    .iter()
                    .map(|package| {
                        let mut permissions = package.location_permissions.clone();
                        permissions.extend(package.broker_permissions.iter().cloned());
                        (package.uid, package.package.clone(), permissions)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Activate the pending pair once both verified packages are installed.
    fn try_activate_microg(&mut self) -> Result<()> {
        let Some(pending) = self.microg_pending.clone() else {
            return Ok(());
        };
        if pending.identities.len() != 2 || pending.verified.len() != pending.identities.len() {
            return Ok(());
        }
        for verified in &pending.verified {
            let Some(record) = self
                .packages
                .iter()
                .find(|record| record.package.package_name == verified.package)
            else {
                return Ok(());
            };
            verify_installed_microg_record(record, verified)
                .map_err(|detail| pms_bad_request("installPackage", detail))?;
        }
        let mut prior_location_grants = Vec::new();
        for verified in &pending.verified {
            let Some(record) = self
                .packages
                .iter_mut()
                .find(|record| record.package.package_name == verified.package)
            else {
                continue;
            };
            let prior: Vec<String> = record
                .granted_permissions
                .iter()
                .filter(|permission| {
                    crate::modules::gms::is_microg_verified_permission(
                        &verified.package,
                        permission,
                    )
                })
                .cloned()
                .collect();
            for permission in verified
                .location_permissions
                .iter()
                .chain(verified.broker_permissions.iter())
            {
                if !crate::modules::gms::is_microg_verified_permission(&verified.package, permission) {
                    continue;
                }
                if !record
                    .granted_permissions
                    .iter()
                    .any(|granted| granted == permission)
                {
                    record.granted_permissions.push(permission.clone());
                }
            }
            prior_location_grants.push((verified.package.clone(), prior));
        }
        self.microg_active = Some(MicrogActivation {
            packages: pending.verified,
            prior_location_grants,
        });
        self.microg_pending = None;
        Ok(())
    }

    /// Clear pending and active microG state, restoring prior location grants.
    pub fn deactivate_microg(&mut self) {
        let active = self.microg_active.take();
        self.microg_pending = None;
        if let Some(active) = active {
            for (package, prior) in &active.prior_location_grants {
                let Some(record) = self
                    .packages
                    .iter_mut()
                    .find(|record| record.package.package_name == *package)
                else {
                    continue;
                };
                record.granted_permissions.retain(|permission| {
                    !crate::modules::gms::is_microg_verified_permission(package, permission)
                });
                for permission in prior {
                    if !record
                        .granted_permissions
                        .iter()
                        .any(|granted| granted == permission)
                    {
                        record.granted_permissions.push(permission.clone());
                    }
                }
            }
        }
        self.publish_uid_grants();
    }

    /// Install an extra package into this session: an APK given at launch, or a
    /// package baked into the image. It gets the next free uid (AOSP allocates
    /// one uid per package) and is reachable by every package query.
    ///
    /// Installing the same package name twice is a structured error: the
    /// framework's own `PackageManager` replaces on reinstall, but a session
    /// install is explicit and a silent replace would hide a caller bug.
    pub fn install_extra(
        &mut self,
        path: impl AsRef<Path>,
        guest_source_dir: Option<&str>,
    ) -> Result<()> {
        self.install_extra_with(path, guest_source_dir, None)
            .map(|_| ())
    }

    /// [`Self::install_extra`] with the package's own `nativeLibraryDir`, and
    /// the uid the install assigned.
    ///
    /// MPROC1: the launcher extracts an extra APK's `lib/<abi>` into a
    /// per-package tree and must publish that guest path on the package, so an
    /// `ApplicationInfo`/`PackageInfo` reply for it names a directory the guest
    /// can open (`LoadedApk`'s native search path). The uid is the one the
    /// activity manager's manifest table is seeded with for the same package.
    pub fn install_extra_with(
        &mut self,
        path: impl AsRef<Path>,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
    ) -> Result<i32> {
        self.install_extra_with_splits(path, guest_source_dir, guest_native_lib_dir, &[])
    }

    /// Install an extra package from a base APK plus split APKs.
    pub fn install_extra_with_splits(
        &mut self,
        path: impl AsRef<Path>,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(PathBuf, String)],
    ) -> Result<i32> {
        self.install_extra_with_splits_layout(
            path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
            &acos_apk::AbiPolicy::x86_64_only(),
            None,
        )
    }

    /// [`Self::install_extra_with_splits`] under the session ABI policy and layout.
    pub fn install_extra_with_splits_layout(
        &mut self,
        path: impl AsRef<Path>,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(PathBuf, String)],
        policy: &acos_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
    ) -> Result<i32> {
        self.install_extra_with_splits_layout_replace(
            path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
            policy,
            layout,
            false,
        )
    }

    /// Install or replace one extra package under the session ABI policy and layout.
    #[allow(clippy::too_many_arguments)]
    pub fn install_extra_with_splits_layout_replace(
        &mut self,
        path: impl AsRef<Path>,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(PathBuf, String)],
        policy: &acos_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
        replace_existing: bool,
    ) -> Result<i32> {
        let path = path.as_ref();
        let apk = crate::apk_facts::open_shared(path)
            .map_err(|e| ServiceError::Internal(format!("open {}: {e}", path.display())))?;
        let manifest_pkg = apk
            .manifest()
            .map_err(|e| ServiceError::Internal(format!("manifest {}: {e}", path.display())))?
            .package;
        let existing_idx = self
            .packages
            .iter()
            .position(|p| p.package.package_name == manifest_pkg);
        let (uid, replacing_idx, prev_first_install) = match existing_idx {
            Some(idx) if replace_existing => {
                if idx == self.primary {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!("cannot replace primary package {manifest_pkg}"),
                    ));
                }
                let prev = &self.packages[idx];
                (prev.app.uid, Some(idx), prev.package.first_install_time)
            }
            Some(_) => {
                return Err(pms_bad_request(
                    "installPackage",
                    format!("package {manifest_pkg} is already installed in this session"),
                ));
            }
            None => {
                if self.uid_packages.iter().any(|(_, name)| name == &manifest_pkg) {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!("package {manifest_pkg} is already installed in this session"),
                    ));
                }
                (self.next_uid()?, None, 0)
            }
        };
        let mut opened = Vec::with_capacity(splits.len());
        for (p, guest) in splits {
            let split_apk = crate::apk_facts::open_shared(p)
                .map_err(|e| ServiceError::Internal(format!("open {}: {e}", p.display())))?;
            opened.push((p.clone(), split_apk, Some(guest.clone())));
        }
        let split_refs: Vec<(PathBuf, &acos_apk::Apk, Option<String>)> = opened
            .iter()
            .map(|(p, a, g)| (p.clone(), a.as_ref(), g.clone()))
            .collect();
        let mut record =
            InstalledPackage::from_opened_with_splits_policy(path, &apk, &split_refs, uid, policy)?;
        if let Some(guest) = guest_source_dir {
            record.set_guest_apk_path(guest);
        }
        if let Some(guest) = guest_native_lib_dir {
            record.set_guest_native_lib_dir(guest);
        }
        if let Some(layout) = layout {
            record.set_guest_native_layout(layout);
        }
        let now_ms = crate::intents::now_ms() as i64;
        record.package.first_install_time = if prev_first_install > 0 {
            prev_first_install
        } else {
            now_ms
        };
        record.package.last_update_time = now_ms;
        let package = record.package.package_name.clone();
        if replacing_idx.is_none()
            && (self.uid_packages.iter().any(|(entry_uid, _)| *entry_uid == uid)
                || self.packages.iter().any(|p| p.app.uid == uid))
        {
            return Err(pms_bad_request(
                "installPackage",
                format!("uid {uid} is already assigned to another package"),
            ));
        }
        let incoming_declares_send = record
            .declared_permissions
            .iter()
            .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION);
        let existing_declares_send = self.packages.iter().enumerate().any(|(i, p)| {
            Some(i) != replacing_idx
                && p.declared_permissions
                    .iter()
                    .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION)
        });
        let existing_synthetic = self
            .packages
            .iter()
            .enumerate()
            .any(|(i, p)| Some(i) != replacing_idx && p.package.package_name == crate::modules::gms::SYNTHETIC_PACKAGE);
        if incoming_declares_send && (existing_declares_send || existing_synthetic) {
            return Err(pms_bad_request(
                "installPackage",
                format!(
                    "package {package} cannot declare {}; the permission is owned by the synthetic gms package",
                    crate::modules::gms::SEND_PERMISSION
                ),
            ));
        }
        let microg_verified = if crate::modules::gms::is_microg_package(&package) {
            if let Some(pending) = self.microg_pending.as_ref() {
                let identity = pending
                    .identities
                    .iter()
                    .find(|identity| identity.package == package)
                    .cloned()
                    .ok_or_else(|| {
                        pms_bad_request(
                            "installPackage",
                            format!(
                                "microG APK {package} is not part of the staged package pair"
                            ),
                        )
                    })?;
                let opened_digest: [u8; 32] = Sha256::digest(apk.raw_bytes()).into();
                if opened_digest != identity.file_sha256 {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!(
                            "microG APK {package} bytes changed between inspection and install (sha256 {} != {})",
                            crate::modules::gms::hex_encode(&opened_digest),
                            identity.file_sha256_hex()
                        ),
                    ));
                }
                let opened =
                    crate::modules::gms::verify_microg_opened_apk(&apk, &package).map_err(
                        |error| {
                            pms_bad_request(
                                "installPackage",
                                format!(
                                    "microG APK {package} failed identity verification at install: {error}"
                                ),
                            )
                        },
                    )?;
                if opened.signer_sha256 != identity.signer_sha256
                    || opened.version_code != identity.version_code
                    || opened.location_permissions != identity.location_permissions
                    || opened.broker_permissions != identity.broker_permissions
                {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!(
                            "microG APK {package} identity changed between inspection and install"
                        ),
                    ));
                }
                Some(MicrogVerifiedPackage {
                    package: package.clone(),
                    uid,
                    file_sha256: opened.file_sha256,
                    signer_sha256: opened.signer_sha256,
                    location_permissions: opened.location_permissions,
                    broker_permissions: opened.broker_permissions,
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(idx) = replacing_idx {
            let requested = record.package.requested_permissions.clone();
            let prior = std::mem::take(&mut self.packages[idx].granted_permissions);
            for permission in prior {
                if requested.iter().any(|name| name == &permission)
                    && !record.granted_permissions.iter().any(|name| name == &permission)
                {
                    record.granted_permissions.push(permission);
                }
            }
            self.packages[idx] = record;
        } else {
            self.uid_packages.push((uid, package));
            self.packages.push(record);
        }
        if let (Some(verified), Some(pending)) = (microg_verified, self.microg_pending.as_mut()) {
            pending
                .verified
                .retain(|entry| entry.package != verified.package);
            pending.verified.push(verified);
        }
        self.try_activate_microg()?;
        self.publish_uid_grants();
        Ok(uid)
    }

    /// Install an extra package whose record and open APK were prepared outside
    /// the lock. Only state mutation and identity checks run under the lock.
    pub fn install_prepared_extra_package(
        &mut self,
        mut record: InstalledPackage,
        base_apk: &acos_apk::Apk,
        replace_existing: bool,
    ) -> Result<i32> {
        let manifest_pkg = record.package.package_name.clone();
        let existing_idx = self
            .packages
            .iter()
            .position(|p| p.package.package_name == manifest_pkg);
        let (uid, replacing_idx, prev_first_install) = match existing_idx {
            Some(idx) if replace_existing => {
                if idx == self.primary {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!("cannot replace primary package {manifest_pkg}"),
                    ));
                }
                let prev = &self.packages[idx];
                (prev.app.uid, Some(idx), prev.package.first_install_time)
            }
            Some(_) => {
                return Err(pms_bad_request(
                    "installPackage",
                    format!("package {manifest_pkg} is already installed in this session"),
                ));
            }
            None => {
                if self.uid_packages.iter().any(|(_, name)| name == &manifest_pkg) {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!("package {manifest_pkg} is already installed in this session"),
                    ));
                }
                (self.next_uid()?, None, 0)
            }
        };
        record.rebind_uid(uid);
        let now_ms = crate::intents::now_ms() as i64;
        record.package.first_install_time = if prev_first_install > 0 {
            prev_first_install
        } else {
            now_ms
        };
        record.package.last_update_time = now_ms;
        let package = record.package.package_name.clone();
        if replacing_idx.is_none()
            && (self.uid_packages.iter().any(|(entry_uid, _)| *entry_uid == uid)
                || self.packages.iter().any(|p| p.app.uid == uid))
        {
            return Err(pms_bad_request(
                "installPackage",
                format!("uid {uid} is already assigned to another package"),
            ));
        }
        let incoming_declares_send = record
            .declared_permissions
            .iter()
            .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION);
        let existing_declares_send = self.packages.iter().enumerate().any(|(i, p)| {
            Some(i) != replacing_idx
                && p.declared_permissions
                    .iter()
                    .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION)
        });
        let existing_synthetic = self
            .packages
            .iter()
            .enumerate()
            .any(|(i, p)| Some(i) != replacing_idx && p.package.package_name == crate::modules::gms::SYNTHETIC_PACKAGE);
        if incoming_declares_send && (existing_declares_send || existing_synthetic) {
            return Err(pms_bad_request(
                "installPackage",
                format!(
                    "package {package} cannot declare {}; the permission is owned by the synthetic gms package",
                    crate::modules::gms::SEND_PERMISSION
                ),
            ));
        }
        let microg_verified = if crate::modules::gms::is_microg_package(&package) {
            if let Some(pending) = self.microg_pending.as_ref() {
                let identity = pending
                    .identities
                    .iter()
                    .find(|identity| identity.package == package)
                    .cloned()
                    .ok_or_else(|| {
                        pms_bad_request(
                            "installPackage",
                            format!("microG APK {package} is not part of the staged package pair"),
                        )
                    })?;
                let opened_digest: [u8; 32] = Sha256::digest(base_apk.raw_bytes()).into();
                if opened_digest != identity.file_sha256 {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!(
                            "microG APK {package} bytes changed between inspection and install (sha256 {} != {})",
                            crate::modules::gms::hex_encode(&opened_digest),
                            identity.file_sha256_hex()
                        ),
                    ));
                }
                let opened =
                    crate::modules::gms::verify_microg_opened_apk(base_apk, &package).map_err(
                        |error| {
                            pms_bad_request(
                                "installPackage",
                                format!(
                                    "microG APK {package} failed identity verification at install: {error}"
                                ),
                            )
                        },
                    )?;
                if opened.signer_sha256 != identity.signer_sha256
                    || opened.version_code != identity.version_code
                    || opened.location_permissions != identity.location_permissions
                    || opened.broker_permissions != identity.broker_permissions
                {
                    return Err(pms_bad_request(
                        "installPackage",
                        format!("microG APK {package} identity changed between inspection and install"),
                    ));
                }
                Some(MicrogVerifiedPackage {
                    package: package.clone(),
                    uid,
                    file_sha256: opened.file_sha256,
                    signer_sha256: opened.signer_sha256,
                    location_permissions: opened.location_permissions,
                    broker_permissions: opened.broker_permissions,
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(idx) = replacing_idx {
            let requested = record.package.requested_permissions.clone();
            let prior = std::mem::take(&mut self.packages[idx].granted_permissions);
            for permission in prior {
                if requested.iter().any(|name| name == &permission)
                    && !record.granted_permissions.iter().any(|name| name == &permission)
                {
                    record.granted_permissions.push(permission);
                }
            }
            self.packages[idx] = record;
        } else {
            self.uid_packages.push((uid, package));
            self.packages.push(record);
        }
        if let (Some(verified), Some(pending)) = (microg_verified, self.microg_pending.as_mut()) {
            pending
                .verified
                .retain(|entry| entry.package != verified.package);
            pending.verified.push(verified);
        }
        self.try_activate_microg()?;
        self.publish_uid_grants();
        Ok(uid)
    }

    /// Record install source attribution for an installed package.
    pub fn set_install_source(
        &mut self,
        package: &str,
        initiating: Option<String>,
        installer: Option<String>,
        package_source: i32,
        force_queryable: bool,
    ) {
        if let Some(record) = self
            .packages
            .iter_mut()
            .find(|p| p.package.package_name == package)
        {
            record.initiating_package = initiating;
            record.installer_package = installer;
            record.package_source = package_source;
            if force_queryable {
                record.force_queryable = true;
            }
        }
    }

    /// Grant explicit permissions to an installed package and refresh uid grants.
    pub fn grant_package_permissions(&mut self, package: &str, perms: &[&str]) -> bool {
        let Some(record) = self
            .packages
            .iter_mut()
            .find(|p| p.package.package_name == package)
        else {
            return false;
        };
        for perm in perms {
            if !record.granted_permissions.iter().any(|p| p == perm) {
                record.granted_permissions.push((*perm).to_string());
            }
        }
        self.publish_uid_grants();
        true
    }

    /// Mark an installed package as a privileged system app and grant its permissions.
    pub fn mark_privileged_system_package(&mut self, package: &str, perms: &[&str]) -> bool {
        let Some(record) = self
            .packages
            .iter_mut()
            .find(|p| p.package.package_name == package)
        else {
            return false;
        };
        record.app.flags |= FLAG_SYSTEM;
        record.app.private_flags |= PRIVATE_FLAG_PRIVILEGED;
        record.force_queryable = true;
        for perm in perms {
            if !record.granted_permissions.iter().any(|p| p == perm) {
                record.granted_permissions.push((*perm).to_string());
            }
        }
        self.publish_uid_grants();
        true
    }

    /// Full 64-bit long version code of an installed package.
    #[must_use]
    pub fn long_version_code(&self, package: &str) -> Option<i64> {
        let record = self.packages.iter().find(|p| p.package.package_name == package)?;
        Some((i64::from(record.version_code_major) << 32) | (record.package.version_code as u32 as i64))
    }

    /// Whether `uid` holds `permission`.
    #[must_use]
    pub fn has_uid_permission(&self, uid: u32, permission: &str) -> bool {
        let app_id = uid % 100_000;
        if matches!(app_id, 0 | 1000) {
            return true;
        }
        if app_id == 2000
            && crate::shell_permissions::SHELL_PERMISSIONS
                .binary_search(&permission)
                .is_ok()
        {
            return true;
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
        }
        self.packages.iter().any(|record| {
            record.app.uid as u32 == uid
                && record.granted_permissions.iter().any(|p| p == permission)
        })
    }

    /// Whether `calling_uid` may observe `target_package` under Android 11+ package visibility.
    #[must_use]
    pub fn can_query_package(
        &self,
        calling_uid: u32,
        target_package: &str,
        extra_installer_uid: Option<u32>,
        extra_force_queryable: bool,
    ) -> bool {
        let app_id = calling_uid % 100_000;
        if matches!(app_id, 0 | 1000 | 2000) {
            return true;
        }
        if extra_installer_uid == Some(calling_uid) || extra_force_queryable {
            return true;
        }
        if self.has_uid_permission(calling_uid, "android.permission.QUERY_ALL_PACKAGES") {
            return true;
        }
        let target = self
            .packages
            .iter()
            .find(|p| p.package.package_name == target_package);
        if let Some(target_rec) = target {
            if target_rec.app.uid as u32 == calling_uid || target_rec.force_queryable {
                return true;
            }
        }
        let caller_records: Vec<&InstalledPackage> = self
            .packages
            .iter()
            .filter(|p| p.app.uid as u32 == calling_uid)
            .collect();
        if caller_records.is_empty() {
            return false;
        }
        for caller in &caller_records {
            if caller.app.target_sdk > 0 && caller.app.target_sdk < 30 {
                return true;
            }
            if let Some(target_rec) = target {
                if target_rec.installer_package.as_deref()
                    == Some(caller.package.package_name.as_str())
                {
                    return true;
                }
            }
            if caller.queries_packages.iter().any(|p| p == target_package) {
                return true;
            }
            if let Some(target_rec) = target {
                if caller.queries_providers.iter().any(|auth| {
                    target_rec
                        .providers
                        .iter()
                        .any(|prov| prov.exported && prov.authority.split(';').any(|a| a == auth))
                }) {
                    return true;
                }
                for q_intent in &caller.queries_intents {
                    if Self::package_matches_query_intent(target_rec, q_intent) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn package_matches_query_intent(
        target: &InstalledPackage,
        query: &acos_apk::manifest::IntentFilter,
    ) -> bool {
        let all_filters = target
            .manifest
            .activities
            .iter()
            .filter(|c| c.exported)
            .flat_map(|c| c.filters.iter())
            .chain(
                target
                    .manifest
                    .services
                    .iter()
                    .filter(|c| c.exported)
                    .flat_map(|c| c.filters.iter()),
            )
            .chain(
                target
                    .manifest
                    .receivers
                    .iter()
                    .filter(|c| c.exported)
                    .flat_map(|c| c.filters.iter()),
            );
        for filter in all_filters {
            let action_ok = query.actions.is_empty()
                || query
                    .actions
                    .iter()
                    .all(|a| filter.actions.iter().any(|fa| fa == a));
            let cat_ok = query
                .categories
                .iter()
                .all(|c| filter.categories.iter().any(|fc| fc == c));
            let data_ok = query.data.is_empty()
                || query.data.iter().any(|qd| {
                    let scheme_ok = qd.scheme.as_deref().is_none_or(|s| {
                        filter.schemes.iter().any(|fs| fs == s)
                    });
                    let mime_ok = qd.mime_type.as_deref().is_none_or(|m| {
                        filter.mime_types.iter().any(|fm| fm == m || fm == "*/*")
                    });
                    scheme_ok && mime_ok
                });
            if action_ok && cat_ok && data_ok {
                return true;
            }
        }
        false
    }

    /// All UIDs allowed to receive a package lifecycle broadcast for `target_package`.
    #[must_use]
    pub fn visible_uids_for_package(
        &self,
        target_package: &str,
        extra_installer_uid: Option<u32>,
        extra_force_queryable: bool,
    ) -> std::collections::BTreeSet<u32> {
        let mut out = std::collections::BTreeSet::new();
        out.insert(0);
        out.insert(1000);
        out.insert(2000);
        if let Some(uid) = extra_installer_uid {
            out.insert(uid);
        }
        for record in &self.packages {
            let uid = record.app.uid as u32;
            if self.can_query_package(
                uid,
                target_package,
                extra_installer_uid,
                extra_force_queryable,
            ) {
                out.insert(uid);
            }
        }
        out
    }

    /// `ComputerEngine.canRequestPackageInstalls`.
    pub fn can_request_package_installs(&self, package: &str, calling_uid: u32) -> Result<bool> {
        let record = self
            .packages
            .iter()
            .find(|p| p.package.package_name == package);
        let Some(record) = record else {
            return Ok(false);
        };
        let pkg_uid = record.app.uid as u32;
        if calling_uid != pkg_uid && !matches!(calling_uid % 100_000, 0 | 1000) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Caller uid {calling_uid} does not own package {package}"),
            ));
        }
        if record.app.target_sdk > 0 && record.app.target_sdk < 26 {
            return Ok(false);
        }
        if self.has_uid_permission(pkg_uid, "android.permission.INSTALL_PACKAGES") {
            return Ok(true);
        }
        let declared = record
            .package
            .requested_permissions
            .iter()
            .any(|p| p == "android.permission.REQUEST_INSTALL_PACKAGES");
        if !declared {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                "Need to declare android.permission.REQUEST_INSTALL_PACKAGES to call this api",
            ));
        }
        let Some(appops) = self.appops.as_ref() else {
            return Ok(false);
        };
        let appops_guard = appops
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let perm_guard = self
            .runtime_permissions
            .as_ref()
            .map(|p| p.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let mode = appops_guard.op_mode(
            66,
            record.app.uid,
            package,
            perm_guard.as_deref(),
        );
        Ok(mode == crate::declared::MODE_ALLOWED)
    }

    /// Refuse a synthetic install when its package or uid collides, another
    /// package owns SEND, or the permission table already carries SEND.
    pub fn check_synthetic_install(
        &self,
        manifest: &acos_apk::manifest::Manifest,
    ) -> Result<()> {
        if self
            .packages
            .iter()
            .any(|p| p.package.package_name == manifest.package)
            || self
                .uid_packages
                .iter()
                .any(|(_, name)| name == &manifest.package)
        {
            return Err(pms_bad_request(
                "installSyntheticPackage",
                format!("package {} is already installed in this session", manifest.package),
            ));
        }
        if self.packages.iter().any(|p| {
            p.declared_permissions
                .iter()
                .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION)
        }) {
            return Err(pms_bad_request(
                "installSyntheticPackage",
                format!(
                    "{} is already declared by another installed package",
                    crate::modules::gms::SEND_PERMISSION
                ),
            ));
        }
        if self.packages.iter().any(|p| {
            p.granted_permissions
                .iter()
                .any(|granted| granted == crate::modules::gms::SEND_PERMISSION)
        }) {
            return Err(pms_bad_request(
                "installSyntheticPackage",
                format!(
                    "{} is already granted to another installed package",
                    crate::modules::gms::SEND_PERMISSION
                ),
            ));
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store
                .entry(crate::modules::gms::SEND_PERMISSION)
                .is_some_and(|entry| entry.granted)
            {
                return Err(pms_bad_request(
                    "installSyntheticPackage",
                    format!(
                        "{} already has a granted runtime entry",
                        crate::modules::gms::SEND_PERMISSION
                    ),
                ));
            }
            if store.uid_grants.iter().any(|(_, _, grants)| {
                grants
                    .iter()
                    .any(|granted| granted == crate::modules::gms::SEND_PERMISSION)
            }) {
                return Err(pms_bad_request(
                    "installSyntheticPackage",
                    format!(
                        "{} already appears in the uid grant table",
                        crate::modules::gms::SEND_PERMISSION
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Choose the fresh uid a synthetic install will receive.
    pub fn synthetic_install_uid(
        &self,
        manifest: &acos_apk::manifest::Manifest,
    ) -> Result<i32> {
        self.check_synthetic_install(manifest)?;
        self.fresh_application_uid("installSyntheticPackage")
    }

    /// Install the synthetic package at an already chosen fresh uid.
    pub fn install_synthetic_with_uid(
        &mut self,
        manifest: &acos_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<i32> {
        self.check_synthetic_install(manifest)?;
        if !(FIXTURE_UID..=LAST_APPLICATION_UID as i32).contains(&uid) {
            return Err(pms_bad_request(
                "installSyntheticPackage",
                format!(
                    "uid {uid} is outside the allocatable application uid range {FIXTURE_UID}..={LAST_APPLICATION_UID}"
                ),
            ));
        }
        if self.uid_packages.iter().any(|(entry_uid, _)| *entry_uid == uid)
            || self.packages.iter().any(|p| p.app.uid == uid)
        {
            return Err(pms_bad_request(
                "installSyntheticPackage",
                format!("uid {uid} is already assigned to another package"),
            ));
        }
        let record = InstalledPackage::from_synthetic_manifest(manifest, uid)?;
        self.uid_packages.push((uid, manifest.package.clone()));
        self.packages.push(record);
        self.publish_uid_grants();
        Ok(uid)
    }

    /// Install the synthetic host package, assigning the next fresh uid.
    pub fn install_synthetic(
        &mut self,
        manifest: &acos_apk::manifest::Manifest,
    ) -> Result<i32> {
        let uid = self.synthetic_install_uid(manifest)?;
        self.install_synthetic_with_uid(manifest, uid)
    }

    /// Remove only the owned synthetic package record and its exact uid mapping.
    pub fn remove_synthetic(&mut self, package: &str, uid: i32) -> bool {
        if package != crate::modules::gms::SYNTHETIC_PACKAGE {
            return false;
        }
        let Some(index) = self.packages.iter().position(|p| {
            p.package.package_name == crate::modules::gms::SYNTHETIC_PACKAGE
                && p.app.uid == uid
                && p.apk_path.as_os_str().is_empty()
                && p.package.signatures.is_empty()
                && p.package.signature_scheme == 0
        }) else {
            return false;
        };
        if index == self.primary {
            return false;
        }
        self.packages.remove(index);
        if index < self.primary {
            self.primary -= 1;
        }
        self.uid_packages
            .retain(|(entry_uid, name)| !(*entry_uid == uid && name == package));
        self.publish_uid_grants();
        true
    }

    /// Remove a non-primary installed package (used when hot-detaching a
    /// system-app module such as `system.settings`). Returns `true` if a
    /// package was removed.
    pub fn remove_package(&mut self, package: &str) -> bool {
        let Some(idx) = self
            .packages
            .iter()
            .position(|p| p.package.package_name == package)
        else {
            return false;
        };
        if idx == self.primary {
            return false;
        }
        self.packages.remove(idx);
        if idx < self.primary {
            self.primary -= 1;
        }
        self.uid_packages.retain(|(_, pkg)| pkg != package);
        if crate::modules::gms::is_microg_package(package) {
            self.deactivate_microg();
        } else {
            self.publish_uid_grants();
        }
        true
    }

    /// The next free uid for a new package.
    fn next_uid(&self) -> Result<i32> {
        self.fresh_application_uid("installPackage")
    }

    fn fresh_application_uid(&self, method: &str) -> Result<i32> {
        for uid in FIXTURE_UID..=LAST_APPLICATION_UID as i32 {
            let used = self
                .uid_packages
                .iter()
                .any(|(entry_uid, _)| *entry_uid == uid)
                || self.packages.iter().any(|p| p.app.uid == uid);
            if !used {
                return Ok(uid);
            }
        }
        Err(pms_bad_request(
            method,
            format!(
                "no free application uid in {FIXTURE_UID}..={LAST_APPLICATION_UID}"
            ),
        ))
    }

    /// The package under test.
    #[must_use]
    pub fn primary(&self) -> &InstalledPackage {
        &self.packages[self.primary]
    }

    /// The package under test, mutably.
    pub fn primary_mut(&mut self) -> &mut InstalledPackage {
        &mut self.packages[self.primary]
    }

    /// The installed application of the package under test.
    #[must_use]
    pub fn app(&self) -> &AppInfo {
        &self.primary().app
    }

    /// The package record of the package under test.
    #[must_use]
    pub fn package(&self) -> &PackageInfo {
        &self.primary().package
    }

    /// The declared providers of the package under test.
    #[must_use]
    pub fn providers(&self) -> &[ProviderInfo] {
        &self.primary().providers
    }

    /// The installed record for `package`. `None`/`""` is the package under
    /// test; an unknown name is `None` (the wire contract answers a null
    /// `ApplicationInfo`/`PackageInfo` and the client raises
    /// `NameNotFoundException`).
    #[must_use]
    pub fn lookup(&self, package: Option<&str>) -> Option<&InstalledPackage> {
        match package {
            None | Some("") => self.packages.get(self.primary),
            Some(name) => self
                .packages
                .iter()
                .find(|r| r.package.package_name == name),
        }
    }

    /// [`Self::lookup`] for a package query a guest sends: it also answers for
    /// the platform package. Host-side checks keep [`Self::lookup`], so they
    /// never pay for reading the image's `framework-res.apk`.
    #[must_use]
    pub fn query_package(&self, package: Option<&str>) -> Option<&InstalledPackage> {
        self.lookup(package)
            .or_else(|| {
                (package == Some(PLATFORM_PACKAGE))
                    .then(|| self.platform.record())
                    .flatten()
            })
            .or_else(|| package.and_then(synthetic_system_package))
    }

    /// Set or clear `ApplicationInfo.FLAG_STOPPED` on `package`.
    pub fn set_package_stopped(&mut self, package: &str, stopped: bool) -> bool {
        let Some(record) = self
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == package)
        else {
            return false;
        };
        for app in [&mut record.app, &mut record.package.application] {
            if stopped {
                app.flags |= FLAG_STOPPED;
            } else {
                app.flags &= !FLAG_STOPPED;
            }
        }
        true
    }

    /// Whether `package` carries `ApplicationInfo.FLAG_STOPPED`.
    #[must_use]
    pub fn is_package_stopped(&self, package: &str) -> bool {
        self.packages
            .iter()
            .find(|record| record.package.package_name == package)
            .is_some_and(|record| record.app.flags & FLAG_STOPPED != 0)
    }

    /// The installed record and the `<service>` declaration of `class` in
    /// `package`, if both exist (read-only; the job scheduler validates the
    /// component a `JobInfo` names against this).
    #[must_use]
    pub fn service_declaration(
        &self,
        package: &str,
        class: &str,
    ) -> Option<(&InstalledPackage, &ServiceInfo)> {
        if package.is_empty() {
            return None;
        }
        let record = self.lookup(Some(package))?;
        let service = record.services.iter().find(|s| s.name == class)?;
        Some((record, service))
    }

    /// `PackageManager.hasSystemFeature(name)`.
    ///
    /// Almost every name is a constant of the device profile. One is not:
    /// `android.software.webview` is true exactly when a WebView provider
    /// package is installed in this session (ADR-0031 — the provider is an
    /// ordinary system package, so the feature follows from the package table,
    /// not from a flag). That is also what the framework then checks next:
    /// `WebViewFactory.getProvider()` throws `UnsupportedOperationException`
    /// when this is false, exactly as on a phone without a provider.
    #[must_use]
    pub fn has_system_feature(&self, name: &str) -> bool {
        self.has_system_feature_version(name, 0)
    }

    #[must_use]
    pub fn has_system_feature_version(&self, name: &str, version: i32) -> bool {
        if name == crate::webview::WEBVIEW_FEATURE {
            return version <= 0 && self.has_webview_provider();
        }
        self.features.has_version(name, version)
    }

    /// Is a WebView provider package installed in this session?
    ///
    /// The provider is a system package baked into the session image, so the
    /// test is the same package-table lookup any other package gets.
    #[must_use]
    pub fn has_webview_provider(&self) -> bool {
        self.lookup(Some(crate::webview::PROVIDER_PACKAGE))
            .is_some()
    }

    /// The installed record and provider declaring `authority`, if any.
    #[must_use]
    pub fn provider_for_authority(
        &self,
        authority: &str,
    ) -> Option<(&InstalledPackage, &ProviderInfo)> {
        self.packages
            .iter()
            .find_map(|record| {
                record
                    .providers
                    .iter()
                    .find(|p| p.authority == authority)
                    .map(|p| (record, p))
            })
            .or_else(|| {
                if authority == crate::download_provider::DOWNLOAD_AUTHORITY {
                    let record = synthetic_system_package(DOWNLOADS_PACKAGE)?;
                    let provider = record.providers.first()?;
                    Some((record, provider))
                } else {
                    None
                }
            })
    }

    /// Publish `guest` as the installed APK's `sourceDir`/`publicSourceDir`.
    pub fn set_guest_apk_path(&mut self, guest: &str) {
        self.primary_mut().set_guest_apk_path(guest);
    }

    /// Locate and load the fixture APK, falling back to the baked-in values.
    #[must_use]
    pub fn hello_views() -> Self {
        let path = crate::workspace_path("fixtures/build/apps/hello-views.apk")
            .unwrap_or_else(|| PathBuf::from("fixtures/build/apps/hello-views.apk"));
        Self::from_apk(&path).unwrap_or_else(|_| Self::new())
    }

    /// `PackageManager.checkPermission` policy: the shared runtime table first,
    /// then the manifest's install-time grants.
    #[must_use]
    pub fn check_permission(&self, permission: &str) -> i32 {
        self.check_permission_for(None, permission)
    }

    /// [`PmsState::check_permission`] for a **named** package (MPROC1: the
    /// question is about the package the caller names, not the one under test).
    ///
    /// The runtime table is keyed by permission name and describes one package
    /// (ACOS installs one app per session). It answers for the package it was
    /// built for — and for a package name this session has no record of at all:
    /// there is exactly one runtime table, so a name the session cannot resolve
    /// cannot have a second one, and answering `-1` there is what made the PMS
    /// and the ATMS disagree about the session's one app (MODNOTIF2). A name that
    /// **is** installed is answered from its own manifest record, so a runtime
    /// grant made for the app under test never leaks to a second package.
    ///
    /// This is **the** answer both `IPackageManager.checkPermission` and the
    /// in-process accessors use (MODNOTIF2: one table, so the activity manager's
    /// and the package manager's `checkPermission` can never disagree).
    #[must_use]
    pub fn check_permission_for(&self, package: Option<&str>, permission: &str) -> i32 {
        const GRANTED: i32 = crate::permissions::PERMISSION_GRANTED;
        const DENIED: i32 = crate::permissions::PERMISSION_DENIED;
        let record = self.lookup(package);
        if let (Some(store), Some(record)) = (self.runtime_permissions.as_ref(), record) {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.shell_identity_allows_package(&record.package.package_name, permission) {
                return GRANTED;
            }
        }
        if permission == crate::modules::gms::SEND_PERMISSION {
            let Some(record) = record else {
                return DENIED;
            };
            let synthetic_owner_grant = record.package.package_name
                == crate::modules::gms::SYNTHETIC_PACKAGE
                && record
                    .declared_permissions
                    .iter()
                    .any(|declared| declared.name == permission)
                && record
                    .package
                    .requested_permissions
                    .iter()
                    .any(|requested| requested == permission)
                && record
                    .granted_permissions
                    .iter()
                    .any(|granted| granted == permission);
            return if synthetic_owner_grant {
                GRANTED
            } else {
                DENIED
            };
        }
        if permission == crate::modules::gms::MICROG_BROKER_APPOPS_PERMISSION {
            let Some(record) = record else {
                return DENIED;
            };
            let verified = self.microg_active.as_ref().is_some_and(|active| {
                active.packages.iter().any(|package| {
                    package.package == record.package.package_name
                        && package.uid == record.app.uid
                        && package.broker_permissions.iter().any(|allowed| allowed == permission)
                })
            });
            return if verified
                && record
                    .granted_permissions
                    .iter()
                    .any(|granted| granted == permission)
            {
                GRANTED
            } else {
                DENIED
            };
        }
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let describes_it = match record {
                Some(record) => store.package == record.package.package_name,
                None => true,
            };
            if describes_it && store.entry(permission).is_some() {
                return store.check(permission);
            }
        }
        let Some(record) = record else {
            // No record and no runtime answer: the permission is not granted to
            // anything this session knows.
            return DENIED;
        };
        if crate::modules::gms::is_microg_verified_permission(
            &record.package.package_name,
            permission,
        ) {
            if let Some(active) = self.microg_active.as_ref() {
                let verified = active.packages.iter().any(|package| {
                    package.package == record.package.package_name
                        && package.uid == record.app.uid
                        && (package
                            .location_permissions
                            .iter()
                            .any(|allowed| allowed == permission)
                            || package
                                .broker_permissions
                                .iter()
                                .any(|allowed| allowed == permission))
                });
                if verified
                    && record
                        .granted_permissions
                        .iter()
                        .any(|granted| granted == permission)
                {
                    return GRANTED;
                }
            }
        }
        let is_privileged_system = (record.app.flags & FLAG_SYSTEM) != 0
            && (record.app.private_flags & PRIVATE_FLAG_PRIVILEGED) != 0;
        if (!is_application_uid(record.app.uid as u32) || is_privileged_system)
            && record.granted_permissions.iter().any(|p| p == permission)
        {
            return GRANTED;
        }
        if crate::permissions::PermissionStore::is_install_time_grantable_with_declared(
            permission,
            &record.declared_permissions,
        ) && record.granted_permissions.iter().any(|p| p == permission)
        {
            GRANTED
        } else {
            DENIED
        }
    }

    /// Package name for a uid.
    #[must_use]
    pub fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.uid_packages
            .iter()
            .filter(|(u, _)| *u == uid)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// `IPackageManager.getNameForUid(int uid)`: the package the uid belongs
    /// to, or `None` (which the wire writes as a null string).
    ///
    /// AOSP answers the first package of the uid
    /// (`PackageManagerService.getNameForUid`) and null for a uid no package
    /// owns. The framework's permission check path asks this to turn a calling
    /// uid into a package (`ActivityManager.checkComponentPermission` ->
    /// `ContextImpl.checkComponentPermission`), so the answer must be the same
    /// uid table `getPackagesForUid` and the ATMS records use.
    #[must_use]
    pub fn name_for_uid(&self, uid: i32) -> Option<String> {
        self.packages_for_uid(uid).into_iter().next()
    }

    /// Every installed package's `(uid, package, manifest grants)`.
    ///
    /// This is what the one permission table needs to answer
    /// `IPermissionManager.checkUidPermission` (the framework's
    /// `Context.checkCallingPermission` path): the question is asked by **uid**,
    /// and only the package manager can say which package (and therefore which
    /// install-time grant set) a uid names.
    #[must_use]
    pub fn uid_grants(&self) -> Vec<(i32, String, Vec<String>)> {
        self.packages
            .iter()
            .map(|p| {
                (
                    p.app.uid,
                    p.app.package_name.clone(),
                    p.granted_permissions.clone(),
                )
            })
            .collect()
    }

    /// `(package, targetSdkVersion, requestLegacyExternalStorage)` of every
    /// installed package: the manifest half of the scoped storage rules.
    #[must_use]
    pub fn storage_targets(&self) -> Vec<(String, i32, bool)> {
        self.packages
            .iter()
            .map(|p| {
                (
                    p.app.package_name.clone(),
                    p.app.target_sdk,
                    p.app.private_flags & PRIVATE_FLAG_REQUEST_LEGACY_EXTERNAL_STORAGE != 0,
                )
            })
            .collect()
    }

    /// Republish [`Self::uid_grants`] into the session's permission table.
    ///
    /// Called whenever the installed set changes (first install, extra package):
    /// the table is shared with `ATMS`, `core`'s `IPermissionManager` and the
    /// `system.permissions` module, so one publish keeps all of them answering
    /// per-uid questions from the same data.
    /// Privileged system packages and their granted permissions.
    #[must_use]
    pub fn privileged_uid_grants(&self) -> Vec<(i32, String, Vec<String>)> {
        self.packages
            .iter()
            .filter(|p| {
                (p.app.flags & FLAG_SYSTEM) != 0
                    && (p.app.private_flags & PRIVATE_FLAG_PRIVILEGED) != 0
            })
            .map(|p| {
                (
                    p.app.uid,
                    p.app.package_name.clone(),
                    p.granted_permissions.clone(),
                )
            })
            .collect()
    }

    fn publish_uid_grants(&self) {
        let Some(store) = self.runtime_permissions.as_ref() else {
            return;
        };
        if let Ok(mut store) = store.lock() {
            store.set_uid_grants(self.uid_grants());
            store.set_storage_targets(self.storage_targets());
            store.set_microg_verified(self.microg_verified_grants());
            store.set_privileged_uid_grants(self.privileged_uid_grants());
        }
    }

    /// `COMPONENT_ENABLED_STATE_DEFAULT` (the stock value of
    /// `PackageManager.COMPONENT_ENABLED_STATE_DEFAULT`).
    pub const COMPONENT_ENABLED_STATE_DEFAULT: i32 = 0;
    /// `COMPONENT_ENABLED_STATE_ENABLED`.
    pub const COMPONENT_ENABLED_STATE_ENABLED: i32 = 1;
    /// `COMPONENT_ENABLED_STATE_DISABLED`.
    pub const COMPONENT_ENABLED_STATE_DISABLED: i32 = 2;
    /// `COMPONENT_ENABLED_STATE_DISABLED_USER`.
    pub const COMPONENT_ENABLED_STATE_DISABLED_USER: i32 = 3;
    /// `COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED`.
    pub const COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED: i32 = 4;

    /// `PackageManager.getComponentEnabledSetting(ComponentName, userId)`.
    ///
    /// ACOS installs one package for one user (`uid` on the fixture), so the
    /// userId is accepted and not part of the key: a setting recorded for the
    /// installed package is the answer for the installed app. A component that
    /// was never set answers `COMPONENT_ENABLED_STATE_DEFAULT`, exactly as
    /// `PackageManagerService.getComponentEnabledSetting` does.
    #[must_use]
    pub fn component_setting(&self, package: &str, class: &str) -> i32 {
        self.component_settings
            .iter()
            .find(|((p, c), _)| p == package && c == class)
            .map(|(_, state)| *state)
            .unwrap_or(Self::COMPONENT_ENABLED_STATE_DEFAULT)
    }

    /// `PackageManager.getApplicationEnabledSetting(packageName)`.
    #[must_use]
    pub fn application_setting(&self, package: &str) -> i32 {
        self.application_settings
            .iter()
            .find(|(p, _)| p == package)
            .map(|(_, state)| *state)
            .unwrap_or(Self::COMPONENT_ENABLED_STATE_DEFAULT)
    }

    /// Record an application-level enabled setting; `false` keeps the five
    /// valid `COMPONENT_ENABLED_STATE_*` values invariant.
    pub fn set_application_setting(&mut self, package: &str, new_state: i32) -> bool {
        if !(Self::COMPONENT_ENABLED_STATE_DEFAULT
            ..=Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED)
            .contains(&new_state)
        {
            return false;
        }
        match self
            .application_settings
            .iter_mut()
            .find(|(p, _)| p == package)
        {
            Some((_, state)) => *state = new_state,
            None => self
                .application_settings
                .push((package.to_string(), new_state)),
        }
        true
    }

    /// Whether an activity, alias, service or receiver is enabled: its
    /// `setComponentEnabledSetting` override, else its manifest state. A
    /// disabled application disables all of them.
    #[must_use]
    pub fn is_component_enabled(&self, package: &str, class: &str) -> bool {
        let record = self.lookup(Some(package));
        let application_disabled = match self.application_setting(package) {
            Self::COMPONENT_ENABLED_STATE_ENABLED => false,
            Self::COMPONENT_ENABLED_STATE_DISABLED
            | Self::COMPONENT_ENABLED_STATE_DISABLED_USER
            | Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => true,
            _ => record.is_some_and(|record| !record.app_enabled),
        };
        if application_disabled {
            return false;
        }
        match self.component_setting(package, class) {
            Self::COMPONENT_ENABLED_STATE_ENABLED => true,
            Self::COMPONENT_ENABLED_STATE_DISABLED
            | Self::COMPONENT_ENABLED_STATE_DISABLED_USER
            | Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => false,
            _ => record.is_none_or(|record| !record.manifest.disabled.contains(class)),
        }
    }

    /// Whether `package`'s manifest declares `class` as an activity, service,
    /// receiver or provider.
    #[must_use]
    pub fn has_declared_component(&self, package: &str, class: &str) -> bool {
        let Some(record) = self.lookup(Some(package)) else {
            return false;
        };
        record
            .manifest
            .activities
            .iter()
            .chain(&record.manifest.services)
            .chain(&record.manifest.receivers)
            .any(|component| component.class == class)
            || record
                .manifest
                .providers
                .iter()
                .any(|provider| provider.class == class)
    }

    /// Record a `setComponentEnabledSetting` override. Returns `false` (and
    /// changes nothing) when `new_state` is not one of the five stock values
    /// `PackageManagerService` accepts — the framework throws
    /// `IllegalArgumentException` for those, so the host must not store
    /// something the getter could then report as a valid setting.
    #[must_use]
    pub fn is_service_enabled(&self, package: &str, class: &str) -> bool {
        let Some((record, service)) = self.service_declaration(package, class) else {
            return false;
        };
        let application_disabled = match self.application_setting(package) {
            Self::COMPONENT_ENABLED_STATE_ENABLED => false,
            Self::COMPONENT_ENABLED_STATE_DISABLED
            | Self::COMPONENT_ENABLED_STATE_DISABLED_USER
            | Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => true,
            _ => !record.app_enabled,
        };
        if application_disabled {
            return false;
        }
        match self.component_setting(package, class) {
            Self::COMPONENT_ENABLED_STATE_ENABLED => true,
            Self::COMPONENT_ENABLED_STATE_DISABLED
            | Self::COMPONENT_ENABLED_STATE_DISABLED_USER
            | Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED => false,
            _ => service.enabled,
        }
    }

    pub fn set_component_setting(&mut self, package: &str, class: &str, new_state: i32) -> bool {
        if !(Self::COMPONENT_ENABLED_STATE_DEFAULT
            ..=Self::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED)
            .contains(&new_state)
        {
            return false;
        }
        match self
            .component_settings
            .iter_mut()
            .find(|((p, c), _)| p == package && c == class)
        {
            Some((_, state)) => *state = new_state,
            None => self
                .component_settings
                .push(((package.to_string(), class.to_string()), new_state)),
        }
        true
    }
}

impl Default for PmsState {
    fn default() -> Self {
        Self::new()
    }
}

/// `ComponentName` (`package`, `class`) from a decoded parcelable argument.
///
/// The image's `ComponentName.writeToParcel` writes `mPackage` then `mClass`,
/// which is also what `parcelable.rs`'s spec records; a missing argument is an
/// empty pair, so the getter answers DEFAULT instead of failing.
fn component_parts(component: Option<&Parcelable>) -> (String, String) {
    let package = component
        .and_then(|p| p.field(0))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let class = component
        .and_then(|p| p.field(1))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (package, class)
}

fn launch_mode_code(mode: Option<&str>) -> i32 {
    match mode {
        Some("singleTop") => 1,
        Some("singleTask") => 2,
        Some("singleInstance") => 3,
        Some("singleInstancePerTask") => 4,
        _ => 0,
    }
}

/// `IPackageManager` handler.
pub struct PmsService {
    state: Arc<Mutex<PmsState>>,
    wiring: crate::host::Wiring,
}

impl PmsService {
    /// Publish (or withdraw) one `hasSystemFeature` answer.
    ///
    /// A service module that makes a system feature real turns it on at attach
    /// and off at detach, so `hasSystemFeature` cannot disagree with the
    /// attached module set.
    pub fn set_system_feature(&mut self, name: &str, enabled: bool) -> crate::error::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.features.set(name, enabled);
        Ok(())
    }

    /// Wrap shared PMS state.
    #[must_use]
    pub fn new(state: Arc<Mutex<PmsState>>, wiring: crate::host::Wiring) -> Self {
        Self { state, wiring }
    }

    /// Replace the installed package with the APK being launched.
    ///
    /// `ServiceHost::standard()` seeds the PMS with the `hello-views` fixture;
    /// the launch path re-points it at the real APK before the framework asks
    /// for `getApplicationInfo`. A missing APK is a structured error, never a
    /// silent fallback to the previous package.
    pub fn set_package_from_apk(&mut self, apk_path: &Path) -> Result<()> {
        self.set_package_from_apk_as(apk_path, None)
    }

    /// The shared PMS state (MPROC7: the peer resolves the `ApplicationInfo` and
    /// the `ActivityInfo` of a launch the host encodes itself).
    #[must_use]
    pub fn shared_state(&self) -> Arc<Mutex<PmsState>> {
        Arc::clone(&self.state)
    }

    /// The same install with the APK path the **guest** uses.
    ///
    /// `sourceDir`/`publicSourceDir` are what
    /// `PackageManager.getResourcesForApplication` passes to
    /// `ResourcesManager.getResources`, so the value the PMS publishes has to be
    /// a path the caller can open. In the confined ART guest that is
    /// `/data/app/<name>.apk` (the APK is read-only-bound there), not the host
    /// file the parser read: publishing the host path made every
    /// `PackageItemInfo.loadXmlMetaData` (`FileProvider`'s
    /// `FILE_PROVIDER_PATHS` XML) fail with
    /// `ApkAssets.nativeLoad: Failed to load asset path <host path>`.
    pub fn set_package_from_apk_as(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
    ) -> Result<()> {
        self.set_package_from_apks_as(apk_path, guest_source_dir, &[])
    }

    /// Replace the primary installed package with a base APK plus split APKs.
    pub fn set_package_from_apks_as(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
        splits: &[(PathBuf, String)],
    ) -> Result<()> {
        self.set_package_from_apks_as_with_layout(
            apk_path,
            guest_source_dir,
            splits,
            &acos_apk::AbiPolicy::x86_64_only(),
            None,
        )
    }

    /// Replace the primary installed package with the session's ABI policy and native layout.
    pub fn set_package_from_apks_as_with_layout(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
        splits: &[(PathBuf, String)],
        policy: &acos_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
    ) -> Result<()> {
        let mut state = PmsState::from_apks_with_policy(apk_path, splits, policy)?;
        if let Some(guest) = guest_source_dir {
            state.set_guest_apk_path(guest);
        }
        if let Some(layout) = layout {
            if let Some(record) = state.packages.get_mut(0) {
                record.set_guest_native_layout(layout);
            }
        }
        let mut guard = self.state.lock().unwrap();
        let old_primary = guard.primary;
        let preserved: Vec<InstalledPackage> = guard
            .packages
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != old_primary)
            .map(|(_, record)| record.clone())
            .collect();
        let preserved_names: std::collections::BTreeSet<String> = preserved
            .iter()
            .map(|record| record.package.package_name.clone())
            .collect();
        let incoming = state.primary().clone();
        if preserved_names.contains(&incoming.package.package_name) {
            return Err(pms_bad_request(
                "installPackage",
                format!(
                    "package {} collides with a preserved package",
                    incoming.package.package_name
                ),
            ));
        }
        let preserved_uid_collision = preserved
            .iter()
            .any(|record| record.app.uid == incoming.app.uid)
            || guard.uid_packages.iter().any(|(uid, name)| {
                *uid == incoming.app.uid && preserved_names.contains(name)
            });
        if preserved_uid_collision {
            return Err(pms_bad_request(
                "installPackage",
                format!("uid {} collides with a preserved package", incoming.app.uid),
            ));
        }
        let incoming_declares_send = incoming
            .declared_permissions
            .iter()
            .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION);
        let preserved_owns_send = preserved.iter().any(|record| {
            record.package.package_name == crate::modules::gms::SYNTHETIC_PACKAGE
                || record
                    .declared_permissions
                    .iter()
                    .any(|declared| declared.name == crate::modules::gms::SEND_PERMISSION)
        });
        if incoming_declares_send && preserved_owns_send {
            return Err(pms_bad_request(
                "installPackage",
                format!(
                    "package {} cannot declare {}; the permission is owned by the synthetic gms package",
                    incoming.package.package_name,
                    crate::modules::gms::SEND_PERMISSION
                ),
            ));
        }
        /*
        The session's one permission table outlives a package replacement. It
        is the table `ATMS`, `core`'s `IPermissionManager` and the
        `system.permissions` module all read (MODNOTIF2), and BINDERPID's
        per-uid check reads its uid -> package/grants snapshot. Replacing the
        package state without re-publishing would leave both describing the
        *previous* APK.

        SYSUI1: the runtime-permission table describes the session's one app,
        and the in-process package manager is seeded with the `hello-views`
        fixture before boot, so the table is re-pointed here before any guest
        can ask.
        */
        state.runtime_permissions = guard.runtime_permissions.clone();
        state.appops = guard.appops.clone();
        // S3: so does the session's probe counter (`gms_probed`).
        state.prompts = guard.prompts.clone();
        state.microg_pending = guard.microg_pending.clone();
        state.microg_active = guard.microg_active.clone();
        // MODFILL: the feature table outlives a package replacement too. A
        // service module turns its system features on at attach
        // (`ModuleManifest::features`), and the session attaches its modules
        // *before* it installs the launched APK, so a fresh `FeatureTable` here
        // silently withdrew every module feature (`android.hardware.wifi`,
        // `.telephony`, `.bluetooth`, ...) at launch while the module stayed
        // attached: `hasSystemFeature` disagreed with the attached set, and
        // `WifiManager` (whose factory is gated on FEATURE_WIFI) was null.
        state.features = guard.features.clone();
        state.platform = guard.platform.clone();
        state.primary = 0;
        state.packages.extend(preserved.iter().cloned());
        for record in &preserved {
            let present = state.uid_packages.iter().any(|(uid, name)| {
                *uid == record.app.uid && name == &record.package.package_name
            });
            if !present {
                state
                    .uid_packages
                    .push((record.app.uid, record.package.package_name.clone()));
            }
        }
        for (uid, name) in &guard.uid_packages {
            if preserved_names.contains(name)
                && !state
                    .uid_packages
                    .iter()
                    .any(|(entry_uid, entry_name)| entry_uid == uid && entry_name == name)
            {
                state.uid_packages.push((*uid, name.clone()));
            }
        }
        state.publish_uid_grants();
        if let Some(store) = state.runtime_permissions.clone() {
            let primary = state.primary();
            let declared_install_time = if primary.package.requested_permissions.is_empty() {
                primary.granted_permissions.clone()
            } else {
                primary.package.requested_permissions.clone()
            };
            let (package, declared) = (
                primary.package.package_name.clone(),
                primary.declared_permissions.clone(),
            );
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.set_install_time(&package, &declared_install_time);
            store.set_declared_permissions(&package, &declared);
            store.set_uid_grants(state.uid_grants());
            store.set_microg_verified(state.microg_verified_grants());
            store.set_privileged_uid_grants(state.privileged_uid_grants());
        }
        *guard = state;
        Ok(())
    }

    /// MPROC1: install **one more** package into this session without touching
    /// the packages already installed. Returns the uid the install assigned.
    ///
    /// The launched APK is installed first ([`Self::set_package_from_apk_as`],
    /// which replaces the session state); every extra APK then goes through
    /// here, so installing the second package cannot drop the first.
    pub fn install_extra_package_from_apk_as(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
    ) -> Result<i32> {
        self.state.lock().unwrap().install_extra_with(
            apk_path,
            guest_source_dir,
            guest_native_lib_dir,
        )
    }

    /// Install one extra package with split APKs into this session.
    pub fn install_extra_package_from_apks_as(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(PathBuf, String)],
    ) -> Result<i32> {
        self.install_extra_package_from_apks_as_with_layout(
            apk_path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
            &acos_apk::AbiPolicy::x86_64_only(),
            None,
        )
    }

    /// Install an extra package with the session ABI policy and native layout.
    pub fn install_extra_package_from_apks_as_with_layout(
        &mut self,
        apk_path: &Path,
        guest_source_dir: Option<&str>,
        guest_native_lib_dir: Option<&str>,
        splits: &[(PathBuf, String)],
        policy: &acos_apk::AbiPolicy,
        layout: Option<&crate::native_libs::NativeLibLayout>,
    ) -> Result<i32> {
        self.state.lock().unwrap().install_extra_with_splits_layout(
            apk_path,
            guest_source_dir,
            guest_native_lib_dir,
            splits,
            policy,
            layout,
        )
    }

    /// Remove a non-primary installed package from PMS.
    pub fn remove_package(&mut self, package: &str) -> bool {
        self.state.lock().unwrap().remove_package(package)
    }

    /// The installed record for `package`. `None`/`""` is the package under
    /// test; an unknown name is the wire's null reply (the client raises
    /// `NameNotFoundException` itself, K3b), so it is not a service error.
    fn lookup<'a>(state: &'a PmsState, package: Option<&str>) -> Result<&'a InstalledPackage> {
        state
            .query_package(package)
            .ok_or_else(|| ServiceError::UnknownService {
                name: package.unwrap_or_default().to_string(),
            })
    }

    /// Record the resolved package for the materialiser.
    fn cache(record: &InstalledPackage) {
        cache_description(PmsDescription {
            app: record.app.clone(),
            package: record.package.clone(),
        });
    }
}

impl ServiceObject for PmsService {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.content.pm.IPackageManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut state = self.state.lock().unwrap();
        // The materialiser reads the package of the *resolved* record; this
        // seeds it with the package under test and every branch that resolves
        // a package overwrites it before the reply is materialised.
        Self::cache(state.primary());
        let reply = match method.name.as_str() {
            // K3b: an unknown package is **not** an error on the wire. The
            // image's `IPackageManager` replies with a null `ApplicationInfo`/
            // `PackageInfo` and the client (`ApplicationPackageManager`,
            // `getApplicationInfoAsUser`/`getPackageInfoAsUser`) raises
            // `PackageManager.NameNotFoundException` itself. Sending a parcel
            // exception here made the app see `IllegalArgumentException`
            // instead of the exception it catches, which is what stopped vlc on
            // `getPackageInfo("com.google.android.gsf")` (K2 §6).
            // K3d: the `flags` argument (a `long` on API 34) is honoured for
            // `GET_META_DATA` on every `PackageItemInfo` reply, exactly as
            // `PackageParser.generate*Info` does; without the flag the
            // `metaData` field is null.
            "currentToCanonicalPackageNames" | "canonicalToCurrentPackageNames" => {
                vec![args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| Value::StringArray(Some(Vec::new())))]
            }
            "getApplicationInfo" => {
                let package = args.first().and_then(Value::as_str);
                let flags = flags_arg(args, 1);
                let info = match Self::lookup(&state, package) {
                    Ok(record) => {
                        trace_query(
                            "getApplicationInfo",
                            package.unwrap_or(""),
                            flags,
                            record.app.meta_data.len(),
                        );
                        Self::cache(record);
                        record.app.to_parcelable_with_flags(flags)
                    }
                    Err(ServiceError::UnknownService { .. }) => {
                        state.note_gms_package_probe("getApplicationInfo", package);
                        Parcelable::Null
                    }
                    Err(e) => return Err(e),
                };
                vec![Value::TypedObject(info)]
            }
            "getPackageInfo" | "getPackageInfoVersioned" => {
                let package = if method.name == "getPackageInfoVersioned" {
                    args.first()
                        .and_then(Value::as_parcelable)
                        .and_then(|p| p.field(0))
                        .and_then(Value::as_str)
                } else {
                    args.first().and_then(Value::as_str)
                };
                let flags = flags_arg(args, 1);
                trace_query(
                    "getPackageInfo",
                    package.unwrap_or(""),
                    flags,
                    state.package().requested_permissions.len(),
                );
                let info = match Self::lookup(&state, package) {
                    Ok(record) => {
                        Self::cache(record);
                        let value = state.package_info_for_reply(record, flags);
                        dump_reply(
                            &format!("pms.getPackageInfo.{}", record.package.package_name),
                            &value,
                        );
                        value
                    }
                    Err(ServiceError::UnknownService { .. }) => {
                        state.note_gms_package_probe("getPackageInfo", package);
                        Parcelable::Null
                    }
                    Err(e) => return Err(e),
                };
                vec![Value::TypedObject(info)]
            }
            "getActivityInfo" => {
                let component = args.first().and_then(Value::as_parcelable);
                // `ComponentName.writeToParcel` writes `mPackage` then `mClass`.
                let (component_package, name) = component_parts(component);
                let record = state.lookup(Some(&component_package));
                let activity = record.and_then(|r| {
                    r.package
                        .activities
                        .iter()
                        .find(|a| a.name == name)
                        .cloned()
                });
                cache_activity_info(activity.clone().map(|a| {
                    (
                        record.map_or_else(|| state.primary().app.clone(), |r| r.app.clone()),
                        a,
                    )
                }));
                let flags = flags_arg(args, 1);
                vec![match (activity, record) {
                    (Some(a), Some(r)) => {
                        Self::cache(r);
                        Value::TypedObject(a.to_parcelable_with_flags(&r.app, flags))
                    }
                    _ => Value::TypedObject(Parcelable::Null),
                }]
            }
            "getServiceInfo" => {
                // `getServiceInfo(ComponentName, long flags, int userId)`.
                let component = args.first().and_then(Value::as_parcelable);
                let (component_package, name) = component_parts(component);
                let record = state.lookup(Some(&component_package));
                let service =
                    record.and_then(|r| r.services.iter().find(|s| s.name == name).cloned());
                let flags = flags_arg(args, 1);
                vec![match (service, record) {
                    (Some(s), Some(r)) => {
                        Self::cache(r);
                        let split = r.manifest.component_splits.get(&s.name).map(String::as_str);
                        Value::TypedObject(s.to_parcelable_with_flags_enabled_and_split(
                            &r.app, flags, s.enabled, split,
                        ))
                    }
                    _ => Value::TypedObject(Parcelable::Null),
                }]
            }
            "getProviderInfo" => {
                let component = args.first().and_then(Value::as_parcelable);
                let (component_package, name) = component_parts(component);
                let record = state.lookup(Some(&component_package));
                let provider =
                    record.and_then(|r| r.providers.iter().find(|p| p.name == name).cloned());
                let flags = flags_arg(args, 1);
                trace_query(
                    "getProviderInfo",
                    &name,
                    flags,
                    provider.as_ref().map_or(0, |p| p.meta_data.len()),
                );
                vec![match (provider, record) {
                    (Some(p), Some(r)) => {
                        Self::cache(r);
                        let split = r.manifest.component_splits.get(&p.name).map(String::as_str);
                        Value::TypedObject(p.to_parcelable_with_flags_and_split(&r.app, flags, split))
                    }
                    _ => Value::TypedObject(Parcelable::Null),
                }]
            }
            "getReceiverInfo" => {
                let component = args.first().and_then(Value::as_parcelable);
                let (component_package, name) = component_parts(component);
                let flags = flags_arg(args, 1);
                let record = state.lookup(Some(&component_package));
                let answer = record.and_then(|r| {
                    let declared = r.manifest.receivers.iter().find(|receiver| {
                        receiver.package == component_package && receiver.class == name
                    })?;
                    let enabled = state.is_component_enabled(&component_package, &name);
                    if !enabled && flags & MATCH_DISABLED_COMPONENTS == 0 {
                        return None;
                    }
                    let split = r.manifest.component_splits.get(&declared.class).cloned();
                    let info = ActivityInfo {
                        name: declared.class.clone(),
                        package_name: declared.package.clone(),
                        launch_mode: 0,
                        document_launch_mode: 0,
                        declared: ActivityDeclaration {
                            split_name: split,
                            ..Default::default()
                        },
                        max_recents: 0,
                        flags: 0,
                        theme: 0,
                        label_res: 0,
                        non_localized_label: None,
                        exported: declared.exported,
                        parent_activity_name: String::new(),
                        meta_data: Vec::new(),
                    }
                    .to_parcelable_with_flags_and_enabled(&r.app, flags, enabled);
                    Some((r, info))
                });
                vec![match answer {
                    Some((r, info)) => {
                        Self::cache(r);
                        Value::TypedObject(info)
                    }
                    None => Value::TypedObject(Parcelable::Null),
                }]
            }
            "getModuleInfo" => {
                let [Value::Str(_), Value::Int(_)] = args else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "getModuleInfo expects (String packageName, int flags)".into(),
                    });
                };
                vec![Value::TypedObject(Parcelable::Null)]
            }
            "notifyPackageUse" => {
                let [Value::Str(package), Value::Int(reason)] = args else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "notifyPackageUse expects (String packageName, int reason)".into(),
                    });
                };
                if let Some(package) = package {
                    state.package_uses.push((package.clone(), *reason));
                }
                Vec::new()
            }
            "getApplicationEnabledSetting" => {
                let [Value::Str(package), Value::Int(_)] = args else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "getApplicationEnabledSetting expects (String packageName, int userId)"
                            .into(),
                    });
                };
                vec![Value::Int(
                    state.application_setting(package.as_deref().unwrap_or_default()),
                )]
            }
            "setApplicationEnabledSetting" => {
                let [Value::Str(package), Value::Int(new_state), Value::Int(_flags), Value::Int(_user_id), Value::Str(_calling_package)] =
                    args
                else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "setApplicationEnabledSetting expects (String packageName, int newState, int flags, int userId, String callingPackage)"
                            .into(),
                    });
                };
                let package = package.as_deref().unwrap_or_default();
                if !state.set_application_setting(package, *new_state) {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: format!(
                            "setApplicationEnabledSetting: newState {new_state} is not a COMPONENT_ENABLED_STATE_* value"
                        ),
                    });
                }
                Vec::new()
            }
            "getSystemSharedLibraryNames" => {
                let names = SystemLibraries::current().system_shared_library_names();
                vec![if names.is_empty() {
                    Value::StringArray(None)
                } else {
                    Value::StringArray(Some(names.into_iter().map(Some).collect()))
                }]
            }
            "getServicesSystemSharedLibraryPackageName"
            | "getSharedSystemSharedLibraryPackageName" => {
                vec![Value::Str(Some(EXT_SERVICES_PACKAGE.to_string()))]
            }
            "isProtectedBroadcast" => {
                let [Value::Str(action)] = args else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "isProtectedBroadcast expects (String action)".into(),
                    });
                };
                vec![Value::Bool(
                    action
                        .as_deref()
                        .is_some_and(crate::ams::is_protected_broadcast),
                )]
            }
            "getSharedLibraries" => {
                let libraries = SystemLibraries::current();
                let platform = state.query_package(Some(PLATFORM_PACKAGE));
                let mut items = Vec::new();
                if platform.is_some() {
                    for entry in libraries.entries() {
                        let mut info = entry.info.clone();
                        info.dependent_packages =
                            packages_using_library(&state, platform, &entry.info.name);
                        items.push(Value::Parcelable(info.to_parcelable()));
                    }
                }
                vec![Value::TypedObject(if items.is_empty() {
                    Parcelable::Null
                } else {
                    parcelable::parceled_list_of(items)
                })]
            }
            "getDeclaredSharedLibraries" => {
                let declaring = args.first().and_then(Value::as_str);
                let libraries = SystemLibraries::current();
                let platform = state.query_package(Some(PLATFORM_PACKAGE));
                let declaring_record = declaring.and_then(|name| state.query_package(Some(name)));
                let mut items = Vec::new();
                if let (Some(declaring), Some(declaring_record)) = (declaring, declaring_record) {
                    let _ = &platform;
                    for entry in libraries.entries() {
                        let entry_declaring = entry
                            .info
                            .declaring_package
                            .as_ref()
                            .map(|vp| vp.package_name.as_str());
                        if entry_declaring != Some(declaring) {
                            continue;
                        }
                        let mut info = entry.info.clone();
                        info.dependent_packages =
                            packages_using_library(&state, platform, &entry.info.name);
                        let _ = declaring_record;
                        items.push(Value::Parcelable(info.to_parcelable()));
                    }
                }
                vec![Value::TypedObject(if items.is_empty() {
                    Parcelable::Null
                } else {
                    parcelable::parceled_list_of(items)
                })]
            }
            "getPackagesForUid" => {
                let uid = args.first().and_then(Value::as_int).unwrap_or(FIXTURE_UID);
                let packages = state.packages_for_uid(uid);
                vec![if packages.is_empty() {
                    Value::StringArray(None)
                } else {
                    Value::StringArray(Some(packages.into_iter().map(Some).collect()))
                }]
            }
            // `checkUidPermission(String permission, int uid) -> int`: the
            // permission answer **for a uid**, which is what the framework's
            // `ActivityManager.checkComponentPermission` (and therefore
            // `Context.checkCallingPermission`) asks. Answered from the one
            // shared table, so it cannot disagree with
            // `IPermissionManager.checkUidPermission` or `checkPermission`.
            "checkUidPermission" => {
                let permission = args.first().and_then(Value::as_str).unwrap_or_default();
                let uid = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let answer = state
                    .runtime_permissions
                    .as_ref()
                    .map(|store| {
                        let store = store
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        store.check_uid_permission(uid as u32, permission)
                    })
                    .unwrap_or_else(|| state.check_permission_for(None, permission));
                vec![Value::Int(answer)]
            }
            // `getNameForUid(int uid) -> String`: the uid's package, null when
            // no package owns it (`PackageManagerService.getNameForUid`).
            // `Context.checkCallingPermission` reaches it through the framework
            // to turn the calling uid into a package name.
            "getNameForUid" => {
                let uid = args.first().and_then(Value::as_int).unwrap_or(FIXTURE_UID);
                vec![Value::Str(state.name_for_uid(uid))]
            }
            "getPackageUid" => {
                let package = args.first().and_then(Value::as_str);
                match Self::lookup(&state, package) {
                    Ok(record) => vec![Value::Int(record.app.uid)],
                    Err(_) => {
                        state.note_gms_package_probe("getPackageUid", package);
                        vec![Value::Int(-1)]
                    }
                }
            }
            "hasSystemFeature" => {
                let name = args.first().and_then(Value::as_str).unwrap_or_default();
                let version = args.get(1).and_then(Value::as_int).unwrap_or(0);
                vec![Value::Bool(state.has_system_feature_version(name, version))]
            }
            // `getSystemAvailableFeatures() : ParceledListSlice<FeatureInfo>`.
            // The answer is the declared feature table, so
            // `PackageManager.getSystemAvailableFeatures()` on this device
            // returns exactly what `hasSystemFeature` would confirm — no feature
            // is listed that is not also answered true, and a `false` entry
            // stays absent (the platform omits disabled features).
            "getSystemAvailableFeatures" => {
                // The webview feature is not a constant: it is present exactly
                // when the provider package is installed (ADR-0031).
                let webview = state
                    .has_webview_provider()
                    .then_some((crate::webview::WEBVIEW_FEATURE, true, 0));
                let items = state
                    .features
                    .declared()
                    .into_iter()
                    .chain(webview)
                    .filter(|(_, enabled, _)| *enabled)
                    .map(|(name, _, version)| {
                        Value::Parcelable(Parcelable::ordered(
                            "android.content.pm.FeatureInfo",
                            vec![
                                Value::Str(Some(name.to_string())),
                                Value::Int(version),
                                Value::Int(0),
                                Value::Int(0),
                            ],
                        ))
                    })
                    .collect();
                vec![Value::Parcelable(crate::parcelable::parceled_list_of(
                    items,
                ))]
            }
            "notifyDexLoad" => {
                // `Map<String,String>` after the package name: W26's
                // `codec::read_args_override` decodes the image's writer
                // (`writeInt(size)` + size x `writeString(key), writeString(value)`),
                // which the generated table had as `[I32, I32]`.
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let dex_files = match args.get(1) {
                    Some(Value::Map(map)) => map.as_ref().map_or(0, Vec::len),
                    _ => 0,
                };
                let loader = args.get(2).and_then(Value::as_str).unwrap_or_default();
                state
                    .dex_loads
                    .push((package.to_string(), loader.to_string(), dex_files));
                Vec::new()
            }
            "checkPermission" => {
                // `checkPermission(String permName, String pkgName, int userId)`.
                // The answer is the *named* package's grant, not the package
                // under test's — through the one runtime table when the name is
                // the package that table describes (MODNOTIF2), and that
                // package's manifest grants otherwise.
                let permission = args.first().and_then(Value::as_str).unwrap_or_default();
                let package = args.get(1).and_then(Value::as_str);
                state.note_gms_package_probe("checkPermission", package);
                vec![Value::Int(state.check_permission_for(package, permission))]
            }
            // A component that no installed package declares is a null reply;
            // the client raises `NameNotFoundException` from it.
            "getInstrumentationInfoAsUser" => {
                let (package, class) = component_parts(args.first().and_then(Value::as_parcelable));
                let info = (!package.is_empty())
                    .then(|| state.lookup(Some(&package)))
                    .flatten()
                    .and_then(|record| {
                        let declared = record.instrumentations.iter().find(|i| i.name == class)?;
                        Some(record.instrumentation_info(declared))
                    });
                vec![Value::TypedObject(info.unwrap_or(Parcelable::Null))]
            }
            // `queryInstrumentationAsUser(String targetPackage, int flags, int userId)`;
            // a null target selects every declared instrumentation.
            "queryInstrumentationAsUser" => {
                let target = args.first().and_then(Value::as_str).filter(|t| !t.is_empty());
                let found = state
                    .packages
                    .iter()
                    .flat_map(|record| record.instrumentations.iter().map(move |i| (record, i)))
                    .filter(|(_, i)| target.map_or(true, |t| t == i.target_package))
                    .map(|(record, i)| Value::Parcelable(record.instrumentation_info(i)))
                    .collect();
                vec![Value::TypedObject(crate::parcelable::parceled_list_of(found))]
            }
            "getInstallerPackageName" => {
                let package = args.first().and_then(Value::as_str);
                match Self::lookup(&state, package) {
                    Ok(record) => vec![Value::Str(record.installer_package.clone())],
                    _ => {
                        state.note_gms_package_probe("getInstallerPackageName", package);
                        vec![Value::Str(None)]
                    }
                }
            }
            // W32: `IPackageManager.getComponentEnabledSetting` (code 85)
            // `(ComponentName, userId) -> int` and
            // `setComponentEnabledSetting` (code 83)
            // `(ComponentName, newState, flags, userId, callingPackage) -> void`.
            // The wire order is the image's `$Stub$Proxy`/`$Stub` order from the
            // generated table; `ComponentName.writeToParcel` is `package`,
            // `class`. Stock answers DEFAULT (0) until something sets a value.
            "getComponentEnabledSetting" => {
                let (package, class) = component_parts(args.first().and_then(Value::as_parcelable));
                let _user_id = args.get(1).and_then(Value::as_int).unwrap_or(0);
                vec![Value::Int(state.component_setting(&package, &class))]
            }
            "setComponentEnabledSetting" => {
                let (package, class) = component_parts(args.first().and_then(Value::as_parcelable));
                let new_state = args.get(1).and_then(Value::as_int).unwrap_or(-1);
                let _flags = args.get(2).and_then(Value::as_int).unwrap_or(0);
                let _user_id = args.get(3).and_then(Value::as_int).unwrap_or(0);
                let _calling_package = args.get(4).and_then(Value::as_str).unwrap_or_default();
                if !state.set_component_setting(&package, &class, new_state) {
                    // The framework's own reply to an invalid state is a
                    // `SecurityException`/`IllegalArgumentException`; there is
                    // no valid AIDL value, so nothing is stored and the
                    // request is reported as a bad request.
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: format!(
                            "setComponentEnabledSetting: newState {new_state} is not a \
                             COMPONENT_ENABLED_STATE_* value"
                        ),
                    });
                }
                Vec::new()
            }
            "setComponentEnabledSettings" => {
                let bad = |detail: String| ServiceError::BadRequest {
                    interface: interface.to_string(),
                    method: method.name.clone(),
                    detail,
                };
                let [Value::List(settings), Value::Int(_user_id), Value::Str(_calling_package)] =
                    args
                else {
                    return Err(bad(
                        "setComponentEnabledSettings expects (List settings, int userId, String callingPackage)"
                            .into(),
                    ));
                };
                let Some(entries) = settings else {
                    return Err(bad("The list of enabled settings is empty".into()));
                };
                if entries.is_empty() {
                    return Err(bad("The list of enabled settings is empty".into()));
                }
                let mut planned: Vec<(bool, String, String, i32)> =
                    Vec::with_capacity(entries.len());
                let mut seen_components: std::collections::BTreeSet<(String, String)> =
                    std::collections::BTreeSet::new();
                let mut seen_packages: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                let mut kill_flags: std::collections::BTreeMap<String, i32> =
                    std::collections::BTreeMap::new();
                for (index, entry) in entries.iter().enumerate() {
                    let Value::Parcelable(Parcelable::Ordered { class, values }) = entry else {
                        return Err(bad(format!(
                            "setting {index}: expected ComponentEnabledSetting"
                        )));
                    };
                    if class != "android.content.pm.PackageManager$ComponentEnabledSetting"
                        || values.len() != 4
                    {
                        return Err(bad(format!(
                            "setting {index}: expected ComponentEnabledSetting with 4 fields"
                        )));
                    }
                    let package_field = match &values[0] {
                        Value::Str(name) => name.as_deref(),
                        other => {
                            return Err(bad(format!("setting {index} packageName: {other:?}")));
                        }
                    };
                    let component = match &values[1] {
                        Value::Parcelable(Parcelable::Null) => None,
                        Value::Parcelable(component @ Parcelable::Ordered { class, .. })
                            if class == "android.content.ComponentName" =>
                        {
                            Some(component)
                        }
                        other => {
                            return Err(bad(format!("setting {index} componentName: {other:?}")));
                        }
                    };
                    let enabled_state = values[2].as_int().ok_or_else(|| {
                        bad(format!("setting {index} enabledState: {:?}", values[2]))
                    })?;
                    let enabled_flags = values[3].as_int().ok_or_else(|| {
                        bad(format!("setting {index} enabledFlags: {:?}", values[3]))
                    })?;
                    if !(PmsState::COMPONENT_ENABLED_STATE_DEFAULT
                        ..=PmsState::COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED)
                        .contains(&enabled_state)
                    {
                        return Err(bad(format!(
                            "Invalid new component state: {enabled_state}"
                        )));
                    }
                    if enabled_flags & !0x3 != 0 {
                        return Err(bad(format!(
                            "Invalid component enabled flags: {enabled_flags}"
                        )));
                    }
                    let (is_component, package, class_name) = if let Some(component) = component {
                        let (package, class_name) = component_parts(Some(component));
                        if package.is_empty() || class_name.is_empty() {
                            return Err(bad(format!(
                                "setting {index}: componentName has an empty package or class"
                            )));
                        }
                        (true, package, class_name)
                    } else {
                        let Some(package) = package_field.filter(|package| !package.is_empty())
                        else {
                            return Err(bad(format!(
                                "setting {index}: has neither packageName nor componentName"
                            )));
                        };
                        (false, package.to_string(), String::new())
                    };
                    if state.lookup(Some(&package)).is_none() {
                        return Err(bad(if is_component {
                            format!("Unknown component: {package}/{class_name}")
                        } else {
                            format!("Unknown package: {package}")
                        }));
                    }
                    if is_component && !state.has_declared_component(&package, &class_name) {
                        return Err(bad(format!(
                            "Component class {class_name} does not exist in {package}"
                        )));
                    }
                    if entries.len() > 1 {
                        if is_component {
                            if !seen_components
                                .insert((package.clone(), class_name.clone()))
                            {
                                return Err(bad(format!(
                                    "The component {package}/{class_name} is duplicated"
                                )));
                            }
                            match kill_flags.get(&package) {
                                Some(existing)
                                    if (existing & 0x1) != (enabled_flags & 0x1) =>
                                {
                                    return Err(bad(format!(
                                        "A conflict of the DONT_KILL_APP flag between components in the package {package}"
                                    )));
                                }
                                Some(_) => {}
                                None => {
                                    kill_flags.insert(package.clone(), enabled_flags);
                                }
                            }
                        } else if !seen_packages.insert(package.clone()) {
                            return Err(bad(format!("The package {package} is duplicated")));
                        }
                    }
                    planned.push((is_component, package, class_name, enabled_state));
                }
                for (is_component, package, class_name, enabled_state) in planned {
                    if is_component {
                        state.set_component_setting(&package, &class_name, enabled_state);
                    } else {
                        state.set_application_setting(&package, enabled_state);
                    }
                }
                Vec::new()
            }
            // W32: `IPackageManager.queryProperty(String, userId) ->
            // ParceledListSlice<Property>`. `acos-apk` parses no `<property>`
            // manifest elements (API 31+ `android:property`), so the honest
            // stock answer is the empty result — the typed `null` slice the
            // framework's `queryProperty` caller turns into an empty list,
            // never a fabricated `Property`.
            "queryProperty" => vec![Value::TypedObject(Parcelable::Null)],
            // `getPropertyAsUser(String propertyName, String packageName, String
            // className, int userId) -> PackageManager.Property`: same reason.
            // `ApplicationPackageManager` turns the `null` into
            // `NameNotFoundException`, AOSP's "property not declared" path.
            "getPropertyAsUser" => vec![Value::TypedObject(Parcelable::Null)],
            "resolveContentProvider" => {
                // `resolveContentProvider(String authority, long flags, int userId)`.
                // This is the call `androidx.core.content.FileProvider` makes
                // with `GET_META_DATA` to read its `FILE_PROVIDER_PATHS` XML,
                // and what `ContentResolver` uses for a provider it has not
                // published yet; `PackageInfoUtils.generateProviderInfo` gates
                // the metadata `Bundle` on the same flag.
                let authority = args.first().and_then(Value::as_str).unwrap_or_default();
                let flags = flags_arg(args, 1);
                let found = state.provider_for_authority(authority);
                trace_query(
                    "resolveContentProvider",
                    authority,
                    flags,
                    found.as_ref().map_or(0, |(_, p)| p.meta_data.len()),
                );
                if found.is_none() {
                    state.note_gms_authority_probe(authority);
                }
                cache_provider_info(found.map(|(r, p)| (r.app.clone(), p.clone())));
                vec![match found {
                    Some((r, p)) => {
                        Self::cache(r);
                        let split = r.manifest.component_splits.get(&p.name).map(String::as_str);
                        Value::TypedObject(p.to_parcelable_with_flags_and_split(&r.app, flags, split))
                    }
                    None => Value::TypedObject(Parcelable::Null),
                }]
            }
            "queryContentProviders" => {
                // `queryContentProviders(String processName, int uid, long flags,
                // String metadataKey)`. The reply is a `ParceledListSlice`; the
                // real list is materialised by `pms_java` from the cache.
                cache_provider_list(
                    state
                        .packages
                        .iter()
                        .flat_map(|r| r.providers.iter().map(move |p| (r.app.clone(), p.clone())))
                        .collect(),
                );
                vec![Value::TypedObject(Parcelable::Null)]
            }
            "resolveIntent" | "queryIntentActivities" => {
                // `resolveIntent(Intent, String resolvedType, long flags, int
                // userId)` / `queryIntentActivities(Intent, String, long, int)`.
                // A session installs more than one package, so the intent is
                // matched against every package's declared filters (`ManifestDb`
                // is the same table ATMS resolves `startActivity` with). We keep
                // caching for `pms_java` (VM path) and also build real
                // `ResolveInfo` / `ParceledListSlice<ResolveInfo>` parcelables
                // for real ART.
                let intent = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .map(crate::ams::IntentFacts::from_parcelable)
                    .unwrap_or_default();
                let flags = args.get(2).and_then(Value::as_long).unwrap_or(0);
                let db = crate::ams::ManifestDb {
                    packages: state.packages.iter().map(|r| r.manifest.clone()).collect(),
                    ..Default::default()
                };
                let mut resolved: Vec<ResolvedActivity> = Vec::new();
                for declared in db.matching_activities(&intent) {
                    if intent.is_excluding_stopped() && state.is_package_stopped(&declared.package)
                    {
                        continue;
                    }
                    if flags & MATCH_DISABLED_COMPONENTS == 0
                        && !state.is_component_enabled(&declared.package, &declared.class)
                    {
                        continue;
                    }
                    let Some(record) = state.lookup(Some(&declared.package)) else {
                        continue;
                    };
                    let Some(activity) = record
                        .package
                        .activities
                        .iter()
                        .find(|a| a.name == declared.class)
                        .cloned()
                    else {
                        continue;
                    };
                    resolved.push(ResolvedActivity {
                        app: record.app.clone(),
                        activity,
                        declared,
                    });
                }
                if flags & MATCH_SYSTEM_ONLY != 0 {
                    resolved.retain(|m| m.app.flags & FLAG_SYSTEM != 0);
                }
                if state.lookup(Some(PACKAGE_INSTALLER_PACKAGE)).is_none() {
                    if let Some(record) = synthetic_system_package(PACKAGE_INSTALLER_PACKAGE) {
                        if flags & MATCH_SYSTEM_ONLY == 0 || record.app.flags & FLAG_SYSTEM != 0 {
                            let package_ok = intent.package.as_deref().is_none_or(|package| {
                                package == PACKAGE_INSTALLER_PACKAGE
                            });
                            let component_ok = match &intent.component {
                                Some((package, class)) => {
                                    package == PACKAGE_INSTALLER_PACKAGE
                                        && record
                                            .package
                                            .activities
                                            .iter()
                                            .any(|activity| &activity.name == class)
                                }
                                None => true,
                            };
                            if package_ok && component_ok {
                                for declared in record.manifest.activities.iter().filter(|declared| {
                                    declared
                                        .filters
                                        .iter()
                                        .any(|filter| filter.matches(&intent))
                                }) {
                                    if let Some(activity) = record
                                        .package
                                        .activities
                                        .iter()
                                        .find(|activity| activity.name == declared.class)
                                    {
                                        resolved.push(ResolvedActivity {
                                            app: record.app.clone(),
                                            activity: activity.clone(),
                                            declared: declared.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                cache_intent_activities(resolved.clone());
                if resolved.is_empty() {
                    state.note_gms_intent_probe(&intent);
                }
                let to_resolve_info = |m: &ResolvedActivity| -> Parcelable {
                    resolve_info_parcelable(
                        m.activity.to_parcelable_with_flags_and_enabled(
                            &m.app,
                            flags,
                            state.is_component_enabled(&m.declared.package, &m.declared.class),
                        ),
                        i32::from((m.app.flags & 1) != 0),
                    )
                };
                if method.name == "resolveIntent" {
                    let score = |m: &ResolvedActivity| -> (i32, u32, bool) {
                        m.declared
                            .filters
                            .iter()
                            .filter(|f| f.matches(&intent))
                            .map(|f| {
                                (
                                    f.priority,
                                    f.specificity(&intent),
                                    f.categories
                                        .iter()
                                        .any(|c| c == "android.intent.category.DEFAULT"),
                                )
                            })
                            .max()
                            .unwrap_or((0, 0, false))
                    };
                    let synthetic = if resolved.is_empty()
                        && intent.action.as_deref() == Some(crate::intents::ACTION_CHOOSER)
                    {
                        Some("com.android.internal.app.ChooserActivity")
                    } else if resolved.len() > 1 {
                        let top = score(resolved.first().expect("resolved is not empty"));
                        resolved
                            .iter()
                            .all(|m| score(m) == top)
                            .then_some("com.android.internal.app.ResolverActivity")
                    } else {
                        None
                    };
                    if let Some(class) = synthetic {
                        vec![Value::TypedObject(synthetic_resolve_info(class))]
                    } else {
                        // Pick the same winner ATMS starts: highest filter priority,
                        // then highest specificity (`a host-specific deep link beats
                        // a scheme-only browser filter`), preserving manifest order
                        // on a full tie.
                        let best = resolved.iter().enumerate().max_by_key(|(index, m)| {
                            (score(m), std::cmp::Reverse(*index))
                        });
                        match best.map(|(_, m)| m) {
                            Some(first) => vec![Value::TypedObject(to_resolve_info(first))],
                            None => vec![Value::TypedObject(Parcelable::Null)],
                        }
                    }
                } else {
                    let items: Vec<Value> = resolved
                        .iter()
                        .map(|m| Value::Parcelable(to_resolve_info(m)))
                        .collect();
                    vec![Value::TypedObject(parcelable::parceled_list_of(items))]
                }
            }
            "queryIntentActivityOptions" => {
                let caller = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(Parcelable::fields)
                    .and_then(|fields| {
                        Some((
                            fields.first()?.as_str()?.to_string(),
                            fields.get(1)?.as_str()?.to_string(),
                        ))
                    });
                let specifics: Vec<Option<crate::ams::IntentFacts>> = match args.get(1) {
                    Some(Value::List(Some(items))) => items
                        .iter()
                        .map(|item| {
                            item.as_parcelable()
                                .filter(|p| !matches!(p, Parcelable::Null))
                                .map(crate::ams::IntentFacts::from_parcelable)
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let specific_types: Vec<Option<String>> = match args.get(2) {
                    Some(Value::StringArray(Some(items))) => items.clone(),
                    _ => Vec::new(),
                };
                let mut intent = args
                    .get(3)
                    .and_then(Value::as_parcelable)
                    .map(crate::ams::IntentFacts::from_parcelable)
                    .unwrap_or_default();
                if intent.mime_type.is_none() {
                    intent.mime_type = args
                        .get(4)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                let flags = flags_arg(args, 5);
                let include_filter = flags & GET_RESOLVED_FILTER != 0;
                let results_action = intent.action.clone();
                let mut results: Vec<(
                    ResolvedActivity,
                    Option<crate::ams::Filter>,
                    i32,
                )> = matching_activity_records(&state, &intent, flags | GET_RESOLVED_FILTER)
                    .into_iter()
                    .map(|record| {
                        let filter = record
                            .declared
                            .filters
                            .iter()
                            .filter(|f| f.matches(&intent))
                            .max_by_key(|f| (f.priority, f.specificity(&intent)))
                            .cloned();
                        (record, filter, -1)
                    })
                    .collect();
                let mut specifics_pos = 0usize;
                for (index, specific) in specifics.iter().enumerate() {
                    let Some(mut specific) = specific.clone() else {
                        continue;
                    };
                    if specific.mime_type.is_none() {
                        specific.mime_type = specific_types
                            .get(index)
                            .and_then(|t| t.as_deref())
                            .filter(|t| !t.is_empty())
                            .map(str::to_string);
                    }
                    let explicit = specific.component.is_some();
                    let (resolved, mut filter, component) =
                        if let Some((package, class)) = specific.component.clone() {
                            if flags & MATCH_DISABLED_COMPONENTS == 0
                                && !state.is_component_enabled(&package, &class)
                            {
                                continue;
                            }
                            let Some(record) = state.lookup(Some(&package)) else {
                                continue;
                            };
                            let Some(activity) = record
                                .package
                                .activities
                                .iter()
                                .find(|a| a.name == class)
                                .cloned()
                            else {
                                continue;
                            };
                            let declared = record
                                .manifest
                                .activities
                                .iter()
                                .find(|c| c.class == class)
                                .cloned()
                                .unwrap_or_else(|| crate::ams::DeclaredComponent {
                                    package: package.clone(),
                                    class: class.clone(),
                                    exported: true,
                                    permission: None,
                                    launch_mode: 0,
                                    filters: Vec::new(),
                                });
                            (
                                ResolvedActivity {
                                    app: record.app.clone(),
                                    activity,
                                    declared,
                                },
                                None,
                                (package, class),
                            )
                        } else {
                            let matches =
                                matching_activity_records(&state, &specific, flags);
                            let best = matches.iter().enumerate().max_by_key(|(i, m)| {
                                let score = m
                                    .declared
                                    .filters
                                    .iter()
                                    .filter(|f| f.matches(&specific))
                                    .map(|f| (f.priority, f.specificity(&specific)))
                                    .max()
                                    .unwrap_or((0, 0));
                                (score, std::cmp::Reverse(*i))
                            });
                            let Some((_, matched)) = best else {
                                continue;
                            };
                            let best_filter = matched
                                .declared
                                .filters
                                .iter()
                                .filter(|f| f.matches(&specific))
                                .max_by_key(|f| (f.priority, f.specificity(&specific)))
                                .cloned();
                            (
                                matched.clone(),
                                best_filter,
                                (
                                    matched.declared.package.clone(),
                                    matched.declared.class.clone(),
                                ),
                            )
                        };
                    let mut action = specific.action.clone();
                    if results_action.is_some() && results_action == action {
                        action = None;
                    }
                    let mut duplicate = specifics_pos;
                    while duplicate < results.len() {
                        let same_component = results[duplicate].0.declared.package == component.0
                            && results[duplicate].0.declared.class == component.1;
                        let same_action = action.as_deref().is_some_and(|wanted| {
                            results[duplicate].1.as_ref().is_some_and(|f| {
                                f.actions.iter().any(|candidate| candidate == wanted)
                            })
                        });
                        if same_component || same_action {
                            let removed = results.remove(duplicate);
                            if explicit && filter.is_none() {
                                filter = removed.1;
                            }
                        } else {
                            duplicate += 1;
                        }
                    }
                    results.insert(specifics_pos, (resolved, filter, index as i32));
                    specifics_pos += 1;
                }
                let mut i = specifics_pos;
                while i + 1 < results.len() {
                    let actions = results[i]
                        .1
                        .as_ref()
                        .map(|f| f.actions.clone())
                        .unwrap_or_default();
                    for action in actions {
                        if results_action.as_deref() == Some(action.as_str()) {
                            continue;
                        }
                        let mut j = i + 1;
                        while j < results.len() {
                            let has_action = results[j].1.as_ref().is_some_and(|f| {
                                f.actions.iter().any(|candidate| candidate == &action)
                            });
                            if has_action {
                                results.remove(j);
                            } else {
                                j += 1;
                            }
                        }
                    }
                    i += 1;
                }
                if let Some((caller_package, caller_class)) = caller {
                    if let Some(position) = results.iter().position(|(r, _, _)| {
                        r.declared.package == caller_package && r.declared.class == caller_class
                    }) {
                        results.remove(position);
                    }
                }
                let items: Vec<Value> = results
                    .iter()
                    .map(|(matched, filter, specific_index)| {
                        let enabled = state.is_component_enabled(
                            &matched.declared.package,
                            &matched.declared.class,
                        );
                        let component = matched.activity.to_parcelable_with_flags_and_enabled(
                            &matched.app,
                            flags,
                            enabled,
                        );
                        let resolve_info = resolve_info_parcelable_with(
                            component,
                            i32::from((matched.app.flags & 1) != 0),
                            if include_filter { filter.as_ref() } else { None },
                            *specific_index,
                        );
                        Value::Parcelable(resolve_info)
                    })
                    .collect();
                cache_intent_activities(results.iter().map(|(r, _, _)| r.clone()).collect());
                vec![Value::TypedObject(parcelable::parceled_list_of(items))]
            }
            // `resolveService(Intent, String, long, int) -> ResolveInfo`,
            // `queryIntentServices` / `queryIntentReceivers(Intent, String,
            // long, int) -> ParceledListSlice<ResolveInfo>`, computed from the
            // same `ManifestDb` the activity manager resolves `bindService`,
            // `startService` and `sendBroadcast` against. Nothing matching is
            // `null` / an empty slice, as `ResolveIntentHelper` answers; a
            // matching service is a `ResolveInfo` carrying its `ServiceInfo`
            // (component marker `2`), a receiver one carrying an `ActivityInfo`.
            "resolveService" | "queryIntentServices" | "queryIntentReceivers" => {
                let mut intent = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .map(crate::ams::IntentFacts::from_parcelable)
                    .unwrap_or_default();
                if intent.component.is_none() && intent.mime_type.is_none() {
                    intent.mime_type = args
                        .get(1)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                let flags = args.get(2).and_then(Value::as_long).unwrap_or(0);
                let include_disabled = (flags & MATCH_DISABLED_COMPONENTS) != 0;
                let db = crate::ams::ManifestDb {
                    packages: state.packages.iter().map(|r| r.manifest.clone()).collect(),
                    ..Default::default()
                };
                let receivers = method.name == "queryIntentReceivers";
                let declared = if receivers {
                    db.matching_receivers(&intent)
                } else {
                    db.matching_services(&intent)
                };
                let mut infos: Vec<Parcelable> = Vec::new();
                for declared in declared {
                    if intent.is_excluding_stopped() && state.is_package_stopped(&declared.package)
                    {
                        continue;
                    }
                    let enabled = state.is_component_enabled(&declared.package, &declared.class);
                    if !enabled && !include_disabled {
                        continue;
                    }
                    let Some(record) = state.lookup(Some(&declared.package)) else {
                        continue;
                    };
                    let system = i32::from((record.app.flags & 1) != 0);
                    let component = if receivers {
                        let split = record.manifest.component_splits.get(&declared.class).cloned();
                        ActivityInfo {
                            name: declared.class.clone(),
                            package_name: declared.package.clone(),
                            launch_mode: 0,
                            document_launch_mode: 0,
                            declared: ActivityDeclaration {
                                split_name: split,
                                ..Default::default()
                            },
                            max_recents: 0,
                            flags: 0,
                            theme: 0,
                            label_res: 0,
                            non_localized_label: None,
                            exported: declared.exported,
                            parent_activity_name: String::new(),
                            meta_data: Vec::new(),
                        }
                        .to_parcelable_with_flags_and_enabled(&record.app, flags, enabled)
                    } else {
                        let Some(service) = record
                            .services
                            .iter()
                            .find(|s| s.name == declared.class)
                        else {
                            continue;
                        };
                        let split = record.manifest.component_splits.get(&service.name).map(String::as_str);
                        service.to_parcelable_with_flags_enabled_and_split(
                            &record.app,
                            flags,
                            enabled,
                            split,
                        )
                    };
                    infos.push(resolve_info_parcelable(component, system));
                }
                if infos.is_empty() {
                    state.note_gms_intent_probe(&intent);
                }
                if method.name == "resolveService" {
                    // `resolveServiceInternal` returns the first match or `null`.
                    vec![Value::TypedObject(
                        infos.into_iter().next().unwrap_or(Parcelable::Null),
                    )]
                } else {
                    vec![Value::TypedObject(parcelable::parceled_list_of(
                        infos.into_iter().map(Value::Parcelable).collect(),
                    ))]
                }
            }
            // `getInstalledPackages(long flags, int userId) -> ParceledListSlice
            // <PackageInfo>`: every package of this session's table, with the
            // request flags honoured exactly as `getPackageInfo` does, plus the
            // image's `android` package: `getInstalledPackagesBody` lists every
            // entry of `mPackages`, and that one is `forceQueryable`.
            "getInstalledPackages" => {
                let flags = args.first().and_then(Value::as_long).unwrap_or(0);
                trace_query("getInstalledPackages", "", flags, state.packages.len());
                let platform = state
                    .lookup(Some(PLATFORM_PACKAGE))
                    .is_none()
                    .then(|| state.platform.record())
                    .flatten();
                let items: Vec<Value> = state
                    .packages
                    .iter()
                    .chain(platform)
                    .map(|r| Value::Parcelable(state.package_info_for_reply(r, flags)))
                    .collect();
                vec![Value::TypedObject(parcelable::parceled_list_of(items))]
            }
            "getInstalledApplications" => {
                let flags = args.first().and_then(Value::as_long).unwrap_or(0);
                trace_query(
                    "getInstalledApplications",
                    "",
                    flags,
                    state.packages.len(),
                );
                let platform = state
                    .lookup(Some(PLATFORM_PACKAGE))
                    .is_none()
                    .then(|| state.platform.record())
                    .flatten();
                let items: Vec<Value> = state
                    .packages
                    .iter()
                    .chain(platform)
                    .map(|r| Value::Parcelable(r.app.to_parcelable_with_flags(flags)))
                    .collect();
                vec![Value::TypedObject(parcelable::parceled_list_of(items))]
            }
            "isAutoRevokeWhitelisted" => vec![Value::Bool(false)],
            "canRequestPackageInstalls" => {
                let package = args.first().and_then(Value::as_str).unwrap_or_default();
                let caller_uid = acos_parcel::calling_uid();
                let allowed = state.can_request_package_installs(package, caller_uid)?;
                vec![Value::Bool(allowed)]
            }
            "canPackageQuery" => {
                let source_pkg = args.first().and_then(Value::as_str).unwrap_or_default();
                let source_uid = state
                    .packages
                    .iter()
                    .find(|p| p.package.package_name == source_pkg)
                    .map(|p| p.app.uid as u32)
                    .unwrap_or_else(acos_parcel::calling_uid);
                let targets = match args.get(1) {
                    Some(Value::StringArray(Some(list))) => list.as_slice(),
                    _ => &[],
                };
                let results: Vec<bool> = targets
                    .iter()
                    .map(|t| {
                        state.can_query_package(source_uid, t.as_deref().unwrap_or(""), None, false)
                    })
                    .collect();
                vec![Value::BooleanArray(Some(results))]
            }
            // `checkSignatures(String, String, int) -> int`
            // (`ComputerEngine.checkSignatures`): `SIGNATURE_UNKNOWN_PACKAGE`
            // when either name is not an installed package, else the
            // `compareSignatureArrays` verdict over the two APKs' signer
            // certificates (the same list `PackageInfo.signatures` and
            // `signingInfo` carry).
            "checkSignatures" => {
                let first = args.first().and_then(Value::as_str).unwrap_or_default();
                let second = args.get(1).and_then(Value::as_str).unwrap_or_default();
                let find = |name: &str| {
                    (!name.is_empty())
                        .then(|| state.query_package(Some(name)))
                        .flatten()
                };
                let (a, b) = (find(first), find(second));
                if a.is_none() {
                    state.note_gms_package_probe("checkSignatures", Some(first));
                }
                if b.is_none() {
                    state.note_gms_package_probe("checkSignatures", Some(second));
                }
                vec![Value::Int(match (a, b) {
                    (Some(a), Some(b)) => {
                        compare_signatures(&a.package.signatures, &b.package.signatures)
                    }
                    _ => SIGNATURE_UNKNOWN_PACKAGE,
                })]
            }
            "hasSigningCertificate" | "hasUidSigningCertificate" => {
                let certificate = match args.get(1) {
                    Some(Value::ByteArray(Some(bytes))) => bytes.as_slice(),
                    _ => &[],
                };
                let input_type = args.get(2).and_then(Value::as_int).unwrap_or(0);
                let matches = |signatures: &[Vec<u8>]| {
                    let [stored] = signatures else {
                        return false;
                    };
                    match input_type {
                        0 => stored.as_slice() == certificate,
                        1 => Sha256::digest(stored).as_slice() == certificate,
                        _ => false,
                    }
                };
                let result = if method.name == "hasUidSigningCertificate" {
                    let uid = args.first().and_then(Value::as_int).unwrap_or(-1);
                    state
                        .packages_for_uid(uid)
                        .into_iter()
                        .filter_map(|package| state.query_package(Some(&package)))
                        .max_by_key(|record| record.package.last_update_time)
                        .is_some_and(|record| matches(&record.package.signatures))
                } else {
                    args.first()
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .and_then(|name| state.query_package(Some(name)))
                        .is_some_and(|record| matches(&record.package.signatures))
                };
                vec![Value::Bool(result)]
            }
            // K2/R3: read-only package queries. The permission controller is
            // the AOSP module package (a device with the module has it); an
            // install-source info for a locally installed APK has a null
            // installer chain and package source, not an invented one.
            "getPermissionControllerPackageName" => {
                vec![Value::Str(Some("com.android.permissioncontroller".into()))]
            }
            "getInstallSourceInfo" => {
                let package = args.first().and_then(Value::as_str);
                let (initiating, installing, source) = match Self::lookup(&state, package) {
                    Ok(record) => (
                        record.initiating_package.clone(),
                        record.installer_package.clone(),
                        record.package_source,
                    ),
                    _ => (None, None, 0),
                };
                vec![Value::TypedObject(crate::value::Parcelable::ordered(
                    "android.content.pm.InstallSourceInfo",
                    vec![
                        Value::Str(initiating),
                        Value::NamedParcelable(crate::value::Parcelable::Null),
                        Value::Str(None),
                        Value::Str(installing),
                        Value::Str8(None),
                        Value::Int(source),
                    ],
                ))]
            }
            "queryIntentContentProviders" => {
                vec![Value::TypedObject(parcelable::parceled_list_of(Vec::new()))]
            }
            "getPackageInstaller" => vec![Value::Binder(Some(self.wiring.package_installer))],
            // `isInstantApp(String packageName, int userId) -> boolean`
            // (`ComputerEngine.isInstantApp`, code 146). ACOS supports only
            // user 0 (`USER_SYSTEM`) and has no ephemeral/instant installs, so
            // valid queries for known or unknown packages return `false`.
            "isInstantApp" => {
                let [Value::Str(_), Value::Int(user_id)] = args else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "isInstantApp expects (String packageName, int userId)".into(),
                    });
                };
                if *user_id != crate::declared::USER_SYSTEM {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: format!(
                            "isInstantApp: invalid userId {user_id}; only user {} is supported",
                            crate::declared::USER_SYSTEM
                        ),
                    });
                }
                vec![Value::Bool(false)]
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        // Keep the parcelable registry referenced so a missing codec is a test
        // failure rather than an unused import.
        let _ = parcelable::spec_for("android.content.pm.ApplicationInfo");
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

pub use crate::package_installer::{PackageInstallerService, PACKAGE_INSTALLER_DESCRIPTOR};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_package_exposes_its_requested_permissions() {
        let state = PmsState::new();
        let shell = state
            .query_package(Some(SHELL_PACKAGE))
            .expect("the shell package is a synthetic system package");
        assert_eq!(shell.app.uid, crate::ams::SHELL_UID as i32);
        assert!(
            shell
                .package
                .requested_permissions
                .iter()
                .any(|permission| permission == "android.permission.WRITE_SECURE_SETTINGS")
        );
        assert!(
            shell
                .package
                .requested_permissions
                .iter()
                .any(|permission| permission == "android.permission.INTERACT_ACROSS_USERS_FULL")
        );

        let mut svc = PmsService::new(
            std::sync::Arc::new(std::sync::Mutex::new(PmsState::new())),
            crate::host::Wiring::default(),
        );
        let method = acos_aidl::lookup_by_name(
            "android.content.pm.IPackageManager",
            "getPackageInfo",
        )
        .expect("method");
        let reply = svc
            .call(
                "android.content.pm.IPackageManager",
                method,
                &[
                    Value::Str(Some(SHELL_PACKAGE.into())),
                    Value::Long(0),
                    Value::Int(0),
                ],
            )
            .expect("getPackageInfo");
        let Some(Value::TypedObject(info)) = reply.reply.first() else {
            panic!("expected PackageInfo, got {reply:?}");
        };
        assert_eq!(info.class(), Some("android.content.pm.PackageInfo"));
    }

    #[test]
    fn application_info_reports_the_default_storage_uuid_and_shell_resources() {
        let state = PmsState::new();
        let shell = state
            .query_package(Some(SHELL_PACKAGE))
            .expect("the shell package is a synthetic system package");
        assert_eq!(shell.app.source_dir, PLATFORM_GUEST_APK);
        assert_eq!(shell.app.public_source_dir, PLATFORM_GUEST_APK);
        let parcel = shell.app.to_parcelable();
        let fields = parcel.fields().expect("ordered fields");
        assert!(
            fields.iter().any(|field| matches!(
                field,
                Value::Cond { present: true, values }
                    if values
                        == &vec![
                            Value::Long(0x4121_7664_9172_527a),
                            Value::Long(-5488_2192_4914_8527_255),
                        ]
            )),
            "storageUuid must carry StorageManager.UUID_DEFAULT: {fields:?}"
        );
    }

    /// `android.software.webview` is a package fact, not a device constant
    /// (ADR-0031): the feature is false with no provider package installed —
    /// which is what makes `WebViewFactory.getProvider()` throw the honest
    /// `UnsupportedOperationException` — and true once the session image has
    /// the provider package.
    #[test]
    fn webview_feature_follows_the_provider_package() {
        let mut state = PmsState::hello_views();
        assert!(
            !state.has_system_feature(crate::webview::WEBVIEW_FEATURE),
            "no provider package installed = no webview feature"
        );
        assert!(
            !state
                .features
                .declared()
                .iter()
                .any(|(n, _, _)| *n == crate::webview::WEBVIEW_FEATURE),
            "the static table must not claim the feature"
        );

        let mut record = state.packages[state.primary].clone();
        record.package.package_name = crate::webview::PROVIDER_PACKAGE.into();
        record.app.package_name = crate::webview::PROVIDER_PACKAGE.into();
        record.package.application = record.app.clone();
        state.packages.push(record);
        assert!(
            state.has_system_feature(crate::webview::WEBVIEW_FEATURE),
            "the installed provider package is the feature"
        );
    }

    #[test]
    fn vulkan_features_carry_versions_when_enabled() {
        let mut state = PmsState::hello_views();
        assert!(!state.has_system_feature("android.hardware.vulkan.level"));
        assert!(!state.has_system_feature_version("android.hardware.vulkan.version", 0));
        state.features.set("android.hardware.vulkan.level", true);
        state.features.set("android.hardware.vulkan.version", true);
        assert!(state.has_system_feature_version("android.hardware.vulkan.level", 1));
        assert!(!state.has_system_feature_version("android.hardware.vulkan.level", 2));
        assert!(state.has_system_feature_version("android.hardware.vulkan.version", 0x0040_3000));
        assert!(!state.has_system_feature_version(
            "android.hardware.vulkan.version",
            0x0040_3001
        ));
    }

    /// AOSP `parseBaseApplication` sets `FLAG_HAS_CODE` from
    /// `android:hasCode` (default `true`). Without it `LoadedApk.mIncludeCode`
    /// is false and the framework's `PathClassLoader` gets an empty dex path,
    /// so an app with a manifest `android:name` cannot be instantiated
    /// (W164-A: `ClassNotFoundException: ... MainApplication`,
    /// `DexPathList[[]]`).
    #[test]
    fn application_info_flags_include_has_code() {
        let manifest = acos_apk::manifest::Manifest {
            package: "dev.acos.fixtures.rnhello".into(),
            version_code: Some(1),
            version_code_major: None,
            version_name: Some("1.0".into()),
            min_sdk: Some(26),
            target_sdk: Some(34),
            max_sdk: None,
            compile_sdk: Some(34),
            uses_permissions: Vec::new(),
            uses_features: Vec::new(),
            uses_libraries: Vec::new(),
            uses_native_libraries: Vec::new(),
            permissions: Vec::new(),
            application: acos_apk::manifest::ApplicationInfo {
                name: Some(".MainApplication".into()),
                label: None,
                label_ref: None,
                debuggable: Some(true),
                allow_backup: Some(false),
                extract_native_libs: None,
                hardware_accelerated: None,
                theme: None,
                process: None,
                // W31 added the rest of `parseBaseApplication`'s flag inputs;
                // absent attributes stay `None` so the stock defaults apply.
                ..Default::default()
            },
            activities: Vec::new(),
            services: Vec::new(),
            receivers: Vec::new(),
            instrumentations: Vec::new(),
            providers: Vec::new(),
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
        };
        let app = AppInfo::from_manifest(&manifest, Path::new("/tmp/app.apk"), FIXTURE_UID);
        const FLAG_HAS_CODE: i32 = 0x0000_0004;
        const FLAG_HARDWARE_ACCELERATED: i32 = 0x2000_0000;
        assert_eq!(
            app.flags & FLAG_HAS_CODE,
            FLAG_HAS_CODE,
            "FLAG_HAS_CODE must be set for the default hasCode=true"
        );
        assert_eq!(
            app.flags & FLAG_HARDWARE_ACCELERATED,
            FLAG_HARDWARE_ACCELERATED,
            "targetSdk 34 defaults hardwareAccelerated to true"
        );
    }

    fn sample_provider() -> ProviderInfo {
        ProviderInfo {
            name: "dev.acos.fixtures.svcprovider.EchoProvider".into(),
            package_name: "dev.acos.fixtures.svcprovider".into(),
            authority: "dev.acos.fixtures.svcprovider".into(),
            process_name: "dev.acos.fixtures.svcprovider".into(),
            read_permission: String::new(),
            write_permission: String::new(),
            exported: true,
            grant_uri_permissions: false,
            init_order: 0,
            meta_data: Vec::new(),
        }
    }

    fn sample_service() -> ServiceInfo {
        ServiceInfo {
            name: "dev.acos.fixtures.svcprovider.EchoService".into(),
            package_name: "dev.acos.fixtures.svcprovider".into(),
            process_name: "dev.acos.fixtures.svcprovider".into(),
            permission: "dev.acos.fixtures.ECHO".into(),
            exported: false,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
        }
    }

    #[test]
    fn provider_round_trips_through_the_prefix_codec() {
        let provider = sample_provider();
        let app = AppInfo::hello_views_fallback(Path::new("hello-views.apk"));
        let decoded =
            ProviderInfo::from_parcelable(&provider.to_parcelable(&app)).expect("decoded");
        assert_eq!(decoded, provider);
    }

    #[test]
    fn service_round_trips_through_the_full_codec() {
        let service = sample_service();
        let app = AppInfo::hello_views_fallback(Path::new("hello-views.apk"));
        let decoded = ServiceInfo::from_parcelable(&service.to_parcelable(&app)).expect("decoded");
        assert_eq!(decoded, service);
    }

    #[test]
    fn resolve_content_provider_answers_the_declared_authority() {
        let mut state = PmsState::new();
        assert!(state
            .provider_for_authority("dev.acos.fixtures.svcprovider")
            .is_none());
        state.primary_mut().providers.push(sample_provider());
        let found = state
            .provider_for_authority("dev.acos.fixtures.svcprovider")
            .expect("declared authority resolves");
        assert_eq!(found.1.name, sample_provider().name);
        assert!(state
            .provider_for_authority("dev.acos.fixtures.absent")
            .is_none());
    }

    #[test]
    fn from_apk_reads_provider_authorities() {
        let path = crate::workspace_path("fixtures/build/apps/service-provider.apk")
            .unwrap_or_else(|| PathBuf::from("fixtures/build/apps/service-provider.apk"));
        if !path.is_file() {
            acos_test_support::require_prereq(
                false,
                "from_apk_reads_provider_authorities",
                &format!(
                    "fixture APK not built at {} — run tools/build/build-apps.sh, or set \
                     ACOS_ALLOW_ART_SKIP=1 for a counted skip",
                    path.display()
                ),
            );
            return;
        }
        let state = PmsState::from_apk(&path).expect("from_apk");
        let provider = state
            .provider_for_authority("dev.acos.fixtures.svcprovider")
            .expect("fixture authority declared in the manifest")
            .1;
        assert_eq!(provider.name, "dev.acos.fixtures.svcprovider.EchoProvider");
        assert!(!provider.exported, "the fixture provider is not exported");
        let service = state
            .primary()
            .services
            .iter()
            .find(|s| s.name == "dev.acos.fixtures.svcprovider.EchoService")
            .expect("fixture service declared in the manifest");
        assert!(!service.exported, "the fixture service is not exported");
    }

    /// `PackageParser` keeps a literal `android:label` in `nonLocalizedLabel`
    /// (and leaves `labelRes` 0), and a resource label in `labelRes` with no
    /// literal. `ActivityInfo.loadLabel` walks activity -> application ->
    /// component name, so an activity without its own label must be "unset"
    /// (not a copy of the application label, and never the class name).
    #[test]
    fn label_specs_follow_package_parser() {
        let literal = "Literal Name".to_string();
        assert_eq!(
            LabelSpec::from_parts(Some(&literal), Some(0x7f0f0001)),
            LabelSpec {
                res: 0,
                literal: Some(literal.clone()),
            },
            "a literal label wins and clears labelRes"
        );
        assert_eq!(
            LabelSpec::from_parts(None, Some(0x7f0f0001)),
            LabelSpec {
                res: 0x7f0f0001,
                literal: None,
            }
        );
        let unset = LabelSpec::from_parts(None, None);
        assert!(
            unset.is_unset(),
            "no label attribute leaves both fields unset"
        );
        assert!(!LabelSpec::from_parts(None, Some(1)).is_unset());

        let labels = ManifestLabels {
            application: LabelSpec {
                res: 0x7f0f0002,
                literal: None,
            },
            activities: vec![
                (
                    "pkg.WithLabel".into(),
                    LabelSpec::from_parts(Some(&literal), None),
                ),
                ("pkg.NoLabel".into(), LabelSpec::default()),
            ],
        };
        assert_eq!(
            labels.activity("pkg.WithLabel").literal.as_deref(),
            Some("Literal Name")
        );
        assert!(labels.activity("pkg.NoLabel").is_unset());
        assert!(
            labels.activity("pkg.NotDeclared").is_unset(),
            "an unknown activity must not inherit another component's label"
        );
    }

    #[test]
    fn activity_declaration_keeps_window_soft_input_mode_and_alias_inherits_target() {
        use acos_apk::axml::{TypedValue, XmlAttribute, XmlDocument, XmlNode};
        fn attr(name: &str, value: TypedValue) -> XmlAttribute {
            XmlAttribute {
                namespace: None,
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
        let doc = XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root: node(
                "manifest",
                vec![attr(
                    "package",
                    TypedValue::String("dev.acos.test".into()),
                )],
                vec![node(
                    "application",
                    Vec::new(),
                    vec![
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
                            vec![
                                attr("name", TypedValue::String(".Pan".into())),
                                attr("windowSoftInputMode", TypedValue::IntDec(0x24)),
                            ],
                            Vec::new(),
                        ),
                        node(
                            "activity-alias",
                            vec![
                                attr("name", TypedValue::String(".ResizeAlias".into())),
                                attr("targetActivity", TypedValue::String(".Resize".into())),
                            ],
                            Vec::new(),
                        ),
                    ],
                )],
            ),
        };
        let manifest = acos_apk::manifest::Manifest::parse(&doc).expect("manifest");
        let declaration = |name: &str| {
            let component = manifest
                .activities
                .iter()
                .find(|c| c.name == name)
                .expect("declared component");
            ActivityDeclaration::from_manifest(component, &manifest)
        };
        assert_eq!(declaration("dev.acos.test.Resize").soft_input_mode, 0x12);
        assert_eq!(declaration("dev.acos.test.Pan").soft_input_mode, 0x24);
        assert_eq!(
            declaration("dev.acos.test.ResizeAlias").soft_input_mode,
            0x12
        );

        let app = AppInfo::from_manifest(&manifest, Path::new("/tmp/app.apk"), FIXTURE_UID);
        let info = ActivityInfo {
            name: "dev.acos.test.Resize".into(),
            package_name: manifest.package.clone(),
            launch_mode: 0,
            document_launch_mode: 0,
            max_recents: 0,
            flags: 0,
            theme: 0,
            label_res: 0,
            non_localized_label: None,
            exported: true,
            parent_activity_name: String::new(),
            meta_data: Vec::new(),
            declared: declaration("dev.acos.test.Resize"),
        };
        let parcel = info.to_parcelable_with_flags(&app, 0);
        assert_eq!(parcel.field(28), Some(&Value::Int(0x12)));
    }

    #[test]
    fn query_intent_activities_returns_resolve_info_slice_with_labels() {
        let launcher_apk = crate::workspace_path("fixtures/build/apps/launcher.apk")
            .expect("launcher.apk path");
        let hello_apk = crate::workspace_path("fixtures/build/apps/hello-views.apk")
            .expect("hello-views.apk path");
        assert!(launcher_apk.exists(), "launcher.apk built by build-apps.sh");
        assert!(hello_apk.exists(), "hello-views.apk built by build-apps.sh");

        let mut pms = PmsState::from_apk(&hello_apk).expect("hello-views");
        pms.install_extra(&launcher_apk, Some("/data/app/launcher.apk"))
            .expect("launcher");

        let mut svc = PmsService::new(
            std::sync::Arc::new(std::sync::Mutex::new(pms)),
            crate::host::Wiring::default(),
        );
        let method = acos_aidl::interfaces().iter().find(|i| i.descriptor == "android.content.pm.IPackageManager").unwrap()
            .methods
            .iter()
            .find(|m| m.name == "queryIntentActivities")
            .unwrap()
            .clone();
        let intent = crate::ams::IntentFacts::action("android.intent.action.MAIN")
            .with_category("android.intent.category.LAUNCHER")
            .to_parcelable();
        let reply = svc
            .call(
                "android.content.pm.IPackageManager",
                &method,
                &[
                    Value::TypedObject(intent),
                    Value::Str(None),
                    Value::Long(0),
                    Value::Int(0),
                ],
            )
            .expect("queryIntentActivities");
        let Some(Value::TypedObject(slice)) = reply.reply.first() else {
            panic!("expected ParceledListSlice, got {reply:?}");
        };
        assert_eq!(slice.class(), Some("android.content.pm.ParceledListSlice"));
        let fields = slice.fields().expect("slice fields");
        // ParceledListSlice<ResolveInfo> must contain Hello Views and NOT LauncherActivity.
        let text = format!("{fields:?}");
        assert!(text.contains("dev.acos.fixtures.helloviews"), "missing hello-views: {text}");
        assert!(!text.contains("com.acos.launcher"), "HOME-only launcher must not match CATEGORY_LAUNCHER: {text}");
    }

    #[test]
    fn instrumentation_info_comes_from_the_declaring_package_only() {
        let mut pms = PmsState::hello_views();
        let package = pms.packages[0].app.package_name.clone();
        pms.packages[0]
            .instrumentations
            .push(acos_apk::manifest::Instrumentation {
                name: "dev.acos.Runner".into(),
                target_package: "dev.acos.target".into(),
                target_processes: None,
                handle_profiling: false,
                functional_test: true,
            });
        let mut svc = PmsService::new(
            std::sync::Arc::new(std::sync::Mutex::new(pms)),
            crate::host::Wiring::default(),
        );
        let interface = "android.content.pm.IPackageManager";
        let mut ask = |name: &str, args: &[Value]| {
            let method = acos_aidl::lookup_by_name(interface, name).expect("method");
            let reply = svc.call(interface, method, args).expect(name).reply;
            let mut parcel = acos_parcel::Parcel::new();
            crate::codec::write_reply(&mut parcel, &method.reply, &reply, interface, name)
                .expect("the reply has the platform wire shape");
            format!("{reply:?}")
        };
        let component = |class: &str| {
            Value::TypedObject(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.clone())),
                    Value::Str(Some(class.to_string())),
                ],
            ))
        };
        let get = "getInstrumentationInfoAsUser";
        let found = ask(get, &[component("dev.acos.Runner"), Value::Int(0), Value::Int(0)]);
        assert!(found.contains("dev.acos.target"), "{found}");
        let absent = ask(get, &[component("dev.acos.Other"), Value::Int(0), Value::Int(0)]);
        assert_eq!(absent, "[TypedObject(Null)]");
        let query = "queryInstrumentationAsUser";
        let mut listed = |target: Option<&str>| {
            let target = Value::Str(target.map(str::to_string));
            ask(query, &[target, Value::Int(0), Value::Int(0)]).contains("dev.acos.Runner")
        };
        assert!(listed(None));
        assert!(listed(Some("dev.acos.target")));
        assert!(!listed(Some("dev.acos.none")));
    }

    #[test]
    fn signature_permissions_are_denied_to_application_uids_without_explicit_grant() {
        let mut pms = PmsState::new();
        pms.packages[0]
            .granted_permissions
            .push("android.permission.UPDATE_DEVICE_STATS".into());
        assert_eq!(
            pms.check_permission_for(None, "android.permission.INTERNET"),
            crate::permissions::PERMISSION_GRANTED
        );
        assert_eq!(
            pms.check_permission_for(None, "android.permission.UPDATE_DEVICE_STATS"),
            crate::permissions::PERMISSION_DENIED
        );

        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::permissions::PermissionStore::for_package(
                &pms.packages[0].package.package_name,
                &[
                    "android.permission.INTERNET".into(),
                    "android.permission.UPDATE_DEVICE_STATS".into(),
                ],
            ),
        ));
        pms.runtime_permissions = Some(std::sync::Arc::clone(&store));
        assert_eq!(
            pms.check_permission_for(None, "android.permission.UPDATE_DEVICE_STATS"),
            crate::permissions::PERMISSION_DENIED
        );
        store
            .lock()
            .unwrap()
            .grant("android.permission.UPDATE_DEVICE_STATS");
        assert_eq!(
            pms.check_permission_for(None, "android.permission.UPDATE_DEVICE_STATS"),
            crate::permissions::PERMISSION_GRANTED
        );
    }

    #[test]
    fn custom_protection_levels_and_app_disablement_apply_in_pms() {
        let mut pms = PmsState::new();
        let pkg = pms.packages[0].package.package_name.clone();
        pms.packages[0].declared_permissions = vec![
            DeclaredPermission {
                name: format!("{pkg}.PRIVATE"),
                label: None,
                description: None,
                group: None,
                protection_level: Some("signature".into()),
                background_permission: None,
            },
            DeclaredPermission {
                name: format!("{pkg}.DANGEROUS"),
                label: None,
                description: None,
                group: None,
                protection_level: Some("dangerous".into()),
                background_permission: None,
            },
        ];
        pms.packages[0]
            .granted_permissions
            .push(format!("{pkg}.PRIVATE"));
        pms.packages[0]
            .granted_permissions
            .push(format!("{pkg}.DANGEROUS"));

        assert_eq!(
            pms.check_permission_for(None, &format!("{pkg}.PRIVATE")),
            crate::permissions::PERMISSION_GRANTED
        );
        assert_eq!(
            pms.check_permission_for(None, &format!("{pkg}.DANGEROUS")),
            crate::permissions::PERMISSION_DENIED
        );

        let svc_class = format!("{pkg}.DemoService");
        pms.packages[0].services.push(ServiceInfo {
            name: svc_class.clone(),
            package_name: pkg.clone(),
            process_name: pkg.clone(),
            permission: String::new(),
            exported: false,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
        });
        assert!(pms.is_service_enabled(&pkg, &svc_class));
        pms.packages[0].app_enabled = false;
        assert!(!pms.is_service_enabled(&pkg, &svc_class));
        assert!(pms.set_component_setting(
            &pkg,
            &svc_class,
            PmsState::COMPONENT_ENABLED_STATE_ENABLED
        ));
        assert!(!pms.is_service_enabled(&pkg, &svc_class));
    }

    fn pms_method(name: &str) -> acos_aidl::MethodInfo {
        acos_aidl::lookup_by_name("android.content.pm.IPackageManager", name)
            .expect("IPackageManager method")
            .clone()
    }

    fn service_receiver_test_state() -> PmsState {
        let mut state = PmsState::new();
        let pkg = state.primary().app.package_name.clone();
        let process = state.primary().app.process_name.clone();
        state.primary_mut().services = vec![
            ServiceInfo {
                name: format!("{pkg}.MimeService"),
                package_name: pkg.clone(),
                process_name: process.clone(),
                permission: String::new(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
            },
            ServiceInfo {
                name: format!("{pkg}.OtherService"),
                package_name: pkg.clone(),
                process_name: process,
                permission: String::new(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
            },
        ];
        state.primary_mut().manifest.services = vec![
            crate::ams::DeclaredComponent {
                package: pkg.clone(),
                class: format!("{pkg}.MimeService"),
                exported: true,
                launch_mode: 0,
                filters: vec![crate::ams::Filter {
                    actions: vec![format!("{pkg}.HANDLE")],
                    mime_types: vec!["text/plain".into()],
                    ..crate::ams::Filter::default()
                }],
                permission: None,
            },
            crate::ams::DeclaredComponent {
                package: pkg.clone(),
                class: format!("{pkg}.OtherService"),
                exported: true,
                launch_mode: 0,
                filters: vec![crate::ams::Filter {
                    actions: vec![format!("{pkg}.OTHER")],
                    ..crate::ams::Filter::default()
                }],
                permission: None,
            },
        ];
        state.primary_mut().manifest.receivers = vec![crate::ams::DeclaredComponent {
            package: pkg.clone(),
            class: format!("{pkg}.MimeReceiver"),
            exported: true,
            launch_mode: 0,
            filters: vec![crate::ams::Filter {
                actions: vec![format!("{pkg}.HANDLE")],
                mime_types: vec!["text/plain".into()],
                ..crate::ams::Filter::default()
            }],
            permission: None,
        }];
        state
    }

    fn resolve_info_component(ri: &Parcelable) -> &Parcelable {
        let Some(Value::Cond {
            present: true,
            values,
        }) = ri.field(0)
        else {
            panic!("ResolveInfo missing component: {ri:?}");
        };
        let Some(Value::Parcelable(component)) = values.first() else {
            panic!("ResolveInfo component missing payload: {values:?}");
        };
        component
    }

    #[test]
    fn service_and_receiver_queries_use_resolved_type_arg_when_intent_type_absent() {
        let state = service_receiver_test_state();
        let pkg = state.primary().app.package_name.clone();
        let mut svc = PmsService::new(Arc::new(Mutex::new(state)), crate::host::Wiring::default());

        let content_intent = crate::ams::IntentFacts {
            action: Some(format!("{pkg}.HANDLE")),
            data: Some(format!("content://{pkg}.files/item/1")),
            ..crate::ams::IntentFacts::default()
        };
        let args = vec![
            Value::TypedObject(content_intent.to_parcelable()),
            Value::Str(Some("text/plain".into())),
            Value::Long(0),
            Value::Int(0),
        ];

        let resolved = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &args,
            )
            .expect("resolveService");
        let Value::TypedObject(ri) = &resolved.reply[0] else {
            panic!("expected ResolveInfo: {:?}", resolved.reply);
        };
        assert_eq!(
            resolve_info_component(ri).field(0).and_then(Value::as_str),
            Some(format!("{pkg}.MimeService").as_str())
        );

        let services = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentServices"),
                &args,
            )
            .expect("queryIntentServices");
        let Value::TypedObject(svc_slice) = &services.reply[0] else {
            panic!("expected ParceledListSlice");
        };
        assert_eq!(
            parcelable::parceled_list_items(svc_slice)
                .expect("items")
                .len(),
            1
        );

        let receivers = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentReceivers"),
                &args,
            )
            .expect("queryIntentReceivers");
        let Value::TypedObject(rcv_slice) = &receivers.reply[0] else {
            panic!("expected ParceledListSlice");
        };
        let rcv_items = parcelable::parceled_list_items(rcv_slice).expect("items");
        assert_eq!(rcv_items.len(), 1);
        let Value::Parcelable(rcv_ri) = &rcv_items[0] else {
            panic!("ResolveInfo");
        };
        assert_eq!(
            resolve_info_component(rcv_ri)
                .field(0)
                .and_then(Value::as_str),
            Some(format!("{pkg}.MimeReceiver").as_str())
        );

        let explicit = crate::ams::IntentFacts::explicit(&pkg, format!("{pkg}.OtherService"));
        let explicit_reply = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &[
                    Value::TypedObject(explicit.to_parcelable()),
                    Value::Str(Some("image/png".into())),
                    Value::Long(0),
                    Value::Int(0),
                ],
            )
            .expect("explicit resolveService");
        let Value::TypedObject(exp_ri) = &explicit_reply.reply[0] else {
            panic!("expected ResolveInfo");
        };
        assert_eq!(
            resolve_info_component(exp_ri)
                .field(0)
                .and_then(Value::as_str),
            Some(format!("{pkg}.OtherService").as_str())
        );

        let with_intent_mime = crate::ams::IntentFacts {
            action: Some(format!("{pkg}.HANDLE")),
            mime_type: Some("image/png".into()),
            ..crate::ams::IntentFacts::default()
        };
        let no_override = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &[
                    Value::TypedObject(with_intent_mime.to_parcelable()),
                    Value::Str(Some("text/plain".into())),
                    Value::Long(0),
                    Value::Int(0),
                ],
            )
            .expect("intent mime_type preserved");
        assert_eq!(no_override.reply[0], Value::TypedObject(Parcelable::Null));
    }

    /// `android:enabled="false"` hides an alias, service or receiver from the
    /// default queries until `setComponentEnabledSetting` enables it.
    #[test]
    fn intent_queries_honor_the_manifest_enabled_state() {
        let mut state = service_receiver_test_state();
        let pkg = state.primary().app.package_name.clone();
        let alias = format!("{pkg}.LeakLauncher");
        let launcher = crate::ams::DeclaredComponent {
            package: pkg.clone(),
            class: alias.clone(),
            exported: true,
            launch_mode: 0,
            filters: vec![crate::ams::Filter {
                actions: vec![format!("{pkg}.HANDLE")],
                categories: vec!["android.intent.category.DEFAULT".into()],
                mime_types: vec!["text/plain".into()],
                ..crate::ams::Filter::default()
            }],
            permission: None,
        };
        let record = state.primary_mut();
        let mut activity = record.package.activities[0].clone();
        activity.name = alias.clone();
        record.package.activities.push(activity);
        record.manifest.activities.push(launcher);
        let classes = [
            ("queryIntentActivities", alias),
            ("queryIntentServices", format!("{pkg}.MimeService")),
            ("queryIntentReceivers", format!("{pkg}.MimeReceiver")),
        ];
        record.manifest.disabled = classes.iter().map(|(_, class)| class.clone()).collect();

        let state = Arc::new(Mutex::new(state));
        let mut svc = PmsService::new(Arc::clone(&state), crate::host::Wiring::default());
        let intent = crate::ams::IntentFacts {
            action: Some(format!("{pkg}.HANDLE")),
            mime_type: Some("text/plain".into()),
            ..crate::ams::IntentFacts::default()
        };
        let mut query = |method: &str, flags: i64| -> Vec<Option<i32>> {
            let reply = svc
                .call(
                    "android.content.pm.IPackageManager",
                    &pms_method(method),
                    &[
                        Value::TypedObject(intent.to_parcelable()),
                        Value::Str(None),
                        Value::Long(flags),
                        Value::Int(0),
                    ],
                )
                .expect(method);
            let Value::TypedObject(slice) = &reply.reply[0] else {
                panic!("slice");
            };
            parcelable::parceled_list_items(slice)
                .expect("items")
                .iter()
                .map(|item| {
                    let ri = item.as_parcelable().expect("ResolveInfo");
                    // `ComponentInfo.enabled`.
                    resolve_info_component(ri).field(14).and_then(Value::as_int)
                })
                .collect()
        };
        for (method, class) in &classes {
            assert!(query(method, 0).is_empty(), "{method}");
            assert_eq!(query(method, MATCH_DISABLED_COMPONENTS), [Some(0)], "{method}");
            assert!(state.lock().unwrap().set_component_setting(
                &pkg,
                class,
                PmsState::COMPONENT_ENABLED_STATE_ENABLED
            ));
            assert_eq!(query(method, 0), [Some(1)], "{method}");
        }
        state.lock().unwrap().primary_mut().app_enabled = false;
        for (method, _) in &classes {
            assert!(query(method, 0).is_empty(), "{method}: disabled application");
        }
    }

    #[test]
    fn service_and_receiver_queries_honor_component_enabled_settings() {
        let mut state = service_receiver_test_state();
        let pkg = state.primary().app.package_name.clone();
        let mime_svc = format!("{pkg}.MimeService");
        let other_svc = format!("{pkg}.OtherService");
        let mime_rcv = format!("{pkg}.MimeReceiver");
        state.set_component_setting(&pkg, &mime_svc, PmsState::COMPONENT_ENABLED_STATE_DISABLED);
        state.set_component_setting(
            &pkg,
            &mime_rcv,
            PmsState::COMPONENT_ENABLED_STATE_DISABLED_USER,
        );
        let mut svc = PmsService::new(Arc::new(Mutex::new(state)), crate::host::Wiring::default());

        let handle_intent = crate::ams::IntentFacts {
            action: Some(format!("{pkg}.HANDLE")),
            mime_type: Some("text/plain".into()),
            ..crate::ams::IntentFacts::default()
        };
        let default_args = vec![
            Value::TypedObject(handle_intent.to_parcelable()),
            Value::Str(None),
            Value::Long(0),
            Value::Int(0),
        ];
        let with_disabled_args = vec![
            Value::TypedObject(handle_intent.to_parcelable()),
            Value::Str(None),
            Value::Long(MATCH_DISABLED_COMPONENTS),
            Value::Int(0),
        ];

        let resolved_default = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &default_args,
            )
            .expect("resolveService default");
        assert_eq!(
            resolved_default.reply[0],
            Value::TypedObject(Parcelable::Null)
        );

        let services_default = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentServices"),
                &default_args,
            )
            .expect("queryIntentServices default");
        let Value::TypedObject(svc_default_slice) = &services_default.reply[0] else {
            panic!("slice");
        };
        assert!(parcelable::parceled_list_items(svc_default_slice)
            .expect("items")
            .is_empty());

        let receivers_default = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentReceivers"),
                &default_args,
            )
            .expect("queryIntentReceivers default");
        let Value::TypedObject(rcv_default_slice) = &receivers_default.reply[0] else {
            panic!("slice");
        };
        assert!(parcelable::parceled_list_items(rcv_default_slice)
            .expect("items")
            .is_empty());

        let enabled_other = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &[
                    Value::TypedObject(
                        crate::ams::IntentFacts::action(format!("{pkg}.OTHER")).to_parcelable(),
                    ),
                    Value::Str(None),
                    Value::Long(0),
                    Value::Int(0),
                ],
            )
            .expect("enabled service preserved");
        let Value::TypedObject(other_ri) = &enabled_other.reply[0] else {
            panic!("ResolveInfo");
        };
        assert_eq!(
            resolve_info_component(other_ri)
                .field(0)
                .and_then(Value::as_str),
            Some(other_svc.as_str())
        );
        assert_eq!(
            resolve_info_component(other_ri)
                .field(14)
                .and_then(Value::as_int),
            Some(1)
        );

        let resolved_incl = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("resolveService"),
                &with_disabled_args,
            )
            .expect("resolveService MATCH_DISABLED_COMPONENTS");
        let Value::TypedObject(ri) = &resolved_incl.reply[0] else {
            panic!("ResolveInfo");
        };
        let svc_comp = resolve_info_component(ri);
        assert_eq!(
            svc_comp.field(0).and_then(Value::as_str),
            Some(mime_svc.as_str())
        );
        assert_eq!(svc_comp.field(14).and_then(Value::as_int), Some(0));

        let services_incl = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentServices"),
                &with_disabled_args,
            )
            .expect("queryIntentServices MATCH_DISABLED_COMPONENTS");
        let Value::TypedObject(svc_incl_slice) = &services_incl.reply[0] else {
            panic!("slice");
        };
        assert_eq!(
            parcelable::parceled_list_items(svc_incl_slice)
                .expect("items")
                .len(),
            1
        );

        let receivers_incl = svc
            .call(
                "android.content.pm.IPackageManager",
                &pms_method("queryIntentReceivers"),
                &with_disabled_args,
            )
            .expect("queryIntentReceivers MATCH_DISABLED_COMPONENTS");
        let Value::TypedObject(rcv_incl_slice) = &receivers_incl.reply[0] else {
            panic!("slice");
        };
        let rcv_items = parcelable::parceled_list_items(rcv_incl_slice).expect("items");
        assert_eq!(rcv_items.len(), 1);
        let Value::Parcelable(rcv_ri) = &rcv_items[0] else {
            panic!("ResolveInfo");
        };
        let rcv_comp = resolve_info_component(rcv_ri);
        assert_eq!(
            rcv_comp.field(0).and_then(Value::as_str),
            Some(mime_rcv.as_str())
        );
        assert_eq!(rcv_comp.field(14).and_then(Value::as_int), Some(0));
    }
}

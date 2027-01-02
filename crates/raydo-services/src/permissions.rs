//! The one runtime-permission table (MODNOTIF2, ADR-0029 amendment).
//!
//! Before this module every permission answer came from the APK manifest:
//! `PmsState::check_permission` and `AtmsState::check_permission` each kept a
//! copy of the install-time `granted_permissions` list, and
//! `IPermissionManager` threw `UNSUPPORTED_ANDROID_API` at
//! `grantRuntimePermission`. That is three tables for one question, so
//! "grant changes `checkSelfPermission`" was impossible by construction.
//!
//! There is now **one** table. `registry::install` creates it and hands the
//! same `Arc` to `PmsState`, `AtmsState` and [`crate::host::ServiceHost`]; the
//! `permissions` module attaches to the same slot. Every read path answers
//! from it:
//!
//! | path | AOSP source |
//! |---|---|
//! | `IPackageManager.checkPermission` | `PackageManager.checkPermission` |
//! | `IActivityManager.checkPermission` | `Context.checkPermission` |
//! | `IPermissionManager.shouldShowRequestPermissionRationale` | `Activity.shouldShowRequestPermissionRationale` (`base/core/java/android/app/Activity.java:5761`) |
//! | `IPermissionManager.getPermissionFlags` | `PackageManager.getPermissionFlags` |
//! | `NotificationManager.areNotificationsEnabled` (via POST_NOTIFICATIONS) | `PermissionPolicyService` (`targetSdk >= 33`) |
//!
//! ## Semantics (AOSP, not invented)
//!
//! * **grant** — `grantRuntimePermission`: granted, `FLAG_PERMISSION_USER_SET`.
//! * **deny** — the user answered "Don't allow": not granted,
//!   `FLAG_PERMISSION_USER_SET`; the next `requestPermissions` may ask again.
//! * **deny, never ask again** — "Don't allow" + `FLAG_PERMISSION_USER_FIXED`:
//!   the dialog must not be shown again (`shouldShowRequestPermissionRationale`
//!   answers `false`, which is what the documentation says:
//!   "false if the user has previously denied the request and selected
//!   'don't ask again'").
//! * **revoke** — `revokeRuntimePermission`: back to the install-time answer,
//!   with the user-set/fixed flags cleared (a fresh install state).
//! * **rationale** — `true` only when the app asked, the user denied, it is not
//!   `USER_FIXED` and it is still not granted: the documented contract of
//!   `Activity.shouldShowRequestPermissionRationale`.
//!
//! A permission that has no entry in the table answers from the manifest
//! (install-time grants), exactly as before, so a normal permission keeps
//! working and a dangerous one starts *not* granted — which is what a phone
//! does (manifest `<uses-permission>` is a declaration, not a grant).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::permission_catalog;
use crate::value::{Parcelable, Value as WireValue};

/// The permission of op 92, all-files access.
pub const MANAGE_EXTERNAL_STORAGE: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";

/// Host-side file in a Session's app-data root that carries permission and
/// app-op state across a `reset` task relaunch. It is removed with the app data
/// on a clearing scope (stock `pm clear`).
pub const STATE_FILE_NAME: &str = ".raydo-permission-state.json";

/// `PermissionManager.KILL_APP_REASON_PERMISSIONS_REVOKED`
/// (`PermissionManagerServiceImpl.onPermissionRevoked` passes it to
/// `ActivityManager.killUidForPermissionChange`).
pub const KILL_REASON_PERMISSIONS_REVOKED: &str = "permissions revoked";

/// The reason `StorageManagerService.onAppOpsChanged` passes when op 92 leaves
/// `MODE_ALLOWED` (`AppOpsManager.opToName(OP_MANAGE_EXTERNAL_STORAGE) +
/// " changed."`).
pub const KILL_REASON_MANAGE_EXTERNAL_STORAGE: &str = "MANAGE_EXTERNAL_STORAGE changed.";

/// `Process.SYSTEM_UID`: `system_server`, the uid every host-originated binder
/// transaction runs as (BINDERPID).
pub const SYSTEM_UID: u32 = 1000;

/// `PackageManager.PERMISSION_GRANTED`.
pub const PERMISSION_GRANTED: i32 = 0;
/// `PackageManager.PERMISSION_DENIED`.
pub const PERMISSION_DENIED: i32 = -1;

/// True for Android isolated and app-zygote isolated app ids.
#[must_use]
pub fn is_isolated_uid(uid: u32) -> bool {
    (90_000..100_000).contains(&(uid % 100_000))
}

fn write_state_file(path: &Path, doc: &Value) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", path.display()),
        )
    })?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid permission state path {}", path.display()),
            )
        })?;
    let tmp = parent.join(format!(".{name}.tmp"));
    let bytes = serde_json::to_vec(doc)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    fs::write(&tmp, bytes)?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

/// Apply stock `pm clear`'s permission half (`clearApplicationUserData` ->
/// `resetRuntimePermissions`): drop the runtime-grant entries and clear the
/// user flags of the rest. Special app-op state (`MANAGE_EXTERNAL_STORAGE` and
/// other packages' op-92 grants) stays, because stock does not reset AppOps
/// modes when app data is cleared.
pub fn reset_runtime_permissions_state(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut doc: Value = serde_json::from_slice(bytes).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("permission state is not JSON: {error}"),
        )
    })?;
    let Some(root) = doc.as_object_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "permission state is not a JSON object",
        ));
    };
    if let Some(entries) = root.get_mut("entries").and_then(Value::as_object_mut) {
        entries.retain(|name, _| !PermissionStore::is_dangerous(name));
        for entry in entries.values_mut() {
            if let Some(fields) = entry.as_object_mut() {
                for flag in ["user_set", "user_fixed", "requested"] {
                    fields.insert(flag.to_string(), json!(false));
                }
            }
        }
    }
    serde_json::to_vec(&doc)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Per-user app id (`UserHandle.getAppId`).
#[must_use]
pub fn app_id(uid: u32) -> u32 {
    uid % 100_000
}

/// `PackageManager.ACTION_REQUEST_PERMISSIONS`
/// (`base/core/java/android/content/pm/PackageManager.java:4998`).
pub const ACTION_REQUEST_PERMISSIONS: &str = "android.content.pm.action.REQUEST_PERMISSIONS";
/// `PackageManager.EXTRA_REQUEST_PERMISSIONS_NAMES` (`:5021`).
pub const EXTRA_REQUEST_PERMISSIONS_NAMES: &str =
    "android.content.pm.extra.REQUEST_PERMISSIONS_NAMES";
/// The package `PackageManager.getPermissionControllerPackageName()` answers
/// (`PackageManager.java:7049` -> `setPackage(...)`).
pub const PERMISSION_CONTROLLER_PACKAGE: &str = "com.android.permissioncontroller";
/// `PackageManager.EXTRA_REQUEST_PERMISSIONS_RESULTS` (`:5047`): the `int[]`
/// grant results the controller returns (`PERMISSION_GRANTED`/`PERMISSION_DENIED`).
pub const EXTRA_REQUEST_PERMISSIONS_RESULTS: &str =
    "android.content.pm.extra.REQUEST_PERMISSIONS_RESULTS";
/// Raydo system-app result contract: the controller's "Don't ask again" answer
/// (`FLAG_PERMISSION_USER_FIXED`). AOSP's controller calls
/// `IPermissionManager.updatePermissionFlags(… FLAG_PERMISSION_USER_FIXED …)`
/// directly; the Raydo guest app cannot reach the hidden `IPermissionManager`
/// stub, so it says so in the result Intent and the host applies the same flag.
pub const EXTRA_REQUEST_PERMISSIONS_NEVER_ASK_AGAIN: &str =
    "android.content.pm.extra.REQUEST_PERMISSIONS_NEVER_ASK_AGAIN";
/// Raydo system-app launch contract: permissions already granted when the
/// request was routed (the controller skips them, like
/// `GrantPermissionsActivity.allRequestedPermissionsGranted`).
pub const EXTRA_GRANTED: &str = "raydo.permission.GRANTED";
/// Raydo system-app launch contract: permissions denied with
/// `FLAG_PERMISSION_USER_FIXED` ("don't ask again"), which the controller does
/// not ask about again.
pub const EXTRA_FIXED: &str = "raydo.permission.FIXED";
/// Raydo system-app launch contract: permissions with `FLAG_PERMISSION_USER_SET`
/// (the dialog selects "Don't allow & don't ask again" only for these groups).
pub const EXTRA_USER_SET: &str = "raydo.permission.USER_SET";
/// Raydo system-app launch contract: the requesting package (the controller's
/// `getCallingPackage()` equivalent; the system app cannot read the caller).
pub const EXTRA_CALLING_PACKAGE: &str = "raydo.permission.CALLING_PACKAGE";

/// A `REQUEST_PERMISSIONS` intent, reduced to what the system needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsRequest {
    /// The permissions the app asked for, in the app's order.
    pub permissions: Vec<String>,
    /// The intent's target package (`com.android.permissioncontroller`).
    pub package: String,
}

/// Recognise the framework's permission-request intent.
///
/// `Activity.requestPermissions` builds it with `buildRequestPermissionsIntent`
/// (`ACTION_REQUEST_PERMISSIONS` + `EXTRA_REQUEST_PERMISSIONS_NAMES`, addressed
/// to the permission controller package) and starts it for a result. Anything
/// that is not that intent is `None` and takes the normal launch path.
#[must_use]
pub fn permission_request(intent: &crate::ams::IntentFacts) -> Option<PermissionsRequest> {
    let is_request = intent.action.as_deref() == Some(ACTION_REQUEST_PERMISSIONS)
        || (intent.package.as_deref() == Some(PERMISSION_CONTROLLER_PACKAGE)
            && intent.extras.contains_key(EXTRA_REQUEST_PERMISSIONS_NAMES));
    if !is_request {
        return None;
    }
    let permissions = match intent.extras.get(EXTRA_REQUEST_PERMISSIONS_NAMES) {
        Some(crate::ams::Extra::Strings(items)) => items.clone(),
        _ => Vec::new(),
    };
    Some(PermissionsRequest {
        permissions,
        package: intent
            .package
            .clone()
            .unwrap_or_else(|| PERMISSION_CONTROLLER_PACKAGE.to_string()),
    })
}

/// `PackageManager.FLAG_PERMISSION_USER_SET` (`base/core/java/android/content/pm/PackageManager.java:5090`).
pub const FLAG_PERMISSION_USER_SET: i32 = 1 << 0;
/// `PackageManager.FLAG_PERMISSION_USER_FIXED` (`:5100`) — "don't ask again".
pub const FLAG_PERMISSION_USER_FIXED: i32 = 1 << 1;
/// `PackageManager.FLAG_PERMISSION_POLICY_FIXED` (`:5110`) — never set by Raydo.
pub const FLAG_PERMISSION_POLICY_FIXED: i32 = 1 << 2;
/// `PackageManager.FLAG_PERMISSION_SYSTEM_FIXED` (`:5135`) — never set by Raydo.
pub const FLAG_PERMISSION_SYSTEM_FIXED: i32 = 1 << 4;
/// `PackageManager.FLAG_PERMISSION_GRANTED_BY_DEFAULT` (`:5146`) — an install-time grant.
pub const FLAG_PERMISSION_GRANTED_BY_DEFAULT: i32 = 1 << 5;

/// The `android.permission-group.*` prefix a `PermissionInfo.group` carries.
pub const GROUP_PREFIX: &str = "android.permission-group.";

/// `PermissionInfo.PROTECTION_*` bits (`base/core/java/android/content/pm/PermissionInfo.java:50-310`).
///
/// Used to turn the `<permission android:protectionLevel="...">` attribute an
/// app declares into the int `PermissionInfo.protectionLevel` carries.
#[must_use]
pub fn protection_bits(declared: &str) -> i32 {
    let trimmed = declared.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if let Ok(bits) = u32::from_str_radix(hex, 16) {
            return bits as i32;
        }
    } else if let Ok(bits) = trimmed.parse::<i32>() {
        return bits;
    }
    let mut base = 0;
    let mut flags = 0;
    for part in declared.split('|') {
        match part.trim() {
            "normal" => base = 0x0,
            "dangerous" => base = 0x1,
            "signature" => base = 0x2,
            "signatureOrSystem" => base = 0x3,
            "internal" => base = 0x4,
            "privileged" | "system" => flags |= 0x10,
            "development" => flags |= 0x20,
            "appop" => flags |= 0x40,
            "pre23" => flags |= 0x80,
            "installer" => flags |= 0x100,
            "verifier" => flags |= 0x200,
            "preinstalled" => flags |= 0x400,
            "setup" => flags |= 0x800,
            "instant" => flags |= 0x1000,
            "runtime" => flags |= 0x2000,
            "oem" => flags |= 0x4000,
            "vendorPrivileged" => flags |= 0x8000,
            "textClassifier" => flags |= 0x1_0000,
            "wellbeing" => flags |= 0x2_0000,
            "documenter" => flags |= 0x4_0000,
            "configurator" => flags |= 0x8_0000,
            "incidentReportApprover" => flags |= 0x10_0000,
            "appPredictor" => flags |= 0x20_0000,
            "module" => flags |= 0x40_0000,
            "companion" => flags |= 0x80_0000,
            "retailDemo" => flags |= 0x100_0000,
            "recents" => flags |= 0x200_0000,
            "role" => flags |= 0x400_0000,
            "knownSigner" => flags |= 0x800_0000,
            _ => {}
        }
    }
    base | flags
}

/// One permission's `PermissionInfo` facts, as `IPermissionManager` answers
/// them.
///
/// This is the *description* half of the permission model (SYSUI3B): the
/// runtime state stays in [`PermissionStore`]'s entry table, and the label /
/// group / description come from [`crate::permission_catalog`] for a platform
/// permission or from the installed package's own `<permission>` declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDescription {
    /// The permission name (`android.permission.CAMERA`).
    pub name: String,
    /// The defining package (`android` for a platform permission).
    pub package_name: String,
    /// `PackageItemInfo.nonLocalizedLabel`: what `PermissionInfo.loadLabel`
    /// returns without resolving resources.
    pub label: Option<String>,
    /// `PermissionInfo.nonLocalizedDescription`.
    pub description: Option<String>,
    /// The full group name (`android.permission-group.CAMERA`).
    pub group: String,
    /// `PermissionInfo.protectionLevel`.
    pub protection_level: i32,
    /// `android:backgroundPermission`, when declared.
    pub background_permission: Option<String>,
}

impl PermissionDescription {
    /// The `android.content.pm.PermissionInfo` parcelable payload, in the
    /// image's own `writeToParcel` order (see [`crate::parcelable`]).
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.PermissionInfo",
            vec![
                // PackageItemInfo prefix
                WireValue::Str8(Some(self.name.clone())),
                WireValue::Str8(Some(self.package_name.clone())),
                WireValue::Int(0), // banner
                WireValue::Str(self.label.clone()),
                WireValue::Int(0), // icon
                WireValue::Int(0), // labelRes (the label is non-localized)
                WireValue::Bundle(None),
                WireValue::Int(0), // showUser
                WireValue::Int(0), // showBadge
                // PermissionInfo
                WireValue::Int(self.protection_level),
                WireValue::Int(0), // flags
                WireValue::Str8(Some(self.group.clone())),
                WireValue::Str8(self.background_permission.clone()),
                WireValue::Int(0), // descriptionRes (non-localized)
                WireValue::Int(0), // requestRes
                WireValue::Str(self.description.clone()),
                // `knownCerts` is a `Parcelling.ForStringSet`; a null set is the
                // same leading int the verified `PermissionInfo` codec writes.
                WireValue::Int(0),
            ],
        )
    }
}

/// One permission group's `PermissionGroupInfo` facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupDescription {
    /// The full group name (`android.permission-group.CAMERA`).
    pub name: String,
    /// The defining package (`android`).
    pub package_name: String,
    /// `PackageItemInfo.nonLocalizedLabel` (the dialog's group title).
    pub label: Option<String>,
    /// `PermissionGroupInfo.nonLocalizedDescription`.
    pub description: Option<String>,
    /// `PermissionGroupInfo.priority`.
    pub priority: i32,
}

impl GroupDescription {
    /// The `android.content.pm.PermissionGroupInfo` parcelable payload, in the
    /// image's own `writeToParcel` order (see [`crate::parcelable`]).
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        Parcelable::ordered(
            "android.content.pm.PermissionGroupInfo",
            vec![
                // PackageItemInfo prefix
                WireValue::Str8(Some(self.name.clone())),
                WireValue::Str8(Some(self.package_name.clone())),
                WireValue::Int(0), // banner
                WireValue::Str(self.label.clone()),
                WireValue::Int(0), // icon
                WireValue::Int(0), // labelRes (the label is non-localized)
                WireValue::Bundle(None),
                WireValue::Int(0), // showUser
                WireValue::Int(0), // showBadge
                // PermissionGroupInfo
                WireValue::Int(0), // descriptionRes (non-localized)
                WireValue::Int(0), // requestRes
                WireValue::Int(0), // requestDetailResourceId
                WireValue::Int(0), // backgroundRequestResourceId
                WireValue::Int(0), // backgroundRequestDetailResourceId
                WireValue::Str(self.description.clone()),
                WireValue::Int(0), // flags
                WireValue::Int(self.priority),
            ],
        )
    }
}

/// One permission's runtime state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PermissionEntry {
    /// The permission is granted right now.
    pub granted: bool,
    /// The user answered the dialog at least once (`FLAG_PERMISSION_USER_SET`).
    pub user_set: bool,
    /// The user chose "don't ask again" (`FLAG_PERMISSION_USER_FIXED`).
    pub user_fixed: bool,
    /// The app actually called `requestPermissions` for it.
    pub requested: bool,
}

impl PermissionEntry {
    /// The `getPermissionFlags` answer.
    #[must_use]
    pub fn flags(&self, install_time_granted: bool) -> i32 {
        let mut flags = 0;
        if self.user_set {
            flags |= FLAG_PERMISSION_USER_SET;
        }
        if self.user_fixed {
            flags |= FLAG_PERMISSION_USER_FIXED;
        }
        if self.granted && !self.user_set && install_time_granted {
            flags |= FLAG_PERMISSION_GRANTED_BY_DEFAULT;
        }
        flags
    }
}

/// One `requestPermissions` the framework delivered to the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// Permissions asked for, in the app's order.
    pub permissions: Vec<String>,
    /// `Activity.requestPermissions` request code.
    pub request_code: i32,
    /// `PackageManager.EXTRA_REQUEST_PERMISSIONS_NAMES` target package
    /// (`com.android.permissioncontroller` on a device).
    pub package: String,
}

/// The shell permission identity delegated to the instrumented test process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShellIdentity {
    /// UID that adopted the shell identity.
    uid: i32,
    /// Package named by the delegation.
    package: String,
    /// `true` when `adoptShellPermissionIdentity(null)` adopted all shell
    /// permissions.
    all: bool,
    /// Adopted permission names when `all` is `false`.
    permissions: Vec<String>,
}

/// One process stop requested by a permission or app-op revocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingProcessKill {
    /// The package whose process must stop.
    pub package: String,
    /// The package UID, when the published UID table names one.
    pub uid: Option<u32>,
    /// The stock kill reason.
    pub reason: String,
    /// Stop only secondary processes; the primary process keeps running.
    pub background_only: bool,
    /// When set, stop only the secondary process with this tag.
    pub target_tag: Option<u32>,
}

/// The runtime-permission table.
///
/// Raydo installs one package per session, so the table is keyed by permission
/// name; `package` records which app it belongs to for the JSON control op.
#[derive(Debug, Default)]
pub struct PermissionStore {
    /// The package these answers are for (the installed APK).
    pub package: String,
    /// Per-permission state, in permission-name order.
    entries: BTreeMap<String, PermissionEntry>,
    /// Manifest permissions, published by the PMS when its state is built.
    install_time: Vec<String>,
    /// `<permission>` elements the installed package declares itself (SYSUI3B):
    /// a custom permission's `PermissionInfo` comes from here, never from the
    /// platform catalog and never from a guess.
    declared: Vec<raydo_apk::manifest::DeclaredPermission>,
    /// Every `requestPermissions` the system received, in order.
    pub requests: Vec<PermissionRequest>,
    /// Requests the system could not hand to a permission dialog (no controller
    /// system app), kept as evidence: `(permissions, package)`.
    pub refused: Vec<(Vec<String>, String)>,
    /// Control-op/driver mutations, in order (`grant:camera`, ...).
    pub mutations: Vec<String>,
    /// SYSUI1: the `permissions` module's `system_ui` setting. `true` (the
    /// `real` profile's default) routes `requestPermissions` to the guest
    /// permission-controller system app; `false` keeps MODNOTIF2's structured
    /// `PERMISSION_UI_UNAVAILABLE`.
    dialogs: bool,
    /// Every installed package's `(uid, package, manifest grants)`, published
    /// by the PMS (`PmsState::uid_grants`). This is the table
    /// `IPermissionManager.checkUidPermission` answers from: the framework asks
    /// that question with a **uid** (`ActivityManager.checkComponentPermission`
    /// -> `Context.checkCallingPermission`), and only the package manager knows
    /// which package (and which install-time grants) a uid names.
    pub uid_grants: Vec<(i32, String, Vec<String>)>,
    /// Verified active microG packages and their allowed location permissions:
    /// `(uid, package, permissions)`. Empty unless a verified microG Session is
    /// active.
    pub microg_verified: Vec<(i32, String, Vec<String>)>,
    /// Privileged system packages and their granted permissions: `(uid, package, permissions)`.
    pub privileged_uid_grants: Vec<(i32, String, Vec<String>)>,
    /// `(package, targetSdkVersion, requestLegacyExternalStorage)` of every
    /// installed package, published by the PMS.
    storage_targets: Vec<(String, i32, bool)>,
    /// Packages other than [`Self::package`] that hold op 92.
    all_files: std::collections::BTreeSet<String>,
    /// Process stops the launcher must carry out, in request order.
    pending_kills: Vec<PendingProcessKill>,
    /// Where mutations are written so a `reset` relaunch keeps this state.
    persist_path: Option<PathBuf>,
    /// The transient shell identity delegated through `UiAutomation`.
    shell_identity: Option<ShellIdentity>,
    /// Runtime grant state for installed packages other than [`Self::package`]:
    /// `(package, permission) -> granted`. Filled by `grant_runtime` and
    /// consulted by `check_uid_permission` before install-time grants.
    other_runtime: BTreeMap<(String, String), bool>,
    /// Registered attribution sources: `(token binder id, source identity)`.
    attribution_sources: Vec<(Option<u64>, String)>,
}

impl PermissionStore {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the table for `package` with the manifest's install-time grants.
    #[must_use]
    pub fn for_package(package: &str, install_time: &[String]) -> Self {
        Self {
            package: package.to_string(),
            entries: BTreeMap::new(),
            install_time: install_time.to_vec(),
            declared: Vec::new(),
            requests: Vec::new(),
            refused: Vec::new(),
            mutations: Vec::new(),
            dialogs: false,
            uid_grants: Vec::new(),
            microg_verified: Vec::new(),
            privileged_uid_grants: Vec::new(),
            storage_targets: Vec::new(),
            all_files: std::collections::BTreeSet::new(),
            pending_kills: Vec::new(),
            persist_path: None,
            shell_identity: None,
            other_runtime: BTreeMap::new(),
            attribution_sources: Vec::new(),
        }
    }

    /// Record an attribution source registration, replacing an existing entry
    /// with the same token.
    pub fn register_attribution_source(&mut self, token: Option<u64>, identity: String) {
        self.attribution_sources.retain(|(id, _)| *id != token);
        self.attribution_sources.push((token, identity));
    }

    /// True when `token` was registered with exactly this source identity.
    #[must_use]
    pub fn is_attribution_source_registered(&self, token: Option<u64>, identity: &str) -> bool {
        self.attribution_sources
            .iter()
            .any(|(id, known)| *id == token && known == identity)
    }

    /// Load a persisted permission/app-op snapshot, then write every later
    /// mutation back to `path`. A missing file is a fresh install state.
    pub fn attach_state_file(&mut self, path: PathBuf) -> std::io::Result<()> {
        match fs::read(&path) {
            Ok(bytes) => {
                let doc: Value = serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("permission state {} is not JSON: {error}", path.display()),
                    )
                })?;
                let same_package = doc
                    .get("package")
                    .and_then(Value::as_str)
                    .map_or(true, |package| {
                        self.package.is_empty() || package == self.package
                    });
                if same_package {
                    let mut entries = BTreeMap::new();
                    if let Some(map) = doc.get("entries").and_then(Value::as_object) {
                        for (name, value) in map {
                            let Some(fields) = value.as_object() else {
                                continue;
                            };
                            entries.insert(
                                name.clone(),
                                PermissionEntry {
                                    granted: fields
                                        .get("granted")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    user_set: fields
                                        .get("user_set")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    user_fixed: fields
                                        .get("user_fixed")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    requested: fields
                                        .get("requested")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                },
                            );
                        }
                    }
                    self.entries = entries;
                    self.all_files = doc
                        .get("all_files")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.persist_path = Some(path);
        Ok(())
    }

    /// Write the runtime-permission table and op-92 grants to the state file.
    /// Best-effort: a read-only or full disk is reported on stderr and never
    /// turns a permission API answer into a failure.
    fn persist_state(&self) {
        let Some(path) = self.persist_path.as_deref() else {
            return;
        };
        let entries: serde_json::Map<String, Value> = self
            .entries
            .iter()
            .map(|(name, entry)| {
                (
                    name.clone(),
                    json!({
                        "granted": entry.granted,
                        "user_set": entry.user_set,
                        "user_fixed": entry.user_fixed,
                        "requested": entry.requested,
                    }),
                )
            })
            .collect();
        let doc = json!({
            "version": 1,
            "package": self.package,
            "entries": entries,
            "all_files": self.all_files.iter().cloned().collect::<Vec<_>>(),
        });
        if let Err(error) = write_state_file(path, &doc) {
            eprintln!(
                "raydo-services: permission state: cannot write {}: {error}",
                path.display()
            );
        }
    }

    /// Turn the permission dialog on/off (`system_ui: dialogs|off`).
    pub fn set_dialogs(&mut self, enabled: bool) {
        self.dialogs = enabled;
        self.mutations
            .push(format!("system_ui:{}", if enabled { "dialogs" } else { "off" }));
    }

    /// Whether the framework's request is routed to the controller system app.
    #[must_use]
    pub fn dialogs_enabled(&self) -> bool {
        self.dialogs
    }

    /// True when the permission was denied with "don't ask again"
    /// (`FLAG_PERMISSION_USER_FIXED`), which suppresses a second dialog.
    #[must_use]
    pub fn never_ask_again(&self, permission: &str) -> bool {
        self.entries
            .get(permission)
            .is_some_and(|entry| entry.user_fixed && !entry.granted)
    }

    /// Attach the installed package's manifest grants (called by the PMS when
    /// its state is built; the table is shared, so it is filled in place).
    pub fn set_install_time(&mut self, package: &str, granted: &[String]) {
        if !package.is_empty() {
            self.package = package.to_string();
        }
        self.install_time = granted.to_vec();
    }

    /// True when the manifest declared this permission.
    #[must_use]
    pub fn is_declared(&self, permission: &str) -> bool {
        self.install_time.iter().any(|p| p == permission)
    }

    /// True when the permission is a **runtime (dangerous)** one.
    ///
    /// `permission_catalog::PERMISSIONS` is the platform's dangerous set
    /// (`protectionLevel` `0x1`), i.e. exactly the permissions the user has to
    /// grant: they are not install-time grants, so a manifest declaration alone
    /// must not answer `PERMISSION_GRANTED`.
    #[must_use]
    pub fn is_dangerous(permission: &str) -> bool {
        permission_catalog::permission(permission).is_some()
    }

    #[must_use]
    pub fn is_install_time_grantable(permission: &str) -> bool {
        Self::is_install_time_grantable_with_declared(permission, &[])
    }

    #[must_use]
    pub fn is_install_time_grantable_with_declared(
        permission: &str,
        declared: &[raydo_apk::manifest::DeclaredPermission],
    ) -> bool {
        if permission == crate::modules::gms::SEND_PERMISSION {
            return false;
        }
        if let Some(level) = permission_catalog::platform_protection_level(permission) {
            return (level & 0x0f) == 0;
        }
        if let Some(row) = declared.iter().find(|row| row.name == permission) {
            let base = protection_bits(row.protection_level.as_deref().unwrap_or("normal")) & 0x0f;
            return base == 0 || base == 2 || base == 3;
        }
        !Self::is_dangerous(permission)
    }

    fn can_install_time_grant(&self, permission: &str) -> bool {
        Self::is_install_time_grantable_with_declared(permission, &self.declared)
    }

    /// Publish the installed package's own `<permission>` declarations
    /// (SYSUI3B). The PMS calls this with the same state change that publishes
    /// the install-time grants, so `getPermissionInfo` for a custom permission
    /// and `checkPermission` for it can never disagree about the package.
    pub fn set_declared_permissions(
        &mut self,
        package: &str,
        declared: &[raydo_apk::manifest::DeclaredPermission],
    ) {
        if self.package.is_empty() && !package.is_empty() {
            self.package = package.to_string();
        }
        self.declared = declared.to_vec();
    }

    /// `IPermissionManager.getPermissionInfo`: the platform catalog first (the
    /// AOSP label/description/group), then the installed package's own
    /// `<permission>` declarations. `None` is the honest answer for an unknown
    /// permission: the framework turns it into `NameNotFoundException`, and the
    /// dialog's last-segment fallback is what a device would show for a
    /// permission Raydo cannot describe.
    #[must_use]
    pub fn permission_description(&self, permission: &str) -> Option<PermissionDescription> {
        if let Some(row) = permission_catalog::permission(permission) {
            return Some(PermissionDescription {
                name: row.name.to_string(),
                package_name: "android".to_string(),
                label: row.label.map(str::to_string),
                description: row.description.map(str::to_string),
                group: format!("{GROUP_PREFIX}{}", row.group),
                protection_level: row.protection_level,
                background_permission: row.background_permission.map(str::to_string),
            });
        }
        let declared = self.declared.iter().find(|row| row.name == permission)?;
        Some(PermissionDescription {
            name: declared.name.clone(),
            package_name: self.package.clone(),
            label: declared.label.clone(),
            description: declared.description.clone(),
            group: declared
                .group
                .clone()
                .unwrap_or_else(|| format!("{GROUP_PREFIX}UNDEFINED")),
            protection_level: protection_bits(
                declared.protection_level.as_deref().unwrap_or("normal"),
            ),
            background_permission: declared.background_permission.clone(),
        })
    }

    /// The `PermissionInfo.protectionLevel` bits for `permission`, using the
    /// same metadata sources as `getPermissionInfo`: the dangerous platform
    /// catalog and installed package declarations first, then the complete
    /// platform protection-level table (normal/signature/appop permissions).
    /// `None` means Raydo has no permission metadata for the name.
    #[must_use]
    pub fn permission_protection_level(&self, permission: &str) -> Option<i32> {
        if let Some(info) = self.permission_description(permission) {
            return Some(info.protection_level);
        }
        permission_catalog::platform_protection_level(permission)
    }

    /// True when the published UID table assigns `package` to `uid`. Used by
    /// `IAppOpsService` to reject forged package names before answering a
    /// check.
    #[must_use]
    pub fn package_belongs_to_uid(&self, uid: u32, package: &str) -> bool {
        let Ok(uid) = i32::try_from(uid) else {
            return false;
        };
        self.uid_grants
            .iter()
            .any(|(owner, name, _)| *owner == uid && name == package)
    }

    /// `IPermissionManager.getPermissionGroupInfo`: a platform group in AOSP's
    /// own words. A group the app declared itself has no catalog row (its label
    /// would live in the app's resources, which Raydo does not resolve), so the
    /// honest answer is `None`.
    #[must_use]
    pub fn group_description(&self, group: &str) -> Option<GroupDescription> {
        let row = permission_catalog::group(group)?;
        Some(GroupDescription {
            name: row.name.to_string(),
            package_name: "android".to_string(),
            label: row.label.map(str::to_string),
            description: row.description.map(str::to_string),
            priority: row.priority,
        })
    }

    /// `IPermissionManager.queryPermissionsByGroup`: every platform permission
    /// in `group`, plus any the installed package declares in it.
    #[must_use]
    pub fn permissions_in_group(&self, group: &str) -> Vec<PermissionDescription> {
        let short = group.strip_prefix(GROUP_PREFIX).unwrap_or(group);
        let mut rows: Vec<PermissionDescription> = permission_catalog::permissions_in_group(short)
            .into_iter()
            .filter_map(|row| self.permission_description(row.name))
            .collect();
        for declared in &self.declared {
            let declared_short = declared
                .group
                .as_deref()
                .map(|name| name.strip_prefix(GROUP_PREFIX).unwrap_or(name));
            if declared_short == Some(short) {
                if let Some(row) = self.permission_description(&declared.name) {
                    rows.push(row);
                }
            }
        }
        rows
    }

    /// `IPermissionManager.getAllPermissionGroups`: every platform group.
    #[must_use]
    pub fn group_descriptions(&self) -> Vec<GroupDescription> {
        permission_catalog::GROUPS
            .iter()
            .filter_map(|row| self.group_description(row.name))
            .collect()
    }

    /// The entry for `permission`, when the runtime table has one.
    #[must_use]
    pub fn entry(&self, permission: &str) -> Option<&PermissionEntry> {
        self.entries.get(permission)
    }

    /// `grantRuntimePermission` for a named installed package: the primary
    /// package updates its runtime table; any other installed package records
    /// the grant in `other_runtime`.
    pub fn grant_runtime(&mut self, package: &str, permission: &str) {
        if package.is_empty() || self.package.is_empty() || package == self.package {
            self.grant(permission);
            return;
        }
        self.other_runtime
            .insert((package.to_string(), permission.to_string()), true);
        self.mutations
            .push(format!("grant:{package}:{permission}"));
    }

    /// `grantRuntimePermission`: grant and mark the user as having set it.
    ///
    /// `user_set`/`requested` are what a dialog answer implies: the app asked
    /// and the user answered. A *pre-grant* configured before launch is the same
    /// thing done ahead of time, which is why the fixture app never needs a
    /// dialog in that arm.
    pub fn grant(&mut self, permission: &str) {
        let entry = self.entries.entry(permission.to_string()).or_default();
        entry.granted = true;
        entry.user_set = true;
        entry.user_fixed = false;
        entry.requested = true;
        self.mutations.push(format!("grant:{permission}"));
        self.persist_state();
    }

    /// The user answered "Don't allow" (`never_ask_again` = "Don't allow" plus
    /// the system's `USER_FIXED` flag).
    pub fn deny(&mut self, permission: &str, never_ask_again: bool) {
        let before = self.check(permission);
        let entry = self.entries.entry(permission.to_string()).or_default();
        entry.granted = false;
        entry.user_set = true;
        entry.user_fixed = never_ask_again;
        entry.requested = true;
        self.mutations.push(format!(
            "deny:{permission}{}",
            if never_ask_again { ":fixed" } else { "" }
        ));
        if before == PERMISSION_GRANTED && self.check(permission) != PERMISSION_GRANTED {
            let package = self.package.clone();
            self.request_kill(&package, KILL_REASON_PERMISSIONS_REVOKED);
        }
        self.persist_state();
    }

    /// `revokeRuntimePermission`: forget the runtime state, back to install.
    pub fn revoke(&mut self, permission: &str) {
        let before = self.check(permission);
        self.entries.remove(permission);
        self.mutations.push(format!("revoke:{permission}"));
        if before == PERMISSION_GRANTED && self.check(permission) != PERMISSION_GRANTED {
            let package = self.package.clone();
            if permission == MANAGE_EXTERNAL_STORAGE {
                self.request_kill(&package, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
            } else if Self::is_dangerous(permission) {
                self.request_kill(&package, KILL_REASON_PERMISSIONS_REVOKED);
            }
        }
        self.persist_state();
    }

    /// `revokeRuntimePermission(packageName, permissionName, userId, reason)`:
    /// the package form the framework proxy calls. The runtime table describes
    /// the session's primary package; a caller naming it (or no package) takes
    /// the same path as [`Self::revoke`]. A named other package is still a
    /// permission revocation of that package, so it requests its process stop
    /// with the caller's reason.
    pub fn revoke_runtime(&mut self, package: &str, permission: &str, reason: Option<&str>) {
        if package.is_empty() || self.package.is_empty() || package == self.package {
            let before = self.check(permission);
            self.entries.remove(permission);
            self.mutations.push(format!("revoke:{permission}"));
            if Self::is_dangerous(permission)
                && before == PERMISSION_GRANTED
                && self.check(permission) != PERMISSION_GRANTED
            {
                let package = self.package.clone();
                self.request_kill(
                    &package,
                    reason.unwrap_or(KILL_REASON_PERMISSIONS_REVOKED),
                );
            }
            self.persist_state();
            return;
        }
        self.other_runtime
            .insert((package.to_string(), permission.to_string()), false);
        self.mutations
            .push(format!("revoke:{package}:{permission}"));
        if Self::is_dangerous(permission) {
            self.request_kill(package, reason.unwrap_or(KILL_REASON_PERMISSIONS_REVOKED));
        }
    }

    /// `revokePostNotificationPermissionWithoutKillForTest`: drop the
    /// POST_NOTIFICATIONS grant without scheduling a process stop.
    pub fn revoke_post_notification_without_kill(&mut self, package: &str) {
        let permission = "android.permission.POST_NOTIFICATIONS";
        if package.is_empty() || self.package.is_empty() || package == self.package {
            self.entries.remove(permission);
            self.mutations.push(format!("revoke:{permission}"));
            self.persist_state();
            return;
        }
        self.other_runtime
            .insert((package.to_string(), permission.to_string()), false);
        self.mutations
            .push(format!("revoke:{package}:{permission}"));
        self.persist_state();
    }

    /// Drop all permission state owned by an uninstalled package.
    pub fn remove_package(&mut self, package: &str) {
        self.other_runtime
            .retain(|(entry_package, _), _| entry_package != package);
        self.all_files.remove(package);
        if self.package == package {
            self.entries.clear();
            self.install_time.clear();
        }
        self.persist_state();
    }

    /// Queue the process stop of a force-stopped package.
    pub fn request_force_stop_kill(&mut self, package: &str) {
        self.request_kill(package, "force stop");
    }

    /// Queue the background process stop of `killBackgroundProcesses`. The
    /// primary process is foreground and keeps running.
    pub fn request_background_kill(&mut self, package: &str) {
        let package = if package.is_empty() {
            self.package.clone()
        } else {
            package.to_string()
        };
        let uid = self.uid_for_package(&package);
        self.pending_kills.push(PendingProcessKill {
            package,
            uid,
            reason: "kill background".to_string(),
            background_only: true,
            target_tag: None,
        });
    }

    pub fn request_tag_kill(&mut self, tag: u32, package: &str, reason: &str) {
        let package = if package.is_empty() {
            self.package.clone()
        } else {
            package.to_string()
        };
        let uid = self.uid_for_package(&package);
        self.pending_kills.push(PendingProcessKill {
            package,
            uid,
            reason: reason.to_string(),
            background_only: true,
            target_tag: Some(tag),
        });
    }

    /// Queue a stop of `package`'s process. Empty packages without a UID
    /// target nothing and are skipped.
    fn request_kill(&mut self, package: &str, reason: &str) {
        let package = if package.is_empty() {
            self.package.clone()
        } else {
            package.to_string()
        };
        let uid = self.uid_for_package(&package);
        if package.is_empty() && uid.is_none() {
            return;
        }
        self.pending_kills.push(PendingProcessKill {
            package,
            uid,
            reason: reason.to_string(),
            background_only: false,
            target_tag: None,
        });
    }

    /// Drain the queued process stops, in order.
    pub fn take_pending_kills(&mut self) -> Vec<PendingProcessKill> {
        std::mem::take(&mut self.pending_kills)
    }

    /// Queued process stops not yet drained by the launcher.
    #[must_use]
    pub fn pending_kills(&self) -> &[PendingProcessKill] {
        &self.pending_kills
    }

    /// `startDelegateShellPermissionIdentity`: record the shell identity the
    /// instrumented test process adopted. `permissions = None` adopts every
    /// permission declared by `com.android.shell`; `Some` adopts only the
    /// listed names.
    pub fn adopt_shell_identity(
        &mut self,
        uid: i32,
        package: String,
        permissions: Option<Vec<String>>,
    ) {
        self.shell_identity = Some(match permissions {
            None => ShellIdentity {
                uid,
                package,
                all: true,
                permissions: Vec::new(),
            },
            Some(permissions) => ShellIdentity {
                uid,
                package,
                all: false,
                permissions,
            },
        });
    }

    /// `stopDelegateShellPermissionIdentity`.
    pub fn drop_shell_identity(&mut self) {
        self.shell_identity = None;
    }

    /// `getDelegatedShellPermissions`: `None` means all shell permissions,
    /// `Some(list)` is the adopted subset (empty when none was adopted).
    #[must_use]
    pub fn adopted_shell_permissions(&self) -> Option<Vec<String>> {
        match &self.shell_identity {
            None => Some(Vec::new()),
            Some(identity) if identity.all => None,
            Some(identity) => Some(identity.permissions.clone()),
        }
    }

    /// True when `uid` holds the adopted shell identity and
    /// `com.android.shell` is granted `permission`.
    #[must_use]
    pub fn shell_identity_allows_uid(&self, uid: u32, permission: &str) -> bool {
        let Some(identity) = &self.shell_identity else {
            return false;
        };
        i32::try_from(uid).ok() == Some(identity.uid)
            && (identity.all || identity.permissions.iter().any(|name| name == permission))
            && crate::shell_permissions::is_shell_permission(permission)
    }

    /// True when `package` holds the adopted shell identity and
    /// `com.android.shell` is granted `permission`.
    #[must_use]
    pub fn shell_identity_allows_package(&self, package: &str, permission: &str) -> bool {
        let Some(identity) = &self.shell_identity else {
            return false;
        };
        !identity.package.is_empty()
            && identity.package == package
            && (identity.all || identity.permissions.iter().any(|name| name == permission))
            && crate::shell_permissions::is_shell_permission(permission)
    }

    /// `updatePermissionFlags` with `FLAG_PERMISSION_USER_SET` in the mask.
    pub fn set_user_set(&mut self, permission: &str, value: bool) {
        let entry = self.entries.entry(permission.to_string()).or_default();
        entry.user_set = value;
        self.mutations
            .push(format!("update_flags:{permission}:user_set={value}"));
        self.persist_state();
    }

    /// `updatePermissionFlags` with `FLAG_PERMISSION_USER_FIXED` in the mask.
    pub fn set_user_fixed(&mut self, permission: &str, value: bool) {
        let entry = self.entries.entry(permission.to_string()).or_default();
        entry.user_fixed = value;
        self.mutations
            .push(format!("update_flags:{permission}:user_fixed={value}"));
        self.persist_state();
    }

    /// Record that the framework asked for these permissions. `requested` is
    /// what makes `shouldShowRequestPermissionRationale` start answering `true`
    /// after the first denial.
    pub fn note_request(&mut self, permissions: &[String], request_code: i32, package: &str) {
        for permission in permissions {
            self.entries
                .entry(permission.clone())
                .or_default()
                .requested = true;
        }
        self.requests.push(PermissionRequest {
            permissions: permissions.to_vec(),
            request_code,
            package: package.to_string(),
        });
        self.persist_state();
    }

    /// Record a request that never reached a dialog: the permission controller
    /// system app does not exist yet, so the app's request was refused.
    pub fn refuse_request(&mut self, permissions: &[String], package: &str) {
        self.refused
            .push((permissions.to_vec(), package.to_string()));
        self.persist_state();
    }

    /// Record a request the dialog system app is answering (SYSUI1): the same
    /// `requested` flag the framework path sets, so
    /// `shouldShowRequestPermissionRationale` keeps answering the documented
    /// contract ("true only after the user denied it").
    pub fn record_request(&mut self, permissions: &[String], package: &str) {
        for permission in permissions {
            self.entries
                .entry(permission.clone())
                .or_default()
                .requested = true;
        }
        self.requests.push(PermissionRequest {
            permissions: permissions.to_vec(),
            request_code: -1,
            package: package.to_string(),
        });
        self.persist_state();
    }

    /// Apply the controller's dialog answer to the table (SYSUI1).
    ///
    /// `names` and `results` are the AOSP result extras
    /// (`EXTRA_REQUEST_PERMISSIONS_NAMES` / `EXTRA_REQUEST_PERMISSIONS_RESULTS`);
    /// `never_ask_again` is the Raydo system-app extra for "Don't ask again".
    /// Each permission takes the same path `IPermissionManager` takes:
    /// granted → `grant` (USER_SET), denied → `deny` (USER_SET, + USER_FIXED
    /// when the user chose "Don't allow & don't ask again" or the permission was
    /// already fixed, which a short-circuited request preserves).
    pub fn apply_dialog_result(
        &mut self,
        names: &[String],
        results: &[i32],
        never_ask_again: bool,
    ) {
        for (index, permission) in names.iter().enumerate() {
            match results.get(index).copied() {
                Some(PERMISSION_GRANTED) => self.grant(permission),
                Some(_) => {
                    let keep_fixed = !never_ask_again && self.never_ask_again(permission);
                    self.deny(permission, never_ask_again || keep_fixed)
                }
                None => continue,
            }
        }
    }

    /// Publish the installed `(uid, package, grants)` table (called by the PMS
    /// whenever the installed set changes).
    pub fn set_uid_grants(&mut self, grants: Vec<(i32, String, Vec<String>)>) {
        self.uid_grants = grants;
    }

    /// Publish the verified active microG package table (cleared on detach).
    pub fn set_microg_verified(&mut self, packages: Vec<(i32, String, Vec<String>)>) {
        self.microg_verified = packages;
    }

    /// Publish privileged system package grants from PMS.
    pub fn set_privileged_uid_grants(&mut self, grants: Vec<(i32, String, Vec<String>)>) {
        self.privileged_uid_grants = grants;
    }

    /// Publish the manifest facts of the scoped storage rules.
    pub fn set_storage_targets(&mut self, targets: Vec<(String, i32, bool)>) {
        self.storage_targets = targets;
    }

    /// `targetSdkVersion` and `requestLegacyExternalStorage` of a package.
    #[must_use]
    pub fn storage_target(&self, package: &str) -> (i32, bool) {
        self.storage_targets
            .iter()
            .find(|(name, _, _)| name == package)
            .map_or((34, false), |(_, target, legacy)| (*target, *legacy))
    }

    /// Whether `package` holds `OP_MANAGE_EXTERNAL_STORAGE`. The op belongs to
    /// one package: a grant to the launched app says nothing about another app.
    #[must_use]
    pub fn all_files_access(&self, package: &str) -> bool {
        if package == self.package {
            self.entry(MANAGE_EXTERNAL_STORAGE)
                .is_some_and(|entry| entry.granted)
        } else {
            self.all_files.contains(package)
        }
    }

    /// Set `OP_MANAGE_EXTERNAL_STORAGE` of `package`.
    pub fn set_all_files_access(&mut self, package: &str, allowed: bool) {
        if package == self.package {
            if allowed {
                self.grant(MANAGE_EXTERNAL_STORAGE);
            } else {
                let entry = self
                    .entries
                    .entry(MANAGE_EXTERNAL_STORAGE.to_string())
                    .or_default();
                entry.granted = false;
                entry.user_set = true;
                entry.user_fixed = false;
                entry.requested = true;
                self.mutations
                    .push(format!("deny:{MANAGE_EXTERNAL_STORAGE}"));
            }
        } else if allowed {
            self.all_files.insert(package.to_string());
        } else {
            self.all_files.remove(package);
        }
        if !allowed {
            // `StorageManagerService.onAppOpsChanged`:
            // `OP_MANAGE_EXTERNAL_STORAGE` kills whenever the mode is not
            // `MODE_ALLOWED`; granting never kills.
            self.request_kill(package, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
        }
        self.persist_state();
    }

    /// Clear `OP_MANAGE_EXTERNAL_STORAGE` for every package.
    pub fn clear_all_files_access(&mut self) {
        let mut revoked = Vec::new();
        if let Some(entry) = self.entries.get_mut(MANAGE_EXTERNAL_STORAGE) {
            if entry.granted {
                entry.granted = false;
                entry.user_set = true;
                entry.user_fixed = false;
                entry.requested = true;
                revoked.push(self.package.clone());
            }
        }
        for package in std::mem::take(&mut self.all_files) {
            revoked.push(package);
        }
        for package in revoked {
            self.request_kill(&package, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
        }
        self.persist_state();
    }

    /// Every package the published UID table assigns to `uid`.
    #[must_use]
    pub fn packages_for_uid(&self, uid: u32) -> Vec<String> {
        let Ok(uid) = i32::try_from(uid) else {
            return Vec::new();
        };
        let mut packages: Vec<String> = self
            .uid_grants
            .iter()
            .filter(|(owner, _, _)| *owner == uid)
            .map(|(_, package, _)| package.clone())
            .collect();
        packages.sort();
        packages.dedup();
        packages
    }

    /// Resolve the single package that owns `uid` in the published UID table.
    #[must_use]
    pub fn package_for_uid(&self, uid: u32) -> Option<String> {
        let owner = i32::try_from(uid).ok()?;
        let mut packages = self
            .uid_grants
            .iter()
            .filter(|(entry_uid, _, _)| *entry_uid == owner)
            .map(|(_, package, _)| package);
        let first = packages.next()?.clone();
        if packages.any(|package| package != &first) {
            return None;
        }
        Some(first)
    }

    /// Resolve the single UID that owns `package` in the published UID table.
    #[must_use]
    pub fn uid_for_package(&self, package: &str) -> Option<u32> {
        let mut uids = self
            .uid_grants
            .iter()
            .filter(|(_, name, _)| name == package)
            .map(|(uid, _, _)| *uid);
        let first = uids.next()?;
        if uids.any(|uid| uid != first) {
            return None;
        }
        u32::try_from(first).ok()
    }

    /// `IPermissionManager.checkUidPermission(int uid, String permission, int
    /// deviceId)`: the grant **for a uid**, which is the question
    /// `Context.checkCallingPermission`/`Context.checkPermission` ask through
    /// `ActivityManager.checkComponentPermission`.
    ///
    /// AOSP answers from the per-uid permission state
    /// (`PermissionManagerService.checkUidPermission`): system/root are granted
    /// everything, an isolated app gets nothing, and every other uid is granted
    /// when one of its packages holds the permission. The runtime table
    /// describes exactly one package, so it applies to that package; a second
    /// package answers from its own install-time grants. A uid no package owns
    /// gets the historical single-package answer when the table describes no
    /// package at all (a bare host), otherwise `DENIED` — never a fabricated
    /// grant.
    #[must_use]
    pub fn check_uid_permission(&self, uid: u32, permission: &str) -> i32 {
        const AID_SYSTEM: u32 = SYSTEM_UID;
        const AID_ROOT: u32 = 0;
        // `UserHandle.getAppId`: the app id is the uid modulo the per-user
        // range (`PER_USER_RANGE` = 100000).
        let app_id = uid % 100_000;
        if app_id == AID_ROOT || app_id == AID_SYSTEM {
            return PERMISSION_GRANTED;
        }
        if is_isolated_uid(uid) {
            return PERMISSION_DENIED;
        }
        if self.shell_identity_allows_uid(uid, permission) {
            return PERMISSION_GRANTED;
        }
        if self.privileged_uid_grants.iter().any(|(owner, _, grants)| {
            *owner == uid as i32 && grants.iter().any(|p| p == permission)
        }) {
            return PERMISSION_GRANTED;
        }
        if permission == crate::modules::gms::SEND_PERMISSION {
            let synthetic_grant = self.uid_grants.iter().any(|(owner, package, grants)| {
                *owner == uid as i32
                    && package == crate::modules::gms::SYNTHETIC_PACKAGE
                    && grants.iter().any(|name| name == permission)
            });
            return if synthetic_grant {
                PERMISSION_GRANTED
            } else {
                PERMISSION_DENIED
            };
        }
        if permission == crate::modules::gms::MICROG_BROKER_APPOPS_PERMISSION {
            let verified = self.microg_verified.iter().any(|(verified_uid, package, allowed)| {
                *verified_uid == uid as i32
                    && crate::modules::gms::is_microg_verified_permission(package, permission)
                    && allowed.iter().any(|name| name == permission)
                    && self.uid_grants.iter().any(|(owner, name, grants)| {
                        *owner == uid as i32
                            && name == package
                            && grants.iter().any(|name| name == permission)
                    })
            });
            return if verified {
                PERMISSION_GRANTED
            } else {
                PERMISSION_DENIED
            };
        }
        let owned: Vec<&(i32, String, Vec<String>)> = self
            .uid_grants
            .iter()
            .filter(|(owner, _, _)| *owner == uid as i32)
            .collect();
        if owned.is_empty() {
            if self.uid_grants.is_empty() && !self.package.is_empty() {
                // The PMS never published a uid table (a host built without a
                // package manager): the one package's table is all there is.
                return self.check(permission);
            }
            return PERMISSION_DENIED;
        }
        for (owner, package, grants) in owned {
            if package == &self.package && self.check(permission) == PERMISSION_GRANTED {
                return PERMISSION_GRANTED;
            }
            let explicit_denial = package == &self.package
                && self
                    .entries
                    .get(permission)
                    .is_some_and(|entry| !entry.granted);
            let verified_microg_grant = crate::modules::gms::is_microg_verified_permission(
                package,
                permission,
            ) && !explicit_denial
                && grants.iter().any(|p| p == permission)
                && self
                    .microg_verified
                    .iter()
                    .any(|(uid, name, allowed)| {
                        uid == owner
                            && name == package
                            && allowed.iter().any(|p| p == permission)
                    });
            if verified_microg_grant {
                return PERMISSION_GRANTED;
            }
            if package != &self.package
                && self
                    .other_runtime
                    .get(&(package.clone(), permission.to_string()))
                    .copied()
                    .unwrap_or(false)
            {
                return PERMISSION_GRANTED;
            }
            if package != &self.package
                && grants.iter().any(|p| p == permission)
                && (!crate::pms::is_application_uid(app_id)
                    || Self::is_install_time_grantable(permission))
            {
                return PERMISSION_GRANTED;
            }
        }
        PERMISSION_DENIED
    }

    /// `ActivityManager.checkComponentPermission`: root/system pass, isolated
    /// uids get nothing, the owning app always passes, a private component
    /// denies other callers, and an optional required permission is checked
    /// against the uid's grants.
    #[must_use]
    pub fn check_component_permission(
        &self,
        permission: Option<&str>,
        uid: u32,
        owning_uid: Option<u32>,
        exported: bool,
    ) -> i32 {
        let app = app_id(uid);
        if app == 0 || app == SYSTEM_UID {
            return PERMISSION_GRANTED;
        }
        if is_isolated_uid(uid) {
            return PERMISSION_DENIED;
        }
        if let Some(owner) = owning_uid {
            if app == app_id(owner) {
                return PERMISSION_GRANTED;
            }
        }
        if !exported {
            return PERMISSION_DENIED;
        }
        match permission.filter(|name| !name.is_empty()) {
            None => PERMISSION_GRANTED,
            Some(permission) => self.check_uid_permission(uid, permission),
        }
    }

    /// `checkPermission`: the runtime table wins over the manifest.
    #[must_use]
    pub fn check(&self, permission: &str) -> i32 {
        if let Some(entry) = self.entries.get(permission) {
            return if entry.granted {
                PERMISSION_GRANTED
            } else {
                PERMISSION_DENIED
            };
        }
        // A **dangerous** permission is never granted at install, whatever the
        // manifest declares: `install_time` is the package's `<uses-permission>`
        // list (a request), not a grant. Stock
        // `PermissionManagerService.checkUidPermission` answers `DENIED` for a
        // dangerous permission with no per-uid state, and only a grant (the
        // dialog, a pre-grant config) flips it — which is the entry branch
        // above. `permission_catalog::PERMISSIONS` is exactly the dangerous set
        // (`protectionLevel` 0x1) the image's core manifest declares.
        if !self.can_install_time_grant(permission) {
            return PERMISSION_DENIED;
        }
        if self.is_declared(permission) {
            PERMISSION_GRANTED
        } else {
            PERMISSION_DENIED
        }
    }

    /// `shouldShowRequestPermissionRationale`.
    ///
    /// `true` only for: asked before, denied by the user, not "don't ask again",
    /// still not granted. Everything else is `false` — including a permission
    /// that is already granted (the documented contract).
    #[must_use]
    pub fn should_show_rationale(&self, permission: &str) -> bool {
        self.entries.get(permission).is_some_and(|entry| {
            entry.requested && entry.user_set && !entry.user_fixed && !entry.granted
        })
    }

    /// `getPermissionFlags`.
    #[must_use]
    pub fn flags(&self, permission: &str) -> i32 {
        let install_time_granted =
            self.is_declared(permission) && self.can_install_time_grant(permission);
        match self.entries.get(permission) {
            Some(entry) => entry.flags(install_time_granted),
            None => {
                if install_time_granted {
                    FLAG_PERMISSION_GRANTED_BY_DEFAULT
                } else {
                    0
                }
            }
        }
    }

    /// True when every permission in `permissions` is granted. Used by the
    /// request path: `GrantPermissionsActivity` grants immediately and returns
    /// when nothing is left to ask (`allRequestedPermissionsGranted`).
    #[must_use]
    pub fn all_granted(&self, permissions: &[String]) -> bool {
        permissions
            .iter()
            .all(|permission| self.check(permission) == PERMISSION_GRANTED)
    }

    /// The honest `state` control op.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut permissions: Vec<Value> = self
            .entries
            .iter()
            .map(|(name, entry)| {
                json!({
                    "permission": name,
                    "state": if entry.granted { "granted" } else { "denied" },
                    "granted": entry.granted,
                    "user_set": entry.user_set,
                    "never_ask_again": entry.user_fixed,
                    "requested": entry.requested,
                    "rationale": self.should_show_rationale(name),
                    "flags": self.flags(name),
                    "declared": self.is_declared(name),
                })
            })
            .collect();
        // Manifest permissions that were never touched are part of the state
        // too: an agent asking "what does this app have?" must see them.
        for declared in &self.install_time {
            if self.entries.contains_key(declared) || !self.can_install_time_grant(declared) {
                continue;
            }
            permissions.push(json!({
                "permission": declared,
                "state": "install-time",
                "granted": true,
                "user_set": false,
                "never_ask_again": false,
                "requested": false,
                "rationale": false,
                "flags": FLAG_PERMISSION_GRANTED_BY_DEFAULT,
                "declared": true,
            }));
        }
        json!({
            "package": self.package,
            "permissions": permissions,
            "requests": self.requests.iter().map(|request| json!({
                "permissions": request.permissions,
                "request_code": request.request_code,
                "package": request.package,
            })).collect::<Vec<_>>(),
            "refused_requests": self.refused.iter().map(|(permissions, package)| json!({
                "permissions": permissions,
                "package": package,
                "reason": "PERMISSION_UI_UNAVAILABLE",
            })).collect::<Vec<_>>(),
            "mutations": self.mutations,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> PermissionStore {
        PermissionStore::for_package(
            "com.raydo.probe",
            &["android.permission.INTERNET".to_string()],
        )
    }

    #[test]
    fn a_manifest_permission_is_install_time_granted_and_a_runtime_one_is_not() {
        let store = store();
        assert_eq!(
            store.check("android.permission.INTERNET"),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check("android.permission.POST_NOTIFICATIONS"),
            PERMISSION_DENIED
        );
    }

    /// A *declared* dangerous permission is still denied until someone grants
    /// it: `install_time` is the manifest's request list, not a grant. This is
    /// the answer `sysui1-permission-allow` asserts ("state before:
    /// CAMERA=-1") and the one `PermissionManagerService` gives.
    #[test]
    fn a_declared_dangerous_permission_is_not_an_install_time_grant() {
        let store = PermissionStore::for_package(
            "com.raydo.probe",
            &[
                "android.permission.CAMERA".to_string(),
                "android.permission.INTERNET".to_string(),
            ],
        );
        assert!(
            store.is_declared("android.permission.CAMERA"),
            "the manifest did declare it"
        );
        assert_eq!(
            store.check("android.permission.CAMERA"),
            PERMISSION_DENIED,
            "a dangerous permission is a request, never an install-time grant"
        );
        assert_eq!(
            store.check("android.permission.INTERNET"),
            PERMISSION_GRANTED,
            "a normal permission keeps its install-time grant"
        );
        // The grant path is the entry, and it still wins.
        let mut store = store;
        store.grant("android.permission.CAMERA");
        assert_eq!(
            store.check("android.permission.CAMERA"),
            PERMISSION_GRANTED
        );
    }

    #[test]
    fn grant_deny_never_ask_again_and_revoke_follow_the_documented_contract() {
        let mut store = store();
        let camera = "android.permission.CAMERA";
        assert_eq!(store.check(camera), PERMISSION_DENIED);
        assert!(
            !store.should_show_rationale(camera),
            "never asked: no rationale"
        );
        store.note_request(&[camera.to_string()], 7, "com.android.permissioncontroller");
        assert!(
            !store.should_show_rationale(camera),
            "asked, not answered: no rationale"
        );
        store.deny(camera, false);
        assert_eq!(store.check(camera), PERMISSION_DENIED);
        assert!(
            store.should_show_rationale(camera),
            "denied once: show rationale"
        );
        assert_eq!(store.flags(camera), FLAG_PERMISSION_USER_SET);
        store.deny(camera, true);
        assert!(
            !store.should_show_rationale(camera),
            "don't ask again: no rationale"
        );
        assert_eq!(
            store.flags(camera),
            FLAG_PERMISSION_USER_SET | FLAG_PERMISSION_USER_FIXED
        );
        store.grant(camera);
        assert_eq!(store.check(camera), PERMISSION_GRANTED);
        assert!(
            !store.should_show_rationale(camera),
            "granted: no rationale"
        );
        store.revoke(camera);
        assert_eq!(
            store.check(camera),
            PERMISSION_DENIED,
            "revoked runtime permission is not a manifest grant"
        );
    }

    #[test]
    fn all_granted_is_false_for_an_empty_request_list() {
        let store = store();
        assert!(store.all_granted(&["android.permission.INTERNET".to_string()]));
        assert!(!store.all_granted(&["android.permission.CAMERA".to_string()]));
    }

    #[test]
    fn a_declared_signature_permission_is_not_an_install_time_grant() {
        let store = PermissionStore::for_package(
            "com.raydo.probe",
            &[
                "android.permission.UPDATE_DEVICE_STATS".to_string(),
                "android.permission.INTERNET".to_string(),
            ],
        );
        assert!(store.is_declared("android.permission.UPDATE_DEVICE_STATS"));
        assert_eq!(
            store.check("android.permission.UPDATE_DEVICE_STATS"),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.flags("android.permission.UPDATE_DEVICE_STATS"),
            0
        );
        assert_eq!(
            store.check("android.permission.INTERNET"),
            PERMISSION_GRANTED
        );
    }

    #[test]
    fn own_declared_signature_permission_is_granted_while_custom_dangerous_is_denied() {
        let mut store = PermissionStore::for_package(
            "com.example",
            &[
                "com.example.PRIVATE".to_string(),
                "com.example.DANGEROUS".to_string(),
                "android.permission.UPDATE_DEVICE_STATS".to_string(),
            ],
        );
        store.set_declared_permissions(
            "com.example",
            &[
                raydo_apk::manifest::DeclaredPermission {
                    name: "com.example.PRIVATE".into(),
                    label: None,
                    description: None,
                    group: None,
                    protection_level: Some("signature".into()),
                    background_permission: None,
                },
                raydo_apk::manifest::DeclaredPermission {
                    name: "com.example.DANGEROUS".into(),
                    label: None,
                    description: None,
                    group: None,
                    protection_level: Some("dangerous".into()),
                    background_permission: None,
                },
            ],
        );
        assert_eq!(store.check("com.example.PRIVATE"), PERMISSION_GRANTED);
        assert_eq!(store.check("com.example.DANGEROUS"), PERMISSION_DENIED);
        assert_eq!(
            store.check("android.permission.UPDATE_DEVICE_STATS"),
            PERMISSION_DENIED
        );

        assert_eq!(protection_bits("1"), 0x1);
        assert_eq!(protection_bits("0x1"), 0x1);
        assert_eq!(protection_bits("0x12"), 0x12);
        let numeric_declared = [
            raydo_apk::manifest::DeclaredPermission {
                name: "com.example.NUM_DANGEROUS_DEC".into(),
                label: None,
                description: None,
                group: None,
                protection_level: Some("1".into()),
                background_permission: None,
            },
            raydo_apk::manifest::DeclaredPermission {
                name: "com.example.NUM_DANGEROUS_HEX".into(),
                label: None,
                description: None,
                group: None,
                protection_level: Some("0x1".into()),
                background_permission: None,
            },
            raydo_apk::manifest::DeclaredPermission {
                name: "com.example.NUM_SIG_HEX".into(),
                label: None,
                description: None,
                group: None,
                protection_level: Some("0x2".into()),
                background_permission: None,
            },
            raydo_apk::manifest::DeclaredPermission {
                name: "com.example.NUM_SIG_PRIV_HEX".into(),
                label: None,
                description: None,
                group: None,
                protection_level: Some("0x12".into()),
                background_permission: None,
            },
        ];
        assert!(!PermissionStore::is_install_time_grantable_with_declared(
            "com.example.NUM_DANGEROUS_DEC",
            &numeric_declared
        ));
        assert!(!PermissionStore::is_install_time_grantable_with_declared(
            "com.example.NUM_DANGEROUS_HEX",
            &numeric_declared
        ));
        assert!(PermissionStore::is_install_time_grantable_with_declared(
            "com.example.NUM_SIG_HEX",
            &numeric_declared
        ));
        assert!(PermissionStore::is_install_time_grantable_with_declared(
            "com.example.NUM_SIG_PRIV_HEX",
            &numeric_declared
        ));

        let mut uid_store = PermissionStore::for_package("com.example", &[]);
        uid_store.set_uid_grants(vec![
            (
                1001,
                "com.android.phone".into(),
                vec!["android.permission.UPDATE_DEVICE_STATS".into()],
            ),
            (
                10_042,
                "com.thirdparty.app".into(),
                vec!["android.permission.UPDATE_DEVICE_STATS".into()],
            ),
            (
                99_001,
                "com.isolated.proc".into(),
                vec!["android.permission.UPDATE_DEVICE_STATS".into()],
            ),
        ]);
        assert_eq!(
            uid_store.check_uid_permission(1001, "android.permission.UPDATE_DEVICE_STATS"),
            PERMISSION_GRANTED
        );
        assert_eq!(
            uid_store.check_uid_permission(10_042, "android.permission.UPDATE_DEVICE_STATS"),
            PERMISSION_DENIED
        );
        assert_eq!(
            uid_store.check_uid_permission(99_001, "android.permission.UPDATE_DEVICE_STATS"),
            PERMISSION_DENIED
        );
    }

    #[test]
    fn component_permission_follows_aosp_uid_owner_export_and_grant_rules() {
        const PERM: &str = "com.raydo.permission.RECEIVE";
        let mut store = PermissionStore::for_package("com.raydo.primary", &[]);
        store.set_uid_grants(vec![
            (0, "root".into(), vec![]),
            (1000, "system".into(), vec![]),
            (10_200, "com.raydo.receiver".into(), vec![]),
            (10_300, "com.raydo.granted".into(), vec![PERM.into()]),
            (10_301, "com.raydo.denied".into(), vec![]),
            (10_400, "com.raydo.shared.one".into(), vec![PERM.into()]),
            (10_400, "com.raydo.shared.two".into(), vec![]),
            (90_001, "com.raydo.isolated".into(), vec![PERM.into()]),
            (99_001, "com.raydo.zygote".into(), vec![PERM.into()]),
        ]);

        for uid in [0, 100_000, 1000, 1_001_000] {
            assert_eq!(
                store.check_component_permission(Some("missing"), uid, Some(10_200), false),
                PERMISSION_GRANTED,
                "root/system app id {uid} passes"
            );
        }
        for uid in [90_001, 99_001, 100_000 + 90_001, 100_000 + 99_001] {
            assert_eq!(
                store.check_component_permission(Some(PERM), uid, Some(uid), true),
                PERMISSION_DENIED,
                "isolated/app-zygote uid {uid} is denied even as owner"
            );
        }
        assert_eq!(
            store.check_component_permission(Some("missing"), 10_200, Some(10_200), false),
            PERMISSION_GRANTED,
            "owning app id passes private and unpermissioned checks"
        );
        assert_eq!(
            store.check_component_permission(None, 110_200, Some(10_200), false),
            PERMISSION_GRANTED,
            "same app id in another user passes"
        );
        for permission in [None, Some(""), Some(PERM), Some("missing")] {
            assert_eq!(
                store.check_component_permission(permission, 10_300, Some(10_200), false),
                PERMISSION_DENIED,
                "private receiver denies a different app id"
            );
        }
        assert_eq!(
            store.check_component_permission(None, 10_301, Some(10_200), true),
            PERMISSION_GRANTED,
            "exported receiver without permission is open"
        );
        assert_eq!(
            store.check_component_permission(Some(""), 10_301, Some(10_200), true),
            PERMISSION_GRANTED,
            "empty permission is treated as absent"
        );
        assert_eq!(
            store.check_component_permission(Some(PERM), 10_300, Some(10_200), true),
            PERMISSION_GRANTED,
            "exported receiver accepts a holder of its permission"
        );
        assert_eq!(
            store.check_component_permission(Some(PERM), 10_301, Some(10_200), true),
            PERMISSION_DENIED,
            "exported receiver denies a sender without the permission"
        );
        assert_eq!(
            store.check_component_permission(Some(PERM), 10_400, Some(10_200), true),
            PERMISSION_GRANTED,
            "any package grant on a shared uid satisfies the check"
        );
        assert_eq!(
            store.check_component_permission(Some("missing"), 10_400, Some(10_200), true),
            PERMISSION_DENIED,
            "a shared uid does not inherit another permission"
        );
        assert_eq!(
            store.check_component_permission(Some(PERM), 10_500, Some(10_200), true),
            PERMISSION_DENIED,
            "unknown uid without a grant is denied"
        );
    }

    #[test]
    fn revoking_a_granted_permission_queues_a_process_kill_and_granting_does_not() {
        let mut store = store();
        let camera = "android.permission.CAMERA";
        store.grant(camera);
        assert!(
            store.pending_kills().is_empty(),
            "granting runtime permission never kills the app"
        );
        assert_eq!(
            store.check(camera),
            PERMISSION_GRANTED,
            "the test granted a real permission"
        );
        store.revoke(camera);
        let kills = store.take_pending_kills();
        assert_eq!(kills.len(), 1, "revoke queues one process stop");
        assert_eq!(kills[0].package, "com.raydo.probe");
        assert_eq!(kills[0].reason, KILL_REASON_PERMISSIONS_REVOKED);
        assert!(store.take_pending_kills().is_empty(), "drained once");

        // Revoking an already-denied permission changes nothing and kills nothing.
        store.revoke(camera);
        assert!(store.pending_kills().is_empty());
        // Denying the previously granted permission is also a revocation.
        store.grant(camera);
        let _ = store.take_pending_kills();
        store.deny(camera, false);
        assert_eq!(store.pending_kills().len(), 1);
    }

    #[test]
    fn revoking_all_files_access_queues_a_kill_with_the_storage_reason() {
        let mut store = store();
        let package = "com.raydo.probe";
        store.set_all_files_access(package, true);
        assert!(store.all_files_access(package));
        assert!(store.pending_kills().is_empty(), "granting all files does not kill");
        store.set_all_files_access(package, false);
        assert!(!store.all_files_access(package));
        let kills = store.take_pending_kills();
        assert_eq!(kills.len(), 1, "revoking all files queues one stop");
        assert_eq!(kills[0].package, package);
        assert_eq!(kills[0].reason, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
        store.set_all_files_access(package, true);
        store.revoke(MANAGE_EXTERNAL_STORAGE);
        let kills = store.take_pending_kills();
        assert_eq!(kills.len(), 1, "the control op revokes the same app op");
        assert_eq!(kills[0].reason, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
        // A secondary package's op-92 revoke names that package, too.
        store.set_all_files_access("com.raydo.second", true);
        store.set_all_files_access("com.raydo.second", false);
        let kills = store.take_pending_kills();
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].package, "com.raydo.second");
        assert_eq!(kills[0].reason, KILL_REASON_MANAGE_EXTERNAL_STORAGE);
    }

    #[test]
    fn permission_and_app_op_state_survives_a_task_relaunch_and_pm_clear_resets_runtime_only() {
        let dir = std::env::temp_dir().join(format!(
            "raydo-permission-state-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(STATE_FILE_NAME);

        let mut first = store();
        first.attach_state_file(path.clone()).unwrap();
        first.grant("android.permission.CAMERA");
        first.deny("android.permission.READ_MEDIA_IMAGES", true);
        first.set_all_files_access(MANAGE_EXTERNAL_STORAGE, true);
        first.set_all_files_access("com.raydo.second", true);

        // A task reset relaunches raydo-art and loads the same file.
        let mut task_reset = store();
        task_reset.attach_state_file(path.clone()).unwrap();
        assert_eq!(
            task_reset.check("android.permission.CAMERA"),
            PERMISSION_GRANTED
        );
        assert_eq!(
            task_reset.check("android.permission.READ_MEDIA_IMAGES"),
            PERMISSION_DENIED
        );
        assert!(task_reset.never_ask_again("android.permission.READ_MEDIA_IMAGES"));
        assert!(task_reset.all_files_access(MANAGE_EXTERNAL_STORAGE));
        assert!(task_reset.all_files_access("com.raydo.second"));

        // Stock `pm clear` resets runtime permissions but not AppOps modes.
        let cleared =
            reset_runtime_permissions_state(&fs::read(&path).unwrap()).unwrap();
        fs::write(&path, cleared).unwrap();
        let mut data_reset = store();
        data_reset.attach_state_file(path.clone()).unwrap();
        assert_eq!(
            data_reset.check("android.permission.CAMERA"),
            PERMISSION_DENIED
        );
        assert_eq!(
            data_reset.check("android.permission.READ_MEDIA_IMAGES"),
            PERMISSION_DENIED
        );
        assert!(!data_reset.never_ask_again("android.permission.READ_MEDIA_IMAGES"));
        assert!(data_reset.all_files_access(MANAGE_EXTERNAL_STORAGE));
        assert!(data_reset.all_files_access("com.raydo.second"));

        let _ = fs::remove_dir_all(&dir);
    }
}

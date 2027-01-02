//! Android's built-in shared library table and `<uses-library>` resolution.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use raydo_apk::manifest::{Manifest, UsesLibrary};

pub const INSTALL_FAILED_MISSING_SHARED_LIBRARY: &str = "INSTALL_FAILED_MISSING_SHARED_LIBRARY";
pub const SHARED_LIBRARY_SYSROOT_ENV: &str = "RAYDO_SHARED_LIBRARY_SYSROOT";

const DEVICE_SDK: u32 = 34;
const LIB_TYPE_BUILTIN: i32 = 0;
const VERSION_UNDEFINED: i64 = -1;

/// `android.content.pm.VersionedPackage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedPackage {
    pub package_name: String,
    pub version_code: i64,
}

/// `android.content.pm.SharedLibraryInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedLibraryInfo {
    pub path: Option<String>,
    pub package_name: Option<String>,
    pub code_paths: Option<Vec<String>>,
    pub name: String,
    pub version: i64,
    pub library_type: i32,
    pub declaring_package: Option<VersionedPackage>,
    pub dependent_packages: Option<Vec<VersionedPackage>>,
    pub dependencies: Option<Vec<SharedLibraryInfo>>,
    pub is_native: bool,
}

impl SharedLibraryInfo {
    /// Parcel the value in the API-34 `SharedLibraryInfo.writeToParcel` order.
    #[must_use]
    pub fn to_parcelable(&self) -> crate::value::Parcelable {
        use crate::value::{DynamicValue, Parcelable, Value};
        let versioned = |vp: &VersionedPackage| {
            Parcelable::ordered(
                "android.content.pm.VersionedPackage",
                vec![
                    Value::Str8(Some(vp.package_name.clone())),
                    Value::Long(vp.version_code),
                ],
            )
        };
        let declaring = match &self.declaring_package {
            Some(vp) => Value::Parcelable(versioned(vp)),
            None => Value::Parcelable(Parcelable::Null),
        };
        let dependents = match &self.dependent_packages {
            Some(list) => Value::List(Some(
                list.iter()
                    .map(|vp| Value::Dynamic(DynamicValue::Parcelable(versioned(vp))))
                    .collect(),
            )),
            None => Value::List(None),
        };
        let dependencies = match &self.dependencies {
            Some(list) => Value::List(Some(
                list.iter()
                    .map(|info| Value::Parcelable(info.to_parcelable()))
                    .collect(),
            )),
            None => Value::List(None),
        };
        Parcelable::ordered(
            "android.content.pm.SharedLibraryInfo",
            vec![
                Value::Str8(self.path.clone()),
                Value::Str8(self.package_name.clone()),
                match &self.code_paths {
                    Some(paths) => Value::Cond {
                        present: true,
                        values: vec![Value::StringArray(Some(
                            paths.iter().cloned().map(Some).collect(),
                        ))],
                    },
                    None => Value::Cond {
                        present: false,
                        values: Vec::new(),
                    },
                },
                Value::Str8(Some(self.name.clone())),
                Value::Long(self.version),
                Value::Int(self.library_type),
                declaring,
                dependents,
                dependencies,
                Value::Bool(self.is_native),
            ],
        )
    }
}

/// A built-in library entry from the sysroot's permission XML files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub info: SharedLibraryInfo,
    pub on_bootclasspath_since: Option<String>,
    pub on_bootclasspath_before: Option<String>,
    pub can_be_safely_ignored: bool,
    pub dependency_names: Vec<String>,
}

/// Built-in shared libraries (Java and native), in SystemConfig insertion order.
#[derive(Debug, Clone)]
pub struct SystemLibraries {
    entries: Vec<LibraryEntry>,
}

impl Default for SystemLibraries {
    fn default() -> Self {
        let mut libraries = Self {
            entries: Vec::new(),
        };
        libraries.put(LibraryEntry {
            info: SharedLibraryInfo {
                path: None,
                package_name: None,
                code_paths: None,
                name: "android.ext.shared".to_string(),
                version: VERSION_UNDEFINED,
                library_type: LIB_TYPE_BUILTIN,
                declaring_package: Some(VersionedPackage {
                    package_name: "com.google.android.ext.services".to_string(),
                    version_code: 1,
                }),
                dependent_packages: None,
                dependencies: None,
                is_native: false,
            },
            on_bootclasspath_since: None,
            on_bootclasspath_before: None,
            can_be_safely_ignored: false,
            dependency_names: Vec::new(),
        });
        libraries
    }
}

impl SystemLibraries {
    /// Read the built-in table from a sysroot directory.
    #[must_use]
    pub fn from_sysroot(sysroot: &Path) -> Self {
        let mut libraries = Self::default();
        for rel in [
            "system/etc/sysconfig",
            "system/etc/permissions",
            "vendor/etc/sysconfig",
            "vendor/etc/permissions",
            "product/etc/sysconfig",
            "product/etc/permissions",
            "system_ext/etc/sysconfig",
            "system_ext/etc/permissions",
        ] {
            read_permissions_dir(sysroot, &sysroot.join(rel), &mut libraries);
        }
        let apex = sysroot.join("system/apex");
        if let Ok(dir) = std::fs::read_dir(&apex) {
            let mut modules: Vec<PathBuf> = dir
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            modules.sort();
            for module in modules {
                read_permissions_dir(sysroot, &module.join("etc/permissions"), &mut libraries);
            }
        }
        read_public_libraries(sysroot, &mut libraries);
        libraries
    }

    /// Read the built-in table from the session sysroot, if one is available.
    #[must_use]
    pub fn current() -> Self {
        let Some(root) = sysroot() else {
            return Self::default();
        };
        let key = std::fs::canonicalize(&root).unwrap_or(root);
        static CACHE: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<PathBuf, SystemLibraries>>,
        > = std::sync::OnceLock::new();
        let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = guard.get(&key) {
            return cached.clone();
        }
        let loaded = Self::from_sysroot(&key);
        guard.insert(key, loaded.clone());
        loaded
    }

    /// Read the built-in table from an explicit or session sysroot.
    #[must_use]
    pub fn load(sysroot: Option<&Path>) -> Self {
        match sysroot {
            Some(root) => Self::from_sysroot(root),
            None => Self::current(),
        }
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&LibraryEntry> {
        self.entries.iter().find(|entry| entry.info.name == name)
    }

    #[must_use]
    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    #[must_use]
    pub fn system_shared_library_names(&self) -> Vec<String> {
        self.entries.iter().map(|entry| entry.info.name.clone()).collect()
    }

    fn put(&mut self, entry: LibraryEntry) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|existing| existing.info.name == entry.info.name)
        {
            *existing = entry;
        } else {
            self.entries.push(entry);
        }
    }
}

/// The resolved libraries of one package.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedSharedLibraries {
    pub files: Vec<String>,
    pub infos: Vec<SharedLibraryInfo>,
}

/// A missing required library, reported as Android's install failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingSharedLibrary {
    pub message: String,
}

impl fmt::Display for MissingSharedLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{INSTALL_FAILED_MISSING_SHARED_LIBRARY}: {}", self.message)
    }
}

impl std::error::Error for MissingSharedLibrary {}

/// Resolve the sysroot the same way the ART launcher does.
#[must_use]
pub fn sysroot() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os(SHARED_LIBRARY_SYSROOT_ENV) {
        if !root.is_empty() {
            let root = PathBuf::from(root);
            if root.is_dir() {
                return Some(root);
            }
        }
    }
    if let Some(root) = std::env::var_os("RAYDO_ART_SYSROOT") {
        if !root.is_empty() {
            let root = PathBuf::from(root);
            if root.is_dir() {
                return Some(root);
            }
        }
    }
    for rel in [
        ".cache/art/sysroot",
        ".cache/art-exp/sysroot",
        ".cache/art-v0110/sysroot",
    ] {
        if let Some(candidate) = crate::workspace_path(rel) {
            if candidate.join("system/etc/permissions").is_dir()
                || candidate.join("system/apex").is_dir()
            {
                return Some(candidate);
            }
        }
    }
    let root = PathBuf::from("/");
    (root.join("system/etc/permissions").is_dir()
        || root.join("system/apex").is_dir())
    .then_some(root)
}

/// Resolve the package's declared libraries against the sysroot's built-in table.
pub fn resolve_for_manifest(
    manifest: &Manifest,
    is_system_app: bool,
) -> Result<ResolvedSharedLibraries, MissingSharedLibrary> {
    let target_sdk = manifest.target_sdk.or(manifest.min_sdk).unwrap_or(0);
    if manifest.uses_libraries.is_empty()
        && manifest.uses_native_libraries.is_empty()
        && target_sdk >= 30
    {
        let Some(root) = sysroot() else {
            return Ok(ResolvedSharedLibraries::default());
        };
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        if !on_bootclasspath_before_rules(&root) {
            return Ok(ResolvedSharedLibraries::default());
        }
    }
    let libraries = SystemLibraries::current();
    resolve(manifest, &libraries, is_system_app)
}

fn on_bootclasspath_before_rules(sysroot: &Path) -> bool {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = guard.get(sysroot) {
        return *found;
    }
    let found = scan_on_bootclasspath_before_rules(sysroot);
    guard.insert(sysroot.to_path_buf(), found);
    found
}

fn scan_on_bootclasspath_before_rules(sysroot: &Path) -> bool {
    let mut dirs: Vec<PathBuf> = [
        "system/etc/sysconfig",
        "system/etc/permissions",
        "vendor/etc/sysconfig",
        "vendor/etc/permissions",
        "product/etc/sysconfig",
        "product/etc/permissions",
        "system_ext/etc/sysconfig",
        "system_ext/etc/permissions",
    ]
    .iter()
    .map(|rel| sysroot.join(rel))
    .collect();
    if let Ok(dir) = std::fs::read_dir(sysroot.join("system/apex")) {
        for entry in dir.filter_map(|entry| entry.ok().map(|entry| entry.path())) {
            if entry.is_dir() {
                dirs.push(entry.join("etc/permissions"));
            }
        }
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|entry| entry.ok().map(|entry| entry.path())) {
            if !entry.is_file() || entry.extension().is_none_or(|ext| ext != "xml") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&entry) else {
                continue;
            };
            if text.contains("on-bootclasspath-before") {
                return true;
            }
        }
    }
    false
}

/// Resolve the package's declared libraries against `libraries`.
pub fn resolve(
    manifest: &Manifest,
    libraries: &SystemLibraries,
    is_system_app: bool,
) -> Result<ResolvedSharedLibraries, MissingSharedLibrary> {
    let target_sdk = manifest
        .target_sdk
        .or(manifest.min_sdk)
        .unwrap_or(0);
    let mut uses_libraries = manifest.uses_libraries.clone();
    let mut uses_native_libraries = manifest.uses_native_libraries.clone();
    normalize(&mut uses_libraries);
    normalize(&mut uses_native_libraries);
    apply_updaters(
        &mut uses_libraries,
        target_sdk,
        is_system_app,
        libraries,
    );
    let mut infos = Vec::new();
    collect_libraries(
        &manifest.package,
        &uses_libraries,
        "shared",
        libraries,
        &mut infos,
    )?;
    if target_sdk > 30 {
        collect_libraries(
            &manifest.package,
            &uses_native_libraries,
            "native shared",
            libraries,
            &mut infos,
        )?;
    }
    let mut files: Vec<String> = Vec::new();
    for info in &infos {
        if let Some(path) = &info.path {
            if !files.iter().any(|existing| existing == path) {
                files.push(path.clone());
            }
        }
    }
    Ok(ResolvedSharedLibraries { files, infos })
}

fn normalize(list: &mut [UsesLibrary]) {
    list.sort_by_key(|entry| !entry.required);
}

fn partition(list: &[UsesLibrary]) -> usize {
    list.iter().filter(|entry| entry.required).count()
}

fn present(list: &[UsesLibrary], name: &str) -> bool {
    list.iter().any(|entry| entry.name == name)
}

fn required_present(list: &[UsesLibrary], name: &str) -> bool {
    list.iter()
        .any(|entry| entry.required && entry.name == name)
}

fn optional_present(list: &[UsesLibrary], name: &str) -> bool {
    list.iter()
        .any(|entry| !entry.required && entry.name == name)
}

fn remove_library(list: &mut Vec<UsesLibrary>, name: &str) {
    list.retain(|entry| entry.name != name);
}

fn prefix_required(list: &mut Vec<UsesLibrary>, name: &str) {
    if !present(list, name) {
        list.insert(
            0,
            UsesLibrary {
                name: name.to_string(),
                required: true,
            },
        );
    }
}

fn prefix_implicit_dependency(list: &mut Vec<UsesLibrary>, existing: &str, implicit: &str) {
    if present(list, implicit) {
        return;
    }
    if required_present(list, existing) {
        list.insert(
            0,
            UsesLibrary {
                name: implicit.to_string(),
                required: true,
            },
        );
    } else if optional_present(list, existing) {
        let at = partition(list);
        list.insert(
            at,
            UsesLibrary {
                name: implicit.to_string(),
                required: false,
            },
        );
    }
}

fn apply_updaters(
    libraries_used: &mut Vec<UsesLibrary>,
    target_sdk: u32,
    is_system_app: bool,
    libraries: &SystemLibraries,
) {
    remove_library(libraries_used, "android.net.ipsec.ike");
    remove_library(libraries_used, "com.google.android.maps");
    if target_sdk < 28 {
        prefix_required(libraries_used, "org.apache.http.legacy");
    }
    if target_sdk <= 28 && is_system_app {
        prefix_required(libraries_used, "android.hidl.base-V1.0-java");
        prefix_required(libraries_used, "android.hidl.manager-V1.0-java");
    } else {
        remove_library(libraries_used, "android.hidl.base-V1.0-java");
        remove_library(libraries_used, "android.hidl.manager-V1.0-java");
    }
    prefix_implicit_dependency(libraries_used, "android.test.runner", "android.test.mock");
    if target_sdk <= 29 {
        prefix_required(libraries_used, "android.test.base");
    } else {
        prefix_implicit_dependency(libraries_used, "android.test.runner", "android.test.base");
    }
    for entry in libraries.entries() {
        if let Some(before) = &entry.on_bootclasspath_before {
            if target_sdk_at_most(target_sdk, before) && sdk_at_least(before) {
                prefix_required(libraries_used, &entry.info.name);
            }
        }
        if entry.can_be_safely_ignored {
            remove_library(libraries_used, &entry.info.name);
        }
    }
}

fn target_sdk_at_most(target_sdk: u32, version: &str) -> bool {
    if version.chars().next().is_some_and(char::is_uppercase) {
        return target_sdk < 10000;
    }
    version
        .parse::<u32>()
        .is_ok_and(|value| target_sdk < value)
}

fn sdk_at_least(version: &str) -> bool {
    match version.parse::<u32>() {
        Ok(value) => DEVICE_SDK >= value,
        Err(_) => codename_sdk(version).is_some_and(|value| DEVICE_SDK >= value),
    }
}

fn codename_sdk(version: &str) -> Option<u32> {
    match version.chars().next()? {
        'Q' => Some(29),
        'R' => Some(30),
        'S' => Some(31),
        'T' => Some(32),
        'U' => Some(34),
        'V' => Some(35),
        _ => None,
    }
}

fn collect_libraries(
    package: &str,
    declarations: &[UsesLibrary],
    library_type: &str,
    libraries: &SystemLibraries,
    infos: &mut Vec<SharedLibraryInfo>,
) -> Result<(), MissingSharedLibrary> {
    for declaration in declarations {
        match libraries.get(&declaration.name) {
            None => {
                if declaration.required {
                    return Err(MissingSharedLibrary {
                        message: format!(
                            "Package {package} requires unavailable {library_type} library {}; failing!",
                            declaration.name
                        ),
                    });
                }
            }
            Some(entry) => {
                if !infos
                    .iter()
                    .any(|existing| existing.name == entry.info.name)
                {
                    let info = library_info_with_dependencies(entry, libraries);
                    infos.push(info);
                }
            }
        }
    }
    Ok(())
}

fn library_info_with_dependencies(
    entry: &LibraryEntry,
    libraries: &SystemLibraries,
) -> SharedLibraryInfo {
    let mut info = entry.info.clone();
    if !entry.dependency_names.is_empty() {
        let mut deps = Vec::new();
        for name in &entry.dependency_names {
            if let Some(dep) = libraries.get(name) {
                deps.push(library_info_with_dependencies(dep, libraries));
            }
        }
        if !deps.is_empty() {
            info.dependencies = Some(deps);
        }
    }
    info
}

fn guest_exists(sysroot: &Path, guest: &str) -> bool {
    if let Some(rest) = guest.strip_prefix("/apex/") {
        let mapped = sysroot.join("system/apex").join(rest);
        if mapped.exists() {
            return true;
        }
    }
    sysroot.join(guest.trim_start_matches('/')).exists()
}

fn read_permissions_dir(sysroot: &Path, dir: &Path, libraries: &mut SystemLibraries) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "xml"))
        .collect();
    files.sort();
    let (platform, others): (Vec<PathBuf>, Vec<PathBuf>) = files
        .into_iter()
        .partition(|p| p.file_name().is_some_and(|n| n == "platform.xml"));
    for file in others.into_iter().chain(platform) {
        read_permissions_file(sysroot, &file, libraries);
    }
}

fn read_permissions_file(sysroot: &Path, file: &Path, libraries: &mut SystemLibraries) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return;
    };
    for node in doc.root_element().children().filter(|n| n.is_element()) {
        if !matches!(node.tag_name().name(), "library" | "apex-library") {
            continue;
        }
        let Some(name) = node.attribute("name") else {
            continue;
        };
        let Some(library_file) = node.attribute("file") else {
            continue;
        };
        let allowed_min = node
            .attribute("min-device-sdk")
            .is_none_or(sdk_at_least);
        let allowed_max = node.attribute("max-device-sdk").is_none_or(|version| {
            version
                .parse::<u32>()
                .is_ok_and(|value| DEVICE_SDK <= value)
                || codename_sdk(version).is_none()
        });
        if !allowed_min || !allowed_max || !guest_exists(sysroot, library_file) {
            continue;
        }
        let since = node.attribute("on-bootclasspath-since").map(str::to_string);
        let before = node.attribute("on-bootclasspath-before").map(str::to_string);
        let can_be_safely_ignored = since.as_deref().is_some_and(sdk_at_least)
            || before.as_deref().is_some_and(|version| !sdk_at_least(version));
        let dependency_names: Vec<String> = node
            .attribute("dependency")
            .map(|raw| {
                raw.split(':')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        libraries.put(LibraryEntry {
            info: SharedLibraryInfo {
                path: Some(library_file.to_string()),
                package_name: None,
                code_paths: None,
                name: name.to_string(),
                version: VERSION_UNDEFINED,
                library_type: LIB_TYPE_BUILTIN,
                declaring_package: Some(VersionedPackage {
                    package_name: "android".to_string(),
                    version_code: 0,
                }),
                dependent_packages: None,
                dependencies: None,
                is_native: false,
            },
            on_bootclasspath_since: since,
            on_bootclasspath_before: before,
            can_be_safely_ignored,
            dependency_names,
        });
    }
}

fn read_public_libraries(sysroot: &Path, libraries: &mut SystemLibraries) {
    let mut files = Vec::new();
    files.push(sysroot.join("vendor/etc/public.libraries.txt"));
    for rel in ["system_ext/etc", "product/etc", "system/etc"] {
        let dir = sysroot.join(rel);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                        name.starts_with("public.libraries-") && name.ends_with(".txt")
                    })
            })
            .collect();
        found.sort();
        files.extend(found);
    }
    files.push(sysroot.join("system/etc/public.libraries.txt"));
    let mut seen_files = BTreeSet::new();
    for file in files {
        if !seen_files.insert(file.clone()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(soname) = line.trim().split(' ').next() else {
                continue;
            };
            if soname.is_empty() {
                continue;
            }
            libraries.put(LibraryEntry {
                info: SharedLibraryInfo {
                    path: Some(soname.to_string()),
                    package_name: None,
                    code_paths: None,
                    name: soname.to_string(),
                    version: VERSION_UNDEFINED,
                    library_type: LIB_TYPE_BUILTIN,
                    declaring_package: Some(VersionedPackage {
                        package_name: "android".to_string(),
                        version_code: 0,
                    }),
                    dependent_packages: None,
                    dependencies: None,
                    is_native: true,
                },
                on_bootclasspath_since: None,
                on_bootclasspath_before: None,
                can_be_safely_ignored: false,
                dependency_names: Vec::new(),
            });
        }
    }
}

/// Encode used infos and their dependency closure for the guest.
#[must_use]
pub fn encode_shared_library_infos(infos: &[SharedLibraryInfo]) -> String {
    if infos.is_empty() {
        return String::new();
    }
    let mut table: Vec<SharedLibraryInfo> = Vec::new();
    for info in infos {
        if !table.iter().any(|existing| existing.name == info.name) {
            table.push(info.clone());
        }
    }
    let top_count = table.len();
    let mut index = 0;
    while index < table.len() {
        let deps = table[index].dependencies.clone().unwrap_or_default();
        for dep in deps {
            if !table.iter().any(|existing| existing.name == dep.name) {
                table.push(dep);
            }
        }
        index += 1;
    }
    let mut out = top_count.to_string();
    for info in &table {
        out.push(';');
        let declaring = info.declaring_package.as_ref();
        let deps: Vec<&str> = info
            .dependencies
            .as_ref()
            .map(|list| list.iter().map(|dep| dep.name.as_str()).collect())
            .unwrap_or_default();
        out.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            info.name,
            info.path.as_deref().unwrap_or(""),
            info.package_name.as_deref().unwrap_or(""),
            info.version,
            info.library_type,
            declaring.map(|vp| vp.package_name.as_str()).unwrap_or(""),
            declaring.map(|vp| vp.version_code).unwrap_or(0),
            i32::from(info.is_native),
            deps.join(","),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_apk::manifest::UsesLibrary;

    fn temp_sysroot(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "raydo-shared-libraries-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("system/etc/permissions")).unwrap();
        std::fs::create_dir_all(path.join("system/framework")).unwrap();
        std::fs::write(path.join("system/framework/base.jar"), b"x").unwrap();
        std::fs::write(path.join("system/framework/runner.jar"), b"x").unwrap();
        std::fs::write(path.join("system/framework/mock.jar"), b"x").unwrap();
        std::fs::write(path.join("system/framework/http.jar"), b"x").unwrap();
        std::fs::write(
            path.join("system/etc/permissions/platform.xml"),
            r#"<permissions>
                <library name="android.test.base" file="/system/framework/base.jar"/>
                <library name="android.test.mock" file="/system/framework/mock.jar"/>
                <library name="android.test.runner" file="/system/framework/runner.jar" dependency="android.test.base:android.test.mock"/>
                <library name="org.apache.http.legacy" file="/system/framework/http.jar"/>
            </permissions>"#,
        )
        .unwrap();
        std::fs::create_dir_all(path.join("system/etc")).unwrap();
        std::fs::write(
            path.join("system/etc/public.libraries.txt"),
            "libc.so\nlibm.so\n",
        )
        .unwrap();
        path
    }

    fn manifest(package: &str, target: u32, libs: &[(&str, bool)]) -> Manifest {
        Manifest {
            package: package.to_string(),
            target_sdk: Some(target),
            uses_libraries: libs
                .iter()
                .map(|(name, required)| UsesLibrary {
                    name: (*name).to_string(),
                    required: *required,
                })
                .collect(),
            ..Manifest::default()
        }
    }

    #[test]
    fn resolves_declared_jar_to_path_and_class_loader_info() {
        let root = temp_sysroot("declared");
        let libraries = SystemLibraries::from_sysroot(&root);
        let resolved = resolve(
            &manifest("dev.example", 34, &[("org.apache.http.legacy", true)]),
            &libraries,
            false,
        )
        .unwrap();
        assert_eq!(
            resolved.files,
            vec!["/system/framework/http.jar".to_string()]
        );
        assert_eq!(resolved.infos.len(), 1);
        assert_eq!(resolved.infos[0].name, "org.apache.http.legacy");
        assert!(!resolved.infos[0].is_native);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn low_target_sdk_adds_legacy_http_and_test_base() {
        let root = temp_sysroot("legacy");
        let libraries = SystemLibraries::from_sysroot(&root);
        let resolved = resolve(&manifest("dev.example", 27, &[]), &libraries, false).unwrap();
        assert_eq!(
            resolved.files,
            vec![
                "/system/framework/base.jar".to_string(),
                "/system/framework/http.jar".to_string()
            ]
        );
    }

    #[test]
    fn runner_split_updater_adds_mock_and_base_before_runner() {
        let root = temp_sysroot("runner");
        let libraries = SystemLibraries::from_sysroot(&root);
        let resolved = resolve(
            &manifest(
                "dev.example",
                34,
                &[("android.test.runner", false)],
            ),
            &libraries,
            false,
        )
        .unwrap();
        let names: Vec<&str> = resolved
            .infos
            .iter()
            .map(|info| info.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "android.test.base",
                "android.test.mock",
                "android.test.runner"
            ]
        );
        let runner = &resolved.infos[2];
        assert_eq!(
            runner
                .dependencies
                .as_ref()
                .unwrap()
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            vec!["android.test.base", "android.test.mock"]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_required_and_optional_libraries() {
        let root = temp_sysroot("missing");
        let libraries = SystemLibraries::from_sysroot(&root);
        let err = resolve(
            &manifest("dev.example", 34, &[("dev.missing", true)]),
            &libraries,
            false,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "INSTALL_FAILED_MISSING_SHARED_LIBRARY: Package dev.example requires unavailable shared library dev.missing; failing!"
        );
        let resolved = resolve(
            &manifest("dev.example", 34, &[("dev.missing", false)]),
            &libraries,
            false,
        )
        .unwrap();
        assert!(resolved.infos.is_empty());
    }

    #[test]
    fn native_libraries_are_enforced_after_r() {
        let root = temp_sysroot("native");
        let libraries = SystemLibraries::from_sysroot(&root);
        let mut native = manifest("dev.example", 34, &[]);
        native.uses_native_libraries = vec![UsesLibrary {
            name: "libc.so".to_string(),
            required: true,
        }];
        let resolved = resolve(&native, &libraries, false).unwrap();
        assert_eq!(resolved.infos.len(), 1);
        assert!(resolved.infos[0].is_native);
        assert_eq!(resolved.files, vec!["libc.so".to_string()]);
        native.uses_native_libraries = vec![UsesLibrary {
            name: "libmissing.so".to_string(),
            required: false,
        }];
        assert!(resolve(&native, &libraries, false).unwrap().infos.is_empty());
        native.uses_native_libraries = vec![UsesLibrary {
            name: "libmissing.so".to_string(),
            required: true,
        }];
        assert!(resolve(&native, &libraries, false).is_err());
        native.target_sdk = Some(30);
        native.uses_native_libraries[0].required = true;
        assert!(resolve(&native, &libraries, false).unwrap().infos.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn encodes_top_level_and_dependency_closure() {
        let root = temp_sysroot("encode");
        let libraries = SystemLibraries::from_sysroot(&root);
        let resolved = resolve(
            &manifest("dev.example", 34, &[("android.test.runner", false)]),
            &libraries,
            false,
        )
        .unwrap();
        let encoded = encode_shared_library_infos(&resolved.infos);
        assert!(encoded.starts_with("3;"));
        assert!(encoded.contains("android.test.runner|/system/framework/runner.jar"));
        assert!(encoded.contains("|0|android.test.base,android.test.mock"));
        let _ = std::fs::remove_dir_all(root);
    }
}

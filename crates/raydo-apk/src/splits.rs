//! Split APK resolution, untrusted archive extraction, Android validation, and
//! config split selection.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component as PathComponent, Path, PathBuf};

use crate::apk::{AbiPolicy, Apk, HOST_ABI};
use crate::error::{
    ApkError, Result, APK_ARCHIVE_LIMIT, APK_ARCHIVE_UNSAFE, APK_IO, APK_NOT_ZIP,
    APK_SPLIT_AMBIGUOUS, APK_SPLIT_INVALID, APK_SPLIT_MISMATCH, APK_SPLIT_SIGNER_MISMATCH,
    INSTALL_FAILED_MISSING_SPLIT, UNSUPPORTED_ABI,
};
use crate::manifest::Manifest;

/// Maximum zip entries allowed in an untrusted split archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 1024;
/// Maximum total uncompressed bytes extracted from an untrusted split archive (2 GiB).
pub const MAX_ARCHIVE_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum single entry uncompressed bytes in an untrusted split archive (512 MiB).
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

/// Target device configuration used to select config splits from an archive or folder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SplitSelector {
    /// Device ABI preference order (`Build.SUPPORTED_ABIS`).
    #[serde(default = "default_supported_abis")]
    pub supported_abis: Vec<String>,
    pub density_dpi: u32,
    pub locale: String,
    /// Why arm64-v8a is unavailable in this sysroot, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_abi_capability: Option<String>,
}

fn default_supported_abis() -> Vec<String> {
    vec![HOST_ABI.to_string()]
}

impl SplitSelector {
    /// Build the selector from the session's one resolved [`AbiPolicy`].
    #[must_use]
    pub fn from_policy(policy: &AbiPolicy, density_dpi: u32, locale: impl Into<String>) -> Self {
        Self {
            supported_abis: policy.supported_abis().to_vec(),
            density_dpi,
            locale: locale.into(),
            missing_abi_capability: policy.arm64_missing_component().map(str::to_string),
        }
    }

    fn policy(&self) -> AbiPolicy {
        AbiPolicy::from_parts(
            self.supported_abis.clone(),
            self.missing_abi_capability.clone(),
        )
    }
}

impl Default for SplitSelector {
    fn default() -> Self {
        Self {
            supported_abis: default_supported_abis(),
            density_dpi: 420,
            locale: "en-US".to_string(),
            missing_abi_capability: None,
        }
    }
}

/// Reason a split APK was selected or skipped during archive/folder resolution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SplitChoice {
    pub split_name: String,
    pub file_name: String,
    pub dimension: String,
    pub reason: String,
}

/// Validated metadata for one split APK in a package set.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SplitInfo {
    pub path: PathBuf,
    pub split_name: String,
    pub revision_code: i32,
    pub is_feature_split: bool,
    pub config_for_split: Option<String>,
    pub uses_split_names: Vec<String>,
    pub class_loader_name: Option<String>,
}

/// A validated package APK set: one base APK plus zero or more splits in AOSP
/// sorted `splitName` order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PackageApks {
    pub base: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<SplitChoice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SplitChoice>,
}

impl PackageApks {
    /// Construct a single-APK package set without touching disk or allocating split lists.
    #[must_use]
    pub fn single(base: PathBuf) -> Self {
        Self {
            base,
            splits: Vec::new(),
            selected: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// Whether this package set carries any split APKs.
    #[must_use]
    pub fn has_splits(&self) -> bool {
        !self.splits.is_empty()
    }

    /// Iterate over the base APK followed by every split APK in AOSP order.
    pub fn all_paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.base.as_path()).chain(self.splits.iter().map(PathBuf::as_path))
    }
}

/// Result of resolving CLI/MCP/scenario/verify package inputs.
#[derive(Debug)]
pub struct ResolvedPackageApks {
    pub apks: PackageApks,
    pub package: String,
    pub version_code: i64,
    pub version_code_major: i32,
    pub isolated_splits: bool,
    pub split_infos: Vec<SplitInfo>,
    pub split_dependencies: Option<Vec<(i32, Vec<i32>)>>,
    pub extracted_dir: Option<PathBuf>,
}

/// Whether `path` has a supported split archive extension (`.apks`, `.xapk`, `.apkm`).
#[must_use]
pub fn is_archive_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("apks")
                || ext.eq_ignore_ascii_case("xapk")
                || ext.eq_ignore_ascii_case("apkm")
        })
}

/// Resolve user-supplied package inputs into a validated [`ResolvedPackageApks`].
///
/// Accepts a single `.apk`, multiple `.apk` paths, a single `.apks`/`.xapk`/`.apkm`
/// archive (extracted under `extract_dir`), or a single directory of APKs.
pub fn resolve_package_inputs(
    inputs: &[PathBuf],
    selector: &SplitSelector,
    extract_dir: Option<&Path>,
) -> Result<ResolvedPackageApks> {
    if inputs.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            "at least one APK, archive, or directory path is required",
        ));
    }

    if inputs.len() == 1 {
        let single = &inputs[0];
        if is_archive_path(single) {
            let dir = extract_dir.ok_or_else(|| {
                ApkError::new(
                    APK_IO,
                    format!(
                        "{}: an extraction directory is required for split archives",
                        single.display()
                    ),
                )
            })?;
            let extracted = extract_archive_apks(single, dir)?;
            return select_and_validate(&extracted, selector, Some(dir.to_path_buf()));
        }
        if single.is_dir() {
            let found = collect_dir_apks(single)?;
            return select_and_validate(&found, selector, None);
        }
        return validate_package_apks_with_policy(inputs, &selector.policy());
    }

    for input in inputs {
        if input.is_dir() || is_archive_path(input) {
            return Err(ApkError::new(
                APK_SPLIT_INVALID,
                format!(
                    "{}: cannot mix archives or directories with multiple APK paths",
                    input.display()
                ),
            ));
        }
    }
    validate_package_apks_with_policy(inputs, &selector.policy())
}

/// Validate an explicit list of APK paths according to AOSP
/// `ApkLiteParseUtils` and `PackageInstallerSession` rules.
pub fn validate_package_apks(paths: &[PathBuf]) -> Result<ResolvedPackageApks> {
    validate_package_apks_with_policy(paths, &AbiPolicy::x86_64_only())
}

/// [`validate_package_apks`] under the device's resolved [`AbiPolicy`].
pub fn validate_package_apks_with_policy(
    paths: &[PathBuf],
    policy: &AbiPolicy,
) -> Result<ResolvedPackageApks> {
    if paths.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            "at least one APK path is required",
        ));
    }
    let mut opened = Vec::with_capacity(paths.len());
    for path in paths {
        let apk = Apk::open(path)?;
        let manifest = apk.manifest()?;
        opened.push((path.clone(), apk, manifest));
    }
    validate_opened(opened, Vec::new(), Vec::new(), None, policy)
}

/// Validate an already-opened base + split set (used by services and installers).
pub fn validate_opened_apks(
    apks: &[(PathBuf, &Apk, Manifest)],
) -> Result<ResolvedPackageApks> {
    validate_opened_apks_with_policy(apks, &AbiPolicy::x86_64_only())
}

/// [`validate_opened_apks`] under the device's resolved [`AbiPolicy`].
pub fn validate_opened_apks_with_policy(
    apks: &[(PathBuf, &Apk, Manifest)],
    policy: &AbiPolicy,
) -> Result<ResolvedPackageApks> {
    if apks.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            "at least one APK is required",
        ));
    }
    let refs: Vec<(PathBuf, &Apk, &Manifest)> = apks
        .iter()
        .map(|(p, a, m)| (p.clone(), *a, m))
        .collect();
    validate_refs(&refs, Vec::new(), Vec::new(), None, policy)
}

/// Build the AOSP `ApplicationInfo.splitDependencies` (`SparseArray<int[]>`)
/// graph for a sorted slice of [`SplitInfo`] entries.
///
/// Mirrors `android.content.pm.split.SplitDependencyLoader.createDependenciesFromPackage`.
pub fn build_split_dependencies(splits: &[SplitInfo]) -> Result<Vec<(i32, Vec<i32>)>> {
    let mut deps: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    deps.insert(0, vec![-1]);

    for (idx, split) in splits.iter().enumerate() {
        if !split.is_feature_split {
            continue;
        }
        let target_idx: i32 = if let Some(dep_name) = split.uses_split_names.first() {
            let dep_pos = binary_search_split(splits, dep_name).ok_or_else(|| {
                ApkError::new(
                    INSTALL_FAILED_MISSING_SPLIT,
                    format!(
                        "split '{}' requires missing split '{}'",
                        split.split_name, dep_name
                    ),
                )
            })?;
            (dep_pos + 1) as i32
        } else {
            0
        };
        deps.insert((idx + 1) as i32, vec![target_idx]);
    }

    for (idx, split) in splits.iter().enumerate() {
        if split.is_feature_split {
            continue;
        }
        let target_split_idx: i32 = if let Some(target_name) = split.config_for_split.as_deref() {
            let dep_pos = binary_search_split(splits, target_name).ok_or_else(|| {
                ApkError::new(
                    INSTALL_FAILED_MISSING_SPLIT,
                    format!(
                        "config split '{}' targets missing split '{}'",
                        split.split_name, target_name
                    ),
                )
            })?;
            if !splits[dep_pos].is_feature_split {
                return Err(ApkError::new(
                    APK_SPLIT_INVALID,
                    format!(
                        "config split '{}' cannot target non-feature split '{}'",
                        split.split_name, target_name
                    ),
                ));
            }
            (dep_pos + 1) as i32
        } else {
            0
        };
        deps.entry(target_split_idx)
            .or_insert_with(|| vec![-1])
            .push((idx + 1) as i32);
    }

    let keys: Vec<i32> = deps.keys().copied().collect();
    for start in keys {
        let mut visited = BTreeSet::new();
        let mut cursor = start;
        while cursor != -1 {
            if !visited.insert(cursor) {
                return Err(ApkError::new(
                    APK_SPLIT_INVALID,
                    "cycle detected in split dependencies",
                ));
            }
            cursor = deps
                .get(&cursor)
                .and_then(|arr| arr.first().copied())
                .unwrap_or(-1);
        }
    }

    Ok(deps.into_iter().collect())
}

fn validate_opened(
    items: Vec<(PathBuf, Apk, Manifest)>,
    selected: Vec<SplitChoice>,
    skipped: Vec<SplitChoice>,
    extracted_dir: Option<PathBuf>,
    policy: &AbiPolicy,
) -> Result<ResolvedPackageApks> {
    let refs: Vec<(PathBuf, &Apk, &Manifest)> = items
        .iter()
        .map(|(p, a, m)| (p.clone(), a, m))
        .collect();
    validate_refs(&refs, selected, skipped, extracted_dir, policy)
}

fn validate_refs(
    items: &[(PathBuf, &Apk, &Manifest)],
    selected: Vec<SplitChoice>,
    skipped: Vec<SplitChoice>,
    extracted_dir: Option<PathBuf>,
    policy: &AbiPolicy,
) -> Result<ResolvedPackageApks> {
    let mut base_item: Option<&(PathBuf, &Apk, &Manifest)> = None;
    let mut split_items: Vec<&(PathBuf, &Apk, &Manifest)> = Vec::new();
    let mut seen_splits: BTreeMap<&str, &Path> = BTreeMap::new();

    for item in items {
        match item.2.split.as_deref() {
            None => {
                if let Some(prev) = base_item {
                    return Err(ApkError::new(
                        APK_SPLIT_INVALID,
                        format!(
                            "multiple base APKs provided: {} and {}",
                            prev.0.display(),
                            item.0.display()
                        ),
                    ));
                }
                base_item = Some(item);
            }
            Some(name) => {
                if let Some(prev) = seen_splits.insert(name, item.0.as_path()) {
                    return Err(ApkError::new(
                        APK_SPLIT_INVALID,
                        format!(
                            "duplicate split name '{name}': {} and {}",
                            prev.display(),
                            item.0.display()
                        ),
                    ));
                }
                split_items.push(item);
            }
        }
    }

    let Some(base) = base_item else {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            "missing base APK: every split set must include exactly one base APK",
        ));
    };

    let package = base.2.package.clone();
    if package.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            format!("{}: base APK manifest has no package name", base.0.display()),
        ));
    }
    let version_code = base.2.version_code.unwrap_or(0);
    let version_code_major = base.2.version_code_major.unwrap_or(0);
    let base_certs = cert_set(&base.1.signing_certificates);

    for split in &split_items {
        if split.2.package != package {
            return Err(ApkError::new(
                APK_SPLIT_MISMATCH,
                format!(
                    "inconsistent package '{}' in {}; expected '{}'",
                    split.2.package,
                    split.0.display(),
                    package
                ),
            ));
        }
        let split_vc = split.2.version_code.unwrap_or(0);
        let split_vcm = split.2.version_code_major.unwrap_or(0);
        if split_vc != version_code || split_vcm != version_code_major {
            return Err(ApkError::new(
                APK_SPLIT_MISMATCH,
                format!(
                    "inconsistent versionCode {} in {}; expected {}",
                    split_vc,
                    split.0.display(),
                    version_code
                ),
            ));
        }
        let split_certs = cert_set(&split.1.signing_certificates);
        if split_certs != base_certs {
            return Err(ApkError::new(
                APK_SPLIT_SIGNER_MISMATCH,
                format!(
                    "signer mismatch between base {} and split {}",
                    base.0.display(),
                    split.0.display()
                ),
            ));
        }
    }

    let mut required_types: BTreeSet<String> = base.2.required_split_types.iter().cloned().collect();
    let mut provided_types: BTreeSet<String> = base.2.split_types.iter().cloned().collect();
    for split in &split_items {
        required_types.extend(split.2.required_split_types.iter().cloned());
        provided_types.extend(split.2.split_types.iter().cloned());
    }
    if base.2.is_split_required && split_items.is_empty() {
        return Err(ApkError::new(
            INSTALL_FAILED_MISSING_SPLIT,
            format!("missing required splits for package '{package}'"),
        ));
    }
    let missing_types: Vec<String> = required_types
        .difference(&provided_types)
        .cloned()
        .collect();
    if !missing_types.is_empty() {
        return Err(ApkError::new(
            INSTALL_FAILED_MISSING_SPLIT,
            format!(
                "missing required split types [{}] for package '{package}'",
                missing_types.join(", ")
            ),
        ));
    }

    split_items.sort_by(|a, b| {
        let an = a.2.split.as_deref().unwrap_or("");
        let bn = b.2.split.as_deref().unwrap_or("");
        cmp_java_string(an, bn)
    });

    let split_infos: Vec<SplitInfo> = split_items
        .iter()
        .map(|(path, _, manifest)| SplitInfo {
            path: path.clone(),
            split_name: manifest.split.clone().unwrap_or_default(),
            revision_code: manifest.revision_code,
            is_feature_split: manifest.is_feature_split,
            config_for_split: manifest.config_for_split.clone(),
            uses_split_names: manifest.uses_split_names.clone(),
            class_loader_name: manifest.application.class_loader_name.clone(),
        })
        .collect();

    for split in &split_infos {
        for dep in &split.uses_split_names {
            if binary_search_split(&split_infos, dep).is_none() {
                return Err(ApkError::new(
                    INSTALL_FAILED_MISSING_SPLIT,
                    format!(
                        "split '{}' requires missing split '{}'",
                        split.split_name, dep
                    ),
                ));
            }
        }
        if let Some(target) = split.config_for_split.as_deref() {
            match binary_search_split(&split_infos, target) {
                None => {
                    return Err(ApkError::new(
                        INSTALL_FAILED_MISSING_SPLIT,
                        format!(
                            "config split '{}' targets missing split '{}'",
                            split.split_name, target
                        ),
                    ));
                }
                Some(pos) if !split_infos[pos].is_feature_split => {
                    return Err(ApkError::new(
                        APK_SPLIT_INVALID,
                        format!(
                            "config split '{}' cannot target non-feature split '{}'",
                            split.split_name, target
                        ),
                    ));
                }
                _ => {}
            }
        }
    }

    let split_dependencies = if base.2.isolated_splits && !split_infos.is_empty() {
        Some(build_split_dependencies(&split_infos)?)
    } else {
        if !split_infos.is_empty() {
            let _ = build_split_dependencies(&split_infos)?;
        }
        None
    };

    check_package_abi(base, &split_items, policy)?;

    let split_paths: Vec<PathBuf> = split_infos.iter().map(|s| s.path.clone()).collect();
    let final_selected = if selected.is_empty() && !split_infos.is_empty() {
        split_infos
            .iter()
            .map(|s| SplitChoice {
                split_name: s.split_name.clone(),
                file_name: s
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                dimension: if s.is_feature_split {
                    "feature".to_string()
                } else {
                    "explicit".to_string()
                },
                reason: "explicitly provided".to_string(),
            })
            .collect()
    } else {
        selected
    };

    Ok(ResolvedPackageApks {
        apks: PackageApks {
            base: base.0.clone(),
            splits: split_paths,
            selected: final_selected,
            skipped,
        },
        package,
        version_code,
        version_code_major,
        isolated_splits: base.2.isolated_splits,
        split_infos,
        split_dependencies,
        extracted_dir,
    })
}

fn check_package_abi(
    base: &(PathBuf, &Apk, &Manifest),
    splits: &[&(PathBuf, &Apk, &Manifest)],
    policy: &AbiPolicy,
) -> Result<()> {
    let mut all_abis: BTreeSet<String> = BTreeSet::new();
    let mut sample: Vec<String> = Vec::new();
    for item in std::iter::once(base).chain(splits.iter().copied()) {
        for (abi, libs) in &item.1.native_libs {
            if !libs.is_empty() {
                all_abis.insert(abi.clone());
                for lib in libs.iter().take(4) {
                    if sample.len() < 8 {
                        sample.push(format!("lib/{abi}/{}", lib.name));
                    }
                }
            }
        }
    }
    if all_abis.is_empty() {
        return Ok(());
    }
    let available: Vec<String> = all_abis.into_iter().collect();
    let Some(chosen) = policy.select(&available) else {
        let supported = policy.supported_abis().join(", ");
        let mut message = format!(
            "package has native libraries for [{}] but none for supported ABI list [{}] (sample: {})",
            available.join(", "),
            supported,
            sample.join(", ")
        );
        if let Some(missing) = policy.arm64_missing_component() {
            message.push_str(&format!("; arm64 translation unavailable: missing {missing}"));
        }
        return Err(ApkError::new(UNSUPPORTED_ABI, message));
    };
    for split in splits {
        let split_abis: Vec<&String> = split
            .1
            .native_libs
            .iter()
            .filter(|(_, libs)| !libs.is_empty())
            .map(|(abi, _)| abi)
            .collect();
        if !split_abis.is_empty() && !split.1.native_libs.contains_key(&chosen) {
            let names: Vec<&str> = split_abis.iter().map(|s| s.as_str()).collect();
            return Err(ApkError::new(
                UNSUPPORTED_ABI,
                format!(
                    "split '{}' ships native libraries only for [{}], not selected ABI '{chosen}'",
                    split.2.split.as_deref().unwrap_or(""),
                    names.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn cert_set(certs: &[Vec<u8>]) -> BTreeSet<&[u8]> {
    certs.iter().map(Vec::as_slice).collect()
}

fn cmp_java_string(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn binary_search_split(splits: &[SplitInfo], name: &str) -> Option<usize> {
    splits
        .binary_search_by(|item| cmp_java_string(&item.split_name, name))
        .ok()
}

/// Extract `.apk` entries from an untrusted `.apks`, `.xapk`, or `.apkm` archive
/// into `extract_dir` with strict entry-count, byte-size, traversal, and symlink checks.
pub fn extract_archive_apks(archive_path: &Path, extract_dir: &Path) -> Result<Vec<PathBuf>> {
    let file = File::open(archive_path).map_err(|e| {
        ApkError::new(APK_IO, format!("{}: {e}", archive_path.display()))
    })?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| ApkError::new(APK_NOT_ZIP, format!("{}: {e}", archive_path.display())))?;

    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(ApkError::new(
            APK_ARCHIVE_LIMIT,
            format!(
                "{}: archive has {} entries, exceeding limit {MAX_ARCHIVE_ENTRIES}",
                archive_path.display(),
                archive.len()
            ),
        ));
    }

    let mut has_splits_prefix = false;
    let mut toc_index: Option<usize> = None;
    let mut candidates: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| ApkError::new(APK_NOT_ZIP, format!("{}: {e}", archive_path.display())))?;
        let name = entry.name().to_string();
        validate_archive_entry_name(&name, archive_path)?;
        if is_zip_symlink(&entry) {
            return Err(ApkError::new(
                APK_ARCHIVE_UNSAFE,
                format!("{}: archive contains symlink entry '{name}'", archive_path.display()),
            ));
        }
        if entry.is_dir() {
            continue;
        }
        if name == "toc.pb" {
            toc_index = Some(i);
            continue;
        }
        if name.to_ascii_lowercase().ends_with(".apk") {
            if name.starts_with("splits/") {
                has_splits_prefix = true;
            }
            candidates.push((i, name));
        }
    }

    if let Some(idx) = toc_index {
        let entry = archive
            .by_index(idx)
            .map_err(|e| ApkError::new(APK_NOT_ZIP, format!("{}: {e}", archive_path.display())))?;
        let max_toc: u64 = 16 * 1024 * 1024;
        if entry.size() <= max_toc {
            let mut toc_bytes = Vec::new();
            if entry.take(max_toc + 1).read_to_end(&mut toc_bytes).is_ok()
                && (toc_bytes.len() as u64) <= max_toc
            {
                if let Some(allowed) = select_toc_variant_paths(&toc_bytes, 34) {
                    if !allowed.is_empty() {
                        candidates.retain(|(_, name)| allowed.contains(name));
                    }
                }
            }
        }
    }

    if has_splits_prefix {
        candidates.retain(|(_, name)| !name.starts_with("standalones/"));
    }
    if candidates.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            format!("{}: archive contains no .apk entries", archive_path.display()),
        ));
    }

    fs::create_dir_all(extract_dir).map_err(|e| {
        ApkError::new(APK_IO, format!("{}: {e}", extract_dir.display()))
    })?;

    let mut extracted = Vec::with_capacity(candidates.len());
    let mut total_written: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];

    for (order, (index, name)) in candidates.into_iter().enumerate() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| ApkError::new(APK_NOT_ZIP, format!("{}: {e}", archive_path.display())))?;
        if entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
            cleanup_paths(&extracted);
            return Err(ApkError::new(
                APK_ARCHIVE_LIMIT,
                format!(
                    "{}: entry '{name}' declares {} bytes, exceeding per-entry limit {MAX_ARCHIVE_ENTRY_BYTES}",
                    archive_path.display(),
                    entry.size()
                ),
            ));
        }
        let base_name = Path::new(&name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("split.apk");
        let dest = extract_dir.join(format!("{order:03}_{base_name}"));
        let write_result = (|| -> Result<u64> {
            let mut out = File::create(&dest).map_err(|e| {
                ApkError::new(APK_IO, format!("{}: {e}", dest.display()))
            })?;
            let mut entry_written: u64 = 0;
            loop {
                let n = entry.read(&mut buf).map_err(|e| {
                    ApkError::new(APK_IO, format!("{name}: {e}"))
                })?;
                if n == 0 {
                    break;
                }
                entry_written = entry_written.saturating_add(n as u64);
                let new_total = total_written.saturating_add(entry_written);
                if entry_written > MAX_ARCHIVE_ENTRY_BYTES || new_total > MAX_ARCHIVE_TOTAL_BYTES {
                    return Err(ApkError::new(
                        APK_ARCHIVE_LIMIT,
                        format!(
                            "{}: archive extraction exceeded byte limit ({MAX_ARCHIVE_TOTAL_BYTES} bytes)",
                            archive_path.display()
                        ),
                    ));
                }
                out.write_all(&buf[..n]).map_err(|e| {
                    ApkError::new(APK_IO, format!("{}: {e}", dest.display()))
                })?;
            }
            out.flush().map_err(|e| {
                ApkError::new(APK_IO, format!("{}: {e}", dest.display()))
            })?;
            Ok(entry_written)
        })();

        match write_result {
            Ok(written) => {
                total_written = total_written.saturating_add(written);
                extracted.push(dest);
            }
            Err(err) => {
                let _ = fs::remove_file(&dest);
                cleanup_paths(&extracted);
                return Err(err);
            }
        }
    }

    Ok(extracted)
}

fn cleanup_paths(paths: &[PathBuf]) {
    for p in paths {
        let _ = fs::remove_file(p);
    }
}

fn read_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn next_pb_field<'a>(buf: &'a [u8], pos: &mut usize) -> Option<(u32, u8, &'a [u8], u64)> {
    if *pos >= buf.len() {
        return None;
    }
    let tag = read_pb_varint(buf, pos)?;
    let field = (tag >> 3) as u32;
    let wire = (tag & 7) as u8;
    match wire {
        0 => {
            let v = read_pb_varint(buf, pos)?;
            Some((field, wire, &[], v))
        }
        1 => {
            let end = pos.checked_add(8)?;
            if end > buf.len() {
                return None;
            }
            let slice = &buf[*pos..end];
            *pos = end;
            Some((field, wire, slice, 0))
        }
        2 => {
            let len = read_pb_varint(buf, pos)? as usize;
            let end = pos.checked_add(len)?;
            if end > buf.len() {
                return None;
            }
            let slice = &buf[*pos..end];
            *pos = end;
            Some((field, wire, slice, 0))
        }
        5 => {
            let end = pos.checked_add(4)?;
            if end > buf.len() {
                return None;
            }
            let slice = &buf[*pos..end];
            *pos = end;
            Some((field, wire, slice, 0))
        }
        _ => None,
    }
}

fn parse_sdk_version_min(targeting: &[u8]) -> Option<u32> {
    let mut p1 = 0;
    while let Some((f1, w1, b1, _)) = next_pb_field(targeting, &mut p1) {
        if f1 == 1 && w1 == 2 {
            let mut p2 = 0;
            while let Some((f2, w2, b2, _)) = next_pb_field(b1, &mut p2) {
                if f2 == 1 && w2 == 2 {
                    let mut p3 = 0;
                    while let Some((f3, w3, b3, _)) = next_pb_field(b2, &mut p3) {
                        if f3 == 1 && w3 == 2 {
                            let mut p4 = 0;
                            while let Some((f4, w4, _, v4)) = next_pb_field(b3, &mut p4) {
                                if f4 == 1 && w4 == 0 {
                                    return u32::try_from(v4).ok();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn select_toc_variant_paths(toc: &[u8], target_sdk: u32) -> Option<BTreeSet<String>> {
    struct VariantCandidate {
        min_sdk: u32,
        has_split_metadata: bool,
        paths: BTreeSet<String>,
    }

    let mut variants = Vec::new();
    let mut pos = 0;
    while let Some((f1, w1, vbuf, _)) = next_pb_field(toc, &mut pos) {
        if f1 != 1 || w1 != 2 {
            continue;
        }
        let mut min_sdk = 1u32;
        let mut has_split_metadata = false;
        let mut paths = BTreeSet::new();
        let mut vp = 0;
        while let Some((vf, vw, vb, _)) = next_pb_field(vbuf, &mut vp) {
            if vf == 1 && vw == 2 {
                if let Some(sdk) = parse_sdk_version_min(vb) {
                    min_sdk = sdk;
                }
            } else if vf == 2 && vw == 2 {
                let mut sp = 0;
                while let Some((sf, sw, sb, _)) = next_pb_field(vb, &mut sp) {
                    if sf == 2 && sw == 2 {
                        let mut dp = 0;
                        while let Some((df, dw, db, _)) = next_pb_field(sb, &mut dp) {
                            if df == 2 && dw == 2 {
                                if let Ok(path) = std::str::from_utf8(db) {
                                    paths.insert(path.to_string());
                                }
                            } else if df == 3 && dw == 2 {
                                has_split_metadata = true;
                            }
                        }
                    }
                }
            }
        }
        if !paths.is_empty() {
            variants.push(VariantCandidate {
                min_sdk,
                has_split_metadata,
                paths,
            });
        }
    }
    if variants.is_empty() {
        return None;
    }
    let split_variants: Vec<&VariantCandidate> = variants
        .iter()
        .filter(|v| v.has_split_metadata || v.paths.iter().any(|p| p.starts_with("splits/")))
        .collect();
    let pool: Vec<&VariantCandidate> = if !split_variants.is_empty() {
        split_variants
    } else {
        variants.iter().collect()
    };
    let best = pool
        .iter()
        .filter(|v| v.min_sdk <= target_sdk)
        .max_by_key(|v| v.min_sdk)
        .or_else(|| pool.iter().min_by_key(|v| v.min_sdk))?;
    Some(best.paths.clone())
}

fn validate_archive_entry_name(name: &str, archive_path: &Path) -> Result<()> {
    if name.is_empty()
        || name.contains('\0')
        || name.contains('\\')
        || name.starts_with('/')
    {
        return Err(ApkError::new(
            APK_ARCHIVE_UNSAFE,
            format!("{}: unsafe archive entry path '{name}'", archive_path.display()),
        ));
    }
    for component in Path::new(name).components() {
        match component {
            PathComponent::Normal(_) | PathComponent::CurDir => {}
            PathComponent::ParentDir | PathComponent::RootDir | PathComponent::Prefix(_) => {
                return Err(ApkError::new(
                    APK_ARCHIVE_UNSAFE,
                    format!(
                        "{}: path traversal refused in archive entry '{name}'",
                        archive_path.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn is_zip_symlink<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> bool {
    entry.is_symlink()
        || entry
            .unix_mode()
            .is_some_and(|mode| (mode & 0o170000) == 0o120000)
}

fn collect_dir_apks(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut apks = Vec::new();
    let mut subdirs = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| {
        ApkError::new(APK_IO, format!("{}: {e}", dir.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            ApkError::new(APK_IO, format!("{}: {e}", dir.display()))
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| {
            ApkError::new(APK_IO, format!("{}: {e}", path.display()))
        })?;
        if meta.file_type().is_symlink() {
            return Err(ApkError::new(
                APK_ARCHIVE_UNSAFE,
                format!("{}: symlink refused in APK directory", path.display()),
            ));
        }
        if meta.is_dir() {
            subdirs.push(path);
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("apk"))
        {
            apks.push(path);
        }
    }
    if apks.is_empty() && subdirs.len() == 1 {
        return collect_dir_apks(&subdirs[0]);
    }
    apks.sort();
    if apks.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            format!("{}: directory contains no .apk files", dir.display()),
        ));
    }
    Ok(apks)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfigDim {
    Abi(String),
    Density(u32),
    Locale(String),
    Other,
}

fn select_and_validate(
    paths: &[PathBuf],
    selector: &SplitSelector,
    extracted_dir: Option<PathBuf>,
) -> Result<ResolvedPackageApks> {
    let mut opened = Vec::with_capacity(paths.len());
    for path in paths {
        let apk = Apk::open(path)?;
        let manifest = apk.manifest()?;
        opened.push((path.clone(), apk, manifest));
    }

    let mut packages: BTreeSet<String> = BTreeSet::new();
    let mut bases: Vec<usize> = Vec::new();
    for (idx, (_, _, manifest)) in opened.iter().enumerate() {
        packages.insert(manifest.package.clone());
        if manifest.split.is_none() {
            bases.push(idx);
        }
    }
    if packages.len() > 1 {
        let list: Vec<String> = packages.into_iter().collect();
        return Err(ApkError::new(
            APK_SPLIT_AMBIGUOUS,
            format!("multiple packages found: [{}]", list.join(", ")),
        ));
    }
    if bases.is_empty() {
        return Err(ApkError::new(
            APK_SPLIT_INVALID,
            "missing base APK in archive or directory",
        ));
    }
    if bases.len() > 1 {
        let names: Vec<String> = bases
            .iter()
            .map(|&i| opened[i].0.display().to_string())
            .collect();
        return Err(ApkError::new(
            APK_SPLIT_AMBIGUOUS,
            format!("multiple base APKs found: [{}]", names.join(", ")),
        ));
    }

    let base_idx = bases[0];
    let mut keep_indices: BTreeSet<usize> = BTreeSet::new();
    keep_indices.insert(base_idx);

    let mut abi_groups: BTreeMap<Option<String>, Vec<(usize, String)>> = BTreeMap::new();
    let mut density_groups: BTreeMap<Option<String>, Vec<(usize, u32)>> = BTreeMap::new();
    let mut locale_groups: BTreeMap<Option<String>, Vec<(usize, String)>> = BTreeMap::new();
    let mut selected = Vec::new();
    let mut skipped = Vec::new();

    for (idx, (path, apk, manifest)) in opened.iter().enumerate() {
        if idx == base_idx {
            continue;
        }
        let split_name = manifest.split.as_deref().unwrap_or("");
        let target = split_config_target(manifest);
        match classify_split(split_name, apk, manifest) {
            ConfigDim::Abi(abi) => {
                abi_groups.entry(target).or_default().push((idx, abi));
            }
            ConfigDim::Density(dpi) => {
                density_groups.entry(target).or_default().push((idx, dpi));
            }
            ConfigDim::Locale(lang) => {
                locale_groups.entry(target).or_default().push((idx, lang));
            }
            ConfigDim::Other => {
                keep_indices.insert(idx);
                selected.push(SplitChoice {
                    split_name: split_name.to_string(),
                    file_name: file_name_of(path),
                    dimension: if manifest.is_feature_split {
                        "feature".to_string()
                    } else {
                        "other".to_string()
                    },
                    reason: "required or feature split".to_string(),
                });
            }
        }
    }

    for (_target, group) in abi_groups {
        let chosen = selector
            .supported_abis
            .iter()
            .find_map(|wanted| {
                group
                    .iter()
                    .find(|(_, abi)| abi == wanted)
                    .map(|(idx, _)| (*idx, wanted.clone()))
            });
        if let Some((chosen_idx, chosen_abi)) = chosen {
            keep_indices.insert(chosen_idx);
            for (idx, abi) in group {
                let (path, _, manifest) = &opened[idx];
                let choice = SplitChoice {
                    split_name: manifest.split.clone().unwrap_or_default(),
                    file_name: file_name_of(path),
                    dimension: "abi".to_string(),
                    reason: if idx == chosen_idx {
                        format!("matched session ABI {abi}")
                    } else {
                        format!("skipped ABI {abi} (session ABI is {chosen_abi})")
                    },
                };
                if idx == chosen_idx {
                    selected.push(choice);
                } else {
                    skipped.push(choice);
                }
            }
        } else {
            let mut available: Vec<String> = group.iter().map(|(_, abi)| abi.clone()).collect();
            available.sort();
            available.dedup();
            let supported = selector.supported_abis.join(", ");
            let mut message = format!(
                "archive/folder has ABI splits [{}] but none for supported ABI list [{}]",
                available.join(", "),
                supported
            );
            if let Some(missing) = &selector.missing_abi_capability {
                message.push_str(&format!("; arm64 translation unavailable: missing {missing}"));
            }
            return Err(ApkError::new(UNSUPPORTED_ABI, message));
        }
    }

    for (_target, group) in density_groups {
        let chosen_idx = choose_density(&group, selector.density_dpi);
        keep_indices.insert(chosen_idx);
        for (idx, dpi) in group {
            let (path, _, manifest) = &opened[idx];
            let choice = SplitChoice {
                split_name: manifest.split.clone().unwrap_or_default(),
                file_name: file_name_of(path),
                dimension: "density".to_string(),
                reason: if idx == chosen_idx {
                    format!("matched {dpi} dpi for session {} dpi", selector.density_dpi)
                } else {
                    format!("skipped {dpi} dpi (session is {} dpi)", selector.density_dpi)
                },
            };
            if idx == chosen_idx {
                selected.push(choice);
            } else {
                skipped.push(choice);
            }
        }
    }

    for (_target, group) in locale_groups {
        let chosen = choose_locale(&group, &selector.locale);
        if let Some(chosen_idx) = chosen {
            keep_indices.insert(chosen_idx);
        }
        for (idx, lang) in group {
            let (path, _, manifest) = &opened[idx];
            let picked = chosen == Some(idx);
            let choice = SplitChoice {
                split_name: manifest.split.clone().unwrap_or_default(),
                file_name: file_name_of(path),
                dimension: "locale".to_string(),
                reason: if picked {
                    format!("matched locale {lang} for session {}", selector.locale)
                } else {
                    format!("skipped locale {lang} (session is {})", selector.locale)
                },
            };
            if picked {
                selected.push(choice);
            } else {
                skipped.push(choice);
            }
        }
    }

    let kept: Vec<(PathBuf, Apk, Manifest)> = opened
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| keep_indices.contains(idx))
        .map(|(_, item)| item)
        .collect();

    validate_opened(kept, selected, skipped, extracted_dir, &selector.policy())
}

fn split_config_target(manifest: &Manifest) -> Option<String> {
    if let Some(target) = &manifest.config_for_split {
        return Some(target.clone());
    }
    let name = manifest.split.as_deref()?;
    name.split_once(".config.").map(|(prefix, _)| prefix.to_string())
}

fn classify_split(split_name: &str, apk: &Apk, manifest: &Manifest) -> ConfigDim {
    if manifest.is_feature_split {
        return ConfigDim::Other;
    }
    let qualifier = config_qualifier(split_name);
    if let Some(q) = qualifier {
        if let Some(abi) = normalize_abi_qualifier(q) {
            return ConfigDim::Abi(abi);
        }
        if let Some(dpi) = density_dpi_for_qualifier(q) {
            return ConfigDim::Density(dpi);
        }
        if is_locale_qualifier(q) {
            return ConfigDim::Locale(q.to_string());
        }
    }
    let non_empty_abis: Vec<&String> = apk
        .native_libs
        .iter()
        .filter(|(_, libs)| !libs.is_empty())
        .map(|(abi, _)| abi)
        .collect();
    if non_empty_abis.len() == 1 && apk.dex_files.is_empty() && apk.arsc_raw.is_none() {
        return ConfigDim::Abi(non_empty_abis[0].clone());
    }
    ConfigDim::Other
}

fn config_qualifier(split_name: &str) -> Option<&str> {
    if let Some(rest) = split_name.strip_prefix("config.") {
        return Some(rest);
    }
    if let Some((_, rest)) = split_name.rsplit_once(".config.") {
        return Some(rest);
    }
    None
}

fn normalize_abi_qualifier(q: &str) -> Option<String> {
    match q.to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" => Some("x86_64".to_string()),
        "x86" => Some("x86".to_string()),
        "arm64_v8a" | "arm64-v8a" => Some("arm64-v8a".to_string()),
        "armeabi_v7a" | "armeabi-v7a" => Some("armeabi-v7a".to_string()),
        "armeabi" => Some("armeabi".to_string()),
        "riscv64" => Some("riscv64".to_string()),
        _ => None,
    }
}

fn density_dpi_for_qualifier(q: &str) -> Option<u32> {
    match q.to_ascii_lowercase().as_str() {
        "ldpi" => Some(120),
        "mdpi" => Some(160),
        "tvdpi" => Some(213),
        "hdpi" => Some(240),
        "xhdpi" => Some(320),
        "xxhdpi" => Some(480),
        "xxxhdpi" => Some(640),
        _ => None,
    }
}

fn is_locale_qualifier(q: &str) -> bool {
    let lower = q.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "nodpi" | "anydpi" | "master" | "res" | "assets" | "base"
    ) {
        return false;
    }
    let parts: Vec<&str> = q.split(['_', '-']).collect();
    match parts.as_slice() {
        [lang] => (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_alphabetic()),
        [lang, region] => {
            (2..=3).contains(&lang.len())
                && lang.chars().all(|c| c.is_ascii_alphabetic())
                && ((region.len() == 2 && region.chars().all(|c| c.is_ascii_alphabetic()))
                    || (region.len() == 3
                        && region.starts_with('r')
                        && region[1..].chars().all(|c| c.is_ascii_alphabetic()))
                    || (region.len() == 4 && region.chars().all(|c| c.is_ascii_alphabetic())))
        }
        _ => false,
    }
}

fn choose_density(group: &[(usize, u32)], target_dpi: u32) -> usize {
    let mut sorted: Vec<(usize, u32)> = group.to_vec();
    sorted.sort_by_key(|&(_, dpi)| dpi);
    if let Some(&(idx, _)) = sorted.iter().find(|&&(_, dpi)| dpi >= target_dpi) {
        idx
    } else {
        sorted.last().map(|&(idx, _)| idx).unwrap_or(group[0].0)
    }
}

fn choose_locale(group: &[(usize, String)], target_locale: &str) -> Option<usize> {
    let norm = normalize_locale(target_locale);
    let lang = norm.split('-').next().unwrap_or("en");

    if let Some(&(idx, _)) = group
        .iter()
        .find(|(_, tag)| normalize_locale(tag) == norm)
    {
        return Some(idx);
    }
    if let Some(&(idx, _)) = group
        .iter()
        .find(|(_, tag)| normalize_locale(tag) == lang)
    {
        return Some(idx);
    }
    if lang != "en" {
        if let Some(&(idx, _)) = group
            .iter()
            .find(|(_, tag)| normalize_locale(tag) == "en")
        {
            return Some(idx);
        }
    }
    None
}

fn normalize_locale(tag: &str) -> String {
    let parts: Vec<String> = tag
        .split(['-', '_'])
        .filter(|p| !p.is_empty())
        .enumerate()
        .map(|(i, p)| {
            if i == 1 && p.len() == 3 && p.starts_with('r') {
                p[1..].to_ascii_lowercase()
            } else {
                p.to_ascii_lowercase()
            }
        })
        .collect();
    parts.join("-")
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Remove an extracted archive directory safely if it exists.
pub fn cleanup_extracted_dir(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_axml(manifest_attrs: &[(&str, AxmlAttrVal)], children: &[(&str, Vec<(&str, AxmlAttrVal)>)]) -> Vec<u8> {
        let mut strings: Vec<String> = Vec::new();
        let mut add_str = |s: &str| -> u32 {
            if let Some(pos) = strings.iter().position(|x| x == s) {
                return pos as u32;
            }
            strings.push(s.to_string());
            (strings.len() - 1) as u32
        };

        let manifest_tag = add_str("manifest");
        let mut root_attrs = Vec::new();
        for (name, val) in manifest_attrs {
            let name_idx = add_str(name);
            let encoded = encode_val(val, &mut add_str);
            root_attrs.push((name_idx, encoded));
        }

        let mut child_nodes = Vec::new();
        for (tag, attrs) in children {
            let tag_idx = add_str(tag);
            let mut enc_attrs = Vec::new();
            for (name, val) in attrs {
                let name_idx = add_str(name);
                let encoded = encode_val(val, &mut add_str);
                enc_attrs.push((name_idx, encoded));
            }
            child_nodes.push((tag_idx, enc_attrs));
        }

        let sp_chunk = build_string_pool(&strings);
        let mut body = Vec::new();
        body.extend_from_slice(&sp_chunk);
        push_start_elem(&mut body, manifest_tag, &root_attrs);
        for (tag_idx, enc_attrs) in &child_nodes {
            push_start_elem(&mut body, *tag_idx, enc_attrs);
            push_end_elem(&mut body, *tag_idx);
        }
        push_end_elem(&mut body, manifest_tag);

        let mut doc = Vec::new();
        doc.extend_from_slice(&0x0003u16.to_le_bytes());
        doc.extend_from_slice(&8u16.to_le_bytes());
        doc.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        doc.extend_from_slice(&body);
        doc
    }

    #[derive(Clone)]
    enum AxmlAttrVal {
        Str(&'static str),
        Int(i32),
        Bool(bool),
    }

    fn encode_val(val: &AxmlAttrVal, add_str: &mut impl FnMut(&str) -> u32) -> (u32, u8, u32) {
        match val {
            AxmlAttrVal::Str(s) => {
                let idx = add_str(s);
                (idx, 0x03, idx)
            }
            AxmlAttrVal::Int(n) => (0xFFFF_FFFF, 0x10, *n as u32),
            AxmlAttrVal::Bool(b) => (0xFFFF_FFFF, 0x12, if *b { 0xFFFF_FFFF } else { 0 }),
        }
    }

    fn build_string_pool(strings: &[String]) -> Vec<u8> {
        let mut offsets = Vec::new();
        let mut data = Vec::new();
        for s in strings {
            offsets.push(data.len() as u32);
            let bytes = s.as_bytes();
            data.push(bytes.len() as u8);
            data.push(bytes.len() as u8);
            data.extend_from_slice(bytes);
            data.push(0);
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let header_size = 28u16;
        let strings_start = header_size as u32 + (strings.len() as u32) * 4;
        let chunk_size = strings_start + data.len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001u16.to_le_bytes());
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&chunk_size.to_le_bytes());
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(1u32 << 8).to_le_bytes());
        out.extend_from_slice(&strings_start.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for off in offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&data);
        out
    }

    fn push_start_elem(out: &mut Vec<u8>, tag_idx: u32, attrs: &[(u32, (u32, u8, u32))]) {
        let chunk_size = 36 + attrs.len() * 20;
        out.extend_from_slice(&0x0102u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&(chunk_size as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&tag_idx.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        for &(name_idx, (raw_idx, data_type, data)) in attrs {
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&name_idx.to_le_bytes());
            out.extend_from_slice(&raw_idx.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.push(0);
            out.push(data_type);
            out.extend_from_slice(&data.to_le_bytes());
        }
    }

    fn push_end_elem(out: &mut Vec<u8>, tag_idx: u32) {
        out.extend_from_slice(&0x0103u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&tag_idx.to_le_bytes());
    }

    fn write_test_apk(path: &Path, manifest_bytes: &[u8], extra_entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("AndroidManifest.xml", opts).unwrap();
        zip.write_all(manifest_bytes).unwrap();
        for (name, bytes) in extra_entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/test-splits")
            .join(format!("{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_matching_base_and_splits() {
        let dir = temp_dir("valid-set");
        let base_p = dir.join("base.apk");
        let res_p = dir.join("split_config.xxhdpi.apk");
        let abi_p = dir.join("split_config.x86_64.apk");
        let feat_p = dir.join("split_feat.apk");

        write_test_apk(
            &base_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(10)),
                    ("isSplitRequired", AxmlAttrVal::Bool(true)),
                    ("requiredSplitTypes", AxmlAttrVal::Str("base__abi,base__density")),
                    ("isolatedSplits", AxmlAttrVal::Bool(true)),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &res_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(10)),
                    ("split", AxmlAttrVal::Str("config.xxhdpi")),
                    ("splitTypes", AxmlAttrVal::Str("base__density")),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &abi_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(10)),
                    ("split", AxmlAttrVal::Str("config.x86_64")),
                    ("splitTypes", AxmlAttrVal::Str("base__abi")),
                ],
                &[],
            ),
            &[("lib/x86_64/libdemo.so", b"\x7fELF")],
        );
        write_test_apk(
            &feat_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(10)),
                    ("split", AxmlAttrVal::Str("feature_a")),
                    ("isFeatureSplit", AxmlAttrVal::Bool(true)),
                    ("revisionCode", AxmlAttrVal::Int(3)),
                ],
                &[],
            ),
            &[],
        );

        let resolved = validate_package_apks(&[feat_p.clone(), abi_p.clone(), base_p.clone(), res_p.clone()])
            .expect("valid split set");
        assert_eq!(resolved.package, "dev.raydo.test");
        assert_eq!(resolved.version_code, 10);
        assert!(resolved.isolated_splits);
        assert_eq!(
            resolved
                .split_infos
                .iter()
                .map(|s| s.split_name.as_str())
                .collect::<Vec<_>>(),
            vec!["config.x86_64", "config.xxhdpi", "feature_a"]
        );
        let deps = resolved.split_dependencies.unwrap();
        assert_eq!(deps, vec![(0, vec![-1, 1, 2]), (3, vec![0])]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_missing_required_split() {
        let dir = temp_dir("missing-split");
        let base_p = dir.join("base.apk");
        write_test_apk(
            &base_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(1)),
                    ("isSplitRequired", AxmlAttrVal::Bool(true)),
                ],
                &[],
            ),
            &[],
        );
        let err = validate_package_apks(&[base_p]).unwrap_err();
        assert_eq!(err.code(), INSTALL_FAILED_MISSING_SPLIT);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_version_package_duplicate_and_arm_only() {
        let dir = temp_dir("negatives");
        let base_p = dir.join("base.apk");
        let bad_ver = dir.join("bad_ver.apk");
        let bad_pkg = dir.join("bad_pkg.apk");
        let dup_a = dir.join("dup_a.apk");
        let dup_b = dir.join("dup_b.apk");
        let arm_only = dir.join("arm.apk");

        write_test_apk(
            &base_p,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(5)),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &bad_ver,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(6)),
                    ("split", AxmlAttrVal::Str("config.en")),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &bad_pkg,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.other")),
                    ("versionCode", AxmlAttrVal::Int(5)),
                    ("split", AxmlAttrVal::Str("config.en")),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &dup_a,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(5)),
                    ("split", AxmlAttrVal::Str("config.en")),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &dup_b,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(5)),
                    ("split", AxmlAttrVal::Str("config.en")),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &arm_only,
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.test")),
                    ("versionCode", AxmlAttrVal::Int(5)),
                    ("split", AxmlAttrVal::Str("config.arm64_v8a")),
                ],
                &[],
            ),
            &[("lib/arm64-v8a/libfoo.so", b"\x7fELF")],
        );

        assert_eq!(
            validate_package_apks(&[base_p.clone(), bad_ver]).unwrap_err().code(),
            APK_SPLIT_MISMATCH
        );
        assert_eq!(
            validate_package_apks(&[base_p.clone(), bad_pkg]).unwrap_err().code(),
            APK_SPLIT_MISMATCH
        );
        assert_eq!(
            validate_package_apks(&[base_p.clone(), dup_a, dup_b]).unwrap_err().code(),
            APK_SPLIT_INVALID
        );
        assert_eq!(
            validate_package_apks(&[base_p, arm_only]).unwrap_err().code(),
            UNSUPPORTED_ABI
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_selects_abi_density_and_locale_and_refuses_traversal() {
        let dir = temp_dir("archive-select");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        let make = |name: &str, attrs: &[(&str, AxmlAttrVal)], extra: &[(&str, &[u8])]| {
            let p = src.join(name);
            write_test_apk(&p, &build_axml(attrs, &[]), extra);
            fs::read(&p).unwrap()
        };
        let base_bytes = make(
            "base.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("isSplitRequired", AxmlAttrVal::Bool(true)),
            ],
            &[],
        );
        let arm_bytes = make(
            "arm.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.arm64_v8a")),
            ],
            &[("lib/arm64-v8a/libn.so", b"\x7fELF")],
        );
        let x64_bytes = make(
            "x64.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.x86_64")),
            ],
            &[("lib/x86_64/libn.so", b"\x7fELF")],
        );
        let hdpi_bytes = make(
            "hdpi.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.hdpi")),
            ],
            &[],
        );
        let xxhdpi_bytes = make(
            "xxhdpi.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.xxhdpi")),
            ],
            &[],
        );
        let de_bytes = make(
            "de.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.de")),
            ],
            &[],
        );
        let en_bytes = make(
            "en.apk",
            &[
                ("package", AxmlAttrVal::Str("dev.raydo.bundle")),
                ("versionCode", AxmlAttrVal::Int(1)),
                ("split", AxmlAttrVal::Str("config.en")),
            ],
            &[],
        );

        let apks_path = dir.join("app.apks");
        {
            let file = File::create(&apks_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, bytes) in [
                ("splits/base-master.apk", &base_bytes),
                ("splits/base-arm64_v8a.apk", &arm_bytes),
                ("splits/base-x86_64.apk", &x64_bytes),
                ("splits/base-hdpi.apk", &hdpi_bytes),
                ("splits/base-xxhdpi.apk", &xxhdpi_bytes),
                ("splits/base-de.apk", &de_bytes),
                ("splits/base-en.apk", &en_bytes),
            ] {
                z.start_file(name, opts).unwrap();
                z.write_all(bytes).unwrap();
            }
            z.finish().unwrap();
        }

        let extract_to = dir.join("extracted");
        let resolved = resolve_package_inputs(
            &[apks_path],
            &SplitSelector {
                supported_abis: vec!["x86_64".to_string()],
                density_dpi: 420,
                locale: "de-DE".to_string(),
                missing_abi_capability: None,
            },
            Some(&extract_to),
        )
        .expect("archive selection succeeds");
        assert_eq!(
            resolved
                .split_infos
                .iter()
                .map(|s| s.split_name.as_str())
                .collect::<Vec<_>>(),
            vec!["config.de", "config.x86_64", "config.xxhdpi"]
        );
        assert_eq!(resolved.apks.skipped.len(), 3);

        let evil_path = dir.join("evil.apks");
        {
            let file = File::create(&evil_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("../escape.apk", opts).unwrap();
            z.write_all(&base_bytes).unwrap();
            z.finish().unwrap();
        }
        let err = resolve_package_inputs(&[evil_path], &SplitSelector::default(), Some(&dir.join("e2")))
            .unwrap_err();
        assert_eq!(err.code(), APK_ARCHIVE_UNSAFE);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_split_dependency_cycle() {
        let splits = vec![
            SplitInfo {
                path: PathBuf::from("a.apk"),
                split_name: "a".into(),
                revision_code: 0,
                is_feature_split: true,
                config_for_split: None,
                uses_split_names: vec!["b".into()],
                class_loader_name: None,
            },
            SplitInfo {
                path: PathBuf::from("b.apk"),
                split_name: "b".into(),
                revision_code: 0,
                is_feature_split: true,
                config_for_split: None,
                uses_split_names: vec!["a".into()],
                class_loader_name: None,
            },
        ];
        let err = build_split_dependencies(&splits).unwrap_err();
        assert_eq!(err.code(), APK_SPLIT_INVALID);
    }

    #[test]
    fn refuses_symlink_and_entry_limit_in_archive() {
        let dir = temp_dir("archive-limits");
        let sym_path = dir.join("symlink.apks");
        {
            let file = File::create(&sym_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            z.add_symlink("base.apk", "/etc/passwd", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.finish().unwrap();
        }
        let err = resolve_package_inputs(&[sym_path], &SplitSelector::default(), Some(&dir.join("out1")))
            .unwrap_err();
        assert_eq!(err.code(), APK_ARCHIVE_UNSAFE);

        let many_path = dir.join("many.apks");
        {
            let file = File::create(&many_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..=MAX_ARCHIVE_ENTRIES {
                z.start_file(format!("e{i}.txt"), opts).unwrap();
                z.write_all(b"x").unwrap();
            }
            z.finish().unwrap();
        }
        let err = resolve_package_inputs(&[many_path], &SplitSelector::default(), Some(&dir.join("out2")))
            .unwrap_err();
        assert_eq!(err.code(), APK_ARCHIVE_LIMIT);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_resolution_refuses_ambiguous_packages_and_selects_clean_set() {
        let dir = temp_dir("folder-select");
        let clean = dir.join("clean");
        fs::create_dir_all(&clean).unwrap();
        write_test_apk(
            &clean.join("base.apk"),
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.folder")),
                    ("versionCode", AxmlAttrVal::Int(2)),
                    ("isSplitRequired", AxmlAttrVal::Bool(true)),
                ],
                &[],
            ),
            &[],
        );
        write_test_apk(
            &clean.join("split_config.arm64_v8a.apk"),
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.folder")),
                    ("versionCode", AxmlAttrVal::Int(2)),
                    ("split", AxmlAttrVal::Str("config.arm64_v8a")),
                ],
                &[],
            ),
            &[("lib/arm64-v8a/libf.so", b"\x7fELF")],
        );
        write_test_apk(
            &clean.join("split_config.x86_64.apk"),
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.folder")),
                    ("versionCode", AxmlAttrVal::Int(2)),
                    ("split", AxmlAttrVal::Str("config.x86_64")),
                ],
                &[],
            ),
            &[("lib/x86_64/libf.so", b"\x7fELF")],
        );

        let resolved = resolve_package_inputs(&[clean.clone()], &SplitSelector::default(), None)
            .expect("clean folder resolves");
        assert_eq!(resolved.split_infos.len(), 1);
        assert_eq!(resolved.split_infos[0].split_name, "config.x86_64");

        write_test_apk(
            &clean.join("other.apk"),
            &build_axml(
                &[
                    ("package", AxmlAttrVal::Str("dev.raydo.other")),
                    ("versionCode", AxmlAttrVal::Int(2)),
                ],
                &[],
            ),
            &[],
        );
        let err = resolve_package_inputs(&[clean], &SplitSelector::default(), None).unwrap_err();
        assert_eq!(err.code(), APK_SPLIT_AMBIGUOUS);

        let _ = fs::remove_dir_all(&dir);
    }

    fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn pb_bytes(out: &mut Vec<u8>, field: u32, payload: &[u8]) {
        pb_varint(out, ((field as u64) << 3) | 2);
        pb_varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }

    fn pb_variant(min_sdk: u32, paths: &[&str]) -> Vec<u8> {
        let mut int32_val = Vec::new();
        pb_varint(&mut int32_val, (1 << 3) | 0);
        pb_varint(&mut int32_val, min_sdk as u64);
        let mut sdk_ver = Vec::new();
        pb_bytes(&mut sdk_ver, 1, &int32_val);
        let mut sdk_tgt = Vec::new();
        pb_bytes(&mut sdk_tgt, 1, &sdk_ver);
        let mut var_tgt = Vec::new();
        pb_bytes(&mut var_tgt, 1, &sdk_tgt);

        let mut apk_set = Vec::new();
        for p in paths {
            let mut desc = Vec::new();
            pb_bytes(&mut desc, 2, p.as_bytes());
            pb_bytes(&mut desc, 3, &[]);
            pb_bytes(&mut apk_set, 2, &desc);
        }

        let mut var = Vec::new();
        pb_bytes(&mut var, 1, &var_tgt);
        pb_bytes(&mut var, 2, &apk_set);
        var
    }

    #[test]
    fn toc_variant_selection_picks_highest_compatible_sdk_variant() {
        let mut toc = Vec::new();
        pb_bytes(&mut toc, 1, &pb_variant(21, &["splits/base-master.apk", "splits/base-x86_64.apk"]));
        pb_bytes(&mut toc, 1, &pb_variant(32, &["splits/base-master_2.apk", "splits/base-x86_64_2.apk"]));
        pb_bytes(&mut toc, 1, &pb_variant(35, &["splits/base-master_3.apk", "splits/base-x86_64_3.apk"]));

        let chosen = select_toc_variant_paths(&toc, 34).expect("selects variant");
        assert!(chosen.contains("splits/base-master_2.apk"));
        assert!(chosen.contains("splits/base-x86_64_2.apk"));
        assert!(!chosen.contains("splits/base-master.apk"));
        assert!(!chosen.contains("splits/base-master_3.apk"));
    }
}

//! Static APK/manifest resolution shared by every backend.
//!
//! This uses `raydo-apk` only: it never executes code. The result feeds the
//! `AppIdentity`/`Reproducer` and the static `launch` assertion (the scenario's
//! activity must actually be declared).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use raydo_apk::Apk;
use raydo_protocol::ErrorCode;
use sha2::{Digest, Sha256};

use crate::backend::{BackendError, ManifestInfo};

/// Lowercase hex encoding (no `hex` dependency).
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// SHA-256 of arbitrary bytes as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    to_hex(&hasher.finalize())
}

/// SHA-256 of a file as lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String, BackendError> {
    let bytes = std::fs::read(path).map_err(|e| BackendError::Error {
        code: ErrorCode::ApkIo,
        detail: format!("cannot read {}: {e}", path.display()),
    })?;
    Ok(sha256_hex(&bytes))
}

/// Resolve the static manifest facts of an APK.
pub fn load_manifest(apk_path: &Path) -> Result<ManifestInfo, BackendError> {
    load_manifest_with_policy(apk_path, &raydo_apk::AbiPolicy::x86_64_only())
}

/// Resolve the static manifest facts of an APK under `policy`.
pub fn load_manifest_with_policy(
    apk_path: &Path,
    policy: &raydo_apk::AbiPolicy,
) -> Result<ManifestInfo, BackendError> {
    let apk = Apk::open(apk_path).map_err(|e| BackendError::Error {
        code: ErrorCode::from_str_opt(e.code()).unwrap_or(ErrorCode::Internal),
        detail: e.message().to_string(),
    })?;
    let manifest = apk.manifest().map_err(|e| BackendError::Error {
        code: ErrorCode::from_str_opt(e.code()).unwrap_or(ErrorCode::Internal),
        detail: e.message().to_string(),
    })?;
    if manifest.is_split_required || !manifest.required_split_types.is_empty() {
        raydo_apk::splits::validate_opened_apks_with_policy(
            &[(apk_path.to_path_buf(), &apk, manifest.clone())],
            policy,
        )
        .map_err(|e| BackendError::Error {
            code: ErrorCode::from_str_opt(e.code()).unwrap_or(ErrorCode::Internal),
            detail: e.message().to_string(),
        })?;
    }
    let resources = apk.resources().ok().flatten();
    let label = manifest.app_label(resources.as_ref());
    let launcher_activity = manifest.launcher_activity().map(|c| c.name.clone());
    let activities = manifest
        .activities
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let sha256 = sha256_hex(apk.raw_bytes());

    Ok(ManifestInfo {
        path: apk.source.clone(),
        sha256,
        package: manifest.package.clone(),
        version_code: manifest.version_code.unwrap_or(0).max(0) as u64,
        version_name: manifest.version_name.clone().unwrap_or_default(),
        min_sdk: manifest.min_sdk.unwrap_or(0),
        target_sdk: manifest.target_sdk.unwrap_or(0),
        label,
        launcher_activity,
        activities,
        native_abis: apk.native_abis(),
        debuggable: manifest.application.debuggable.unwrap_or(false),
    })
}

/// Resolve the merged static manifest facts of a base APK and its split APKs.
pub fn load_manifest_with_splits(
    base_path: &Path,
    split_paths: &[PathBuf],
) -> Result<ManifestInfo, BackendError> {
    load_manifest_with_splits_and_policy(base_path, split_paths, &raydo_apk::AbiPolicy::x86_64_only())
}

/// Resolve the merged static manifest facts of a base APK and its split APKs
/// under `policy`.
pub fn load_manifest_with_splits_and_policy(
    base_path: &Path,
    split_paths: &[PathBuf],
    policy: &raydo_apk::AbiPolicy,
) -> Result<ManifestInfo, BackendError> {
    if split_paths.is_empty() {
        return load_manifest_with_policy(base_path, policy);
    }
    let map_err = |e: raydo_apk::ApkError| BackendError::Error {
        code: ErrorCode::from_str_opt(e.code()).unwrap_or(ErrorCode::Internal),
        detail: e.message().to_string(),
    };
    let base = Apk::open(base_path).map_err(map_err)?;
    let manifest = base.manifest().map_err(map_err)?;
    let mut splits = Vec::with_capacity(split_paths.len());
    let mut split_manifests = Vec::with_capacity(split_paths.len());
    for split_path in split_paths {
        let split = Apk::open(split_path).map_err(map_err)?;
        let split_manifest = split.manifest().map_err(map_err)?;
        splits.push((split_path.clone(), split));
        split_manifests.push(split_manifest);
    }
    let mut all_opened = Vec::with_capacity(1 + splits.len());
    all_opened.push((base_path.to_path_buf(), &base, manifest.clone()));
    for ((path, split), split_manifest) in splits.iter().zip(split_manifests.iter()) {
        all_opened.push((path.clone(), split, split_manifest.clone()));
    }
    raydo_apk::splits::validate_opened_apks_with_policy(&all_opened, policy).map_err(map_err)?;
    let resources = base.resources().ok().flatten();
    let label = manifest.app_label(resources.as_ref());
    let mut launcher_activity = manifest.launcher_activity().map(|c| c.name.clone());
    let mut activities: Vec<String> = manifest.activities.iter().map(|c| c.name.clone()).collect();
    let mut abis: BTreeSet<String> = base.native_abis().into_iter().collect();
    for ((_, split), split_manifest) in splits.iter().zip(split_manifests.iter()) {
        if launcher_activity.is_none() {
            launcher_activity = split_manifest.launcher_activity().map(|c| c.name.clone());
        }
        for act in &split_manifest.activities {
            if !activities.iter().any(|existing| existing == &act.name) {
                activities.push(act.name.clone());
            }
        }
        abis.extend(split.native_abis());
    }
    let sha256 = sha256_hex(base.raw_bytes());
    Ok(ManifestInfo {
        path: base.source.clone(),
        sha256,
        package: manifest.package.clone(),
        version_code: manifest.version_code.unwrap_or(0).max(0) as u64,
        version_name: manifest.version_name.clone().unwrap_or_default(),
        min_sdk: manifest.min_sdk.unwrap_or(0),
        target_sdk: manifest.target_sdk.unwrap_or(0),
        label,
        launcher_activity,
        activities,
        native_abis: abis.into_iter().collect(),
        debuggable: manifest.application.debuggable.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/build/apps")
            .join(name)
    }

    #[test]
    fn hex_encoding_is_lowercase() {
        assert_eq!(to_hex(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hello_views_manifest_resolves() {
        let apk = fixture("hello-views.apk");
        if raydo_test_support::require_prereq(
            apk.is_file(),
            "hello_views_manifest_resolves",
            &format!(
                "{} is missing — run tools/build/build-apps.sh (or tools/build/build-fixtures.sh)",
                apk.display()
            ),
        )
        .is_none()
        {
            return;
        }
        let manifest = load_manifest(&apk).unwrap();
        assert_eq!(manifest.package, "dev.acos.fixtures.helloviews");
        assert_eq!(manifest.target_sdk, 34);
        assert!(manifest.declares_activity("dev.acos.fixtures.helloviews/.MainActivity"));
        assert!(!manifest.declares_activity("dev.acos.fixtures.helloviews/.Nope"));
        assert_eq!(manifest.sha256.len(), 64);
    }
}

//! Install an APK's native libraries into the per-run app lib dir.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use raydo_apk::{AbiGate, AbiPolicy, Apk};

use crate::error::{Result, ServiceError};

/// The x86_64 ABI this host executes natively.
pub const HOST_ABI: &str = raydo_apk::HOST_ABI;
/// Guest directory the x86_64 per-run app lib tree is bound at.
pub const GUEST_NATIVE_LIB_ROOT: &str = "/data/app-lib";
/// Guest x86_64 `ApplicationInfo.nativeLibraryDir`.
pub const GUEST_NATIVE_LIB_DIR: &str = "/data/app-lib/x86_64";
/// Aggregate ceiling for one APK's libraries.
pub const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

/// Outcome of installing one APK's native libraries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeLibInstall {
    /// The APK has no native code.
    None,
    /// Libraries were extracted into `dir` (a host path ending in `abi`).
    Installed {
        /// Selected package ABI (`x86_64` or `arm64-v8a`).
        abi: String,
        /// Guest instruction-set directory name (`x86_64` or `arm64`).
        isa: String,
        /// Host directory holding the extracted `.so` files.
        dir: PathBuf,
        /// File names, in the APK's deterministic order.
        libs: Vec<String>,
    },
    /// The APK has native code, but none for a supported ABI.
    UnsupportedAbi {
        /// ABIs the APK does carry, sorted.
        available: Vec<String>,
        /// A bounded `lib/<abi>/<name>` sample of what the APK does ship.
        sample: Vec<String>,
        /// The structured message including the missing capability when relevant.
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLibLayout {
    pub abi: String,
    pub primary_cpu_abi: Option<String>,
    pub isa: String,
    pub root_dir: String,
    pub native_dir: String,
}

impl NativeLibLayout {
    #[must_use]
    pub fn primary_x86_64() -> Self {
        Self {
            abi: HOST_ABI.to_string(),
            primary_cpu_abi: None,
            isa: instruction_set(HOST_ABI).to_string(),
            root_dir: GUEST_NATIVE_LIB_ROOT.to_string(),
            native_dir: GUEST_NATIVE_LIB_DIR.to_string(),
        }
    }

    #[must_use]
    pub fn primary(abi: &str) -> Self {
        if abi == raydo_apk::ARM64_ABI {
            let isa = instruction_set(abi).to_string();
            Self {
                abi: abi.to_string(),
                primary_cpu_abi: Some(abi.to_string()),
                root_dir: "/data/app-lib/lib".to_string(),
                native_dir: format!("/data/app-lib/lib/{isa}"),
                isa,
            }
        } else {
            let isa = instruction_set(abi).to_string();
            Self {
                abi: abi.to_string(),
                primary_cpu_abi: Some(abi.to_string()),
                root_dir: GUEST_NATIVE_LIB_ROOT.to_string(),
                native_dir: format!("{GUEST_NATIVE_LIB_ROOT}/{isa}"),
                isa,
            }
        }
    }

    #[must_use]
    pub fn extra(package: &str, abi: &str) -> Self {
        Self::extra_with_primary(package, abi, Some(abi.to_string()))
    }

    #[must_use]
    pub fn extra_no_native(package: &str) -> Self {
        Self::extra_with_primary(package, HOST_ABI, None)
    }

    fn extra_with_primary(package: &str, abi: &str, primary_cpu_abi: Option<String>) -> Self {
        let isa = instruction_set(abi).to_string();
        if abi == raydo_apk::ARM64_ABI {
            let root_dir = format!("/data/app-lib-extra/{package}/lib");
            Self {
                abi: abi.to_string(),
                primary_cpu_abi,
                isa: isa.clone(),
                native_dir: format!("{root_dir}/{isa}"),
                root_dir,
            }
        } else {
            let root_dir = format!("/data/app-lib-extra/{package}");
            Self {
                abi: abi.to_string(),
                primary_cpu_abi,
                isa: isa.clone(),
                native_dir: format!("{root_dir}/{isa}"),
                root_dir,
            }
        }
    }

    #[must_use]
    pub fn requires_isa(&self) -> bool {
        true
    }
}

/// Guest ISA directory name from an ABI (`VMRuntime.getInstructionSet`).
#[must_use]
pub fn instruction_set(abi: &str) -> &str {
    match abi {
        "arm64-v8a" => "arm64",
        "armeabi-v7a" | "armeabi" => "arm",
        "x86_64" => "x86_64",
        "x86" => "x86",
        "riscv64" => "riscv64",
        other => other,
    }
}

fn unsupported_message(
    scope: &str,
    policy: &AbiPolicy,
    available: &[String],
    sample: &[String],
) -> String {
    let supported = policy.supported_abis().join(", ");
    let mut message = format!(
        "{scope} has no native libraries for supported ABI list [{supported}]; available: [{}]",
        available.join(", ")
    );
    if let Some(missing) = policy.arm64_missing_component() {
        message.push_str(&format!("; arm64 translation unavailable: missing {missing}"));
    }
    if !sample.is_empty() {
        message.push_str(&format!("; sample: [{}]", sample.join(", ")));
    }
    message
}

/// Extract libraries under `dest_root/<abi>` with the x86_64-only policy.
pub fn install(apk_path: &Path, dest_root: &Path) -> Result<NativeLibInstall> {
    install_with_policy(apk_path, dest_root, &AbiPolicy::x86_64_only())
}

/// Extract libraries under `dest_root/<abi>` using `policy`'s ABI choice.
pub fn install_with_policy(
    apk_path: &Path,
    dest_root: &Path,
    policy: &AbiPolicy,
) -> Result<NativeLibInstall> {
    let apk = Apk::open(apk_path).map_err(|e| {
        ServiceError::Internal(format!("native libs: open {}: {e}", apk_path.display()))
    })?;
    install_from_with_policy(&apk, apk_path, dest_root, policy)
}

/// [`install`] for an already-open APK, x86_64-only policy.
pub fn install_from(apk: &Apk, apk_path: &Path, dest_root: &Path) -> Result<NativeLibInstall> {
    install_from_with_policy(apk, apk_path, dest_root, &AbiPolicy::x86_64_only())
}

/// [`install_with_policy`] for an already-open APK.
pub fn install_from_with_policy(
    apk: &Apk,
    apk_path: &Path,
    dest_root: &Path,
    policy: &AbiPolicy,
) -> Result<NativeLibInstall> {
    let abi = match apk.abi_gate_with(policy) {
        AbiGate::NoNative => return Ok(NativeLibInstall::None),
        AbiGate::Supported { abi } => abi,
        AbiGate::Unsupported {
            apk_abis,
            libs_sample,
        } => {
            let message = unsupported_message("APK", policy, &apk_abis, &libs_sample);
            return Ok(NativeLibInstall::UnsupportedAbi {
                available: apk_abis,
                sample: libs_sample,
                message,
            });
        }
    };
    let total: u64 = apk
        .native_libs
        .get(&abi)
        .map(|libs| libs.iter().map(|l| l.size).sum())
        .unwrap_or(0);
    if total > MAX_TOTAL_BYTES {
        return Err(ServiceError::Internal(format!(
            "native libs: APK declares {total} bytes for {abi}, over the {MAX_TOTAL_BYTES} byte cap"
        )));
    }
    let dir = dest_root.join(instruction_set(&abi));
    let extracted = apk.extract_native_libs(&abi, &dir).map_err(|e| {
        ServiceError::Internal(format!("native libs: extract {}: {e}", apk_path.display()))
    })?;
    Ok(NativeLibInstall::Installed {
        abi: abi.clone(),
        isa: instruction_set(&abi).to_string(),
        dir,
        libs: extracted.into_iter().map(|(name, _)| name).collect(),
    })
}

/// Extract package libraries under `dest_root/<abi>` with the x86_64-only policy.
pub fn install_package(
    base_apk: &Apk,
    base_path: &Path,
    splits: &[(PathBuf, &Apk)],
    dest_root: &Path,
) -> Result<NativeLibInstall> {
    install_package_with_policy(
        base_apk,
        base_path,
        splits,
        dest_root,
        &AbiPolicy::x86_64_only(),
    )
}

/// Extract package libraries under `dest_root/<abi>` using `policy`.
pub fn install_package_with_policy(
    base_apk: &Apk,
    base_path: &Path,
    splits: &[(PathBuf, &Apk)],
    dest_root: &Path,
    policy: &AbiPolicy,
) -> Result<NativeLibInstall> {
    if splits.is_empty() {
        return install_from_with_policy(base_apk, base_path, dest_root, policy);
    }
    let mut all_abis: BTreeSet<String> = BTreeSet::new();
    let mut sample: Vec<String> = Vec::new();

    for (_, apk) in std::iter::once((base_path, base_apk))
        .chain(splits.iter().map(|(p, a)| (p.as_path(), *a)))
    {
        for (abi, libs) in &apk.native_libs {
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
        return Ok(NativeLibInstall::None);
    }
    let available: Vec<String> = all_abis.into_iter().collect();
    let Some(abi) = policy.select(&available) else {
        let message = unsupported_message("package", policy, &available, &sample);
        return Ok(NativeLibInstall::UnsupportedAbi {
            available,
            sample,
            message,
        });
    };
    for (split_path, split_apk) in splits {
        let has_any = split_apk.native_libs.values().any(|libs| !libs.is_empty());
        if has_any && !split_apk.native_libs.contains_key(&abi) {
            let split_available: Vec<String> = split_apk
                .native_libs
                .iter()
                .filter(|(_, libs)| !libs.is_empty())
                .map(|(a, _)| a.clone())
                .collect();
            let split_sample: Vec<String> = split_apk
                .native_libs
                .iter()
                .flat_map(|(a, libs)| libs.iter().take(4).map(move |l| format!("lib/{a}/{}", l.name)))
                .take(8)
                .collect();
            let message = unsupported_message(
                &format!("split {}", split_path.display()),
                &AbiPolicy::from_parts(vec![abi.clone()], policy.arm64_missing_component().map(str::to_string)),
                &split_available,
                &split_sample,
            );
            return Ok(NativeLibInstall::UnsupportedAbi {
                available: split_available,
                sample: split_sample,
                message,
            });
        }
    }
    let total: u64 = std::iter::once((base_path, base_apk))
        .chain(splits.iter().map(|(p, a)| (p.as_path(), *a)))
        .filter_map(|(_, apk)| apk.native_libs.get(&abi))
        .flat_map(|libs| libs.iter())
        .map(|lib| lib.size)
        .sum();
    if total > MAX_TOTAL_BYTES {
        return Err(ServiceError::Internal(format!(
            "native libs: package declares {total} bytes for {abi}, over the {MAX_TOTAL_BYTES} byte cap"
        )));
    }

    let dir = dest_root.join(instruction_set(&abi));
    let mut libs = Vec::new();
    for (path, apk) in std::iter::once((base_path, base_apk))
        .chain(splits.iter().map(|(p, a)| (p.as_path(), *a)))
    {
        if apk.native_libs.get(&abi).is_none_or(Vec::is_empty) {
            continue;
        }
        let extracted = apk.extract_native_libs(&abi, &dir).map_err(|e| {
            ServiceError::Internal(format!("native libs: extract {}: {e}", path.display()))
        })?;
        libs.extend(extracted.into_iter().map(|(name, _)| name));
    }
    Ok(NativeLibInstall::Installed {
        abi: abi.clone(),
        isa: instruction_set(&abi).to_string(),
        dir,
        libs,
    })
}

/// [`install_package`] taking paths on disk via the shared open cache.
pub fn install_package_paths(
    base_path: &Path,
    split_paths: &[PathBuf],
    dest_root: &Path,
) -> Result<NativeLibInstall> {
    install_package_paths_with_policy(
        base_path,
        split_paths,
        dest_root,
        &AbiPolicy::x86_64_only(),
    )
}

/// [`install_package_with_policy`] taking paths on disk via the shared open cache.
pub fn install_package_paths_with_policy(
    base_path: &Path,
    split_paths: &[PathBuf],
    dest_root: &Path,
    policy: &AbiPolicy,
) -> Result<NativeLibInstall> {
    if split_paths.is_empty() {
        return install_with_policy(base_path, dest_root, policy);
    }
    let base_apk = crate::apk_facts::open_shared(base_path).map_err(|e| {
        ServiceError::Internal(format!("native libs: open {}: {e}", base_path.display()))
    })?;
    let mut opened = Vec::with_capacity(split_paths.len());
    for p in split_paths {
        let apk = crate::apk_facts::open_shared(p).map_err(|e| {
            ServiceError::Internal(format!("native libs: open {}: {e}", p.display()))
        })?;
        opened.push((p.clone(), apk));
    }
    let split_refs: Vec<(PathBuf, &Apk)> = opened
        .iter()
        .map(|(p, a)| (p.clone(), a.as_ref()))
        .collect();
    install_package_with_policy(&base_apk, base_path, &split_refs, dest_root, policy)
}

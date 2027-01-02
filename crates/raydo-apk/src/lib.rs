//! # raydo-apk
//!
//! APK ingest for Raydo: zip container indexing, DEX/native-lib/asset
//! discovery, binary `AndroidManifest.xml` (AXML) parsing, `resources.arsc`
//! parsing and signature-scheme detection.
//!
//! Design rules:
//! - no `unsafe`;
//! - no panics on malformed or fuzzed input — every failure is a structured
//!   [`ApkError`] with a stable [`ApkError::code`];
//! - signature detection is *detection only* and is explicitly labelled as not
//!   cryptographically verified.
//!
//! ```
//! # fn main() -> Result<(), raydo_apk::ApkError> {
//! let apk = raydo_apk::Apk::open("does-not-exist.apk");
//! assert!(apk.is_err());
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod binary;

pub mod apk;
pub mod arsc;
pub mod axml;
pub mod error;
pub mod manifest;
pub mod native;
pub mod signing;
pub mod splits;

pub use apk::{
    missing_arm64_component, AbiGate, AbiPolicy, Apk, ApkEntry, DexFile, NativeLib, ARM64_ABI,
    HOST_ABI, NDK_TRANSLATION_PROXIES,
};
pub use arsc::{Config, ResValue, ResourceEntry, ResourcePackage, ResourceTable, TypeSpec};
pub use axml::{TypedValue, XmlAttribute, XmlDocument, XmlNode};
pub use error::{ApkError, Result};
pub use manifest::{
    validate_package_name, validate_split_name, ApplicationInfo, Component, ComponentKind,
    IntentData, IntentFilter, Manifest, UsesFeature, UsesPermission,
};
pub use native::{missing_native_libs, NativeLibWarning, NATIVE_LIB_MISSING, SYSTEM_LIBS};
pub use signing::SigningInfo;
pub use splits::{
    build_split_dependencies, is_archive_path, resolve_package_inputs, validate_opened_apks,
    validate_opened_apks_with_policy, validate_package_apks, validate_package_apks_with_policy,
    PackageApks, ResolvedPackageApks, SplitChoice, SplitInfo, SplitSelector,
};

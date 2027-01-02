//! Optional in-process `gms` module: synthetic `com.google.android.gms` package
//! lifecycle and the scripted `fcm` surface (v0.10.0 G1/G2b/G3).
//!
//! The module installs the unsigned synthetic package, its SEND permission and
//! the exported FCM service record. It answers scripted `IMessenger` token and
//! acknowledgement requests, delivers data-only RECEIVE pushes through the
//! protected broadcast path, and exposes `status`, `set_token` and `push`. The
//! opt-in `microg` profile selects and stages the stock microG Services and
//! Companion APK pair and verifies their identities before activation.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use raydo_apk::axml::TypedValue;
use raydo_apk::Apk;
use raydo_parcel::Parcel;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::ams::{BroadcastSender, Extra, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::permissions::PERMISSION_GRANTED;
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass,
};
use crate::parcelable;
use crate::pms::PmsState;
use crate::value::{Bundle, Value as WireValue};

pub const MODULE_ID: &str = "gms";
pub const SYNTHETIC_PACKAGE: &str = "com.google.android.gms";
pub const VENDING_PACKAGE: &str = "com.android.vending";
pub const SEND_PERMISSION: &str = "com.google.android.c2dm.permission.SEND";
pub const ACTION_C2DM_RECEIVE: &str = "com.google.android.c2dm.intent.RECEIVE";
pub const ACTION_C2DM_REGISTER: &str = "com.google.android.c2dm.intent.REGISTER";
pub const MESSENGER_DESCRIPTOR: &str = "android.os.IMessenger";
/// Transaction code of the oneway `IMessenger.send(Message)` AIDL method.
pub const IMESSENGER_SEND: u32 = 1;
/// Two-way FCM registration request (`Message.what`).
pub const WHAT_TOKEN_REQUEST: i32 = 1;
/// Delivery acknowledgement request (`Message.what`).
pub const WHAT_ACK_REQUEST: i32 = 2;
/// FCM error returned when no token, delete or topic behaviour is configured.
pub const ERROR_SERVICE_NOT_AVAILABLE: &str = "SERVICE_NOT_AVAILABLE";
pub const FCM_SERVICE: &str = "com.google.android.gms.fcm.RaydoFcmService";
pub const GMS_VERSION_CODE: i32 = 230_000_000;
pub const GMS_VERSION_NAME: &str = "23.0.0";
pub const GMS_TARGET_SDK: u32 = 34;
pub const MAX_TOKEN_BYTES: usize = 4096;
pub const MAX_PUSH_DATA_BYTES: usize = 4096;
pub const MAX_PUSH_FROM_BYTES: usize = 256;
pub const MAX_PUSH_ID_BYTES: usize = 256;
pub const MAX_PENDING_ACKS: usize = 64;
const DEFAULT_PUSH_FROM: &str = "raydo-scripted";
const RESERVED_PUSH_KEYS: &[&str] = &[
    "message_id",
    "from",
    "message_type",
    "collapse_key",
    "rawData",
    "wrapped_intent",
    "pending_intent",
];

static NEXT_MESSAGE_ID: AtomicU64 = AtomicU64::new(1);

pub const MICROG_FIDELITY_LABEL: &str = "gms:microg+spoofed-signature";
pub const MICROG_LOCATION_PERMISSIONS: [&str; 3] = [
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_BACKGROUND_LOCATION",
];
pub const MICROG_BROKER_APPOPS_PERMISSION: &str =
    "android.permission.UPDATE_APP_OPS_STATS";
pub const MICROG_SIGNATURE_SHA1: &str = "38918a453d07199354f8b19af05ec6562ced5788";
pub const MICROG_SIGNATURE_SHA256: &str =
    "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83";
pub const MICROG_RELEASE_SIGNER_SHA256: &str =
    "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";
pub const MICROG_GMS_VERSION_CODE: i32 = 252_432_036;
pub const MICROG_VENDING_VERSION_CODE: i32 = 84_022_636;
pub const MICROG_FAKE_SIGNATURE_DER: &[u8] = &[
    0x30, 0x82, 0x04, 0x43, 0x30, 0x82, 0x03, 0x2b, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x09, 0x00,
    0xc2, 0xe0, 0x87, 0x46, 0x64, 0x4a, 0x30, 0x8d, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86,
    0xf7, 0x0d, 0x01, 0x01, 0x04, 0x05, 0x00, 0x30, 0x74, 0x31, 0x0b, 0x30, 0x09, 0x06, 0x03, 0x55,
    0x04, 0x06, 0x13, 0x02, 0x55, 0x53, 0x31, 0x13, 0x30, 0x11, 0x06, 0x03, 0x55, 0x04, 0x08, 0x13,
    0x0a, 0x43, 0x61, 0x6c, 0x69, 0x66, 0x6f, 0x72, 0x6e, 0x69, 0x61, 0x31, 0x16, 0x30, 0x14, 0x06,
    0x03, 0x55, 0x04, 0x07, 0x13, 0x0d, 0x4d, 0x6f, 0x75, 0x6e, 0x74, 0x61, 0x69, 0x6e, 0x20, 0x56,
    0x69, 0x65, 0x77, 0x31, 0x14, 0x30, 0x12, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0b, 0x47, 0x6f,
    0x6f, 0x67, 0x6c, 0x65, 0x20, 0x49, 0x6e, 0x63, 0x2e, 0x31, 0x10, 0x30, 0x0e, 0x06, 0x03, 0x55,
    0x04, 0x0b, 0x13, 0x07, 0x41, 0x6e, 0x64, 0x72, 0x6f, 0x69, 0x64, 0x31, 0x10, 0x30, 0x0e, 0x06,
    0x03, 0x55, 0x04, 0x03, 0x13, 0x07, 0x41, 0x6e, 0x64, 0x72, 0x6f, 0x69, 0x64, 0x30, 0x1e, 0x17,
    0x0d, 0x30, 0x38, 0x30, 0x38, 0x32, 0x31, 0x32, 0x33, 0x31, 0x33, 0x33, 0x34, 0x5a, 0x17, 0x0d,
    0x33, 0x36, 0x30, 0x31, 0x30, 0x37, 0x32, 0x33, 0x31, 0x33, 0x33, 0x34, 0x5a, 0x30, 0x74, 0x31,
    0x0b, 0x30, 0x09, 0x06, 0x03, 0x55, 0x04, 0x06, 0x13, 0x02, 0x55, 0x53, 0x31, 0x13, 0x30, 0x11,
    0x06, 0x03, 0x55, 0x04, 0x08, 0x13, 0x0a, 0x43, 0x61, 0x6c, 0x69, 0x66, 0x6f, 0x72, 0x6e, 0x69,
    0x61, 0x31, 0x16, 0x30, 0x14, 0x06, 0x03, 0x55, 0x04, 0x07, 0x13, 0x0d, 0x4d, 0x6f, 0x75, 0x6e,
    0x74, 0x61, 0x69, 0x6e, 0x20, 0x56, 0x69, 0x65, 0x77, 0x31, 0x14, 0x30, 0x12, 0x06, 0x03, 0x55,
    0x04, 0x0a, 0x13, 0x0b, 0x47, 0x6f, 0x6f, 0x67, 0x6c, 0x65, 0x20, 0x49, 0x6e, 0x63, 0x2e, 0x31,
    0x10, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x04, 0x0b, 0x13, 0x07, 0x41, 0x6e, 0x64, 0x72, 0x6f, 0x69,
    0x64, 0x31, 0x10, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x04, 0x03, 0x13, 0x07, 0x41, 0x6e, 0x64, 0x72,
    0x6f, 0x69, 0x64, 0x30, 0x82, 0x01, 0x20, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7,
    0x0d, 0x01, 0x01, 0x01, 0x05, 0x00, 0x03, 0x82, 0x01, 0x0d, 0x00, 0x30, 0x82, 0x01, 0x08, 0x02,
    0x82, 0x01, 0x01, 0x00, 0xab, 0x56, 0x2e, 0x00, 0xd8, 0x3b, 0xa2, 0x08, 0xae, 0x0a, 0x96, 0x6f,
    0x12, 0x4e, 0x29, 0xda, 0x11, 0xf2, 0xab, 0x56, 0xd0, 0x8f, 0x58, 0xe2, 0xcc, 0xa9, 0x13, 0x03,
    0xe9, 0xb7, 0x54, 0xd3, 0x72, 0xf6, 0x40, 0xa7, 0x1b, 0x1d, 0xcb, 0x13, 0x09, 0x67, 0x62, 0x4e,
    0x46, 0x56, 0xa7, 0x77, 0x6a, 0x92, 0x19, 0x3d, 0xb2, 0xe5, 0xbf, 0xb7, 0x24, 0xa9, 0x1e, 0x77,
    0x18, 0x8b, 0x0e, 0x6a, 0x47, 0xa4, 0x3b, 0x33, 0xd9, 0x60, 0x9b, 0x77, 0x18, 0x31, 0x45, 0xcc,
    0xdf, 0x7b, 0x2e, 0x58, 0x66, 0x74, 0xc9, 0xe1, 0x56, 0x5b, 0x1f, 0x4c, 0x6a, 0x59, 0x55, 0xbf,
    0xf2, 0x51, 0xa6, 0x3d, 0xab, 0xf9, 0xc5, 0x5c, 0x27, 0x22, 0x22, 0x52, 0xe8, 0x75, 0xe4, 0xf8,
    0x15, 0x4a, 0x64, 0x5f, 0x89, 0x71, 0x68, 0xc0, 0xb1, 0xbf, 0xc6, 0x12, 0xea, 0xbf, 0x78, 0x57,
    0x69, 0xbb, 0x34, 0xaa, 0x79, 0x84, 0xdc, 0x7e, 0x2e, 0xa2, 0x76, 0x4c, 0xae, 0x83, 0x07, 0xd8,
    0xc1, 0x71, 0x54, 0xd7, 0xee, 0x5f, 0x64, 0xa5, 0x1a, 0x44, 0xa6, 0x02, 0xc2, 0x49, 0x05, 0x41,
    0x57, 0xdc, 0x02, 0xcd, 0x5f, 0x5c, 0x0e, 0x55, 0xfb, 0xef, 0x85, 0x19, 0xfb, 0xe3, 0x27, 0xf0,
    0xb1, 0x51, 0x16, 0x92, 0xc5, 0xa0, 0x6f, 0x19, 0xd1, 0x83, 0x85, 0xf5, 0xc4, 0xdb, 0xc2, 0xd6,
    0xb9, 0x3f, 0x68, 0xcc, 0x29, 0x79, 0xc7, 0x0e, 0x18, 0xab, 0x93, 0x86, 0x6b, 0x3b, 0xd5, 0xdb,
    0x89, 0x99, 0x55, 0x2a, 0x0e, 0x3b, 0x4c, 0x99, 0xdf, 0x58, 0xfb, 0x91, 0x8b, 0xed, 0xc1, 0x82,
    0xba, 0x35, 0xe0, 0x03, 0xc1, 0xb4, 0xb1, 0x0d, 0xd2, 0x44, 0xa8, 0xee, 0x24, 0xff, 0xfd, 0x33,
    0x38, 0x72, 0xab, 0x52, 0x21, 0x98, 0x5e, 0xda, 0xb0, 0xfc, 0x0d, 0x0b, 0x14, 0x5b, 0x6a, 0xa1,
    0x92, 0x85, 0x8e, 0x79, 0x02, 0x01, 0x03, 0xa3, 0x81, 0xd9, 0x30, 0x81, 0xd6, 0x30, 0x1d, 0x06,
    0x03, 0x55, 0x1d, 0x0e, 0x04, 0x16, 0x04, 0x14, 0xc7, 0x7d, 0x8c, 0xc2, 0x21, 0x17, 0x56, 0x25,
    0x9a, 0x7f, 0xd3, 0x82, 0xdf, 0x6b, 0xe3, 0x98, 0xe4, 0xd7, 0x86, 0xa5, 0x30, 0x81, 0xa6, 0x06,
    0x03, 0x55, 0x1d, 0x23, 0x04, 0x81, 0x9e, 0x30, 0x81, 0x9b, 0x80, 0x14, 0xc7, 0x7d, 0x8c, 0xc2,
    0x21, 0x17, 0x56, 0x25, 0x9a, 0x7f, 0xd3, 0x82, 0xdf, 0x6b, 0xe3, 0x98, 0xe4, 0xd7, 0x86, 0xa5,
    0xa1, 0x78, 0xa4, 0x76, 0x30, 0x74, 0x31, 0x0b, 0x30, 0x09, 0x06, 0x03, 0x55, 0x04, 0x06, 0x13,
    0x02, 0x55, 0x53, 0x31, 0x13, 0x30, 0x11, 0x06, 0x03, 0x55, 0x04, 0x08, 0x13, 0x0a, 0x43, 0x61,
    0x6c, 0x69, 0x66, 0x6f, 0x72, 0x6e, 0x69, 0x61, 0x31, 0x16, 0x30, 0x14, 0x06, 0x03, 0x55, 0x04,
    0x07, 0x13, 0x0d, 0x4d, 0x6f, 0x75, 0x6e, 0x74, 0x61, 0x69, 0x6e, 0x20, 0x56, 0x69, 0x65, 0x77,
    0x31, 0x14, 0x30, 0x12, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0b, 0x47, 0x6f, 0x6f, 0x67, 0x6c,
    0x65, 0x20, 0x49, 0x6e, 0x63, 0x2e, 0x31, 0x10, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x04, 0x0b, 0x13,
    0x07, 0x41, 0x6e, 0x64, 0x72, 0x6f, 0x69, 0x64, 0x31, 0x10, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x04,
    0x03, 0x13, 0x07, 0x41, 0x6e, 0x64, 0x72, 0x6f, 0x69, 0x64, 0x82, 0x09, 0x00, 0xc2, 0xe0, 0x87,
    0x46, 0x64, 0x4a, 0x30, 0x8d, 0x30, 0x0c, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x04, 0x05, 0x30, 0x03,
    0x01, 0x01, 0xff, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x04,
    0x05, 0x00, 0x03, 0x82, 0x01, 0x01, 0x00, 0x6d, 0xd2, 0x52, 0xce, 0xef, 0x85, 0x30, 0x2c, 0x36,
    0x0a, 0xaa, 0xce, 0x93, 0x9b, 0xcf, 0xf2, 0xcc, 0xa9, 0x04, 0xbb, 0x5d, 0x7a, 0x16, 0x61, 0xf8,
    0xae, 0x46, 0xb2, 0x99, 0x42, 0x04, 0xd0, 0xff, 0x4a, 0x68, 0xc7, 0xed, 0x1a, 0x53, 0x1e, 0xc4,
    0x59, 0x5a, 0x62, 0x3c, 0xe6, 0x07, 0x63, 0xb1, 0x67, 0x29, 0x7a, 0x7a, 0xe3, 0x57, 0x12, 0xc4,
    0x07, 0xf2, 0x08, 0xf0, 0xcb, 0x10, 0x94, 0x29, 0x12, 0x4d, 0x7b, 0x10, 0x62, 0x19, 0xc0, 0x84,
    0xca, 0x3e, 0xb3, 0xf9, 0xad, 0x5f, 0xb8, 0x71, 0xef, 0x92, 0x26, 0x9a, 0x8b, 0xe2, 0x8b, 0xf1,
    0x6d, 0x44, 0xc8, 0xd9, 0xa0, 0x8e, 0x6c, 0xb2, 0xf0, 0x05, 0xbb, 0x3f, 0xe2, 0xcb, 0x96, 0x44,
    0x7e, 0x86, 0x8e, 0x73, 0x10, 0x76, 0xad, 0x45, 0xb3, 0x3f, 0x60, 0x09, 0xea, 0x19, 0xc1, 0x61,
    0xe6, 0x26, 0x41, 0xaa, 0x99, 0x27, 0x1d, 0xfd, 0x52, 0x28, 0xc5, 0xc5, 0x87, 0x87, 0x5d, 0xdb,
    0x7f, 0x45, 0x27, 0x58, 0xd6, 0x61, 0xf6, 0xcc, 0x0c, 0xcc, 0xb7, 0x35, 0x2e, 0x42, 0x4c, 0xc4,
    0x36, 0x5c, 0x52, 0x35, 0x32, 0xf7, 0x32, 0x51, 0x37, 0x59, 0x3c, 0x4a, 0xe3, 0x41, 0xf4, 0xdb,
    0x41, 0xed, 0xda, 0x0d, 0x0b, 0x10, 0x71, 0xa7, 0xc4, 0x40, 0xf0, 0xfe, 0x9e, 0xa0, 0x1c, 0xb6,
    0x27, 0xca, 0x67, 0x43, 0x69, 0xd0, 0x84, 0xbd, 0x2f, 0xd9, 0x11, 0xff, 0x06, 0xcd, 0xbf, 0x2c,
    0xfa, 0x10, 0xdc, 0x0f, 0x89, 0x3a, 0xe3, 0x57, 0x62, 0x91, 0x90, 0x48, 0xc7, 0xef, 0xc6, 0x4c,
    0x71, 0x44, 0x17, 0x83, 0x42, 0xf7, 0x05, 0x81, 0xc9, 0xde, 0x57, 0x3a, 0xf5, 0x5b, 0x39, 0x0d,
    0xd7, 0xfd, 0xb9, 0x41, 0x86, 0x31, 0x89, 0x5d, 0x5f, 0x75, 0x9f, 0x30, 0x11, 0x26, 0x87, 0xff,
    0x62, 0x14, 0x10, 0xc0, 0x69, 0x30, 0x8a,
];

/// The verified identity of one staged microG APK.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrogApkIdentity {
    pub package: String,
    pub version_code: i32,
    pub file_sha256: [u8; 32],
    pub signer_sha256: [u8; 32],
    pub location_permissions: Vec<String>,
    pub broker_permissions: Vec<String>,
}

impl MicrogApkIdentity {
    #[must_use]
    pub fn file_sha256_hex(&self) -> String {
        hex_encode(&self.file_sha256)
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let trimmed = text.trim();
    if trimmed.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[must_use]
pub fn is_microg_location_permission(permission: &str) -> bool {
    MICROG_LOCATION_PERMISSIONS.contains(&permission)
}

/// Permissions a verified active microG package may receive through the
/// microG verification path. Only `com.google.android.gms` gets the narrow
/// AppOps broker authority, and only when its manifest declares it.
#[must_use]
pub fn is_microg_verified_permission(package: &str, permission: &str) -> bool {
    is_microg_location_permission(permission)
        || (package == SYNTHETIC_PACKAGE && permission == MICROG_BROKER_APPOPS_PERMISSION)
}

#[must_use]
pub fn microg_min_version_code(package: &str) -> Option<i32> {
    match package {
        SYNTHETIC_PACKAGE => Some(MICROG_GMS_VERSION_CODE),
        VENDING_PACKAGE => Some(MICROG_VENDING_VERSION_CODE),
        _ => None,
    }
}

fn microg_error(detail: impl Into<String>) -> ServiceError {
    rejected(detail.into())
}

fn fake_signature_metadata(apk: &Apk) -> std::result::Result<Vec<u8>, String> {
    let document = apk
        .manifest_dom()
        .map_err(|error| format!("manifest DOM: {error}"))?;
    let application = document
        .root
        .children_named("application")
        .next()
        .ok_or_else(|| "manifest has no application element".to_string())?;
    let mut entries = application
        .children_named("meta-data")
        .filter(|node| {
            node.attribute("name").and_then(|attr| match &attr.value {
                TypedValue::String(text) => Some(text.as_str()),
                _ => attr.raw_value.as_deref(),
            }) == Some("fake-signature")
        });
    let entry = entries
        .next()
        .ok_or_else(|| "manifest has no fake-signature meta-data".to_string())?;
    if entries.next().is_some() {
        return Err("manifest has multiple fake-signature meta-data entries".to_string());
    }
    let value_attr = entry
        .attribute("value")
        .ok_or_else(|| "fake-signature meta-data has no value".to_string())?;
    let resolved = match &value_attr.value {
        TypedValue::Reference(id) => {
            let resources = apk
                .resources()
                .map_err(|error| format!("resources.arsc: {error}"))?
                .ok_or_else(|| "fake-signature references resources but APK has no resources.arsc".to_string())?;
            resources
                .resolve_string(*id)
                .ok_or_else(|| format!("fake-signature resource @{id:#010x} does not resolve to a string"))?
        }
        TypedValue::String(text) => text.clone(),
        other => {
            return Err(format!(
                "fake-signature meta-data value is {}, not a string reference",
                other.display()
            ));
        }
    };
    let decoded = hex_decode(&resolved)
        .ok_or_else(|| "fake-signature meta-data is not valid hex".to_string())?;
    if approved_microg_fake_signature_der() != Some(decoded.as_slice()) {
        return Err(format!(
            "fake-signature meta-data DER ({} bytes, sha256 {}) does not match approved Google DER",
            decoded.len(),
            hex_encode(&Sha256::digest(&decoded))
        ));
    }
    Ok(decoded)
}

/// Verify one opened APK against the pinned microG package, release signer,
/// version floor and fake-signature metadata.
pub fn verify_microg_opened_apk(
    apk: &Apk,
    expected_package: &str,
) -> std::result::Result<MicrogApkIdentity, String> {
    let manifest = apk
        .manifest()
        .map_err(|error| format!("manifest: {error}"))?;
    if manifest.package != expected_package {
        return Err(format!(
            "APK package {} does not match expected microG package {expected_package}",
            manifest.package
        ));
    }
    let version_code = manifest.version_code.unwrap_or(0);
    let minimum = microg_min_version_code(expected_package)
        .ok_or_else(|| format!("unknown microG package {expected_package}"))?;
    if version_code < i64::from(minimum) {
        return Err(format!(
            "microG APK {expected_package} versionCode {version_code} is older than pinned release {minimum} (rollback rejected)"
        ));
    }
    fake_signature_metadata(apk)?;
    let target_sdk = manifest.target_sdk.or(manifest.min_sdk).unwrap_or(0);
    let verified = crate::apk_verify::verify_apk(apk, target_sdk)?;
    if verified.scheme == crate::apk_verify::SignatureScheme::V1 {
        return Err("microG APK must use APK Signature Scheme v2 or newer".to_string());
    }
    if verified.signers.len() != 1 {
        return Err(format!(
            "microG APK must have exactly one signer, found {}",
            verified.signers.len()
        ));
    }
    let leaf_cert = &verified.signers[0];
    let signer_digest: [u8; 32] = Sha256::digest(leaf_cert).into();
    let signer_hex = hex_encode(&signer_digest);
    if signer_hex != MICROG_RELEASE_SIGNER_SHA256 {
        return Err(format!(
            "microG APK {expected_package} signer certificate SHA-256 {signer_hex} does not match pinned release signer {MICROG_RELEASE_SIGNER_SHA256}"
        ));
    }
    let location_permissions = manifest
        .uses_permissions
        .iter()
        .map(|permission| permission.name.clone())
        .filter(|permission| is_microg_location_permission(permission))
        .collect::<Vec<_>>();
    let broker_permissions = if expected_package == SYNTHETIC_PACKAGE {
        manifest
            .uses_permissions
            .iter()
            .map(|permission| permission.name.clone())
            .filter(|permission| permission == MICROG_BROKER_APPOPS_PERMISSION)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let file_sha256: [u8; 32] = Sha256::digest(apk.raw_bytes()).into();
    Ok(MicrogApkIdentity {
        package: expected_package.to_string(),
        version_code: version_code as i32,
        file_sha256,
        signer_sha256: signer_digest,
        location_permissions,
        broker_permissions,
    })
}

fn inspect_microg_apk(path: &Path, expected_package: &str) -> std::result::Result<MicrogApkIdentity, String> {
    if !path.is_file() {
        return Err(format!(
            "missing staged microG APK {expected_package} at {}; run tools/gms/fetch-microg.sh",
            path.display()
        ));
    }
    let apk = Apk::open(path)
        .map_err(|error| format!("open microG APK {}: {error}", path.display()))?;
    verify_microg_opened_apk(&apk, expected_package)
}

#[must_use]
pub fn is_microg_package(package: &str) -> bool {
    package == SYNTHETIC_PACKAGE || package == VENDING_PACKAGE
}

#[must_use]
pub fn is_microg_release_signer(signer_sha256: &[u8; 32]) -> bool {
    hex_encode(signer_sha256) == MICROG_RELEASE_SIGNER_SHA256
}

/// The approved mock Google certificate DER, returned only if its pinned
/// SHA-256 matches the published constant.
#[must_use]
pub fn approved_microg_fake_signature_der() -> Option<&'static [u8]> {
    static APPROVED: OnceLock<bool> = OnceLock::new();
    let approved = *APPROVED.get_or_init(|| {
        hex_encode(&Sha256::digest(MICROG_FAKE_SIGNATURE_DER)) == MICROG_SIGNATURE_SHA256
    });
    approved.then_some(MICROG_FAKE_SIGNATURE_DER)
}

#[must_use]
pub fn microg_cache_dir() -> PathBuf {
    if let Some(cache) = std::env::var_os("RAYDO_CACHE") {
        if !cache.is_empty() {
            return PathBuf::from(cache).join(".cache/microg");
        }
    }
    crate::workspace_path(".cache/microg").unwrap_or_else(|| PathBuf::from(".cache/microg"))
}

fn microg_apk_path_in(dir: &std::path::Path, package: &str) -> PathBuf {
    let prefix = format!("{package}-");
    let mut best: Option<(u64, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            let Some(version) = rest.strip_suffix(".apk") else {
                continue;
            };
            let Ok(version) = version.parse::<u64>() else {
                continue;
            };
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|(best_version, _)| version > *best_version)
            {
                best = Some((version, path));
            }
        }
    }
    best.map(|(_, path)| path)
        .unwrap_or_else(|| dir.join(format!("{package}.apk")))
}

fn microg_apk_path(package: &str) -> PathBuf {
    microg_apk_path_in(&microg_cache_dir(), package)
}

#[must_use]
pub fn system_app_apk(module: &str, app: &str, _config: &ModuleConfig) -> Option<PathBuf> {
    (module == MODULE_ID && is_microg_package(app)).then(|| microg_apk_path(app))
}

const BROADCASTS: &[&str] = &[ACTION_C2DM_RECEIVE];

const CONTROL_OPS: [ControlOp; 3] = [
    ControlOp {
        name: "status",
        args: "none — synthetic gms package, service, fcm token_set, counters and spoofed_signature",
    },
    ControlOp {
        name: "set_token",
        args: "{token: string} — scripted only; updates the FCM token and returns status",
    },
    ControlOp {
        name: "push",
        args: "{data:{string:string}, from?:string, message_id?:string} — scripted only; queues a data-only RECEIVE push and returns {matched,package,message_id}",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "0.1.0",
        summary: "optional Play services backend: synthetic unsigned com.google.android.gms \
                  package (versionCode 230000000, targetSdk 34), SEND permission reservation and \
                  exported RaydoFcmService with scripted FCM tokens/acks/push (stub/scripted); \
                  the opt-in microg profile verifies the stock microG Services and Companion APK \
                  pair against the pinned release signer and fake-signature metadata before \
                  activation",
        services: &[],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: BROADCASTS,
        windows: &[],
        system_apps: &[SYNTHETIC_PACKAGE, VENDING_PACKAGE],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Stub, Profile::Scripted, Profile::Microg],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// Build the synthetic `com.google.android.gms` manifest.
#[must_use]
pub fn synthetic_manifest() -> raydo_apk::manifest::Manifest {
    raydo_apk::manifest::Manifest {
        package: SYNTHETIC_PACKAGE.to_string(),
        version_code: Some(i64::from(GMS_VERSION_CODE)),
        version_code_major: None,
        version_name: Some(GMS_VERSION_NAME.to_string()),
        min_sdk: None,
        target_sdk: Some(GMS_TARGET_SDK),
        max_sdk: None,
        compile_sdk: None,
        uses_permissions: vec![raydo_apk::manifest::UsesPermission {
            name: SEND_PERMISSION.to_string(),
            max_sdk: None,
        }],
        uses_features: Vec::new(),
        uses_libraries: Vec::new(),
        uses_native_libraries: Vec::new(),
        instrumentations: Vec::new(),
        permissions: vec![raydo_apk::manifest::DeclaredPermission {
            name: SEND_PERMISSION.to_string(),
            label: None,
            description: None,
            group: None,
            protection_level: Some("normal".to_string()),
            background_permission: None,
        }],
        protected_broadcasts: Vec::new(),
        application: raydo_apk::manifest::ApplicationInfo {
            enabled: Some(true),
            ..raydo_apk::manifest::ApplicationInfo::default()
        },
        activities: Vec::new(),
        services: vec![raydo_apk::manifest::Component {
            kind: raydo_apk::manifest::ComponentKind::Service,
            name: FCM_SERVICE.to_string(),
            authorities: Vec::new(),
            exported: Some(true),
            launch_mode: None,
            process: None,
            isolated_process: None,
            permission: None,
            read_permission: None,
            write_permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            theme: None,
            intent_filters: vec![raydo_apk::manifest::IntentFilter {
                actions: vec![ACTION_C2DM_REGISTER.to_string()],
                categories: Vec::new(),
                data: Vec::new(),
                priority: 0,
            }],
            target_activity: None,
            enabled: Some(true),
            meta_data: Vec::new(),
            resizeable_activity: None,
            no_history: None,
            exclude_from_recents: None,
            document_launch_mode: None,
            lock_task_mode: None,
            max_recents: None,
            auto_remove_from_recents: None,
            supports_picture_in_picture: None,
            config_changes: None,
            soft_input_mode: None,
            screen_orientation: None,
            task_affinity: None,
            parent_activity_name: None,
            split_name: None,
            attribution_tags: None,
        }],
        receivers: Vec::new(),
        providers: Vec::new(),
        ..raydo_apk::manifest::Manifest::default()
    }
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_token(field: &str, text: &str) -> Result<()> {
    if text.is_empty() {
        return Err(rejected(format!("{field} must not be empty")));
    }
    if text.len() > MAX_TOKEN_BYTES {
        return Err(rejected(format!(
            "{field} exceeds {MAX_TOKEN_BYTES} UTF-8 bytes"
        )));
    }
    Ok(())
}

fn parse_config(config: &ModuleConfig) -> Result<Option<String>> {
    let value = config.to_json();
    let map = match &value {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        other => {
            return Err(rejected(format!(
                "config must be an object, got {}",
                json_type(other)
            )));
        }
    };
    let mut token = None;
    for (key, value) in map {
        if key != "fcm" {
            return Err(rejected(format!(
                "unknown config key {key:?}; accepted key: fcm"
            )));
        }
        let Value::Object(fcm) = value else {
            return Err(rejected(format!(
                "fcm config must be an object, got {}",
                json_type(value)
            )));
        };
        for (fcm_key, fcm_value) in fcm {
            if fcm_key != "token" {
                return Err(rejected(format!(
                    "unknown fcm config key {fcm_key:?}; accepted key: token"
                )));
            }
            let Value::String(text) = fcm_value else {
                return Err(rejected(format!(
                    "fcm.token must be a string, got {}",
                    json_type(fcm_value)
                )));
            };
            validate_token("fcm.token", text)?;
            token = Some(text.clone());
        }
    }
    Ok(token)
}

/// Validate a `gms` module config for `profile` without leaking token values.
///
/// `stub`/`scripted` accept the optional `fcm.token` config. `microg` has no
/// scripted FCM config: any non-empty config (including an empty `fcm` object)
/// is refused before launch staging or attach.
pub fn validate_config(profile: Profile, config: &ModuleConfig) -> Result<Option<String>> {
    let token = parse_config(config)?;
    if profile == Profile::Microg && (!config.is_empty() || token.is_some()) {
        return Err(rejected(
            "profile microg has no FCM token or module config; remove the fcm config",
        ));
    }
    Ok(token)
}

fn parse_set_token_args(args: &Value) -> Result<String> {
    let Value::Object(map) = args else {
        return Err(rejected(format!(
            "set_token requires an object with token, got {}",
            json_type(args)
        )));
    };
    for key in map.keys() {
        if key != "token" {
            return Err(rejected(format!(
                "unknown set_token argument {key:?}; accepted key: token"
            )));
        }
    }
    let Some(value) = map.get("token") else {
        return Err(rejected("set_token requires token"));
    };
    let Value::String(text) = value else {
        return Err(rejected(format!(
            "set_token token must be a string, got {}",
            json_type(value)
        )));
    };
    validate_token("token", text)?;
    Ok(text.clone())
}

fn ensure_empty_args(op: &str, args: &Value) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let keys: Vec<&str> = map.keys().map(String::as_str).collect();
            Err(rejected(format!(
                "{op} takes no arguments, got unexpected keys: {keys:?}"
            )))
        }
        other => Err(rejected(format!(
            "{op} takes no arguments, got {}",
            json_type(other)
        ))),
    }
}

fn bundle_entry<'a>(bundle: &'a Bundle, key: &str) -> Option<&'a Bundle> {
    match bundle.get(key) {
        Some(WireValue::Bundle(Some(nested))) => Some(nested),
        _ => None,
    }
}

fn string_entry<'a>(bundle: &'a Bundle, key: &str) -> Option<&'a str> {
    match bundle.get(key) {
        Some(WireValue::Str(Some(text))) => Some(text),
        _ => None,
    }
}

fn bool_entry(bundle: &Bundle, key: &str) -> Option<bool> {
    match bundle.get(key) {
        Some(WireValue::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn is_reserved_push_key(key: &str) -> bool {
    key.starts_with("google.")
        || key.starts_with("gcm.")
        || RESERVED_PUSH_KEYS.contains(&key)
}

fn parse_push_text(field: &str, value: &Value, max_bytes: usize) -> Result<String> {
    let Value::String(text) = value else {
        return Err(rejected(format!(
            "push {field} must be a string, got {}",
            json_type(value)
        )));
    };
    if text.is_empty() {
        return Err(rejected(format!("push {field} must not be empty")));
    }
    if text.len() > max_bytes {
        return Err(rejected(format!(
            "push {field} exceeds {max_bytes} UTF-8 bytes"
        )));
    }
    Ok(text.clone())
}

#[derive(Debug)]
struct PushRequest {
    data: BTreeMap<String, String>,
    from: String,
    message_id: String,
}

fn parse_push_args(args: &Value) -> Result<PushRequest> {
    let Value::Object(map) = args else {
        return Err(rejected(format!(
            "push requires an object with data and optional from/message_id, got {}",
            json_type(args)
        )));
    };
    for key in map.keys() {
        if !matches!(key.as_str(), "data" | "from" | "message_id") {
            return Err(rejected(format!(
                "unknown push argument {key:?}; accepted keys: data, from, message_id"
            )));
        }
    }
    let Some(data_value) = map.get("data") else {
        return Err(rejected("push requires data"));
    };
    let Value::Object(data_map) = data_value else {
        return Err(rejected(format!(
            "push data must be an object, got {}",
            json_type(data_value)
        )));
    };
    if data_map.is_empty() {
        return Err(rejected("push data must not be empty"));
    }
    let mut data = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (key, value) in data_map {
        if key.is_empty() {
            return Err(rejected("push data keys must not be empty"));
        }
        if is_reserved_push_key(key) {
            return Err(rejected(format!("push data contains reserved key {key:?}")));
        }
        let Value::String(text) = value else {
            return Err(rejected(format!(
                "push data values must be strings, got {}",
                json_type(value)
            )));
        };
        if text.is_empty() {
            return Err(rejected("push data values must not be empty"));
        }
        total_bytes = total_bytes
            .saturating_add(key.len())
            .saturating_add(text.len());
        if total_bytes > MAX_PUSH_DATA_BYTES {
            return Err(rejected(format!(
                "push data exceeds {MAX_PUSH_DATA_BYTES} UTF-8 bytes"
            )));
        }
        data.insert(key.clone(), text.clone());
    }
    let from = match map.get("from") {
        Some(value) => parse_push_text("from", value, MAX_PUSH_FROM_BYTES)?,
        None => DEFAULT_PUSH_FROM.to_string(),
    };
    let message_id = match map.get("message_id") {
        Some(value) => parse_push_text("message_id", value, MAX_PUSH_ID_BYTES)?,
        None => format!(
            "raydo-msg-{}",
            NEXT_MESSAGE_ID.fetch_add(1, AtomicOrdering::Relaxed)
        ),
    };
    Ok(PushRequest {
        data,
        from,
        message_id,
    })
}

fn build_push_intent(package: &str, push: &PushRequest) -> Result<IntentFacts> {
    let mut extras = BTreeMap::new();
    for (key, value) in &push.data {
        extras.insert(key.clone(), Extra::String(value.clone()));
    }
    extras.insert("from".to_string(), Extra::String(push.from.clone()));
    extras.insert(
        "google.message_id".to_string(),
        Extra::String(push.message_id.clone()),
    );
    let intent = IntentFacts {
        action: Some(ACTION_C2DM_RECEIVE.to_string()),
        package: Some(package.to_string()),
        extras,
        ..IntentFacts::default()
    };
    let mut probe = Parcel::new();
    parcelable::write_intent(&mut probe, &intent.to_parcelable())?;
    Ok(intent)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingAckTarget {
    uid: i32,
    package: String,
    tag: u32,
}

struct FcmShared {
    profile: Profile,
    token: Option<String>,
    pending: HashMap<String, Vec<PendingAckTarget>>,
    pushes: u64,
    rejected_acks: u64,
}

struct MessageFrame {
    what: i32,
    arg1: i32,
    envelope: Option<Bundle>,
    reply_to: raydo_parcel::BinderId,
}

struct SendRequest {
    one_way: bool,
    package: String,
    request: Bundle,
}

fn decode_message_frame(data: &mut Parcel) -> Result<Option<MessageFrame>> {
    if data.read_int32()? != 1 {
        return Ok(None);
    }
    let what = data.read_int32()?;
    let arg1 = data.read_int32()?;
    let _arg2 = data.read_int32()?;
    if data.read_int32()? != 0 {
        return Ok(None);
    }
    let _when = data.read_int64()?;
    let envelope = parcelable::read_bundle(data)?;
    let Some(reply_to) = data.read_strong_binder()? else {
        return Ok(None);
    };
    let _sending_uid = data.read_int32()?;
    let _work_source_uid = data.read_int32()?;
    if data.remaining() != 0 {
        return Ok(None);
    }
    Ok(Some(MessageFrame {
        what,
        arg1,
        envelope,
        reply_to,
    }))
}

fn parse_send_envelope(frame: &MessageFrame) -> Option<SendRequest> {
    let envelope = frame.envelope.as_ref()?;
    let one_way = bool_entry(envelope, "oneWay")?;
    let package = string_entry(envelope, "pkg")?;
    if package.is_empty() {
        return None;
    }
    let request = bundle_entry(envelope, "data")?;
    Some(SendRequest {
        one_way,
        package: package.to_string(),
        request: request.clone(),
    })
}

fn encode_reply(what: i32, arg1: i32, bundle: &Bundle) -> Result<Parcel> {
    let mut parcel = Parcel::new();
    parcel.write_interface_token(MESSENGER_DESCRIPTOR)?;
    parcel.write_int32(1);
    parcel.write_int32(what);
    parcel.write_int32(arg1);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int64(0);
    parcelable::write_bundle(&mut parcel, Some(bundle))?;
    parcel.write_strong_binder_opt(None);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.set_data_position(0);
    Ok(parcel)
}

fn is_plain_token_request(request: &Bundle) -> bool {
    if request
        .entries
        .iter()
        .any(|(key, _)| key == "delete" || key == "gcm.topic")
    {
        return false;
    }
    !matches!(
        request.get("scope"),
        Some(WireValue::Str(Some(scope))) if scope.starts_with("/topics/")
    )
}

fn unsupported_bundle() -> Bundle {
    let mut bundle = Bundle::new();
    bundle.put("unsupported", WireValue::Bool(true));
    bundle
}

struct GmsMessengerNode {
    shared: Arc<Mutex<FcmShared>>,
    pms: Arc<Mutex<PmsState>>,
    pending: Vec<PendingDelivery>,
}

impl GmsMessengerNode {
    fn caller_owns_package(&self, package: &str) -> bool {
        let Ok(uid) = i32::try_from(raydo_parcel::calling_uid()) else {
            return false;
        };
        let pms = self.pms.lock().unwrap_or_else(PoisonError::into_inner);
        pms.packages_for_uid(uid)
            .iter()
            .any(|name| name == package)
    }

    fn token_response_bundle(&self, request: &SendRequest) -> Bundle {
        let token = if is_plain_token_request(&request.request) {
            self.shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .token
                .clone()
        } else {
            None
        };
        let mut data = Bundle::new();
        if let Some(token) = token.filter(|text| !text.is_empty()) {
            data.put("registration_id", WireValue::Str(Some(token)));
        } else {
            data.put(
                "error",
                WireValue::Str(Some(ERROR_SERVICE_NOT_AVAILABLE.to_string())),
            );
        }
        let mut outer = Bundle::new();
        outer.put("data", WireValue::Bundle(Some(data)));
        outer
    }

    fn consume_ack(&self, frame: &MessageFrame) -> bool {
        let Some(envelope) = frame.envelope.as_ref() else {
            return false;
        };
        if bool_entry(envelope, "oneWay") != Some(true) {
            return false;
        }
        let Some(package) = string_entry(envelope, "pkg") else {
            return false;
        };
        if package.is_empty() || !self.caller_owns_package(package) {
            return false;
        }
        let Some(request) = bundle_entry(envelope, "data") else {
            return false;
        };
        let Some(message_id) = string_entry(request, "google.message_id") else {
            return false;
        };
        if message_id.is_empty() {
            return false;
        }
        let caller_uid = raydo_parcel::calling_uid();
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(targets) = shared.pending.get(message_id) else {
            return false;
        };
        let caller_matches = targets.iter().any(|target| {
            target.package == package && u32::try_from(target.uid).ok() == Some(caller_uid)
        });
        if !caller_matches {
            return false;
        }
        shared.pending.remove(message_id);
        true
    }

    fn ack_response_bundle(&self, frame: &MessageFrame) -> Bundle {
        let accepted = self.consume_ack(frame);
        if !accepted {
            self.shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .rejected_acks += 1;
        }
        let mut bundle = Bundle::new();
        bundle.put("ack", WireValue::Bool(accepted));
        bundle
    }
}

impl ServiceObject for GmsMessengerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        _reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != MESSENGER_DESCRIPTOR || code != IMESSENGER_SEND {
            return Ok(false);
        }
        let Ok(Some(frame)) = decode_message_frame(data) else {
            return Ok(true);
        };
        let profile = self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .profile;
        let bundle = if profile != Profile::Scripted {
            unsupported_bundle()
        } else {
            match frame.what {
                WHAT_TOKEN_REQUEST => {
                    let Some(request) = parse_send_envelope(&frame) else {
                        return Ok(true);
                    };
                    if request.one_way {
                        return Ok(true);
                    }
                    if !self.caller_owns_package(&request.package) {
                        return Ok(true);
                    }
                    self.token_response_bundle(&request)
                }
                WHAT_ACK_REQUEST => self.ack_response_bundle(&frame),
                _ => unsupported_bundle(),
            }
        };
        let Ok(data) = encode_reply(frame.what, frame.arg1, &bundle) else {
            return Ok(true);
        };
        self.pending.push(PendingDelivery {
            target: frame.reply_to,
            interface: MESSENGER_DESCRIPTOR.to_string(),
            code: IMESSENGER_SEND,
            method: "send".to_string(),
            data,
        });
        Ok(true)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.pending)
    }

    fn process_tag_died(&mut self, tag: u32) {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared
            .pending
            .retain(|_, targets| !targets.iter().any(|target| target.tag == tag));
    }
}

/// The optional synthetic GMS module.
pub struct GmsModule {
    profile: Profile,
    token: Option<String>,
    shared: Option<Arc<Mutex<FcmShared>>>,
    synthetic_uid: Option<i32>,
    pushes: u64,
    pending_acks: u64,
    rejected_acks: u64,
    pms: Option<Arc<Mutex<PmsState>>>,
}

impl GmsModule {
    /// A detached module with no token and zero counters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            token: None,
            shared: None,
            synthetic_uid: None,
            pushes: 0,
            pending_acks: 0,
            rejected_acks: 0,
            pms: None,
        }
    }

    /// The static manifest.
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }

    fn reset(&mut self) {
        if let Some(shared) = self.shared.take() {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.profile = Profile::Off;
            guard.token = None;
            guard.pending.clear();
            guard.pushes = 0;
            guard.rejected_acks = 0;
        }
        self.profile = Profile::Off;
        self.token = None;
        self.synthetic_uid = None;
        self.pushes = 0;
        self.pending_acks = 0;
        self.rejected_acks = 0;
        self.pms = None;
    }

    fn microg_status_json(&self, pushes: u64, pending_acks: u64, rejected_acks: u64) -> Value {
        let mut packages = Vec::new();
        let mut services = Vec::new();
        if let Some(pms) = self.pms.as_ref() {
            let guard = pms.lock().unwrap_or_else(PoisonError::into_inner);
            for name in [SYNTHETIC_PACKAGE, VENDING_PACKAGE] {
                let Some(record) = guard.lookup(Some(name)) else {
                    continue;
                };
                packages.push(json!({
                    "package": name,
                    "version_code": record.package.version_code,
                    "version_name": record.package.version_name,
                }));
                for service in &record.services {
                    services.push(service.name.clone());
                }
            }
        }
        json!({
            "module": MODULE_ID,
            "profile": Profile::Microg.as_str(),
            "label": MICROG_FIDELITY_LABEL,
            "fidelity": MICROG_FIDELITY_LABEL,
            "spoofed_signature": true,
            "packages": packages,
            "services": services,
            "fcm": {
                "token_set": false,
            },
            "pushes": pushes,
            "pending_acks": pending_acks,
            "rejected_acks": rejected_acks,
            "microg": {
                "packages": [SYNTHETIC_PACKAGE, VENDING_PACKAGE],
                "location_permissions": MICROG_LOCATION_PERMISSIONS,
                "signature_emulation": [SYNTHETIC_PACKAGE, VENDING_PACKAGE],
                "signature_sha1": MICROG_SIGNATURE_SHA1,
                "signature_sha256": MICROG_SIGNATURE_SHA256,
                "offline": true,
            },
        })
    }

    fn status_json(&self) -> Value {
        let (profile, token_set, pushes, pending_acks, rejected_acks) =
            match self.shared.as_ref() {
                Some(shared) => {
                    let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    (
                        guard.profile,
                        guard.token.is_some(),
                        guard.pushes,
                        guard.pending.len() as u64,
                        guard.rejected_acks,
                    )
                }
                None => (
                    self.profile,
                    self.token.is_some(),
                    self.pushes,
                    self.pending_acks,
                    self.rejected_acks,
                ),
            };
        if profile == Profile::Microg {
            return self.microg_status_json(pushes, pending_acks, rejected_acks);
        }
        json!({
            "module": MODULE_ID,
            "profile": profile.as_str(),
            "label": format!("gms:{}(fcm)", profile.as_str()),
            "synthetic_package": SYNTHETIC_PACKAGE,
            "version_code": GMS_VERSION_CODE,
            "version_name": GMS_VERSION_NAME,
            "service": FCM_SERVICE,
            "fcm": {
                "token_set": token_set,
            },
            "pushes": pushes,
            "pending_acks": pending_acks,
            "rejected_acks": rejected_acks,
            "spoofed_signature": false,
        })
    }

    fn execute_push(&mut self, host: &mut ServiceHost, args: &Value) -> Result<Value> {
        let push = parse_push_args(args)?;
        let shared = self
            .shared
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| rejected("module is not attached"))?;
        {
            let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.pending.contains_key(&push.message_id) {
                return Err(rejected("push message_id is already pending"));
            }
            if guard.pending.len() >= MAX_PENDING_ACKS {
                return Err(rejected(format!(
                    "pending ack limit ({MAX_PENDING_ACKS}) reached"
                )));
            }
        }
        let primary = {
            let Some(atms) = host.atms() else {
                return Err(rejected("activity task manager is unavailable for push"));
            };
            let guard = atms.lock().unwrap_or_else(PoisonError::into_inner);
            guard.primary_package().map(str::to_string)
        };
        let Some(package) = primary.filter(|package| !package.is_empty()) else {
            return Err(rejected("push requires a primary running app package"));
        };
        let attached_uid = self
            .synthetic_uid
            .ok_or_else(|| rejected("module has no synthetic package uid"))?;
        let pms = host
            .pms_state()
            .ok_or_else(|| rejected("package service is unavailable for push"))?;
        let uid = {
            let guard = pms.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(record) = guard.lookup(Some(SYNTHETIC_PACKAGE)) else {
                return Err(rejected("synthetic gms package is missing"));
            };
            let uid = record.app.uid;
            if uid != attached_uid {
                return Err(rejected(
                    "synthetic gms package uid no longer matches the attached module",
                ));
            }
            if guard.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION)
                != PERMISSION_GRANTED
            {
                return Err(rejected("synthetic gms package does not hold SEND"));
            }
            uid
        };
        let uid = u32::try_from(uid).map_err(|_| rejected("synthetic gms uid is invalid"))?;
        let store = host
            .permission_store()
            .ok_or_else(|| rejected("permission store is unavailable for push"))?;
        {
            let guard = store.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.check_uid_permission(uid, SEND_PERMISSION) != PERMISSION_GRANTED {
                return Err(rejected(
                    "synthetic gms uid does not hold the live SEND grant",
                ));
            }
        }
        let intent = build_push_intent(&package, &push)?;
        let sender = BroadcastSender {
            uid,
            package: SYNTHETIC_PACKAGE.to_string(),
        };
        let outcome = host
            .broadcast_from_strict(&sender, &intent)
            .map_err(|error| rejected(format!("push dispatch failed: {error}")))?;
        let matched = outcome.matched;
        let targets: Vec<PendingAckTarget> = outcome
            .targets
            .into_iter()
            .map(|target| PendingAckTarget {
                uid: target.uid,
                package: target.package,
                tag: target.tag,
            })
            .collect();
        {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pushes = guard.pushes.saturating_add(1);
            if matched > 0
                && !targets.is_empty()
                && guard.pending.len() < MAX_PENDING_ACKS
                && !guard.pending.contains_key(&push.message_id)
            {
                guard.pending.insert(push.message_id.clone(), targets);
            }
        }
        Ok(json!({
            "matched": matched,
            "package": package,
            "message_id": push.message_id,
        }))
    }
}

impl Default for GmsModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for GmsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !matches!(profile, Profile::Stub | Profile::Scripted | Profile::Microg) {
            return Err(rejected(format!(
                "profile {profile} is not implemented; gms implements stub, scripted and microg"
            )));
        }
        let token = validate_config(profile, config)?;
        if profile == Profile::Microg {
            let gms_path = microg_apk_path(SYNTHETIC_PACKAGE);
            let vending_path = microg_apk_path(VENDING_PACKAGE);
            let gms_identity =
                inspect_microg_apk(&gms_path, SYNTHETIC_PACKAGE).map_err(microg_error)?;
            let vending_identity =
                inspect_microg_apk(&vending_path, VENDING_PACKAGE).map_err(microg_error)?;
            let Some(pms) = host.pms_state() else {
                return Err(rejected(
                    "package service is unavailable for the microg profile",
                ));
            };
            {
                let mut state = pms.lock().unwrap_or_else(PoisonError::into_inner);
                state
                    .prepare_microg(vec![gms_identity, vending_identity])
                    .map_err(|error| rejected(error.to_string()))?;
            }
            self.profile = Profile::Microg;
            self.token = None;
            self.shared = None;
            self.synthetic_uid = None;
            self.pushes = 0;
            self.pending_acks = 0;
            self.rejected_acks = 0;
            self.pms = Some(pms);
            return Ok(());
        }
        let manifest = synthetic_manifest();
        let uid = match host.install_synthetic_package(&manifest) {
            Ok(uid) => uid,
            Err(error) => {
                host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
                self.reset();
                return Err(error);
            }
        };
        let pms = match host.pms_state() {
            Some(pms) => pms,
            None => {
                host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
                let _ = host.remove_synthetic_package(SYNTHETIC_PACKAGE, uid);
                self.reset();
                return Err(rejected("package service is unavailable after synthetic install"));
            }
        };
        let shared = Arc::new(Mutex::new(FcmShared {
            profile,
            token: token.clone(),
            pending: HashMap::new(),
            pushes: 0,
            rejected_acks: 0,
        }));
        host.register_dynamic(
            MESSENGER_DESCRIPTOR,
            Box::new(GmsMessengerNode {
                shared: Arc::clone(&shared),
                pms,
                pending: Vec::new(),
            }),
        );
        self.profile = profile;
        self.token = token;
        self.shared = Some(shared);
        self.synthetic_uid = Some(uid);
        self.pushes = 0;
        self.pending_acks = 0;
        self.rejected_acks = 0;
        self.pms = None;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if self.profile == Profile::Microg {
            if let Some(pms) = host.pms_state() {
                let mut state = pms.lock().unwrap_or_else(PoisonError::into_inner);
                state.deactivate_microg();
            }
            for package in [SYNTHETIC_PACKAGE, VENDING_PACKAGE] {
                host.clear_host_owned_binds_for(package);
                let _ = host.remove_extra_package(package);
            }
            self.reset();
            return Ok(());
        }
        host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
        if let Some(uid) = self.synthetic_uid.take() {
            let _ = host.remove_synthetic_package(SYNTHETIC_PACKAGE, uid);
        }
        self.reset();
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        if !self.profile.is_attached() {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied; attach gms:scripted"
            )));
        }
        match op {
            "status" => {
                ensure_empty_args("status", args)?;
                Ok(self.status_json())
            }
            "set_token" => {
                if self.profile != Profile::Scripted {
                    return Err(rejected(format!(
                        "profile {} rejects set_token; attach gms:scripted",
                        self.profile
                    )));
                }
                let token = parse_set_token_args(args)?;
                if let Some(shared) = &self.shared {
                    shared
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .token = Some(token.clone());
                }
                self.token = Some(token);
                Ok(self.status_json())
            }
            "push" => {
                if matches!(self.profile, Profile::Stub | Profile::Microg) {
                    return Err(rejected(format!(
                        "profile {} rejects push; attach gms:scripted",
                        self.profile
                    )));
                }
                self.execute_push(host, args)
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; gms implements status, set_token and push"
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        if self.profile == Profile::Microg {
            let mut report = ModuleReport::of(manifest_ref(), Profile::Microg);
            report.reason = Some(format!(
                "stock microG Services and Companion packages with {MICROG_FIDELITY_LABEL} \
                 (signature replies limited to the authenticated primary test UID for \
                 {SYNTHETIC_PACKAGE} and {VENDING_PACKAGE} under signing flags; offline; no FCM \
                 connection)"
            ));
            report.details = Some(self.status_json());
            return report;
        }
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile == Profile::Off {
            report.reason = Some(
                "module is off; no synthetic com.google.android.gms package, SEND grant or FCM \
                 service is installed; attach gms:scripted"
                    .to_string(),
            );
            return report;
        }
        report.reason = Some(format!(
            "synthetic unsigned com.google.android.gms package with fcm profile {} (no signature \
             spoofing, no FCM connection)",
            self.profile.as_str()
        ));
        report.details = Some(self.status_json());
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(value: Value) -> ModuleConfig {
        ModuleConfig::from_json(MODULE_ID, &value).expect("object config")
    }

    fn expect_rejected(config: &ModuleConfig, must_not_contain: Option<&str>) -> String {
        let error = parse_config(config).expect_err("config must be rejected");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        let text = error.to_string();
        if let Some(secret) = must_not_contain {
            assert!(!text.contains(secret), "error leaked token: {text}");
        }
        text
    }

    #[test]
    fn config_accepts_empty_and_valid_fcm_tokens_without_exposing_them() {
        assert_eq!(parse_config(&ModuleConfig::default()).unwrap(), None);
        assert_eq!(parse_config(&config(Value::Null)).unwrap(), None);
        assert_eq!(
            parse_config(&config(json!({"fcm": {}}))).unwrap(),
            None
        );
        let token = "secret-fcm-token-value";
        let parsed = parse_config(&config(json!({"fcm": {"token": token}})))
            .expect("token accepted")
            .expect("token set");
        assert_eq!(parsed, token);

        let mut module = GmsModule::new();
        module.profile = Profile::Scripted;
        module.token = Some(token.to_string());
        let status = module.status_json().to_string();
        assert!(!status.contains(token), "status leaked token: {status}");
        assert_eq!(status.matches("\"token_set\":true").count(), 1);
    }

    #[test]
    fn config_rejects_unknown_keys_wrong_types_and_invalid_tokens() {
        expect_rejected(
            &config(json!({"token": "leak-me"})),
            Some("leak-me"),
        );
        expect_rejected(
            &config(json!({"fcm": {"other": "leak-me"}})),
            Some("leak-me"),
        );
        expect_rejected(
            &config(json!({"fcm": "leak-me"})),
            Some("leak-me"),
        );
        expect_rejected(&config(json!({"fcm": null})), None);
        expect_rejected(&config(json!({"fcm": []})), None);
        expect_rejected(&config(json!({"fcm": {"token": null}})), None);
        expect_rejected(&config(json!({"fcm": {"token": 123}})), None);
        expect_rejected(&config(json!({"fcm": {"token": true}})), None);
        expect_rejected(&config(json!({"fcm": {"token": ""}})), None);
        let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
        let error = expect_rejected(
            &config(json!({"fcm": {"token": oversized}})),
            Some(&oversized),
        );
        assert!(error.contains("4096"));
        let max = "y".repeat(MAX_TOKEN_BYTES);
        assert_eq!(
            parse_config(&config(json!({"fcm": {"token": max}}))).unwrap(),
            Some(max)
        );
    }

    #[test]
    fn set_token_args_validate_and_stub_refuses_without_mutation() {
        assert_eq!(
            parse_set_token_args(&json!({"token": "new-token"})).unwrap(),
            "new-token"
        );
        let secret = "set-token-secret-value";
        let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
        let bad = [
            (json!(null), "object"),
            (json!("text"), "object"),
            (json!({"token": ""}), "empty"),
            (json!({"token": 123}), "string"),
            (json!({"token": true}), "string"),
            (json!({"token": null}), "string"),
            (json!({"token": secret, "extra": 1}), "unknown"),
            (json!({"other": secret}), "unknown"),
            (json!({}), "requires"),
            (json!({"token": oversized}), "4096"),
        ];
        for (args, needle) in bad {
            let error = parse_set_token_args(&args).expect_err("invalid set_token args");
            assert!(matches!(error, ServiceError::ModuleRejected { .. }));
            let text = error.to_string();
            assert!(text.contains(needle), "{args:?}: {text}");
            assert!(!text.contains(secret), "error leaked token: {text}");
            assert!(!text.contains(&oversized), "error leaked oversized token");
        }
        let max = "z".repeat(MAX_TOKEN_BYTES);
        assert_eq!(
            parse_set_token_args(&json!({"token": max})).unwrap(),
            max
        );

        let mut module = GmsModule::new();
        module.profile = Profile::Stub;
        module.token = Some("stub-token".to_string());
        let mut host = ServiceHost::new();
        let error = module
            .control(&mut host, "set_token", &json!({"token": "replacement"}))
            .expect_err("stub rejects set_token");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        assert!(!error.to_string().contains("replacement"));
        assert_eq!(module.token.as_deref(), Some("stub-token"));
        assert_eq!(module.profile, Profile::Stub);
    }

    #[test]
    fn synthetic_manifest_describes_the_unsigned_gms_package() {
        let manifest = synthetic_manifest();
        assert_eq!(manifest.package, SYNTHETIC_PACKAGE);
        assert_eq!(manifest.version_code, Some(230_000_000));
        assert_eq!(manifest.version_name.as_deref(), Some("23.0.0"));
        assert_eq!(manifest.target_sdk, Some(34));
        assert_eq!(manifest.permissions.len(), 1);
        assert_eq!(manifest.permissions[0].name, SEND_PERMISSION);
        assert_eq!(
            manifest.permissions[0].protection_level.as_deref(),
            Some("normal")
        );
        assert_eq!(manifest.uses_permissions.len(), 1);
        assert_eq!(manifest.uses_permissions[0].name, SEND_PERMISSION);
        assert_eq!(manifest.activities.len(), 0);
        assert_eq!(manifest.receivers.len(), 0);
        assert_eq!(manifest.providers.len(), 0);
        assert_eq!(manifest.services.len(), 1);
        let service = &manifest.services[0];
        assert_eq!(service.name, FCM_SERVICE);
        assert_eq!(service.exported, Some(true));
        assert_eq!(service.intent_filters.len(), 1);
        assert_eq!(
            service.intent_filters[0].actions,
            vec![ACTION_C2DM_REGISTER.to_string()]
        );
    }

    #[test]
    fn off_module_reports_off_and_refuses_status() {
        let mut module = GmsModule::new();
        let report = module.report();
        assert!(!report.attached);
        assert_eq!(report.profile, None);
        assert!(report.reason.as_deref().is_some_and(|r| !r.is_empty()));
        assert!(report.details.is_none());
        let mut host = ServiceHost::new();
        let error = module
            .control(&mut host, "status", &Value::Null)
            .expect_err("off module refuses");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
    }

    #[test]
    fn manifest_is_valid_with_stub_and_scripted_profiles() {
        let manifest = manifest_ref();
        manifest.validate().expect("valid manifest");
        assert_eq!(manifest.id, "gms");
        assert_eq!(manifest.version, "0.1.0");
        assert_eq!(
            manifest.profiles,
            &[Profile::Stub, Profile::Scripted, Profile::Microg]
        );
        assert_eq!(
            crate::module::default_profile(manifest),
            Profile::Scripted
        );
        assert_eq!(manifest.budget.ram_mib, 1);
        assert_eq!(manifest.budget.startup_ms, 5);
        assert_eq!(manifest.attach, AttachMode::Hot);
        assert_eq!(manifest.security, SecurityClass::InProcess);
    }

    #[test]
    fn push_args_validate_schema_caps_reserved_keys_and_generated_ids() {
        let first = parse_push_args(&json!({"data": {"beta": "two", "alpha": "one"}}))
            .expect("default push");
        assert_eq!(first.from, DEFAULT_PUSH_FROM);
        assert!(first.message_id.starts_with("raydo-msg-"));
        assert!(first.message_id.len() > "raydo-msg-".len());
        assert_eq!(
            first.data.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(),
            vec![("alpha", "one"), ("beta", "two")]
        );
        let second = parse_push_args(&json!({"data": {"k": "v"}})).expect("second push");
        assert_ne!(first.message_id, second.message_id);
        let explicit = parse_push_args(&json!({
            "data": {"k": "v"},
            "from": "sender",
            "message_id": "msg-1"
        }))
        .expect("explicit push");
        assert_eq!(explicit.from, "sender");
        assert_eq!(explicit.message_id, "msg-1");
        let intent = build_push_intent("dev.acos.fixtures.target", &explicit)
            .expect("push intent encodes before dispatch");
        assert_eq!(intent.action.as_deref(), Some(ACTION_C2DM_RECEIVE));
        assert_eq!(intent.package.as_deref(), Some("dev.acos.fixtures.target"));
        assert_eq!(intent.extras.get("from"), Some(&Extra::String("sender".into())));
        assert_eq!(
            intent.extras.get("google.message_id"),
            Some(&Extra::String("msg-1".into()))
        );
        assert_eq!(intent.extras.get("k"), Some(&Extra::String("v".into())));

        let secret = "push-secret-value";
        let bad = [
            (json!(null), "object"),
            (json!("text"), "object"),
            (json!([]), "object"),
            (json!({}), "requires data"),
            (json!({"data": null}), "object"),
            (json!({"data": []}), "object"),
            (json!({"data": {}}), "empty"),
            (json!({"data": {"": "v"}}), "empty"),
            (json!({"data": {"k": ""}}), "empty"),
            (json!({"data": {"k": 1}}), "string"),
            (json!({"data": {"k": null}}), "string"),
            (json!({"data": {"k": true}}), "string"),
            (json!({"data": {"k": {"nested": secret}}}), "string"),
            (json!({"data": {"k": "v"}, "extra": 1}), "unknown"),
            (json!({"data": {"k": "v"}, "from": 1}), "string"),
            (json!({"data": {"k": "v"}, "from": ""}), "empty"),
            (json!({"data": {"k": "v"}, "from": "x".repeat(MAX_PUSH_FROM_BYTES + 1)}), "256"),
            (json!({"data": {"k": "v"}, "message_id": true}), "string"),
            (json!({"data": {"k": "v"}, "message_id": ""}), "empty"),
            (json!({"data": {"k": "v"}, "message_id": "x".repeat(MAX_PUSH_ID_BYTES + 1)}), "256"),
            (
                json!({"data": {"k": "x".repeat(MAX_PUSH_DATA_BYTES)}}),
                "4096",
            ),
        ];
        for (args, needle) in bad {
            let error = parse_push_args(&args).expect_err("invalid push args");
            assert!(matches!(error, ServiceError::ModuleRejected { .. }));
            let text = error.to_string();
            assert!(text.contains(needle), "{args:?}: {text}");
            assert!(!text.contains(secret), "error leaked payload: {text}");
        }
        for key in [
            "google.message_id",
            "google.any",
            "gcm.n.e",
            "gcm.any",
            "message_id",
            "from",
            "message_type",
            "collapse_key",
            "rawData",
            "wrapped_intent",
            "pending_intent",
        ] {
            let mut data = serde_json::Map::new();
            data.insert(key.to_string(), json!("v"));
            let error = parse_push_args(&json!({"data": data}))
                .expect_err("reserved push key");
            assert!(error.to_string().contains("reserved"), "{key}: {error}");
        }

        let exact_ascii = "x".repeat(MAX_PUSH_DATA_BYTES - 1);
        assert!(parse_push_args(&json!({"data": {"k": exact_ascii}})).is_ok());
        let exact_multibyte_data = "é".repeat((MAX_PUSH_DATA_BYTES - 2) / 2);
        assert_eq!(2 + exact_multibyte_data.len(), MAX_PUSH_DATA_BYTES);
        assert!(parse_push_args(&json!({"data": {"kk": exact_multibyte_data}})).is_ok());
        let over_multibyte_data = "é".repeat(MAX_PUSH_DATA_BYTES / 2);
        assert!(parse_push_args(&json!({"data": {"kk": over_multibyte_data}})).is_err());
        let max_from = "f".repeat(MAX_PUSH_FROM_BYTES);
        let max_id = "i".repeat(MAX_PUSH_ID_BYTES);
        assert_eq!(
            parse_push_args(&json!({"data": {"k": "v"}, "from": max_from, "message_id": max_id}))
                .expect("exact source and id caps")
                .from
                .len(),
            MAX_PUSH_FROM_BYTES
        );
        let multibyte_id = "é".repeat(MAX_PUSH_ID_BYTES / 2);
        assert_eq!(multibyte_id.len(), MAX_PUSH_ID_BYTES);
        assert!(parse_push_args(&json!({"data": {"k": "v"}, "message_id": multibyte_id})).is_ok());
        let over_multibyte_id = "é".repeat(MAX_PUSH_ID_BYTES / 2 + 1);
        assert!(parse_push_args(&json!({"data": {"k": "v"}, "message_id": over_multibyte_id})).is_err());
    }

    #[test]
    fn generic_verifier_refuses_v1_only_apk_with_target_sdk_34() {
        let Some(path) =
            crate::workspace_path("fixtures/build/apps/pkg-target-v1.apk")
        else {
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let eocd = bytes
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .expect("eocd");
        let read_u32 = |pos: usize| {
            u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("u32")) as usize
        };
        let read_u64 = |pos: usize| {
            u64::from_le_bytes(bytes[pos..pos + 8].try_into().expect("u64")) as usize
        };
        let cd_offset = read_u32(eocd + 16);
        let size2 = read_u64(cd_offset - 24);
        let block_start = cd_offset - 8 - size2;
        let eocd_rel = eocd - cd_offset;
        let mut stripped = Vec::new();
        stripped.extend_from_slice(&bytes[..block_start]);
        stripped.extend_from_slice(&bytes[cd_offset..]);
        let new_eocd = block_start + eocd_rel;
        stripped[new_eocd + 16..new_eocd + 20]
            .copy_from_slice(&(block_start as u32).to_le_bytes());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!(
            "raydo-v1-only-{}-{stamp}.apk",
            std::process::id()
        ));
        std::fs::write(&tmp, &stripped).expect("open stripped apk");
        let apk = Apk::open(&tmp).expect("open stripped apk");
        let _ = std::fs::remove_file(&tmp);
        assert!(apk.signing.v1);
        assert!(!apk.signing.v2 && !apk.signing.v3 && !apk.signing.v3_1);
        let manifest = apk.manifest().expect("manifest");
        let target_sdk = manifest.target_sdk.unwrap_or(34);
        let err = crate::apk_verify::verify_apk(&apk, target_sdk)
            .expect_err("v1-only signature must be refused for target SDK >= 30");
        assert!(err.contains("v2"), "{err}");
    }
}

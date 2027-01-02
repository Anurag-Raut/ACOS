//! `security.keystore` — session-private software `AndroidKeyStore` JCA provider.
//!
//! Android apps routinely use `KeyStore.getInstance("AndroidKeyStore")`,
//! `KeyGenerator.getInstance("AES", "AndroidKeyStore")`, `KeyPairGenerator`
//! (RSA/EC), and Jetpack Security (`EncryptedSharedPreferences` /
//! `MasterKeys`) for credential and token storage. Raydo runs `dalvikvm64`
//! without an Android Zygote or hardware keymaster daemon (`keystore2`).
//!
//! * `off` (the default): no `"AndroidKeyStore"` JCA `Provider` is registered.
//!   `Security.getProvider("AndroidKeyStore")` is `null` and
//!   `KeyStore.getInstance("AndroidKeyStore")` fails honestly with
//!   `KeyStoreException: AndroidKeyStore not found`. When guest code touches
//!   `"AndroidKeyStore"` while `off`, a lightweight diagnostic JCA service logs
//!   a clear `UNSUPPORTED_ANDROID_API` warning to `raydo_logs` naming
//!   `security.keystore` and the launch attach call before throwing.
//! * `real`: installs Raydo's software-backed `AndroidKeyStore` JCA provider
//!   (`dev.acos.art.SoftwareKeyStore`) in the guest before any app code runs.
//!   When the module is attached, the Session Controller registers the
//!   `raydo.keystore` Binder node (`dev.raydo.keystore.IAcosKeyOwner`) backed by
//!   a Session-private host vault outside every guest bind mount and
//!   crash-retention tree. The guest provider routes the key lifecycle
//!   (generation, import, lookup, metadata, deletion) through that owner, so
//!   no `entries.properties` or `*.key` files exist under
//!   `/data/app-data/<package>/raydo-keystore`. The owner authenticates callers
//!   from transport `(uid, pid)` plus the package manager's uid table, keeps
//!   raw secret/private bytes inside the vault, and exposes only opaque
//!   `(handle_id, generation)` handles plus public key/certificate data and
//!   metadata.
//!
//! # Owner wire protocol
//!
//! Every transaction starts with the caller's claimed package string
//! (`write_string16`). The service parses it and verifies it against
//! `(calling_uid, calling_pid)` resolved through `PmsState::packages_for_uid`;
//! an untrusted claimed package fails with `EX_SECURITY`. Reply values begin
//! with the standard exception header.
//!
//! * `OP_CREATE (1)`: package String16, kind int32, secret byte[], public
//!   byte[] -> handle_id int64, generation int32.
//! * `OP_PROBE (2)`: package String16, handle_id int64, generation int32 ->
//!   kind int32, public byte[].
//! * `OP_ROTATE (3)`: package String16, handle_id int64, generation int32,
//!   new secret byte[], new public byte[] -> new generation int32.
//! * `OP_DELETE (4)`: package String16, handle_id int64, generation int32 ->
//!   no payload.
//! * `OP_GENERATE_SYMMETRIC (5)` / `OP_GENERATE_ASYMMETRIC (6)`: package,
//!   alias, algorithm, typed key specification -> public metadata and handle.
//! * `OP_IMPORT_ENTRY (7)`: package, alias, entry type, typed specification,
//!   secret/private/public/chain material -> public metadata and handle.
//! * `OP_LOOKUP_ALIAS (8)`: package, alias -> found flag plus public metadata
//!   and handle, or absent.
//! * `OP_GET_INFO (9)`: package, handle_id, generation -> public metadata and
//!   public certificate chain.
//! * `OP_DELETE_ALIAS (10)`: package, alias -> deleted flag.
//! * `OP_LIST_ALIASES (11)`: package -> alias string list.
//! * `OP_CONTAINS_ALIAS (12)`: package, alias -> present flag.
//! * `OP_BEGIN (13)`: package, handle_id, generation, kind, transform, iv,
//!   tag_len, optional OAEP digest, optional OAEP MGF1 digest, OAEP label.
//! * `OP_PING (18)`: package -> package-authenticated activation acknowledgement.
//!
//! Foreign or unknown handles and untrusted packages fail with `EX_SECURITY`;
//! retired handles and stale generations fail with `EX_ILLEGAL_STATE`;
//! malformed requests fail with `EX_ILLEGAL_ARGUMENT`. Error messages never
//! contain key bytes, paths, package names or handle identifiers.
//!
//! # Honest security model
//!
//! This module provides **software-backed** keys (`KeyInfo.getSecurityLevel()
//! == SECURITY_LEVEL_SOFTWARE`, `isInsideSecureHardware() == false`). It does
//! **not** provide TEE/StrongBox hardware backing, key attestation
//! (`UNSUPPORTED_ATTESTATION`), or biometric/user-authentication-bound keys.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use raydo_parcel::Parcel;
use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{
    BlockDecrypt, BlockDecryptMut, BlockEncrypt, BlockEncryptMut, KeyInit as AesKeyInit,
    KeyIvInit, StreamCipher,
};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::consts::{U12, U13, U14, U15, U16};
use aes_gcm::aead::{AeadInPlace, KeyInit as GcmKeyInit};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::error::{Result, ServiceError};
use crate::exception::{
    write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY,
};
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport,
    ModuleSpec, Profile, SecurityClass,
};
use crate::pms::PmsService;

/// The module id (`raydo_launch {"services": [{"id": "security.keystore", "profile": "real"}]}`).
pub const MODULE_ID: &str = "security.keystore";

/// The Java JCA security provider name exposed to Android apps when attached.
pub const PROVIDER_NAME: &str = "AndroidKeyStore";

/// Guest-side directory suffix under `/data/app-data/<package>/`.
pub const KEYSTORE_DIR_SUFFIX: &str = "raydo-keystore";

/// `ServiceManager` name of the Session-Controller-owned key owner node.
pub const SERVICE_NAME: &str = "raydo.keystore";

/// Binder interface descriptor of the key owner node.
pub const SERVICE_DESCRIPTOR: &str = "dev.raydo.keystore.IAcosKeyOwner";

/// Launcher-injected module config key naming the Session-private host vault.
pub const VAULT_DIR_KEY: &str = "raydo_keystore_vault_dir";

/// Wire op codes of the owner service.
pub mod op {
    /// Mint a handle, store secret/public material in the vault, return handle.
    pub const CREATE: u32 = 1;
    /// Return public metadata for an owned, current handle.
    pub const PROBE: u32 = 2;
    /// Replace secret/public material and advance the generation.
    pub const ROTATE: u32 = 3;
    /// Destroy a handle and unlink its vault record.
    pub const DELETE: u32 = 4;
    /// Generate a typed symmetric key (`AES` or `HmacSHA*`) by alias.
    pub const GENERATE_SYMMETRIC: u32 = 5;
    /// Generate a typed asymmetric key pair and self-signed X.509 certificate.
    pub const GENERATE_ASYMMETRIC: u32 = 6;
    /// Import a secret key, private key pair, or trusted certificate by alias.
    pub const IMPORT_ENTRY: u32 = 7;
    /// Look up an alias owned by the caller's package.
    pub const LOOKUP_ALIAS: u32 = 8;
    /// Return public metadata for an owned, current handle.
    pub const GET_INFO: u32 = 9;
    /// Delete an alias owned by the caller's package.
    pub const DELETE_ALIAS: u32 = 10;
    /// List aliases owned by the caller's package.
    pub const LIST_ALIASES: u32 = 11;
    /// Test whether an alias exists for the caller's package.
    pub const CONTAINS_ALIAS: u32 = 12;
    /// Begin an authenticated key operation bound to caller and key generation.
    pub const BEGIN: u32 = 13;
    /// Append authenticated associated data to an operation.
    pub const UPDATE_AAD: u32 = 14;
    /// Append operation input.
    pub const UPDATE: u32 = 15;
    /// Finish an operation and return its output.
    pub const FINISH: u32 = 16;
    /// Cancel an operation and discard its state.
    pub const ABORT: u32 = 17;
    /// Authenticated no-op used by the guest provider to activate without
    /// enumerating aliases (works even when the alias cap is reached).
    pub const PING: u32 = 18;
}

/// Result status codes carried in operation replies (`BEGIN`/`UPDATE`/`FINISH`).
pub mod op_status {
    pub const OK: i32 = 0;
    pub const KEY_NOT_YET_VALID: i32 = 1;
    pub const KEY_EXPIRED: i32 = 2;
    pub const INCOMPATIBLE_PURPOSE: i32 = 3;
    pub const INCOMPATIBLE_ALGORITHM: i32 = 4;
    pub const INCOMPATIBLE_BLOCK_MODE: i32 = 5;
    pub const INCOMPATIBLE_PADDING: i32 = 6;
    pub const INCOMPATIBLE_DIGEST: i32 = 7;
    pub const CALLER_NONCE_PROHIBITED: i32 = 8;
    pub const INVALID_NONCE: i32 = 9;
    pub const AEAD_BAD_TAG: i32 = 10;
    pub const BAD_PADDING: i32 = 11;
    pub const ILLEGAL_BLOCK_SIZE: i32 = 12;
    pub const SIGNATURE_ERROR: i32 = 13;
    pub const INVALID_KEY: i32 = 14;
    pub const UNSUPPORTED: i32 = 15;
}

const MAX_OP_DATA: usize = 16 * 1024 * 1024;
const MAX_OPERATIONS: usize = 4096;

const VAULT_MAGIC: &[u8; 8] = b"ACOSK002";
const VAULT_MAGIC_LEGACY: &[u8; 8] = b"ACOSK001";
const MAX_KEY_BYTES: usize = 64 * 1024;
const MAX_CERT_BYTES: usize = 16 * 1024;
const MAX_CHAIN_CERTS: usize = 8;
const MAX_LIST_ITEMS: usize = 16;
const MAX_ALIAS_LIST: usize = 1024;
const MAX_FILE_BYTES: usize = 384 * 1024;
const MAX_RETIRED: usize = 4096;
const MAX_PACKAGE_LEN: usize = 255;
const MAX_ALIAS_LEN: usize = 255;

const ENTRY_GENERIC: i32 = 0;
const ENTRY_SECRET: i32 = 1;
const ENTRY_PRIVATE: i32 = 2;
const ENTRY_CERTIFICATE: i32 = 3;

const ORIGIN_GENERATED: i32 = 1;
const ORIGIN_IMPORTED: i32 = 2;

const PURPOSE_ENCRYPT: i32 = 1;
const PURPOSE_DECRYPT: i32 = 2;
const PURPOSE_SIGN: i32 = 4;
const PURPOSE_VERIFY: i32 = 8;
const PURPOSE_WRAP_KEY: i32 = 32;
const PURPOSE_AGREE_KEY: i32 = 64;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Legacy launcher environment seam enabled by `real` and suppressed by `off`.
pub const KEYSTORE_ENV: &str = "RAYDO_ART_KEYSTORE";

const CONTROL_OPS: [ControlOp; 1] = [ControlOp {
    name: "status",
    args: "none — whether software AndroidKeyStore is active, its per-session storage path, \
           and its software security-level limits",
}];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "software-backed AndroidKeyStore JCA provider (SECURITY_LEVEL_SOFTWARE, \
                  non-hardware-backed): AES-256-GCM/CBC/CTR/ECB, HmacSHA1/256/384/512, RSA/EC \
                  keys and self-signed X.509 chains with typed key lifecycle and metadata owned \
                  by the Session-private host vault outside guest mounts (no \
                  /data/app-data/<pkg>/raydo-keystore key files when raydo.keystore is bound); \
                  when omitted, a lightweight first-use hook waits with zero vault work and \
                  attaches real on the first authenticated raydo.keystore transaction \
                  (auto: first security.keystore transaction); explicit off fails honestly \
                  with AndroidKeyStore not found + diagnostic log breadcrumb; no TEE/StrongBox, \
                  no attestation, no user-auth/biometric-bound keys",
        services: &[],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[PROVIDER_NAME],
        broadcasts: &[],
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 2,
        },
        // Zygote warms JCA providers before any Application.onCreate or
        // ContentProvider runs; a live session cannot retroactively install it.
        attach: AttachMode::AtLaunch,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// The last requested profile for [`MODULE_ID`] in `specs`, if explicitly listed.
///
/// The launcher checks this before spawning the guest so `{id: "security.keystore",
/// profile: "real"}` enables `RAYDO_ART_KEYSTORE=on` and `{id: "security.keystore",
/// profile: "off"}` overrides any inherited host env var.
#[must_use]
pub fn requested_profile(specs: &[crate::module::ModuleSpec]) -> Option<Profile> {
    specs
        .iter()
        .rev()
        .find(|spec| spec.id == MODULE_ID)
        .map(|spec| spec.profile)
}

/// True when `specs` explicitly requests `security.keystore` at `real`.
#[must_use]
pub fn keystore_requested(specs: &[crate::module::ModuleSpec]) -> bool {
    matches!(requested_profile(specs), Some(Profile::Real))
}

/// True when `specs` explicitly requests `security.keystore` at `off`.
#[must_use]
pub fn explicit_off(specs: &[crate::module::ModuleSpec]) -> bool {
    matches!(requested_profile(specs), Some(Profile::Off))
}

/// Add or replace the launcher-controlled vault directory in every
/// `security.keystore` spec.
///
/// The launcher calls this after normalizing its service list so an app/request
/// supplied config can never choose the owner's vault path. Specs for other
/// modules are untouched.
pub fn inject_vault_dir(specs: &mut [ModuleSpec], vault: &Path) -> Result<()> {
    let path = vault.to_str().ok_or_else(|| ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: "keystore vault path is not valid UTF-8".to_string(),
    })?;
    for spec in specs.iter_mut().filter(|spec| spec.id == MODULE_ID) {
        let mut value = spec.config.to_json();
        let Value::Object(map) = &mut value else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "keystore config must be a JSON object".to_string(),
            });
        };
        map.insert(VAULT_DIR_KEY.to_string(), Value::String(path.to_string()));
        spec.config = ModuleConfig::from_json(MODULE_ID, &value)?;
    }
    Ok(())
}

/// Reconcile this module's wire-level first-use trigger: the exact owner
/// interface token, `OP_PING (18)`, and one non-empty claimed package with no
/// trailing bytes. Malformed or unrelated requests return `None` and are
/// forwarded to the lightweight node unchanged.
#[must_use]
pub fn parse_first_use_claim(data: &raydo_parcel::Parcel) -> Option<String> {
    let mut token_check = data.clone();
    token_check.set_data_position(0);
    if !matches!(
        token_check.peek_interface_token(),
        Ok(Some(descriptor)) if descriptor == SERVICE_DESCRIPTOR
    ) {
        return None;
    }
    let mut parcel = data.clone();
    parcel.set_data_position(0);
    parcel.enforce_interface(SERVICE_DESCRIPTOR).ok()?;
    let claimed = parcel.read_string16().ok().flatten()?;
    if claimed.is_empty() || claimed.len() > MAX_PACKAGE_LEN {
        return None;
    }
    (parcel.data_position() == parcel.data_size()).then_some(claimed)
}

/// True when `code` is the owner transaction that triggers lazy first use.
#[must_use]
pub fn is_first_use_op(code: u32) -> bool {
    code == op::PING
}

/// Lightweight `raydo.keystore` node installed while the omitted module waits
/// for its first real use. Before first use it answers the honest structured
/// `UNSUPPORTED_ANDROID_API`; after attach the real owner replaces it in place.
pub struct KeystoreFirstUseNode;

impl ServiceObject for KeystoreFirstUseNode {
    fn call(
        &mut self,
        interface: &str,
        /*method*/ _method: &raydo_aidl::MethodInfo,
        /*args*/ _args: &[crate::value::Value],
    ) -> Result<CallResult> {
        Err(first_use_unavailable(interface))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        _code: u32,
        _data: &mut raydo_parcel::Parcel,
        _reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        Err(first_use_unavailable(interface))
    }
}

fn first_use_unavailable(interface: &str) -> ServiceError {
    ServiceError::ModuleUnavailable {
        service: SERVICE_NAME.to_string(),
        interface: interface.to_string(),
        module: MODULE_ID,
        attach: crate::module::attach_call(MODULE_ID, Profile::Real),
    }
}

fn security_error() -> ServiceError {
    ServiceError::android(EX_SECURITY, "caller is not authorized for this keystore owner")
}

fn foreign_handle_error() -> ServiceError {
    ServiceError::android(EX_SECURITY, "keystore handle is not owned by caller")
}

fn stale_handle_error() -> ServiceError {
    ServiceError::android(EX_ILLEGAL_STATE, "keystore handle is stale")
}

fn invalid_request_error() -> ServiceError {
    ServiceError::android(EX_ILLEGAL_ARGUMENT, "malformed keystore owner request")
}

fn storage_unavailable_error() -> ServiceError {
    ServiceError::android(EX_ILLEGAL_STATE, "keystore vault is unavailable")
}

fn alias_limit_error() -> ServiceError {
    ServiceError::android(EX_ILLEGAL_STATE, "keystore alias limit reached")
}

#[cfg(debug_assertions)]
std::thread_local! {
    static TEST_FAIL_SYNC_DIR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_FAIL_WRITE_BEFORE_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_FAIL_SYNC_AFTER_UNLINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_FAIL_SCAN_DIR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn test_inject_sync_dir_failure() {
    TEST_FAIL_SYNC_DIR.with(|flag| flag.set(true));
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn test_inject_write_before_rename_failure() {
    TEST_FAIL_WRITE_BEFORE_RENAME.with(|flag| flag.set(true));
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn test_inject_sync_after_unlink_failure() {
    TEST_FAIL_SYNC_AFTER_UNLINK.with(|flag| flag.set(true));
}

/// Test seam: make vault scans fail while the cache is invalidated, so
/// recovery and later lookups must refuse until the fault is cleared.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn test_inject_scan_dir_failure() {
    TEST_FAIL_SCAN_DIR.with(|flag| flag.set(true));
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn test_clear_scan_dir_failure() {
    TEST_FAIL_SCAN_DIR.with(|flag| flag.set(false));
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyMeta {
    entry_type: i32,
    alias: Option<String>,
    alg: String,
    key_size: i32,
    purposes: i32,
    origin: i32,
    valid_start: i64,
    valid_end_origination: i64,
    valid_end_consumption: i64,
    block_modes: Vec<String>,
    enc_paddings: Vec<String>,
    sig_paddings: Vec<String>,
    digests: Vec<String>,
    randomized_encryption_required: bool,
    created_at: i64,
}

impl KeyMeta {
    fn generic() -> Self {
        Self {
            entry_type: ENTRY_GENERIC,
            alias: None,
            alg: String::new(),
            key_size: 0,
            purposes: 0,
            origin: ORIGIN_GENERATED,
            valid_start: 0,
            valid_end_origination: 0,
            valid_end_consumption: 0,
            block_modes: Vec::new(),
            enc_paddings: Vec::new(),
            sig_paddings: Vec::new(),
            digests: Vec::new(),
            randomized_encryption_required: true,
            created_at: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HandleRecord {
    handle_id: i64,
    generation: i32,
    kind: i32,
    owner_uid: u32,
    owner_pkg: String,
    owner_pid: i32,
    meta: KeyMeta,
    secret: Vec<u8>,
    public: Vec<u8>,
    chain: Vec<Vec<u8>>,
}

#[derive(Clone, Debug)]
struct RetiredRecord {
    owner_uid: u32,
    owner_pkg: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    CipherEncrypt = 1,
    CipherDecrypt = 2,
    Mac = 3,
    Sign = 4,
}

#[derive(Clone, Debug)]
struct OperationState {
    owner_uid: u32,
    owner_pkg: String,
    caller_pid: i32,
    handle_id: i64,
    generation: i32,
    kind: OpKind,
    transform: String,
    iv: Vec<u8>,
    tag_len: usize,
    oaep_digest: Option<String>,
    oaep_mgf_digest: Option<String>,
    data: Vec<u8>,
    aad: Vec<u8>,
    started: bool,
}

#[derive(Clone, Debug, Default)]
struct OaepParameterSet {
    digest: Option<String>,
    mgf_digest: Option<String>,
    label: Vec<u8>,
}

#[derive(Clone, Debug)]
struct KsRefusal {
    code: i32,
    detail: String,
}

type KsResult<T> = std::result::Result<T, KsRefusal>;

impl KsRefusal {
    fn new(code: i32, detail: &str) -> Self {
        Self {
            code,
            detail: detail.to_string(),
        }
    }
}

struct KeystoreState {
    vault: Option<PathBuf>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    handles: HashMap<i64, HandleRecord>,
    retired: HashMap<i64, RetiredRecord>,
    retired_order: VecDeque<i64>,
    operations: HashMap<i64, OperationState>,
    nonce: Option<[u8; 32]>,
    mint_seq: u64,
    op_seq: u64,
    loaded: bool,
    /// The guest's wall-clock offset (`ServiceHost::guest_clock_offset_ms`):
    /// key validity follows the clock the app sees after `set_time`.
    clock_offset_ms: Arc<AtomicI64>,
    /// The activity manager's process table: `set_time` shifts only the primary
    /// Guest App Process, so only that caller's pid gets the offset.
    processes: Option<Arc<Mutex<crate::atms::AtmsState>>>,
}

struct KeystoreOwnerService {
    state: KeystoreState,
}

enum OwnerReply {
    Created {
        handle_id: i64,
        generation: i32,
    },
    Probed {
        kind: i32,
        public: Vec<u8>,
    },
    Rotated {
        generation: i32,
    },
    Deleted,
    Stored(HandleRecord),
    LookedUp(Option<HandleRecord>),
    Info(HandleRecord),
    DeletedAlias(bool),
    Aliases(Vec<String>),
    Contains(bool),
    Pong,
    Operation {
        op_id: i64,
        status: i32,
        detail: String,
        data: Vec<u8>,
    },
}

struct KeySpecRequest {
    alias: String,
    alg: String,
    key_size: i32,
    purposes: i32,
    block_modes: Vec<String>,
    enc_paddings: Vec<String>,
    sig_paddings: Vec<String>,
    digests: Vec<String>,
    randomized_encryption_required: bool,
    valid_start: i64,
    valid_end_origination: i64,
    valid_end_consumption: i64,
}

impl KeystoreOwnerService {
    fn new(
        vault: Option<PathBuf>,
        pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
        clock_offset_ms: Arc<AtomicI64>,
        processes: Option<Arc<Mutex<crate::atms::AtmsState>>>,
    ) -> Self {
        Self {
            state: KeystoreState {
                vault,
                pms,
                handles: HashMap::new(),
                retired: HashMap::new(),
                retired_order: VecDeque::new(),
                operations: HashMap::new(),
                nonce: None,
                mint_seq: 0,
                op_seq: 0,
                loaded: false,
                clock_offset_ms,
                processes,
            },
        }
    }

    /// The wall clock process `caller_pid` sees: shifted for the primary Guest
    /// App Process, the Host clock for every other or unrecorded process.
    fn caller_now_ms(&self, caller_pid: i32) -> i64 {
        let offset = self.state.clock_offset_ms.load(Ordering::Relaxed);
        let shifted = offset != 0
            && self.state.processes.as_ref().is_some_and(|processes| {
                processes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .process(crate::atms::PRIMARY_PROCESS_TAG)
                    .is_some_and(|primary| primary.pid == caller_pid)
            });
        now_ms().saturating_add(if shifted { offset } else { 0 })
    }

    fn session_nonce() -> [u8; 32] {
        let mut nonce = [0u8; 32];
        if let Ok(mut file) = File::open("/dev/urandom") {
            if file.read_exact(&mut nonce).is_ok() {
                return nonce;
            }
        }
        let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u128, |duration| duration.as_nanos());
        let mut hash = Sha256::new();
        hash.update(std::process::id().to_le_bytes());
        hash.update(seq.to_le_bytes());
        hash.update(now.to_le_bytes());
        hash.update(raydo_parcel::calling_pid().to_le_bytes());
        let digest = hash.finalize();
        nonce.copy_from_slice(&digest[..32]);
        nonce
    }

    fn mint_handle_id(&mut self) -> i64 {
        let nonce = match self.state.nonce {
            Some(nonce) => nonce,
            None => {
                let nonce = Self::session_nonce();
                self.state.nonce = Some(nonce);
                nonce
            }
        };
        loop {
            self.state.mint_seq = self.state.mint_seq.wrapping_add(1);
            let mut hash = Sha256::new();
            hash.update(nonce);
            hash.update(self.state.mint_seq.to_le_bytes());
            let digest = hash.finalize();
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&digest[..8]);
            let mut id = u64::from_le_bytes(raw) & 0x7fff_ffff_ffff_ffff;
            if id == 0 {
                id = 1;
            }
            let id = id as i64;
            if !self.state.handles.contains_key(&id) && !self.state.retired.contains_key(&id) {
                return id;
            }
        }
    }

    fn mint_op_id(&mut self) -> Result<i64> {
        if self.state.operations.len() >= MAX_OPERATIONS {
            return Err(ServiceError::android(
                EX_ILLEGAL_STATE,
                "too many active keystore operations",
            ));
        }
        let nonce = match self.state.nonce {
            Some(nonce) => nonce,
            None => {
                let nonce = Self::session_nonce();
                self.state.nonce = Some(nonce);
                nonce
            }
        };
        loop {
            self.state.op_seq = self.state.op_seq.wrapping_add(1);
            let mut hash = Sha256::new();
            hash.update(b"op");
            hash.update(nonce);
            hash.update(self.state.op_seq.to_le_bytes());
            let digest = hash.finalize();
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&digest[..8]);
            let mut id = u64::from_le_bytes(raw) & 0x7fff_ffff_ffff_ffff;
            if id == 0 {
                id = 1;
            }
            let id = id as i64;
            if !self.state.operations.contains_key(&id) {
                return Ok(id);
            }
        }
    }

    fn clear_handle_operations(&mut self, handle_id: i64) {
        self.state
            .operations
            .retain(|_, op| op.handle_id != handle_id);
    }

    fn resolve_caller(&self, claimed: &str) -> Result<(u32, String, i32)> {
        let uid = raydo_parcel::calling_uid();
        let pid = raydo_parcel::calling_pid();
        if pid <= 0 {
            return Err(security_error());
        }
        let uid_i32 = i32::try_from(uid).map_err(|_| security_error())?;
        let Some(pms) = self.state.pms.as_ref() else {
            return Err(security_error());
        };
        let packages = {
            let state = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.packages_for_uid(uid_i32)
        };
        // A shared UID with more than one package cannot select an owner by
        // claiming a package string: reject the ambiguity instead of letting
        // package A act as package B.
        if packages.len() != 1
            || claimed.is_empty()
            || claimed.len() > MAX_PACKAGE_LEN
            || packages[0] != claimed
        {
            return Err(security_error());
        }
        Ok((uid, claimed.to_string(), pid))
    }

    fn authorize(
        &self,
        handle_id: i64,
        generation: i32,
        uid: u32,
        package: &str,
    ) -> Result<&HandleRecord> {
        if let Some(record) = self.state.handles.get(&handle_id) {
            if record.owner_uid != uid || record.owner_pkg != package {
                return Err(foreign_handle_error());
            }
            if record.generation != generation {
                return Err(stale_handle_error());
            }
            return Ok(record);
        }
        if let Some(retired) = self.state.retired.get(&handle_id) {
            if retired.owner_uid != uid || retired.owner_pkg != package {
                return Err(foreign_handle_error());
            }
            return Err(stale_handle_error());
        }
        Err(foreign_handle_error())
    }

    fn retire(&mut self, handle_id: i64, owner_uid: u32, owner_pkg: String) {
        self.state.retired.insert(
            handle_id,
            RetiredRecord {
                owner_uid,
                owner_pkg,
            },
        );
        self.state.retired_order.push_back(handle_id);
        while self.state.retired.len() > MAX_RETIRED {
            if let Some(old) = self.state.retired_order.pop_front() {
                self.state.retired.remove(&old);
            } else {
                break;
            }
        }
    }

    fn read_claimed_package(data: &mut Parcel) -> Result<String> {
        data.read_string16()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)
    }

    fn read_bytes(data: &mut Parcel, required_non_empty: bool) -> Result<Vec<u8>> {
        let bytes = data
            .read_byte_array()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        if bytes.len() > MAX_KEY_BYTES || (required_non_empty && bytes.is_empty()) {
            return Err(invalid_request_error());
        }
        Ok(bytes)
    }

    fn op_create(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let kind = data.read_int32().map_err(|_| invalid_request_error())?;
        if kind < 0 {
            return Err(invalid_request_error());
        }
        let secret = Self::read_bytes(data, true)?;
        let public = Self::read_bytes(data, false)?;
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        let dir = self.lock_vault_for_write()?;
        let mut meta = KeyMeta::generic();
        meta.created_at = now_ms();
        let record = HandleRecord {
            handle_id: 0,
            generation: 0,
            kind,
            owner_uid,
            owner_pkg,
            owner_pid,
            meta,
            secret,
            public,
            chain: Vec::new(),
        };
        let record = self.commit_record(&dir, record)?;
        Ok(OwnerReply::Created {
            handle_id: record.handle_id,
            generation: record.generation,
        })
    }

    fn op_probe(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let record = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, false).map_err(|_| storage_unavailable_error())?;
        let disk = read_handle_file(&dir, handle_id)
            .map_err(|_| storage_unavailable_error())?;
        if disk != record {
            return Err(stale_handle_error());
        }
        Ok(OwnerReply::Probed {
            kind: record.kind,
            public: record.public,
        })
    }

    fn op_rotate(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let secret = Self::read_bytes(data, true)?;
        let public = Self::read_bytes(data, false)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = if vault.exists() {
            Some(self.lock_vault_existing()?)
        } else {
            self.ensure_loaded()?;
            None
        };
        let current = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        if current.meta.entry_type != ENTRY_GENERIC || current.meta.alias.is_some() {
            return Err(invalid_request_error());
        }
        let dir = dir.ok_or_else(storage_unavailable_error)?;
        let next_generation = current
            .generation
            .checked_add(1)
            .ok_or_else(stale_handle_error)?;
        let updated = HandleRecord {
            generation: next_generation,
            secret,
            // Secret records never carry public bytes on disk; preserve the
            // stored empty value so an atomic rotation reloads cleanly.
            public: if current.kind == ENTRY_SECRET {
                current.public.clone()
            } else {
                public
            },
            ..current
        };
        if write_handle_file(&dir, &updated).is_err() {
            self.recover_after_storage_failure(&dir)?;
            return Err(storage_unavailable_error());
        }
        self.state.handles.insert(handle_id, updated);
        self.clear_handle_operations(handle_id);
        Ok(OwnerReply::Rotated {
            generation: next_generation,
        })
    }

    fn op_delete(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = if vault.exists() {
            Some(self.lock_vault_existing()?)
        } else {
            self.ensure_loaded()?;
            None
        };
        let record = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        let dir = dir.ok_or_else(storage_unavailable_error)?;
        if unlink_handle_file(&dir, handle_id).is_err() {
            self.recover_after_storage_failure(&dir)?;
            return Err(storage_unavailable_error());
        }
        if dir_sync_after_unlink_fails(&dir) {
            self.invalidate_loaded_state();
            self.retire(handle_id, record.owner_uid, record.owner_pkg);
            self.reload_from_dir(&dir)?;
            return Err(storage_unavailable_error());
        }
        self.state.handles.remove(&handle_id);
        self.clear_handle_operations(handle_id);
        self.retire(handle_id, record.owner_uid, record.owner_pkg);
        Ok(OwnerReply::Deleted)
    }

    /// Read an alias string from the request and validate its bounds.
    fn read_alias(data: &mut Parcel) -> Result<String> {
        let alias = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        validate_alias(&alias)?;
        Ok(alias)
    }

    /// Read one metadata string list (`String16[]` with non-null elements).
    fn read_string_list(data: &mut Parcel) -> Result<Vec<String>> {
        let items = data
            .read_string16_array()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        if items.len() > MAX_LIST_ITEMS {
            return Err(invalid_request_error());
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let value = item.ok_or_else(invalid_request_error)?;
            if value.is_empty() || value.len() > 64 {
                return Err(invalid_request_error());
            }
            out.push(value);
        }
        Ok(out)
    }

    fn read_bool(data: &mut Parcel) -> Result<bool> {
        match data.read_int32().map_err(|_| invalid_request_error())? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid_request_error()),
        }
    }

    fn read_byte_array_limit(data: &mut Parcel, limit: usize) -> Result<Vec<u8>> {
        let bytes = data
            .read_byte_array()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        if bytes.len() > limit {
            return Err(invalid_request_error());
        }
        Ok(bytes)
    }

    fn read_chain(data: &mut Parcel) -> Result<Vec<Vec<u8>>> {
        let count = data.read_int32().map_err(|_| invalid_request_error())?;
        if count < 0 || count as usize > MAX_CHAIN_CERTS {
            return Err(invalid_request_error());
        }
        let mut chain = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let cert = Self::read_byte_array_limit(data, MAX_CERT_BYTES)?;
            if cert.is_empty() {
                return Err(invalid_request_error());
            }
            chain.push(cert);
        }
        Ok(chain)
    }

    fn read_key_spec(data: &mut Parcel) -> Result<KeySpecRequest> {
        let alias = Self::read_alias(data)?;
        let alg = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        let key_size = data.read_int32().map_err(|_| invalid_request_error())?;
        let purposes = data.read_int32().map_err(|_| invalid_request_error())?;
        let block_modes = Self::read_string_list(data)?;
        let enc_paddings = Self::read_string_list(data)?;
        let sig_paddings = Self::read_string_list(data)?;
        let digests = Self::read_string_list(data)?;
        let randomized_encryption_required = Self::read_bool(data)?;
        let valid_start = data.read_int64().map_err(|_| invalid_request_error())?;
        let valid_end_origination = data.read_int64().map_err(|_| invalid_request_error())?;
        let valid_end_consumption = data.read_int64().map_err(|_| invalid_request_error())?;
        if alg.is_empty() || alg.len() > 32 {
            return Err(invalid_request_error());
        }
        Ok(KeySpecRequest {
            alias,
            alg,
            key_size,
            purposes,
            block_modes,
            enc_paddings,
            sig_paddings,
            digests,
            randomized_encryption_required,
            valid_start,
            valid_end_origination,
            valid_end_consumption,
        })
    }

    /// Build and validate typed key metadata from a parsed key spec request.
    fn meta_from_spec(
        spec: KeySpecRequest,
        entry_type: i32,
        origin: i32,
    ) -> Result<KeyMeta> {
        let meta = KeyMeta {
            entry_type,
            alias: Some(spec.alias),
            alg: spec.alg,
            key_size: spec.key_size,
            purposes: spec.purposes,
            origin,
            valid_start: spec.valid_start,
            valid_end_origination: spec.valid_end_origination,
            valid_end_consumption: spec.valid_end_consumption,
            block_modes: spec.block_modes,
            enc_paddings: spec.enc_paddings,
            sig_paddings: spec.sig_paddings,
            digests: spec.digests,
            randomized_encryption_required: spec.randomized_encryption_required,
            created_at: now_ms(),
        };
        validate_meta(&meta)?;
        Ok(meta)
    }

    fn find_alias_handle(
        &self,
        owner_uid: u32,
        owner_pkg: &str,
        alias: &str,
    ) -> Option<&HandleRecord> {
        self.state.handles.values().find(|record| {
            record.owner_uid == owner_uid
                && record.owner_pkg == owner_pkg
                && record.meta.alias.as_deref() == Some(alias)
        })
    }

    /// Persist a new record, atomically replacing an existing same-owner alias
    /// record with the same handle ID and an advanced generation. The in-memory
    /// table changes only after the atomic rename succeeds.
    fn commit_record(&mut self, dir: &OwnedFd, mut record: HandleRecord) -> Result<HandleRecord> {
        if let Some(alias) = record.meta.alias.clone() {
            if let Some(existing) = self
                .find_alias_handle(record.owner_uid, &record.owner_pkg, &alias)
                .cloned()
            {
                record.handle_id = existing.handle_id;
                record.generation = existing
                    .generation
                    .checked_add(1)
                    .ok_or_else(stale_handle_error)?;
            } else {
                let aliases = self
                    .state
                    .handles
                    .values()
                    .filter(|entry| {
                        entry.owner_uid == record.owner_uid
                            && entry.owner_pkg == record.owner_pkg
                            && entry.meta.alias.is_some()
                    })
                    .count();
                if aliases >= MAX_ALIAS_LIST {
                    return Err(alias_limit_error());
                }
                record.handle_id = self.mint_handle_id();
                record.generation = 1;
            }
        } else {
            record.handle_id = self.mint_handle_id();
            record.generation = 1;
        }
        if write_handle_file(dir, &record).is_err() {
            self.recover_after_storage_failure(dir)?;
            return Err(storage_unavailable_error());
        }
        self.state.handles.insert(record.handle_id, record.clone());
        self.clear_handle_operations(record.handle_id);
        Ok(record)
    }

    /// Lock the vault directory and reload every persisted record. The
    /// exclusive directory flock serializes same-vault writers in this and
    /// other processes; no sidecar lock file is ever written into the vault.
    fn lock_vault(&self, create: bool) -> Result<OwnedFd> {
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, create).map_err(|_| storage_unavailable_error())?;
        rustix::fs::flock(&dir, rustix::fs::FlockOperation::LockExclusive)
            .map_err(|_| storage_unavailable_error())?;
        Ok(dir)
    }

    /// Drop every cached handle and active operation and require the next
    /// access to reload the vault. Used before recovery so a failed reload can
    /// never leave stale records visible.
    fn invalidate_loaded_state(&mut self) {
        self.state.loaded = false;
        self.state.handles.clear();
        self.state.operations.clear();
    }

    /// Invalidate cached state, then attempt a recovery reload. The reload
    /// error is returned; if it fails, `loaded` stays false so later accesses
    /// retry and refuse until a complete scan succeeds.
    fn recover_after_storage_failure(&mut self, dir: &OwnedFd) -> Result<()> {
        self.invalidate_loaded_state();
        self.reload_from_dir(dir)
    }

    fn reload_from_dir(&mut self, dir: &OwnedFd) -> Result<()> {
        match self.reload_from_dir_inner(dir) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.invalidate_loaded_state();
                Err(error)
            }
        }
    }

    /// Scan `dir` into the in-memory handle table, removing orphaned atomic
    /// write and operation-key temporary files left by a crashed writer.
    fn reload_from_dir_inner(&mut self, dir: &OwnedFd) -> Result<()> {
        #[cfg(debug_assertions)]
        if TEST_FAIL_SCAN_DIR.with(|flag| flag.get()) && !self.state.loaded {
            return Err(storage_unavailable_error());
        }
        let mut names = Vec::new();
        let mut orphans = Vec::new();
        {
            let mut entries =
                rustix::fs::Dir::read_from(dir).map_err(|_| storage_unavailable_error())?;
            while let Some(entry) = entries.read() {
                let entry = entry.map_err(|_| storage_unavailable_error())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".key") {
                    names.push(name);
                } else if is_orphaned_temp(&name) {
                    orphans.push(name);
                }
            }
        }
        for orphan in orphans {
            let _ = rustix::fs::unlinkat(dir, &orphan, rustix::fs::AtFlags::empty());
        }
        names.sort();
        let mut records = Vec::with_capacity(names.len());
        for name in names {
            let Some(id) = parse_handle_file_name(&name) else {
                return Err(storage_unavailable_error());
            };
            let record = read_handle_file(dir, id).map_err(|_| storage_unavailable_error())?;
            if record.handle_id != id || !record_meta_valid(&record.meta) {
                return Err(storage_unavailable_error());
            }
            records.push(record);
        }
        // Deterministically recover ONE authoritative record per
        // (owner_uid, owner_pkg, alias): keep the highest generation, clean
        // any duplicates left by an interrupted replacement/re-home, and only
        // then publish the table.
        let mut canonical_aliases: HashMap<(u32, String, String), HandleRecord> = HashMap::new();
        let mut unaliased: Vec<HandleRecord> = Vec::new();
        let mut duplicate_ids: Vec<i64> = Vec::new();
        for record in records {
            let Some(alias) = record.meta.alias.clone() else {
                unaliased.push(record);
                continue;
            };
            let key = (record.owner_uid, record.owner_pkg.clone(), alias);
            match canonical_aliases.get(&key) {
                Some(existing)
                    if (existing.generation, existing.handle_id)
                        >= (record.generation, record.handle_id) =>
                {
                    duplicate_ids.push(record.handle_id);
                }
                Some(_) => {
                    let loser = canonical_aliases.insert(key, record);
                    if let Some(loser) = loser {
                        duplicate_ids.push(loser.handle_id);
                    }
                }
                None => {
                    canonical_aliases.insert(key, record);
                }
            }
        }
        let mut next_handles: HashMap<i64, HandleRecord> = HashMap::new();
        for record in unaliased
            .into_iter()
            .chain(canonical_aliases.into_values())
        {
            next_handles.insert(record.handle_id, record);
        }
        for duplicate in duplicate_ids {
            unlink_handle_file(dir, duplicate).map_err(|_| storage_unavailable_error())?;
        }
        self.state.handles = next_handles;
        let caller_pid = raydo_parcel::calling_pid();
        let retired_ids: Vec<i64> = self
            .state
            .handles
            .keys()
            .filter(|id| self.state.retired.contains_key(id))
            .copied()
            .collect();
        for old_id in retired_ids {
            let Some(old) = self.state.handles.get(&old_id).cloned() else {
                continue;
            };
            let mut fresh = old;
            fresh.handle_id = self.mint_handle_id();
            fresh.generation = fresh
                .generation
                .checked_add(1)
                .ok_or_else(stale_handle_error)?;
            if caller_pid > 0 {
                fresh.owner_pid = caller_pid;
            }
            write_handle_file(dir, &fresh).map_err(|_| storage_unavailable_error())?;
            unlink_handle_file(dir, old_id).map_err(|_| storage_unavailable_error())?;
            self.state.handles.remove(&old_id);
            self.state.handles.insert(fresh.handle_id, fresh);
        }
        rustix::fs::fsync(dir).map_err(|_| storage_unavailable_error())?;
        // Keep every active operation whose owner, handle and generation still
        // survive the reload unchanged. Only changed/deleted records (or dead
        // callers already dropped by process_died) lose their operations.
        self.state.operations.retain(|_, op| {
            self.state
                .handles
                .get(&op.handle_id)
                .map_or(false, |record| {
                    record.owner_uid == op.owner_uid
                        && record.owner_pkg == op.owner_pkg
                        && record.generation == op.generation
                })
        });
        Ok(())
    }

    fn ensure_loaded(&mut self) -> Result<()> {
        if self.state.loaded {
            return Ok(());
        }
        let Some(vault) = self.state.vault.clone() else {
            self.state.loaded = true;
            return Ok(());
        };
        if !vault.exists() {
            self.state.loaded = true;
            return Ok(());
        }
        let dir = self.lock_vault(false)?;
        self.reload_from_dir(&dir)?;
        self.state.loaded = true;
        Ok(())
    }

    /// Take the vault lock, rescan persisted state, and return the open vault
    /// directory for one atomic mutation. The lock drops with the returned fd.
    fn lock_vault_for_write(&mut self) -> Result<OwnedFd> {
        let dir = self.lock_vault(true)?;
        self.reload_from_dir(&dir)?;
        self.state.loaded = true;
        Ok(dir)
    }

    fn lock_vault_existing(&mut self) -> Result<OwnedFd> {
        let dir = self.lock_vault(false)?;
        self.reload_from_dir(&dir)?;
        self.state.loaded = true;
        Ok(dir)
    }

    fn op_generate_symmetric(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let spec = Self::read_key_spec(data)?;
        let meta = Self::meta_from_spec(spec, ENTRY_SECRET, ORIGIN_GENERATED)?;
        if meta.entry_type != ENTRY_SECRET || !is_symmetric_algorithm(&meta.alg) {
            return Err(invalid_request_error());
        }
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        let dir = self.lock_vault_for_write()?;
        let secret = random_bytes((meta.key_size / 8) as usize)?;
        let record = HandleRecord {
            handle_id: 0,
            generation: 0,
            kind: ENTRY_SECRET,
            owner_uid,
            owner_pkg,
            owner_pid,
            meta,
            secret,
            public: Vec::new(),
            chain: Vec::new(),
        };
        let record = self.commit_record(&dir, record)?;
        Ok(OwnerReply::Stored(record))
    }

    fn op_generate_asymmetric(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let spec = Self::read_key_spec(data)?;
        let meta = Self::meta_from_spec(spec, ENTRY_PRIVATE, ORIGIN_GENERATED)?;
        if !is_asymmetric_algorithm(&meta.alg) {
            return Err(invalid_request_error());
        }
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        let dir = self.lock_vault_for_write()?;
        let alias = meta.alias.clone().ok_or_else(invalid_request_error)?;
        let (secret, public, cert) =
            generate_asymmetric_material(&meta.alg, meta.key_size, &alias, &meta)?;
        let record = HandleRecord {
            handle_id: 0,
            generation: 0,
            kind: ENTRY_PRIVATE,
            owner_uid,
            owner_pkg,
            owner_pid,
            meta,
            secret,
            public,
            chain: vec![cert],
        };
        let record = self.commit_record(&dir, record)?;
        Ok(OwnerReply::Stored(record))
    }

    fn op_import_entry(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let alias = Self::read_alias(data)?;
        let entry_type = data.read_int32().map_err(|_| invalid_request_error())?;
        let alg = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        let key_size = data.read_int32().map_err(|_| invalid_request_error())?;
        let purposes = data.read_int32().map_err(|_| invalid_request_error())?;
        let block_modes = Self::read_string_list(data)?;
        let enc_paddings = Self::read_string_list(data)?;
        let sig_paddings = Self::read_string_list(data)?;
        let digests = Self::read_string_list(data)?;
        let randomized_encryption_required = Self::read_bool(data)?;
        let valid_start = data.read_int64().map_err(|_| invalid_request_error())?;
        let valid_end_origination = data.read_int64().map_err(|_| invalid_request_error())?;
        let valid_end_consumption = data.read_int64().map_err(|_| invalid_request_error())?;
        let secret = Self::read_byte_array_limit(data, MAX_KEY_BYTES)?;
        let public = Self::read_byte_array_limit(data, MAX_KEY_BYTES)?;
        let chain = Self::read_chain(data)?;
        let mut meta = KeyMeta {
            entry_type,
            alias: Some(alias),
            alg,
            key_size,
            purposes,
            origin: ORIGIN_IMPORTED,
            valid_start,
            valid_end_origination,
            valid_end_consumption,
            block_modes,
            enc_paddings,
            sig_paddings,
            digests,
            randomized_encryption_required,
            created_at: now_ms(),
        };
        match entry_type {
            ENTRY_SECRET => {
                if secret.is_empty() || !public.is_empty() || !chain.is_empty() {
                    return Err(invalid_request_error());
                }
                if !is_symmetric_algorithm(&meta.alg)
                    || secret.len() > MAX_KEY_BYTES
                    || (meta.key_size / 8) as usize != secret.len()
                {
                    return Err(invalid_request_error());
                }
            }
            ENTRY_PRIVATE => {
                if secret.is_empty() || public.is_empty() || chain.is_empty() {
                    return Err(invalid_request_error());
                }
                if !is_asymmetric_algorithm(&meta.alg) || meta.key_size <= 0 {
                    return Err(invalid_request_error());
                }
            }
            ENTRY_CERTIFICATE => {
                if !secret.is_empty() || !public.is_empty() || chain.len() != 1 {
                    return Err(invalid_request_error());
                }
                meta.alg.clear();
                meta.key_size = 0;
                meta.purposes = 0;
                meta.valid_start = 0;
                meta.valid_end_origination = 0;
                meta.valid_end_consumption = 0;
                meta.block_modes.clear();
                meta.enc_paddings.clear();
                meta.sig_paddings.clear();
                meta.digests.clear();
                meta.randomized_encryption_required = true;
            }
            _ => return Err(invalid_request_error()),
        }
        validate_meta(&meta)?;
        if entry_type == ENTRY_PRIVATE
            && !validate_private_import_material(
                &secret,
                &public,
                &chain[0],
                &meta.alg,
                meta.key_size,
            )
        {
            return Err(invalid_request_error());
        }
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        let dir = self.lock_vault_for_write()?;
        let record = HandleRecord {
            handle_id: 0,
            generation: 0,
            kind: entry_type,
            owner_uid,
            owner_pkg,
            owner_pid,
            meta,
            secret,
            public,
            chain,
        };
        let record = self.commit_record(&dir, record)?;
        Ok(OwnerReply::Stored(record))
    }

    fn op_lookup_alias(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let alias = Self::read_alias(data)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let found = self
            .find_alias_handle(owner_uid, &owner_pkg, &alias)
            .cloned();
        Ok(OwnerReply::LookedUp(found))
    }

    fn op_get_info(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let record = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        Ok(OwnerReply::Info(record))
    }

    fn op_delete_alias(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let alias = Self::read_alias(data)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        if !vault.exists() {
            self.ensure_loaded()?;
            return Ok(OwnerReply::DeletedAlias(false));
        }
        let dir = self.lock_vault_existing()?;
        let Some(record) = self
            .find_alias_handle(owner_uid, &owner_pkg, &alias)
            .cloned()
        else {
            return Ok(OwnerReply::DeletedAlias(false));
        };
        if unlink_handle_file(&dir, record.handle_id).is_err() {
            self.recover_after_storage_failure(&dir)?;
            return Err(storage_unavailable_error());
        }
        if dir_sync_after_unlink_fails(&dir) {
            self.invalidate_loaded_state();
            self.retire(record.handle_id, record.owner_uid, record.owner_pkg);
            self.reload_from_dir(&dir)?;
            return Err(storage_unavailable_error());
        }
        self.state.handles.remove(&record.handle_id);
        self.clear_handle_operations(record.handle_id);
        self.retire(record.handle_id, record.owner_uid, record.owner_pkg);
        Ok(OwnerReply::DeletedAlias(true))
    }

    fn op_list_aliases(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let mut aliases: Vec<String> = self
            .state
            .handles
            .values()
            .filter(|record| record.owner_uid == owner_uid && record.owner_pkg == owner_pkg)
            .filter_map(|record| record.meta.alias.clone())
            .collect();
        aliases.sort();
        aliases.dedup();
        if aliases.len() > MAX_ALIAS_LIST {
            return Err(storage_unavailable_error());
        }
        Ok(OwnerReply::Aliases(aliases))
    }

    fn op_contains_alias(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let alias = Self::read_alias(data)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let exists = self
            .find_alias_handle(owner_uid, &owner_pkg, &alias)
            .is_some();
        Ok(OwnerReply::Contains(exists))
    }

    fn op_ping(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        self.resolve_caller(&claimed)?;
        Ok(OwnerReply::Pong)
    }

    fn op_begin(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let kind_raw = data.read_int32().map_err(|_| invalid_request_error())?;
        let kind = match kind_raw {
            1 => OpKind::CipherEncrypt,
            2 => OpKind::CipherDecrypt,
            3 => OpKind::Mac,
            4 => OpKind::Sign,
            _ => return Err(invalid_request_error()),
        };
        let transform = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .ok_or_else(invalid_request_error)?;
        if transform.is_empty() || transform.len() > 128 {
            return Err(invalid_request_error());
        }
        let iv = Self::read_byte_array_limit(data, 64)?;
        let tag_len_raw = data.read_int32().map_err(|_| invalid_request_error())?;
        if !(0..=128).contains(&tag_len_raw) {
            return Err(invalid_request_error());
        }
        let tag_len = tag_len_raw as usize;
        let oaep_digest = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .filter(|value| !value.is_empty());
        let oaep_mgf_digest = data
            .read_string16()
            .map_err(|_| invalid_request_error())?
            .filter(|value| !value.is_empty());
        let oaep_label = Self::read_byte_array_limit(data, 1024)?;
        let oaep = OaepParameterSet {
            digest: oaep_digest,
            mgf_digest: oaep_mgf_digest,
            label: oaep_label,
        };
        let (owner_uid, owner_pkg, caller_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let record = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        let now = self.caller_now_ms(caller_pid);
        let (effective_iv, effective_tag_len, effective_oaep) =
            match validate_operation_begin(&record, kind, &transform, &iv, tag_len, &oaep, now) {
                Ok(value) => value,
                Err(refusal) => {
                    return Ok(OwnerReply::Operation {
                        op_id: 0,
                        status: refusal.code,
                        detail: refusal.detail,
                        data: Vec::new(),
                    })
                }
            };
        let op_id = self.mint_op_id()?;
        self.state.operations.insert(
            op_id,
            OperationState {
                owner_uid,
                owner_pkg,
                caller_pid,
                handle_id,
                generation,
                kind,
                transform,
                iv: effective_iv.clone(),
                tag_len: effective_tag_len,
                oaep_digest: effective_oaep.0,
                oaep_mgf_digest: effective_oaep.1,
                data: Vec::new(),
                aad: Vec::new(),
                started: false,
            },
        );
        Ok(OwnerReply::Operation {
            op_id,
            status: op_status::OK,
            detail: String::new(),
            data: effective_iv,
        })
    }

    fn op_update_aad(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let op_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let aad = Self::read_byte_array_limit(data, MAX_OP_DATA)?;
        let (owner_uid, owner_pkg, caller_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let Some(op) = self.state.operations.get(&op_id) else {
            return Err(stale_handle_error());
        };
        if op.owner_uid != owner_uid
            || op.owner_pkg != owner_pkg
            || op.caller_pid != caller_pid
        {
            return Err(foreign_handle_error());
        }
        let handle_id = op.handle_id;
        let generation = op.generation;
        if self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)
            .is_err()
        {
            self.state.operations.remove(&op_id);
            return Err(stale_handle_error());
        }
        let Some(op) = self.state.operations.get_mut(&op_id) else {
            return Err(stale_handle_error());
        };
        let is_gcm_cipher = matches!(op.kind, OpKind::CipherEncrypt | OpKind::CipherDecrypt)
            && parse_cipher_transform(&op.transform)
                .map(|(alg, mode, _)| alg.eq_ignore_ascii_case("AES") && mode.eq_ignore_ascii_case("GCM"))
                .unwrap_or(false);
        if !is_gcm_cipher || op.started {
            return Ok(OwnerReply::Operation {
                op_id: 0,
                status: op_status::UNSUPPORTED,
                detail: "associated data is not supported for this operation".to_string(),
                data: Vec::new(),
            });
        }
        if op.aad.len().saturating_add(aad.len()) > MAX_OP_DATA {
            return Err(invalid_request_error());
        }
        op.aad.extend_from_slice(&aad);
        Ok(OwnerReply::Operation {
            op_id: 0,
            status: op_status::OK,
            detail: String::new(),
            data: Vec::new(),
        })
    }

    fn op_update(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let op_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let input = Self::read_byte_array_limit(data, MAX_OP_DATA)?;
        let (owner_uid, owner_pkg, caller_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let Some(op) = self.state.operations.get(&op_id) else {
            return Err(stale_handle_error());
        };
        if op.owner_uid != owner_uid
            || op.owner_pkg != owner_pkg
            || op.caller_pid != caller_pid
        {
            return Err(foreign_handle_error());
        }
        let handle_id = op.handle_id;
        let generation = op.generation;
        if self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)
            .is_err()
        {
            self.state.operations.remove(&op_id);
            return Err(stale_handle_error());
        }
        let Some(op) = self.state.operations.get_mut(&op_id) else {
            return Err(stale_handle_error());
        };
        if op.data.len().saturating_add(input.len()) > MAX_OP_DATA {
            return Err(invalid_request_error());
        }
        op.data.extend_from_slice(&input);
        op.started = true;
        Ok(OwnerReply::Operation {
            op_id: 0,
            status: op_status::OK,
            detail: String::new(),
            data: Vec::new(),
        })
    }

    fn op_finish(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let op_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let final_input = Self::read_byte_array_limit(data, MAX_OP_DATA)?;
        let (owner_uid, owner_pkg, caller_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let Some(op) = self.state.operations.get(&op_id) else {
            return Err(stale_handle_error());
        };
        if op.owner_uid != owner_uid
            || op.owner_pkg != owner_pkg
            || op.caller_pid != caller_pid
        {
            return Err(foreign_handle_error());
        }
        let Some(op) = self.state.operations.remove(&op_id) else {
            return Err(stale_handle_error());
        };
        let record = self
            .authorize(op.handle_id, op.generation, owner_uid, &owner_pkg)?
            .clone();
        if let Err(refusal) = check_validity(
            &record.meta,
            op.kind == OpKind::CipherDecrypt,
            self.caller_now_ms(caller_pid),
        ) {
            return Ok(OwnerReply::Operation {
                op_id: 0,
                status: refusal.code,
                detail: refusal.detail,
                data: Vec::new(),
            });
        }
        let mut input = op.data.clone();
        if input.len().saturating_add(final_input.len()) > MAX_OP_DATA {
            return Err(invalid_request_error());
        }
        input.extend_from_slice(&final_input);
        let vault = self.state.vault.clone();
        match execute_operation(&record, &op, &input, vault.as_deref()) {
            Ok(output) => Ok(OwnerReply::Operation {
                op_id: 0,
                status: op_status::OK,
                detail: String::new(),
                data: output,
            }),
            Err(refusal) => Ok(OwnerReply::Operation {
                op_id: 0,
                status: refusal.code,
                detail: refusal.detail,
                data: Vec::new(),
            }),
        }
    }

    fn op_abort(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let op_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, caller_pid) = self.resolve_caller(&claimed)?;
        if let Some(op) = self.state.operations.get(&op_id) {
            if op.owner_uid != owner_uid
                || op.owner_pkg != owner_pkg
                || op.caller_pid != caller_pid
            {
                return Err(foreign_handle_error());
            }
            self.state.operations.remove(&op_id);
        }
        Ok(OwnerReply::Operation {
            op_id: 0,
            status: op_status::OK,
            detail: String::new(),
            data: Vec::new(),
        })
    }
}

impl ServiceObject for KeystoreOwnerService {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        args: &[crate::value::Value],
    ) -> Result<CallResult> {
        let _ = args;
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
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != SERVICE_DESCRIPTOR {
            return Ok(false);
        }
        let outcome = match code {
            op::CREATE => self.op_create(data)?,
            op::PROBE => self.op_probe(data)?,
            op::ROTATE => self.op_rotate(data)?,
            op::DELETE => self.op_delete(data)?,
            op::GENERATE_SYMMETRIC => self.op_generate_symmetric(data)?,
            op::GENERATE_ASYMMETRIC => self.op_generate_asymmetric(data)?,
            op::IMPORT_ENTRY => self.op_import_entry(data)?,
            op::LOOKUP_ALIAS => self.op_lookup_alias(data)?,
            op::GET_INFO => self.op_get_info(data)?,
            op::DELETE_ALIAS => self.op_delete_alias(data)?,
            op::LIST_ALIASES => self.op_list_aliases(data)?,
            op::CONTAINS_ALIAS => self.op_contains_alias(data)?,
            op::BEGIN => self.op_begin(data)?,
            op::UPDATE_AAD => self.op_update_aad(data)?,
            op::UPDATE => self.op_update(data)?,
            op::FINISH => self.op_finish(data)?,
            op::ABORT => self.op_abort(data)?,
            op::PING => self.op_ping(data)?,
            _ => return Ok(false),
        };
        write_no_exception(reply);
        match outcome {
            OwnerReply::Created {
                handle_id,
                generation,
            } => {
                reply.write_int64(handle_id);
                reply.write_int32(generation);
            }
            OwnerReply::Probed { kind, public } => {
                reply.write_int32(kind);
                reply
                    .write_byte_array(Some(&public))
                    .map_err(ServiceError::Parcel)?;
            }
            OwnerReply::Rotated { generation } => {
                reply.write_int32(generation);
            }
            OwnerReply::Deleted => {}
            OwnerReply::Stored(record) => write_info_reply(reply, &record)?,
            OwnerReply::LookedUp(Some(record)) => {
                reply.write_int32(1);
                write_info_reply(reply, &record)?;
            }
            OwnerReply::LookedUp(None) => {
                reply.write_int32(0);
            }
            OwnerReply::Info(record) => write_info_reply(reply, &record)?,
            OwnerReply::DeletedAlias(deleted) => {
                reply.write_int32(if deleted { 1 } else { 0 });
            }
            OwnerReply::Aliases(aliases) => {
                reply.write_int32(aliases.len() as i32);
                for alias in aliases {
                    reply.write_string16(&alias).map_err(ServiceError::Parcel)?;
                }
            }
            OwnerReply::Contains(contains) => {
                reply.write_int32(if contains { 1 } else { 0 });
            }
            OwnerReply::Pong => {
                reply.write_int32(1);
            }
            OwnerReply::Operation {
                op_id,
                status,
                detail,
                data,
            } => {
                reply.write_int64(op_id);
                reply.write_int32(status);
                reply.write_string16(&detail).map_err(ServiceError::Parcel)?;
                reply
                    .write_byte_array(Some(&data))
                    .map_err(ServiceError::Parcel)?;
            }
        }
        Ok(true)
    }

    fn process_died(&mut self, pid: i32) -> Vec<raydo_parcel::BinderId> {
        if pid <= 0 {
            return Vec::new();
        }
        let dead: Vec<i64> = self
            .state
            .handles
            .values()
            .filter(|record| record.owner_pid == pid)
            .map(|record| record.handle_id)
            .collect();
        // Active handles and their in-memory secret material go with the dead
        // process. Vault records stay for the Session lifetime so a `scope:
        // task` restart can preserve app data; `SessionData` removes the whole
        // vault on session destroy and `scope: app` reset.
        self.state
            .operations
            .retain(|_, op| op.caller_pid != pid);
        for handle_id in dead {
            if let Some(record) = self.state.handles.remove(&handle_id) {
                self.retire(handle_id, record.owner_uid, record.owner_pkg);
            }
        }
        // A later call rescans the vault so persisted aliases of the dead
        // process can be re-homed to fresh handles while the old IDs stay
        // retired and stale.
        if !self.state.retired.is_empty() {
            self.state.loaded = false;
        }
        Vec::new()
    }
}

fn parse_cipher_transform(transform: &str) -> Option<(&str, &str, &str)> {
    let mut parts = transform.split('/');
    let alg = parts.next()?;
    let mode = parts.next()?;
    let padding = parts.next()?;
    if parts.next().is_some() || alg.is_empty() || mode.is_empty() || padding.is_empty() {
        return None;
    }
    Some((alg, mode, padding))
}

fn canonical_cipher_padding(padding: &str) -> Option<&'static str> {
    if padding.eq_ignore_ascii_case("NoPadding") {
        Some("NoPadding")
    } else if padding.eq_ignore_ascii_case("PKCS5Padding")
        || padding.eq_ignore_ascii_case("PKCS7Padding")
    {
        Some("PKCS7Padding")
    } else if padding.eq_ignore_ascii_case("PKCS1Padding") {
        Some("PKCS1Padding")
    } else if padding.eq_ignore_ascii_case("OAEPPadding")
        || (padding.len() >= 8 && padding[..8].eq_ignore_ascii_case("OAEPWith"))
    {
        Some("OAEPPadding")
    } else {
        None
    }
}

fn oaep_digest_from_padding(padding: &str) -> Option<&'static str> {
    let upper = padding.to_ascii_uppercase();
    if upper.contains("SHA-256") || upper.contains("SHA256") {
        Some("SHA-256")
    } else if upper.contains("SHA-224") || upper.contains("SHA224") {
        Some("SHA-224")
    } else if upper.contains("SHA-384") || upper.contains("SHA384") {
        Some("SHA-384")
    } else if upper.contains("SHA-512") || upper.contains("SHA512") {
        Some("SHA-512")
    } else if upper.contains("SHA-1") || upper.contains("SHA1") || upper == "OAEPPADDING" {
        Some("SHA-1")
    } else {
        None
    }
}

fn implicit_hmac_digest(alg: &str) -> Option<&'static str> {
    match alg {
        "HmacSHA1" => Some("SHA-1"),
        "HmacSHA256" => Some("SHA-256"),
        "HmacSHA384" => Some("SHA-384"),
        "HmacSHA512" => Some("SHA-512"),
        _ => None,
    }
}

fn check_validity(meta: &KeyMeta, consumption: bool, now: i64) -> KsResult<()> {
    if meta.valid_start > 0 && now < meta.valid_start {
        return Err(KsRefusal::new(
            op_status::KEY_NOT_YET_VALID,
            "key not yet valid",
        ));
    }
    let end = if consumption {
        meta.valid_end_consumption
    } else {
        meta.valid_end_origination
    };
    if end > 0 && now > end {
        return Err(KsRefusal::new(op_status::KEY_EXPIRED, "key expired"));
    }
    Ok(())
}

fn require_purpose(meta: &KeyMeta, purpose: i32) -> KsResult<()> {
    if meta.purposes & purpose == 0 {
        return Err(KsRefusal::new(
            op_status::INCOMPATIBLE_PURPOSE,
            "key does not permit this operation purpose",
        ));
    }
    Ok(())
}

fn parse_sig_transform(transform: &str) -> Option<(String, String, Option<String>)> {
    let upper = transform.to_ascii_uppercase();
    let with = upper.find("WITH")?;
    let digest_token = &upper[..with];
    let digest = match digest_token {
        "SHA1" | "SHA-1" => "SHA-1",
        "SHA224" | "SHA-224" => "SHA-224",
        "SHA256" | "SHA-256" => "SHA-256",
        "SHA384" | "SHA-384" => "SHA-384",
        "SHA512" | "SHA-512" => "SHA-512",
        "MD5" => "MD5",
        "NONE" => "NONE",
        _ => return None,
    };
    let rest = &transform[with + 4..];
    let (alg, padding) = match rest.split_once('/') {
        Some((alg, pad)) => (alg, Some(pad.to_string())),
        None => (rest, None),
    };
    let key_alg = if alg.eq_ignore_ascii_case("RSA") {
        "RSA".to_string()
    } else if alg.eq_ignore_ascii_case("ECDSA") {
        "EC".to_string()
    } else {
        alg.to_ascii_uppercase()
    };
    Some((digest.to_string(), key_alg, padding))
}

fn normalize_oaep_digest(digest: &str) -> Option<&'static str> {
    let upper = digest.to_ascii_uppercase();
    match upper.as_str() {
        "SHA-1" | "SHA1" => Some("SHA-1"),
        "SHA-224" | "SHA224" => Some("SHA-224"),
        "SHA-256" | "SHA256" => Some("SHA-256"),
        "SHA-384" | "SHA384" => Some("SHA-384"),
        "SHA-512" | "SHA512" => Some("SHA-512"),
        _ => None,
    }
}

fn validate_operation_begin(
    record: &HandleRecord,
    kind: OpKind,
    transform: &str,
    iv: &[u8],
    tag_len: usize,
    oaep: &OaepParameterSet,
    now: i64,
) -> KsResult<(Vec<u8>, usize, (Option<String>, Option<String>))> {
    let meta = &record.meta;
    let has_oaep_parameters =
        oaep.digest.is_some() || oaep.mgf_digest.is_some() || !oaep.label.is_empty();
    let is_rsa_oaep = matches!(kind, OpKind::CipherEncrypt | OpKind::CipherDecrypt)
        && meta.alg == "RSA"
        && parse_cipher_transform(transform)
            .map(|(alg, _, padding)| {
                alg.eq_ignore_ascii_case("RSA")
                    && canonical_cipher_padding(padding) == Some("OAEPPadding")
            })
            .unwrap_or(false);
    if has_oaep_parameters && !is_rsa_oaep {
        return Err(KsRefusal::new(
            op_status::INCOMPATIBLE_PADDING,
            "OAEP parameters require RSA OAEP",
        ));
    }
    match kind {
        OpKind::Mac => {
            if record.kind != ENTRY_SECRET || !meta.alg.starts_with("Hmac") {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "key algorithm cannot perform MAC",
                ));
            }
            check_validity(meta, false, now)?;
            require_purpose(meta, PURPOSE_SIGN)?;
            if !meta.alg.eq_ignore_ascii_case(transform) {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "key algorithm cannot perform this MAC",
                ));
            }
            let implied = implicit_hmac_digest(&meta.alg).ok_or_else(|| {
                KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "unsupported MAC algorithm",
                )
            })?;
            if !contains_ignore_case(&meta.digests, implied) {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_DIGEST,
                    "MAC digest is not permitted for this key",
                ));
            }
            if !iv.is_empty() || tag_len != 0 {
                return Err(KsRefusal::new(
                    op_status::UNSUPPORTED,
                    "MAC parameters are not supported",
                ));
            }
            Ok((Vec::new(), 0, (None, None)))
        }
        OpKind::Sign => {
            if record.kind != ENTRY_PRIVATE {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "key is not an asymmetric signing key",
                ));
            }
            check_validity(meta, false, now)?;
            require_purpose(meta, PURPOSE_SIGN)?;
            let Some((digest, key_alg, padding)) = parse_sig_transform(transform) else {
                return Err(KsRefusal::new(
                    op_status::UNSUPPORTED,
                    "unsupported signature transformation",
                ));
            };
            if !key_alg.eq_ignore_ascii_case(&meta.alg) {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "key algorithm cannot perform this signature",
                ));
            }
            if !contains_ignore_case(&meta.digests, &digest) {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_DIGEST,
                    "signature digest is not permitted for this key",
                ));
            }
            if meta.alg == "RSA" {
                let required_pad = match padding.as_deref() {
                    None => "PKCS1",
                    Some(pad) if pad.eq_ignore_ascii_case("PSS") => "PSS",
                    Some(_) => {
                        return Err(KsRefusal::new(
                            op_status::INCOMPATIBLE_PADDING,
                            "unsupported signature padding",
                        ))
                    }
                };
                if !contains_ignore_case(&meta.sig_paddings, required_pad) {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "signature padding is not permitted for this key",
                    ));
                }
            } else if padding.is_some() {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_PADDING,
                    "signature padding is not permitted for this key",
                ));
            }
            if !iv.is_empty() || tag_len != 0 {
                return Err(KsRefusal::new(
                    op_status::UNSUPPORTED,
                    "signature parameters are not supported",
                ));
            }
            Ok((Vec::new(), 0, (None, None)))
        }
        OpKind::CipherEncrypt | OpKind::CipherDecrypt => {
            let encrypting = kind == OpKind::CipherEncrypt;
            check_validity(meta, !encrypting, now)?;
            require_purpose(
                meta,
                if encrypting {
                    PURPOSE_ENCRYPT
                } else {
                    PURPOSE_DECRYPT
                },
            )?;
            let Some((ref transform_alg, mode, padding_raw)) = parse_cipher_transform(transform)
            else {
                return Err(KsRefusal::new(
                    op_status::UNSUPPORTED,
                    "unsupported cipher transformation",
                ));
            };
            if !transform_alg.eq_ignore_ascii_case(&meta.alg) {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_ALGORITHM,
                    "key algorithm cannot perform this cipher operation",
                ));
            }
            if meta.alg == "AES" {
                if record.kind != ENTRY_SECRET {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_ALGORITHM,
                        "key is not an AES secret key",
                    ));
                }
                if !contains_ignore_case(&meta.block_modes, mode) {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_BLOCK_MODE,
                        "block mode is not permitted for this key",
                    ));
                }
                let Some(padding) = canonical_cipher_padding(padding_raw) else {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "padding is not permitted for this key",
                    ));
                };
                if !contains_ignore_case(&meta.enc_paddings, padding) {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "padding is not permitted for this key",
                    ));
                }
                let upper_mode = mode.to_ascii_uppercase();
                let (effective_iv, effective_tag) = match upper_mode.as_str() {
                    "GCM" => {
                        if padding != "NoPadding" {
                            return Err(KsRefusal::new(
                                op_status::INCOMPATIBLE_PADDING,
                                "GCM requires NoPadding",
                            ));
                        }
                        let tlen_bits = if tag_len == 0 { 128 } else { tag_len };
                        if !matches!(tlen_bits, 96 | 104 | 112 | 120 | 128) {
                            return Err(KsRefusal::new(
                                op_status::INVALID_NONCE,
                                "invalid GCM tag length",
                            ));
                        }
                        let nonce = if encrypting {
                            if !iv.is_empty() {
                                if meta.randomized_encryption_required {
                                    return Err(KsRefusal::new(
                                        op_status::CALLER_NONCE_PROHIBITED,
                                        "Caller-provided IV not permitted",
                                    ));
                                }
                                if iv.len() != 12 {
                                    return Err(KsRefusal::new(
                                        op_status::INVALID_NONCE,
                                        "Invalid IV",
                                    ));
                                }
                                iv.to_vec()
                            } else {
                                random_bytes(12).map_err(|_| {
                                    KsRefusal::new(
                                        op_status::INVALID_KEY,
                                        "random source unavailable",
                                    )
                                })?
                            }
                        } else {
                            if iv.len() != 12 {
                                return Err(KsRefusal::new(
                                    op_status::INVALID_NONCE,
                                    "Invalid IV",
                                ));
                            }
                            iv.to_vec()
                        };
                        (nonce, tlen_bits / 8)
                    }
                    "CBC" | "CTR" => {
                        if tag_len != 0 {
                            return Err(KsRefusal::new(
                                op_status::UNSUPPORTED,
                                "cipher parameters are not supported",
                            ));
                        }
                        if upper_mode == "CTR" && padding != "NoPadding" {
                            return Err(KsRefusal::new(
                                op_status::INCOMPATIBLE_PADDING,
                                "CTR requires NoPadding",
                            ));
                        }
                        let block_iv = if encrypting {
                            if !iv.is_empty() {
                                if meta.randomized_encryption_required {
                                    return Err(KsRefusal::new(
                                        op_status::CALLER_NONCE_PROHIBITED,
                                        "Caller-provided IV not permitted",
                                    ));
                                }
                                if iv.len() != 16 {
                                    return Err(KsRefusal::new(
                                        op_status::INVALID_NONCE,
                                        "Invalid IV",
                                    ));
                                }
                                iv.to_vec()
                            } else {
                                random_bytes(16).map_err(|_| {
                                    KsRefusal::new(
                                        op_status::INVALID_KEY,
                                        "random source unavailable",
                                    )
                                })?
                            }
                        } else {
                            if iv.len() != 16 {
                                return Err(KsRefusal::new(
                                    op_status::INVALID_NONCE,
                                    "Invalid IV",
                                ));
                            }
                            iv.to_vec()
                        };
                        (block_iv, 0)
                    }
                    "ECB" => {
                        if !iv.is_empty() {
                            return Err(KsRefusal::new(
                                op_status::INVALID_NONCE,
                                "Invalid IV",
                            ));
                        }
                        if tag_len != 0 {
                            return Err(KsRefusal::new(
                                op_status::UNSUPPORTED,
                                "cipher parameters are not supported",
                            ));
                        }
                        (Vec::new(), 0)
                    }
                    _ => {
                        return Err(KsRefusal::new(
                            op_status::INCOMPATIBLE_BLOCK_MODE,
                            "unsupported AES block mode",
                        ))
                    }
                };
                Ok((effective_iv, effective_tag, (None, None)))
            } else if meta.alg == "RSA" {
                if record.kind != ENTRY_PRIVATE {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_ALGORITHM,
                        "key is not an RSA private key",
                    ));
                }
                if !mode.eq_ignore_ascii_case("ECB") && !mode.eq_ignore_ascii_case("None") {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_BLOCK_MODE,
                        "block mode is not permitted for this key",
                    ));
                }
                if !meta.block_modes.is_empty()
                    && !mode.eq_ignore_ascii_case("None")
                    && !contains_ignore_case(&meta.block_modes, mode)
                {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_BLOCK_MODE,
                        "block mode is not permitted for this key",
                    ));
                }
                let Some(padding) = canonical_cipher_padding(padding_raw) else {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "padding is not permitted for this key",
                    ));
                };
                if !contains_ignore_case(&meta.enc_paddings, padding) {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "padding is not permitted for this key",
                    ));
                }
                let mut effective_oaep_digest: Option<String> = None;
                let mut effective_oaep_mgf: Option<String> = None;
                if padding == "OAEPPadding" {
                    let has_explicit = oaep.digest.is_some()
                        || oaep.mgf_digest.is_some()
                        || !oaep.label.is_empty();
                    if !oaep.label.is_empty() {
                        return Err(KsRefusal::new(
                            op_status::UNSUPPORTED,
                            "OAEP label is not supported",
                        ));
                    }
                    let digest = match oaep.digest.as_deref() {
                        Some(raw) => normalize_oaep_digest(raw).ok_or_else(|| {
                            KsRefusal::new(
                                op_status::INCOMPATIBLE_DIGEST,
                                "unsupported OAEP digest",
                            )
                        })?,
                        None => oaep_digest_from_padding(padding_raw).ok_or_else(|| {
                            KsRefusal::new(
                                op_status::INCOMPATIBLE_DIGEST,
                                "unsupported OAEP digest",
                            )
                        })?,
                    };
                    if !contains_ignore_case(&meta.digests, digest) {
                        return Err(KsRefusal::new(
                            op_status::INCOMPATIBLE_DIGEST,
                            "OAEP digest is not permitted for this key",
                        ));
                    }
                    let mgf_digest = match oaep.mgf_digest.as_deref() {
                        Some(raw) => normalize_oaep_digest(raw).ok_or_else(|| {
                            KsRefusal::new(
                                op_status::INCOMPATIBLE_DIGEST,
                                "unsupported OAEP MGF1 digest",
                            )
                        })?,
                        None => digest,
                    };
                    if has_explicit {
                        effective_oaep_digest = Some(digest.to_string());
                        effective_oaep_mgf = Some(mgf_digest.to_string());
                    }
                }
                if encrypting
                    && meta.randomized_encryption_required
                    && padding == "NoPadding"
                {
                    return Err(KsRefusal::new(
                        op_status::INCOMPATIBLE_PADDING,
                        "NoPadding is not permitted for randomized encryption",
                    ));
                }
                if !iv.is_empty() || tag_len != 0 {
                    return Err(KsRefusal::new(
                        op_status::UNSUPPORTED,
                        "cipher parameters are not supported",
                    ));
                }
                Ok((
                    Vec::new(),
                    0,
                    (effective_oaep_digest, effective_oaep_mgf),
                ))
            } else {
                Err(KsRefusal::new(
                    op_status::UNSUPPORTED,
                    "unsupported cipher algorithm",
                ))
            }
        }
    }
}

fn aes_gcm_seal(
    key: &[u8],
    nonce: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_len: usize,
) -> KsResult<Vec<u8>> {
    macro_rules! seal {
        ($aes:ty, $tag:ty) => {{
            let cipher =
                <aes_gcm::AesGcm<$aes, U12, $tag> as GcmKeyInit>::new_from_slice(key)
                    .map_err(|_| {
                        KsRefusal::new(op_status::INVALID_KEY, "invalid AES key length")
                    })?;
            let nonce =
                aes_gcm::Nonce::<U12>::clone_from_slice(nonce);
            let mut buf = data.to_vec();
            let tag = cipher
                .encrypt_in_place_detached(&nonce, aad, &mut buf)
                .map_err(|_| KsRefusal::new(op_status::INVALID_KEY, "AEAD error"))?;
            buf.extend_from_slice(&tag);
            Ok(buf)
        }};
    }
    macro_rules! by_tag {
        ($aes:ty) => {
            match tag_len {
                12 => seal!($aes, U12),
                13 => seal!($aes, U13),
                14 => seal!($aes, U14),
                15 => seal!($aes, U15),
                16 => seal!($aes, U16),
                _ => Err(KsRefusal::new(
                    op_status::INVALID_NONCE,
                    "invalid GCM tag length",
                )),
            }
        };
    }
    match key.len() {
        16 => by_tag!(Aes128),
        24 => by_tag!(Aes192),
        32 => by_tag!(Aes256),
        _ => Err(KsRefusal::new(
            op_status::INVALID_KEY,
            "invalid AES key length",
        )),
    }
}

fn aes_gcm_open(
    key: &[u8],
    nonce: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_len: usize,
) -> KsResult<Vec<u8>> {
    if data.len() < tag_len {
        return Err(KsRefusal::new(
            op_status::AEAD_BAD_TAG,
            "AEAD tag is missing",
        ));
    }
    let split = data.len() - tag_len;
    let (ciphertext, tag_bytes) = data.split_at(split);
    macro_rules! open {
        ($aes:ty, $tag:ty) => {{
            let cipher =
                <aes_gcm::AesGcm<$aes, U12, $tag> as GcmKeyInit>::new_from_slice(key)
                    .map_err(|_| {
                        KsRefusal::new(op_status::INVALID_KEY, "invalid AES key length")
                    })?;
            let nonce = aes_gcm::Nonce::<U12>::clone_from_slice(nonce);
            let tag = aes_gcm::Tag::<$tag>::clone_from_slice(tag_bytes);
            let mut buf = ciphertext.to_vec();
            cipher
                .decrypt_in_place_detached(&nonce, aad, &mut buf, &tag)
                .map_err(|_| {
                    KsRefusal::new(op_status::AEAD_BAD_TAG, "AEAD authentication failed")
                })?;
            Ok(buf)
        }};
    }
    macro_rules! by_tag {
        ($aes:ty) => {
            match tag_len {
                12 => open!($aes, U12),
                13 => open!($aes, U13),
                14 => open!($aes, U14),
                15 => open!($aes, U15),
                16 => open!($aes, U16),
                _ => Err(KsRefusal::new(
                    op_status::INVALID_NONCE,
                    "invalid GCM tag length",
                )),
            }
        };
    }
    match key.len() {
        16 => by_tag!(Aes128),
        24 => by_tag!(Aes192),
        32 => by_tag!(Aes256),
        _ => Err(KsRefusal::new(
            op_status::INVALID_KEY,
            "invalid AES key length",
        )),
    }
}

fn aes_cbc_or_ecb(
    key: &[u8],
    iv: &[u8],
    padding: &str,
    data: &[u8],
    encrypt: bool,
    ecb: bool,
) -> KsResult<Vec<u8>> {
    if !encrypt && data.is_empty() {
        return Err(KsRefusal::new(
            op_status::ILLEGAL_BLOCK_SIZE,
            "input must not be empty",
        ));
    }
    if padding == "NoPadding" && data.len() % 16 != 0 {
        return Err(KsRefusal::new(
            op_status::ILLEGAL_BLOCK_SIZE,
            "input length is not a multiple of the block size",
        ));
    }
    if ecb {
        let padded = if encrypt && padding == "PKCS7Padding" {
            let pad = 16 - (data.len() % 16);
            let mut out = data.to_vec();
            out.extend(std::iter::repeat(pad as u8).take(pad));
            out
        } else {
            data.to_vec()
        };
        let mut out = padded;
        macro_rules! ecb_enc {
            ($aes:ty) => {{
                let cipher = <$aes as AesKeyInit>::new_from_slice(key)
                    .map_err(|_| KsRefusal::new(op_status::INVALID_KEY, "invalid AES key"))?;
                for chunk in out.chunks_exact_mut(16) {
                    let block = GenericArray::from_mut_slice(chunk);
                    cipher.encrypt_block(block);
                }
            }};
        }
        macro_rules! ecb_dec {
            ($aes:ty) => {{
                let cipher = <$aes as AesKeyInit>::new_from_slice(key)
                    .map_err(|_| KsRefusal::new(op_status::INVALID_KEY, "invalid AES key"))?;
                for chunk in out.chunks_exact_mut(16) {
                    let block = GenericArray::from_mut_slice(chunk);
                    cipher.decrypt_block(block);
                }
            }};
        }
        if encrypt {
            match key.len() {
                16 => ecb_enc!(Aes128),
                24 => ecb_enc!(Aes192),
                32 => ecb_enc!(Aes256),
                _ => {
                    return Err(KsRefusal::new(
                        op_status::INVALID_KEY,
                        "invalid AES key length",
                    ))
                }
            }
        } else {
            match key.len() {
                16 => ecb_dec!(Aes128),
                24 => ecb_dec!(Aes192),
                32 => ecb_dec!(Aes256),
                _ => {
                    return Err(KsRefusal::new(
                        op_status::INVALID_KEY,
                        "invalid AES key length",
                    ))
                }
            }
        }
        if encrypt {
            return Ok(out);
        }
        if padding == "PKCS7Padding" {
            return unpad_pkcs7(out);
        }
        return Ok(out);
    }
    macro_rules! cbc_enc {
        ($aes:ty, $pad:ty) => {{
            let enc = cbc::Encryptor::<$aes>::new_from_slices(key, iv).map_err(|_| {
                KsRefusal::new(op_status::INVALID_NONCE, "Invalid IV or key length")
            })?;
            Ok(enc.encrypt_padded_vec_mut::<$pad>(data))
        }};
    }
    macro_rules! cbc_dec {
        ($aes:ty, $pad:ty) => {{
            let dec = cbc::Decryptor::<$aes>::new_from_slices(key, iv).map_err(|_| {
                KsRefusal::new(op_status::INVALID_NONCE, "Invalid IV or key length")
            })?;
            dec.decrypt_padded_vec_mut::<$pad>(data).map_err(|_| {
                KsRefusal::new(op_status::BAD_PADDING, "bad padding")
            })
        }};
    }
    if encrypt {
        match (key.len(), padding) {
            (16, "PKCS7Padding") => cbc_enc!(Aes128, Pkcs7),
            (24, "PKCS7Padding") => cbc_enc!(Aes192, Pkcs7),
            (32, "PKCS7Padding") => cbc_enc!(Aes256, Pkcs7),
            (16, "NoPadding") => cbc_enc!(Aes128, NoPadding),
            (24, "NoPadding") => cbc_enc!(Aes192, NoPadding),
            (32, "NoPadding") => cbc_enc!(Aes256, NoPadding),
            _ => Err(KsRefusal::new(
                op_status::INVALID_KEY,
                "invalid AES key length",
            )),
        }
    } else {
        match (key.len(), padding) {
            (16, "PKCS7Padding") => cbc_dec!(Aes128, Pkcs7),
            (24, "PKCS7Padding") => cbc_dec!(Aes192, Pkcs7),
            (32, "PKCS7Padding") => cbc_dec!(Aes256, Pkcs7),
            (16, "NoPadding") => cbc_dec!(Aes128, NoPadding),
            (24, "NoPadding") => cbc_dec!(Aes192, NoPadding),
            (32, "NoPadding") => cbc_dec!(Aes256, NoPadding),
            _ => Err(KsRefusal::new(
                op_status::INVALID_KEY,
                "invalid AES key length",
            )),
        }
    }
}

fn unpad_pkcs7(mut data: Vec<u8>) -> KsResult<Vec<u8>> {
    let Some(&pad) = data.last() else {
        return Err(KsRefusal::new(
            op_status::ILLEGAL_BLOCK_SIZE,
            "input must not be empty",
        ));
    };
    let pad = usize::from(pad);
    if pad == 0 || pad > 16 || pad > data.len() {
        return Err(KsRefusal::new(op_status::BAD_PADDING, "bad padding"));
    }
    let start = data.len() - pad;
    if data[start..].iter().any(|&byte| usize::from(byte) != pad) {
        return Err(KsRefusal::new(op_status::BAD_PADDING, "bad padding"));
    }
    data.truncate(start);
    Ok(data)
}

fn aes_ctr(key: &[u8], iv: &[u8], data: &[u8]) -> KsResult<Vec<u8>> {
    let mut out = data.to_vec();
    macro_rules! ctr {
        ($aes:ty) => {{
            let mut cipher = ctr::Ctr128BE::<$aes>::new_from_slices(key, iv).map_err(|_| {
                KsRefusal::new(op_status::INVALID_NONCE, "Invalid IV or key length")
            })?;
            cipher.apply_keystream(&mut out);
        }};
    }
    match key.len() {
        16 => ctr!(Aes128),
        24 => ctr!(Aes192),
        32 => ctr!(Aes256),
        _ => {
            return Err(KsRefusal::new(
                op_status::INVALID_KEY,
                "invalid AES key length",
            ))
        }
    }
    Ok(out)
}

fn hmac_tag(key: &[u8], alg: &str, data: &[u8]) -> KsResult<Vec<u8>> {
    macro_rules! hmac_with {
        ($hash:ty) => {{
            let mut mac = <Hmac<$hash> as Mac>::new_from_slice(key).map_err(|_| {
                KsRefusal::new(op_status::INVALID_KEY, "invalid HMAC key")
            })?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }};
    }
    match alg {
        "HmacSHA1" => hmac_with!(Sha1),
        "HmacSHA256" => hmac_with!(Sha256),
        "HmacSHA384" => hmac_with!(Sha384),
        "HmacSHA512" => hmac_with!(Sha512),
        _ => Err(KsRefusal::new(
            op_status::UNSUPPORTED,
            "unsupported MAC algorithm",
        )),
    }
}

fn openssl_pipe(args: &[&str], stdin: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut command = Command::new("openssl");
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    if let Some(mut pipe) = child.stdin.take() {
        if pipe.write_all(stdin).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() || output.stdout.len() > max_out {
        return None;
    }
    Some(output.stdout)
}

struct OperationKeyTemp {
    dir: OwnedFd,
    file: OwnedFd,
    name: String,
    path: PathBuf,
}

impl OperationKeyTemp {
    fn path(&self) -> &Path {
        &self.path
    }

    /// Overwrite the held descriptor with zeros, truncate it, then unlink the
    /// original name relative to the held vault directory descriptor. Never
    /// reopens the path by name.
    fn wipe_and_unlink(self) -> bool {
        let len = rustix::fs::fstat(&self.file)
            .map(|stat| stat.st_size.max(0) as usize)
            .unwrap_or(0);
        let zeros = [0u8; 8192];
        let mut offset = 0usize;
        while offset < len {
            let chunk = (len - offset).min(zeros.len());
            match rustix::io::pwrite(&self.file, &zeros[..chunk], offset as u64) {
                Ok(0) => break,
                Ok(written) => offset += written,
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
        let _ = rustix::fs::ftruncate(&self.file, 0);
        let _ = rustix::fs::fsync(&self.file);
        match rustix::fs::unlinkat(
            &self.dir,
            &self.name,
            rustix::fs::AtFlags::empty(),
        ) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => true,
            Err(error) => {
                eprintln!(
                    "raydo keystore: cannot unlink operation key temp: {}",
                    io::Error::from(error)
                );
                false
            }
        }
    }
}

fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

fn temp_owner_token() -> String {
    let pid = std::process::id();
    let start = process_start_ticks(pid).unwrap_or(0);
    format!("{pid}.{start}")
}

fn op_key_temp_name() -> String {
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    format!(".op-key-{}.{}.tmp", temp_owner_token(), seq)
}

fn write_operation_key_temp(vault: Option<&Path>, material: &[u8]) -> KsResult<OperationKeyTemp> {
    let vault = vault.ok_or_else(|| {
        KsRefusal::new(op_status::INVALID_KEY, "keystore vault is unavailable")
    })?;
    let dir = open_vault_dir(vault, false).map_err(|_| {
        KsRefusal::new(op_status::INVALID_KEY, "cannot stage operation key")
    })?;
    let name = op_key_temp_name();
    let file = rustix::fs::openat(
        &dir,
        &name,
        rustix::fs::OFlags::WRONLY
            | rustix::fs::OFlags::CREATE
            | rustix::fs::OFlags::EXCL
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::from_raw_mode(0o600),
    )
    .map_err(|_| KsRefusal::new(op_status::INVALID_KEY, "cannot stage operation key"))?;
    let mut written = 0usize;
    while written < material.len() {
        match rustix::io::write(&file, &material[written..]) {
            Ok(0) => {
                let _ = rustix::fs::unlinkat(&dir, &name, rustix::fs::AtFlags::empty());
                return Err(KsRefusal::new(
                    op_status::INVALID_KEY,
                    "cannot stage operation key",
                ));
            }
            Ok(count) => written += count,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => {
                let _ = rustix::fs::unlinkat(&dir, &name, rustix::fs::AtFlags::empty());
                return Err(KsRefusal::new(
                    op_status::INVALID_KEY,
                    "cannot stage operation key",
                ));
            }
        }
    }
    Ok(OperationKeyTemp {
        dir,
        file,
        name: name.clone(),
        path: vault.join(name),
    })
}

fn openssl_digest_name(digest: &str) -> Option<&'static str> {
    match digest {
        "SHA-1" => Some("sha1"),
        "SHA-224" => Some("sha224"),
        "SHA-256" => Some("sha256"),
        "SHA-384" => Some("sha384"),
        "SHA-512" => Some("sha512"),
        _ => None,
    }
}

fn execute_cipher(
    record: &HandleRecord,
    op: &OperationState,
    data: &[u8],
    vault: Option<&Path>,
) -> KsResult<Vec<u8>> {
    let Some((transform_alg, mode, padding_raw)) = parse_cipher_transform(&op.transform) else {
        return Err(KsRefusal::new(
            op_status::UNSUPPORTED,
            "unsupported cipher transformation",
        ));
    };
    let encrypting = op.kind == OpKind::CipherEncrypt;
    if transform_alg.eq_ignore_ascii_case("AES") {
        let Some(padding) = canonical_cipher_padding(padding_raw) else {
            return Err(KsRefusal::new(
                op_status::INCOMPATIBLE_PADDING,
                "unsupported padding",
            ));
        };
        match mode.to_ascii_uppercase().as_str() {
            "GCM" => {
                if encrypting {
                    aes_gcm_seal(&record.secret, &op.iv, &op.aad, data, op.tag_len)
                } else {
                    aes_gcm_open(&record.secret, &op.iv, &op.aad, data, op.tag_len)
                }
            }
            "CBC" => aes_cbc_or_ecb(&record.secret, &op.iv, padding, data, encrypting, false),
            "ECB" => aes_cbc_or_ecb(&record.secret, &op.iv, padding, data, encrypting, true),
            "CTR" => aes_ctr(&record.secret, &op.iv, data),
            _ => Err(KsRefusal::new(
                op_status::INCOMPATIBLE_BLOCK_MODE,
                "unsupported AES block mode",
            )),
        }
    } else if transform_alg.eq_ignore_ascii_case("RSA") {
        let Some(padding) = canonical_cipher_padding(padding_raw) else {
            return Err(KsRefusal::new(
                op_status::INCOMPATIBLE_PADDING,
                "unsupported RSA padding",
            ));
        };
        let modulus_len = (record.meta.key_size / 8).max(0) as usize;
        let mut input = data.to_vec();
        if encrypting {
            if padding == "PKCS1Padding" {
                if input.len() + 11 > modulus_len {
                    return Err(KsRefusal::new(
                        op_status::ILLEGAL_BLOCK_SIZE,
                        "RSA input length must not exceed modulus size minus 11",
                    ));
                }
                let mut block = Vec::with_capacity(modulus_len);
                block.push(0);
                block.push(1);
                block.resize(modulus_len - input.len() - 1, 0xff);
                block.push(0);
                block.extend_from_slice(&input);
                input = block;
            } else if padding == "NoPadding" {
                if input.len() != modulus_len {
                    return Err(KsRefusal::new(
                        op_status::ILLEGAL_BLOCK_SIZE,
                        "RSA input length must match the modulus size",
                    ));
                }
            } else if padding == "OAEPPadding" {
                return Err(KsRefusal::new(
                    op_status::INCOMPATIBLE_PADDING,
                    "OAEP encryption is not permitted for a private key",
                ));
            }
            if input.is_empty() {
                return Err(KsRefusal::new(
                    op_status::ILLEGAL_BLOCK_SIZE,
                    "input must not be empty",
                ));
            }
        }
        let key_temp = write_operation_key_temp(vault, &record.secret)?;
        let key_path = key_temp.path().to_string_lossy().into_owned();
        let mut options: Vec<String> = vec![
            "pkeyutl".to_string(),
            "-decrypt".to_string(),
            "-keyform".to_string(),
            "DER".to_string(),
            "-inkey".to_string(),
            key_path,
        ];
        if padding == "OAEPPadding" {
            let transform_digest = oaep_digest_from_padding(padding_raw).unwrap_or("SHA-1");
            let digest = op
                .oaep_digest
                .as_deref()
                .unwrap_or(transform_digest);
            let mgf_digest = op
                .oaep_mgf_digest
                .as_deref()
                .unwrap_or(digest);
            let md = openssl_digest_name(digest).unwrap_or("sha1");
            let mgf_md = openssl_digest_name(mgf_digest).unwrap_or(md);
            options.extend([
                "-pkeyopt".to_string(),
                "rsa_padding_mode:oaep".to_string(),
                "-pkeyopt".to_string(),
                format!("rsa_oaep_md:{md}"),
                "-pkeyopt".to_string(),
                format!("rsa_mgf1_md:{mgf_md}"),
            ]);
        } else {
            options.extend(["-pkeyopt".to_string(), "rsa_padding_mode:none".to_string()]);
        }
        let args: Vec<&str> = options.iter().map(String::as_str).collect();
        let max_out = modulus_len.max(4096) + 64;
        let result = openssl_pipe(&args, &input, max_out);
        if !key_temp.wipe_and_unlink() {
            return Err(KsRefusal::new(
                op_status::INVALID_KEY,
                "cannot remove operation key",
            ));
        }
        match result {
            Some(output) if encrypting => {
                if output.is_empty() {
                    Err(KsRefusal::new(
                        op_status::ILLEGAL_BLOCK_SIZE,
                        "RSA encryption failed",
                    ))
                } else {
                    Ok(output)
                }
            }
            Some(output) if padding == "PKCS1Padding" => {
                if output.len() != modulus_len {
                    return Err(KsRefusal::new(
                        op_status::BAD_PADDING,
                        "RSA decryption failed",
                    ));
                }
                rsa_pkcs1_unpad(&output).ok_or_else(|| {
                    KsRefusal::new(op_status::BAD_PADDING, "RSA decryption failed")
                })
            }
            Some(output) => Ok(output),
            None => {
                if encrypting {
                    Err(KsRefusal::new(
                        op_status::ILLEGAL_BLOCK_SIZE,
                        "RSA encryption failed",
                    ))
                } else {
                    Err(KsRefusal::new(
                        op_status::BAD_PADDING,
                        "RSA decryption failed",
                    ))
                }
            }
        }
    } else {
        Err(KsRefusal::new(
            op_status::UNSUPPORTED,
            "unsupported cipher algorithm",
        ))
    }
}

fn rsa_pkcs1_unpad(block: &[u8]) -> Option<Vec<u8>> {
    if block.len() < 11 || block[0] != 0x00 || block[1] != 0x02 {
        return None;
    }
    let sep = block[2..].iter().position(|&byte| byte == 0)? + 2;
    if sep < 10 {
        return None;
    }
    Some(block[sep + 1..].to_vec())
}

fn execute_sign(
    record: &HandleRecord,
    op: &OperationState,
    data: &[u8],
    vault: Option<&Path>,
) -> KsResult<Vec<u8>> {
    let Some((digest, key_alg, padding)) = parse_sig_transform(&op.transform) else {
        return Err(KsRefusal::new(
            op_status::UNSUPPORTED,
            "unsupported signature transformation",
        ));
    };
    if !key_alg.eq_ignore_ascii_case(&record.meta.alg) {
        return Err(KsRefusal::new(
            op_status::INCOMPATIBLE_ALGORITHM,
            "key algorithm cannot perform this signature",
        ));
    }
    let key_temp = write_operation_key_temp(vault, &record.secret)?;
    let key_path = key_temp.path().to_string_lossy().into_owned();
    let result = if digest == "NONE" {
        let options = vec![
            "pkeyutl".to_string(),
            "-sign".to_string(),
            "-keyform".to_string(),
            "DER".to_string(),
            "-inkey".to_string(),
            key_path,
        ];
        let args: Vec<&str> = options.iter().map(String::as_str).collect();
        openssl_pipe(&args, data, MAX_KEY_BYTES)
    } else {
        let Some(md) = openssl_digest_name(&digest) else {
            let _ = key_temp.wipe_and_unlink();
            return Err(KsRefusal::new(
                op_status::INCOMPATIBLE_DIGEST,
                "unsupported signature digest",
            ));
        };
        let mut options = vec![
            "dgst".to_string(),
            format!("-{md}"),
            "-sign".to_string(),
            key_path,
            "-keyform".to_string(),
            "DER".to_string(),
        ];
        if key_alg == "RSA" && padding.as_deref().map(|p| p.eq_ignore_ascii_case("PSS")).unwrap_or(false) {
            options.extend([
                "-sigopt".to_string(),
                "rsa_padding_mode:pss".to_string(),
                "-sigopt".to_string(),
                "rsa_pss_saltlen:digest".to_string(),
            ]);
        }
        let args: Vec<&str> = options.iter().map(String::as_str).collect();
        openssl_pipe(&args, data, MAX_KEY_BYTES)
    };
    if !key_temp.wipe_and_unlink() {
        return Err(KsRefusal::new(
            op_status::INVALID_KEY,
            "cannot remove operation key",
        ));
    }
    match result {
        Some(output) if !output.is_empty() => Ok(output),
        _ => Err(KsRefusal::new(
            op_status::SIGNATURE_ERROR,
            "signature operation failed",
        )),
    }
}

fn execute_operation(
    record: &HandleRecord,
    op: &OperationState,
    input: &[u8],
    vault: Option<&Path>,
) -> KsResult<Vec<u8>> {
    match op.kind {
        OpKind::CipherEncrypt | OpKind::CipherDecrypt => {
            execute_cipher(record, op, input, vault)
        }
        OpKind::Mac => hmac_tag(&record.secret, &record.meta.alg, input),
        OpKind::Sign => execute_sign(record, op, input, vault),
    }
}

fn temp_is_orphan(pid: u32, start_ticks: Option<u64>) -> bool {
    match start_ticks {
        Some(start_ticks) => process_start_ticks(pid) != Some(start_ticks),
        None => {
            pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists()
        }
    }
}

/// True when `name` is a crashed-writer temp. New names carry the owner PID's
/// start time so a reused live PID is still recognized as a different process;
/// legacy names without a start time fall back to a PID liveness check.
fn is_orphaned_temp(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix(".tmp.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() >= 3 {
            let pid = parts[0].parse::<u32>().ok();
            let start = parts[1].parse::<u64>().ok();
            return match (pid, start) {
                (Some(pid), Some(start)) => temp_is_orphan(pid, Some(start)),
                _ => false,
            };
        }
        return parts
            .first()
            .and_then(|pid| pid.parse::<u32>().ok())
            .map(|pid| temp_is_orphan(pid, None))
            .unwrap_or(false);
    }
    if let Some(rest) = name.strip_prefix(".op-key-") {
        let rest = rest.strip_suffix(".tmp").unwrap_or(rest);
        if rest.contains('-') {
            return rest
                .split('-')
                .next()
                .and_then(|pid| pid.parse::<u32>().ok())
                .map(|pid| temp_is_orphan(pid, None))
                .unwrap_or(false);
        }
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() >= 3 {
            let pid = parts[0].parse::<u32>().ok();
            let start = parts[1].parse::<u64>().ok();
            return match (pid, start) {
                (Some(pid), Some(start)) => temp_is_orphan(pid, Some(start)),
                _ => false,
            };
        }
    }
    false
}

fn handle_file_name(handle_id: i64) -> String {
    format!("{:016x}.key", handle_id as u64)
}

fn parse_handle_file_name(name: &str) -> Option<i64> {
    let stem = name.strip_suffix(".key")?;
    if stem.len() != 16 || !stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let id = i64::from_str_radix(stem, 16).ok()?;
    if id <= 0 {
        None
    } else {
        Some(id)
    }
}

fn validate_alias(alias: &str) -> Result<()> {
    if alias.is_empty()
        || alias.len() > MAX_ALIAS_LEN
        || alias.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
    {
        return Err(invalid_request_error());
    }
    Ok(())
}

fn is_symmetric_algorithm(alg: &str) -> bool {
    matches!(
        alg,
        "AES" | "HmacSHA1" | "HmacSHA256" | "HmacSHA384" | "HmacSHA512"
    )
}

fn is_asymmetric_algorithm(alg: &str) -> bool {
    matches!(alg, "RSA" | "EC")
}

fn implied_hmac_digest(alg: &str) -> Option<&'static str> {
    match alg {
        "HmacSHA1" => Some("SHA-1"),
        "HmacSHA256" => Some("SHA-256"),
        "HmacSHA384" => Some("SHA-384"),
        "HmacSHA512" => Some("SHA-512"),
        _ => None,
    }
}

fn allowed_purposes(alg: &str) -> i32 {
    match alg {
        "RSA" => {
            PURPOSE_ENCRYPT
                | PURPOSE_DECRYPT
                | PURPOSE_SIGN
                | PURPOSE_VERIFY
                | PURPOSE_WRAP_KEY
        }
        "EC" => PURPOSE_SIGN | PURPOSE_VERIFY | PURPOSE_AGREE_KEY,
        "HmacSHA1" | "HmacSHA256" | "HmacSHA384" | "HmacSHA512" => PURPOSE_SIGN | PURPOSE_VERIFY,
        "AES" => PURPOSE_ENCRYPT | PURPOSE_DECRYPT | PURPOSE_WRAP_KEY,
        _ => 0,
    }
}

fn known_digest(digest: &str) -> bool {
    matches!(
        digest,
        "SHA-1" | "SHA-224" | "SHA-256" | "SHA-384" | "SHA-512" | "MD5" | "NONE"
    )
}

fn contains_ignore_case(list: &[String], want: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(want))
}

fn validate_meta(meta: &KeyMeta) -> Result<()> {
    if record_meta_valid(meta) {
        Ok(())
    } else {
        Err(invalid_request_error())
    }
}

fn record_meta_valid(meta: &KeyMeta) -> bool {
    if meta.entry_type < ENTRY_GENERIC
        || meta.entry_type > ENTRY_CERTIFICATE
        || meta.key_size < 0
        || meta.purposes < 0
        || meta.valid_start < 0
        || meta.valid_end_origination < 0
        || meta.valid_end_consumption < 0
        || meta.created_at < 0
        || (meta.origin != ORIGIN_GENERATED && meta.origin != ORIGIN_IMPORTED)
    {
        return false;
    }
    for list in [
        &meta.block_modes,
        &meta.enc_paddings,
        &meta.sig_paddings,
        &meta.digests,
    ] {
        if list.len() > MAX_LIST_ITEMS
            || list.iter().any(|item| item.is_empty() || item.len() > 64)
        {
            return false;
        }
    }
    if meta.entry_type == ENTRY_GENERIC {
        return true;
    }
    let Some(alias) = meta.alias.as_deref() else {
        return false;
    };
    if validate_alias(alias).is_err() {
        return false;
    }
    if meta.valid_start > 0 {
        if meta.valid_end_origination > 0 && meta.valid_end_origination < meta.valid_start {
            return false;
        }
        if meta.valid_end_consumption > 0 && meta.valid_end_consumption < meta.valid_start {
            return false;
        }
    }
    match meta.entry_type {
        ENTRY_SECRET => {
            if !is_symmetric_algorithm(&meta.alg)
                || meta.purposes == 0
                || meta.purposes & !allowed_purposes(&meta.alg) != 0
            {
                return false;
            }
            if meta.alg == "AES" {
                if !matches!(meta.key_size, 128 | 192 | 256)
                    || !meta.sig_paddings.is_empty()
                    || meta
                        .block_modes
                        .iter()
                        .any(|mode| !matches!(mode.as_str(), "GCM" | "CBC" | "CTR" | "ECB"))
                    || meta
                        .enc_paddings
                        .iter()
                        .any(|pad| !matches!(pad.as_str(), "NoPadding" | "PKCS7Padding"))
                    || meta.digests.iter().any(|digest| !known_digest(digest))
                {
                    return false;
                }
                if meta.purposes & PURPOSE_ENCRYPT != 0
                    && meta.randomized_encryption_required
                    && contains_ignore_case(&meta.block_modes, "ECB")
                {
                    return false;
                }
            } else {
                let Some(implied) = implied_hmac_digest(&meta.alg) else {
                    return false;
                };
                if !(64..=512).contains(&meta.key_size)
                    || meta.key_size % 8 != 0
                    || !meta.block_modes.is_empty()
                    || !meta.enc_paddings.is_empty()
                    || !meta.sig_paddings.is_empty()
                    || meta.digests.len() != 1
                    || meta.digests[0] != implied
                {
                    return false;
                }
            }
        }
        ENTRY_PRIVATE => {
            if !is_asymmetric_algorithm(&meta.alg)
                || meta.key_size <= 0
                || meta.purposes == 0
                || meta.purposes & !allowed_purposes(&meta.alg) != 0
                || meta.digests.iter().any(|digest| !known_digest(digest))
            {
                return false;
            }
            if meta.alg == "RSA" {
                if meta.key_size < 512
                    || meta.key_size > 8192
                    || meta.key_size % 8 != 0
                    || meta
                        .block_modes
                        .iter()
                        .any(|mode| !mode.eq_ignore_ascii_case("ECB"))
                    || meta.enc_paddings.iter().any(|pad| {
                        !matches!(pad.as_str(), "NoPadding" | "PKCS1Padding" | "OAEPPadding")
                    })
                    || meta
                        .sig_paddings
                        .iter()
                        .any(|pad| !matches!(pad.as_str(), "PKCS1" | "PSS"))
                {
                    return false;
                }
                if meta.purposes & PURPOSE_ENCRYPT != 0
                    && meta.randomized_encryption_required
                    && contains_ignore_case(&meta.enc_paddings, "NoPadding")
                {
                    return false;
                }
            } else {
                if !matches!(meta.key_size, 224 | 256 | 384 | 521)
                    || !meta.block_modes.is_empty()
                    || !meta.enc_paddings.is_empty()
                    || !meta.sig_paddings.is_empty()
                {
                    return false;
                }
            }
        }
        ENTRY_CERTIFICATE => {
            if !meta.alg.is_empty()
                || meta.key_size != 0
                || meta.purposes != 0
                || !meta.block_modes.is_empty()
                || !meta.enc_paddings.is_empty()
                || !meta.sig_paddings.is_empty()
                || !meta.digests.is_empty()
                || !meta.randomized_encryption_required
            {
                return false;
            }
        }
        _ => return false,
    }
    true
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

fn crypto_unavailable_error() -> ServiceError {
    ServiceError::android(EX_ILLEGAL_STATE, "keystore key generation failed")
}

fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut out = vec![0u8; len];
    let mut file = File::open("/dev/urandom").map_err(|_| crypto_unavailable_error())?;
    file.read_exact(&mut out)
        .map_err(|_| crypto_unavailable_error())?;
    Ok(out)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

fn format_cert_time(ms: i64) -> String {
    let secs = ms.max(0).div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}Z",
        year, month, day, hour, minute, second
    )
}

fn escape_subject_cn(alias: &str) -> String {
    let mut out = String::with_capacity(alias.len());
    for ch in alias.chars() {
        if ch == '/' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn run_openssl(args: &[&str], stdin: Option<&[u8]>, max_out: usize) -> Result<Vec<u8>> {
    let mut command = Command::new("openssl");
    command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|_| crypto_unavailable_error())?;
    if let Some(input) = stdin {
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(crypto_unavailable_error)?;
        pipe.write_all(input)
            .map_err(|_| crypto_unavailable_error())?;
        drop(pipe);
    }
    let output = child
        .wait_with_output()
        .map_err(|_| crypto_unavailable_error())?;
    if !output.status.success() || output.stdout.is_empty() || output.stdout.len() > max_out {
        return Err(crypto_unavailable_error());
    }
    Ok(output.stdout)
}

fn ec_curve_name(bits: i32) -> Option<&'static str> {
    match bits {
        224 => Some("secp224r1"),
        256 => Some("prime256v1"),
        384 => Some("secp384r1"),
        521 => Some("secp521r1"),
        _ => None,
    }
}

/// Generate a PKCS#8 private key DER, SubjectPublicKeyInfo DER and self-signed
/// X.509 certificate DER entirely through host `openssl` stdin/stdout pipes.
/// Key material never enters argv, the environment or logs.
fn generate_asymmetric_material(
    alg: &str,
    key_size: i32,
    alias: &str,
    meta: &KeyMeta,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let private_der = if alg == "RSA" {
        let bits = format!("rsa_keygen_bits:{}", key_size);
        run_openssl(
            &[
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                &bits,
                "-outform",
                "DER",
            ],
            None,
            MAX_KEY_BYTES,
        )?
    } else if alg == "EC" {
        let curve = ec_curve_name(key_size).ok_or_else(invalid_request_error)?;
        let option = format!("ec_paramgen_curve:{}", curve);
        run_openssl(
            &[
                "genpkey",
                "-algorithm",
                "EC",
                "-pkeyopt",
                &option,
                "-outform",
                "DER",
            ],
            None,
            MAX_KEY_BYTES,
        )?
    } else {
        return Err(invalid_request_error());
    };
    let public_der = run_openssl(
        &[
            "pkey",
            "-inform",
            "DER",
            "-in",
            "/dev/stdin",
            "-pubout",
            "-outform",
            "DER",
        ],
        Some(&private_der),
        MAX_KEY_BYTES,
    )?;
    let start = if meta.valid_start > 0 {
        meta.valid_start
    } else {
        meta.created_at
    };
    let end_hint = if meta.valid_end_consumption > 0 {
        meta.valid_end_consumption
    } else {
        meta.valid_end_origination
    };
    let end = if end_hint > start {
        end_hint
    } else {
        start.saturating_add(30 * 365 * 86_400 * 1000)
    };
    let not_before = format_cert_time(start);
    let not_after = format_cert_time(end);
    let subject = format!("/CN={}", escape_subject_cn(alias));
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed) as u128;
    let serial = format!("0x{:x}", ((meta.created_at.max(1) as u128) << 24 ^ seq) | 1);
    let cert_der = run_openssl(
        &[
            "req",
            "-new",
            "-x509",
            "-key",
            "/dev/stdin",
            "-subj",
            &subject,
            "-set_serial",
            &serial,
            "-not_before",
            &not_before,
            "-not_after",
            &not_after,
            "-sha256",
            "-outform",
            "DER",
        ],
        Some(&private_der),
        MAX_CERT_BYTES,
    )?;
    Ok((private_der, public_der, cert_der))
}

fn write_string_list_reply(reply: &mut Parcel, items: &[String]) -> Result<()> {
    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
    reply
        .write_string16_array(Some(&refs))
        .map_err(ServiceError::Parcel)
}

fn write_info_reply(reply: &mut Parcel, record: &HandleRecord) -> Result<()> {
    reply.write_int64(record.handle_id);
    reply.write_int32(record.generation);
    reply.write_int32(record.meta.entry_type);
    match record.meta.alias.as_deref() {
        Some(alias) => {
            reply.write_int32(1);
            reply.write_string16(alias).map_err(ServiceError::Parcel)?;
        }
        None => reply.write_int32(0),
    }
    reply
        .write_string16(&record.meta.alg)
        .map_err(ServiceError::Parcel)?;
    reply.write_int32(record.meta.key_size);
    reply.write_int32(record.meta.purposes);
    reply.write_int32(record.meta.origin);
    reply.write_int64(record.meta.valid_start);
    reply.write_int64(record.meta.valid_end_origination);
    reply.write_int64(record.meta.valid_end_consumption);
    write_string_list_reply(reply, &record.meta.block_modes)?;
    write_string_list_reply(reply, &record.meta.enc_paddings)?;
    write_string_list_reply(reply, &record.meta.sig_paddings)?;
    write_string_list_reply(reply, &record.meta.digests)?;
    reply.write_int32(if record.meta.randomized_encryption_required {
        1
    } else {
        0
    });
    reply.write_int64(record.meta.created_at);
    reply
        .write_byte_array(Some(&record.public))
        .map_err(ServiceError::Parcel)?;
    reply.write_int32(record.chain.len() as i32);
    for cert in &record.chain {
        reply
            .write_byte_array(Some(cert))
            .map_err(ServiceError::Parcel)?;
    }
    Ok(())
}

fn validate_vault_stat(stat: &rustix::fs::Stat) -> io::Result<()> {
    let euid = rustix::process::geteuid().as_raw();
    if !rustix::fs::FileType::from_raw_mode(stat.st_mode).is_dir()
        || stat.st_uid != euid
        || (stat.st_mode & 0o7777) != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "keystore vault directory is not a private owned directory",
        ));
    }
    Ok(())
}

fn validate_file_stat(stat: &rustix::fs::Stat) -> io::Result<()> {
    let euid = rustix::process::geteuid().as_raw();
    if !rustix::fs::FileType::from_raw_mode(stat.st_mode).is_file()
        || stat.st_uid != euid
        || (stat.st_mode & 0o7777) != 0o600
        || stat.st_size <= 0
        || stat.st_size > MAX_FILE_BYTES as i64
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "keystore vault file is not a private regular file",
        ));
    }
    Ok(())
}

/// Open (and with `create`, make) the vault directory without following a
/// symlink at the final component. New directories are forced to `0700`;
/// existing directories must be owned by the Session Controller user and have
/// exactly mode `0700`.
fn open_vault_dir(path: &Path, create: bool) -> io::Result<OwnedFd> {
    let name = path
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "vault path has no name"))?;
    if name == "." || name == ".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "vault path has an invalid name",
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "vault path has no parent"))?;
    let parent_fd = rustix::fs::open(
        parent,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let mut created = false;
    if create {
        match rustix::fs::mkdirat(
            &parent_fd,
            name,
            rustix::fs::Mode::from_raw_mode(0o700),
        ) {
            Ok(()) => created = true,
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io::Error::from(error)),
        }
    }
    let fd = rustix::fs::openat(
        &parent_fd,
        name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?;
    if created {
        rustix::fs::fchmod(&fd, rustix::fs::Mode::from_raw_mode(0o700))
            .map_err(io::Error::from)?;
    }
    let stat = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
    validate_vault_stat(&stat)?;
    Ok(fd)
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_bytes_field(out: &mut Vec<u8>, bytes: &[u8]) {
    push_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

fn push_str_field(out: &mut Vec<u8>, value: &str) {
    push_bytes_field(out, value.as_bytes());
}

fn push_string_list(out: &mut Vec<u8>, list: &[String]) {
    push_u32(out, list.len() as u32);
    for item in list {
        push_str_field(out, item);
    }
}

fn encode_handle(record: &HandleRecord) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        8 + 8 + 4 + 4 + 4 + 4 + 4
            + record.owner_pkg.len()
            + record.meta.alg.len()
            + record.secret.len()
            + record.public.len(),
    );
    out.extend_from_slice(VAULT_MAGIC);
    push_i64(&mut out, record.handle_id);
    push_i32(&mut out, record.generation);
    push_i32(&mut out, record.kind);
    push_u32(&mut out, record.owner_uid);
    push_i32(&mut out, record.owner_pid);
    push_str_field(&mut out, &record.owner_pkg);
    let meta = &record.meta;
    push_i32(&mut out, meta.entry_type);
    match meta.alias.as_deref() {
        Some(alias) => {
            out.push(1);
            push_str_field(&mut out, alias);
        }
        None => out.push(0),
    }
    push_str_field(&mut out, &meta.alg);
    push_i32(&mut out, meta.key_size);
    push_i32(&mut out, meta.purposes);
    push_i32(&mut out, meta.origin);
    push_i64(&mut out, meta.valid_start);
    push_i64(&mut out, meta.valid_end_origination);
    push_i64(&mut out, meta.valid_end_consumption);
    push_string_list(&mut out, &meta.block_modes);
    push_string_list(&mut out, &meta.enc_paddings);
    push_string_list(&mut out, &meta.sig_paddings);
    push_string_list(&mut out, &meta.digests);
    out.push(if meta.randomized_encryption_required {
        1
    } else {
        0
    });
    push_i64(&mut out, meta.created_at);
    push_bytes_field(&mut out, &record.secret);
    push_bytes_field(&mut out, &record.public);
    push_u32(&mut out, record.chain.len() as u32);
    for cert in &record.chain {
        push_bytes_field(&mut out, cert);
    }
    out
}

fn take_slice<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    let slice = &bytes[*pos..end];
    *pos = end;
    Some(slice)
}

fn take_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        take_slice(bytes, pos, 4)?.try_into().ok()?,
    ))
}

fn take_i32(bytes: &[u8], pos: &mut usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        take_slice(bytes, pos, 4)?.try_into().ok()?,
    ))
}

fn take_i64(bytes: &[u8], pos: &mut usize) -> Option<i64> {
    Some(i64::from_le_bytes(
        take_slice(bytes, pos, 8)?.try_into().ok()?,
    ))
}

fn take_bytes_field(
    bytes: &[u8],
    pos: &mut usize,
    max_len: usize,
    allow_empty: bool,
) -> Option<Vec<u8>> {
    let len = take_u32(bytes, pos)? as usize;
    if len > max_len || (!allow_empty && len == 0) {
        return None;
    }
    Some(take_slice(bytes, pos, len)?.to_vec())
}

fn take_string_field(bytes: &[u8], pos: &mut usize, max_len: usize) -> Option<String> {
    let raw = take_bytes_field(bytes, pos, max_len, true)?;
    String::from_utf8(raw).ok()
}

fn take_string_list(bytes: &[u8], pos: &mut usize) -> Option<Vec<String>> {
    let count = take_u32(bytes, pos)? as usize;
    if count > MAX_LIST_ITEMS {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let item = take_string_field(bytes, pos, 64)?;
        if item.is_empty() {
            return None;
        }
        out.push(item);
    }
    Some(out)
}

fn take_meta(bytes: &[u8], pos: &mut usize) -> Option<KeyMeta> {
    let entry_type = take_i32(bytes, pos)?;
    let has_alias = *take_slice(bytes, pos, 1)?.first()?;
    let alias = match has_alias {
        0 => None,
        1 => Some(take_string_field(bytes, pos, MAX_ALIAS_LEN)?),
        _ => return None,
    };
    let alg = take_string_field(bytes, pos, 32)?;
    let key_size = take_i32(bytes, pos)?;
    let purposes = take_i32(bytes, pos)?;
    let origin = take_i32(bytes, pos)?;
    let valid_start = take_i64(bytes, pos)?;
    let valid_end_origination = take_i64(bytes, pos)?;
    let valid_end_consumption = take_i64(bytes, pos)?;
    let block_modes = take_string_list(bytes, pos)?;
    let enc_paddings = take_string_list(bytes, pos)?;
    let sig_paddings = take_string_list(bytes, pos)?;
    let digests = take_string_list(bytes, pos)?;
    let randomized = *take_slice(bytes, pos, 1)?.first()?;
    if randomized > 1 {
        return None;
    }
    let created_at = take_i64(bytes, pos)?;
    Some(KeyMeta {
        entry_type,
        alias,
        alg,
        key_size,
        purposes,
        origin,
        valid_start,
        valid_end_origination,
        valid_end_consumption,
        block_modes,
        enc_paddings,
        sig_paddings,
        digests,
        randomized_encryption_required: randomized == 1,
        created_at,
    })
}

fn parse_handle(bytes: &[u8]) -> Option<HandleRecord> {
    if bytes.len() < 8 {
        return None;
    }
    let legacy = &bytes[..8] == VAULT_MAGIC_LEGACY;
    if &bytes[..8] != VAULT_MAGIC && !legacy {
        return None;
    }
    let mut pos = 8usize;
    let handle_id = take_i64(bytes, &mut pos)?;
    let generation = take_i32(bytes, &mut pos)?;
    let kind = take_i32(bytes, &mut pos)?;
    let owner_uid = take_u32(bytes, &mut pos)?;
    let owner_pid = take_i32(bytes, &mut pos)?;
    let owner_pkg = take_string_field(bytes, &mut pos, MAX_PACKAGE_LEN)?;
    if owner_pkg.is_empty() {
        return None;
    }
    let (meta, secret, public, chain) = if legacy {
        let secret = take_bytes_field(bytes, &mut pos, MAX_KEY_BYTES, false)?;
        let public = take_bytes_field(bytes, &mut pos, MAX_KEY_BYTES, true)?;
        (KeyMeta::generic(), secret, public, Vec::new())
    } else {
        let meta = take_meta(bytes, &mut pos)?;
        if !record_meta_valid(&meta) {
            return None;
        }
        let secret = take_bytes_field(bytes, &mut pos, MAX_KEY_BYTES, true)?;
        let public = take_bytes_field(bytes, &mut pos, MAX_KEY_BYTES, true)?;
        let chain_count = take_u32(bytes, &mut pos)? as usize;
        if chain_count > MAX_CHAIN_CERTS {
            return None;
        }
        let mut chain = Vec::with_capacity(chain_count);
        for _ in 0..chain_count {
            chain.push(take_bytes_field(
                bytes,
                &mut pos,
                MAX_CERT_BYTES,
                false,
            )?);
        }
        match meta.entry_type {
            ENTRY_SECRET => {
                if secret.is_empty() || !public.is_empty() || !chain.is_empty() {
                    return None;
                }
            }
            ENTRY_PRIVATE => {
                if secret.is_empty() || public.is_empty() || chain.is_empty() {
                    return None;
                }
            }
            ENTRY_CERTIFICATE => {
                if !secret.is_empty() || !public.is_empty() || chain.len() != 1 {
                    return None;
                }
            }
            _ => {}
        }
        (meta, secret, public, chain)
    };
    if pos != bytes.len()
        || handle_id <= 0
        || generation <= 0
        || kind < 0
        || owner_pid <= 0
    {
        return None;
    }
    Some(HandleRecord {
        handle_id,
        generation,
        kind,
        owner_uid,
        owner_pkg,
        owner_pid,
        meta,
        secret,
        public,
        chain,
    })
}

/// Parse a SubjectPublicKeyInfo DER and return `(algorithm, key_bits)` for an
/// RSA key or a supported named-curve EC key. Reject malformed or unknown keys.
fn parse_spki_algorithm_and_bits(public: &[u8]) -> Option<(&'static str, i32)> {
    fn read_tlv<'a>(data: &'a [u8], offset: &mut usize) -> Option<(u8, &'a [u8])> {
        let tag = *data.get(*offset)?;
        let mut pos = offset.checked_add(1)?;
        let first = *data.get(pos)?;
        pos += 1;
        let len = if first & 0x80 == 0 {
            usize::from(first)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 || count > 4 {
                return None;
            }
            let mut len = 0usize;
            for _ in 0..count {
                len = (len << 8) | usize::from(*data.get(pos)?);
                pos += 1;
            }
            len
        };
        let end = pos.checked_add(len)?;
        let value = data.get(pos..end)?;
        *offset = end;
        Some((tag, value))
    }
    const RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    const EC_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const P224_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x21];
    const P256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    const P384_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
    const P521_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];
    let mut outer = 0;
    let (tag, spki) = read_tlv(public, &mut outer)?;
    if tag != 0x30 || outer != public.len() {
        return None;
    }
    let mut inner = 0;
    let (alg_tag, alg) = read_tlv(spki, &mut inner)?;
    let (bits_tag, bits) = read_tlv(spki, &mut inner)?;
    if alg_tag != 0x30 || bits_tag != 0x03 || inner != spki.len() || *bits.first()? != 0 {
        return None;
    }
    let key = &bits[1..];
    let mut alg_pos = 0;
    let (oid_tag, oid) = read_tlv(alg, &mut alg_pos)?;
    if oid_tag != 0x06 {
        return None;
    }
    if oid == RSA_OID {
        if alg_pos != alg.len() {
            let (null_tag, null_value) = read_tlv(alg, &mut alg_pos)?;
            if null_tag != 0x05 || !null_value.is_empty() || alg_pos != alg.len() {
                return None;
            }
        }
        let mut key_pos = 0;
        let (seq_tag, rsa) = read_tlv(key, &mut key_pos)?;
        if seq_tag != 0x30 || key_pos != key.len() {
            return None;
        }
        let mut rsa_pos = 0;
        let (mod_tag, modulus) = read_tlv(rsa, &mut rsa_pos)?;
        let (exp_tag, exponent) = read_tlv(rsa, &mut rsa_pos)?;
        if mod_tag != 0x02
            || exp_tag != 0x02
            || rsa_pos != rsa.len()
            || modulus.is_empty()
            || exponent.is_empty()
        {
            return None;
        }
        let modulus = modulus.strip_prefix(&[0]).unwrap_or(modulus);
        let first = *modulus.first()?;
        if first == 0 {
            return None;
        }
        let bits = (modulus.len() - 1) * 8 + (8 - first.leading_zeros() as usize);
        if bits == 0 || bits > i32::MAX as usize {
            return None;
        }
        return Some(("RSA", bits as i32));
    }
    if oid == EC_OID {
        let (curve_tag, curve_oid) = read_tlv(alg, &mut alg_pos)?;
        if curve_tag != 0x06 || alg_pos != alg.len() {
            return None;
        }
        let bits = match curve_oid {
            P224_OID => 224,
            P256_OID => 256,
            P384_OID => 384,
            P521_OID => 521,
            _ => return None,
        };
        return Some(("EC", bits));
    }
    None
}

/// Confirm that an imported PKCS#8 private key parses, matches the declared
/// algorithm and bit length, matches the supplied SubjectPublicKeyInfo bytes,
/// and matches the leaf certificate's public key.
fn validate_private_import_material(
    secret: &[u8],
    public: &[u8],
    cert: &[u8],
    declared_alg: &str,
    declared_bits: i32,
) -> bool {
    if secret.is_empty() || public.is_empty() || cert.is_empty() {
        return false;
    }
    match parse_spki_algorithm_and_bits(public) {
        Some((alg, bits)) if alg == declared_alg && bits == declared_bits => {}
        _ => return false,
    }
    let derived = run_openssl(
        &[
            "pkey",
            "-inform",
            "DER",
            "-in",
            "/dev/stdin",
            "-pubout",
            "-outform",
            "DER",
        ],
        Some(secret),
        MAX_KEY_BYTES,
    );
    match derived {
        Ok(value) if value == public => {}
        _ => return false,
    }
    let cert_pem = match run_openssl(
        &[
            "x509",
            "-inform",
            "DER",
            "-in",
            "/dev/stdin",
            "-pubkey",
            "-noout",
        ],
        Some(cert),
        MAX_CERT_BYTES,
    ) {
        Ok(value) => value,
        Err(_) => return false,
    };
    match run_openssl(
        &["pkey", "-pubin", "-inform", "PEM", "-outform", "DER"],
        Some(&cert_pem),
        MAX_KEY_BYTES,
    ) {
        Ok(value) => value == public,
        Err(_) => false,
    }
}

fn dir_sync_after_unlink_fails(dir: &OwnedFd) -> bool {
    #[cfg(debug_assertions)]
    if TEST_FAIL_SYNC_AFTER_UNLINK.with(|flag| flag.replace(false)) {
        return true;
    }
    rustix::fs::fsync(dir).is_err()
}

fn write_handle_file(dir: &OwnedFd, record: &HandleRecord) -> io::Result<()> {
    let bytes = encode_handle(record);
    let temp = format!(
        ".tmp.{}.{}",
        temp_owner_token(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    );
    let fd = rustix::fs::openat(
        dir,
        &temp,
        rustix::fs::OFlags::WRONLY
            | rustix::fs::OFlags::CREATE
            | rustix::fs::OFlags::EXCL
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::from_raw_mode(0o600),
    )
    .map_err(io::Error::from)?;
    let final_name = handle_file_name(record.handle_id);
    let result = (|| -> io::Result<()> {
        let mut file = File::from(fd);
        file.write_all(&bytes)?;
        rustix::fs::fchmod(&file, rustix::fs::Mode::from_raw_mode(0o600))
            .map_err(io::Error::from)?;
        file.sync_all()?;
        drop(file);
        #[cfg(debug_assertions)]
        if TEST_FAIL_WRITE_BEFORE_RENAME.with(|flag| flag.replace(false)) {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "injected write failure before rename",
            ));
        }
        rustix::fs::renameat(dir, &temp, dir, &final_name).map_err(io::Error::from)?;
        #[cfg(debug_assertions)]
        if TEST_FAIL_SYNC_DIR.with(|flag| flag.replace(false)) {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "injected directory sync failure",
            ));
        }
        rustix::fs::fsync(dir).map_err(io::Error::from)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = rustix::fs::unlinkat(dir, &temp, rustix::fs::AtFlags::empty());
    }
    result
}

fn read_handle_file(dir: &OwnedFd, handle_id: i64) -> io::Result<HandleRecord> {
    let name = handle_file_name(handle_id);
    let fd = rustix::fs::openat(
        dir,
        &name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let stat = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
    validate_file_stat(&stat)?;
    let mut file = File::from(fd);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        if bytes.len() + read > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "keystore vault file is too large",
            ));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    parse_handle(&bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "keystore vault file is corrupt"))
}

fn unlink_handle_file(dir: &OwnedFd, handle_id: i64) -> io::Result<()> {
    let name = handle_file_name(handle_id);
    match rustix::fs::unlinkat(dir, &name, rustix::fs::AtFlags::empty()) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(io::Error::from(error)),
    }
}

/// The `security.keystore` module.
pub struct KeystoreModule {
    profile: Profile,
}

impl KeystoreModule {
    /// A detached module (`off`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
        }
    }

    /// The static manifest (registry and tests).
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for KeystoreModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for KeystoreModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !manifest_ref().supports(profile) {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "profile {profile} is not implemented: this module has `off` (default: honest \
                     `AndroidKeyStore not found` failure with diagnostic log breadcrumb) and \
                     `real` (software-backed AndroidKeyStore, SECURITY_LEVEL_SOFTWARE)"
                ),
            });
        }
        match profile {
            Profile::Real => {
                let pms = host
                    .ensure("android.content.pm.IPackageManager")
                    .ok()
                    .and_then(|object| object.as_any_mut())
                    .and_then(|any| any.downcast_mut::<PmsService>())
                    .map(|pms| pms.shared_state());
                let vault = config
                    .string(VAULT_DIR_KEY)
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from);
                let processes = host.ams_state();
                host.register_dynamic_named(
                    SERVICE_NAME,
                    SERVICE_DESCRIPTOR,
                    Box::new(KeystoreOwnerService::new(
                        vault,
                        pms,
                        Arc::clone(host.guest_clock_offset_ms()),
                        processes,
                    )),
                );
            }
            _ => {}
        }
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        self.profile = Profile::Off;
        let _ = host.remove_service(SERVICE_NAME);
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, _args: &Value) -> Result<Value> {
        if self.profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "module is off".to_string(),
            });
        }
        match op {
            "status" => Ok(json!({
                "module": MODULE_ID,
                "profile": self.profile.as_str(),
                "attached": true,
                "provider": PROVIDER_NAME,
                "backing": "software",
                "security_level": "SECURITY_LEVEL_SOFTWARE",
                "inside_secure_hardware": false,
                "strongbox": false,
                "attestation": false,
                "user_auth": false,
                "storage": format!(
                    "Session-private host vault outside guest mounts (no \
                     /data/app-data/<package>/{KEYSTORE_DIR_SUFFIX} key files)"
                ),
                "limitations": [
                    "software-backed only (no TEE / no hardware keymaster / no StrongBox)",
                    "key attestation is refused explicitly (UNSUPPORTED_ATTESTATION)",
                    "user-authentication / biometric-bound keys are refused",
                    "cryptographic operations on owner-backed handles remain unsupported until K2C",
                    "session-private storage cleared when session ends"
                ],
            })),
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module has {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile == Profile::Real {
            report.reason = Some(format!(
                "software-backed {PROVIDER_NAME} (SECURITY_LEVEL_SOFTWARE, non-hardware-backed): \
                 installs JCA provider {PROVIDER_NAME} at launch and routes key lifecycle through \
                 the Session-private host vault outside guest mounts (no \
                 /data/app-data/<pkg>/{KEYSTORE_DIR_SUFFIX} key files when raydo.keystore is bound); \
                 no TEE/StrongBox, no attestation, no user-auth/biometric-bound keys"
            ));
        }
        report.details = Some(json!({
            "provider": PROVIDER_NAME,
            "backing": "software",
            "security_level": "SECURITY_LEVEL_SOFTWARE",
            "inside_secure_hardware": false,
            "strongbox": false,
            "attestation": false,
            "user_auth": false,
            "storage": format!(
                "Session-private host vault outside guest mounts (no \
                 /data/app-data/<package>/{KEYSTORE_DIR_SUFFIX} key files)"
            ),
        }));
        report
    }
}

/// Record a `relaunch_required` capability prompt when guest code touches
/// `"AndroidKeyStore"` while `security.keystore` is `off`.
pub fn record_off_capability_prompt(
    prompts: &mut crate::capability_prompts::CapabilityPromptState,
    now_ms: u64,
) -> Option<crate::capability_prompts::CapabilityPrompt> {
    prompts.record_tombstone_hit(
        PROVIDER_NAME,
        MODULE_ID,
        AttachMode::AtLaunch,
        Profile::Real,
        now_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability_prompts::{CapabilityPromptState, PromptOptionKind, PromptTrigger};

    #[test]
    fn off_keystore_hit_records_relaunch_required_capability_prompt() {
        let mut prompts = CapabilityPromptState::new();
        let prompt = record_off_capability_prompt(&mut prompts, 1_000)
            .expect("first hit records capability prompt");
        assert_eq!(prompt.trigger, PromptTrigger::ServiceTombstone);
        assert_eq!(prompt.request, "AndroidKeyStore (security.keystore)");
        assert_eq!(prompt.options.len(), 1);
        assert_eq!(prompt.options[0].kind, PromptOptionKind::RelaunchRequired);
        assert_eq!(prompt.options[0].modules.len(), 1);
        assert_eq!(prompt.options[0].modules[0].id, MODULE_ID);
        assert_eq!(prompt.options[0].modules[0].profile, "real");
        // Deduplicated within TOMBSTONE_DEDUP_MS.
        assert!(record_off_capability_prompt(&mut prompts, 1_500).is_none());
    }
}

//! `security.keystore` — session-private software `AndroidKeyStore` JCA provider.
//!
//! Android apps routinely use `KeyStore.getInstance("AndroidKeyStore")`,
//! `KeyGenerator.getInstance("AES", "AndroidKeyStore")`, `KeyPairGenerator`
//! (RSA/EC), and Jetpack Security (`EncryptedSharedPreferences` /
//! `MasterKeys`) for credential and token storage. ACOS runs `dalvikvm64`
//! without an Android Zygote or hardware keymaster daemon (`keystore2`).
//!
//! * `off` (the default): no `"AndroidKeyStore"` JCA `Provider` is registered.
//!   `Security.getProvider("AndroidKeyStore")` is `null` and
//!   `KeyStore.getInstance("AndroidKeyStore")` fails honestly with
//!   `KeyStoreException: AndroidKeyStore not found`. When guest code touches
//!   `"AndroidKeyStore"` while `off`, a lightweight diagnostic JCA service logs
//!   a clear `UNSUPPORTED_ANDROID_API` warning to `acos_logs` naming
//!   `security.keystore` and the launch attach call before throwing.
//! * `real`: installs ACOS's software-backed `AndroidKeyStore` JCA provider
//!   (`dev.acos.art.SoftwareKeyStore`) in the guest before any app code runs.
//!   When the module is attached, the Session Controller registers the
//!   `acos.keystore` Binder node (`dev.acos.keystore.IAcosKeyOwner`) backed by
//!   a Session-private host vault outside every guest bind mount and
//!   crash-retention tree. The guest provider routes the key lifecycle
//!   (generation, import, lookup, metadata, deletion) through that owner, so
//!   no `entries.properties` or `*.key` files exist under
//!   `/data/app-data/<package>/acos-keystore`. The owner authenticates callers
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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use acos_parcel::Parcel;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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

/// The module id (`acos_launch {"services": [{"id": "security.keystore", "profile": "real"}]}`).
pub const MODULE_ID: &str = "security.keystore";

/// The Java JCA security provider name exposed to Android apps when attached.
pub const PROVIDER_NAME: &str = "AndroidKeyStore";

/// Guest-side directory suffix under `/data/app-data/<package>/`.
pub const KEYSTORE_DIR_SUFFIX: &str = "acos-keystore";

/// `ServiceManager` name of the Session-Controller-owned key owner node.
pub const SERVICE_NAME: &str = "acos.keystore";

/// Binder interface descriptor of the key owner node.
pub const SERVICE_DESCRIPTOR: &str = "dev.acos.keystore.IAcosKeyOwner";

/// Launcher-injected module config key naming the Session-private host vault.
pub const VAULT_DIR_KEY: &str = "acos_keystore_vault_dir";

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
}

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
pub const KEYSTORE_ENV: &str = "ACOS_ART_KEYSTORE";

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
                  /data/app-data/<pkg>/acos-keystore key files when acos.keystore is bound); no \
                  TEE/StrongBox, no attestation, no user-auth/biometric-bound keys (`off` fails \
                  honestly with AndroidKeyStore not found + diagnostic log breadcrumb)",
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
/// profile: "real"}` enables `ACOS_ART_KEYSTORE=on` and `{id: "security.keystore",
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

struct KeystoreState {
    vault: Option<PathBuf>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    handles: HashMap<i64, HandleRecord>,
    retired: HashMap<i64, RetiredRecord>,
    retired_order: VecDeque<i64>,
    nonce: Option<[u8; 32]>,
    mint_seq: u64,
    loaded: bool,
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
    fn new(vault: Option<PathBuf>, pms: Option<Arc<Mutex<crate::pms::PmsState>>>) -> Self {
        Self {
            state: KeystoreState {
                vault,
                pms,
                handles: HashMap::new(),
                retired: HashMap::new(),
                retired_order: VecDeque::new(),
                nonce: None,
                mint_seq: 0,
                loaded: false,
            },
        }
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
        hash.update(acos_parcel::calling_pid().to_le_bytes());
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

    fn resolve_caller(&self, claimed: &str) -> Result<(u32, String, i32)> {
        let uid = acos_parcel::calling_uid();
        let pid = acos_parcel::calling_pid();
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
        if claimed.is_empty()
            || claimed.len() > MAX_PACKAGE_LEN
            || !packages.iter().any(|package| package == claimed)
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
        self.ensure_loaded()?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, true).map_err(|_| storage_unavailable_error())?;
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
        self.ensure_loaded()?;
        let current = self
            .authorize(handle_id, generation, owner_uid, &owner_pkg)?
            .clone();
        let next_generation = current
            .generation
            .checked_add(1)
            .ok_or_else(stale_handle_error)?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, false).map_err(|_| storage_unavailable_error())?;
        let updated = HandleRecord {
            generation: next_generation,
            secret,
            public,
            ..current
        };
        write_handle_file(&dir, &updated).map_err(|_| storage_unavailable_error())?;
        self.state.handles.insert(handle_id, updated);
        Ok(OwnerReply::Rotated {
            generation: next_generation,
        })
    }

    fn op_delete(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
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
        unlink_handle_file(&dir, handle_id).map_err(|_| storage_unavailable_error())?;
        let _ = rustix::fs::fsync(&dir);
        self.state.handles.remove(&handle_id);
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
                record.handle_id = self.mint_handle_id();
                record.generation = 1;
            }
        } else {
            record.handle_id = self.mint_handle_id();
            record.generation = 1;
        }
        write_handle_file(dir, &record).map_err(|_| storage_unavailable_error())?;
        self.state.handles.insert(record.handle_id, record.clone());
        Ok(record)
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
        let dir = open_vault_dir(&vault, false).map_err(|_| storage_unavailable_error())?;
        let mut names = Vec::new();
        {
            let mut entries =
                rustix::fs::Dir::read_from(&dir).map_err(|_| storage_unavailable_error())?;
            while let Some(entry) = entries.read() {
                let entry = entry.map_err(|_| storage_unavailable_error())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".key") {
                    names.push(name);
                }
            }
        }
        names.sort();
        let mut records = Vec::with_capacity(names.len());
        for name in names {
            let Some(id) = parse_handle_file_name(&name) else {
                return Err(storage_unavailable_error());
            };
            let record = read_handle_file(&dir, id).map_err(|_| storage_unavailable_error())?;
            if record.handle_id != id || !record_meta_valid(&record.meta) {
                return Err(storage_unavailable_error());
            }
            records.push(record);
        }
        self.state.handles.clear();
        for record in records {
            self.state.handles.insert(record.handle_id, record);
        }
        let caller_pid = acos_parcel::calling_pid();
        let retired_ids: Vec<i64> = self
            .state
            .handles
            .keys()
            .filter(|id| self.state.retired.contains_key(id))
            .copied()
            .collect();
        for old_id in retired_ids {
            let Some(old) = self.state.handles.remove(&old_id) else {
                continue;
            };
            let mut fresh = old;
            fresh.handle_id = self.mint_handle_id();
            fresh.generation = 1;
            if caller_pid > 0 {
                fresh.owner_pid = caller_pid;
            }
            write_handle_file(&dir, &fresh).map_err(|_| storage_unavailable_error())?;
            unlink_handle_file(&dir, old_id).map_err(|_| storage_unavailable_error())?;
            self.state.handles.insert(fresh.handle_id, fresh);
        }
        let _ = rustix::fs::fsync(&dir);
        self.state.loaded = true;
        Ok(())
    }

    fn op_generate_symmetric(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let claimed = Self::read_claimed_package(data)?;
        let spec = Self::read_key_spec(data)?;
        let meta = Self::meta_from_spec(spec, ENTRY_SECRET, ORIGIN_GENERATED)?;
        if meta.entry_type != ENTRY_SECRET || !is_symmetric_algorithm(&meta.alg) {
            return Err(invalid_request_error());
        }
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, true).map_err(|_| storage_unavailable_error())?;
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
        self.ensure_loaded()?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, true).map_err(|_| storage_unavailable_error())?;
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
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller(&claimed)?;
        self.ensure_loaded()?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, true).map_err(|_| storage_unavailable_error())?;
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
        self.ensure_loaded()?;
        let Some(record) = self
            .find_alias_handle(owner_uid, &owner_pkg, &alias)
            .cloned()
        else {
            return Ok(OwnerReply::DeletedAlias(false));
        };
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, false).map_err(|_| storage_unavailable_error())?;
        unlink_handle_file(&dir, record.handle_id).map_err(|_| storage_unavailable_error())?;
        let _ = rustix::fs::fsync(&dir);
        self.state.handles.remove(&record.handle_id);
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
}

impl ServiceObject for KeystoreOwnerService {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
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
        }
        Ok(true)
    }

    fn process_died(&mut self, pid: i32) -> Vec<acos_parcel::BinderId> {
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

fn write_handle_file(dir: &OwnedFd, record: &HandleRecord) -> io::Result<()> {
    let bytes = encode_handle(record);
    let temp = format!(
        ".tmp.{}.{}",
        std::process::id(),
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
        rustix::fs::renameat(dir, &temp, dir, &final_name).map_err(io::Error::from)?;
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
                host.register_dynamic_named(
                    SERVICE_NAME,
                    SERVICE_DESCRIPTOR,
                    Box::new(KeystoreOwnerService::new(vault, pms)),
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
                 /data/app-data/<pkg>/{KEYSTORE_DIR_SUFFIX} key files when acos.keystore is bound); \
                 no TEE/StrongBox, no attestation, no user-auth/biometric-bound keys"
            ));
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
        }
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

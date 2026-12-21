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
//!   The legacy Java fallback persists keys under
//!   `/data/app-data/<package>/acos-keystore` until the K2B guest lifecycle
//!   switch. When the module is attached, the Session Controller also registers
//!   the opt-in `acos.keystore` Binder node (`dev.acos.keystore.IAcosKeyOwner`)
//!   backed by a Session-private host vault outside every guest bind mount and
//!   crash-retention tree. The owner authenticates callers from transport
//!   `(uid, pid)` plus the package manager's uid table, keeps raw secret/public
//!   bytes inside the vault, and exposes only opaque `(handle_id, generation)`
//!   handles through `CREATE`, `PROBE`, `ROTATE` and `DELETE` raw-parcel
//!   transactions.
//!
//! # Owner wire protocol (K2A)
//!
//! Every transaction starts with the caller's claimed package string
//! (`write_string16`). The service parses and deliberately ignores it for
//! authentication: identity is always `(calling_uid, calling_pid)` resolved to
//! the package through `PmsState::packages_for_uid`. Reply values begin with
//! the standard exception header.
//!
//! * `OP_CREATE (1)`: package String16, kind int32, secret byte[], public
//!   byte[] -> handle_id int64, generation int32.
//! * `OP_PROBE (2)`: package String16, handle_id int64, generation int32 ->
//!   kind int32, public byte[].
//! * `OP_ROTATE (3)`: package String16, handle_id int64, generation int32,
//!   new secret byte[], new public byte[] -> new generation int32.
//! * `OP_DELETE (4)`: package String16, handle_id int64, generation int32 ->
//!   no payload.
//!
//! Foreign or unknown handles fail with `EX_SECURITY`; retired handles and
//! stale generations fail with `EX_ILLEGAL_STATE`; malformed requests fail with
//! `EX_ILLEGAL_ARGUMENT`. Error messages never contain key bytes, paths, package
//! names or handle identifiers.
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
}

const VAULT_MAGIC: &[u8; 8] = b"ACOSK001";
const MAX_KEY_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: usize = 2 * MAX_KEY_BYTES + 4096;
const MAX_RETIRED: usize = 4096;
const MAX_PACKAGE_LEN: usize = 255;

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
                  non-hardware-backed): AES-256-GCM/CBC/CTR/ECB, HmacSHA256/SHA1, RSA/EC keys and \
                  self-signed X.509 chains with 0600/0700 session-private storage under \
                  /data/app-data/<pkg>/acos-keystore; no TEE/StrongBox, no attestation, no \
                  user-auth/biometric-bound keys (`off` fails honestly with AndroidKeyStore not \
                  found + diagnostic log breadcrumb)",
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
struct HandleRecord {
    handle_id: i64,
    generation: i32,
    kind: i32,
    owner_uid: u32,
    owner_pkg: String,
    owner_pid: i32,
    secret: Vec<u8>,
    public: Vec<u8>,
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

    fn resolve_caller(&self) -> Result<(u32, String, i32)> {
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
        let mut packages = packages;
        packages.sort();
        let Some(package) = packages.into_iter().next() else {
            return Err(security_error());
        };
        if package.is_empty() || package.len() > MAX_PACKAGE_LEN {
            return Err(security_error());
        }
        Ok((uid, package, pid))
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
        let _claimed = Self::read_claimed_package(data)?;
        let kind = data.read_int32().map_err(|_| invalid_request_error())?;
        if kind < 0 {
            return Err(invalid_request_error());
        }
        let secret = Self::read_bytes(data, true)?;
        let public = Self::read_bytes(data, false)?;
        let (owner_uid, owner_pkg, owner_pid) = self.resolve_caller()?;
        let vault = self
            .state
            .vault
            .clone()
            .ok_or_else(storage_unavailable_error)?;
        let dir = open_vault_dir(&vault, true).map_err(|_| storage_unavailable_error())?;
        let handle_id = self.mint_handle_id();
        let generation = 1;
        let record = HandleRecord {
            handle_id,
            generation,
            kind,
            owner_uid,
            owner_pkg,
            owner_pid,
            secret,
            public,
        };
        write_handle_file(&dir, &record).map_err(|_| storage_unavailable_error())?;
        self.state.handles.insert(handle_id, record);
        Ok(OwnerReply::Created {
            handle_id,
            generation,
        })
    }

    fn op_probe(&mut self, data: &mut Parcel) -> Result<OwnerReply> {
        let _claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller()?;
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
        let _claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let secret = Self::read_bytes(data, true)?;
        let public = Self::read_bytes(data, false)?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller()?;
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
        let _claimed = Self::read_claimed_package(data)?;
        let handle_id = data.read_int64().map_err(|_| invalid_request_error())?;
        let generation = data.read_int32().map_err(|_| invalid_request_error())?;
        let (owner_uid, owner_pkg, _pid) = self.resolve_caller()?;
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
        Vec::new()
    }
}

fn handle_file_name(handle_id: i64) -> String {
    format!("{:016x}.key", handle_id as u64)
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

fn encode_handle(record: &HandleRecord) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        8 + 8 + 4 + 4 + 4 + 4 + 4
            + record.owner_pkg.len()
            + record.secret.len()
            + record.public.len(),
    );
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&record.handle_id.to_le_bytes());
    out.extend_from_slice(&record.generation.to_le_bytes());
    out.extend_from_slice(&record.kind.to_le_bytes());
    out.extend_from_slice(&record.owner_uid.to_le_bytes());
    out.extend_from_slice(&record.owner_pid.to_le_bytes());
    out.extend_from_slice(&(record.owner_pkg.len() as u32).to_le_bytes());
    out.extend_from_slice(record.owner_pkg.as_bytes());
    out.extend_from_slice(&(record.secret.len() as u32).to_le_bytes());
    out.extend_from_slice(&record.secret);
    out.extend_from_slice(&(record.public.len() as u32).to_le_bytes());
    out.extend_from_slice(&record.public);
    out
}

fn parse_handle(bytes: &[u8]) -> Option<HandleRecord> {
    if bytes.len() < 8 || &bytes[..8] != VAULT_MAGIC {
        return None;
    }
    let mut pos = 8usize;
    fn take<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
        let end = pos.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        let slice = &bytes[*pos..end];
        *pos = end;
        Some(slice)
    }
    let handle_id = i64::from_le_bytes(take(bytes, &mut pos, 8)?.try_into().ok()?);
    let generation = i32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?);
    let kind = i32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?);
    let owner_uid = u32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?);
    let owner_pid = i32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?);
    let pkg_len = u32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?) as usize;
    if pkg_len == 0 || pkg_len > MAX_PACKAGE_LEN {
        return None;
    }
    let owner_pkg = String::from_utf8(take(bytes, &mut pos, pkg_len)?.to_vec()).ok()?;
    let secret_len = u32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?) as usize;
    if secret_len == 0 || secret_len > MAX_KEY_BYTES {
        return None;
    }
    let secret = take(bytes, &mut pos, secret_len)?.to_vec();
    let public_len = u32::from_le_bytes(take(bytes, &mut pos, 4)?.try_into().ok()?) as usize;
    if public_len > MAX_KEY_BYTES {
        return None;
    }
    let public = take(bytes, &mut pos, public_len)?.to_vec();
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
        secret,
        public,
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
                "storage": format!("/data/app-data/<package>/{KEYSTORE_DIR_SUFFIX}"),
                "limitations": [
                    "software-backed only (no TEE / no hardware keymaster / no StrongBox)",
                    "key attestation is refused explicitly (UNSUPPORTED_ATTESTATION)",
                    "user-authentication / biometric-bound keys are refused",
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
                 installs JCA provider {PROVIDER_NAME} at launch with 0600/0700 session-private \
                 storage under /data/app-data/<pkg>/{KEYSTORE_DIR_SUFFIX}; no TEE/StrongBox, no \
                 attestation, no user-auth/biometric-bound keys"
            ));
            report.details = Some(json!({
                "provider": PROVIDER_NAME,
                "backing": "software",
                "security_level": "SECURITY_LEVEL_SOFTWARE",
                "inside_secure_hardware": false,
                "strongbox": false,
                "attestation": false,
                "user_auth": false,
                "storage": format!("/data/app-data/<package>/{KEYSTORE_DIR_SUFFIX}"),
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

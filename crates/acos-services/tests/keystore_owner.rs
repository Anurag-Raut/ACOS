//! Behaviour tests for the `security.keystore` Session-owned software key
//! owner (`acos.keystore`, `dev.acos.keystore.IAcosKeyOwner`).
//!
//! These tests drive the registered raw Binder node through `ServiceHost::transact`
//! and prove the K2A boundary:
//!
//! * opt-in startup: no node, no storage and no vault directory while `off`;
//! * transport-derived caller authentication through the package manager's uid
//!   table, never the guest-supplied package string;
//! * owner-bound opaque `(handle_id, generation)` handles with stale/foreign
//!   refusals and no secret material in replies;
//! * Session-private vault permissions, atomic writes and symlink/mode refusal
//!   outside guest-readable app-data;
//! * cross-Session separation and owner-process death cleanup.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use acos_parcel::registry::{pop_calling_identity, push_calling_identity};
use acos_parcel::{BinderId, Parcel};
use acos_services::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY, NO_EXCEPTION};
use acos_services::module::{ModuleConfig, ModuleSpec, Profile, SessionModules};
use acos_services::modules::keystore::{
    inject_vault_dir, op, MODULE_ID, SERVICE_DESCRIPTOR, SERVICE_NAME, VAULT_DIR_KEY,
};
use serde_json::json;

const OWNER_UID: u32 = 10_100;
const OTHER_UID: u32 = 10_200;
const THIRD_UID: u32 = 10_300;
const OWNER_PKG: &str = "com.example.owner";
const OTHER_PKG: &str = "com.example.other";

const MSG_SECURITY: &str = "caller is not authorized for this keystore owner";
const MSG_FOREIGN: &str = "keystore handle is not owned by caller";
const MSG_STALE: &str = "keystore handle is stale";
const MSG_INVALID: &str = "malformed keystore owner request";
const MSG_UNAVAILABLE: &str = "keystore vault is unavailable";

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch {
    root: PathBuf,
    app_data: PathBuf,
    vault: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "acos-k2a-{label}-{}-{}",
            std::process::id(),
            SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("create scratch root");
        let app_data = root.join("app-data");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&app_data)
            .expect("create app-data");
        let name = app_data
            .file_name()
            .expect("app-data name")
            .to_string_lossy()
            .into_owned();
        let vault = app_data.with_file_name(format!("{name}.keystore-vault"));
        Self {
            root,
            app_data,
            vault,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn attach_real(scratch: &Scratch) -> SessionModules {
    let vault = scratch.vault.to_string_lossy().into_owned();
    let config = ModuleConfig::from_json(MODULE_ID, &json!({VAULT_DIR_KEY: vault}))
        .expect("keystore config");
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Real,
            config,
            auto: None,
        }])
        .expect("attach security.keystore real");
    session
}

fn attach_off(scratch: &Scratch) -> SessionModules {
    let vault = scratch.vault.to_string_lossy().into_owned();
    let config = ModuleConfig::from_json(MODULE_ID, &json!({VAULT_DIR_KEY: vault}))
        .expect("keystore config");
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Off,
            config,
            auto: None,
        }])
        .expect("attach security.keystore off");
    session
}

fn set_packages(session: &mut SessionModules, entries: &[(u32, &str)]) {
    let pms = session.host_mut().pms_state().expect("package manager state");
    let mut state = pms.lock().expect("lock pms state");
    state.uid_packages = entries
        .iter()
        .map(|(uid, package)| (*uid as i32, (*package).to_string()))
        .collect();
}

fn keystore_binder(session: &mut SessionModules) -> BinderId {
    session
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("service lookup")
        .expect("acos.keystore is registered")
}

fn create_parcel(claimed: Option<&str>, kind: i32, secret: &[u8], public: &[u8]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    match claimed {
        Some(package) => data.write_string16(package).expect("claimed package"),
        None => data.write_int32(-1),
    }
    data.write_int32(kind);
    data.write_byte_array(Some(secret)).expect("secret bytes");
    data.write_byte_array(Some(public)).expect("public bytes");
    data.set_data_position(0);
    data
}

fn probe_parcel(claimed: Option<&str>, handle_id: i64, generation: i32) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    match claimed {
        Some(package) => data.write_string16(package).expect("claimed package"),
        None => data.write_int32(-1),
    }
    data.write_int64(handle_id);
    data.write_int32(generation);
    data.set_data_position(0);
    data
}

fn rotate_parcel(
    claimed: Option<&str>,
    handle_id: i64,
    generation: i32,
    secret: &[u8],
    public: &[u8],
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    match claimed {
        Some(package) => data.write_string16(package).expect("claimed package"),
        None => data.write_int32(-1),
    }
    data.write_int64(handle_id);
    data.write_int32(generation);
    data.write_byte_array(Some(secret)).expect("secret bytes");
    data.write_byte_array(Some(public)).expect("public bytes");
    data.set_data_position(0);
    data
}

fn delete_parcel(claimed: Option<&str>, handle_id: i64, generation: i32) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    match claimed {
        Some(package) => data.write_string16(package).expect("claimed package"),
        None => data.write_int32(-1),
    }
    data.write_int64(handle_id);
    data.write_int32(generation);
    data.set_data_position(0);
    data
}

enum Outcome {
    Ok { body: Parcel, raw: Vec<u8> },
    Exception {
        code: i32,
        message: String,
        raw: Vec<u8>,
    },
}

struct IdentityGuard;

impl IdentityGuard {
    fn enter(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        let _ = pop_calling_identity();
    }
}

fn transact(
    session: &mut SessionModules,
    binder: BinderId,
    code: u32,
    mut data: Parcel,
    uid: u32,
    pid: i32,
) -> Outcome {
    let _identity = IdentityGuard::enter(uid, pid);
    let mut reply = Parcel::new();
    let result = session
        .host_mut()
        .transact(binder, code, &mut data, &mut reply, 0);
    let raw = reply.marshall();
    let mut reader = reply;
    reader.set_data_position(0);
    let exception = reader.read_int32().expect("exception header");
    if exception == NO_EXCEPTION {
        assert!(
            result.is_ok(),
            "success reply but transact failed: {:?}",
            result.err()
        );
        Outcome::Ok {
            body: reader,
            raw,
        }
    } else {
        let error = result.expect_err("exception reply must come from a failed transact");
        assert_eq!(error.exception_code(), exception);
        let message = reader
            .read_string16()
            .expect("exception message")
            .expect("non-null exception message");
        assert_eq!(reader.read_int32().expect("stack payload size"), 0);
        if exception == acos_services::exception::EX_SERVICE_SPECIFIC {
            assert_eq!(reader.read_int32().expect("service-specific code"), 0);
        }
        assert_eq!(reader.data_avail(), 0, "exception reply trailing bytes");
        Outcome::Exception {
            code: exception,
            message,
            raw,
        }
    }
}

fn expect_ok(outcome: Outcome) -> (Parcel, Vec<u8>) {
    match outcome {
        Outcome::Ok { body, raw } => (body, raw),
        Outcome::Exception {
            code,
            message,
            raw,
        } => panic!(
            "expected success, got exception code={code} message={message:?} raw_len={}",
            raw.len()
        ),
    }
}

fn expect_exception(outcome: Outcome, code: i32, message: &str) -> Vec<u8> {
    match outcome {
        Outcome::Exception {
            code: got,
            message: got_message,
            raw,
        } => {
            assert_eq!(got, code, "exception code (message {got_message:?})");
            assert_eq!(got_message, message, "exception message");
            raw
        }
        Outcome::Ok { raw, .. } => panic!(
            "expected exception code={code} message={message:?}, got success raw_len={}",
            raw.len()
        ),
    }
}

fn create_key(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    kind: i32,
    secret: &[u8],
    public: &[u8],
) -> (i64, i32) {
    let (mut body, raw) = expect_ok(transact(
        session,
        binder,
        op::CREATE,
        create_parcel(Some(claimed), kind, secret, public),
        uid,
        pid,
    ));
    let handle_id = body.read_int64().expect("handle id");
    let generation = body.read_int32().expect("generation");
    assert_eq!(body.data_avail(), 0, "CREATE reply must contain only handle+generation");
    assert_eq!(raw.len(), 16, "CREATE reply wire size");
    assert!(handle_id > 0, "opaque handle must be positive");
    assert_eq!(generation, 1, "new handle starts at generation 1");
    assert!(
        !contains_subslice(&raw, secret),
        "CREATE reply leaked secret bytes"
    );
    assert!(
        !contains_subslice(&raw, public),
        "CREATE reply leaked public key bytes"
    );
    (handle_id, generation)
}

fn probe_key(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    handle_id: i64,
    generation: i32,
    secret: &[u8],
) -> (i32, Vec<u8>) {
    let (mut body, raw) = expect_ok(transact(
        session,
        binder,
        op::PROBE,
        probe_parcel(Some(claimed), handle_id, generation),
        uid,
        pid,
    ));
    let kind = body.read_int32().expect("kind");
    let public = body
        .read_byte_array()
        .expect("public bytes")
        .expect("non-null public bytes");
    assert_eq!(body.data_avail(), 0, "PROBE reply must contain kind+public only");
    assert!(
        !contains_subslice(&raw, secret),
        "PROBE reply leaked secret bytes"
    );
    (kind, public)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

fn key_files(vault: &Path) -> BTreeSet<String> {
    fs::read_dir(vault)
        .map(|entries| {
            entries
                .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".key"))
                .collect()
        })
        .unwrap_or_default()
}

fn vault_entry_names(vault: &Path) -> BTreeSet<String> {
    fs::read_dir(vault)
        .map(|entries| {
            entries
                .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn assert_no_temp_files(vault: &Path) {
    for name in vault_entry_names(vault) {
        assert!(
            !name.starts_with(".tmp."),
            "atomic write left temporary file {name:?}"
        );
    }
}

#[test]
fn startup_is_opt_in_and_vault_is_created_lazily_on_first_create() {
    let scratch = Scratch::new("optin");
    assert!(!scratch.vault.exists());

    let mut absent = SessionModules::new();
    absent.attach(&[]).expect("attach core only");
    assert!(
        absent
            .host_mut()
            .check_service(SERVICE_NAME)
            .expect("lookup")
            .is_none(),
        "acos.keystore must not be registered when security.keystore is omitted"
    );
    assert!(!scratch.vault.exists(), "off must not create a vault");

    let mut off = attach_off(&scratch);
    assert!(
        off.host_mut()
            .check_service(SERVICE_NAME)
            .expect("lookup")
            .is_none(),
        "explicit off must not register acos.keystore"
    );
    assert!(!scratch.vault.exists(), "explicit off must not create a vault");

    // A user-owned app-data file proves the owner adds nothing under it.
    fs::write(scratch.app_data.join("app-owned.txt"), b"app").expect("app file");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    assert!(
        !scratch.vault.exists(),
        "attaching real registers the node but does no filesystem work until use"
    );
    assert!(
        !scratch.vault.starts_with(&scratch.app_data),
        "vault must be outside guest-readable app-data"
    );

    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let secret = b"owner-secret-0123456789abcdef";
    let public = b"owner-public-0123456789abcdef";
    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        7,
        secret,
        public,
    );
    assert!(scratch.vault.is_dir(), "first CREATE creates the vault");
    assert_eq!(mode(&scratch.vault), 0o700, "vault must be 0700");
    let files = key_files(&scratch.vault);
    assert_eq!(files.len(), 1, "one handle record expected: {files:?}");
    let key_file = scratch.vault.join(files.iter().next().expect("key file"));
    assert_eq!(mode(&key_file), 0o600, "vault record must be 0600");
    assert_no_temp_files(&scratch.vault);
    assert_eq!(vault_entry_names(&scratch.vault).len(), 1);

    // The guest app-data view contains only the app's own file.
    let app_entries: BTreeSet<String> = fs::read_dir(&scratch.app_data)
        .expect("app-data dir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(app_entries, BTreeSet::from(["app-owned.txt".to_string()]));
    assert!(!scratch.app_data.join("acos-keystore").exists());
    assert!(!scratch.app_data.join("acos-keystore/entries.properties").exists());

    let (kind, probed_public) = probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        handle_id,
        generation,
        secret,
    );
    assert_eq!(kind, 7);
    assert_eq!(probed_public, public);
}

#[test]
fn real_without_vault_config_registers_but_refuses_operations() {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new(MODULE_ID, Profile::Real)])
        .expect("real attach with default config");
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::CREATE,
            create_parcel(Some(OWNER_PKG), 1, b"secret", b"public"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
}

#[test]
fn caller_identity_comes_from_transport_and_spoofed_package_is_ignored() {
    let scratch = Scratch::new("auth");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );
    let secret = b"transport-only-secret-material";

    // The claimed package is deliberately another package: authentication
    // must resolve the owner from the calling uid through PMS.
    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        "com.evil.spoofed",
        11,
        secret,
        b"public-auth",
    );
    // A different claimed package still probes the transport-owned handle.
    let (kind, public) = probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        "com.evil.spoofed",
        handle_id,
        generation,
        secret,
    );
    assert_eq!(kind, 11);
    assert_eq!(public, b"public-auth");

    // Unknown uid with a valid claimed package is refused.
    let raw = expect_exception(
        transact(
            &mut session,
            binder,
            op::CREATE,
            create_parcel(Some(OWNER_PKG), 2, b"secret-bad", b"pub"),
            19_999,
            2001,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    assert!(!contains_subslice(&raw, b"secret-bad"));
    assert!(!contains_subslice(&raw, OWNER_PKG.as_bytes()));

    // Zero and negative calling pid are refused.
    for pid in [0, -1] {
        let raw = expect_exception(
            transact(
                &mut session,
                binder,
                op::CREATE,
                create_parcel(Some(OWNER_PKG), 2, b"secret-bad", b"pub"),
                OWNER_UID,
                pid,
            ),
            EX_SECURITY,
            MSG_SECURITY,
        );
        assert!(!contains_subslice(&raw, b"secret-bad"));
    }

    // Failed authentication never creates another vault record.
    assert_eq!(key_files(&scratch.vault).len(), 1);
}

#[test]
fn foreign_handles_and_remapped_owner_package_are_refused() {
    let scratch = Scratch::new("foreign");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[
            (OWNER_UID, OWNER_PKG),
            (OTHER_UID, OTHER_PKG),
            (THIRD_UID, OWNER_PKG),
        ],
    );
    let secret = b"foreign-secret-owner";
    let new_secret = b"foreign-secret-rotated";
    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        3,
        secret,
        b"public-owner",
    );

    // Another uid, even claiming the owner's package, is denied on every op.
    for outcome in [
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OTHER_UID,
            2002,
        ),
        transact(
            &mut session,
            binder,
            op::ROTATE,
            rotate_parcel(Some(OWNER_PKG), handle_id, generation, new_secret, b"pub2"),
            OTHER_UID,
            2002,
        ),
        transact(
            &mut session,
            binder,
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), handle_id, generation),
            OTHER_UID,
            2002,
        ),
    ] {
        let raw = expect_exception(outcome, EX_SECURITY, MSG_FOREIGN);
        assert!(!contains_subslice(&raw, secret));
    }

    // A different uid mapped to the same package is still foreign by uid.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            THIRD_UID,
            2003,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );

    // Same uid but PMS now maps it to a different package: owner binding fails.
    set_packages(
        &mut session,
        &[(OWNER_UID, OTHER_PKG), (OTHER_UID, OWNER_PKG)],
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );

    // Restoring the owner mapping restores access and proves refusal was not
    // destructive.
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );
    let (kind, public) = probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        handle_id,
        generation,
        secret,
    );
    assert_eq!(kind, 3);
    assert_eq!(public, b"public-owner");
    assert_eq!(key_files(&scratch.vault).len(), 1);
}

#[test]
fn stale_generations_and_deleted_handles_are_refused() {
    let scratch = Scratch::new("stale");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let secret1 = b"rotate-secret-generation-one";
    let secret2 = b"rotate-secret-generation-two";
    let public1 = b"rotate-public-one";
    let public2 = b"rotate-public-two";
    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        5,
        secret1,
        public1,
    );

    let (mut body, raw) = expect_ok(transact(
        &mut session,
        binder,
        op::ROTATE,
        rotate_parcel(Some(OWNER_PKG), handle_id, generation, secret2, public2),
        OWNER_UID,
        2001,
    ));
    let next_generation = body.read_int32().expect("rotated generation");
    assert_eq!(next_generation, generation + 1);
    assert_eq!(body.data_avail(), 0);
    assert_eq!(raw.len(), 8, "ROTATE reply is header+generation");
    assert!(!contains_subslice(&raw, secret2));

    // Old generation is stale for every operation.
    for outcome in [
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
        transact(
            &mut session,
            binder,
            op::ROTATE,
            rotate_parcel(Some(OWNER_PKG), handle_id, generation, b"secret3", b"pub3"),
            OWNER_UID,
            2001,
        ),
        transact(
            &mut session,
            binder,
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
    ] {
        expect_exception(outcome, EX_ILLEGAL_STATE, MSG_STALE);
    }

    let (kind, public) = probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        handle_id,
        next_generation,
        secret2,
    );
    assert_eq!(kind, 5);
    assert_eq!(public, public2);

    // The vault holds only the new generation; the old secret is gone.
    let files = key_files(&scratch.vault);
    assert_eq!(files.len(), 1);
    let vault_bytes = fs::read(scratch.vault.join(files.iter().next().expect("file"))).expect("vault record");
    assert!(contains_subslice(&vault_bytes, secret2));
    assert!(!contains_subslice(&vault_bytes, secret1));
    assert_eq!(mode(&scratch.vault), 0o700);
    let key_file = scratch.vault.join(files.iter().next().expect("file"));
    assert_eq!(mode(&key_file), 0o600);
    assert_no_temp_files(&scratch.vault);

    // DELETE removes the record and retires the handle.
    let (body, raw) = expect_ok(transact(
        &mut session,
        binder,
        op::DELETE,
        delete_parcel(Some(OWNER_PKG), handle_id, next_generation),
        OWNER_UID,
        2001,
    ));
    assert_eq!(body.data_avail(), 0);
    assert_eq!(raw.len(), 4, "DELETE reply is only the header");
    assert!(key_files(&scratch.vault).is_empty(), "DELETE unlinks the vault record");

    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, next_generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), handle_id, next_generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );

    // A later CREATE mints a different handle.
    let (new_handle, new_generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        6,
        b"fresh-secret",
        b"fresh-public",
    );
    assert_ne!(new_handle, handle_id, "mint must not reuse a retired handle");
    assert_eq!(new_generation, 1);
    assert_eq!(key_files(&scratch.vault).len(), 1);
}

#[test]
fn cross_session_handles_are_separated() {
    let scratch_a = Scratch::new("xa");
    let scratch_b = Scratch::new("xb");
    let mut session_a = attach_real(&scratch_a);
    let mut session_b = attach_real(&scratch_b);
    set_packages(&mut session_a, &[(OWNER_UID, OWNER_PKG)]);
    set_packages(&mut session_b, &[(OWNER_UID, OWNER_PKG)]);
    let binder_a = keystore_binder(&mut session_a);
    let binder_b = keystore_binder(&mut session_b);
    let secret_a = b"session-a-secret";
    let secret_b = b"session-b-secret";

    let (handle_a, generation_a) = create_key(
        &mut session_a,
        binder_a,
        OWNER_UID,
        2001,
        OWNER_PKG,
        1,
        secret_a,
        b"public-a",
    );
    assert!(scratch_a.vault.is_dir());
    assert!(!scratch_b.vault.exists(), "session B vault must stay absent");

    // Session B does not know session A's handle: refused as foreign.
    for outcome in [
        transact(
            &mut session_b,
            binder_b,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_a, generation_a),
            OWNER_UID,
            2001,
        ),
        transact(
            &mut session_b,
            binder_b,
            op::ROTATE,
            rotate_parcel(Some(OWNER_PKG), handle_a, generation_a, secret_b, b"pub"),
            OWNER_UID,
            2001,
        ),
        transact(
            &mut session_b,
            binder_b,
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), handle_a, generation_a),
            OWNER_UID,
            2001,
        ),
    ] {
        expect_exception(outcome, EX_SECURITY, MSG_FOREIGN);
    }
    assert_eq!(
        key_files(&scratch_a.vault).len(),
        1,
        "session B must not delete session A's record"
    );

    let (handle_b, generation_b) = create_key(
        &mut session_b,
        binder_b,
        OWNER_UID,
        2001,
        OWNER_PKG,
        1,
        secret_b,
        b"public-b",
    );
    assert_ne!(scratch_a.vault, scratch_b.vault);
    assert_ne!(handle_b, handle_a);
    let file_a = fs::read(scratch_a.vault.join(key_files(&scratch_a.vault).iter().next().expect("a")))
        .expect("a record");
    let file_b = fs::read(scratch_b.vault.join(key_files(&scratch_b.vault).iter().next().expect("b")))
        .expect("b record");
    assert!(contains_subslice(&file_a, secret_a));
    assert!(!contains_subslice(&file_a, secret_b));
    assert!(contains_subslice(&file_b, secret_b));
    assert!(!contains_subslice(&file_b, secret_a));

    // Session A refuses session B's handle too.
    expect_exception(
        transact(
            &mut session_a,
            binder_a,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_b, generation_b),
            OWNER_UID,
            2001,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );
}

#[test]
fn vault_rejects_symlinks_and_unsafe_permissions() {
    // A symlinked vault path fails without touching the target.
    let scratch_link = Scratch::new("vaultlink");
    let outside = scratch_link.root.join("outside");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&outside)
        .expect("outside dir");
    std::os::unix::fs::symlink(&outside, &scratch_link.vault).expect("vault symlink");
    let mut link_session = attach_real(&scratch_link);
    let link_binder = keystore_binder(&mut link_session);
    set_packages(&mut link_session, &[(OWNER_UID, OWNER_PKG)]);
    expect_exception(
        transact(
            &mut link_session,
            link_binder,
            op::CREATE,
            create_parcel(Some(OWNER_PKG), 1, b"secret", b"pub"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert_eq!(
        fs::read_dir(&outside).expect("outside entries").count(),
        0,
        "symlinked vault target must not receive records"
    );

    // An existing vault with group/other permissions is refused.
    let scratch_mode = Scratch::new("vaultmode");
    fs::DirBuilder::new()
        .mode(0o755)
        .create(&scratch_mode.vault)
        .expect("wide vault");
    let mut mode_session = attach_real(&scratch_mode);
    let mode_binder = keystore_binder(&mut mode_session);
    set_packages(&mut mode_session, &[(OWNER_UID, OWNER_PKG)]);
    expect_exception(
        transact(
            &mut mode_session,
            mode_binder,
            op::CREATE,
            create_parcel(Some(OWNER_PKG), 1, b"secret", b"pub"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert!(key_files(&scratch_mode.vault).is_empty());

    // A tampered record mode or symlinked record is refused on read.
    let scratch_file = Scratch::new("filemode");
    let mut file_session = attach_real(&scratch_file);
    let file_binder = keystore_binder(&mut file_session);
    set_packages(&mut file_session, &[(OWNER_UID, OWNER_PKG)]);
    let secret = b"tamper-secret";
    let (handle_id, generation) = create_key(
        &mut file_session,
        file_binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        1,
        secret,
        b"pub",
    );
    let record = scratch_file
        .vault
        .join(key_files(&scratch_file.vault).iter().next().expect("record"));
    fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).expect("widen record");
    expect_exception(
        transact(
            &mut file_session,
            file_binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).expect("restore record");
    let (_, public) = probe_key(
        &mut file_session,
        file_binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        handle_id,
        generation,
        secret,
    );
    assert_eq!(public, b"pub");

    let target_before = fs::read(&record).expect("record copy");
    let target = scratch_file.root.join("record-target");
    fs::write(&target, &target_before).expect("target copy");
    fs::remove_file(&record).expect("remove record");
    std::os::unix::fs::symlink(&target, &record).expect("record symlink");
    expect_exception(
        transact(
            &mut file_session,
            file_binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert_eq!(
        fs::read(&target).expect("target unchanged"),
        target_before,
        "refused record symlink must not modify its target"
    );
}

#[test]
fn malformed_requests_are_refused_without_creating_storage() {
    let scratch = Scratch::new("malformed");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    let mut bad_parcels = vec![
        create_parcel(Some(OWNER_PKG), 1, b"", b"pub"),
        create_parcel(None, 1, b"secret", b"pub"),
        create_parcel(Some(OWNER_PKG), -1, b"secret", b"pub"),
        create_parcel(Some(OWNER_PKG), 1, &vec![0u8; 64 * 1024 + 1], b"pub"),
        create_parcel(Some(OWNER_PKG), 1, b"secret", &vec![0u8; 64 * 1024 + 1]),
    ];
    // A well-formed prefix that stops before the required secret byte array.
    let mut truncated_create = Parcel::new();
    truncated_create
        .write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    truncated_create
        .write_string16(OWNER_PKG)
        .expect("claimed package");
    truncated_create.write_int32(1);
    truncated_create.set_data_position(0);
    bad_parcels.push(truncated_create);

    for data in bad_parcels {
        expect_exception(
            transact(&mut session, binder, op::CREATE, data, OWNER_UID, 2001),
            EX_ILLEGAL_ARGUMENT,
            MSG_INVALID,
        );
    }
    assert!(
        !scratch.vault.exists(),
        "malformed requests must fail before touching the vault"
    );

    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        2,
        b"valid-secret",
        b"valid-public",
    );
    assert!(scratch.vault.is_dir());
    assert!(handle_id > 0);
    assert_eq!(generation, 1);
}

#[test]
fn owner_process_death_retires_handles_and_drops_live_secrets() {
    let scratch = Scratch::new("death");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let secret_dead = b"dead-process-secret";
    let secret_live = b"live-process-secret";
    let (dead_handle, dead_generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        1,
        secret_dead,
        b"public-dead",
    );
    let (live_handle, live_generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2002,
        OWNER_PKG,
        1,
        secret_live,
        b"public-live",
    );
    assert_eq!(key_files(&scratch.vault).len(), 2);

    session.host_mut().objects_process_died(2001);

    // The dead process's handle is retired; even the owner package gets stale.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), dead_handle, dead_generation),
            OWNER_UID,
            2003,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), dead_handle, dead_generation),
            OWNER_UID,
            2003,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );

    // The other owner process still works.
    let (kind, public) = probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2003,
        OWNER_PKG,
        live_handle,
        live_generation,
        secret_live,
    );
    assert_eq!(kind, 1);
    assert_eq!(public, b"public-live");

    // Vault records persist for the Session lifetime (`scope: task` keeps app
    // data); SessionData cleans them on session destroy and `scope: app`.
    assert_eq!(key_files(&scratch.vault).len(), 2);
    session.host_mut().objects_process_died(0);
    session.host_mut().objects_process_died(9999);
    probe_key(
        &mut session,
        binder,
        OWNER_UID,
        2003,
        OWNER_PKG,
        live_handle,
        live_generation,
        secret_live,
    );

    session.host_mut().objects_process_died(2002);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), live_handle, live_generation),
            OWNER_UID,
            2003,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
}

#[test]
fn launcher_injection_always_overwrites_a_requested_vault_path() {
    let mut specs = vec![
        ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Real,
            config: ModuleConfig::from_json(
                MODULE_ID,
                &json!({VAULT_DIR_KEY: "/tmp/hostile-vault", "other": true}),
            )
            .expect("hostile config"),
            auto: None,
        },
        ModuleSpec::new("core", Profile::Real),
    ];
    let genuine = Path::new("/tmp/genuine-session-vault");
    inject_vault_dir(&mut specs, genuine).expect("inject vault path");
    assert_eq!(
        specs[0].config.string(VAULT_DIR_KEY),
        Some("/tmp/genuine-session-vault")
    );
    assert_eq!(specs[0].config.get("other"), Some(&json!(true)));
    assert!(specs[1].config.is_empty(), "other module configs are untouched");

    let bad = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
    let error = inject_vault_dir(&mut specs, &bad).expect_err("non-UTF8 vault path refused");
    assert_eq!(error.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(error.to_string().contains("not valid UTF-8"));
    assert_eq!(
        specs[0].config.string(VAULT_DIR_KEY),
        Some("/tmp/genuine-session-vault"),
        "failed injection leaves the previous config intact"
    );
}

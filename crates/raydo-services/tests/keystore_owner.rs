//! Behaviour tests for the `security.keystore` Session-owned software key
//! owner (`raydo.keystore`, `dev.raydo.keystore.IAcosKeyOwner`).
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
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::{BinderId, Parcel};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY, NO_EXCEPTION};
use raydo_services::module::{ModuleConfig, ModuleSpec, Profile, SessionModules};
use raydo_services::modules::keystore::{
    inject_vault_dir, op, op_status, MODULE_ID, SERVICE_DESCRIPTOR, SERVICE_NAME, VAULT_DIR_KEY,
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
            "raydo-k2a-{label}-{}-{}",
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

fn attach_real_at(vault: &Path) -> SessionModules {
    let vault = vault.to_string_lossy().into_owned();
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

fn attach_real(scratch: &Scratch) -> SessionModules {
    attach_real_at(&scratch.vault)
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
        .expect("raydo.keystore is registered")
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
        if exception == raydo_services::exception::EX_SERVICE_SPECIFIC {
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
    // The launcher always supplies the Session-private vault path (without
    // creating it). Omitted default installs only the lightweight first-use
    // node + hook; no vault, files, crypto or owner work happens while unused.
    absent.set_keystore_vault(Some(scratch.vault.clone()));
    absent.attach(&[]).expect("attach core only");
    let lightweight = absent
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("omitted default exposes the lightweight raydo.keystore hook node");
    assert_eq!(
        absent.host().descriptor_of(lightweight),
        Some(SERVICE_DESCRIPTOR),
        "lightweight node answers the owner descriptor"
    );
    assert!(
        absent.host().has_first_use_hook(lightweight),
        "omitted default waits for one authenticated first-use transaction"
    );
    assert!(!scratch.vault.exists(), "unused default must not create a vault");
    assert_eq!(absent.registry().profile(MODULE_ID), Some(Profile::Off));

    let mut off = attach_off(&scratch);
    assert!(
        off.host_mut()
            .check_service(SERVICE_NAME)
            .expect("lookup")
            .is_none(),
        "explicit off must not register raydo.keystore"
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
    assert!(!scratch.app_data.join("raydo-keystore").exists());
    assert!(!scratch.app_data.join("raydo-keystore/entries.properties").exists());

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
fn caller_identity_comes_from_transport_and_untrusted_package_is_refused() {
    let scratch = Scratch::new("auth");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );
    let secret = b"transport-only-secret-material";

    // A claimed package that is not mapped to the calling uid is refused even
    // when the uid itself is known. Authentication never trusts the string.
    for parcel in [
        create_parcel(Some("com.evil.spoofed"), 11, secret, b"public-auth"),
        create_parcel(Some(OTHER_PKG), 11, secret, b"public-auth"),
    ] {
        let raw = expect_exception(
            transact(&mut session, binder, op::CREATE, parcel, OWNER_UID, 2001),
            EX_SECURITY,
            MSG_SECURITY,
        );
        assert!(!contains_subslice(&raw, secret));
        assert!(!contains_subslice(&raw, OWNER_PKG.as_bytes()));
        assert!(!contains_subslice(&raw, OTHER_PKG.as_bytes()));
    }
    assert!(
        !scratch.vault.exists(),
        "refused package claims must fail before touching the vault"
    );

    // The caller's own package resolves from transport uid through PMS.
    let (handle_id, generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        11,
        secret,
        b"public-auth",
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
    assert_eq!(kind, 11);
    assert_eq!(public, b"public-auth");

    // Another claimed package still cannot touch the transport-owned handle.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OTHER_PKG), handle_id, generation),
            OWNER_UID,
            2001,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );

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

    // Another uid, claiming its own trusted package, is denied on every op.
    for outcome in [
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OTHER_PKG), handle_id, generation),
            OTHER_UID,
            2002,
        ),
        transact(
            &mut session,
            binder,
            op::ROTATE,
            rotate_parcel(Some(OTHER_PKG), handle_id, generation, new_secret, b"pub2"),
            OTHER_UID,
            2002,
        ),
        transact(
            &mut session,
            binder,
            op::DELETE,
            delete_parcel(Some(OTHER_PKG), handle_id, generation),
            OTHER_UID,
            2002,
        ),
    ] {
        let raw = expect_exception(outcome, EX_SECURITY, MSG_FOREIGN);
        assert!(!contains_subslice(&raw, secret));
    }

    // Claiming the owner package from another uid is an untrusted package.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), handle_id, generation),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );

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

    // Same uid but PMS now maps it to a different package: the old claimed
    // package is untrusted, and the new trusted package still cannot bind the
    // old owner's handle.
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
        MSG_SECURITY,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::PROBE,
            probe_parcel(Some(OTHER_PKG), handle_id, generation),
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

// ---------------------------------------------------------------- K2B helpers

const NOW_MS: i64 = 1_700_000_000_000;

fn write_list(data: &mut Parcel, items: &[&str]) {
    data.write_string16_array(Some(items)).expect("string list");
}

fn write_key_spec(
    data: &mut Parcel,
    alias: &str,
    alg: &str,
    key_size: i32,
    purposes: i32,
    block_modes: &[&str],
    enc_paddings: &[&str],
    sig_paddings: &[&str],
    digests: &[&str],
    randomized: bool,
    valid_start: i64,
    valid_end_origination: i64,
    valid_end_consumption: i64,
) {
    data.write_string16(alias).expect("alias");
    data.write_string16(alg).expect("algorithm");
    data.write_int32(key_size);
    data.write_int32(purposes);
    write_list(data, block_modes);
    write_list(data, enc_paddings);
    write_list(data, sig_paddings);
    write_list(data, digests);
    data.write_int32(if randomized { 1 } else { 0 });
    data.write_int64(valid_start);
    data.write_int64(valid_end_origination);
    data.write_int64(valid_end_consumption);
}

fn generate_parcel(
    claimed: &str,
    code: u32,
    alias: &str,
    alg: &str,
    key_size: i32,
    purposes: i32,
    block_modes: &[&str],
    enc_paddings: &[&str],
    sig_paddings: &[&str],
    digests: &[&str],
    randomized: bool,
    validity: (i64, i64, i64),
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    write_key_spec(
        &mut data,
        alias,
        alg,
        key_size,
        purposes,
        block_modes,
        enc_paddings,
        sig_paddings,
        digests,
        randomized,
        validity.0,
        validity.1,
        validity.2,
    );
    data.set_data_position(0);
    assert!(code == op::GENERATE_SYMMETRIC || code == op::GENERATE_ASYMMETRIC);
    data
}

#[allow(clippy::too_many_arguments)]
fn import_parcel(
    claimed: &str,
    alias: &str,
    entry_type: i32,
    alg: &str,
    key_size: i32,
    purposes: i32,
    block_modes: &[&str],
    enc_paddings: &[&str],
    sig_paddings: &[&str],
    digests: &[&str],
    randomized: bool,
    validity: (i64, i64, i64),
    secret: &[u8],
    public: &[u8],
    chain: &[&[u8]],
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_string16(alias).expect("alias");
    data.write_int32(entry_type);
    data.write_string16(alg).expect("algorithm");
    data.write_int32(key_size);
    data.write_int32(purposes);
    write_list(&mut data, block_modes);
    write_list(&mut data, enc_paddings);
    write_list(&mut data, sig_paddings);
    write_list(&mut data, digests);
    data.write_int32(if randomized { 1 } else { 0 });
    data.write_int64(validity.0);
    data.write_int64(validity.1);
    data.write_int64(validity.2);
    data.write_byte_array(Some(secret)).expect("secret");
    data.write_byte_array(Some(public)).expect("public");
    data.write_int32(chain.len() as i32);
    for cert in chain {
        data.write_byte_array(Some(cert)).expect("chain cert");
    }
    data.set_data_position(0);
    data
}

fn alias_parcel(claimed: &str, alias: &str) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_string16(alias).expect("alias");
    data.set_data_position(0);
    data
}

fn pkg_parcel(claimed: &str) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.set_data_position(0);
    data
}

fn info_parcel(claimed: &str, handle_id: i64, generation: i32) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(handle_id);
    data.write_int32(generation);
    data.set_data_position(0);
    data
}

fn read_string_list(body: &mut Parcel) -> Vec<String> {
    let items = body
        .read_string16_array()
        .expect("string list")
        .expect("non-null string list");
    items
        .into_iter()
        .map(|item| item.expect("non-null string"))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Info {
    handle_id: i64,
    generation: i32,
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
    randomized: bool,
    created_at: i64,
    public: Vec<u8>,
    chain: Vec<Vec<u8>>,
}

fn read_info(body: &mut Parcel) -> Info {
    let handle_id = body.read_int64().expect("handle id");
    let generation = body.read_int32().expect("generation");
    let entry_type = body.read_int32().expect("entry type");
    let has_alias = body.read_int32().expect("has alias");
    let alias = match has_alias {
        0 => None,
        1 => Some(
            body.read_string16()
                .expect("alias read")
                .expect("non-null alias"),
        ),
        other => panic!("bad has_alias {other}"),
    };
    let alg = body
        .read_string16()
        .expect("alg read")
        .expect("non-null alg");
    let key_size = body.read_int32().expect("key size");
    let purposes = body.read_int32().expect("purposes");
    let origin = body.read_int32().expect("origin");
    let valid_start = body.read_int64().expect("valid start");
    let valid_end_origination = body.read_int64().expect("valid end origination");
    let valid_end_consumption = body.read_int64().expect("valid end consumption");
    let block_modes = read_string_list(body);
    let enc_paddings = read_string_list(body);
    let sig_paddings = read_string_list(body);
    let digests = read_string_list(body);
    let randomized = body.read_int32().expect("randomized") != 0;
    let created_at = body.read_int64().expect("created at");
    let public = body
        .read_byte_array()
        .expect("public read")
        .expect("non-null public");
    let chain_count = body.read_int32().expect("chain count");
    assert!(chain_count >= 0, "negative chain count");
    let mut chain = Vec::with_capacity(chain_count as usize);
    for _ in 0..chain_count {
        chain.push(
            body.read_byte_array()
                .expect("cert read")
                .expect("non-null cert"),
        );
    }
    Info {
        handle_id,
        generation,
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
        randomized,
        created_at,
        public,
        chain,
    }
}

fn expect_stored(mut body: Parcel) -> Info {
    let info = read_info(&mut body);
    assert_eq!(body.data_avail(), 0, "stored reply trailing bytes");
    info
}

fn owner_generate(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    code: u32,
    alias: &str,
    alg: &str,
    key_size: i32,
    purposes: i32,
    block_modes: &[&str],
    enc_paddings: &[&str],
    sig_paddings: &[&str],
    digests: &[&str],
    randomized: bool,
    validity: (i64, i64, i64),
) -> (Info, Vec<u8>) {
    let parcel = generate_parcel(
        claimed,
        code,
        alias,
        alg,
        key_size,
        purposes,
        block_modes,
        enc_paddings,
        sig_paddings,
        digests,
        randomized,
        validity,
    );
    let (body, raw) = expect_ok(transact(session, binder, code, parcel, uid, pid));
    (expect_stored(body), raw)
}

fn owner_import(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    parcel: Parcel,
) -> (Info, Vec<u8>) {
    let (body, raw) = expect_ok(transact(
        session,
        binder,
        op::IMPORT_ENTRY,
        parcel,
        uid,
        pid,
    ));
    (expect_stored(body), raw)
}

fn owner_lookup(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    alias: &str,
) -> Option<Info> {
    let (mut body, _raw) = expect_ok(transact(
        session,
        binder,
        op::LOOKUP_ALIAS,
        alias_parcel(claimed, alias),
        uid,
        pid,
    ));
    let found = body.read_int32().expect("found flag");
    match found {
        0 => {
            assert_eq!(body.data_avail(), 0);
            None
        }
        1 => {
            let info = read_info(&mut body);
            assert_eq!(body.data_avail(), 0);
            Some(info)
        }
        other => panic!("bad found flag {other}"),
    }
}

fn owner_info(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    handle_id: i64,
    generation: i32,
) -> Info {
    let (mut body, _raw) = expect_ok(transact(
        session,
        binder,
        op::GET_INFO,
        info_parcel(claimed, handle_id, generation),
        uid,
        pid,
    ));
    let info = read_info(&mut body);
    assert_eq!(body.data_avail(), 0);
    info
}

fn owner_list(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
) -> Vec<String> {
    let (mut body, _raw) = expect_ok(transact(
        session,
        binder,
        op::LIST_ALIASES,
        pkg_parcel(claimed),
        uid,
        pid,
    ));
    let count = body.read_int32().expect("alias count");
    assert!(count >= 0);
    let mut aliases = Vec::new();
    for _ in 0..count {
        aliases.push(
            body.read_string16()
                .expect("alias read")
                .expect("non-null alias"),
        );
    }
    assert_eq!(body.data_avail(), 0);
    aliases
}

fn owner_contains(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    alias: &str,
) -> bool {
    let (mut body, _raw) = expect_ok(transact(
        session,
        binder,
        op::CONTAINS_ALIAS,
        alias_parcel(claimed, alias),
        uid,
        pid,
    ));
    let value = body.read_int32().expect("contains flag");
    assert_eq!(body.data_avail(), 0);
    value != 0
}

fn owner_delete_alias(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    alias: &str,
) -> bool {
    let (mut body, _raw) = expect_ok(transact(
        session,
        binder,
        op::DELETE_ALIAS,
        alias_parcel(claimed, alias),
        uid,
        pid,
    ));
    let value = body.read_int32().expect("deleted flag");
    assert_eq!(body.data_avail(), 0);
    value != 0
}

/// Minimal parser for the `RAYDOK002` vault record, used to prove that secret
/// and private material stays in the vault and never appears in a Binder reply.
fn read_vault_record(path: &Path) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
    let bytes = fs::read(path).expect("vault record");
    assert_eq!(&bytes[..8], b"RAYDOK002");
    let mut pos = 8usize;
    let take = |pos: &mut usize, len: usize| -> &[u8] {
        let out = &bytes[*pos..*pos + len];
        *pos += len;
        out
    };
    take(&mut pos, 8 + 4 + 4 + 4 + 4); // handle, gen, kind, uid, pid
    let pkg_len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
    take(&mut pos, pkg_len);
    // meta: entry_type i32, has_alias u8, [alias], alg string, 3 i32,
    // 3 i64, 4 string lists, randomized u8, created i64
    take(&mut pos, 4);
    let has_alias = take(&mut pos, 1)[0];
    if has_alias == 1 {
        let len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
        take(&mut pos, len);
    }
    let alg_len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
    take(&mut pos, alg_len);
    take(&mut pos, 12 + 24);
    for _ in 0..4 {
        let count = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
        for _ in 0..count {
            let len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
            take(&mut pos, len);
        }
    }
    take(&mut pos, 1 + 8);
    let secret_len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
    let secret = take(&mut pos, secret_len).to_vec();
    let public_len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
    let public = take(&mut pos, public_len).to_vec();
    let chain_count = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
    let mut chain = Vec::new();
    for _ in 0..chain_count {
        let len = u32::from_le_bytes(take(&mut pos, 4).try_into().unwrap()) as usize;
        chain.push(take(&mut pos, len).to_vec());
    }
    assert_eq!(pos, bytes.len());
    (secret, public, chain)
}

fn run_openssl(args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("openssl");
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn openssl");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("openssl stdin")
            .write_all(input)
            .expect("write openssl stdin");
    }
    let out = child.wait_with_output().expect("openssl output");
    assert!(
        out.status.success(),
        "openssl {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn verify_self_signed(scratch: &Scratch, label: &str, cert_der: &[u8], public_der: &[u8]) {
    let cert = scratch.root.join(format!("{label}.der"));
    let pem = scratch.root.join(format!("{label}.pem"));
    fs::write(&cert, cert_der).expect("write cert der");
    run_openssl(
        &[
            "x509",
            "-inform",
            "DER",
            "-in",
            cert.to_str().unwrap(),
            "-out",
            pem.to_str().unwrap(),
        ],
        None,
    );
    let pub_pem = run_openssl(
        &[
            "x509",
            "-inform",
            "DER",
            "-in",
            cert.to_str().unwrap(),
            "-pubkey",
            "-noout",
        ],
        None,
    );
    let pub_der = run_openssl(
        &["pkey", "-pubin", "-outform", "DER"],
        Some(pub_pem.as_slice()),
    );
    assert_eq!(pub_der, public_der, "cert public key matches GET_INFO public key");
    let verify = run_openssl(
        &[
            "verify",
            "-CAfile",
            pem.to_str().unwrap(),
            pem.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        String::from_utf8_lossy(&verify).contains(": OK"),
        "certificate must verify against itself"
    );
}

fn test_validity() -> (i64, i64, i64) {
    (NOW_MS, 0, 0)
}

#[test]
fn typed_symmetric_and_asymmetric_generation_returns_only_public_metadata() {
    let scratch = Scratch::new("typedgen");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    // Symmetric algorithms.
    for (alg, bits, digests) in [
        ("AES", 256, vec![]),
        ("HmacSHA1", 160, vec!["SHA-1"]),
        ("HmacSHA256", 256, vec!["SHA-256"]),
        ("HmacSHA384", 384, vec!["SHA-384"]),
        ("HmacSHA512", 512, vec!["SHA-512"]),
    ] {
        let alias = format!("gen-{alg}-{bits}");
        let (modes, enc, sig, purposes) = if alg == "AES" {
            (
                vec!["GCM", "CBC"],
                vec!["NoPadding", "PKCS7Padding"],
                vec![],
                3, // ENCRYPT | DECRYPT
            )
        } else {
            (vec![], vec![], vec![], 4) // SIGN
        };
        let digest_refs: Vec<&str> = digests.clone();
        let (info, raw) = owner_generate(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            op::GENERATE_SYMMETRIC,
            &alias,
            alg,
            bits,
            purposes,
            &modes,
            &enc,
            &sig,
            &digest_refs,
            true,
            test_validity(),
        );
        assert_eq!(info.alias.as_deref(), Some(alias.as_str()));
        assert_eq!(info.entry_type, 1, "secret entry type");
        assert_eq!(info.alg, alg);
        assert_eq!(info.key_size, bits);
        assert_eq!(info.purposes, purposes);
        assert_eq!(info.origin, 1, "generated origin");
        assert_eq!(info.valid_start, NOW_MS);
        assert_eq!(info.randomized, true);
        assert!(info.created_at > 0);
        assert!(info.public.is_empty(), "secret metadata has no public key");
        assert!(info.chain.is_empty());
        assert_eq!(info.block_modes, modes);
        assert_eq!(info.enc_paddings, enc);
        assert_eq!(info.sig_paddings, sig);
        assert_eq!(info.digests, digests);
        // Vault holds the secret; the Binder reply does not.
        let path = scratch
            .vault
            .join(format!("{:016x}.key", info.handle_id as u64));
        let (secret, _, _) = read_vault_record(&path);
        assert_eq!(secret.len(), (bits / 8) as usize);
        assert!(
            !contains_subslice(&raw, &secret),
            "{alg} generation reply leaked secret bytes"
        );
        // Lookup returns the same opaque handle and public metadata only.
        let looked = owner_lookup(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            &alias,
        )
        .expect("alias lookup");
        assert_eq!(looked.handle_id, info.handle_id);
        assert_eq!(looked.generation, info.generation);
    }

    // RSA self-signed certificate, validity window and public verification.
    let rsa_start = 1_700_000_000_000i64; // 2023-11-14T22:13:20Z
    let rsa_end = 1_800_000_000_000i64; // 2027-01-15T08:00:00Z
    let (rsa, raw) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "gen-rsa",
        "RSA",
        2048,
        12, // SIGN | VERIFY
        &[],
        &[],
        &["PKCS1"],
        &["SHA-256", "SHA-384"],
        true,
        (rsa_start, rsa_end, 0),
    );
    assert_eq!(rsa.entry_type, 2, "private entry type");
    assert_eq!(rsa.alg, "RSA");
    assert_eq!(rsa.key_size, 2048);
    assert_eq!(rsa.origin, 1);
    assert_eq!(rsa.valid_start, rsa_start);
    assert_eq!(rsa.valid_end_origination, rsa_end);
    assert_eq!(rsa.valid_end_consumption, 0);
    assert_eq!(rsa.chain.len(), 1, "generated RSA gets one self-signed cert");
    assert!(!rsa.public.is_empty());
    let rsa_path = scratch
        .vault
        .join(format!("{:016x}.key", rsa.handle_id as u64));
    let (rsa_secret, _, _) = read_vault_record(&rsa_path);
    assert!(!rsa_secret.is_empty());
    assert!(!contains_subslice(&raw, &rsa_secret), "RSA reply leaked private key");
    verify_self_signed(&scratch, "rsa", &rsa.chain[0], &rsa.public);
    let cert_dates = run_openssl(
        &[
            "x509",
            "-inform",
            "DER",
            "-in",
            scratch.root.join("rsa.der").to_str().unwrap(),
            "-noout",
            "-startdate",
            "-enddate",
        ],
        None,
    );
    let dates = String::from_utf8_lossy(&cert_dates);
    assert!(dates.contains("notBefore=Nov 14 22:13:20 2023 GMT"), "{dates}");
    assert!(dates.contains("notAfter=Jan 15 08:00:00 2027 GMT"), "{dates}");

    // EC curves P-256, P-384, P-521.
    for bits in [256, 384, 521] {
        let alias = format!("gen-ec-{bits}");
        let (ec, raw) = owner_generate(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            op::GENERATE_ASYMMETRIC,
            &alias,
            "EC",
            bits,
            12, // SIGN | VERIFY
            &[],
            &[],
            &[],
            &["SHA-256"],
            true,
            test_validity(),
        );
        assert_eq!(ec.alg, "EC");
        assert_eq!(ec.key_size, bits);
        assert_eq!(ec.chain.len(), 1);
        let path = scratch
            .vault
            .join(format!("{:016x}.key", ec.handle_id as u64));
        let (secret, _, _) = read_vault_record(&path);
        assert!(!secret.is_empty());
        assert!(!contains_subslice(&raw, &secret), "EC reply leaked private key");
        verify_self_signed(&scratch, &format!("ec{bits}"), &ec.chain[0], &ec.public);
    }
}

#[test]
fn import_lifecycle_and_duplicate_alias_overwrite_are_atomic() {
    let scratch = Scratch::new("import");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    // Import a secret key with known bytes.
    let secret1 = b"import-secret-one-0123456789abcd";
    let (imported, raw) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "imp-aes",
            1,
            "AES",
            256,
            3,
            &["GCM", "CBC"],
            &["NoPadding", "PKCS7Padding"],
            &[],
            &[],
            true,
            test_validity(),
            secret1,
            &[],
            &[],
        ),
    );
    assert_eq!(imported.alias.as_deref(), Some("imp-aes"));
    assert_eq!(imported.entry_type, 1);
    assert_eq!(imported.origin, 2, "imported origin");
    assert_eq!(imported.key_size, 256);
    assert!(!contains_subslice(&raw, secret1), "import reply leaked secret");
    assert_eq!(key_files(&scratch.vault).len(), 1);

    // Duplicate alias overwrite reuses the handle ID, advances generation and
    // atomically replaces the single vault record.
    let secret2 = b"import-secret-two-fedcba98765432";
    let (overwritten, raw) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "imp-aes",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            secret2,
            &[],
            &[],
        ),
    );
    assert_eq!(overwritten.handle_id, imported.handle_id);
    assert_eq!(overwritten.generation, imported.generation + 1);
    assert!(!contains_subslice(&raw, secret2));
    assert_eq!(key_files(&scratch.vault).len(), 1);
    let path = scratch
        .vault
        .join(format!("{:016x}.key", imported.handle_id as u64));
    let (vault_secret, _, _) = read_vault_record(&path);
    assert_eq!(vault_secret, secret2, "old secret must be gone after overwrite");
    assert_no_temp_files(&scratch.vault);
    // Old generation is stale for metadata and new generation is current.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, imported.handle_id, imported.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    let current = owner_info(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        overwritten.handle_id,
        overwritten.generation,
    );
    assert_eq!(current.generation, overwritten.generation);
    assert_eq!(current.block_modes, vec!["GCM".to_string()]);

    // Import a private key pair and a trusted certificate, then exercise
    // lookup, contains, list, delete and stale-handle re-create.
    let platform = run_openssl(
        &[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-outform",
            "DER",
        ],
        None,
    );
    let pub_der = run_openssl(
        &["pkey", "-inform", "DER", "-in", "/dev/stdin", "-pubout", "-outform", "DER"],
        Some(platform.as_slice()),
    );
    let cert_der = run_openssl(
        &[
            "req",
            "-new",
            "-x509",
            "-key",
            "/dev/stdin",
            "-subj",
            "/CN=imported-rsa",
            "-set_serial",
            "0x1234",
            "-not_before",
            "20231114221320Z",
            "-not_after",
            "20270115080000Z",
            "-sha256",
            "-outform",
            "DER",
        ],
        Some(platform.as_slice()),
    );
    let (private, raw) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "imp-rsa",
            2,
            "RSA",
            2048,
            12,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            true,
            test_validity(),
            &platform,
            &pub_der,
            &[&cert_der],
        ),
    );
    assert_eq!(private.entry_type, 2);
    assert_eq!(private.origin, 2);
    assert_eq!(private.public, pub_der);
    assert_eq!(private.chain, vec![cert_der.clone()]);
    assert!(!contains_subslice(&raw, &platform), "private import leaked key");
    verify_self_signed(&scratch, "imported-rsa", &private.chain[0], &private.public);

    let (cert, raw) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "imp-cert",
            3,
            "",
            0,
            0,
            &[],
            &[],
            &[],
            &[],
            true,
            (0, 0, 0),
            &[],
            &[],
            &[&cert_der],
        ),
    );
    assert_eq!(cert.entry_type, 3);
    assert_eq!(cert.origin, 2);
    assert_eq!(cert.chain, vec![cert_der.clone()]);
    assert!(cert.public.is_empty());
    assert!(!contains_subslice(&raw, &platform));

    assert!(owner_contains(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, "imp-rsa"));
    assert!(!owner_contains(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, "missing"));
    assert_eq!(
        owner_list(&mut session, binder, OWNER_UID, 2001, OWNER_PKG),
        vec![
            "imp-aes".to_string(),
            "imp-cert".to_string(),
            "imp-rsa".to_string()
        ]
    );
    let looked = owner_lookup(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, "imp-cert")
        .expect("certificate lookup");
    assert_eq!(looked.handle_id, cert.handle_id);
    assert_eq!(looked.generation, 1);

    // Delete alias retires the handle and unlinks the vault record.
    assert!(owner_delete_alias(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "imp-rsa"
    ));
    assert!(!owner_contains(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, "imp-rsa"));
    assert!(!owner_delete_alias(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "imp-rsa"
    ));
    assert_eq!(key_files(&scratch.vault).len(), 2);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, private.handle_id, private.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );

    // Re-create under the deleted alias mints a new handle ID; the old handle
    // stays stale.
    let (recreated, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "imp-rsa",
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            b"0123456789abcdef",
            &[],
            &[],
        ),
    );
    assert_ne!(recreated.handle_id, private.handle_id);
    assert_eq!(recreated.generation, 1);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, private.handle_id, private.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    assert_eq!(key_files(&scratch.vault).len(), 3);
}

#[test]
fn cross_package_access_and_untrusted_packages_are_denied() {
    let scratch = Scratch::new("crosspkg");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );
    let secret = b"owner-only-secret-material-00000";
    let (owner, raw) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "shared-alias",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            secret,
            &[],
            &[],
        ),
    );
    assert!(!contains_subslice(&raw, secret));

    // Another trusted package sees an empty namespace, cannot read metadata,
    // and importing the same alias creates its own handle without overwriting.
    assert!(owner_lookup(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "shared-alias"
    )
    .is_none());
    assert!(owner_list(&mut session, binder, OTHER_UID, 2002, OTHER_PKG).is_empty());
    assert!(!owner_contains(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "shared-alias"
    ));
    assert!(!owner_delete_alias(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "shared-alias"
    ));
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OTHER_PKG, owner.handle_id, owner.generation),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, owner.handle_id, owner.generation),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    let other_secret = b"other-package-secret-material-11";
    let (other, _) = owner_import(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        import_parcel(
            OTHER_PKG,
            "shared-alias",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            other_secret,
            &[],
            &[],
        ),
    );
    assert_ne!(other.handle_id, owner.handle_id);
    assert_eq!(key_files(&scratch.vault).len(), 2);
    let owner_now = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "shared-alias",
    )
    .expect("owner alias intact");
    assert_eq!(owner_now.handle_id, owner.handle_id);
    assert_eq!(owner_now.generation, owner.generation);

    // Other-package typed requests claiming the owner package are untrusted.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GENERATE_SYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_SYMMETRIC,
                "evil",
                "AES",
                256,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
            ),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_parcel(
                OWNER_PKG,
                "evil",
                1,
                "AES",
                256,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
                secret,
                &[],
                &[],
            ),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::LOOKUP_ALIAS,
            alias_parcel(OWNER_PKG, "shared-alias"),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    assert_eq!(key_files(&scratch.vault).len(), 2);
}

#[test]
fn vault_reload_and_process_death_preserve_scope_task_aliases() {
    let scratch = Scratch::new("reload");
    let secret = b"scope-task-secret-material-00000";
    let (handle_id, generation, alias) = {
        let mut session = attach_real(&scratch);
        let binder = keystore_binder(&mut session);
        set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
        let (info, _) = owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            import_parcel(
                OWNER_PKG,
                "task-alias",
                1,
                "AES",
                256,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
                secret,
                &[],
                &[],
            ),
        );
        (info.handle_id, info.generation, "task-alias")
    };

    // A fresh controller over the same Session vault recovers the alias and
    // handle without any guest-side key file.
    let mut reloaded = attach_real(&scratch);
    let binder = keystore_binder(&mut reloaded);
    set_packages(&mut reloaded, &[(OWNER_UID, OWNER_PKG)]);
    assert!(owner_contains(
        &mut reloaded,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        alias
    ));
    let looked = owner_lookup(
        &mut reloaded,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        alias,
    )
    .expect("alias after reload");
    assert_eq!(looked.handle_id, handle_id);
    assert_eq!(looked.generation, generation);
    let info = owner_info(
        &mut reloaded,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        handle_id,
        generation,
    );
    assert_eq!(info.alias.as_deref(), Some(alias));
    assert_eq!(info.alg, "AES");
    let path = scratch.vault.join(format!("{:016x}.key", handle_id as u64));
    assert_eq!(read_vault_record(&path).0, secret);

    // Owner-process death retires the dead PID's handle. The next call
    // rescans the vault, re-homes the persisted alias to a fresh handle and
    // leaves the old handle stale.
    reloaded.host_mut().objects_process_died(2001);
    expect_exception(
        transact(
            &mut reloaded,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, handle_id, generation),
            OWNER_UID,
            4001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    let fresh = owner_lookup(
        &mut reloaded,
        binder,
        OWNER_UID,
        4001,
        OWNER_PKG,
        alias,
    )
    .expect("re-homed alias after process death");
    assert_ne!(fresh.handle_id, handle_id);
    assert_eq!(fresh.generation, generation + 1);
    assert_eq!(fresh.alg, "AES");
    assert_eq!(key_files(&scratch.vault).len(), 1);
    let fresh_path = scratch
        .vault
        .join(format!("{:016x}.key", fresh.handle_id as u64));
    assert_eq!(read_vault_record(&fresh_path).0, secret);
    assert!(!path.exists(), "old vault record unlinked after re-home");
    expect_exception(
        transact(
            &mut reloaded,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, handle_id, generation),
            OWNER_UID,
            4001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
}

#[test]
fn typed_requests_reject_invalid_metadata_and_aliases() {
    let scratch = Scratch::new("invalidtyped");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let bad_requests = vec![
        (
            op::GENERATE_SYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_SYMMETRIC,
                "",
                "AES",
                256,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
            ),
        ),
        (
            op::GENERATE_SYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_SYMMETRIC,
                "bad-ecb",
                "AES",
                256,
                3,
                &["ECB"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
            ),
        ),
        (
            op::GENERATE_SYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_SYMMETRIC,
                "bad-hmac",
                "HmacSHA256",
                256,
                4,
                &[],
                &[],
                &[],
                &["SHA-512"],
                true,
                test_validity(),
            ),
        ),
        (
            op::GENERATE_ASYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_ASYMMETRIC,
                "bad-curve",
                "EC",
                300,
                12,
                &[],
                &[],
                &[],
                &["SHA-256"],
                true,
                test_validity(),
            ),
        ),
        (
            op::GENERATE_ASYMMETRIC,
            generate_parcel(
                OWNER_PKG,
                op::GENERATE_ASYMMETRIC,
                "bad-purpose",
                "EC",
                256,
                1,
                &[],
                &[],
                &[],
                &["SHA-256"],
                true,
                test_validity(),
            ),
        ),
        (
            op::IMPORT_ENTRY,
            import_parcel(
                OWNER_PKG,
                "bad-import",
                1,
                "AES",
                128,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
                b"short",
                &[],
                &[],
            ),
        ),
    ];
    for (code, parcel) in bad_requests {
        expect_exception(
            transact(&mut session, binder, code, parcel, OWNER_UID, 2001),
            EX_ILLEGAL_ARGUMENT,
            MSG_INVALID,
        );
    }
    assert!(!scratch.vault.exists(), "invalid typed requests create no vault");
}

// ---------------------------------------------------------------- K2C helpers

fn hex_bytes(text: &str) -> Vec<u8> {
    assert_eq!(text.len() % 2, 0, "hex length");
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex byte"))
        .collect()
}

#[derive(Debug)]
struct OpReply {
    op_id: i64,
    status: i32,
    detail: String,
    data: Vec<u8>,
    raw: Vec<u8>,
}

impl OpReply {
    fn assert_no_secret(&self, secret: &[u8], label: &str) {
        assert!(
            !contains_subslice(&self.raw, secret),
            "{label} reply leaked secret material"
        );
    }
}

fn read_op_reply(outcome: Outcome) -> OpReply {
    let (mut body, raw) = expect_ok(outcome);
    let op_id = body.read_int64().expect("op id");
    let status = body.read_int32().expect("op status");
    let detail = body
        .read_string16()
        .expect("op detail read")
        .unwrap_or_default();
    let data = body
        .read_byte_array()
        .expect("op data read")
        .expect("non-null op data");
    assert_eq!(body.data_avail(), 0, "operation reply trailing bytes");
    OpReply {
        op_id,
        status,
        detail,
        data,
        raw,
    }
}

fn expect_op_status(reply: OpReply, status: i32) -> OpReply {
    assert_eq!(
        reply.status, status,
        "unexpected operation status (detail={:?})",
        reply.detail
    );
    reply
}

fn begin_parcel(
    claimed: &str,
    handle_id: i64,
    generation: i32,
    kind: i32,
    transform: &str,
    iv: &[u8],
    tag_len_bits: i32,
) -> Parcel {
    begin_parcel_with_oaep(
        claimed,
        handle_id,
        generation,
        kind,
        transform,
        iv,
        tag_len_bits,
        None,
        None,
        &[],
    )
}

fn begin_parcel_with_oaep(
    claimed: &str,
    handle_id: i64,
    generation: i32,
    kind: i32,
    transform: &str,
    iv: &[u8],
    tag_len_bits: i32,
    oaep_digest: Option<&str>,
    oaep_mgf_digest: Option<&str>,
    oaep_label: &[u8],
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(handle_id);
    data.write_int32(generation);
    data.write_int32(kind);
    data.write_string16(transform).expect("transform");
    data.write_byte_array(Some(iv)).expect("iv bytes");
    data.write_int32(tag_len_bits);
    data.write_string16_opt(oaep_digest)
        .expect("oaep digest");
    data.write_string16_opt(oaep_mgf_digest)
        .expect("oaep mgf digest");
    data.write_byte_array(Some(oaep_label)).expect("oaep label");
    data.set_data_position(0);
    data
}

fn update_aad_parcel(claimed: &str, op_id: i64, aad: &[u8]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(op_id);
    data.write_byte_array(Some(aad)).expect("aad bytes");
    data.set_data_position(0);
    data
}

fn update_parcel(claimed: &str, op_id: i64, input: &[u8]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(op_id);
    data.write_byte_array(Some(input)).expect("input bytes");
    data.set_data_position(0);
    data
}

fn finish_parcel(claimed: &str, op_id: i64, input: &[u8]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(op_id);
    data.write_byte_array(Some(input)).expect("final bytes");
    data.set_data_position(0);
    data
}

fn abort_parcel(claimed: &str, op_id: i64) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(claimed).expect("claimed package");
    data.write_int64(op_id);
    data.set_data_position(0);
    data
}

#[allow(clippy::too_many_arguments)]
fn owner_begin(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    handle_id: i64,
    generation: i32,
    kind: i32,
    transform: &str,
    iv: &[u8],
    tag_len_bits: i32,
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::BEGIN,
        begin_parcel(claimed, handle_id, generation, kind, transform, iv, tag_len_bits),
        uid,
        pid,
    ))
}

fn owner_update_aad(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    op_id: i64,
    aad: &[u8],
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::UPDATE_AAD,
        update_aad_parcel(claimed, op_id, aad),
        uid,
        pid,
    ))
}

fn owner_update(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    op_id: i64,
    input: &[u8],
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::UPDATE,
        update_parcel(claimed, op_id, input),
        uid,
        pid,
    ))
}

fn owner_finish(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    op_id: i64,
    input: &[u8],
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::FINISH,
        finish_parcel(claimed, op_id, input),
        uid,
        pid,
    ))
}

fn owner_abort(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    op_id: i64,
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::ABORT,
        abort_parcel(claimed, op_id),
        uid,
        pid,
    ))
}

fn vault_secret(scratch: &Scratch, info: &Info) -> Vec<u8> {
    let path = scratch
        .vault
        .join(format!("{:016x}.key", info.handle_id as u64));
    read_vault_record(&path).0
}

fn assert_no_operation_temp_files(vault: &Path) {
    for name in vault_entry_names(vault) {
        assert!(
            !name.starts_with(".op-key-"),
            "operation key temp file was not removed: {name:?}"
        );
    }
}

fn verify_dgst_signature(
    scratch: &Scratch,
    label: &str,
    public_der: &[u8],
    digest_flag: &str,
    pss: bool,
    sig: &[u8],
    data: &[u8],
) {
    let tag = format!("verify-{label}-{}", SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed));
    let pub_path = scratch.root.join(format!("{tag}.pub.der"));
    let sig_path = scratch.root.join(format!("{tag}.sig"));
    let data_path = scratch.root.join(format!("{tag}.data"));
    fs::write(&pub_path, public_der).expect("write public der");
    fs::write(&sig_path, sig).expect("write signature");
    fs::write(&data_path, data).expect("write signed data");
    let mut args = vec![
        "dgst".to_string(),
        format!("-{digest_flag}"),
        "-verify".to_string(),
        pub_path.to_string_lossy().into_owned(),
        "-keyform".to_string(),
        "DER".to_string(),
        "-signature".to_string(),
        sig_path.to_string_lossy().into_owned(),
    ];
    if pss {
        args.extend([
            "-sigopt".to_string(),
            "rsa_padding_mode:pss".to_string(),
            "-sigopt".to_string(),
            "rsa_pss_saltlen:digest".to_string(),
        ]);
    }
    args.push(data_path.to_string_lossy().into_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_openssl(&refs, None);
    assert!(
        String::from_utf8_lossy(&output).contains("Verified OK"),
        "openssl verification did not report success"
    );
}

fn verify_raw_signature(
    scratch: &Scratch,
    label: &str,
    public_der: &[u8],
    sig: &[u8],
    data: &[u8],
) {
    let tag = format!("verify-raw-{label}-{}", SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed));
    let pub_path = scratch.root.join(format!("{tag}.pub.der"));
    let sig_path = scratch.root.join(format!("{tag}.sig"));
    let data_path = scratch.root.join(format!("{tag}.data"));
    fs::write(&pub_path, public_der).expect("write public der");
    fs::write(&sig_path, sig).expect("write signature");
    fs::write(&data_path, data).expect("write signed data");
    run_openssl(
        &[
            "pkeyutl",
            "-verify",
            "-pubin",
            "-keyform",
            "DER",
            "-inkey",
            pub_path.to_str().unwrap(),
            "-in",
            data_path.to_str().unwrap(),
            "-sigfile",
            sig_path.to_str().unwrap(),
        ],
        None,
    );
}

#[test]
fn aes_cipher_modes_and_hmac_operations_match_expected_bytes() {
    let scratch = Scratch::new("aesops");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    let (aes, gen_raw) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-ops",
        "AES",
        256,
        3,
        &["GCM", "CBC", "CTR"],
        &["NoPadding", "PKCS7Padding"],
        &[],
        &[],
        true,
        test_validity(),
    );
    let secret = vault_secret(&scratch, &aes);
    assert!(!contains_subslice(&gen_raw, &secret));

    // GCM rejects caller IVs when randomized encryption is required and
    // validates tag lengths.
    let refused_iv = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/GCM/NoPadding",
            &[0u8; 12],
            128,
        ),
        op_status::CALLER_NONCE_PROHIBITED,
    );
    refused_iv.assert_no_secret(&secret, "GCM caller IV refusal");
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            80,
        ),
        op_status::INVALID_NONCE,
    );

    // GCM streaming encryption with AAD, split UPDATE, then decryption.
    let plaintext = b"hello gcm streaming payload";
    let aad = b"keystore-header-aad";
    let begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    begin.assert_no_secret(&secret, "GCM begin");
    assert!(begin.op_id > 0);
    assert_eq!(begin.data.len(), 12, "owner generates a 12-byte GCM nonce");
    let gcm_iv = begin.data.clone();
    expect_op_status(
        owner_update_aad(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, begin.op_id, aad),
        op_status::OK,
    );
    expect_op_status(
        owner_update(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"hello gcm ",
        ),
        op_status::OK,
    );
    let encrypted = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"streaming payload",
        ),
        op_status::OK,
    );
    encrypted.assert_no_secret(&secret, "GCM finish");
    assert_eq!(encrypted.data.len(), plaintext.len() + 16);
    assert_ne!(&encrypted.data[..plaintext.len()], plaintext.as_slice());

    let dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/GCM/NoPadding",
            &gcm_iv,
            128,
        ),
        op_status::OK,
    );
    assert_eq!(dec_begin.data, gcm_iv);
    expect_op_status(
        owner_update_aad(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, dec_begin.op_id, aad),
        op_status::OK,
    );
    let decrypted = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            dec_begin.op_id,
            &encrypted.data,
        ),
        op_status::OK,
    );
    assert_eq!(decrypted.data, plaintext);

    // Tampered tag and AAD mismatch are AEAD_BAD_TAG.
    let mut tampered = encrypted.data.clone();
    *tampered.last_mut().expect("tag byte") ^= 0x01;
    let tamper_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/GCM/NoPadding",
            &gcm_iv,
            128,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_update_aad(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, tamper_begin.op_id, aad),
        op_status::OK,
    );
    let bad_tag = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            tamper_begin.op_id,
            &tampered,
        ),
        op_status::AEAD_BAD_TAG,
    );
    bad_tag.assert_no_secret(&secret, "GCM bad tag");
    let aad_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/GCM/NoPadding",
            &gcm_iv,
            128,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_update_aad(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aad_begin.op_id,
            b"other-aad",
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aad_begin.op_id,
            &encrypted.data,
        ),
        op_status::AEAD_BAD_TAG,
    );
    // GCM tag length 104 bits is carried in bits and used as 13 bytes.
    let short_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            104,
        ),
        op_status::OK,
    );
    let short_enc = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            short_begin.op_id,
            b"tag13",
        ),
        op_status::OK,
    );
    assert_eq!(short_enc.data.len(), 5 + 13);
    let short_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/GCM/NoPadding",
            &short_begin.data,
            104,
        ),
        op_status::OK,
    );
    let short_dec = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            short_dec_begin.op_id,
            &short_enc.data,
        ),
        op_status::OK,
    );
    assert_eq!(short_dec.data, b"tag13");

    // CBC with PKCS7 padding roundtrip and deterministic bad-padding refusal.
    let cbc_iv_refusal = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CBC/PKCS7Padding",
            &[7u8; 16],
            0,
        ),
        op_status::CALLER_NONCE_PROHIBITED,
    );
    cbc_iv_refusal.assert_no_secret(&secret, "CBC caller IV refusal");
    let cbc_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CBC/PKCS7Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    assert_eq!(cbc_begin.data.len(), 16);
    let cbc_iv = cbc_begin.data.clone();
    let cbc_plain = b"cbc-payload-17b!";
    let cbc_enc = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            cbc_begin.op_id,
            cbc_plain,
        ),
        op_status::OK,
    );
    assert_eq!(cbc_enc.data.len(), 32);
    let cbc_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/CBC/PKCS7Padding",
            &cbc_iv,
            0,
        ),
        op_status::OK,
    );
    let cbc_dec = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            cbc_dec_begin.op_id,
            &cbc_enc.data,
        ),
        op_status::OK,
    );
    assert_eq!(cbc_dec.data, cbc_plain);
    // Encrypt a zero block with NoPadding; decrypting it with PKCS7Padding
    // deterministically fails unpadding.
    let badpad_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CBC/NoPadding",
            &[],
            0,
        ),
        op_status::OK,
    );
    let zero_iv = badpad_begin.data.clone();
    let zero_ct = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            badpad_begin.op_id,
            &[0u8; 16],
        ),
        op_status::OK,
    );
    let badpad_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/CBC/PKCS7Padding",
            &zero_iv,
            0,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            badpad_dec_begin.op_id,
            &zero_ct.data,
        ),
        op_status::BAD_PADDING,
    );
    // CBC NoPadding rejects non-block-aligned input.
    let badlen_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CBC/NoPadding",
            &[],
            0,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            badlen_begin.op_id,
            &[1u8; 15],
        ),
        op_status::ILLEGAL_BLOCK_SIZE,
    );

    // CTR stream mode roundtrip with owner-generated IV.
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CTR/NoPadding",
            &[3u8; 16],
            0,
        ),
        op_status::CALLER_NONCE_PROHIBITED,
    );
    let ctr_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            1,
            "AES/CTR/NoPadding",
            &[],
            0,
        ),
        op_status::OK,
    );
    assert_eq!(ctr_begin.data.len(), 16);
    let ctr_plain = b"ctr-13-bytes!";
    let ctr_enc = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ctr_begin.op_id,
            ctr_plain,
        ),
        op_status::OK,
    );
    assert_eq!(ctr_enc.data.len(), ctr_plain.len());
    let ctr_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes.handle_id,
            aes.generation,
            2,
            "AES/CTR/NoPadding",
            &ctr_begin.data,
            0,
        ),
        op_status::OK,
    );
    let ctr_dec = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ctr_dec_begin.op_id,
            &ctr_enc.data,
        ),
        op_status::OK,
    );
    assert_eq!(ctr_dec.data, ctr_plain);

    // ECB requires non-randomized keys, rejects IVs, and supports PKCS7.
    let (ecb, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-ecb",
        "AES",
        256,
        3,
        &["ECB"],
        &["NoPadding", "PKCS7Padding"],
        &[],
        &[],
        false,
        test_validity(),
    );
    let ecb_secret = vault_secret(&scratch, &ecb);
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ecb.handle_id,
            ecb.generation,
            1,
            "AES/ECB/PKCS7Padding",
            &[1u8; 16],
            0,
        ),
        op_status::INVALID_NONCE,
    );
    let ecb_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ecb.handle_id,
            ecb.generation,
            1,
            "AES/ECB/PKCS7Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    assert!(ecb_begin.data.is_empty());
    let ecb_enc = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ecb_begin.op_id,
            b"ecb-payload",
        ),
        op_status::OK,
    );
    let ecb_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ecb.handle_id,
            ecb.generation,
            2,
            "AES/ECB/PKCS7Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    let ecb_dec = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ecb_dec_begin.op_id,
            &ecb_enc.data,
        ),
        op_status::OK,
    );
    assert_eq!(ecb_dec.data, b"ecb-payload");
    ecb_dec.assert_no_secret(&ecb_secret, "ECB decrypt");
    assert_no_operation_temp_files(&scratch.vault);

    // HMAC SHA-1/256/384/512 against RFC 4231 test case 1 vectors.
    let key = vec![0x0bu8; 20];
    for (alg, digest, expected_hex) in [
        (
            "HmacSHA1",
            "SHA-1",
            "b617318655057264e28bc0b6fb378c8ef146be00",
        ),
        (
            "HmacSHA256",
            "SHA-256",
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        ),
        (
            "HmacSHA384",
            "SHA-384",
            "afd03944d84895626b0825f4ab46907f15f9dadbe4101ec682aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6",
        ),
        (
            "HmacSHA512",
            "SHA-512",
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
        ),
    ] {
        let alias = format!("hmac-{alg}");
        let (mac_key, raw) = owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            import_parcel(
                OWNER_PKG,
                &alias,
                1,
                alg,
                160,
                4,
                &[],
                &[],
                &[],
                &[digest],
                true,
                test_validity(),
                &key,
                &[],
                &[],
            ),
        );
        assert!(!contains_subslice(&raw, &key));
        let begin = expect_op_status(
            owner_begin(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                mac_key.handle_id,
                mac_key.generation,
                3,
                alg,
                &[],
                0,
            ),
            op_status::OK,
        );
        begin.assert_no_secret(&key, alg);
        expect_op_status(
            owner_update(&mut session, binder, OWNER_UID, 2001, OWNER_PKG, begin.op_id, b"Hi "),
            op_status::OK,
        );
        let tag = expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                begin.op_id,
                b"There",
            ),
            op_status::OK,
        );
        tag.assert_no_secret(&key, alg);
        assert_eq!(tag.data, hex_bytes(expected_hex), "{alg} RFC 4231 vector");
    }
    // HMAC parameter refusal.
    let hmac256 = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "hmac-HmacSHA256",
    )
    .expect("hmac key");
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            hmac256.handle_id,
            hmac256.generation,
            3,
            "HmacSHA512",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_ALGORITHM,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            hmac256.handle_id,
            hmac256.generation,
            3,
            "HmacSHA256",
            &[1u8; 4],
            0,
        ),
        op_status::UNSUPPORTED,
    );
    assert_no_operation_temp_files(&scratch.vault);
}

#[test]
fn rsa_and_ec_signing_and_rsa_cipher_operations_match_reference() {
    let scratch = Scratch::new("rsaops");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    let (rsa, raw) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "rsa-ops",
        "RSA",
        2048,
        15,
        &["ECB"],
        &["PKCS1Padding", "OAEPPadding"],
        &["PKCS1", "PSS"],
        &["NONE", "SHA-1", "SHA-256", "SHA-384", "SHA-512"],
        true,
        test_validity(),
    );
    let rsa_secret = vault_secret(&scratch, &rsa);
    assert!(!contains_subslice(&raw, &rsa_secret));
    let rsa_key_path = scratch.root.join("rsa-ops.der");
    fs::write(&rsa_key_path, &rsa_secret).expect("write temporary RSA key");

    // RSA PKCS1 private-key encryption (Cipher.ENCRYPT_MODE with PrivateKey)
    // verifies with the public key, and public-key PKCS1 encryption decrypts
    // through the owner.
    let pkcs1_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            1,
            "RSA/ECB/PKCS1Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    pkcs1_begin.assert_no_secret(&rsa_secret, "RSA PKCS1 begin");
    let pkcs1_msg = b"rsa-pkcs1-payload";
    let pkcs1_priv_ct = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            pkcs1_begin.op_id,
            pkcs1_msg,
        ),
        op_status::OK,
    );
    assert_eq!(pkcs1_priv_ct.data.len(), 256);
    pkcs1_priv_ct.assert_no_secret(&rsa_secret, "RSA PKCS1 private encrypt");
    let pkcs1_recovered = run_openssl(
        &[
            "pkeyutl",
            "-verifyrecover",
            "-inkey",
            rsa_key_path.to_str().unwrap(),
            "-keyform",
            "DER",
            "-pkeyopt",
            "rsa_padding_mode:pkcs1",
        ],
        Some(&pkcs1_priv_ct.data),
    );
    assert_eq!(pkcs1_recovered, pkcs1_msg);
    let pkcs1_pub_ct = run_openssl(
        &[
            "pkeyutl",
            "-encrypt",
            "-inkey",
            rsa_key_path.to_str().unwrap(),
            "-keyform",
            "DER",
            "-pkeyopt",
            "rsa_padding_mode:pkcs1",
        ],
        Some(pkcs1_msg),
    );
    assert_eq!(pkcs1_pub_ct.len(), 256);
    let pkcs1_dec_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            2,
            "RSA/ECB/PKCS1Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    let pkcs1_pt = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            pkcs1_dec_begin.op_id,
            &pkcs1_pub_ct,
        ),
        op_status::OK,
    );
    assert_eq!(pkcs1_pt.data, pkcs1_msg);
    // Bad PKCS1 ciphertext is BAD_PADDING.
    let bad_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            2,
            "RSA/ECB/PKCS1Padding",
            &[],
            0,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            bad_begin.op_id,
            &[0u8; 256],
        ),
        op_status::BAD_PADDING,
    );

    // OAEP with SHA-1/SHA-256/SHA-512: public-key encrypt via OpenSSL, private-key
    // decrypt via owner; private-key OAEP encrypt is refused.
    for (transform, oaep_md, mgf1_md) in [
        ("RSA/ECB/OAEPPadding", "sha1", "sha1"),
        ("RSA/ECB/OAEPWithSHA-256AndMGF1Padding", "sha256", "sha256"),
        ("RSA/ECB/OAEPWithSHA-512AndMGF1Padding", "sha512", "sha512"),
    ] {
        let oaep_begin = expect_op_status(
            owner_begin(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                rsa.handle_id,
                rsa.generation,
                1,
                transform,
                &[],
                0,
            ),
            op_status::OK,
        );
        let msg = b"rsa-oaep-secret-message";
        expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                oaep_begin.op_id,
                msg,
            ),
            op_status::INCOMPATIBLE_PADDING,
        );
        let oaep_opt = format!("rsa_oaep_md:{oaep_md}");
        let mgf1_opt = format!("rsa_mgf1_md:{mgf1_md}");
        let ct = run_openssl(
            &[
                "pkeyutl",
                "-encrypt",
                "-inkey",
                rsa_key_path.to_str().unwrap(),
                "-keyform",
                "DER",
                "-pkeyopt",
                "rsa_padding_mode:oaep",
                "-pkeyopt",
                &oaep_opt,
                "-pkeyopt",
                &mgf1_opt,
            ],
            Some(msg),
        );
        assert_eq!(ct.len(), 256, "{transform} ciphertext length");
        let dec_begin = expect_op_status(
            owner_begin(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                rsa.handle_id,
                rsa.generation,
                2,
                transform,
                &[],
                0,
            ),
            op_status::OK,
        );
        let pt = expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                dec_begin.op_id,
                &ct,
            ),
            op_status::OK,
        );
        assert_eq!(pt.data, msg, "{transform} roundtrip");
        pt.assert_no_secret(&rsa_secret, transform);
    }

    // RSA signature variants verify against the public key.
    let rsa_data = b"rsa-signature-input-data";
    for (transform, digest_flag, pss, raw_mode) in [
        ("SHA1withRSA", "sha1", false, false),
        ("SHA256withRSA", "sha256", false, false),
        ("SHA384withRSA", "sha384", false, false),
        ("SHA512withRSA", "sha512", false, false),
        ("SHA256withRSA/PSS", "sha256", true, false),
        ("SHA512withRSA/PSS", "sha512", true, false),
        ("NONEwithRSA", "", false, true),
    ] {
        let begin = expect_op_status(
            owner_begin(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                rsa.handle_id,
                rsa.generation,
                4,
                transform,
                &[],
                0,
            ),
            op_status::OK,
        );
        let sig = expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                begin.op_id,
                rsa_data,
            ),
            op_status::OK,
        );
        sig.assert_no_secret(&rsa_secret, transform);
        assert_eq!(sig.data.len(), 256, "{transform} signature size");
        if raw_mode {
            verify_raw_signature(&scratch, "rsa", &rsa.public, &sig.data, rsa_data);
        } else {
            verify_dgst_signature(
                &scratch,
                "rsa",
                &rsa.public,
                digest_flag,
                pss,
                &sig.data,
                rsa_data,
            );
        }
    }
    assert_no_operation_temp_files(&scratch.vault);

    // EC signature variants verify against the public key.
    let (ec, ec_raw) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "ec-ops",
        "EC",
        256,
        12,
        &[],
        &[],
        &[],
        &["NONE", "SHA-1", "SHA-256", "SHA-384", "SHA-512"],
        true,
        test_validity(),
    );
    let ec_secret = vault_secret(&scratch, &ec);
    assert!(!contains_subslice(&ec_raw, &ec_secret));
    let ec_data = b"ec-signature-input-data";
    for (transform, digest_flag, raw_mode, input) in [
        ("NONEwithECDSA", "", true, &[0x5au8; 32][..]),
        ("SHA1withECDSA", "sha1", false, ec_data),
        ("SHA256withECDSA", "sha256", false, ec_data),
        ("SHA384withECDSA", "sha384", false, ec_data),
        ("SHA512withECDSA", "sha512", false, ec_data),
    ] {
        let begin = expect_op_status(
            owner_begin(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                ec.handle_id,
                ec.generation,
                4,
                transform,
                &[],
                0,
            ),
            op_status::OK,
        );
        let sig = expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                begin.op_id,
                input,
            ),
            op_status::OK,
        );
        sig.assert_no_secret(&ec_secret, transform);
        assert!(!sig.data.is_empty(), "{transform} returns a signature");
        if raw_mode {
            verify_raw_signature(&scratch, "ec", &ec.public, &sig.data, input);
        } else {
            verify_dgst_signature(
                &scratch,
                "ec",
                &ec.public,
                digest_flag,
                false,
                &sig.data,
                input,
            );
        }
    }
    assert_no_operation_temp_files(&scratch.vault);
}

#[test]
fn owner_operations_enforce_purposes_modes_paddings_digests_and_validity() {
    let scratch = Scratch::new("refusals");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    // AES encrypt-only key: decrypt refusal, block-mode refusal, padding
    // refusal, and caller-IV refusal.
    let (aes_enc, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-enc-only",
        "AES",
        256,
        1,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        test_validity(),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes_enc.handle_id,
            aes_enc.generation,
            2,
            "AES/GCM/NoPadding",
            &[2u8; 12],
            128,
        ),
        op_status::INCOMPATIBLE_PURPOSE,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes_enc.handle_id,
            aes_enc.generation,
            1,
            "AES/CBC/NoPadding",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_BLOCK_MODE,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes_enc.handle_id,
            aes_enc.generation,
            1,
            "AES/GCM/PKCS7Padding",
            &[],
            128,
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            aes_enc.handle_id,
            aes_enc.generation,
            1,
            "AES/GCM/NoPadding",
            &[2u8; 12],
            128,
        ),
        op_status::CALLER_NONCE_PROHIBITED,
    );

    // EC digest/padding/algorithm refusal.
    let (ec_sha256, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "ec-sha256",
        "EC",
        256,
        12,
        &[],
        &[],
        &[],
        &["SHA-256"],
        true,
        test_validity(),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ec_sha256.handle_id,
            ec_sha256.generation,
            4,
            "SHA512withECDSA",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_DIGEST,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ec_sha256.handle_id,
            ec_sha256.generation,
            4,
            "SHA256withECDSA/PSS",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            ec_sha256.handle_id,
            ec_sha256.generation,
            4,
            "SHA256withRSA",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_ALGORITHM,
    );

    // RSA padding/digest/mode refusal and sign-only purpose refusal.
    let (rsa_limited, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "rsa-limited",
        "RSA",
        2048,
        15,
        &["ECB"],
        &["OAEPPadding"],
        &["PKCS1"],
        &["SHA-256"],
        true,
        test_validity(),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_limited.handle_id,
            rsa_limited.generation,
            1,
            "RSA/ECB/OAEPWithSHA-1AndMGF1Padding",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_DIGEST,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_limited.handle_id,
            rsa_limited.generation,
            1,
            "RSA/ECB/PKCS1Padding",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_limited.handle_id,
            rsa_limited.generation,
            1,
            "RSA/CBC/OAEPWithSHA-256AndMGF1Padding",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_BLOCK_MODE,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_limited.handle_id,
            rsa_limited.generation,
            4,
            "SHA256withRSA/PSS",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_limited.handle_id,
            rsa_limited.generation,
            4,
            "SHA1withRSA",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_DIGEST,
    );
    let (rsa_sign_only, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "rsa-sign-only",
        "RSA",
        2048,
        12,
        &["ECB"],
        &["PKCS1Padding"],
        &["PKCS1"],
        &["SHA-256"],
        true,
        test_validity(),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa_sign_only.handle_id,
            rsa_sign_only.generation,
            1,
            "RSA/ECB/PKCS1Padding",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_PURPOSE,
    );

    // HMAC verify-only purpose refusal.
    let (hmac_verify, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "hmac-verify",
            1,
            "HmacSHA256",
            256,
            8,
            &[],
            &[],
            &[],
            &["SHA-256"],
            true,
            test_validity(),
            &[0x11u8; 32],
            &[],
            &[],
        ),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            hmac_verify.handle_id,
            hmac_verify.generation,
            3,
            "HmacSHA256",
            &[],
            0,
        ),
        op_status::INCOMPATIBLE_PURPOSE,
    );

    // Validity windows: not-yet-valid, expired origination, and expired
    // consumption end on decrypt.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let (future, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-future",
        "AES",
        256,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        (now_ms + 3_600_000, 0, 0),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            future.handle_id,
            future.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::KEY_NOT_YET_VALID,
    );
    let (expired, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-expired",
        "AES",
        256,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        (1, 1, 0),
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            expired.handle_id,
            expired.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::KEY_EXPIRED,
    );
    let (consume_expired, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-consume-expired",
        "AES",
        256,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        (1, 0, 1),
    );
    let encrypt_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            consume_expired.handle_id,
            consume_expired.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            encrypt_begin.op_id,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            consume_expired.handle_id,
            consume_expired.generation,
            2,
            "AES/GCM/NoPadding",
            &[9u8; 12],
            128,
        ),
        op_status::KEY_EXPIRED,
    );
    assert_no_operation_temp_files(&scratch.vault);
}

const HOUR_MS: i64 = 3_600_000;

fn host_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// A Session whose guest clock is `offset_ms` away from the Host clock, the
/// state `system.time` commits after `set_time`.
fn shifted_session(scratch: &Scratch, offset_ms: i64) -> (SessionModules, BinderId) {
    let mut session = attach_real(scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    session
        .host_mut()
        .ensure("android.app.IActivityTaskManager")
        .expect("activity task manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
        .expect("AtmsService")
        .note_process_started(0, OWNER_PKG, OWNER_UID as i32, 2001);
    session
        .host()
        .guest_clock_offset_ms()
        .store(offset_ms, std::sync::atomic::Ordering::Relaxed);
    (session, binder)
}

fn begin_mac(
    session: &mut SessionModules,
    binder: BinderId,
    pid: i32,
    alias: &str,
    validity: (i64, i64, i64),
) -> OpReply {
    let (key, _) = owner_import(
        session,
        binder,
        OWNER_UID,
        pid,
        import_parcel(
            OWNER_PKG,
            alias,
            1,
            "HmacSHA256",
            256,
            4,
            &[],
            &[],
            &[],
            &["SHA-256"],
            true,
            validity,
            &[0x11u8; 32],
            &[],
            &[],
        ),
    );
    owner_begin(
        session,
        binder,
        OWNER_UID,
        pid,
        OWNER_PKG,
        key.handle_id,
        key.generation,
        3,
        "HmacSHA256",
        &[],
        0,
    )
}

#[test]
fn key_validity_follows_a_guest_clock_set_forward() {
    let scratch = Scratch::new("clockfwd");
    let (mut session, binder) = shifted_session(&scratch, 24 * HOUR_MS);
    let guest_now = host_now_ms() + 24 * HOUR_MS;

    let valid = (guest_now - 1_000, guest_now + HOUR_MS, 0);
    let begun = expect_op_status(
        begin_mac(&mut session, binder, 2001, "fwd-valid", valid),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begun.op_id,
            b"data",
        ),
        op_status::OK,
    );
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "fwd-expired", (0, guest_now - HOUR_MS, 0)),
        op_status::KEY_EXPIRED,
    );
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "fwd-future", (guest_now + HOUR_MS, 0, 0)),
        op_status::KEY_NOT_YET_VALID,
    );

    // A key that expires while an operation is open is refused at its end.
    let ending = (0, guest_now + HOUR_MS, 0);
    let open = expect_op_status(
        begin_mac(&mut session, binder, 2001, "fwd-ending", ending),
        op_status::OK,
    );
    session
        .host()
        .guest_clock_offset_ms()
        .store(48 * HOUR_MS, std::sync::atomic::Ordering::Relaxed);
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            open.op_id,
            b"data",
        ),
        op_status::KEY_EXPIRED,
    );
}

#[test]
fn key_validity_follows_a_guest_clock_set_backward() {
    let scratch = Scratch::new("clockback");
    let (mut session, binder) = shifted_session(&scratch, -24 * HOUR_MS);
    let guest_now = host_now_ms() - 24 * HOUR_MS;

    let valid = (guest_now - 1_000, guest_now + HOUR_MS, 0);
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "back-valid", valid),
        op_status::OK,
    );
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "back-expired", (0, guest_now - HOUR_MS, 0)),
        op_status::KEY_EXPIRED,
    );
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "back-future", (guest_now + HOUR_MS, 0, 0)),
        op_status::KEY_NOT_YET_VALID,
    );
}

/// `set_time` does not reach a secondary process of the same package, nor a
/// process the activity manager has no record of: both keep the Host clock.
#[test]
fn key_validity_uses_the_host_clock_for_a_secondary_process() {
    let scratch = Scratch::new("clocksecondary");
    let (mut session, binder) = shifted_session(&scratch, 24 * HOUR_MS);
    session
        .host_mut()
        .ensure("android.app.IActivityTaskManager")
        .expect("activity task manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
        .expect("AtmsService")
        .note_process_started(1, OWNER_PKG, OWNER_UID as i32, 2002);
    let host_now = host_now_ms();
    let valid = (host_now - 1_000, host_now + HOUR_MS, 0);

    for (pid, name) in [(2002, "secondary"), (2003, "unrecorded")] {
        let begun = expect_op_status(
            begin_mac(&mut session, binder, pid, &format!("{name}-valid"), valid),
            op_status::OK,
        );
        expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                pid,
                OWNER_PKG,
                begun.op_id,
                b"data",
            ),
            op_status::OK,
        );
        expect_op_status(
            begin_mac(
                &mut session,
                binder,
                pid,
                &format!("{name}-expired"),
                (0, host_now - HOUR_MS, 0),
            ),
            op_status::KEY_EXPIRED,
        );
    }
    expect_op_status(
        begin_mac(&mut session, binder, 2001, "primary-expired", valid),
        op_status::KEY_EXPIRED,
    );
}

#[test]
fn operations_bind_owner_package_pid_and_generation_and_clean_up() {
    let scratch = Scratch::new("oplife");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );

    // Import keys for owner and other packages.
    let (owner_key, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "op-aes",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x33u8; 32],
            &[],
            &[],
        ),
    );
    let (other_key, _) = owner_import(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        import_parcel(
            OTHER_PKG,
            "op-aes",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x44u8; 32],
            &[],
            &[],
        ),
    );

    // Cross-package refusal on operation begin and on an active op handle.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::BEGIN,
            begin_parcel(
                OTHER_PKG,
                owner_key.handle_id,
                owner_key.generation,
                1,
                "AES/GCM/NoPadding",
                &[],
                128,
            ),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::BEGIN,
            begin_parcel(
                OWNER_PKG,
                owner_key.handle_id,
                owner_key.generation,
                1,
                "AES/GCM/NoPadding",
                &[],
                128,
            ),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    let begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            owner_key.handle_id,
            owner_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    // Another package and another pid cannot touch the operation.
    for (claimed, uid, pid) in [
        (OTHER_PKG, OTHER_UID, 2002),
        (OWNER_PKG, OWNER_UID, 2002),
    ] {
        expect_exception(
            transact(
                &mut session,
                binder,
                op::UPDATE,
                update_parcel(claimed, begin.op_id, b"x"),
                uid,
                pid,
            ),
            EX_SECURITY,
            MSG_FOREIGN,
        );
        expect_exception(
            transact(
                &mut session,
                binder,
                op::UPDATE_AAD,
                update_aad_parcel(claimed, begin.op_id, b"aad"),
                uid,
                pid,
            ),
            EX_SECURITY,
            MSG_FOREIGN,
        );
        expect_exception(
            transact(
                &mut session,
                binder,
                op::FINISH,
                finish_parcel(claimed, begin.op_id, b"x"),
                uid,
                pid,
            ),
            EX_SECURITY,
            MSG_FOREIGN,
        );
        expect_exception(
            transact(
                &mut session,
                binder,
                op::ABORT,
                abort_parcel(claimed, begin.op_id),
                uid,
                pid,
            ),
            EX_SECURITY,
            MSG_FOREIGN,
        );
    }
    // Original caller still updates and completes.
    expect_op_status(
        owner_update(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"bound-payload",
        ),
        op_status::OK,
    );
    let finished = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"",
        ),
        op_status::OK,
    );
    assert_eq!(finished.data.len(), b"bound-payload".len() + 16);

    // Other package's own key and operation work for other, and owner cannot
    // hijack other's operation handle.
    let other_begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OTHER_UID,
            2002,
            OTHER_PKG,
            other_key.handle_id,
            other_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::UPDATE,
            update_parcel(OWNER_PKG, other_begin.op_id, b"x"),
            OWNER_UID,
            2001,
        ),
        EX_SECURITY,
        MSG_FOREIGN,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::FINISH,
            finish_parcel(OTHER_PKG, other_begin.op_id, b"x"),
            OWNER_UID,
            2001,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OTHER_UID,
            2002,
            OTHER_PKG,
            other_begin.op_id,
        ),
        op_status::OK,
    );

    // ABORT discards the operation; repeated ABORT is idempotent; stale op id
    // is refused on UPDATE/FINISH.
    let abort_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            owner_key.handle_id,
            owner_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            abort_op.op_id,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            abort_op.op_id,
        ),
        op_status::OK,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::UPDATE,
            update_parcel(OWNER_PKG, abort_op.op_id, b"x"),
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
            op::FINISH,
            finish_parcel(OWNER_PKG, abort_op.op_id, b"x"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );

    // Client death removes its active operations without touching others.
    let dead_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            owner_key.handle_id,
            owner_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    let other_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OTHER_UID,
            2002,
            OTHER_PKG,
            other_key.handle_id,
            other_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    session.host_mut().objects_process_died(2001);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::UPDATE,
            update_parcel(OWNER_PKG, dead_op.op_id, b"x"),
            OWNER_UID,
            2003,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OTHER_UID,
            2002,
            OTHER_PKG,
            other_op.op_id,
        ),
        op_status::OK,
    );

    // Typed handles refuse the generic ROTATE transaction without changing
    // their generation or cancelling an active operation.
    let (stale_key, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "stale-op-key",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x55u8; 32],
            &[],
            &[],
        ),
    );
    let rotate_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            stale_key.handle_id,
            stale_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::ROTATE,
            rotate_parcel(
                Some(OWNER_PKG),
                stale_key.handle_id,
                stale_key.generation,
                &[0x66u8; 32],
                b"pub-rotated",
            ),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_ARGUMENT,
        MSG_INVALID,
    );
    expect_op_status(
        owner_abort(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rotate_op.op_id,
        ),
        op_status::OK,
    );
    // Generic ROTATE advances a generic handle's generation.
    let (generic_key, generic_generation) = create_key(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        5,
        b"generic-secret-old",
        b"generic-public-old",
    );
    let (mut rotate_reply, raw) = expect_ok(transact(
        &mut session,
        binder,
        op::ROTATE,
        rotate_parcel(
            Some(OWNER_PKG),
            generic_key,
            generic_generation,
            b"generic-secret-new",
            b"generic-public-new",
        ),
        OWNER_UID,
        2001,
    ));
    let rotated_generation = rotate_reply.read_int32().expect("rotation generation");
    assert_eq!(rotated_generation, generic_generation + 1);
    assert!(!contains_subslice(&raw, &[0x66u8; 32]));
    // Old generation cannot begin a new operation or rotate again.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::ROTATE,
            rotate_parcel(
                Some(OWNER_PKG),
                generic_key,
                generic_generation,
                b"generic-secret-3",
                b"generic-public-3",
            ),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    let delete_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            stale_key.handle_id,
            stale_key.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    assert!(owner_delete_alias(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "stale-op-key"
    ));
    expect_exception(
        transact(
            &mut session,
            binder,
            op::FINISH,
            finish_parcel(OWNER_PKG, delete_op.op_id, b"x"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    // Alias overwrite also invalidates an active operation.
    let (overwrite_target, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "overwrite-op-key",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x77u8; 32],
            &[],
            &[],
        ),
    );
    let overwrite_op = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            overwrite_target.handle_id,
            overwrite_target.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    let (replacement, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "overwrite-op-key",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x88u8; 32],
            &[],
            &[],
        ),
    );
    assert_eq!(replacement.handle_id, overwrite_target.handle_id);
    assert_eq!(replacement.generation, overwrite_target.generation + 1);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::UPDATE,
            update_parcel(OWNER_PKG, overwrite_op.op_id, b"x"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    assert_no_operation_temp_files(&scratch.vault);
}


// ============================ K3 isolation and retention ================

fn k3_aes_parcel(alias: &str, secret: &[u8]) -> Parcel {
    import_parcel(
        OWNER_PKG,
        alias,
        1,
        "AES",
        256,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        test_validity(),
        secret,
        &[],
        &[],
    )
}

fn k3_gcm_roundtrip(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    info: &Info,
    plaintext: &[u8],
) -> Vec<u8> {
    let enc_begin = expect_op_status(
        owner_begin(
            session,
            binder,
            uid,
            pid,
            OWNER_PKG,
            info.handle_id,
            info.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        op_status::OK,
    );
    let iv = enc_begin.data.clone();
    let encrypted = expect_op_status(
        owner_finish(
            session,
            binder,
            uid,
            pid,
            OWNER_PKG,
            enc_begin.op_id,
            plaintext,
        ),
        op_status::OK,
    );
    let dec_begin = expect_op_status(
        owner_begin(
            session,
            binder,
            uid,
            pid,
            OWNER_PKG,
            info.handle_id,
            info.generation,
            2,
            "AES/GCM/NoPadding",
            &iv,
            128,
        ),
        op_status::OK,
    );
    let decrypted = expect_op_status(
        owner_finish(
            session,
            binder,
            uid,
            pid,
            OWNER_PKG,
            dec_begin.op_id,
            &encrypted.data,
        ),
        op_status::OK,
    );
    assert_eq!(encrypted.data.len(), plaintext.len() + 16);
    decrypted.data
}

/// Child process body for the cross-process concurrent-writer test. It is a
/// no-op under ordinary discovery; the parent sets the vault/id env vars.
#[test]
fn k3_child_writer_process() {
    let Ok(vault) = std::env::var("RAYDO_K3_CHILD_VAULT") else {
        return;
    };
    let id = std::env::var("RAYDO_K3_CHILD_ID").expect("child id");
    let mut session = attach_real_at(Path::new(&vault));
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    for iter in 0..8u8 {
        let shared = [0x40u8 + iter; 32];
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            5001,
            k3_aes_parcel("k3_shared", &shared),
        );
        let alias = format!("k3_worker_{id}_{iter}");
        let secret = [0x80u8.wrapping_add(iter); 32];
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            5001,
            k3_aes_parcel(&alias, &secret),
        );
    }
}

/// Child process body for the SIGKILL recovery test: repeatedly replaces one
/// alias with atomic writes until the parent kills the process.
#[test]
fn k3_sigkill_writer_process() {
    let Ok(vault) = std::env::var("RAYDO_K3_SIGKILL_VAULT") else {
        return;
    };
    let mut session = attach_real_at(Path::new(&vault));
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    for iter in 0..100_000u32 {
        let mut secret = [0u8; 32];
        secret[..4].copy_from_slice(&iter.to_le_bytes());
        secret[31] = (iter & 0xff) as u8;
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            5002,
            k3_aes_parcel("k3_sigkill", &secret),
        );
    }
}

#[test]
fn concurrent_writers_serialize_same_owner_updates_across_processes() {
    let scratch = Scratch::new("k3-concurrent");
    let exe = std::env::current_exe().expect("test executable");
    let spawn_child = |id: &str| {
        Command::new(&exe)
            .args(["--exact", "k3_child_writer_process", "--nocapture"])
            .env("RAYDO_K3_CHILD_VAULT", &scratch.vault)
            .env("RAYDO_K3_CHILD_ID", id)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child writer")
    };
    let mut left = spawn_child("a");
    let mut right = spawn_child("b");
    let left_status = left.wait().expect("wait left writer");
    let right_status = right.wait().expect("wait right writer");
    assert!(
        left_status.success() && right_status.success(),
        "child writers failed: left={left_status:?} right={right_status:?}"
    );

    // One persisted record per alias and no half-written or temporary files.
    assert_eq!(key_files(&scratch.vault).len(), 17);
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
    for name in key_files(&scratch.vault) {
        read_vault_record(&scratch.vault.join(&name));
    }
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let aliases = owner_list(&mut session, binder, OWNER_UID, 6001, OWNER_PKG);
    assert!(aliases.contains(&"k3_shared".to_string()));
    assert_eq!(aliases.len(), 17, "aliases={aliases:?}");
    let shared = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        6001,
        OWNER_PKG,
        "k3_shared",
    )
    .expect("shared alias after concurrent writers");
    assert!(shared.generation > 1, "shared alias was updated repeatedly");
    assert_eq!(
        k3_gcm_roundtrip(&mut session, binder, OWNER_UID, 6001, &shared, b"concurrent"),
        b"concurrent"
    );
}

#[test]
fn same_package_secondary_process_and_restart_preserve_owner_aliases() {
    let scratch = Scratch::new("k3-restart");
    let secret = [0x33u8; 32];
    {
        let mut first = attach_real(&scratch);
        let binder = keystore_binder(&mut first);
        set_packages(&mut first, &[(OWNER_UID, OWNER_PKG)]);
        owner_import(
            &mut first,
            binder,
            OWNER_UID,
            2001,
            k3_aes_parcel("k3_restart", &secret),
        );
        // Same-package secondary process while the first owner still lives.
        let secondary = owner_lookup(
            &mut first,
            binder,
            OWNER_UID,
            2002,
            OWNER_PKG,
            "k3_restart",
        )
        .expect("secondary process reads same-package alias");
        assert_eq!(
            k3_gcm_roundtrip(&mut first, binder, OWNER_UID, 2002, &secondary, b"secondary"),
            b"secondary"
        );
    }
    // Fresh Session Controller (owner restart) over the same Session vault.
    let mut restarted = attach_real(&scratch);
    let binder = keystore_binder(&mut restarted);
    set_packages(&mut restarted, &[(OWNER_UID, OWNER_PKG)]);
    let info = owner_lookup(
        &mut restarted,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "k3_restart",
    )
    .expect("alias survives owner restart");
    assert_eq!(vault_secret(&scratch, &info), secret);
    assert_eq!(
        k3_gcm_roundtrip(&mut restarted, binder, OWNER_UID, 3001, &info, b"restart"),
        b"restart"
    );
    assert!(owner_delete_alias(
        &mut restarted,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "k3_restart"
    ));
    assert!(key_files(&scratch.vault).is_empty());
    assert_no_temp_files(&scratch.vault);
}

#[test]
fn foreign_uid_is_denied_all_owner_alias_operations() {
    let scratch = Scratch::new("k3-other-uid");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OTHER_UID, OTHER_PKG)],
    );
    let secret = [0x55u8; 32];
    let (owner, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        k3_aes_parcel("k3_foreign", &secret),
    );
    let before = fs::read(scratch.vault.join(format!("{:016x}.key", owner.handle_id as u64)))
        .expect("owner record bytes");

    // Foreign UID cannot even claim the owner package, and cannot read,
    // overwrite, delete or operate the owner handle through its own package.
    expect_exception(
        transact(
            &mut session,
            binder,
            op::LOOKUP_ALIAS,
            alias_parcel(OWNER_PKG, "k3_foreign"),
            OTHER_UID,
            2002,
        ),
        EX_SECURITY,
        MSG_SECURITY,
    );
    assert!(owner_lookup(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "k3_foreign"
    )
    .is_none());
    assert!(!owner_contains(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "k3_foreign"
    ));
    assert!(!owner_delete_alias(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        OTHER_PKG,
        "k3_foreign"
    ));
    for (code, parcel, message) in [
        (
            op::GET_INFO,
            info_parcel(OWNER_PKG, owner.handle_id, owner.generation),
            MSG_SECURITY,
        ),
        (
            op::GET_INFO,
            info_parcel(OTHER_PKG, owner.handle_id, owner.generation),
            MSG_FOREIGN,
        ),
        (
            op::PROBE,
            probe_parcel(Some(OWNER_PKG), owner.handle_id, owner.generation),
            MSG_SECURITY,
        ),
        (
            op::ROTATE,
            rotate_parcel(Some(OWNER_PKG), owner.handle_id, owner.generation, &[1u8; 32], &[]),
            MSG_SECURITY,
        ),
        (
            op::DELETE,
            delete_parcel(Some(OWNER_PKG), owner.handle_id, owner.generation),
            MSG_SECURITY,
        ),
    ] {
        expect_exception(
            transact(&mut session, binder, code, parcel, OTHER_UID, 2002),
            EX_SECURITY,
            message,
        );
    }
    match transact(
        &mut session,
        binder,
        op::BEGIN,
        begin_parcel(
            OWNER_PKG,
            owner.handle_id,
            owner.generation,
            1,
            "AES/GCM/NoPadding",
            &[],
            128,
        ),
        OTHER_UID,
        2002,
    ) {
        Outcome::Exception { code, message, .. } => {
            assert_eq!(code, EX_SECURITY);
            assert_eq!(message, MSG_SECURITY);
        }
        Outcome::Ok { .. } => panic!("foreign UID operation unexpectedly succeeded"),
    }

    // Foreign package may create its own namespace alias, but the owner's
    // record, alias, handle and bytes remain unchanged and usable.
    let other_secret = [0x66u8; 32];
    let (foreign, _) = owner_import(
        &mut session,
        binder,
        OTHER_UID,
        2002,
        import_parcel(
            OTHER_PKG,
            "k3_foreign",
            1,
            "AES",
            256,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &other_secret,
            &[],
            &[],
        ),
    );
    assert_ne!(foreign.handle_id, owner.handle_id);
    assert_eq!(key_files(&scratch.vault).len(), 2);
    let after = fs::read(scratch.vault.join(format!("{:016x}.key", owner.handle_id as u64)))
        .expect("owner record bytes after foreign attempts");
    assert_eq!(after, before);
    let owner_now = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2003,
        OWNER_PKG,
        "k3_foreign",
    )
    .expect("owner alias intact");
    assert_eq!(owner_now.handle_id, owner.handle_id);
    assert_eq!(owner_now.generation, owner.generation);
    assert_eq!(
        k3_gcm_roundtrip(&mut session, binder, OWNER_UID, 2003, &owner_now, b"owner"),
        b"owner"
    );
}

#[test]
fn crash_and_sigkill_recovery_clean_orphans_and_keep_complete_entries() {
    let scratch = Scratch::new("k3-crash");
    let secret = [0x77u8; 32];
    let (owner, _) = {
        let mut session = attach_real(&scratch);
        let binder = keystore_binder(&mut session);
        set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            k3_aes_parcel("k3_keep", &secret),
        )
    };
    let owner_path = scratch
        .vault
        .join(format!("{:016x}.key", owner.handle_id as u64));
    let before = fs::read(&owner_path).expect("owner record");
    // Crash during write: orphaned atomic temp and operation-key temp from a
    // dead PID, never a visible partial alias.
    fs::write(scratch.vault.join(".tmp.4194303.1"), b"partial-ghost-record")
        .expect("plant partial temp");
    fs::write(
        scratch.vault.join(".op-key-4194303-1.tmp"),
        b"partial-op-key",
    )
    .expect("plant partial op-key temp");
    // A live PID with a mismatched process start time represents PID reuse;
    // the new temp names must still be cleaned as orphans.
    fs::write(
        scratch.vault.join(".tmp.1.999999999999999.1"),
        b"pid-reuse-ghost-record",
    )
    .expect("plant reused-pid atomic temp");
    fs::write(
        scratch.vault.join(".op-key-1.999999999999999.1.tmp"),
        b"pid-reuse-op-key",
    )
    .expect("plant reused-pid op-key temp");
    // Even the current PID must be treated as reused when its recorded start
    // time differs from the live process start time.
    let current_pid = std::process::id();
    fs::write(
        scratch
            .vault
            .join(format!(".tmp.{current_pid}.999999999999999.1")),
        b"current-pid-reuse-ghost-record",
    )
    .expect("plant current-pid reused atomic temp");
    fs::write(
        scratch
            .vault
            .join(format!(".op-key.{current_pid}.999999999999999.1.tmp")),
        b"current-pid-reuse-op-key",
    )
    .expect("plant current-pid reused op-key temp");

    let mut recovered = attach_real(&scratch);
    let binder = keystore_binder(&mut recovered);
    set_packages(&mut recovered, &[(OWNER_UID, OWNER_PKG)]);
    assert!(owner_contains(
        &mut recovered,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "k3_keep"
    ));
    assert!(!owner_contains(
        &mut recovered,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "ghost"
    ));
    assert_eq!(fs::read(&owner_path).expect("owner record after reload"), before);
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
    // A later write succeeds cleanly and leaves the previous alias intact.
    let after_secret = [0x78u8; 32];
    owner_import(
        &mut recovered,
        binder,
        OWNER_UID,
        3001,
        k3_aes_parcel("k3_after", &after_secret),
    );
    assert_eq!(key_files(&scratch.vault).len(), 2);
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
    let kept = owner_lookup(
        &mut recovered,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "k3_keep",
    )
    .expect("previous alias intact");
    assert_eq!(vault_secret(&scratch, &kept), secret);
    assert_eq!(
        k3_gcm_roundtrip(&mut recovered, binder, OWNER_UID, 3001, &kept, b"keep"),
        b"keep"
    );

    // SIGKILL a child writer mid-loop on a disposable owned fixture. Every
    // surviving record must be complete and the orphan temp list cleaned.
    let exe = std::env::current_exe().expect("test executable");
    let mut child = Command::new(&exe)
        .args(["--exact", "k3_sigkill_writer_process", "--nocapture"])
        .env("RAYDO_K3_SIGKILL_VAULT", &scratch.vault)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn SIGKILL writer");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_key = false;
    while Instant::now() < deadline {
        if key_files(&scratch.vault).iter().any(|name| {
            fs::read(scratch.vault.join(name))
                .map(|bytes| bytes.windows(10).any(|w| w == b"k3_sigkill"))
                .unwrap_or(false)
        }) {
            saw_key = true;
            break;
        }
        if let Some(status) = child.try_wait().expect("poll child") {
            panic!("SIGKILL writer exited before kill: {status:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_key, "SIGKILL writer never produced a key before deadline");
    // Wait briefly for at least one child write, then SIGKILL.
    thread::sleep(Duration::from_millis(10));
    child.kill().expect("SIGKILL writer");
    let status = child.wait().expect("wait SIGKILL writer");
    assert!(!status.success(), "killed child must not exit success");
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(9), "child must die from SIGKILL");

    for name in key_files(&scratch.vault) {
        read_vault_record(&scratch.vault.join(&name));
    }
    let mut after_kill = attach_real(&scratch);
    let binder = keystore_binder(&mut after_kill);
    set_packages(&mut after_kill, &[(OWNER_UID, OWNER_PKG)]);
    let sigkill = owner_lookup(
        &mut after_kill,
        binder,
        OWNER_UID,
        4001,
        OWNER_PKG,
        "k3_sigkill",
    )
    .expect("SIGKILL left a complete key entry");
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
    for name in key_files(&scratch.vault) {
        read_vault_record(&scratch.vault.join(&name));
    }
    assert_eq!(
        k3_gcm_roundtrip(&mut after_kill, binder, OWNER_UID, 4001, &sigkill, b"sigkill"),
        b"sigkill"
    );
}

#[test]
fn fresh_session_reset_and_destroy_leave_no_vault_residuals() {
    let scratch = Scratch::new("k3-fresh");
    let secret = [0x91u8; 32];
    let (owner, _) = {
        let mut session = attach_real(&scratch);
        let binder = keystore_binder(&mut session);
        set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            k3_aes_parcel("k3_owned", &secret),
        )
    };
    assert_eq!(mode(&scratch.vault), 0o700);
    let key_name = format!("{:016x}.key", owner.handle_id as u64);
    assert_eq!(mode(&scratch.vault.join(&key_name)), 0o600);
    assert_eq!(key_files(&scratch.vault).len(), 1);
    assert_eq!(vault_entry_names(&scratch.vault), BTreeSet::from([key_name.clone()]));

    // A fresh Session has a different vault and sees no aliases or handles.
    let fresh = Scratch::new("k3-fresh-other");
    let mut other = attach_real(&fresh);
    let binder = keystore_binder(&mut other);
    set_packages(&mut other, &[(OWNER_UID, OWNER_PKG)]);
    assert!(!owner_contains(
        &mut other,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "k3_owned"
    ));
    assert!(owner_lookup(
        &mut other,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "k3_owned"
    )
    .is_none());
    assert!(!fresh.vault.join(&key_name).exists());

    // `scope: app` reset / Session destroy clears the SessionData vault. The
    // owner must not recreate storage or resurrect aliases on the next access.
    fs::remove_dir_all(&scratch.vault).expect("clear vault as SessionData reset does");
    assert!(!scratch.vault.exists());
    let mut cleared = attach_real(&scratch);
    let binder = keystore_binder(&mut cleared);
    set_packages(&mut cleared, &[(OWNER_UID, OWNER_PKG)]);
    assert!(!owner_contains(
        &mut cleared,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "k3_owned"
    ));
    assert!(owner_lookup(
        &mut cleared,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "k3_owned"
    )
    .is_none());
    assert!(!scratch.vault.exists(), "read-only access must not recreate vault");
    assert_eq!(
        fs::read_dir(&scratch.root)
            .expect("scratch root")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>(),
        vec![std::ffi::OsString::from("app-data")]
    );
    // A new key after reset recreates only the private vault, with no old
    // residual record.
    let new_secret = [0x92u8; 32];
    owner_import(
        &mut cleared,
        binder,
        OWNER_UID,
        2001,
        k3_aes_parcel("k3_owned", &new_secret),
    );
    assert_eq!(mode(&scratch.vault), 0o700);
    assert_eq!(key_files(&scratch.vault).len(), 1);
    assert_ne!(vault_secret(&scratch, &owner_lookup(&mut cleared, binder, OWNER_UID, 2001, OWNER_PKG, "k3_owned").unwrap()), secret);
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
}

#[allow(clippy::too_many_arguments)]
fn owner_begin_oaep(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
    handle_id: i64,
    generation: i32,
    kind: i32,
    transform: &str,
    oaep_digest: Option<&str>,
    oaep_mgf_digest: Option<&str>,
    oaep_label: &[u8],
) -> OpReply {
    read_op_reply(transact(
        session,
        binder,
        op::BEGIN,
        begin_parcel_with_oaep(
            claimed,
            handle_id,
            generation,
            kind,
            transform,
            &[],
            0,
            oaep_digest,
            oaep_mgf_digest,
            oaep_label,
        ),
        uid,
        pid,
    ))
}

fn owner_ping(
    session: &mut SessionModules,
    binder: BinderId,
    uid: u32,
    pid: i32,
    claimed: &str,
) -> Outcome {
    transact(session, binder, op::PING, pkg_parcel(claimed), uid, pid)
}

#[test]
fn shared_uid_package_claims_are_refused_before_activation_and_leave_no_vault() {
    let scratch = Scratch::new("shared-uid");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(
        &mut session,
        &[(OWNER_UID, OWNER_PKG), (OWNER_UID, OTHER_PKG)],
    );
    for claimed in [OWNER_PKG, OTHER_PKG] {
        expect_exception(
            owner_ping(&mut session, binder, OWNER_UID, 2001, claimed),
            EX_SECURITY,
            MSG_SECURITY,
        );
        expect_exception(
            transact(
                &mut session,
                binder,
                op::CREATE,
                create_parcel(Some(claimed), 1, b"secret", b"public"),
                OWNER_UID,
                2001,
            ),
            EX_SECURITY,
            MSG_SECURITY,
        );
        expect_exception(
            transact(
                &mut session,
                binder,
                op::LIST_ALIASES,
                pkg_parcel(claimed),
                OWNER_UID,
                2001,
            ),
            EX_SECURITY,
            MSG_SECURITY,
        );
    }
    assert!(!scratch.vault.exists(), "refused ambiguity creates no vault");
}

#[test]
fn active_operations_survive_unrelated_writes_and_missing_deletes() {
    let scratch = Scratch::new("ops-retain");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    let hmac_key = [0x0bu8; 20];
    let (mac_key, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "op-a",
            1,
            "HmacSHA256",
            160,
            4,
            &[],
            &[],
            &[],
            &["SHA-256"],
            true,
            test_validity(),
            &hmac_key,
            &[],
            &[],
        ),
    );
    let begin = expect_op_status(
        owner_begin(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            mac_key.handle_id,
            mac_key.generation,
            3,
            "HmacSHA256",
            &[],
            0,
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_update(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"Hi ",
        ),
        op_status::OK,
    );

    // Generate B while A has an active MAC; then delete a missing alias and
    // another unrelated alias. None of these writes may cancel A.
    let _ = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "op-b",
        "AES",
        256,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        test_validity(),
    );
    assert!(!owner_delete_alias(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "missing-alias"
    ));
    assert!(owner_delete_alias(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "op-b"
    ));

    let tag = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            begin.op_id,
            b"There",
        ),
        op_status::OK,
    );
    assert_eq!(
        tag.data,
        hex_bytes("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
    );
    assert_no_operation_temp_files(&scratch.vault);
}

#[test]
fn explicit_oaep_parameters_are_forwarded_and_validated() {
    let scratch = Scratch::new("oaep-params");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let (rsa, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_ASYMMETRIC,
        "oaep-explicit",
        "RSA",
        2048,
        3,
        &["ECB"],
        &["OAEPPadding"],
        &[],
        &["SHA-1", "SHA-256", "SHA-384"],
        true,
        test_validity(),
    );
    let secret = vault_secret(&scratch, &rsa);
    let key_path = scratch.root.join("oaep-explicit.der");
    fs::write(&key_path, &secret).expect("write temporary test key");

    let msg = b"explicit-oaep-sha256-mgf1sha1";
    // Private-key OAEP encryption is refused by the owner.
    let enc_begin = expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            1,
            "RSA/ECB/OAEPPadding",
            Some("SHA-256"),
            Some("SHA-1"),
            &[],
        ),
        op_status::OK,
    );
    expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            enc_begin.op_id,
            msg,
        ),
        op_status::INCOMPATIBLE_PADDING,
    );

    let ct_bytes = run_openssl(
        &[
            "pkeyutl",
            "-encrypt",
            "-inkey",
            key_path.to_str().unwrap(),
            "-keyform",
            "DER",
            "-pkeyopt",
            "rsa_padding_mode:oaep",
            "-pkeyopt",
            "rsa_oaep_md:sha256",
            "-pkeyopt",
            "rsa_mgf1_md:sha1",
        ],
        Some(msg),
    );
    let dec_begin = expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            2,
            "RSA/ECB/OAEPPadding",
            Some("SHA-256"),
            Some("SHA-1"),
            &[],
        ),
        op_status::OK,
    );
    let plaintext = expect_op_status(
        owner_finish(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            dec_begin.op_id,
            &ct_bytes,
        ),
        op_status::OK,
    );
    assert_eq!(plaintext.data, msg, "owner honored explicit OAEP digest and MGF1");

    // Mismatched explicit MGF1 must fail decryption rather than silently
    // falling back to the transformation digest.
    let wrong_mgf = owner_begin_oaep(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        rsa.handle_id,
        rsa.generation,
        2,
        "RSA/ECB/OAEPPadding",
        Some("SHA-256"),
        Some("SHA-384"),
        &[],
    );
    if wrong_mgf.status == op_status::OK {
        expect_op_status(
            owner_finish(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                wrong_mgf.op_id,
                &ct_bytes,
            ),
            op_status::BAD_PADDING,
        );
    }

    // Unsupported label, digest, and OAEP parameters on non-OAEP padding fail
    // at initialization.
    expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            1,
            "RSA/ECB/OAEPPadding",
            Some("SHA-256"),
            Some("SHA-256"),
            b"label",
        ),
        op_status::UNSUPPORTED,
    );
    expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            1,
            "RSA/ECB/OAEPPadding",
            Some("MD5"),
            Some("SHA-1"),
            &[],
        ),
        op_status::INCOMPATIBLE_DIGEST,
    );
    expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            rsa.handle_id,
            rsa.generation,
            1,
            "RSA/ECB/PKCS1Padding",
            Some("SHA-256"),
            Some("SHA-1"),
            &[],
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    assert_no_operation_temp_files(&scratch.vault);

    // AES and HMAC operations must reject non-empty OAEP parameters before
    // any algorithm handler runs.
    let (aes, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "aes-oaep-params",
        "AES",
        128,
        3,
        &["GCM"],
        &["NoPadding"],
        &[],
        &[],
        true,
        test_validity(),
    );
    for (transform, digest, mgf_digest, label) in [
        ("AES/GCM/NoPadding", Some("SHA-256"), None, &[][..]),
        ("AES/GCM/NoPadding", None, Some("SHA-1"), &[][..]),
        ("AES/GCM/NoPadding", None, None, b"label".as_slice()),
    ] {
        expect_op_status(
            owner_begin_oaep(
                &mut session,
                binder,
                OWNER_UID,
                2001,
                OWNER_PKG,
                aes.handle_id,
                aes.generation,
                1,
                transform,
                digest,
                mgf_digest,
                label,
            ),
            op_status::INCOMPATIBLE_PADDING,
        );
    }
    let (mac, _) = owner_generate(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        op::GENERATE_SYMMETRIC,
        "hmac-oaep-params",
        "HmacSHA256",
        256,
        4,
        &[],
        &[],
        &[],
        &["SHA-256"],
        true,
        test_validity(),
    );
    expect_op_status(
        owner_begin_oaep(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            mac.handle_id,
            mac.generation,
            3,
            "HmacSHA256",
            Some("SHA-256"),
            None,
            &[],
        ),
        op_status::INCOMPATIBLE_PADDING,
    );
    assert_no_operation_temp_files(&scratch.vault);
}

#[test]
fn typed_rotation_and_mismatched_private_imports_are_refused_without_mutation() {
    let scratch = Scratch::new("typed-import");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);

    let key_a = run_openssl(
        &[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-outform",
            "DER",
        ],
        None,
    );
    let pub_a = run_openssl(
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
        Some(key_a.as_slice()),
    );
    let cert_a = run_openssl(
        &[
            "req",
            "-new",
            "-x509",
            "-key",
            "/dev/stdin",
            "-subj",
            "/CN=typed-a",
            "-set_serial",
            "0x501",
            "-not_before",
            "20231114221320Z",
            "-not_after",
            "20270115080000Z",
            "-sha256",
            "-outform",
            "DER",
        ],
        Some(key_a.as_slice()),
    );
    let key_b = run_openssl(
        &[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-outform",
            "DER",
        ],
        None,
    );
    let pub_b = run_openssl(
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
        Some(key_b.as_slice()),
    );
    let cert_b = run_openssl(
        &[
            "req",
            "-new",
            "-x509",
            "-key",
            "/dev/stdin",
            "-subj",
            "/CN=typed-b",
            "-set_serial",
            "0x502",
            "-not_before",
            "20231114221320Z",
            "-not_after",
            "20270115080000Z",
            "-sha256",
            "-outform",
            "DER",
        ],
        Some(key_b.as_slice()),
    );

    let (private, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "typed-private",
            2,
            "RSA",
            2048,
            12,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            true,
            test_validity(),
            &key_a,
            &pub_a,
            &[&cert_a],
        ),
    );
    let original_path = scratch
        .vault
        .join(format!("{:016x}.key", private.handle_id as u64));
    let original_bytes = fs::read(&original_path).expect("original record");
    let cases: [(
        &str,
        &str,
        i32,
        &[&str],
        &[&str],
        &[&str],
        &[&str],
        &[u8],
        &[u8],
        &[u8],
    ); 5] = [
        (
            "mismatched cert",
            "RSA",
            2048,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            key_a.as_slice(),
            pub_a.as_slice(),
            cert_b.as_slice(),
        ),
        (
            "mismatched public",
            "RSA",
            2048,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            key_a.as_slice(),
            pub_b.as_slice(),
            cert_a.as_slice(),
        ),
        (
            "malformed private",
            "RSA",
            2048,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            b"not-a-private-key".as_slice(),
            pub_a.as_slice(),
            cert_a.as_slice(),
        ),
        (
            "wrong declared size",
            "RSA",
            4096,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            key_a.as_slice(),
            pub_a.as_slice(),
            cert_a.as_slice(),
        ),
        (
            "wrong declared algorithm",
            "EC",
            256,
            &[],
            &[],
            &[],
            &["SHA-256"],
            key_a.as_slice(),
            pub_a.as_slice(),
            cert_a.as_slice(),
        ),
    ];
    for (
        label,
        alg,
        size,
        block_modes,
        enc_paddings,
        sig_paddings,
        digests,
        secret,
        public,
        cert,
    ) in cases
    {
        expect_exception(
            transact(
                &mut session,
                binder,
                op::IMPORT_ENTRY,
                import_parcel(
                    OWNER_PKG,
                    "typed-private",
                    2,
                    alg,
                    size,
                    12,
                    block_modes,
                    enc_paddings,
                    sig_paddings,
                    digests,
                    true,
                    test_validity(),
                    secret,
                    public,
                    &[cert],
                ),
                OWNER_UID,
                2001,
            ),
            EX_ILLEGAL_ARGUMENT,
            MSG_INVALID,
        );
        let current = owner_info(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            OWNER_PKG,
            private.handle_id,
            private.generation,
        );
        assert_eq!(current.generation, private.generation, "{label}: generation unchanged");
        assert_eq!(current.public, pub_a, "{label}: public unchanged");
        assert_eq!(fs::read(&original_path).expect("record"), original_bytes, "{label}: disk unchanged");
    }

    // Typed handles refuse generic ROTATE while remaining usable.
    for (handle, gen) in [(private.handle_id, private.generation)] {
        expect_exception(
            transact(
                &mut session,
                binder,
                op::ROTATE,
                rotate_parcel(Some(OWNER_PKG), handle, gen, b"short", b"replacement"),
                OWNER_UID,
                2001,
            ),
            EX_ILLEGAL_ARGUMENT,
            MSG_INVALID,
        );
    }
    let cert = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "typed-cert",
            3,
            "",
            0,
            0,
            &[],
            &[],
            &[],
            &[],
            true,
            (0, 0, 0),
            &[],
            &[],
            &[&cert_a],
        ),
    )
    .0;
    for (handle, gen) in [(cert.handle_id, cert.generation)] {
        expect_exception(
            transact(
                &mut session,
                binder,
                op::ROTATE,
                rotate_parcel(Some(OWNER_PKG), handle, gen, b"secret", b"pub"),
                OWNER_UID,
                2001,
            ),
            EX_ILLEGAL_ARGUMENT,
            MSG_INVALID,
        );
    }

    // Valid replacement still works and advances the generation.
    let (replaced, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_parcel(
            OWNER_PKG,
            "typed-private",
            2,
            "RSA",
            2048,
            12,
            &[],
            &[],
            &["PKCS1"],
            &["SHA-256"],
            true,
            test_validity(),
            &key_b,
            &pub_b,
            &[&cert_b],
        ),
    );
    assert_eq!(replaced.handle_id, private.handle_id);
    assert_eq!(replaced.generation, private.generation + 1);
    assert_eq!(replaced.public, pub_b);
    assert_no_temp_files(&scratch.vault);
}

#[test]
fn alias_limit_is_enforced_and_ping_activates_without_enumeration() {
    let scratch = Scratch::new("alias-cap");
    let secret = [0x33u8; 16];
    let (base, _) = {
        let mut session = attach_real(&scratch);
        let binder = keystore_binder(&mut session);
        set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            import_parcel(
                OWNER_PKG,
                "cap-alias-0000",
                1,
                "AES",
                128,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
                &secret,
                &[],
                &[],
            ),
        )
    };
    let base_name = format!("{:016x}.key", base.handle_id as u64);
    let mut template = fs::read(scratch.vault.join(&base_name)).expect("base record");
    let alias = b"cap-alias-0000";
    let alias_pos = template
        .windows(alias.len())
        .position(|window| window == alias)
        .expect("alias bytes in record");
    assert_eq!(
        template
            .windows(alias.len())
            .filter(|window| *window == alias)
            .count(),
        1
    );
    for i in 1..1024u32 {
        let handle_id = 0x2000_0000_0000i64 + i64::from(i);
        let name = format!("cap-alias-{i:04}");
        let mut bytes = template.clone();
        bytes[8..16].copy_from_slice(&handle_id.to_le_bytes());
        bytes[16..20].copy_from_slice(&1i32.to_le_bytes());
        bytes[alias_pos..alias_pos + alias.len()].copy_from_slice(name.as_bytes());
        let path = scratch.vault.join(format!("{:016x}.key", handle_id as u64));
        fs::write(&path, bytes).expect("write duplicate record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .expect("record mode");
    }
    template.clear();

    let mut fresh = attach_real(&scratch);
    let binder = keystore_binder(&mut fresh);
    set_packages(&mut fresh, &[(OWNER_UID, OWNER_PKG)]);
    let (mut ping_body, _) = expect_ok(owner_ping(&mut fresh, binder, OWNER_UID, 3001, OWNER_PKG));
    assert_eq!(ping_body.read_int32().expect("pong"), 1);
    assert_eq!(ping_body.data_avail(), 0);
    let aliases = owner_list(&mut fresh, binder, OWNER_UID, 3001, OWNER_PKG);
    assert_eq!(aliases.len(), 1024);
    assert_eq!(aliases.first().map(String::as_str), Some("cap-alias-0000"));
    assert_eq!(aliases.last().map(String::as_str), Some("cap-alias-1023"));

    let overflow = transact(
        &mut fresh,
        binder,
        op::IMPORT_ENTRY,
        import_parcel(
            OWNER_PKG,
            "cap-overflow",
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x44u8; 16],
            &[],
            &[],
        ),
        OWNER_UID,
        3001,
    );
    match overflow {
        Outcome::Exception { code, message, .. } => {
            assert_eq!(code, EX_ILLEGAL_STATE);
            assert_eq!(message, "keystore alias limit reached");
        }
        Outcome::Ok { .. } => panic!("1065th alias must be refused"),
    }
    let (replaced, _) = owner_import(
        &mut fresh,
        binder,
        OWNER_UID,
        3001,
        import_parcel(
            OWNER_PKG,
            "cap-alias-0500",
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x45u8; 16],
            &[],
            &[],
        ),
    );
    assert_eq!(replaced.generation, 2, "overwrite at cap advances generation");
    assert!(owner_delete_alias(
        &mut fresh,
        binder,
        OWNER_UID,
        3001,
        OWNER_PKG,
        "cap-alias-0501"
    ));
    let (created, _) = owner_import(
        &mut fresh,
        binder,
        OWNER_UID,
        3001,
        import_parcel(
            OWNER_PKG,
            "cap-after-delete",
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &[0x46u8; 16],
            &[],
            &[],
        ),
    );
    assert_eq!(created.generation, 1);
    assert_eq!(owner_list(&mut fresh, binder, OWNER_UID, 3001, OWNER_PKG).len(), 1024);
}

#[test]
fn duplicate_alias_records_recover_highest_generation_and_clean_losers() {
    let scratch = Scratch::new("dup-recover");
    let secret = [0x5au8; 16];
    let (base, _) = {
        let mut session = attach_real(&scratch);
        let binder = keystore_binder(&mut session);
        set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
        owner_import(
            &mut session,
            binder,
            OWNER_UID,
            2001,
            import_parcel(
                OWNER_PKG,
                "dup-alias",
                1,
                "AES",
                128,
                3,
                &["GCM"],
                &["NoPadding"],
                &[],
                &[],
                true,
                test_validity(),
                &secret,
                &[],
                &[],
            ),
        )
    };
    let base_path = scratch
        .vault
        .join(format!("{:016x}.key", base.handle_id as u64));
    let base_bytes = fs::read(&base_path).expect("base record");
    let high_id = 0x3000_0000_0001i64;
    let mut high = base_bytes.clone();
    high[8..16].copy_from_slice(&high_id.to_le_bytes());
    high[16..20].copy_from_slice(&(base.generation + 5).to_le_bytes());
    fs::write(
        scratch.vault.join(format!("{:016x}.key", high_id as u64)),
        &high,
    )
    .expect("high generation duplicate");
    fs::set_permissions(
        scratch.vault.join(format!("{:016x}.key", high_id as u64)),
        fs::Permissions::from_mode(0o600),
    )
    .expect("high record mode");

    let mut recovered = attach_real(&scratch);
    let binder = keystore_binder(&mut recovered);
    set_packages(&mut recovered, &[(OWNER_UID, OWNER_PKG)]);
    let picked = owner_lookup(
        &mut recovered,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "dup-alias",
    )
    .expect("alias after duplicate recovery");
    assert_eq!(picked.handle_id, high_id);
    assert_eq!(picked.generation, base.generation + 5);
    assert_eq!(key_files(&scratch.vault).len(), 1);
    assert!(!base_path.exists(), "lower generation record is unlinked");
    assert_eq!(vault_secret(&scratch, &picked), secret);
    assert_eq!(
        owner_list(&mut recovered, binder, OWNER_UID, 2001, OWNER_PKG),
        vec!["dup-alias".to_string()]
    );

    // A lower-generation duplicate planted later is also removed.
    let low_id = 0x3000_0000_0002i64;
    let mut low = base_bytes.clone();
    low[8..16].copy_from_slice(&low_id.to_le_bytes());
    low[16..20].copy_from_slice(&(picked.generation - 1).to_le_bytes());
    let low_path = scratch.vault.join(format!("{:016x}.key", low_id as u64));
    fs::write(&low_path, &low).expect("lower generation duplicate");
    fs::set_permissions(&low_path, fs::Permissions::from_mode(0o600))
        .expect("low record mode");
    let mut again = attach_real(&scratch);
    let binder = keystore_binder(&mut again);
    set_packages(&mut again, &[(OWNER_UID, OWNER_PKG)]);
    let kept = owner_lookup(
        &mut again,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "dup-alias",
    )
    .expect("alias after lower duplicate");
    assert_eq!(kept.handle_id, high_id);
    assert_eq!(key_files(&scratch.vault).len(), 1);
    assert!(!scratch
        .vault
        .join(format!("{:016x}.key", low_id as u64))
        .exists());
}

#[cfg(debug_assertions)]
#[test]
fn persistence_faults_propagate_and_reconcile_on_owner() {
    use raydo_services::modules::keystore::{
        test_inject_sync_after_unlink_failure, test_inject_sync_dir_failure,
        test_inject_write_before_rename_failure,
    };

    let scratch = Scratch::new("faults");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let import_secret = |alias: &str, secret: [u8; 16]| {
        import_parcel(
            OWNER_PKG,
            alias,
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &secret,
            &[],
            &[],
        )
    };

    // Directory sync failure after rename: the call reports failure but the
    // renamed record is authoritative and the in-memory table reconciles.
    test_inject_sync_dir_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_secret("sync-new", [0x01; 16]),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    let synced = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "sync-new",
    )
    .expect("renamed record reconciled after sync failure");
    assert_eq!(vault_secret(&scratch, &synced), [0x01; 16]);

    let (replace_base, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_secret("sync-replace", [0x02; 16]),
    );
    test_inject_sync_dir_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_secret("sync-replace", [0x03; 16]),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    let replaced = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "sync-replace",
    )
    .expect("replacement reconciled");
    assert_eq!(replaced.handle_id, replace_base.handle_id);
    assert_eq!(replaced.generation, replace_base.generation + 1);
    assert_eq!(vault_secret(&scratch, &replaced), [0x03; 16]);
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, replace_base.handle_id, replace_base.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );

    // Failure before rename keeps the old generation and leaves no temp file.
    let before_path = scratch
        .vault
        .join(format!("{:016x}.key", replaced.handle_id as u64));
    let before_bytes = fs::read(&before_path).expect("before bytes");
    test_inject_write_before_rename_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_secret("sync-replace", [0x04; 16]),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert_eq!(fs::read(&before_path).expect("after bytes"), before_bytes);
    assert_no_temp_files(&scratch.vault);
    let still = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "sync-replace",
    )
    .expect("old generation still present");
    assert_eq!(still.generation, replace_base.generation + 1);
    assert_eq!(vault_secret(&scratch, &still), [0x03; 16]);
    test_inject_write_before_rename_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_secret("pre-rename-new", [0x05; 16]),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert!(owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "pre-rename-new"
    )
    .is_none());
    assert_no_temp_files(&scratch.vault);

    // Directory sync failure after unlink: the call reports failure, the
    // deletion is reconciled, and the handle is stale.
    test_inject_sync_after_unlink_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::DELETE_ALIAS,
            alias_parcel(OWNER_PKG, "sync-replace"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    assert!(!owner_contains(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "sync-replace"
    ));
    assert!(!before_path.exists());
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, still.handle_id, still.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_STALE,
    );
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
}

#[cfg(debug_assertions)]
#[test]
fn failed_recovery_scan_refuses_stale_state_until_fault_clears() {
    use raydo_services::modules::keystore::{
        test_clear_scan_dir_failure, test_inject_scan_dir_failure,
        test_inject_sync_dir_failure,
    };

    let scratch = Scratch::new("recovery-scan");
    let mut session = attach_real(&scratch);
    let binder = keystore_binder(&mut session);
    set_packages(&mut session, &[(OWNER_UID, OWNER_PKG)]);
    let import_secret = |alias: &str, secret: [u8; 16]| {
        import_parcel(
            OWNER_PKG,
            alias,
            1,
            "AES",
            128,
            3,
            &["GCM"],
            &["NoPadding"],
            &[],
            &[],
            true,
            test_validity(),
            &secret,
            &[],
            &[],
        )
    };

    let (base, _) = owner_import(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        import_secret("scan-recover", [0x11; 16]),
    );

    // Directory sync fails after the replacement rename succeeded, and the
    // recovery scan also fails. Cached state must be invalidated, so the next
    // lookup refuses instead of returning the old cached generation.
    test_inject_scan_dir_failure();
    test_inject_sync_dir_failure();
    expect_exception(
        transact(
            &mut session,
            binder,
            op::IMPORT_ENTRY,
            import_secret("scan-recover", [0x22; 16]),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::LOOKUP_ALIAS,
            alias_parcel(OWNER_PKG, "scan-recover"),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );
    expect_exception(
        transact(
            &mut session,
            binder,
            op::GET_INFO,
            info_parcel(OWNER_PKG, base.handle_id, base.generation),
            OWNER_UID,
            2001,
        ),
        EX_ILLEGAL_STATE,
        MSG_UNAVAILABLE,
    );

    // Clear the fault: the next lookup reloads the complete vault and sees
    // the renamed generation rather than the stale cached record.
    test_clear_scan_dir_failure();
    let recovered = owner_lookup(
        &mut session,
        binder,
        OWNER_UID,
        2001,
        OWNER_PKG,
        "scan-recover",
    )
    .expect("lookup reloads cleanly after scan fault clears");
    assert_eq!(recovered.handle_id, base.handle_id);
    assert_eq!(recovered.generation, base.generation + 1);
    assert_eq!(vault_secret(&scratch, &recovered), [0x22; 16]);
    assert_no_temp_files(&scratch.vault);
    assert_no_operation_temp_files(&scratch.vault);
}

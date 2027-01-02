//! Unit and contract tests for the `security.keystore` ADR-0029 service module.

use raydo_services::module::{
    AttachMode, Module, ModuleConfig, ModuleRegistry, ModuleSpec, Profile, SecurityClass,
};
use raydo_services::modules::keystore::{
    explicit_off, keystore_requested, requested_profile, KeystoreModule, KEYSTORE_DIR_SUFFIX,
    MODULE_ID, PROVIDER_NAME,
};
use raydo_services::ServiceHost;
use serde_json::json;

#[test]
fn manifest_declares_at_launch_software_provider_honestly() {
    let m = KeystoreModule::manifest_ref();
    assert_eq!(m.id, MODULE_ID);
    assert_eq!(m.id, "security.keystore");
    assert_eq!(m.attach, AttachMode::AtLaunch);
    assert_eq!(m.profiles, &[Profile::Real]);
    assert_eq!(m.providers, &[PROVIDER_NAME]);
    assert!(m.services.is_empty());
    assert!(m.process_initializers.is_empty());
    assert_eq!(m.security, SecurityClass::InProcess);
    let summary_lower = m.summary.to_ascii_lowercase();
    assert!(
        summary_lower.contains("software")
            && summary_lower.contains("security_level_software")
            && !summary_lower.contains("hardware-backed keystore provided"),
        "manifest summary must state software-only backing honestly: {}",
        m.summary
    );
}

#[test]
fn module_spec_helpers_resolve_real_off_and_last_wins() {
    assert_eq!(requested_profile(&[]), None);
    assert!(!keystore_requested(&[]));
    assert!(!explicit_off(&[]));

    let real_only = vec![ModuleSpec {
        id: MODULE_ID.to_string(),
        profile: Profile::Real,
        config: ModuleConfig::default(),
        auto: None,
    }];
    assert_eq!(requested_profile(&real_only), Some(Profile::Real));
    assert!(keystore_requested(&real_only));
    assert!(!explicit_off(&real_only));

    let off_only = vec![ModuleSpec {
        id: MODULE_ID.to_string(),
        profile: Profile::Off,
        config: ModuleConfig::default(),
        auto: None,
    }];
    assert_eq!(requested_profile(&off_only), Some(Profile::Off));
    assert!(!keystore_requested(&off_only));
    assert!(explicit_off(&off_only));

    let overridden_off = vec![
        ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Real,
            config: ModuleConfig::default(),
            auto: None,
        },
        ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Off,
            config: ModuleConfig::default(),
            auto: None,
        },
    ];
    assert_eq!(requested_profile(&overridden_off), Some(Profile::Off));
    assert!(!keystore_requested(&overridden_off));
    assert!(explicit_off(&overridden_off));
}

#[test]
fn attach_accepts_real_refuses_unimplemented_profiles_and_detaches() {
    let mut host = ServiceHost::new();
    let mut module = KeystoreModule::new();
    assert_eq!(module.report().profile, None);
    assert!(!module.report().attached);

    for bad in [Profile::Stub, Profile::Scripted] {
        let err = module
            .attach(&mut host, bad, &ModuleConfig::default())
            .expect_err("unimplemented profile must be refused");
        assert!(
            err.to_string().contains("not implemented"),
            "unexpected refusal for {bad}: {err}"
        );
    }

    module
        .attach(&mut host, Profile::Real, &ModuleConfig::default())
        .expect("real attaches");
    let attached_report = module.report();
    assert!(attached_report.attached);
    assert_eq!(attached_report.profile, Some(Profile::Real));
    let reason = attached_report.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("SECURITY_LEVEL_SOFTWARE")
            && reason.contains("non-hardware-backed")
            && reason.contains("no TEE/StrongBox"),
        "attached report reason must state software limits honestly: {reason:?}"
    );
    let details = attached_report.details.expect("attached details");
    assert_eq!(details["provider"], PROVIDER_NAME);
    assert_eq!(details["backing"], "software");
    assert_eq!(details["security_level"], "SECURITY_LEVEL_SOFTWARE");
    assert_eq!(details["inside_secure_hardware"], false);
    assert_eq!(details["strongbox"], false);
    assert_eq!(details["attestation"], false);
    assert_eq!(details["user_auth"], false);
    assert!(
        details["storage"]
            .as_str()
            .unwrap_or_default()
            .contains(KEYSTORE_DIR_SUFFIX),
        "details must name session storage suffix: {details}"
    );

    module.detach(&mut host).expect("detach succeeds");
    assert!(!module.report().attached);
    assert_eq!(module.report().profile, None);
}

#[test]
fn control_status_works_when_attached_and_refuses_when_off() {
    let mut host = ServiceHost::new();
    let mut module = KeystoreModule::new();

    let off_err = module
        .control(&mut host, "status", &json!({}))
        .expect_err("control while off must error");
    assert!(off_err.to_string().contains("off"));

    module
        .attach(&mut host, Profile::Real, &ModuleConfig::default())
        .expect("attach real");
    let status = module
        .control(&mut host, "status", &json!({}))
        .expect("status control op");
    assert_eq!(status["module"], MODULE_ID);
    assert_eq!(status["profile"], "real");
    assert_eq!(status["attached"], true);
    assert_eq!(status["backing"], "software");
    assert_eq!(status["security_level"], "SECURITY_LEVEL_SOFTWARE");
    assert_eq!(status["inside_secure_hardware"], false);
    assert_eq!(status["strongbox"], false);
    assert_eq!(status["attestation"], false);
    assert_eq!(status["user_auth"], false);

    let bad_op = module
        .control(&mut host, "wipe", &json!({}))
        .expect_err("unknown control op must error");
    assert!(bad_op.to_string().contains("unknown control op"));
}

#[test]
fn registry_refuses_live_attach_and_reports_at_launch() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    let err = registry
        .attach_live(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect_err("security.keystore is at-launch only");
    let msg = err.to_string();
    assert!(
        msg.contains("at-launch") && msg.contains("raydo_launch"),
        "live attach refusal must direct caller to raydo_launch: {msg:?}"
    );
}

// ---------------------------------------------------------------- K4 first use

use std::sync::{Arc, Barrier, Mutex};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::Parcel;
use raydo_services::module::SessionModules;
use raydo_services::modules::keystore::{
    op, SERVICE_DESCRIPTOR, SERVICE_NAME, VAULT_DIR_KEY,
};
use raydo_services::ServiceError;

const K4_AUTO: &str = "first security.keystore transaction";
const K4_UID: u32 = 10_450;
const K4_PKG: &str = "dev.acos.fixtures.keystoreprobe";

struct K4Identity;

impl K4Identity {
    fn enter(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for K4Identity {
    fn drop(&mut self) {
        let _ = pop_calling_identity();
    }
}

fn k4_bind_packages(session: &mut SessionModules, entries: &[(u32, &str)]) {
    let pms = session.host_mut().pms_state().expect("pms state");
    let mut state = pms.lock().expect("lock pms");
    state.uid_packages = entries
        .iter()
        .map(|(uid, pkg)| (*uid as i32, (*pkg).to_string()))
        .collect();
}

fn k4_ping_parcel(package: &str) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_DESCRIPTOR)
        .expect("interface token");
    data.write_string16(package).expect("package");
    data.set_data_position(0);
    data
}

fn k4_attach_omitted(vault: &std::path::Path) -> SessionModules {
    let mut session = SessionModules::new();
    session.set_keystore_vault(Some(vault.to_path_buf()));
    session.attach(&[]).expect("omitted default attaches");
    session
}

fn k4_send(
    session: &mut SessionModules,
    package: &str,
) -> Result<(), ServiceError> {
    let binder = session
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("raydo.keystore binder");
    let mut data = k4_ping_parcel(package);
    let mut reply = Parcel::new();
    session
        .host_mut()
        .transact(binder, op::PING, &mut data, &mut reply, 0)
        .map(|_| ())
}

fn k4_status_row(status: &serde_json::Value) -> &serde_json::Value {
    status["modules"]
        .as_array()
        .expect("modules array")
        .iter()
        .find(|row| row["id"].as_str() == Some(MODULE_ID))
        .expect("keystore status row")
}

fn k4_verdict_row(rows: &[serde_json::Value]) -> &serde_json::Value {
    rows.iter()
        .find(|row| row["id"].as_str() == Some(MODULE_ID))
        .expect("keystore verdict row")
}

#[test]
fn k4_unused_default_keeps_no_vault_work_until_first_real_use() {
    let root = std::env::temp_dir().join(format!(
        "raydo-k4-unused-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("root");
    let app_data = root.join("app-data");
    std::fs::create_dir_all(&app_data).expect("app-data");
    let vault = k4_vault_path(&app_data);
    let mut session = k4_attach_omitted(&vault);

    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(!vault.exists(), "unused default must not create the vault");
    let files: Vec<_> = std::fs::read_dir(&app_data)
        .expect("app-data")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(files.is_empty(), "no guest app-data files: {files:?}");
    let binder = session
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("lightweight node");
    assert_eq!(session.host().descriptor_of(binder), Some(SERVICE_DESCRIPTOR));
    assert!(session.host().has_first_use_hook(binder));
    let verdict = session.registry().verdict_modules();
    let row = k4_verdict_row(&verdict);
    assert!(row["auto"].is_null());
    assert_eq!(row["state"], "off");
    let status = session.registry().status_json();
    let status_row = k4_status_row(&status);
    assert_eq!(status_row["details"]["security_level"], "SECURITY_LEVEL_SOFTWARE");
    assert!(
        !status_row.to_string().contains(&vault.to_string_lossy().to_string()),
        "status must never expose the Host vault path: {status_row}"
    );

    // Unauthenticated traffic does not attach and gets the structured refusal
    // from the lightweight node.
    k4_bind_packages(&mut session, &[(K4_UID, K4_PKG)]);
    let error = {
        let _identity = K4Identity::enter(K4_UID, 4100);
        k4_send(&mut session, "other.package").expect_err("foreign package")
    };
    assert!(
        matches!(
            error,
            ServiceError::ModuleUnavailable { module: MODULE_ID, .. }
        ),
        "{error:?}"
    );
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(k4_verdict_row(&session.registry().verdict_modules())["auto"].is_null());
    assert!(!vault.exists());

    // First authenticated use attaches real once with the exact auto label.
    {
        let _identity = K4Identity::enter(K4_UID, 4100);
        k4_send(&mut session, K4_PKG).expect("first authenticated use");
    }
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Real));
    let verdict = session.registry().verdict_modules();
    let row = k4_verdict_row(&verdict);
    assert_eq!(row["auto"], K4_AUTO);
    assert_eq!(row["profile"], "real");
    assert_eq!(row["details"]["security_level"], "SECURITY_LEVEL_SOFTWARE");
    assert!(
        !verdict.iter().any(|r| r.to_string().contains(&vault.to_string_lossy().to_string())),
        "verdict must never expose the Host vault path"
    );
    let status = session.registry().status_json();
    let status_row = k4_status_row(&status);
    assert_eq!(status_row["auto"], K4_AUTO);
    assert_eq!(status_row["details"]["security_level"], "SECURITY_LEVEL_SOFTWARE");
    assert!(
        !status_row.to_string().contains(&vault.to_string_lossy().to_string()),
        "status must never expose the Host vault path"
    );
    // LIST_ALIASES is read-only: the vault is still created only on a write.
    assert!(!vault.exists(), "first read attaches lazily without creating the vault");
    assert_eq!(session.host().descriptor_of(binder), Some(SERVICE_DESCRIPTOR));
    let _ = std::fs::remove_dir_all(&root);
}

fn k4_vault_path(app_data: &std::path::Path) -> std::path::PathBuf {
    let name = app_data
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    app_data.with_file_name(format!("{name}.keystore-vault"))
}

#[test]
fn k4_explicit_off_has_no_node_or_hook_and_explicit_real_has_no_auto_label() {
    let mut off = SessionModules::new();
    off.set_keystore_vault(Some(std::path::PathBuf::from("/tmp/never-created-k4")));
    off.attach(&[ModuleSpec::new(MODULE_ID, Profile::Off)])
        .expect("explicit off");
    assert!(
        off.host_mut()
            .check_service(SERVICE_NAME)
            .expect("lookup")
            .is_none(),
        "explicit off must install no raydo.keystore node"
    );
    assert!(k4_verdict_row(&off.registry().verdict_modules())["auto"].is_null());

    let vault = std::path::PathBuf::from("/tmp/raydo-k4-explicit-real-never-created");
    let config = ModuleConfig::from_json(
        MODULE_ID,
        &json!({VAULT_DIR_KEY: vault.to_string_lossy()}),
    )
    .expect("config");
    let mut real = SessionModules::new();
    real.set_keystore_vault(Some(vault.clone()));
    real.attach(&[ModuleSpec {
        id: MODULE_ID.to_string(),
        profile: Profile::Real,
        config,
        auto: None,
    }])
    .expect("explicit real");
    assert_eq!(real.registry().profile(MODULE_ID), Some(Profile::Real));
    let binder = real
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("real node");
    assert_eq!(real.host().descriptor_of(binder), Some(SERVICE_DESCRIPTOR));
    assert!(!real.host().has_first_use_hook(binder));
    assert!(k4_verdict_row(&real.registry().verdict_modules())["auto"].is_null());
    assert!(!vault.exists());
}

#[test]
fn k4_concurrent_first_use_across_threads_serializes_once() {
    let root = std::env::temp_dir().join(format!(
        "raydo-k4-concurrent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("root");
    let app_data = root.join("app-data");
    std::fs::create_dir_all(&app_data).expect("app-data");
    let vault = k4_vault_path(&app_data);
    let mut session = k4_attach_omitted(&vault);
    k4_bind_packages(
        &mut session,
        &[(K4_UID, K4_PKG), (K4_UID + 1, "dev.acos.fixtures.second")],
    );
    let shared = Arc::new(Mutex::new(session));
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for (package, uid, pid) in [(K4_PKG, K4_UID, 4201), ("dev.acos.fixtures.second", K4_UID + 1, 4202)] {
        let shared = Arc::clone(&shared);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let _identity = K4Identity::enter(uid, pid);
            barrier.wait();
            let mut session = shared.lock().expect("session lock");
            k4_send(&mut session, package)
        }));
    }
    for handle in handles {
        handle.join().expect("thread").expect("first use succeeds");
    }
    let session = shared.lock().expect("session lock");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Real));
    assert_eq!(
        k4_verdict_row(&session.registry().verdict_modules())["auto"],
        K4_AUTO
    );
    assert!(!vault.exists(), "read-only first use creates no vault");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn k4_shared_uid_package_ambiguity_is_refused_before_activation() {
    let root = std::env::temp_dir().join(format!(
        "raydo-k4-shared-uid-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("root");
    let app_data = root.join("app-data");
    std::fs::create_dir_all(&app_data).expect("app-data");
    let vault = k4_vault_path(&app_data);
    let mut session = k4_attach_omitted(&vault);
    k4_bind_packages(
        &mut session,
        &[(K4_UID, K4_PKG), (K4_UID, "dev.acos.fixtures.second")],
    );
    for claimed in [K4_PKG, "dev.acos.fixtures.second"] {
        let error = {
            let _identity = K4Identity::enter(K4_UID, 4401);
            k4_send(&mut session, claimed).expect_err("ambiguous shared UID refused")
        };
        assert!(
            matches!(
                error,
                ServiceError::ModuleUnavailable { module: MODULE_ID, .. }
            ),
            "{error:?}"
        );
    }
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(k4_verdict_row(&session.registry().verdict_modules())["auto"].is_null());
    let binder = session
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("lightweight node remains");
    assert!(session.host().has_first_use_hook(binder), "hook not consumed");
    assert!(!vault.exists(), "refused ambiguity creates no vault");
    // Removing the ambiguity allows the same package to activate once.
    k4_bind_packages(&mut session, &[(K4_UID, K4_PKG)]);
    {
        let _identity = K4Identity::enter(K4_UID, 4402);
        k4_send(&mut session, K4_PKG).expect("single-package first use");
    }
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Real));
    assert_eq!(
        k4_verdict_row(&session.registry().verdict_modules())["auto"],
        K4_AUTO
    );
    assert!(!vault.exists(), "read-only first use creates no vault");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn k4_failed_first_use_fails_atomically_with_label_and_no_fallback() {
    use std::os::unix::ffi::OsStringExt;
    let bad_vault = std::path::PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', b'b', 0xff]));
    let mut session = SessionModules::new();
    session.set_keystore_vault(Some(bad_vault));
    session.attach(&[]).expect("omitted default");
    k4_bind_packages(&mut session, &[(K4_UID, K4_PKG)]);
    let error = {
        let _identity = K4Identity::enter(K4_UID, 4301);
        k4_send(&mut session, K4_PKG).expect_err("first use fails closed")
    };
    assert!(
        matches!(
            error,
            ServiceError::ModuleRejected { module: MODULE_ID, ref detail }
                if detail.contains("not valid UTF-8")
        ),
        "{error:?}"
    );
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    let verdict = session.registry().verdict_modules();
    let row = k4_verdict_row(&verdict);
    assert_eq!(row["auto"], K4_AUTO, "failure verdict carries the exact label");
    assert_eq!(row["state"], "off");
    assert_eq!(row["details"]["security_level"], "SECURITY_LEVEL_SOFTWARE");
    let binder = session
        .host_mut()
        .check_service(SERVICE_NAME)
        .expect("lookup")
        .expect("lightweight node remains");
    assert_eq!(session.host().descriptor_of(binder), Some(SERVICE_DESCRIPTOR));
    assert!(!session.host().has_first_use_hook(binder), "one attempt only");
    // Subsequent traffic is refused by the lightweight node; no retry, no fallback.
    let error = {
        let _identity = K4Identity::enter(K4_UID, 4301);
        k4_send(&mut session, K4_PKG).expect_err("no fake success after failure")
    };
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE_ID, .. }),
        "{error:?}"
    );
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert_eq!(
        k4_verdict_row(&session.registry().verdict_modules())["auto"],
        K4_AUTO
    );
}

//! v0.10.0 MG6: scope microG signature replies and status labels.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_services::module::{
    default_profile, validate_specs, ModuleConfig, ModuleSpec, Profile, SessionModules,
};
use raydo_services::modules::gms::{
    approved_microg_fake_signature_der, hex_encode, MICROG_GMS_VERSION_CODE,
    MICROG_RELEASE_SIGNER_SHA256, MICROG_SIGNATURE_SHA256, MICROG_VENDING_VERSION_CODE, MODULE_ID,
    SYNTHETIC_PACKAGE, VENDING_PACKAGE,
};
use raydo_services::pms::{
    compare_signatures, PmsState, GET_SIGNATURES, GET_SIGNING_CERTIFICATES, SIGNATURE_MATCH,
};
use raydo_services::value::{Parcelable, Value as WireValue};
use raydo_services::ServiceHost;
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};

static CACHE_ENV_LOCK: Mutex<()> = Mutex::new(());
static CACHE_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct CacheEnv {
    _lock: MutexGuard<'static, ()>,
    root: PathBuf,
    previous: Option<OsString>,
}

impl CacheEnv {
    fn new() -> Self {
        let lock = CACHE_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "raydo-mg6-{}-{}",
            std::process::id(),
            CACHE_DIR_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".cache/microg")).expect("create temp cache");
        let previous = std::env::var_os("RAYDO_CACHE");
        std::env::set_var("RAYDO_CACHE", &root);
        CacheEnv {
            _lock: lock,
            root,
            previous,
        }
    }

    fn microg_dir(&self) -> PathBuf {
        self.root.join(".cache/microg")
    }
}

impl Drop for CacheEnv {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("RAYDO_CACHE", value),
            None => std::env::remove_var("RAYDO_CACHE"),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stock_apk(package: &str) -> PathBuf {
    let dir = raydo_services::workspace_path(".cache/microg")
        .expect("stock microG cache (.cache/microg) is required for MG6 tests");
    let prefix = format!("{package}-");
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(&dir).expect("read stock microG cache") {
        let entry = entry.expect("entry");
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some(version) = rest.strip_suffix(".apk") else {
            continue;
        };
        let Ok(version) = version.parse::<u64>() else {
            continue;
        };
        if best.as_ref().is_none_or(|(best, _)| version > *best) {
            best = Some((version, entry.path()));
        }
    }
    best.map(|(_, path)| path)
        .unwrap_or_else(|| panic!("stock microG APK {package} is missing from {}", dir.display()))
}

fn stage_symlink(cache: &CacheEnv, target: &Path) -> PathBuf {
    let path = cache.microg_dir().join(target.file_name().expect("apk name"));
    let _ = std::fs::remove_file(&path);
    std::os::unix::fs::symlink(target, &path).expect("stage symlink");
    path
}

fn stock_pair(cache: &CacheEnv) -> (PathBuf, PathBuf) {
    let gms = stock_apk(SYNTHETIC_PACKAGE);
    let vending = stock_apk(VENDING_PACKAGE);
    (stage_symlink(cache, &gms), stage_symlink(cache, &vending))
}

fn core_session() -> SessionModules {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("core attaches");
    let _ = session.host_mut().pms_state().expect("package service");
    session
}

fn microg_specs() -> Vec<ModuleSpec> {
    ModuleSpec::parse_list(&json!([{"id": MODULE_ID, "profile": "microg"}]))
        .expect("valid microg spec")
}

fn with_pms<R>(session: &mut SessionModules, f: impl FnOnce(&mut PmsState) -> R) -> R {
    let pms = session.host_mut().pms_state().expect("package service");
    let mut guard = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn install_stock_pair(session: &mut SessionModules) -> (i32, i32) {
    let gms = stock_apk(SYNTHETIC_PACKAGE);
    let vending = stock_apk(VENDING_PACKAGE);
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&gms, None, None)
        .expect("install gms");
    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&vending, None, None)
        .expect("install vending");
    (gms_uid, vending_uid)
}

fn active_microg_session(cache: &CacheEnv) -> SessionModules {
    stock_pair(cache);
    let mut session = core_session();
    install_stock_pair(&mut session);
    session
        .attach_live(MODULE_ID, Profile::Microg, &ModuleConfig::default())
        .expect("microg attaches");
    session
}

struct CallerGuard;

impl Drop for CallerGuard {
    fn drop(&mut self) {
        pop_calling_identity();
    }
}

fn with_caller<R>(uid: u32, f: impl FnOnce() -> R) -> R {
    push_calling_identity(uid, 4242);
    let _guard = CallerGuard;
    f()
}

fn package_service(host: &mut ServiceHost) -> raydo_parcel::BinderId {
    host.check_service("package")
        .expect("package lookup")
        .expect("package service is registered")
}

fn invoke_package(host: &mut ServiceHost, method: &str, args: &[WireValue]) -> Vec<WireValue> {
    let binder = package_service(host);
    host.invoke(binder, "android.content.pm.IPackageManager", method, args)
        .expect("IPackageManager method")
}

fn package_info(host: &mut ServiceHost, package: &str, flags: i64) -> Option<Parcelable> {
    let reply = invoke_package(
        host,
        "getPackageInfo",
        &[
            WireValue::Str(Some(package.to_string())),
            WireValue::Long(flags),
            WireValue::Int(0),
        ],
    );
    match &reply[0] {
        WireValue::TypedObject(Parcelable::Null) => None,
        WireValue::TypedObject(info) => Some(info.clone()),
        other => panic!("PackageInfo expected, got {other:?}"),
    }
}

fn installed_package_infos(host: &mut ServiceHost, flags: i64) -> Vec<Parcelable> {
    let reply = invoke_package(
        host,
        "getInstalledPackages",
        &[WireValue::Long(flags), WireValue::Int(0)],
    );
    let WireValue::TypedObject(slice) = &reply[0] else {
        panic!("ParceledListSlice expected, got {:?}", reply[0]);
    };
    raydo_services::parcelable::parceled_list_items(slice)
        .expect("ParceledListSlice")
        .iter()
        .map(|item| match item {
            WireValue::Parcelable(info) | WireValue::TypedObject(info) => info.clone(),
            other => panic!("PackageInfo item expected, got {other:?}"),
        })
        .collect()
}

fn check_signatures(host: &mut ServiceHost, first: &str, second: &str) -> i32 {
    let reply = invoke_package(
        host,
        "checkSignatures",
        &[
            WireValue::Str(Some(first.to_string())),
            WireValue::Str(Some(second.to_string())),
            WireValue::Int(0),
        ],
    );
    reply[0].as_int().expect("checkSignatures int")
}

fn package_name(info: &Parcelable) -> String {
    info.field(0)
        .and_then(WireValue::as_str)
        .expect("PackageInfo.packageName")
        .to_string()
}

fn signature_bytes(value: &WireValue) -> Vec<u8> {
    let WireValue::Parcelable(signature) = value else {
        panic!("Signature expected, got {value:?}");
    };
    assert_eq!(signature.class(), Some("android.content.pm.Signature"));
    match signature.field(0) {
        Some(WireValue::ByteArray(Some(bytes))) => bytes.clone(),
        other => panic!("Signature bytes expected, got {other:?}"),
    }
}

fn legacy_signatures(info: &Parcelable) -> Vec<Vec<u8>> {
    let Some(WireValue::List(Some(items))) = info.field(21) else {
        panic!("PackageInfo.signatures missing: {:?}", info.field(21));
    };
    items.iter().map(signature_bytes).collect()
}

fn signing_info_signers(info: &Parcelable) -> Option<Vec<Vec<u8>>> {
    let Some(WireValue::Cond {
        present: true,
        values,
    }) = info.field(38)
    else {
        return None;
    };
    let Some(WireValue::Parcelable(signing_info)) = values.first() else {
        panic!("SigningInfo body missing");
    };
    assert_eq!(
        signing_info.class(),
        Some("android.content.pm.SigningInfo")
    );
    let Some(WireValue::Parcelable(details)) = signing_info.field(0) else {
        panic!("SigningDetails missing");
    };
    let Some(WireValue::List(Some(items))) = details.field(1) else {
        panic!("SigningDetails.signatures missing");
    };
    Some(items.iter().map(signature_bytes).collect())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

fn stored_signatures(session: &mut SessionModules, package: &str) -> Vec<Vec<u8>> {
    with_pms(session, |state| {
        state
            .lookup(Some(package))
            .unwrap_or_else(|| panic!("{package} installed"))
            .package
            .signatures
            .clone()
    })
}

fn fidelity_row<'a>(rows: &'a [JsonValue], id: &str) -> &'a JsonValue {
    rows.iter()
        .find(|row| row.get("id") == Some(&json!(id)))
        .expect("module row present")
}

#[test]
fn microg_profile_is_explicit_rejects_conflicts_and_never_defaults() {
    assert_eq!(Profile::parse("microg"), Some(Profile::Microg));
    assert_eq!(Profile::Microg.as_str(), "microg");
    let manifest = raydo_services::modules::gms::GmsModule::manifest_ref();
    assert_eq!(default_profile(manifest), Profile::Scripted);
    let default_error = ModuleSpec::parse_list(&json!([{"id": MODULE_ID}]))
        .expect_err("an omitted gms profile does not default to microg or scripted")
        .to_string();
    assert!(
        default_error.contains("profile real is not implemented"),
        "{default_error}"
    );
    let explicit = microg_specs();
    validate_specs(&explicit).expect("explicit microg validates");

    for (value, expected) in [
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": MODULE_ID, "profile": "scripted"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "scripted"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": "network", "profile": "real"}
            ]),
            "offline Session",
        ),
        (
            json!([
                {"id": "network", "profile": "real"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "offline Session",
        ),
    ] {
        let error = ModuleSpec::parse_list(&value)
            .expect_err("exclusive combination is rejected")
            .to_string();
        assert!(error.contains(expected), "{value}: {error}");
    }

    let secret = "mg6-secret-token";
    let error = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "microg",
        "config": {"fcm": {"token": secret}}
    }]))
    .expect_err("microg config is rejected")
    .to_string();
    assert!(error.contains("profile microg has no FCM token"), "{error}");
    assert!(!error.contains(secret), "config error leaked token: {error}");

    let session = core_session();
    let before = session.registry().verdict_modules();
    let row = fidelity_row(&before, MODULE_ID);
    assert_eq!(row.get("profile"), Some(&json!("off")));
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("microg"));
}

#[test]
fn microg_signature_replies_are_scoped_to_active_primary_pair_and_signing_flags() {
    let cache = CacheEnv::new();
    let mut session = active_microg_session(&cache);

    let (primary_uid, gms_uid, vending_uid, real_gms, real_vending) =
        with_pms(&mut session, |state| {
            (
                state.primary().app.uid as u32,
                state.lookup(Some(SYNTHETIC_PACKAGE)).expect("gms").app.uid,
                state.lookup(Some(VENDING_PACKAGE)).expect("vending").app.uid,
                state
                    .lookup(Some(SYNTHETIC_PACKAGE))
                    .expect("gms")
                    .package
                    .signatures
                    .clone(),
                state
                    .lookup(Some(VENDING_PACKAGE))
                    .expect("vending")
                    .package
                    .signatures
                    .clone(),
            )
        });
    assert_eq!(real_gms.len(), 1);
    assert_eq!(real_vending.len(), 1);
    assert_eq!(sha256_hex(&real_gms[0]), MICROG_RELEASE_SIGNER_SHA256);
    assert_eq!(sha256_hex(&real_vending[0]), MICROG_RELEASE_SIGNER_SHA256);
    let fake = vec![approved_microg_fake_signature_der()
        .expect("approved fake signature")
        .to_vec()];
    assert_eq!(sha256_hex(&fake[0]), MICROG_SIGNATURE_SHA256);

    let primary_package = "dev.acos.fixtures.helloviews";
    {
        let host = session.host_mut();
        let primary_real = with_caller(primary_uid, || {
            legacy_signatures(&package_info(host, primary_package, GET_SIGNING_CERTIFICATES)
                .expect("primary installed"))
        });

        for (target, real) in [
            (SYNTHETIC_PACKAGE, &real_gms),
            (VENDING_PACKAGE, &real_vending),
        ] {
            let plain = with_caller(primary_uid, || {
                package_info(host, target, 0).expect("target installed")
            });
            assert_eq!(legacy_signatures(&plain), *real, "{target}: flags 0 reply real");
            assert!(signing_info_signers(&plain).is_none());

            let legacy = with_caller(primary_uid, || {
                package_info(host, target, GET_SIGNATURES).expect("target installed")
            });
            assert_eq!(legacy_signatures(&legacy), fake, "{target}: GET_SIGNATURES");
            assert!(
                signing_info_signers(&legacy).is_none(),
                "{target}: signingInfo requires GET_SIGNING_CERTIFICATES"
            );

            let modern = with_caller(primary_uid, || {
                package_info(host, target, GET_SIGNING_CERTIFICATES).expect("target installed")
            });
            assert_eq!(
                legacy_signatures(&modern),
                fake,
                "{target}: GET_SIGNING_CERTIFICATES legacy view"
            );
            assert_eq!(
                signing_info_signers(&modern).as_deref(),
                Some(fake.as_slice()),
                "{target}: signingInfo agrees with legacy signatures"
            );

            let both = with_caller(primary_uid, || {
                package_info(
                    host,
                    target,
                    GET_SIGNATURES | GET_SIGNING_CERTIFICATES,
                )
                .expect("target installed")
            });
            assert_eq!(legacy_signatures(&both), fake, "{target}: both flags");
            assert_eq!(
                signing_info_signers(&both).as_deref(),
                Some(fake.as_slice())
            );

            let other_uid = with_caller(20_000, || {
                package_info(host, target, GET_SIGNING_CERTIFICATES).expect("target installed")
            });
            assert_eq!(
                legacy_signatures(&other_uid),
                *real,
                "{target}: unrelated caller reads the real signer"
            );
            assert_eq!(
                signing_info_signers(&other_uid).as_deref(),
                Some(real.as_slice())
            );

            let microg_uid_caller = with_caller(gms_uid as u32, || {
                package_info(host, target, GET_SIGNATURES).expect("target installed")
            });
            assert_eq!(
                legacy_signatures(&microg_uid_caller),
                *real,
                "{target}: microG's own uid is not the primary caller"
            );

            let unauthenticated = with_caller(0, || {
                package_info(host, target, GET_SIGNATURES).expect("target installed")
            });
            assert_eq!(
                legacy_signatures(&unauthenticated),
                *real,
                "{target}: uid 0 is not the primary caller"
            );
            assert_eq!(vending_uid, gms_uid + 1);
        }

        let unrelated_target = with_caller(primary_uid, || {
            package_info(host, primary_package, GET_SIGNING_CERTIFICATES).expect("primary installed")
        });
        assert_eq!(legacy_signatures(&unrelated_target), primary_real);
        assert_eq!(
            signing_info_signers(&unrelated_target).as_deref(),
            Some(primary_real.as_slice())
        );

        let installed = with_caller(primary_uid, || {
            installed_package_infos(host, GET_SIGNATURES | GET_SIGNING_CERTIFICATES)
        });
        let installed_by_name = |name: &str| {
            installed
                .iter()
                .find(|info| package_name(info) == name)
                .unwrap_or_else(|| panic!("{name} in installed packages"))
        };
        assert_eq!(legacy_signatures(installed_by_name(SYNTHETIC_PACKAGE)), fake);
        assert_eq!(legacy_signatures(installed_by_name(VENDING_PACKAGE)), fake);
        assert_eq!(
            legacy_signatures(installed_by_name(primary_package)),
            primary_real
        );
        let legacy_installed = with_caller(primary_uid, || {
            installed_package_infos(host, GET_SIGNATURES)
        });
        let legacy_gms = legacy_installed
            .iter()
            .find(|info| package_name(info) == SYNTHETIC_PACKAGE)
            .expect("gms in legacy listing");
        assert_eq!(legacy_signatures(legacy_gms), fake);
        assert!(signing_info_signers(legacy_gms).is_none());

        let installed_other = with_caller(20_000, || {
            installed_package_infos(host, GET_SIGNING_CERTIFICATES)
        });
        let other_gms = installed_other
            .iter()
            .find(|info| package_name(info) == SYNTHETIC_PACKAGE)
            .expect("gms in unrelated listing");
        assert_eq!(legacy_signatures(other_gms), real_gms);

        assert_eq!(
            check_signatures(host, SYNTHETIC_PACKAGE, VENDING_PACKAGE),
            SIGNATURE_MATCH
        );
        assert_eq!(
            check_signatures(host, SYNTHETIC_PACKAGE, primary_package),
            compare_signatures(&real_gms, &primary_real)
        );
    }
    assert_eq!(stored_signatures(&mut session, SYNTHETIC_PACKAGE), real_gms);
    assert_eq!(stored_signatures(&mut session, VENDING_PACKAGE), real_vending);

    let tampered_cert = vec![0x30, 0x00];
    with_pms(&mut session, |state| {
        let gms = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record");
        gms.package.signatures = vec![tampered_cert.clone()];
    });
    let expected_mismatch = compare_signatures(
        std::slice::from_ref(&tampered_cert),
        &real_vending,
    );
    {
        let host = session.host_mut();
        let tampered = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("target installed")
        });
        assert_eq!(legacy_signatures(&tampered), vec![tampered_cert.clone()]);
        assert_eq!(
            signing_info_signers(&tampered).as_deref(),
            Some(&[tampered_cert.clone()][..]),
            "tampered stored signer is returned, never the fake"
        );
        assert_eq!(
            check_signatures(host, SYNTHETIC_PACKAGE, VENDING_PACKAGE),
            expected_mismatch
        );
    }
    with_pms(&mut session, |state| {
        let gms = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record");
        gms.package.signatures = real_gms.clone();
        gms.app.uid += 1000;
    });
    {
        let host = session.host_mut();
        let uid_changed = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("target installed")
        });
        assert_eq!(
            legacy_signatures(&uid_changed),
            real_gms,
            "uid mismatch rejects the spoofed reply"
        );
    }
    with_pms(&mut session, |state| {
        let gms = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record");
        gms.app.uid -= 1000;
    });
    {
        let host = session.host_mut();
        let restored = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("target installed")
        });
        assert_eq!(legacy_signatures(&restored), fake);
    }
}

#[test]
fn microg_active_record_without_an_apk_digest_never_spoofs_replies() {
    let cache = CacheEnv::new();
    let mut session = active_microg_session(&cache);
    let primary_uid = with_pms(&mut session, |state| state.primary().app.uid as u32);
    let real = stored_signatures(&mut session, SYNTHETIC_PACKAGE);
    let reply = |session: &mut SessionModules| {
        with_caller(primary_uid, || {
            legacy_signatures(
                &package_info(session.host_mut(), SYNTHETIC_PACKAGE, GET_SIGNATURES)
                    .expect("gms installed"),
            )
        })
    };
    assert_ne!(reply(&mut session), real, "active pair replies with the fake signature");

    // Either record without a digest stops the spoofed reply.
    for package in [SYNTHETIC_PACKAGE, VENDING_PACKAGE] {
        let digest = with_pms(&mut session, |state| {
            let record = state
                .packages
                .iter_mut()
                .find(|record| record.package.package_name == package)
                .expect("microG record");
            record.file_sha256.take()
        });
        assert!(digest.is_some());
        assert_eq!(reply(&mut session), real, "{package} without a digest");
        with_pms(&mut session, |state| {
            let record = state
                .packages
                .iter_mut()
                .find(|record| record.package.package_name == package)
                .expect("microG record");
            record.file_sha256 = digest;
        });
    }
}

#[test]
fn microg_pending_detach_and_namesake_sessions_never_spoof_replies() {
    let cache = CacheEnv::new();
    let (gms_path, vending_path) = stock_pair(&cache);
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let mut session = core_session();
    session.attach(&microg_specs()).expect("launch microg attach");
    let primary_uid = with_pms(&mut session, |state| state.primary().app.uid as u32);

    let pre_install = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("pending status");
    assert_eq!(pre_install.get("label"), Some(&json!("gms:microg+spoofed-signature")));
    assert_eq!(pre_install.get("spoofed_signature"), Some(&json!(true)));
    assert_eq!(pre_install.get("packages"), Some(&json!([])));
    assert_eq!(pre_install.get("services"), Some(&json!([])));
    {
        let host = session.host_mut();
        assert!(with_caller(primary_uid, || package_info(
            host,
            SYNTHETIC_PACKAGE,
            GET_SIGNING_CERTIFICATES
        ))
        .is_none());
    }

    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_path, None, None)
        .expect("install gms");
    let gms_real = stored_signatures(&mut session, SYNTHETIC_PACKAGE);
    {
        let host = session.host_mut();
        let pending = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("gms installed")
        });
        assert_eq!(
            legacy_signatures(&pending),
            gms_real,
            "pending pair never spoofs signatures"
        );
        assert_eq!(
            signing_info_signers(&pending).as_deref(),
            Some(gms_real.as_slice())
        );
    }

    session
        .host_mut()
        .install_extra_package_from_apk_as(&vending_path, None, None)
        .expect("install vending");
    assert_ne!(gms_uid, primary_uid as i32);
    {
        let host = session.host_mut();
        let active = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("gms installed")
        });
        assert_eq!(
            legacy_signatures(&active),
            vec![approved_microg_fake_signature_der().unwrap().to_vec()]
        );
    }

    session.detach_live(MODULE_ID).expect("detach microg");
    let rows = session.registry().verdict_modules();
    let row = fidelity_row(&rows, MODULE_ID);
    assert_eq!(row.get("state"), Some(&json!("off")));
    assert_eq!(row.get("profile"), Some(&json!("off")));
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("gms:microg+spoofed-signature"));
    assert!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .is_err()
    );

    let mut default_session = core_session();
    default_session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_stock, None, None)
        .expect("default gms namesake");
    default_session
        .host_mut()
        .install_extra_package_from_apk_as(&vending_stock, None, None)
        .expect("default vending namesake");
    let default_primary = with_pms(&mut default_session, |state| state.primary().app.uid as u32);
    let default_gms_real = stored_signatures(&mut default_session, SYNTHETIC_PACKAGE);
    let default_vending_real = stored_signatures(&mut default_session, VENDING_PACKAGE);
    assert_eq!(sha256_hex(&default_gms_real[0]), MICROG_RELEASE_SIGNER_SHA256);
    assert_eq!(
        sha256_hex(&default_vending_real[0]),
        MICROG_RELEASE_SIGNER_SHA256
    );
    {
        let host = default_session.host_mut();
        for (target, real) in [
            (SYNTHETIC_PACKAGE, &default_gms_real),
            (VENDING_PACKAGE, &default_vending_real),
        ] {
            let reply = with_caller(default_primary, || {
                package_info(
                    host,
                    target,
                    GET_SIGNATURES | GET_SIGNING_CERTIFICATES,
                )
                .expect("namesake installed")
            });
            assert_eq!(
                legacy_signatures(&reply),
                *real,
                "default Session {target} keeps the real signer"
            );
            assert_eq!(
                signing_info_signers(&reply).as_deref(),
                Some(real.as_slice())
            );
        }
        let installed = with_caller(default_primary, || {
            installed_package_infos(host, GET_SIGNING_CERTIFICATES)
        });
        let namesake = installed
            .iter()
            .find(|info| package_name(info) == SYNTHETIC_PACKAGE)
            .expect("namesake listed");
        assert_eq!(legacy_signatures(namesake), default_gms_real);
    }
    assert!(with_pms(&mut default_session, |state| {
        state.microg_pending().is_none() && state.microg_active().is_none()
    }));
    let rows = default_session.registry().verdict_modules();
    let row = fidelity_row(&rows, MODULE_ID);
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("microg"));
}

#[test]
fn scripted_fcm_keeps_unsigned_replies_and_old_status_without_microg_label() {
    let _cache = CacheEnv::new();
    let mut session = core_session();
    let spec = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "scripted",
        "config": {"fcm": {"token": "scripted-token"}}
    }]))
    .expect("scripted spec");
    session.attach(&spec).expect("scripted attach");
    let primary_uid = with_pms(&mut session, |state| state.primary().app.uid as u32);
    let status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("scripted status");
    assert_eq!(
        status,
        json!({
            "module": MODULE_ID,
            "profile": "scripted",
            "label": "gms:scripted(fcm)",
            "synthetic_package": SYNTHETIC_PACKAGE,
            "version_code": 230_000_000,
            "version_name": "23.0.0",
            "service": "com.google.android.gms.fcm.RaydoFcmService",
            "fcm": {"token_set": true},
            "pushes": 0,
            "pending_acks": 0,
            "rejected_acks": 0,
            "spoofed_signature": false,
        })
    );
    let rows = session.registry().verdict_modules();
    let row = fidelity_row(&rows, MODULE_ID);
    assert_eq!(row.get("state"), Some(&json!("attached")));
    assert_eq!(row.get("profile"), Some(&json!("scripted")));
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("gms:microg"));
    {
        let host = session.host_mut();
        let reply = with_caller(primary_uid, || {
            package_info(host, SYNTHETIC_PACKAGE, GET_SIGNING_CERTIFICATES)
                .expect("synthetic package")
        });
        assert!(legacy_signatures(&reply).is_empty());
        assert!(signing_info_signers(&reply).is_none());
    }
}

#[test]
fn microg_status_reports_installed_versions_services_and_verdict_label() {
    let cache = CacheEnv::new();
    let mut session = active_microg_session(&cache);
    let (expected_packages, expected_services) = with_pms(&mut session, |state| {
        let mut packages = Vec::new();
        let mut services = Vec::new();
        for name in [SYNTHETIC_PACKAGE, VENDING_PACKAGE] {
            let record = state.lookup(Some(name)).expect("microG package installed");
            packages.push(json!({
                "package": name,
                "version_code": record.package.version_code,
                "version_name": record.package.version_name,
            }));
            for service in &record.services {
                services.push(service.name.clone());
            }
        }
        (packages, services)
    });
    assert_eq!(
        expected_packages[0]["version_code"],
        json!(MICROG_GMS_VERSION_CODE)
    );
    assert_eq!(
        expected_packages[1]["version_code"],
        json!(MICROG_VENDING_VERSION_CODE)
    );
    assert!(!expected_services.is_empty());
    assert!(expected_services
        .iter()
        .all(|service| service != "com.google.android.gms.fcm.RaydoFcmService"));

    let status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("microg status");
    assert_eq!(status.get("profile"), Some(&json!("microg")));
    assert_eq!(
        status.get("label"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(
        status.get("fidelity"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(status.get("spoofed_signature"), Some(&json!(true)));
    assert_eq!(
        status.get("packages"),
        Some(&JsonValue::Array(expected_packages.clone()))
    );
    assert_eq!(status.get("services"), Some(&json!(expected_services)));
    assert!(status.get("synthetic_package").is_none());
    assert!(status.get("version_code").is_none());
    assert!(status.get("version_name").is_none());
    assert!(status.get("service").is_none());
    let text = status.to_string();
    assert!(!text.contains("230000000"), "{text}");
    assert!(!text.contains("RaydoFcmService"), "{text}");
    assert_eq!(
        status.pointer("/microg/signature_sha256"),
        Some(&json!(MICROG_SIGNATURE_SHA256))
    );
    assert_eq!(status.pointer("/microg/offline"), Some(&json!(true)));

    let rows = session.registry().verdict_modules();
    let row = fidelity_row(&rows, MODULE_ID).clone();
    assert_eq!(row.get("state"), Some(&json!("attached")));
    assert_eq!(row.get("profile"), Some(&json!("microg")));
    assert_eq!(row.get("fidelity"), Some(&json!("microg")));
    assert_eq!(
        row.get("fidelity_label"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(
        row.pointer("/details/label"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(
        row.pointer("/details/fidelity"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(row.pointer("/details/spoofed_signature"), Some(&json!(true)));
    assert!(row
        .get("reason")
        .and_then(JsonValue::as_str)
        .is_some_and(|reason| reason.contains("gms:microg+spoofed-signature")));

    for op in ["set_token", "push"] {
        let error = session
            .control(
                MODULE_ID,
                op,
                &json!({"token": "x", "data": {"k": "v"}}),
            )
            .expect_err("microg rejects scripted FCM controls");
        assert!(error.to_string().contains("rejects"), "{op}: {error}");
        let rows = session.registry().verdict_modules();
        let row = fidelity_row(&rows, MODULE_ID);
        assert_eq!(
            row.get("fidelity_label"),
            Some(&json!("gms:microg+spoofed-signature")),
            "failed control keeps the verdict label"
        );
        assert_eq!(
            row.get("profile"),
            Some(&json!("microg")),
            "failed control keeps the active profile"
        );
    }

    let registry_status = session.registry().status_json();
    let entry = registry_status
        .get("modules")
        .and_then(JsonValue::as_array)
        .and_then(|modules| {
            modules
                .iter()
                .find(|module| module.get("id") == Some(&json!(MODULE_ID)))
        })
        .expect("gms capability status");
    assert_eq!(
        entry.pointer("/details/label"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(
        entry.pointer("/details/fidelity"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(entry.pointer("/details/spoofed_signature"), Some(&json!(true)));
    assert_eq!(entry.pointer("/details/packages"), Some(&json!(expected_packages)));
    assert_eq!(entry.pointer("/details/services"), Some(&json!(expected_services)));
}

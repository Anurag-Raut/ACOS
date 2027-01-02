//! v0.10.0 MG5: verify microG APK identity before activation.

use std::ffi::OsString;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_services::declared::{MODE_ALLOWED, MODE_ERRORED};
use raydo_services::module::{ModuleConfig, ModuleSpec, Profile, SessionModules};
use raydo_services::modules::gms::{
    microg_cache_dir, MICROG_BROKER_APPOPS_PERMISSION, MICROG_LOCATION_PERMISSIONS,
    MICROG_RELEASE_SIGNER_SHA256, MODULE_ID, SYNTHETIC_PACKAGE, VENDING_PACKAGE,
};
use raydo_services::pms::PmsState;
use raydo_services::permissions::{PermissionStore, PERMISSION_DENIED, PERMISSION_GRANTED};
use raydo_services::value::Value as WireValue;
use serde_json::json;
use sha2::{Digest, Sha256};

const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";
const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const BACKGROUND: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
const STOCK_GMS_SHA256: &str = "1094fa60ace2367ac52bd08d1bd4f33fa8144ba930e355121b28234b8ebbf382";
const STOCK_VENDING_SHA256: &str = "3f1bde2f72bca746fbb53b61a32c2a85fcb026f886ee96d6fe9a05de9a6c6d5b";

static CACHE_ENV_LOCK: Mutex<()> = Mutex::new(());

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
        let root = std::env::temp_dir().join(format!("raydo-mg5-{}", std::process::id()));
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
        .expect("stock microG cache (.cache/microg) is required for MG5 tests");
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

fn stage_symlink(cache: &CacheEnv, target: &Path, name: &str) -> PathBuf {
    let path = cache.microg_dir().join(name);
    let _ = std::fs::remove_file(&path);
    std::os::unix::fs::symlink(target, &path).expect("stage symlink");
    path
}

fn stage_bytes(cache: &CacheEnv, bytes: &[u8], name: &str) -> PathBuf {
    let path = cache.microg_dir().join(name);
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, bytes).expect("stage APK bytes");
    path
}

fn stock_pair_paths(cache: &CacheEnv) -> (PathBuf, PathBuf) {
    let gms = stock_apk(SYNTHETIC_PACKAGE);
    let vending = stock_apk(VENDING_PACKAGE);
    let gms_path = stage_symlink(cache, &gms, &gms.file_name().unwrap().to_string_lossy());
    let vending_path = stage_symlink(
        cache,
        &vending,
        &vending.file_name().unwrap().to_string_lossy(),
    );
    (gms_path, vending_path)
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

fn attach_launch(session: &mut SessionModules) {
    let specs = microg_specs();
    session.attach(&specs).expect("microg launch attach");
}

fn attach_live(session: &mut SessionModules) {
    session
        .attach_live(MODULE_ID, Profile::Microg, &ModuleConfig::default())
        .expect("microg live attach");
}

fn expect_error<T: std::fmt::Debug>(result: Result<T, raydo_services::ServiceError>) -> String {
    let error = result.expect_err("expected failure");
    error.to_string()
}

fn with_pms<R>(session: &mut SessionModules, f: impl FnOnce(&mut PmsState) -> R) -> R {
    let pms = session.host_mut().pms_state().expect("package service");
    let mut guard = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn with_store<R>(
    session: &mut SessionModules,
    f: impl FnOnce(&mut PermissionStore) -> R,
) -> R {
    let store = session
        .host_mut()
        .permission_store()
        .expect("permission store published");
    let mut guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn assert_not_active_and_clean(session: &mut SessionModules) {
    with_pms(session, |state| {
        assert!(state.microg_pending().is_none());
        assert!(state.microg_active().is_none());
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
    });
    with_store(session, |store| {
        assert!(store.microg_verified.is_empty());
        assert!(!store
            .uid_grants
            .iter()
            .any(|(_, package, _)| package == SYNTHETIC_PACKAGE || package == VENDING_PACKAGE));
    });
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn rewrite_apk_entry(stock: &[u8], target: &str, mutate: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(stock)).expect("stock zip");
    let mut mutate = Some(mutate);
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("zip entry");
            let name = entry.name().to_string();
            if name == target {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).expect("read target entry");
                (mutate.take().expect("unique target entry"))(&mut data);
                writer.start_file(&name, options).expect("start target");
                writer.write_all(&data).expect("write target");
            } else if entry.is_dir() {
                writer.add_directory(&name, options).expect("add directory");
            } else {
                writer.raw_copy_file(entry).expect("raw copy entry");
            }
        }
        writer.finish().expect("finish zip");
    }
    assert!(mutate.is_none(), "target entry {target} was not found");
    out.into_inner()
}

fn patched_fake_signature(apk: &[u8]) -> Vec<u8> {
    rewrite_apk_entry(apk, "resources.arsc", |data| {
        let needle = b"30820443";
        let positions: Vec<usize> = data
            .windows(needle.len())
            .enumerate()
            .filter(|(_, window)| *window == needle)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(positions.len(), 1, "unique fake-signature hex string");
        data[positions[0]] = b'4';
    })
}

fn find_eocd(bytes: &[u8]) -> usize {
    let min = bytes.len().saturating_sub(22 + 0xffff);
    for pos in (min..=bytes.len() - 22).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            let comment = u16::from_le_bytes([bytes[pos + 20], bytes[pos + 21]]) as usize;
            if pos + 22 + comment == bytes.len() {
                return pos;
            }
        }
    }
    panic!("EOCD not found");
}

fn read_u32(bytes: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("u32"))
}

fn read_u64(bytes: &[u8], pos: usize) -> u64 {
    u64::from_le_bytes(bytes[pos..pos + 8].try_into().expect("u64"))
}

fn lp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn chunk_digest(sections: &[&[u8]]) -> [u8; 32] {
    const CHUNK: usize = 1024 * 1024;
    let mut digests = Vec::new();
    for section in sections {
        for chunk in section.chunks(CHUNK) {
            let mut hasher = Sha256::new();
            hasher.update([0xa5]);
            hasher.update((chunk.len() as u32).to_le_bytes());
            hasher.update(chunk);
            digests.push(hasher.finalize());
        }
    }
    let mut top = Sha256::new();
    top.update([0x5a]);
    top.update((digests.len() as u32).to_le_bytes());
    for digest in digests {
        top.update(digest);
    }
    top.finalize().into()
}

/// Rebuild a stock APK with a valid v2 signature from a non-Google test key.
/// Manifest, version and fake-signature metadata stay stock.
fn bad_signer_apk(stock: &[u8]) -> Vec<u8> {
    let eocd = find_eocd(stock);
    let cd_size = read_u32(stock, eocd + 12) as usize;
    let cd_offset = read_u32(stock, eocd + 16) as usize;
    assert_eq!(cd_offset + cd_size, eocd);
    let magic_at = cd_offset - 16;
    let size2 = read_u64(stock, magic_at - 8) as usize;
    let block_start = magic_at + 8 - size2;
    let mut patched_eocd = stock[eocd..].to_vec();
    patched_eocd[16..20].copy_from_slice(&(block_start as u32).to_le_bytes());
    let digest = chunk_digest(&[
        &stock[..block_start],
        &stock[cd_offset..eocd],
        &patched_eocd,
    ]);
    let mut digest_record = 0x0103u32.to_le_bytes().to_vec();
    digest_record.extend_from_slice(&lp(&digest));
    let digests = lp(&digest_record);
    let certificates = lp(BAD_SIGNER_CERT_DER);
    let signed_data = [lp(&digests), lp(&certificates), lp(&[]), lp(&[])].concat();
    let mut signature_record = 0x0103u32.to_le_bytes().to_vec();
    signature_record.extend_from_slice(&lp(BAD_SIGNER_SIGNATURE));
    let signatures = lp(&signature_record);
    let signer = [lp(&signed_data), lp(&signatures), lp(BAD_SIGNER_SPKI_DER)].concat();
    let v2_value = lp(&lp(&signer));
    let mut pair = Vec::new();
    pair.extend_from_slice(&((4 + v2_value.len()) as u64).to_le_bytes());
    pair.extend_from_slice(&0x7109871au32.to_le_bytes());
    pair.extend_from_slice(&v2_value);
    let block_size = (pair.len() + 8 + 16) as u64;
    let mut block = Vec::new();
    block.extend_from_slice(&block_size.to_le_bytes());
    block.extend_from_slice(&pair);
    block.extend_from_slice(&block_size.to_le_bytes());
    block.extend_from_slice(b"APK Sig Block 42");
    let new_cd_offset = block_start + block.len();
    let mut out = Vec::new();
    out.extend_from_slice(&stock[..block_start]);
    out.extend_from_slice(&block);
    out.extend_from_slice(&stock[cd_offset..eocd]);
    let mut eocd_bytes = stock[eocd..].to_vec();
    eocd_bytes[16..20].copy_from_slice(&(new_cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&eocd_bytes);
    out
}

/// Rewrite the stock Companion APK zip with a rolled-back versionCode.
fn rolled_back_apk(stock: &[u8], version_code: i32) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(stock)).expect("stock zip");
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("zip entry");
            let name = entry.name().to_string();
            if name == "AndroidManifest.xml" {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).expect("read manifest");
                let needle = (version_code as u32).to_le_bytes();
                let positions: Vec<usize> = data
                    .windows(4)
                    .enumerate()
                    .filter(|(_, window)| *window == needle)
                    .map(|(offset, _)| offset)
                    .collect();
                assert_eq!(positions.len(), 1, "unique versionCode");
                data[positions[0]..positions[0] + 4]
                    .copy_from_slice(&((version_code - 1) as u32).to_le_bytes());
                writer.start_file(&name, options).expect("start manifest");
                writer.write_all(&data).expect("write manifest");
            } else if entry.is_dir() {
                writer.add_directory(&name, options).expect("add directory");
            } else {
                writer.raw_copy_file(entry).expect("raw copy entry");
            }
        }
        writer.finish().expect("finish zip");
    }
    out.into_inner()
}

#[test]
fn microg_verifies_stock_pair_and_defers_activation_until_both_installed() {
    let cache = CacheEnv::new();
    let (gms_path, vending_path) = stock_pair_paths(&cache);
    let mut session = core_session();
    attach_launch(&mut session);
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Microg));
    assert_eq!(
        microg_cache_dir(),
        cache.microg_dir(),
        "RAYDO_CACHE selects the staged cache"
    );

    with_pms(&mut session, |state| {
        let pending = state.microg_pending().expect("pending identities");
        assert_eq!(pending.identities.len(), 2);
        assert!(pending.verified.is_empty());
        assert!(state.microg_active().is_none());
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
        let gms = pending
            .identities
            .iter()
            .find(|identity| identity.package == SYNTHETIC_PACKAGE)
            .expect("gms identity");
        let vending = pending
            .identities
            .iter()
            .find(|identity| identity.package == VENDING_PACKAGE)
            .expect("vending identity");
        assert_eq!(gms.file_sha256_hex(), STOCK_GMS_SHA256);
        assert_eq!(vending.file_sha256_hex(), STOCK_VENDING_SHA256);
        assert_eq!(gms.signer_sha256, vending.signer_sha256);
        assert_eq!(
            raydo_services::modules::gms::hex_encode(&gms.signer_sha256),
            MICROG_RELEASE_SIGNER_SHA256
        );
        assert_eq!(
            gms.location_permissions,
            MICROG_LOCATION_PERMISSIONS
                .iter()
                .map(|permission| permission.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(vending.location_permissions, vec![COARSE.to_string()]);
    });
    with_store(&mut session, |store| {
        assert!(store.microg_verified.is_empty());
    });

    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_path, None, None)
        .expect("install gms");
    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_none(), "one package is not enough");
        assert_eq!(
            state.microg_pending().expect("pending").verified.len(),
            1
        );
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), COARSE),
            PERMISSION_DENIED,
            "location is not granted before both packages verify"
        );
    });

    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&vending_path, None, None)
        .expect("install vending");
    with_pms(&mut session, |state| {
        assert!(state.microg_pending().is_none());
        let active = state.microg_active().expect("active microG pair");
        assert_eq!(active.packages.len(), 2);
        for package in &active.packages {
            assert_eq!(
                raydo_services::modules::gms::hex_encode(&package.signer_sha256),
                MICROG_RELEASE_SIGNER_SHA256
            );
        }
        let gms = state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms installed");
        assert_eq!(gms.app.uid, gms_uid);
        for permission in [COARSE, FINE, BACKGROUND] {
            assert!(gms
                .granted_permissions
                .iter()
                .any(|granted| granted == permission));
            assert_eq!(
                state.check_permission_for(Some(SYNTHETIC_PACKAGE), permission),
                PERMISSION_GRANTED
            );
        }
        let vending = state
            .lookup(Some(VENDING_PACKAGE))
            .expect("vending installed");
        assert_eq!(vending.app.uid, vending_uid);
        assert!(vending.granted_permissions.iter().any(|g| g == COARSE));
        assert!(!vending.granted_permissions.iter().any(|g| g == FINE));
        assert!(!vending.granted_permissions.iter().any(|g| g == BACKGROUND));
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), COARSE),
            PERMISSION_GRANTED
        );
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), FINE),
            PERMISSION_DENIED
        );
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), BACKGROUND),
            PERMISSION_DENIED
        );
    });
    with_store(&mut session, |store| {
        let verified: Vec<_> = store
            .microg_verified
            .iter()
            .map(|(uid, package, allowed)| (*uid, package.clone(), allowed.clone()))
            .collect();
        assert_eq!(verified.len(), 2);
        for permission in [COARSE, FINE, BACKGROUND] {
            assert_eq!(
                store.check_uid_permission(gms_uid as u32, permission),
                PERMISSION_GRANTED
            );
        }
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, COARSE),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, FINE),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, BACKGROUND),
            PERMISSION_DENIED
        );
    });

    let status = session
        .control(MODULE_ID, "status", &serde_json::Value::Null)
        .expect("microg status");
    assert_eq!(status.get("profile"), Some(&json!("microg")));
    assert_eq!(
        status.get("label"),
        Some(&json!("gms:microg+spoofed-signature"))
    );
    assert_eq!(status.get("spoofed_signature"), Some(&json!(true)));
    for op in ["set_token", "push"] {
        let error = expect_error(session.control(
            MODULE_ID,
            op,
            &json!({"token": "x", "data": {"k": "v"}}),
        ));
        assert!(error.contains("rejects"), "{op}: {error}");
    }
}

#[test]
fn microg_live_attach_verifies_installed_pair_and_detach_clears_state() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let mut session = core_session();
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_stock, None, None)
        .expect("install gms");
    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&vending_stock, None, None)
        .expect("install vending");
    assert_not_active_packages_present(&mut session, gms_uid, vending_uid);

    attach_live(&mut session);
    with_pms(&mut session, |state| {
        assert!(state.microg_pending().is_none());
        assert!(state.microg_active().is_some());
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), FINE),
            PERMISSION_GRANTED
        );
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), COARSE),
            PERMISSION_GRANTED
        );
    });
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Microg));

    session.detach_live(MODULE_ID).expect("detach microg");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    with_pms(&mut session, |state| {
        assert!(state.microg_pending().is_none());
        assert!(state.microg_active().is_none());
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
    });
    with_store(&mut session, |store| {
        assert!(store.microg_verified.is_empty());
        assert!(!store
            .uid_grants
            .iter()
            .any(|(_, package, _)| package == SYNTHETIC_PACKAGE || package == VENDING_PACKAGE));
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, FINE),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, COARSE),
            PERMISSION_DENIED
        );
    });
}

fn assert_not_active_packages_present(
    session: &mut SessionModules,
    gms_uid: i32,
    vending_uid: i32,
) {
    with_pms(session, |state| {
        assert!(state.microg_pending().is_none());
        assert!(state.microg_active().is_none());
        assert_eq!(state.lookup(Some(SYNTHETIC_PACKAGE)).unwrap().app.uid, gms_uid);
        assert_eq!(state.lookup(Some(VENDING_PACKAGE)).unwrap().app.uid, vending_uid);
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), COARSE),
            PERMISSION_DENIED
        );
    });
    with_store(session, |store| {
        assert!(store.microg_verified.is_empty());
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, COARSE),
            PERMISSION_DENIED
        );
    });
}

#[test]
fn microg_rejects_missing_companion_and_swapped_names() {
    let cache = CacheEnv::new();
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_name = gms_stock.file_name().unwrap().to_string_lossy().to_string();
    let vending_name = vending_stock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let gms_path = stage_symlink(&cache, &gms_stock, &gms_name);
    let mut session = core_session();
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("missing staged microG APK"), "{error}");
    assert!(error.contains(VENDING_PACKAGE), "{error}");
    assert!(error.contains("tools/gms/fetch-microg.sh"), "{error}");
    assert!(gms_path.is_file());
    assert_not_active_and_clean(&mut session);

    stage_symlink(&cache, &gms_stock, &vending_name);
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("APK package"), "{error}");
    assert!(error.contains(SYNTHETIC_PACKAGE), "{error}");
    assert!(error.contains(VENDING_PACKAGE), "{error}");
    assert_not_active_and_clean(&mut session);
}

#[test]
fn microg_rejects_forged_fake_signature_metadata_in_either_apk() {
    let cache = CacheEnv::new();
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_name = gms_stock.file_name().unwrap().to_string_lossy().to_string();
    let vending_name = vending_stock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let gms_bytes = std::fs::read(&gms_stock).expect("read gms");
    let vending_bytes = std::fs::read(&vending_stock).expect("read vending");

    stage_symlink(&cache, &gms_stock, &gms_name);
    stage_bytes(
        &cache,
        &patched_fake_signature(&vending_bytes),
        &vending_name,
    );
    let mut session = core_session();
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("fake-signature meta-data DER"), "{error}");
    assert!(error.contains("does not match approved Google DER"), "{error}");
    assert_not_active_and_clean(&mut session);

    stage_bytes(&cache, &patched_fake_signature(&gms_bytes), &gms_name);
    stage_symlink(&cache, &vending_stock, &vending_name);
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("fake-signature meta-data DER"), "{error}");
    assert!(error.contains("does not match approved Google DER"), "{error}");
    assert_not_active_and_clean(&mut session);
}

#[test]
fn microg_rejects_rollback() {
    let cache = CacheEnv::new();
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_name = gms_stock.file_name().unwrap().to_string_lossy().to_string();
    let vending_name = vending_stock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let vending_bytes = std::fs::read(&vending_stock).expect("read vending");
    let rolled = rolled_back_apk(
        &vending_bytes,
        raydo_services::modules::gms::MICROG_VENDING_VERSION_CODE,
    );
    stage_symlink(&cache, &gms_stock, &gms_name);
    stage_bytes(&cache, &rolled, &vending_name);
    let mut session = core_session();
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("versionCode"), "{error}");
    assert!(error.contains("older than pinned release"), "{error}");
    assert!(error.contains("rollback rejected"), "{error}");
    assert_not_active_and_clean(&mut session);
}

#[test]
fn microg_rejects_bad_signer() {
    let cache = CacheEnv::new();
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_name = gms_stock.file_name().unwrap().to_string_lossy().to_string();
    let vending_name = vending_stock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let vending_bytes = std::fs::read(&vending_stock).expect("read vending");
    let bad_signer = bad_signer_apk(&vending_bytes);
    let bad_signer_digest = hex(&Sha256::digest(&bad_signer));
    assert_ne!(bad_signer_digest, STOCK_VENDING_SHA256);
    stage_symlink(&cache, &gms_stock, &gms_name);
    stage_bytes(&cache, &bad_signer, &vending_name);
    let mut session = core_session();
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("signer certificate SHA-256"), "{error}");
    assert!(error.contains("does not match pinned release signer"), "{error}");
    assert_not_active_and_clean(&mut session);
}

#[test]
fn microg_rejects_changed_file_between_inspection_and_install() {
    let cache = CacheEnv::new();
    let (gms_path, vending_path) = stock_pair_paths(&cache);
    let vending_name = vending_path.file_name().unwrap().to_string_lossy().to_string();
    let stock_vending = std::fs::read(stock_apk(VENDING_PACKAGE)).expect("read vending");
    let mut session = core_session();
    attach_launch(&mut session);
    with_pms(&mut session, |state| {
        assert_eq!(state.microg_pending().expect("pending").identities.len(), 2);
    });

    // Replace the staged Companion APK after inspection and before install.
    stage_bytes(
        &cache,
        &patched_fake_signature(&stock_vending),
        &vending_name,
    );
    session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_path, None, None)
        .expect("install inspected gms");
    let error = expect_error(
        session
            .host_mut()
            .install_extra_package_from_apk_as(&vending_path, None, None),
    );
    assert!(
        error.contains("bytes changed between inspection and install"),
        "{error}"
    );
    assert!(error.contains(VENDING_PACKAGE), "{error}");
    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_none());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), COARSE),
            PERMISSION_DENIED
        );
    });
    with_store(&mut session, |store| {
        assert!(store.microg_verified.is_empty());
    });

    // Live attach must also reject an installed APK whose bytes changed after
    // the staged cache pair was inspected.
    let cache_dir = cache.microg_dir();
    for entry in std::fs::read_dir(&cache_dir).expect("cache dir") {
        let path = entry.expect("entry").path();
        let _ = std::fs::remove_file(path);
    }
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_name = gms_stock.file_name().unwrap().to_string_lossy().to_string();
    let vending_name = vending_stock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    stage_symlink(&cache, &gms_stock, &gms_name);
    stage_bytes(&cache, &stock_vending, &vending_name);
    let installed_vending = cache.root.join("installed-vending.apk");
    std::fs::write(&installed_vending, &stock_vending).expect("installed copy");
    let mut live_session = core_session();
    live_session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_stock, None, None)
        .expect("live install gms");
    live_session
        .host_mut()
        .install_extra_package_from_apk_as(&installed_vending, None, None)
        .expect("live install vending");
    std::fs::write(
        &installed_vending,
        patched_fake_signature(&stock_vending),
    )
    .expect("substitute installed vending");
    let error = expect_error(live_session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(
        error.contains("bytes changed between inspection and install"),
        "{error}"
    );
    assert!(error.contains(VENDING_PACKAGE), "{error}");
    with_pms(&mut live_session, |state| {
        assert!(state.microg_active().is_none());
        assert!(state.microg_pending().is_none());
    });
}

#[test]
fn microg_gate_denies_inactive_namesakes_and_limits_verified_permissions() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install unverified gms namesake");
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("namesake record");
        record.granted_permissions = vec![COARSE.into(), FINE.into(), BACKGROUND.into()];
        state.deactivate_microg();
        assert!(state.microg_active().is_none());
        for permission in [COARSE, FINE, BACKGROUND] {
            assert_eq!(
                state.check_permission_for(Some(SYNTHETIC_PACKAGE), permission),
                PERMISSION_DENIED,
                "inactive namesake must not pass {permission}"
            );
        }
    });
    with_store(&mut session, |store| {
        for permission in [COARSE, FINE, BACKGROUND] {
            assert_eq!(
                store.check_uid_permission(gms_uid as u32, permission),
                PERMISSION_DENIED,
                "inactive namesake uid must not pass {permission}"
            );
        }
        store.set_microg_verified(vec![(
            gms_uid,
            SYNTHETIC_PACKAGE.to_string(),
            vec![COARSE.to_string()],
        )]);
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, COARSE),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, FINE),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, BACKGROUND),
            PERMISSION_DENIED
        );

        store.set_microg_verified(vec![(
            gms_uid + 1,
            SYNTHETIC_PACKAGE.to_string(),
            vec![COARSE.to_string()],
        )]);
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, COARSE),
            PERMISSION_DENIED
        );

        store.set_microg_verified(vec![(
            gms_uid,
            "other.package".to_string(),
            vec![COARSE.to_string()],
        )]);
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, COARSE),
            PERMISSION_DENIED
        );
        store.set_microg_verified(Vec::new());
    });
}

#[test]
fn microg_deactivate_restores_prior_location_grants() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let mut session = core_session();
    session
        .host_mut()
        .install_extra_package_from_apk_as(&gms_stock, None, None)
        .expect("install gms");
    session
        .host_mut()
        .install_extra_package_from_apk_as(&vending_stock, None, None)
        .expect("install vending");
    with_pms(&mut session, |state| {
        let gms = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record");
        gms.granted_permissions = vec![FINE.to_string()];
    });
    attach_live(&mut session);
    with_pms(&mut session, |state| {
        let gms = state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms installed");
        for permission in [COARSE, FINE, BACKGROUND] {
            assert!(gms.granted_permissions.iter().any(|g| g == permission));
        }
        state.deactivate_microg();
        assert!(state.microg_active().is_none());
        assert!(state.microg_pending().is_none());
        let gms = state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms still installed");
        assert_eq!(gms.granted_permissions, vec![FINE.to_string()]);
        let vending = state
            .lookup(Some(VENDING_PACKAGE))
            .expect("vending still installed");
        assert!(!vending.granted_permissions.iter().any(|g| g == COARSE));
        assert!(!vending.granted_permissions.iter().any(|g| g == FINE));
    });
    with_store(&mut session, |store| {
        assert!(store.microg_verified.is_empty());
    });
}

struct CallerGuard;

impl CallerGuard {
    fn new(uid: u32) -> Self {
        push_calling_identity(uid, 4242);
        Self
    }
}

impl Drop for CallerGuard {
    fn drop(&mut self) {
        pop_calling_identity();
    }
}

fn note_location_operation(
    session: &mut SessionModules,
    caller_uid: u32,
    code: i32,
    target_uid: i32,
    package: &str,
) -> i32 {
    const IFACE: &str = "com.android.internal.app.IAppOpsService";
    let method = raydo_aidl::lookup_by_name(IFACE, "noteOperation")
        .unwrap_or_else(|| panic!("{IFACE}::noteOperation is in the image table"));
    let binder = session
        .host_mut()
        .check_service("appops")
        .expect("service lookup")
        .expect("appops is registered by the core registry");
    let args = vec![
        WireValue::Int(code),
        WireValue::Int(target_uid),
        WireValue::Str(Some(package.to_string())),
        WireValue::Str(None),
        WireValue::Bool(false),
        WireValue::Str(None),
        WireValue::Bool(false),
    ];
    let mut data = raydo_services::codec::build_request(IFACE, method, &args)
        .expect("noteOperation request encodes");
    data.set_data_position(0);
    let mut reply = raydo_parcel::Parcel::new();
    let _caller = CallerGuard::new(caller_uid);
    session
        .host_mut()
        .transact(binder, method.code, &mut data, &mut reply, 0)
        .expect("noteOperation transacts");
    drop(_caller);
    reply.set_data_position(0);
    let exception = reply.read_int32().unwrap_or(0);
    assert_eq!(exception, 0, "{IFACE}::noteOperation returned ok");
    let mut values = Vec::new();
    for op in &method.reply {
        values.push(raydo_services::codec::read_op(&mut reply, op).expect("reply decodes"));
    }
    let value = values.into_iter().next().expect("SyncNotedAppOp reply");
    let parcelable = value.as_parcelable().expect("typed parcelable");
    assert_eq!(parcelable.class(), Some("android.app.SyncNotedAppOp"));
    let fields = parcelable.fields().expect("SyncNotedAppOp fields");
    fields[1].as_int().expect("mode field")
}

fn primary_identity(session: &mut SessionModules) -> (i32, String) {
    with_pms(session, |state| {
        let primary = state.primary();
        (primary.app.uid, primary.package.package_name.clone())
    })
}

#[test]
fn microg_broker_appops_permission_is_limited_to_verified_active_gms() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    let (primary_uid, primary_package) = primary_identity(&mut session);
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install gms");
    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install vending");
    attach_live(&mut session);

    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_some());
        let gms = state.lookup(Some(SYNTHETIC_PACKAGE)).expect("gms");
        assert!(gms
            .granted_permissions
            .iter()
            .any(|granted| granted == MICROG_BROKER_APPOPS_PERMISSION));
        let vending = state.lookup(Some(VENDING_PACKAGE)).expect("vending");
        assert!(!vending
            .granted_permissions
            .iter()
            .any(|granted| granted == MICROG_BROKER_APPOPS_PERMISSION));
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_GRANTED
        );
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
    with_store(&mut session, |store| {
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
        let gms = store
            .microg_verified
            .iter()
            .find(|(uid, package, _)| *uid == gms_uid && package == SYNTHETIC_PACKAGE)
            .expect("gms verified entry");
        assert!(gms
            .2
            .iter()
            .any(|permission| permission == MICROG_BROKER_APPOPS_PERMISSION));
        let vending = store
            .microg_verified
            .iter()
            .find(|(uid, package, _)| *uid == vending_uid && package == VENDING_PACKAGE)
            .expect("vending verified entry");
        assert!(!vending
            .2
            .iter()
            .any(|permission| permission == MICROG_BROKER_APPOPS_PERMISSION));
        store.grant(FINE);
    });

    assert_eq!(
        note_location_operation(
            &mut session,
            gms_uid as u32,
            1,
            primary_uid,
            &primary_package
        ),
        MODE_ALLOWED,
        "verified gms may note the primary app's granted fine location op"
    );
    with_store(&mut session, |store| store.revoke(FINE));
    assert_eq!(
        note_location_operation(
            &mut session,
            gms_uid as u32,
            1,
            primary_uid,
            &primary_package
        ),
        MODE_ERRORED,
        "broker authority must not bypass the primary app's own location grant"
    );
    with_store(&mut session, |store| store.grant(FINE));
    assert_eq!(
        note_location_operation(
            &mut session,
            vending_uid as u32,
            1,
            primary_uid,
            &primary_package
        ),
        MODE_ERRORED,
        "vending lacks UPDATE_APP_OPS_STATS even when the primary app is granted"
    );
}

#[test]
fn microg_broker_appops_permission_is_not_granted_unverified_pending_or_ordinary() {
    let mut default_session = core_session();
    let (primary_uid, primary_package) = primary_identity(&mut default_session);
    let gms_uid = default_session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install unverified gms");
    let vending_uid = default_session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install unverified vending");
    with_pms(&mut default_session, |state| {
        assert!(state.microg_active().is_none());
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
        assert!(!state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms")
            .granted_permissions
            .iter()
            .any(|granted| granted == MICROG_BROKER_APPOPS_PERMISSION));
    });
    with_store(&mut default_session, |store| {
        assert!(store.microg_verified.is_empty());
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
        assert_eq!(
            store.check_uid_permission(primary_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED,
            "ordinary app must not get UPDATE_APP_OPS_STATS"
        );
        store.grant(MICROG_BROKER_APPOPS_PERMISSION);
        assert_eq!(
            store.check_uid_permission(primary_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED,
            "ordinary app remains denied even if its store entry is forced"
        );
        store.revoke(MICROG_BROKER_APPOPS_PERMISSION);
    });
    assert_eq!(
        note_location_operation(
            &mut default_session,
            gms_uid as u32,
            1,
            primary_uid,
            &primary_package
        ),
        MODE_ERRORED,
        "unverified package has no broker authority"
    );

    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut pending_session = core_session();
    attach_launch(&mut pending_session);
    let pending_gms_uid = pending_session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install pending gms");
    with_pms(&mut pending_session, |state| {
        assert!(state.microg_active().is_none());
        assert_eq!(
            state.microg_pending().expect("pending").verified.len(),
            1
        );
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
    with_store(&mut pending_session, |store| {
        assert!(store.microg_verified.is_empty());
        assert_eq!(
            store.check_uid_permission(pending_gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
}

#[test]
fn microg_deactivate_and_detach_clear_broker_permission() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install gms");
    session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install vending");
    attach_live(&mut session);
    with_pms(&mut session, |state| {
        assert!(state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms")
            .granted_permissions
            .iter()
            .any(|granted| granted == MICROG_BROKER_APPOPS_PERMISSION));
        state.deactivate_microg();
        assert!(state.microg_active().is_none());
        assert!(!state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .expect("gms")
            .granted_permissions
            .iter()
            .any(|granted| granted == MICROG_BROKER_APPOPS_PERMISSION));
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
    with_store(&mut session, |store| {
        assert!(store.microg_verified.is_empty());
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });

    let mut detached = core_session();
    let detached_gms_uid = detached
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install gms");
    detached
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install vending");
    attach_live(&mut detached);
    with_store(&mut detached, |store| {
        assert_eq!(
            store.check_uid_permission(detached_gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_GRANTED
        );
    });
    detached.detach_live(MODULE_ID).expect("detach microg");
    with_pms(&mut detached, |state| {
        assert!(state.microg_active().is_none());
        assert!(state.microg_pending().is_none());
    });
    with_store(&mut detached, |store| {
        assert!(store.microg_verified.is_empty());
        assert_eq!(
            store.check_uid_permission(detached_gms_uid as u32, MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
}

#[test]
fn microg_deactivate_restores_prior_broker_permission_grant() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install gms");
    session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install vending");
    with_pms(&mut session, |state| {
        state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record")
            .granted_permissions
            .push(MICROG_BROKER_APPOPS_PERMISSION.to_string());
    });
    attach_live(&mut session);
    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_some());
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_GRANTED
        );
        state.deactivate_microg();
        let gms = state.lookup(Some(SYNTHETIC_PACKAGE)).expect("gms");
        assert_eq!(
            gms.granted_permissions
                .iter()
                .filter(|permission| *permission == MICROG_BROKER_APPOPS_PERMISSION)
                .count(),
            1,
            "deactivate restores the prior broker grant exactly once"
        );
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), MICROG_BROKER_APPOPS_PERMISSION),
            PERMISSION_DENIED
        );
    });
    with_store(&mut session, |store| assert!(store.microg_verified.is_empty()));
}

const BAD_SIGNER_CERT_DER: &[u8] = &[
    0x30, 0x82, 0x02, 0x22, 0x30, 0x82, 0x01, 0x8b, 0xa0, 0x03, 0x02, 0x01,
    0x02, 0x02, 0x14, 0x4c, 0x3c, 0x9c, 0xe2, 0x6a, 0x5d, 0x75, 0xaa, 0xcf,
    0x2f, 0x8f, 0x62, 0x51, 0x85, 0x70, 0x62, 0x49, 0xd1, 0x2b, 0x1e, 0x30,
    0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b,
    0x05, 0x00, 0x30, 0x23, 0x31, 0x21, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x04,
    0x03, 0x0c, 0x18, 0x41, 0x43, 0x4f, 0x53, 0x20, 0x4d, 0x47, 0x35, 0x20,
    0x54, 0x65, 0x73, 0x74, 0x20, 0x42, 0x61, 0x64, 0x20, 0x53, 0x69, 0x67,
    0x6e, 0x65, 0x72, 0x30, 0x1e, 0x17, 0x0d, 0x32, 0x36, 0x31, 0x32, 0x32,
    0x31, 0x31, 0x31, 0x32, 0x35, 0x31, 0x32, 0x5a, 0x17, 0x0d, 0x33, 0x36,
    0x31, 0x32, 0x31, 0x38, 0x31, 0x31, 0x32, 0x35, 0x31, 0x32, 0x5a, 0x30,
    0x23, 0x31, 0x21, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x18,
    0x41, 0x43, 0x4f, 0x53, 0x20, 0x4d, 0x47, 0x35, 0x20, 0x54, 0x65, 0x73,
    0x74, 0x20, 0x42, 0x61, 0x64, 0x20, 0x53, 0x69, 0x67, 0x6e, 0x65, 0x72,
    0x30, 0x81, 0x9f, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7,
    0x0d, 0x01, 0x01, 0x01, 0x05, 0x00, 0x03, 0x81, 0x8d, 0x00, 0x30, 0x81,
    0x89, 0x02, 0x81, 0x81, 0x00, 0xa8, 0x7b, 0x94, 0xc5, 0x40, 0xd3, 0x3e,
    0x65, 0xdf, 0x19, 0xe0, 0xa4, 0x6f, 0x93, 0x6a, 0x85, 0xa5, 0xa9, 0x9c,
    0xff, 0x45, 0x2d, 0x4d, 0x89, 0xf3, 0x61, 0x8a, 0x6c, 0xfe, 0xd1, 0x15,
    0x28, 0xad, 0x97, 0x74, 0x18, 0xce, 0x08, 0x9a, 0xda, 0x8a, 0x30, 0xa5,
    0xf4, 0x08, 0x17, 0xe1, 0x67, 0x93, 0xc2, 0x95, 0x68, 0xbd, 0x74, 0x91,
    0xdb, 0x0f, 0xdc, 0xde, 0x9b, 0x75, 0x66, 0x09, 0x3e, 0x1b, 0x4f, 0x77,
    0x85, 0x47, 0x7d, 0x84, 0xe9, 0xc2, 0x0c, 0x31, 0xa8, 0x14, 0x0a, 0x25,
    0x1f, 0x11, 0x67, 0x81, 0xc9, 0xff, 0x08, 0xc0, 0x5f, 0xec, 0xae, 0x1d,
    0xbb, 0x15, 0x80, 0xce, 0xac, 0x98, 0xa2, 0xd1, 0x4a, 0xfa, 0xef, 0xd9,
    0x18, 0xe4, 0x6b, 0x7f, 0xbc, 0xdd, 0x4c, 0x76, 0x97, 0xeb, 0xbe, 0xc5,
    0xc8, 0x49, 0x0f, 0xe3, 0x90, 0xaf, 0x6a, 0x38, 0x87, 0xc2, 0xea, 0x64,
    0x99, 0x02, 0x03, 0x01, 0x00, 0x01, 0xa3, 0x53, 0x30, 0x51, 0x30, 0x1d,
    0x06, 0x03, 0x55, 0x1d, 0x0e, 0x04, 0x16, 0x04, 0x14, 0xcf, 0x87, 0x63,
    0xa0, 0xc9, 0x99, 0x56, 0xd5, 0x5c, 0xc7, 0x6f, 0x8a, 0xaf, 0x55, 0xd4,
    0xe1, 0x13, 0xd5, 0x0c, 0x90, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x1d, 0x23,
    0x04, 0x18, 0x30, 0x16, 0x80, 0x14, 0xcf, 0x87, 0x63, 0xa0, 0xc9, 0x99,
    0x56, 0xd5, 0x5c, 0xc7, 0x6f, 0x8a, 0xaf, 0x55, 0xd4, 0xe1, 0x13, 0xd5,
    0x0c, 0x90, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff,
    0x04, 0x05, 0x30, 0x03, 0x01, 0x01, 0xff, 0x30, 0x0d, 0x06, 0x09, 0x2a,
    0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00, 0x03, 0x81,
    0x81, 0x00, 0x98, 0x2f, 0xbc, 0xf0, 0x72, 0x97, 0x4e, 0x6b, 0x50, 0xa1,
    0x89, 0x48, 0x81, 0xd0, 0x1d, 0x78, 0x46, 0xfd, 0xd5, 0x19, 0x1d, 0xea,
    0x01, 0xae, 0x87, 0x40, 0x63, 0x56, 0xb4, 0xa3, 0x3d, 0x3e, 0xf9, 0x27,
    0xf4, 0x28, 0x8e, 0x0a, 0x38, 0xd9, 0xf4, 0x1f, 0xd0, 0xbb, 0x53, 0x16,
    0x64, 0x5f, 0x48, 0xdd, 0xa2, 0x3c, 0x6a, 0x4f, 0x50, 0xb1, 0x93, 0x33,
    0x62, 0x5d, 0xf6, 0xef, 0x50, 0x17, 0xe1, 0xee, 0xb1, 0x11, 0x97, 0xe3,
    0xa3, 0x5a, 0x74, 0x04, 0xc2, 0xb4, 0x83, 0xb4, 0x0d, 0x39, 0x21, 0x61,
    0xfa, 0x1d, 0x58, 0x00, 0x58, 0x32, 0x63, 0xdc, 0x69, 0x7c, 0x48, 0x00,
    0x7e, 0x75, 0x60, 0x15, 0x33, 0x10, 0xb5, 0xda, 0xca, 0xc1, 0x86, 0x28,
    0xb8, 0xf2, 0xe6, 0x6f, 0xc3, 0x83, 0x11, 0x1d, 0xdd, 0xe5, 0x73, 0xb2,
    0xad, 0xb9, 0x8d, 0xd7, 0xa4, 0x16, 0xab, 0x20, 0x59, 0x5a,
];
const BAD_SIGNER_SPKI_DER: &[u8] = &[
    0x30, 0x81, 0x9f, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7,
    0x0d, 0x01, 0x01, 0x01, 0x05, 0x00, 0x03, 0x81, 0x8d, 0x00, 0x30, 0x81,
    0x89, 0x02, 0x81, 0x81, 0x00, 0xa8, 0x7b, 0x94, 0xc5, 0x40, 0xd3, 0x3e,
    0x65, 0xdf, 0x19, 0xe0, 0xa4, 0x6f, 0x93, 0x6a, 0x85, 0xa5, 0xa9, 0x9c,
    0xff, 0x45, 0x2d, 0x4d, 0x89, 0xf3, 0x61, 0x8a, 0x6c, 0xfe, 0xd1, 0x15,
    0x28, 0xad, 0x97, 0x74, 0x18, 0xce, 0x08, 0x9a, 0xda, 0x8a, 0x30, 0xa5,
    0xf4, 0x08, 0x17, 0xe1, 0x67, 0x93, 0xc2, 0x95, 0x68, 0xbd, 0x74, 0x91,
    0xdb, 0x0f, 0xdc, 0xde, 0x9b, 0x75, 0x66, 0x09, 0x3e, 0x1b, 0x4f, 0x77,
    0x85, 0x47, 0x7d, 0x84, 0xe9, 0xc2, 0x0c, 0x31, 0xa8, 0x14, 0x0a, 0x25,
    0x1f, 0x11, 0x67, 0x81, 0xc9, 0xff, 0x08, 0xc0, 0x5f, 0xec, 0xae, 0x1d,
    0xbb, 0x15, 0x80, 0xce, 0xac, 0x98, 0xa2, 0xd1, 0x4a, 0xfa, 0xef, 0xd9,
    0x18, 0xe4, 0x6b, 0x7f, 0xbc, 0xdd, 0x4c, 0x76, 0x97, 0xeb, 0xbe, 0xc5,
    0xc8, 0x49, 0x0f, 0xe3, 0x90, 0xaf, 0x6a, 0x38, 0x87, 0xc2, 0xea, 0x64,
    0x99, 0x02, 0x03, 0x01, 0x00, 0x01,
];
const BAD_SIGNER_SIGNATURE: &[u8] = &[
    0x01, 0xc3, 0x15, 0x62, 0xc2, 0xf6, 0xcb, 0x0d, 0xc2, 0xb6, 0x4e, 0xf4,
    0x5a, 0x28, 0xe1, 0x45, 0x39, 0x08, 0xbe, 0x3b, 0x46, 0xba, 0x53, 0xf4,
    0x25, 0x5a, 0x06, 0x3f, 0x5c, 0x01, 0xeb, 0x5e, 0x1e, 0x20, 0x1d, 0x53,
    0x72, 0xf8, 0x55, 0xca, 0x8d, 0x77, 0x96, 0x7d, 0x7e, 0xcc, 0x27, 0xf9,
    0x71, 0x08, 0x43, 0x9e, 0x31, 0x8b, 0x1b, 0x51, 0x27, 0x63, 0x30, 0x58,
    0x80, 0x8c, 0xf6, 0xef, 0x31, 0x81, 0x06, 0xe8, 0x0d, 0x97, 0xc9, 0xb2,
    0x5b, 0x63, 0x89, 0xd1, 0x22, 0xec, 0x0e, 0x81, 0x04, 0x31, 0xec, 0xa5,
    0xa9, 0x97, 0x96, 0x37, 0x0c, 0xcf, 0x39, 0x8e, 0xbf, 0xa6, 0x79, 0x12,
    0xb2, 0x1f, 0xa0, 0x14, 0x52, 0xed, 0xea, 0xf0, 0x3b, 0x49, 0xdf, 0xb8,
    0x9f, 0xc8, 0xff, 0x49, 0x26, 0x6e, 0xfd, 0xa3, 0x79, 0xbf, 0xe7, 0x66,
    0x18, 0xf2, 0x3f, 0xdc, 0x78, 0x12, 0x97, 0xd9,
];

fn install_stock_pair_from_paths(session: &mut SessionModules) -> (i32, i32) {
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install stock gms");
    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(VENDING_PACKAGE), None, None)
        .expect("install stock vending");
    (gms_uid, vending_uid)
}

fn microg_grants_snapshot(session: &mut SessionModules) -> Vec<(String, i32, Vec<String>)> {
    with_pms(session, |state| {
        state
            .packages
            .iter()
            .filter(|record| {
                record.package.package_name == SYNTHETIC_PACKAGE
                    || record.package.package_name == VENDING_PACKAGE
            })
            .map(|record| {
                (
                    record.package.package_name.clone(),
                    record.app.uid,
                    record.granted_permissions.clone(),
                )
            })
            .collect()
    })
}

fn assert_microg_inactive_with_denied_location(
    session: &mut SessionModules,
    gms_uid: i32,
    vending_uid: i32,
) {
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    with_pms(session, |state| {
        assert!(state.microg_pending().is_none());
        assert!(state.microg_active().is_none());
        for permission in [COARSE, FINE, BACKGROUND, MICROG_BROKER_APPOPS_PERMISSION] {
            assert_eq!(
                state.check_permission_for(Some(SYNTHETIC_PACKAGE), permission),
                PERMISSION_DENIED,
                "gms {permission}"
            );
        }
        assert_eq!(
            state.check_permission_for(Some(VENDING_PACKAGE), COARSE),
            PERMISSION_DENIED
        );
        let _ = vending_uid;
    });
    with_store(session, |store| {
        assert!(store.microg_verified.is_empty());
        for permission in [COARSE, FINE, BACKGROUND, MICROG_BROKER_APPOPS_PERMISSION] {
            assert_eq!(
                store.check_uid_permission(gms_uid as u32, permission),
                PERMISSION_DENIED,
                "gms uid {permission}"
            );
        }
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, COARSE),
            PERMISSION_DENIED
        );
    });
}

#[test]
fn microg_live_attach_rejects_attached_network_before_inspecting_apks_or_grants() {
    let _cache = CacheEnv::new();
    let mut session = core_session();
    let (gms_uid, vending_uid) = install_stock_pair_from_paths(&mut session);
    let network_spec = ModuleSpec::parse_list(&json!([{
        "id": "network",
        "profile": "real",
        "config": {"session": "mg-offline-guard"}
    }]))
    .expect("network real spec");
    session.attach(&network_spec).expect("network attaches at launch");
    assert_eq!(session.registry().profile("network"), Some(Profile::Real));
    assert!(raydo_services::network::networked());

    let grants_before = microg_grants_snapshot(&mut session);
    let uid_grants_before = with_store(&mut session, |store| store.uid_grants.clone());
    let verified_before = with_store(&mut session, |store| store.microg_verified.clone());

    // The temporary microG cache is empty: rejecting with the offline-Session
    // error before APK inspection proves no cache access happened.
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("offline Session"), "{error}");

    assert_microg_inactive_with_denied_location(&mut session, gms_uid, vending_uid);
    assert_eq!(microg_grants_snapshot(&mut session), grants_before);
    assert_eq!(
        with_store(&mut session, |store| store.uid_grants.clone()),
        uid_grants_before
    );
    assert_eq!(
        with_store(&mut session, |store| store.microg_verified.clone()),
        verified_before
    );

    let network_off = ModuleSpec::parse_list(&json!([{"id": "network", "profile": "off"}]))
        .expect("network off spec");
    session.attach(&network_off).expect("network detaches");
    assert_eq!(session.registry().profile("network"), Some(Profile::Off));
    assert!(!raydo_services::network::networked());
}

#[test]
fn microg_attached_rejects_network_until_gms_is_detached() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    let (gms_uid, vending_uid) = install_stock_pair_from_paths(&mut session);
    attach_live(&mut session);
    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_some());
    });
    let grants_before = microg_grants_snapshot(&mut session);
    let uid_grants_before = with_store(&mut session, |store| store.uid_grants.clone());
    let verified_before = with_store(&mut session, |store| store.microg_verified.clone());

    let network_spec = ModuleSpec::parse_list(&json!([{
        "id": "network",
        "profile": "real",
        "config": {"session": "mg-reverse-guard"}
    }]))
    .expect("network real spec");
    let error = expect_error(session.attach(&network_spec));
    assert!(error.contains("offline Session"), "{error}");
    assert_eq!(session.registry().profile("network"), Some(Profile::Off));
    assert!(!raydo_services::network::networked());

    let network_config = ModuleConfig::from_json(
        "network",
        &json!({"session": "mg-reverse-guard"}),
    )
    .expect("network config");
    let error = expect_error(session.attach_live(
        "network",
        Profile::Real,
        &network_config,
    ));
    assert!(error.contains("offline Session"), "{error}");
    assert_eq!(session.registry().profile("network"), Some(Profile::Off));
    assert!(!raydo_services::network::networked());

    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Microg));
    assert_eq!(microg_grants_snapshot(&mut session), grants_before);
    assert_eq!(
        with_store(&mut session, |store| store.uid_grants.clone()),
        uid_grants_before
    );
    assert_eq!(
        with_store(&mut session, |store| store.microg_verified.clone()),
        verified_before
    );
    with_pms(&mut session, |state| {
        assert!(state.microg_active().is_some());
        assert_eq!(state.check_permission_for(Some(SYNTHETIC_PACKAGE), FINE), PERMISSION_GRANTED);
        assert_eq!(state.check_permission_for(Some(VENDING_PACKAGE), COARSE), PERMISSION_GRANTED);
    });
    with_store(&mut session, |store| {
        assert_eq!(
            store.check_uid_permission(gms_uid as u32, FINE),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check_uid_permission(vending_uid as u32, COARSE),
            PERMISSION_GRANTED
        );
    });
}

#[test]
fn microg_live_attach_rejects_replaced_untrusted_namesake_installed_record() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let gms_stock = stock_apk(SYNTHETIC_PACKAGE);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let gms_stock_bytes = std::fs::read(&gms_stock).expect("read stock gms");
    let vending_stock_bytes = std::fs::read(&vending_stock).expect("read stock vending");
    let untrusted_gms = bad_signer_apk(&gms_stock_bytes);
    let untrusted_vending = bad_signer_apk(&vending_stock_bytes);
    let installed_gms = cache.root.join("installed-untrusted-gms.apk");
    let installed_vending = cache.root.join("installed-untrusted-vending.apk");
    std::fs::write(&installed_gms, &untrusted_gms).expect("write untrusted gms");
    std::fs::write(&installed_vending, &untrusted_vending).expect("write untrusted vending");

    let mut session = core_session();
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&installed_gms, None, None)
        .expect("install untrusted gms namesake");
    let vending_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&installed_vending, None, None)
        .expect("install untrusted vending namesake");
    assert_not_active_packages_present(&mut session, gms_uid, vending_uid);

    // Replace the files behind the installed records with stock microG APKs.
    // A reopened path now verifies as stock, but the installed records still
    // carry the untrusted bytes, certificates and UIDs.
    std::fs::write(&installed_gms, &gms_stock_bytes).expect("replace gms backing file");
    std::fs::write(&installed_vending, &vending_stock_bytes)
        .expect("replace vending backing file");
    with_pms(&mut session, |state| {
        for (package, bytes) in [
            (SYNTHETIC_PACKAGE, &untrusted_gms),
            (VENDING_PACKAGE, &untrusted_vending),
        ] {
            assert_eq!(
                state.lookup(Some(package)).expect("record").file_sha256,
                Some(Sha256::digest(bytes).into()),
                "{package}: the record keeps the digest of the bytes it was built from"
            );
        }
    });

    let grants_before = microg_grants_snapshot(&mut session);
    let uid_grants_before = with_store(&mut session, |store| store.uid_grants.clone());
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(
        error.contains("record bytes do not match verified identity")
            || error.contains("stored certificate does not match verified signer"),
        "{error}"
    );

    assert_microg_inactive_with_denied_location(&mut session, gms_uid, vending_uid);
    assert_eq!(microg_grants_snapshot(&mut session), grants_before);
    assert_eq!(
        with_store(&mut session, |store| store.uid_grants.clone()),
        uid_grants_before
    );
    with_store(&mut session, |store| assert!(store.microg_verified.is_empty()));
    with_pms(&mut session, |state| {
        assert_eq!(
            state.lookup(Some(SYNTHETIC_PACKAGE)).expect("gms record").app.uid,
            gms_uid
        );
        assert_eq!(
            state.lookup(Some(VENDING_PACKAGE)).expect("vending record").app.uid,
            vending_uid
        );
    });
}

#[test]
fn microg_live_attach_rejects_installed_record_with_forged_identity_fields() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    let (_gms_uid, _vending_uid) = install_stock_pair_from_paths(&mut session);

    // Correct installed bytes but a stored certificate that is not the pinned
    // release signer must fail even though the reopened path is stock.
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == VENDING_PACKAGE)
            .expect("vending record");
        record.package.signatures = vec![BAD_SIGNER_CERT_DER.to_vec()];
    });
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("stored certificate does not match verified signer"), "{error}");
    assert_microg_inactive_with_denied_location(&mut session, _gms_uid, _vending_uid);

    // Correct stored certificate but a record digest that is not the verified
    // APK bytes must also fail closed.
    let mut session = core_session();
    let (gms_uid, vending_uid) = install_stock_pair_from_paths(&mut session);
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("gms record");
        record.file_sha256.as_mut().expect("microG record digest")[0] ^= 0xff;
    });
    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(error.contains("record bytes do not match verified identity"), "{error}");
    assert_microg_inactive_with_denied_location(&mut session, gms_uid, vending_uid);
}

/// Rename the package of the stock Companion APK to `com.android.vendinh`, so
/// every other manifest fact stays the same.
fn ordinary_apk(stock: &[u8]) -> Vec<u8> {
    let pool_entry = |name: &str| -> Vec<u8> {
        let mut units = vec![name.len() as u16];
        units.extend(name.encode_utf16());
        units.push(0);
        units.iter().flat_map(|unit| unit.to_le_bytes()).collect()
    };
    let from = pool_entry(VENDING_PACKAGE);
    let to = pool_entry(ORDINARY_PACKAGE);
    rewrite_apk_entry(stock, "AndroidManifest.xml", |data| {
        let positions: Vec<usize> = data
            .windows(from.len())
            .enumerate()
            .filter(|(_, window)| *window == from.as_slice())
            .map(|(offset, _)| offset)
            .collect();
        assert_eq!(positions.len(), 1, "unique package name string");
        data[positions[0]..positions[0] + to.len()].copy_from_slice(&to);
    })
}

const ORDINARY_PACKAGE: &str = "com.android.vendinh";

#[test]
fn only_microg_package_names_record_an_apk_digest() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let mut session = core_session();
    install_stock_pair_from_paths(&mut session);
    let ordinary = ordinary_apk(&std::fs::read(stock_apk(VENDING_PACKAGE)).expect("read stock"));
    let ordinary_path = cache.root.join("ordinary.apk");
    std::fs::write(&ordinary_path, &ordinary).expect("write ordinary APK");
    session
        .host_mut()
        .install_extra_package_from_apk_as(&ordinary_path, None, None)
        .expect("install ordinary APK");

    with_pms(&mut session, |state| {
        let digest = |package: &str| {
            state
                .lookup(Some(package))
                .unwrap_or_else(|| panic!("{package} installed"))
                .file_sha256
                .map(|digest| hex(&digest))
        };
        assert_eq!(digest(SYNTHETIC_PACKAGE).as_deref(), Some(STOCK_GMS_SHA256));
        assert_eq!(digest(VENDING_PACKAGE).as_deref(), Some(STOCK_VENDING_SHA256));
        assert_eq!(digest(ORDINARY_PACKAGE), None);
    });

    // The primary-package path uses the same rule.
    let primary = PmsState::from_apk(&ordinary_path).expect("ordinary primary");
    assert_eq!(primary.primary().file_sha256, None);
}

#[test]
fn microg_live_attach_rejects_a_record_without_an_apk_digest() {
    let cache = CacheEnv::new();
    stock_pair_paths(&cache);
    let vending_stock = stock_apk(VENDING_PACKAGE);
    let ordinary_path = cache.root.join("ordinary.apk");
    std::fs::write(
        &ordinary_path,
        ordinary_apk(&std::fs::read(&vending_stock).expect("read stock")),
    )
    .expect("write ordinary APK");

    let mut session = core_session();
    let gms_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&stock_apk(SYNTHETIC_PACKAGE), None, None)
        .expect("install stock gms");
    let ordinary_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(&ordinary_path, None, None)
        .expect("install ordinary APK");

    // Give the ordinary record every other Companion fact: its name, a path to
    // the stock file and the release certificate. Only the digest is absent.
    let certificates = raydo_apk::Apk::open(&vending_stock)
        .expect("open stock vending")
        .signing_certificates
        .clone();
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == ORDINARY_PACKAGE)
            .expect("ordinary record");
        assert_eq!(record.file_sha256, None);
        record.package.package_name = VENDING_PACKAGE.to_string();
        record.apk_path = vending_stock.clone();
        record.package.signatures = certificates;
    });

    let error = expect_error(session.attach_live(
        MODULE_ID,
        Profile::Microg,
        &ModuleConfig::default(),
    ));
    assert!(
        error.contains("record bytes do not match verified identity (sha256 none != "),
        "{error}"
    );
    assert_microg_inactive_with_denied_location(&mut session, gms_uid, ordinary_uid);
}

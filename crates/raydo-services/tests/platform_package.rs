//! The `android` platform package: read from the image's own `framework-res.apk`
//! on the first query, with its real signer, and never fabricated.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use raydo_services::apk_facts::open_count;
use raydo_services::host::Wiring;
use raydo_services::parcelable;
use raydo_services::pms::{
    AppInfo, PlatformPackage, PmsService, PmsState, GET_SIGNATURES, SIGNATURE_MATCH,
    SIGNATURE_NO_MATCH, SIGNATURE_UNKNOWN_PACKAGE,
};
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceObject;
use sha2::{Digest, Sha256};

const FRAMEWORK_RES: &str = ".cache/boot/android-34/framework-res.apk";
const OWN_APK: &str = "fixtures/build/apps/hello-views.apk";
const OWN: &str = "dev.acos.fixtures.helloviews";
const GET_PERMISSIONS: i64 = 0x1000;
/// `apksigner verify --print-certs` on the image's `framework-res.apk`.
const PLATFORM_SIGNER_SHA256: &str =
    "301aa3cb081134501c45f1422abc66c24224fd5ded5fdc8f17e697176fd866aa";

/// The open counter is process-wide, so the tests of this file run one by one.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn required(rel: &str) -> PathBuf {
    raydo_services::workspace_path(rel).unwrap_or_else(|| panic!("required file missing: {rel}"))
}

fn session(platform: Option<PlatformPackage>) -> PmsService {
    let mut state = PmsState::from_apk(required(OWN_APK)).expect("hello-views installs");
    if let Some(platform) = platform {
        state.platform = platform;
    }
    PmsService::new(Arc::new(Mutex::new(state)), Wiring::default())
}

fn call(pms: &mut PmsService, name: &str, args: &[Value]) -> Value {
    let method =
        raydo_aidl::lookup_by_name("android.content.pm.IPackageManager", name).expect("AIDL entry");
    pms.call("android.content.pm.IPackageManager", method, args)
        .expect("a supported method")
        .reply
        .remove(0)
}

fn query(pms: &mut PmsService, name: &str, package: &str, flags: i64) -> Option<Parcelable> {
    let args = [
        Value::Str(Some(package.to_string())),
        Value::Long(flags),
        Value::Int(0),
    ];
    match call(pms, name, &args) {
        Value::TypedObject(Parcelable::Null) => None,
        Value::TypedObject(info) => Some(info),
        other => panic!("{name}: typed object expected, got {other:?}"),
    }
}

fn check_signatures(pms: &mut PmsService, first: &str, second: &str) -> i32 {
    let args = [
        Value::Str(Some(first.to_string())),
        Value::Str(Some(second.to_string())),
        Value::Int(0),
    ];
    call(pms, "checkSignatures", &args).as_int().expect("int")
}

fn installed_packages(pms: &mut PmsService) -> Vec<String> {
    let args = [Value::Long(0), Value::Int(0)];
    let Value::TypedObject(slice) = call(pms, "getInstalledPackages", &args) else {
        panic!("ParceledListSlice expected");
    };
    parcelable::parceled_list_items(&slice)
        .expect("ParceledListSlice")
        .iter()
        .map(|item| {
            let Value::Parcelable(info) = item else {
                panic!("PackageInfo expected, got {item:?}");
            };
            info.field(0).and_then(Value::as_str).unwrap().to_string()
        })
        .collect()
}

fn installed_applications(pms: &mut PmsService) -> Vec<String> {
    let args = [Value::Long(0), Value::Int(0)];
    let Value::TypedObject(slice) = call(pms, "getInstalledApplications", &args) else {
        panic!("ParceledListSlice expected");
    };
    parcelable::parceled_list_items(&slice)
        .expect("ParceledListSlice")
        .iter()
        .map(|item| {
            let Value::Parcelable(info) = item else {
                panic!("ApplicationInfo expected, got {item:?}");
            };
            info.field(2).and_then(Value::as_str).unwrap().to_string()
        })
        .collect()
}

fn signer_digests(info: &Parcelable) -> Vec<String> {
    let Some(Value::List(Some(signatures))) = info.field(21) else {
        panic!("PackageInfo.signatures expected, got {:?}", info.field(21));
    };
    signatures
        .iter()
        .map(|item| {
            let Value::Parcelable(signature) = item else {
                panic!("Signature expected, got {item:?}");
            };
            let Some(Value::ByteArray(Some(der))) = signature.field(0) else {
                panic!("certificate bytes expected");
            };
            Sha256::digest(der)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        })
        .collect()
}

fn assert_system_app(app: &AppInfo) {
    assert_eq!(app.package_name, "android");
    assert_eq!(app.uid, 1000);
    assert_eq!(app.flags & 1, 1, "FLAG_SYSTEM");
    assert_eq!(app.private_flags, (1 << 3) | (1 << 20));
    assert_eq!(app.process_name, "system");
    assert_eq!(app.data_dir, "/data/system");
    assert_eq!(app.source_dir, "/system/framework/framework-res.apk");
}

#[test]
fn the_platform_package_is_the_images_own_and_is_read_on_the_first_query() {
    let _serial = serial();
    required(FRAMEWORK_RES);
    let mut pms = session(None);

    let before = open_count();
    assert!(query(&mut pms, "getPackageInfo", OWN, GET_SIGNATURES).is_some());
    assert!(query(&mut pms, "getPackageInfo", "com.example.absent", 0).is_none());
    assert_eq!(check_signatures(&mut pms, OWN, OWN), SIGNATURE_MATCH);
    assert!(pms
        .shared_state()
        .lock()
        .unwrap()
        .lookup(Some("android"))
        .is_none());
    assert_eq!(open_count(), before, "nothing asked for the platform package");

    let info = query(
        &mut pms,
        "getPackageInfo",
        "android",
        GET_SIGNATURES | GET_PERMISSIONS,
    )
    .expect("the platform package is installed");
    assert_eq!(open_count(), before + 1, "the first query reads the image file");
    assert_eq!(info.field(0).and_then(Value::as_str), Some("android"));
    assert_eq!(info.field(2).and_then(Value::as_int), Some(34));
    assert_eq!(signer_digests(&info), [PLATFORM_SIGNER_SHA256]);

    let app = query(&mut pms, "getApplicationInfo", "android", 0).expect("ApplicationInfo");
    assert_system_app(&AppInfo::from_parcelable(&app).expect("ApplicationInfo fields"));

    assert_eq!(check_signatures(&mut pms, "android", "android"), SIGNATURE_MATCH);
    assert_eq!(check_signatures(&mut pms, "android", OWN), SIGNATURE_NO_MATCH);
    assert_eq!(installed_packages(&mut pms), [OWN, "android"]);
    assert_eq!(installed_applications(&mut pms), [OWN, "android"]);
    assert_eq!(open_count(), before + 1, "later queries use the cached record");
}

#[test]
fn a_missing_or_foreign_image_file_leaves_the_platform_package_unknown() {
    let _serial = serial();
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-framework-res.apk");
    assert!(!missing.exists());
    for apk in [missing, required(OWN_APK)] {
        let mut pms = session(Some(PlatformPackage::at(&apk)));
        assert!(query(&mut pms, "getPackageInfo", "android", GET_SIGNATURES).is_none());
        assert!(query(&mut pms, "getApplicationInfo", "android", 0).is_none());
        assert_eq!(
            check_signatures(&mut pms, "android", "android"),
            SIGNATURE_UNKNOWN_PACKAGE
        );
        assert_eq!(installed_packages(&mut pms), [OWN]);
        assert_eq!(installed_applications(&mut pms), [OWN]);
    }
}

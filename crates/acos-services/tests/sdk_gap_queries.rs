use acos_services::host::ServiceHost;
use acos_services::registry::install;
use acos_services::value::{Parcelable, Value};

fn call(host: &mut ServiceHost, service: &str, iface: &str, method: &str, args: &[Value]) -> Vec<Value> {
    let binder = host
        .check_service(service)
        .expect("check_service")
        .expect("service registered");
    host.invoke(binder, iface, method, args).expect("invoke")
}

#[test]
fn sdk_gap_queries_return_truthful_device_state() {
    let mut host = ServiceHost::new();
    let _handles = install(&mut host);

    assert_eq!(
        call(
            &mut host,
            "package",
            "android.content.pm.IPackageManager",
            "isAutoRevokeWhitelisted",
            &[Value::Str(Some("com.example.app".into()))],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "package",
            "android.content.pm.IPackageManager",
            "canRequestPackageInstalls",
            &[Value::Str(Some("com.example.app".into())), Value::Int(0)],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "audio",
            "android.media.IAudioService",
            "getRingerModeExternal",
            &[],
        ),
        vec![Value::Int(2)]
    );
    assert_eq!(
        call(
            &mut host,
            "audio",
            "android.media.IAudioService",
            "isMicrophoneMuted",
            &[],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "activity",
            "android.app.IActivityManager",
            "getServices",
            &[Value::Int(50), Value::Int(0)],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "activity",
            "android.app.IActivityManager",
            "getProcessesInErrorState",
            &[],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "content",
            "android.content.IContentService",
            "getMasterSyncAutomatically",
            &[],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "content",
            "android.content.IContentService",
            "getIsSyncable",
            &[
                Value::TypedObject(Parcelable::Null),
                Value::Str(Some("com.example.provider".into())),
            ],
        ),
        vec![Value::Int(0)]
    );
    assert_eq!(
        call(
            &mut host,
            "input_method",
            "com.android.internal.view.IInputMethodManager",
            "getEnabledInputMethodSubtypeList",
            &[Value::Str(None), Value::Bool(true), Value::Int(0)],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "notification",
            "android.app.INotificationManager",
            "isNotificationPolicyAccessGranted",
            &[Value::Str(Some("com.example.app".into()))],
        ),
        vec![Value::Bool(false)]
    );
}

#[test]
fn get_package_info_versioned_matches_the_installed_package() {
    let mut host = ServiceHost::new();
    let _handles = install(&mut host);
    let versioned = |package: &str, version_code: i64| {
        Value::TypedObject(Parcelable::ordered(
            "android.content.pm.VersionedPackage",
            vec![Value::Str8(Some(package.into())), Value::Long(version_code)],
        ))
    };
    let reply = call(
        &mut host,
        "package",
        "android.content.pm.IPackageManager",
        "getPackageInfoVersioned",
        &[
            versioned("dev.acos.fixtures.helloviews", 1),
            Value::Long(0),
            Value::Int(0),
        ],
    );
    match &reply[0] {
        Value::TypedObject(Parcelable::Ordered { class, values }) => {
            assert_eq!(class, "android.content.pm.PackageInfo");
            assert_eq!(values.first().and_then(Value::as_str), Some("dev.acos.fixtures.helloviews"));
        }
        other => panic!("expected PackageInfo, got {other:?}"),
    }
    assert_eq!(
        call(
            &mut host,
            "package",
            "android.content.pm.IPackageManager",
            "getPackageInfoVersioned",
            &[
                versioned("com.example.absent", 1),
                Value::Long(0),
                Value::Int(0),
            ],
        ),
        vec![Value::TypedObject(Parcelable::Null)]
    );
}

#[test]
fn process_memory_and_start_history_queries_return_device_state() {
    let mut host = ServiceHost::new();
    let _handles = install(&mut host);
    let reply = call(
        &mut host,
        "activity",
        "android.app.IActivityManager",
        "getHistoricalProcessStartReasons",
        &[Value::Str(None), Value::Int(0), Value::Int(0)],
    );
    match &reply[0] {
        Value::TypedObject(Parcelable::Ordered { class, .. }) => {
            assert_eq!(class, "android.content.pm.ParceledListSlice");
        }
        other => panic!("expected ParceledListSlice, got {other:?}"),
    }
    let reply = call(
        &mut host,
        "activity",
        "android.app.IActivityManager",
        "getProcessMemoryInfo",
        &[Value::IntArray(Some(vec![0]))],
    );
    let Value::List(Some(infos)) = &reply[0] else {
        panic!("expected list");
    };
    assert_eq!(infos.len(), 1);
    let Some(Parcelable::Ordered { class, values }) = infos[0].as_parcelable() else {
        panic!("expected MemoryInfo");
    };
    assert_eq!(class, "android.os.Debug$MemoryInfo");
    assert_eq!(values.len(), 29);
    assert!(values[..28].iter().all(|value| value.as_int() == Some(0)));
    let pid = std::process::id() as i32;
    acos_parcel::push_calling_identity(1000, pid);
    let reply = call(
        &mut host,
        "activity",
        "android.app.IActivityManager",
        "getProcessMemoryInfo",
        &[Value::IntArray(Some(vec![pid]))],
    );
    acos_parcel::registry::pop_calling_identity();
    let Value::List(Some(infos)) = &reply[0] else {
        panic!("expected list");
    };
    let Some(Parcelable::Ordered { values, .. }) = infos[0].as_parcelable() else {
        panic!("expected MemoryInfo");
    };
    assert!(values[20].as_int().unwrap_or(0) > 0);
    assert_eq!(
        call(
            &mut host,
            "input_method",
            "com.android.internal.view.IInputMethodManager",
            "isStylusHandwritingAvailableAsUser",
            &[Value::Int(0)],
        ),
        vec![Value::Bool(false)]
    );
}

#[test]
fn signing_certificate_queries_compare_the_stored_certificate() {
    use std::sync::{Arc, Mutex};

    use acos_services::host::Wiring;
    use acos_services::pms::{PmsService, PmsState};
    use acos_services::ServiceObject;
    use sha2::{Digest, Sha256};

    let mut state = PmsState::new();
    let cert = vec![1u8, 2, 3, 4];
    state.primary_mut().package.signatures = vec![cert.clone()];
    let digest: Vec<u8> = Sha256::digest(&cert).to_vec();
    let uid = state.primary().app.uid;
    let mut pms = PmsService::new(Arc::new(Mutex::new(state)), Wiring::default());
    let method = |name: &str| {
        acos_aidl::lookup_by_name("android.content.pm.IPackageManager", name).expect("AIDL entry")
    };
    let check = |pms: &mut PmsService, name: &str, subject: Value, cert: &[u8], kind: i32| {
        let args = [
            subject,
            Value::ByteArray(Some(cert.to_vec())),
            Value::Int(kind),
        ];
        pms.call("android.content.pm.IPackageManager", method(name), &args)
            .expect("supported method")
            .reply
            .remove(0)
            .as_bool()
            .expect("bool")
    };
    let package = "dev.acos.fixtures.helloviews";
    assert!(check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &cert, 0));
    assert!(check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &digest, 1));
    assert!(!check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &[9, 9], 0));
    assert!(!check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &digest, 0));
    assert!(!check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &cert, 2));
    assert!(!check(&mut pms, "hasSigningCertificate", Value::Str(Some("com.example.absent".into())), &cert, 0));
    assert!(check(&mut pms, "hasUidSigningCertificate", Value::Int(uid), &cert, 0));
    assert!(check(&mut pms, "hasUidSigningCertificate", Value::Int(uid), &digest, 1));
    assert!(!check(&mut pms, "hasUidSigningCertificate", Value::Int(12345), &cert, 0));
    let mut multi = PmsState::new();
    multi.primary_mut().package.signatures = vec![cert.clone(), vec![5, 6]];
    let mut pms = PmsService::new(Arc::new(Mutex::new(multi)), Wiring::default());
    assert!(!check(&mut pms, "hasSigningCertificate", Value::Str(Some(package.into())), &cert, 0));
}

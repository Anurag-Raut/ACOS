use raydo_services::host::ServiceHost;
use raydo_services::registry::install;
use raydo_services::value::{Parcelable, Value};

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
        vec![Value::List(None)]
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
    raydo_parcel::push_calling_identity(1000, pid);
    let reply = call(
        &mut host,
        "activity",
        "android.app.IActivityManager",
        "getProcessMemoryInfo",
        &[Value::IntArray(Some(vec![pid]))],
    );
    raydo_parcel::registry::pop_calling_identity();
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

    use raydo_services::host::Wiring;
    use raydo_services::pms::{PmsService, PmsState};
    use raydo_services::ServiceObject;
    use sha2::{Digest, Sha256};

    let mut state = PmsState::new();
    let cert = vec![1u8, 2, 3, 4];
    state.primary_mut().package.signatures = vec![cert.clone()];
    let digest: Vec<u8> = Sha256::digest(&cert).to_vec();
    let uid = state.primary().app.uid;
    let mut pms = PmsService::new(Arc::new(Mutex::new(state)), Wiring::default());
    let method = |name: &str| {
        raydo_aidl::lookup_by_name("android.content.pm.IPackageManager", name).expect("AIDL entry")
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

#[test]
fn get_services_reports_caller_scoped_running_services() {
    use std::time::Instant;

    use raydo_services::ams::{IntentFacts, PackageRecord, ServiceRecord};
    use raydo_services::atms::ProcessRecord;
    use raydo_services::service_bind::{BoundService, ServiceConnection};
    use raydo_services::service_start::StartTable;

    let mut host = ServiceHost::new();
    let _handles = install(&mut host);
    let atms = host.atms().expect("atms state");
    {
        let mut state = atms.lock().unwrap();
        state.ams.manifests.packages.push(PackageRecord {
            package: "com.example.own".into(),
            uid: 10_123,
            ..PackageRecord::default()
        });
        state.ams.manifests.packages.push(PackageRecord {
            package: "com.example.other".into(),
            uid: 10_456,
            ..PackageRecord::default()
        });
        state.processes.push(ProcessRecord {
            tag: 0,
            pid: 4101,
            guest_pid: 4101,
            uid: 10_123,
            package_name: "com.example.own".into(),
            process_name: "com.example.own".into(),
            app_thread: None,
            attach_seq: 0,
            attached: true,
            render_thread_tid: None,
            last_active: Instant::now(),
        });
        state.processes.push(ProcessRecord {
            tag: 7,
            pid: 4202,
            guest_pid: 4202,
            uid: 10_456,
            package_name: "com.example.other".into(),
            process_name: "com.example.other".into(),
            app_thread: None,
            attach_seq: 0,
            attached: true,
            render_thread_tid: None,
            last_active: Instant::now(),
        });
        state.ams.services.insert(
            "com.example.own/com.example.own.OwnService".into(),
            ServiceRecord {
                package: "com.example.own".into(),
                class: "com.example.own.OwnService".into(),
                started: true,
                bind_count: 2,
            },
        );
        state.ams.services.insert(
            "com.example.other/com.example.other.HiddenService".into(),
            ServiceRecord {
                package: "com.example.other".into(),
                class: "com.example.other.HiddenService".into(),
                started: true,
                bind_count: 1,
            },
        );
        state.ams.host_services.enabled = true;
        state.ams.host_services.services.push(BoundService {
            package: "com.example.other".into(),
            process_name: "com.example.other".into(),
            class: "com.example.other.BoundService".into(),
            token: 900,
            connections: vec![
                ServiceConnection {
                    binder: 501,
                    auto_create: true,
                    binding: 0,
                    include_capabilities: false,
                    waive_priority: false,
                },
                ServiceConnection {
                    binder: 502,
                    auto_create: true,
                    binding: 0,
                    include_capabilities: false,
                    waive_priority: false,
                },
                ServiceConnection {
                    binder: 503,
                    auto_create: false,
                    binding: 0,
                    include_capabilities: false,
                    waive_priority: false,
                },
            ],
            created: true,
            bindings: Vec::new(),
            owner_tag: Some(7),
            app_thread: 0,
            host_owned: false,
        });
        state.ams.host_services.starts = StartTable::default();
        state.ams.host_services.record_start(
            "com.example.other",
            "com.example.other.BoundService",
            &IntentFacts::default(),
            false,
            Some(7),
        );
        state
            .ams
            .host_services
            .set_service_foreground(
                900,
                1,
                Some(Parcelable::ordered("android.app.Notification", vec![])),
                0,
                -1,
            )
            .expect("foreground");
    }

    let query = |host: &mut ServiceHost, uid: u32, max: i32| -> Vec<(String, String, Vec<Value>)> {
        raydo_parcel::push_calling_identity(uid, 3000);
        let reply = call(
            host,
            "activity",
            "android.app.IActivityManager",
            "getServices",
            &[Value::Int(max), Value::Int(0)],
        );
        raydo_parcel::registry::pop_calling_identity();
        let Value::List(Some(items)) = &reply[0] else {
            panic!("expected list, got {:?}", reply[0]);
        };
        items
            .iter()
            .map(|item| {
                let Some(Parcelable::Ordered { class, values }) = item.as_parcelable() else {
                    panic!("expected RunningServiceInfo");
                };
                assert_eq!(class, "android.app.ActivityManager$RunningServiceInfo");
                assert_eq!(values.len(), 14);
                let Some(Parcelable::Ordered {
                    class: component_class,
                    values: component,
                }) = values[0].as_parcelable()
                else {
                    panic!("expected ComponentName");
                };
                assert_eq!(component_class, "android.content.ComponentName");
                (
                    component[0].as_str().unwrap_or_default().to_string(),
                    component[1].as_str().unwrap_or_default().to_string(),
                    values.clone(),
                )
            })
            .collect()
    };

    let own_only = query(&mut host, 10_123, 50);
    assert_eq!(own_only.len(), 1);
    assert_eq!(own_only[0].0, "com.example.own");
    assert_eq!(own_only[0].1, "com.example.own.OwnService");
    assert_eq!(own_only[0].2[1].as_int(), Some(4101));
    assert_eq!(own_only[0].2[2].as_int(), Some(10_123));
    assert_eq!(own_only[0].2[3].as_str(), Some("com.example.own"));
    assert_eq!(own_only[0].2[4].as_int(), Some(0));
    assert_eq!(own_only[0].2[6].as_int(), Some(1));
    assert_eq!(own_only[0].2[7].as_int(), Some(2));
    assert_eq!(own_only[0].2[11].as_int(), Some(1));

    let all = query(&mut host, 0, 50);
    assert_eq!(all.len(), 3);
    let bound = all
        .iter()
        .find(|entry| entry.1 == "com.example.other.BoundService")
        .expect("bound service visible to privileged caller");
    assert_eq!(bound.2[1].as_int(), Some(4202));
    assert_eq!(bound.2[2].as_int(), Some(10_456));
    assert_eq!(bound.2[3].as_str(), Some("com.example.other"));
    assert_eq!(bound.2[4].as_int(), Some(1));
    assert_eq!(bound.2[6].as_int(), Some(1));
    assert_eq!(bound.2[7].as_int(), Some(3));
    assert_eq!(bound.2[11].as_int(), Some(3));
    assert!(all
        .iter()
        .any(|entry| entry.1 == "com.example.other.HiddenService"));

    assert_eq!(query(&mut host, 0, 1).len(), 1);
    assert!(query(&mut host, 0, 0).is_empty());

    {
        let mut state = atms.lock().unwrap();
        state
            .granted_permissions
            .push("android.permission.REAL_GET_TASKS".into());
    }
    assert_eq!(query(&mut host, 10_123, 50).len(), 3);
    {
        let mut state = atms.lock().unwrap();
        state
            .granted_permissions
            .retain(|permission| permission != "android.permission.REAL_GET_TASKS");
        state
            .granted_permissions
            .push("android.permission.GET_TASKS".into());
    }
    assert_eq!(query(&mut host, 10_123, 50).len(), 1);
    assert_eq!(query(&mut host, 1000, 50).len(), 3);
    {
        let mut state = atms.lock().unwrap();
        state
            .granted_permissions
            .push("android.permission.INTERACT_ACROSS_USERS_FULL".into());
    }
    assert_eq!(query(&mut host, 10_123, 50).len(), 3);
}

#[test]
fn bluetooth_first_use_attaches_stub_and_explicit_specs_win() {
    use raydo_services::module::{ModuleSpec, Profile, SessionModules};
    use raydo_services::modules::bluetooth::{
        BLUETOOTH_DESCRIPTOR, MANAGER_DESCRIPTOR, SERVICE_NAMES,
    };

    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    assert_eq!(
        session.registry().profile("hw.bluetooth"),
        Some(Profile::Off)
    );
    for name in SERVICE_NAMES {
        assert!(session.host().has_service_lookup_hook(name));
    }
    let manager = session
        .host_mut()
        .check_service("bluetooth_manager")
        .expect("lookup")
        .expect("first use attaches bluetooth");
    assert_eq!(
        session.host().descriptor_of(manager),
        Some(MANAGER_DESCRIPTOR)
    );
    assert_eq!(
        session.registry().profile("hw.bluetooth"),
        Some(Profile::Stub)
    );
    for name in SERVICE_NAMES {
        assert!(!session.host().has_service_lookup_hook(name));
        let binder = session
            .host_mut()
            .check_service(name)
            .expect("lookup")
            .expect("registered");
        let expected = if name == "bluetooth_manager" {
            MANAGER_DESCRIPTOR
        } else {
            BLUETOOTH_DESCRIPTOR
        };
        assert_eq!(session.host().descriptor_of(binder), Some(expected));
    }
    let row = session
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row["id"].as_str() == Some("hw.bluetooth"))
        .expect("row");
    assert_eq!(row["profile"], "stub");
    assert_eq!(row["auto"], "first bluetooth service lookup");

    let mut explicit_off = SessionModules::new();
    explicit_off
        .attach(&[ModuleSpec::new("hw.bluetooth", Profile::Off)])
        .expect("attach off");
    assert_eq!(
        explicit_off.registry().profile("hw.bluetooth"),
        Some(Profile::Off)
    );
    for name in SERVICE_NAMES {
        assert!(!explicit_off.host().has_service_lookup_hook(name));
        assert!(explicit_off
            .host_mut()
            .check_service(name)
            .expect("lookup")
            .is_none());
    }

    let mut explicit_stub = SessionModules::new();
    explicit_stub
        .attach(&[ModuleSpec::new("hw.bluetooth", Profile::Stub)])
        .expect("attach stub");
    assert_eq!(
        explicit_stub.registry().profile("hw.bluetooth"),
        Some(Profile::Stub)
    );
    for name in SERVICE_NAMES {
        assert!(!explicit_stub.host().has_service_lookup_hook(name));
    }
    let row = explicit_stub
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row["id"].as_str() == Some("hw.bluetooth"))
        .expect("row");
    assert!(row["auto"].is_null());
}

#[test]
fn telephony_first_use_publishes_no_sim_and_explicit_specs_win() {
    use raydo_services::module::{ModuleSpec, Profile, SessionModules};
    use raydo_services::modules::telephony::{REGISTRY_DESCRIPTOR, SERVICE_NAMES};

    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    assert_eq!(session.registry().profile("net.telephony"), Some(Profile::Off));
    for name in SERVICE_NAMES {
        assert!(session.host().has_service_lookup_hook(name));
    }
    let registry = session
        .host_mut()
        .check_service("telephony.registry")
        .expect("lookup")
        .expect("first use attaches telephony");
    assert_eq!(session.host().descriptor_of(registry), Some(REGISTRY_DESCRIPTOR));
    assert_eq!(session.registry().profile("net.telephony"), Some(Profile::Stub));
    for name in SERVICE_NAMES {
        assert!(!session.host().has_service_lookup_hook(name));
        assert!(session
            .host_mut()
            .check_service(name)
            .expect("lookup")
            .is_some());
    }
    let state = session
        .control("net.telephony", "state", &serde_json::Value::Null)
        .expect("state");
    assert_eq!(state["sim_state"], 1);
    assert_eq!(state["icc_present"], false);
    assert!(state["line1"].is_null());
    assert_eq!(state["network_type"], 0);
    let rows = session.registry().verdict_modules();
    let row = rows
        .iter()
        .find(|row| row["id"].as_str() == Some("net.telephony"))
        .expect("row");
    assert_eq!(row["profile"], "stub");
    assert_eq!(row["auto"], "first telephony service lookup");

    let mut explicit_off = SessionModules::new();
    explicit_off
        .attach(&[ModuleSpec::new("net.telephony", Profile::Off)])
        .expect("attach off");
    assert_eq!(explicit_off.registry().profile("net.telephony"), Some(Profile::Off));
    for name in SERVICE_NAMES {
        assert!(!explicit_off.host().has_service_lookup_hook(name));
        assert!(explicit_off
            .host_mut()
            .check_service(name)
            .expect("lookup")
            .is_none());
    }

    let mut explicit_stub = SessionModules::new();
    explicit_stub
        .attach(&[ModuleSpec::new("net.telephony", Profile::Stub)])
        .expect("attach stub");
    assert_eq!(explicit_stub.registry().profile("net.telephony"), Some(Profile::Stub));
    for name in SERVICE_NAMES {
        assert!(!explicit_stub.host().has_service_lookup_hook(name));
    }
    let row = explicit_stub
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row["id"].as_str() == Some("net.telephony"))
        .expect("row");
    assert!(row["auto"].is_null());
}

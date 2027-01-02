use raydo_parcel::{BinderId, Parcel};
use raydo_services::module::{
    self, missing_system_apk, AospReaction, ModuleConfig, ModuleRegistry, ModuleSpec, Profile,
    TOMBSTONES,
};
use raydo_services::{ServiceError, ServiceHost};

fn transact(host: &mut ServiceHost, name: &str, code: u32, mut data: Parcel) -> Parcel {
    let binder = host
        .check_service(name)
        .expect("lookup")
        .unwrap_or_else(|| panic!("{name} did not resolve"));
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("{name} code {code} failed: {error}"));
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    reply
}

fn empty_request(host: &mut ServiceHost, name: &str) -> Parcel {
    let binder = host.check_service(name).unwrap().unwrap();
    let descriptor = host.descriptor_of(binder).unwrap().to_string();
    let mut data = Parcel::new();
    data.write_interface_token(&descriptor).expect("token");
    data
}

fn host_with_off_nodes() -> ServiceHost {
    let mut host = ServiceHost::new();
    let _registry = module::install_standard(&mut host);
    host
}

#[test]
fn detached_biometric_serves_no_hardware_for_auth_and_fingerprint() {
    let mut host = host_with_off_nodes();
    let data = empty_request(&mut host, "auth");
    let mut reply = transact(&mut host, "auth", 6, data);
    assert_eq!(reply.read_int32().unwrap(), 12, "BIOMETRIC_ERROR_NO_HARDWARE");

    let data = empty_request(&mut host, "auth");
    let mut reply = transact(&mut host, "auth", 7, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "hasEnrolledBiometrics false");

    let data = empty_request(&mut host, "auth");
    let mut reply = transact(&mut host, "auth", 10, data);
    assert_eq!(
        reply.read_int64_array().unwrap(),
        Some(Vec::<i64>::new()),
        "getAuthenticatorIds empty"
    );

    let receiver = (1u64 << 32) | 91;
    let mut data = empty_request(&mut host, "auth");
    data.write_strong_binder(BinderId((1u64 << 32) | 92));
    data.write_int64(17);
    data.write_int32(0);
    data.write_strong_binder(BinderId(receiver));
    data.write_string16("dev.acos.fixtures.tailprobe").unwrap();
    let mut reply = transact(&mut host, "auth", 4, data);
    assert!(reply.read_int64().unwrap() >= 1, "authenticate returns an id");
    let deliveries = host.take_deliveries();
    let delivery = deliveries
        .iter()
        .find(|delivery| delivery.target.0 == receiver)
        .expect("onError delivered to the receiver");
    assert_eq!(delivery.code, 3, "onError");
    let mut payload = delivery.data.clone();
    payload.set_data_position(0);
    payload
        .enforce_interface("android.hardware.biometrics.IBiometricServiceReceiver")
        .unwrap();
    assert_eq!(payload.read_int32().unwrap(), 2, "TYPE_FINGERPRINT");
    assert_eq!(payload.read_int32().unwrap(), 12, "BIOMETRIC_ERROR_NO_HARDWARE");
    assert_eq!(payload.read_int32().unwrap(), 0, "vendor code");

    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 18, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isHardwareDetected legacy false");
    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 19, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isHardwareDetected false");
    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 22, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "hasEnrolledFingerprints legacy false");
    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 23, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "hasEnrolledFingerprints false");
    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 29, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isClientActive false");
    for code in [3u32, 17] {
        let data = empty_request(&mut host, "fingerprint");
        let mut reply = transact(&mut host, "fingerprint", code, data);
        assert_eq!(reply.read_int32().unwrap(), 0, "empty typed list at {code}");
    }
    let fp_receiver = (1u64 << 32) | 93;
    let mut data = empty_request(&mut host, "fingerprint");
    data.write_strong_binder(BinderId((1u64 << 32) | 94));
    data.write_int64(9);
    data.write_strong_binder(BinderId(fp_receiver));
    data.write_int32(0);
    let mut reply = transact(&mut host, "fingerprint", 5, data);
    assert_eq!(reply.read_int64().unwrap(), 0, "authenticate request id");
    let deliveries = host.take_deliveries();
    let delivery = deliveries
        .iter()
        .find(|delivery| delivery.target.0 == fp_receiver)
        .expect("fingerprint authenticate delivers onError to its receiver");
    assert_eq!(
        delivery.interface,
        "android.hardware.fingerprint.IFingerprintServiceReceiver"
    );
    assert_eq!(delivery.code, 6, "onError");
    let mut payload = delivery.data.clone();
    payload.set_data_position(0);
    payload
        .enforce_interface("android.hardware.fingerprint.IFingerprintServiceReceiver")
        .unwrap();
    assert_eq!(payload.read_int32().unwrap(), 12, "FINGERPRINT_ERROR_HW_NOT_PRESENT");
    assert_eq!(payload.read_int32().unwrap(), 0, "vendor code");
    for code in [4u32, 6, 12, 26] {
        let data = empty_request(&mut host, "fingerprint");
        let mut reply = transact(&mut host, "fingerprint", code, data);
        if matches!(code, 6 | 12 | 26) {
            assert_eq!(reply.read_int64().unwrap(), 0, "long answer at {code}");
        } else {
            assert_eq!(reply.read_int32().unwrap(), 0, "null sensor at {code}");
        }
    }
    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 24, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "lockout mode 0");
    for code in [1u32, 7, 8, 9, 10, 11, 13, 14, 15, 16, 20, 21, 25, 27, 28, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42] {
        let data = empty_request(&mut host, "fingerprint");
        let mut reply = transact(&mut host, "fingerprint", code, data);
        if code == 1 {
            assert!(reply.read_strong_binder().unwrap().is_none(), "null test session");
        } else {
            assert!(reply.read_int32().is_err(), "code {code} is a void no-op");
        }
    }
}

#[test]
fn failed_hot_attach_restores_the_off_node_and_off_modules_report_hardware_reasons() {
    let mut host = ServiceHost::new();
    let mut registry = module::install_standard(&mut host);
    let reports = registry.reports();
    for (id, needle) in [
        ("hw.biometric", "no fingerprint/biometric hardware"),
        ("hw.camera", "no camera hardware"),
        ("hw.usb", "no USB hardware"),
    ] {
        let report = reports
            .iter()
            .find(|report| report.id == id)
            .expect("module report");
        assert!(!report.attached);
        let reason = report.reason.as_deref().unwrap_or_default();
        assert!(
            reason.contains(needle),
            "{id} off report must name the missing hardware: {reason}"
        );
    }

    let bad_config = ModuleConfig::from_json(
        "hw.biometric",
        &serde_json::json!({"can_authenticate": "bogus"}),
    )
    .expect("config object parses");
    let error = registry
        .attach(&mut host, "hw.biometric", Profile::Scripted, &bad_config)
        .expect_err("invalid biometric config fails attach");
    assert!(matches!(error, ServiceError::ModuleRejected { .. }));

    let data = empty_request(&mut host, "auth");
    let mut reply = transact(&mut host, "auth", 6, data);
    assert_eq!(reply.read_int32().unwrap(), 12, "auth off node restored");

    let data = empty_request(&mut host, "fingerprint");
    let mut reply = transact(&mut host, "fingerprint", 18, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "fingerprint off node restored");

    let receiver = (1u64 << 32) | 95;
    let mut data = empty_request(&mut host, "fingerprint");
    data.write_strong_binder(BinderId((1u64 << 32) | 96));
    data.write_int64(1);
    data.write_strong_binder(BinderId(receiver));
    data.write_int32(0);
    let mut reply = transact(&mut host, "fingerprint", 5, data);
    assert_eq!(reply.read_int64().unwrap(), 0);
    let deliveries = host.take_deliveries();
    assert!(deliveries.iter().any(|delivery| {
        delivery.target.0 == receiver
            && delivery.code == 6
            && delivery.interface == "android.hardware.fingerprint.IFingerprintServiceReceiver"
    }));
}

#[test]
fn detached_usb_and_midi_serve_the_no_hardware_manager_state() {
    let mut host = host_with_off_nodes();
    let data = empty_request(&mut host, "usb");
    let mut reply = transact(&mut host, "usb", 1, data);
    let bundle = raydo_services::parcelable::read_bundle(&mut reply)
        .expect("bundle parse")
        .expect("non-null bundle");
    assert!(bundle.is_empty(), "empty device list");
    for code in [2u32, 3, 4, 36, 38, 13, 14, 15, 16, 21, 23, 33, 27, 28, 35, 37, 39, 44] {
        let data = empty_request(&mut host, "usb");
        let mut reply = transact(&mut host, "usb", code, data);
        assert_eq!(reply.read_int32().unwrap(), 0, "zero answer at usb code {code}");
    }
    for code in [26u32, 30] {
        let data = empty_request(&mut host, "usb");
        let mut reply = transact(&mut host, "usb", code, data);
        assert_eq!(reply.read_int64().unwrap(), 0, "zero long at usb code {code}");
    }
    for code in [5u32, 6, 7, 8, 9, 10, 11, 12, 17, 18, 19, 20, 22, 24, 25, 29, 31, 32, 34, 40, 41, 42, 43] {
        let data = empty_request(&mut host, "usb");
        let mut reply = transact(&mut host, "usb", code, data);
        assert!(reply.read_int32().is_err(), "usb code {code} is a void no-op");
    }
    for code in [1u32, 2] {
        let data = empty_request(&mut host, "midi");
        let mut reply = transact(&mut host, "midi", code, data);
        assert_eq!(reply.read_int32().unwrap(), 0, "empty MIDI device array at {code}");
    }
    for code in [8u32, 10, 11] {
        let data = empty_request(&mut host, "midi");
        let mut reply = transact(&mut host, "midi", code, data);
        assert_eq!(reply.read_int32().unwrap(), 0, "null MIDI object at {code}");
    }
    for code in [3u32, 4, 5, 6, 7, 9, 12, 13] {
        let data = empty_request(&mut host, "midi");
        let mut reply = transact(&mut host, "midi", code, data);
        assert!(reply.read_int32().is_err(), "midi code {code} is a void no-op");
    }
}

#[test]
fn attached_stub_and_scripted_modules_keep_their_profiles() {
    let mut host = ServiceHost::standard();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "hw.usb", Profile::Stub, &ModuleConfig::default())
        .expect("usb stub attaches");
    let data = empty_request(&mut host, "usb");
    let mut reply = transact(&mut host, "usb", 1, data);
    assert!(reply.read_int32().unwrap() == 0);
    let data = empty_request(&mut host, "usb");
    let mut reply = transact(&mut host, "usb", 26, data);
    assert_eq!(reply.read_int64().unwrap(), 0);
    let error = registry
        .attach(&mut host, "hw.midi", Profile::Stub, &ModuleConfig::default())
        .expect_err("midi has no stub profile");
    assert!(matches!(error, ServiceError::ModuleRejected { .. }));
    for name in ["usb", "midi", "auth", "fingerprint", "media.camera"] {
        let row = TOMBSTONES
            .iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert_eq!(row.reaction, AospReaction::OffNode, "{name}");
    }
}

#[test]
fn missing_system_apk_names_the_module_file_and_staging_hint() {
    let mut permissions = ModuleSpec::new("system.permissions", Profile::Real);
    permissions.config = ModuleConfig::from_json(
        "system.permissions",
        &serde_json::json!({"apk": "/nonexistent/permissioncontroller.apk"}),
    )
    .expect("config");
    let missing = missing_system_apk(&[permissions]).expect("missing controller apk");
    assert_eq!(missing.module, "system.permissions");
    assert_eq!(missing.app, "com.android.permissioncontroller");
    assert_eq!(missing.path, std::path::PathBuf::from("/nonexistent/permissioncontroller.apk"));
    assert!(missing.staging.contains("RAYDO_PERMISSION_CONTROLLER_APK"));
    assert!(missing.staging.contains("permissioncontroller"));

    let mut webview = ModuleSpec::new("webview", Profile::Real);
    webview.config = ModuleConfig::from_json(
        "webview",
        &serde_json::json!({"provider_apk": "/nonexistent/webview-provider.apk"}),
    )
    .expect("config");
    let missing = missing_system_apk(&[webview]).expect("missing provider apk");
    assert_eq!(missing.module, "webview");
    assert_eq!(missing.app, "com.android.webview");
    assert_eq!(missing.path, std::path::PathBuf::from("/nonexistent/webview-provider.apk"));
    assert!(missing.staging.contains("RAYDO_WEBVIEW_PROVIDER_APK"));
    assert!(missing.staging.contains("webview-provider"));

    assert!(missing_system_apk(&[ModuleSpec::new("system.permissions", Profile::Off)]).is_none());
}

#[test]
fn auto_attach_reason_is_reported_in_launch_rows_and_status() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    let mut spec = ModuleSpec::new("system.permissions", Profile::Real);
    spec.auto = Some("manifest declares android.permission.CAMERA".to_string());
    assert_eq!(
        spec.to_json()["auto"],
        serde_json::json!("manifest declares android.permission.CAMERA")
    );
    assert!(
        ModuleSpec::from_json(&spec.to_json()).is_err(),
        "auto is launcher output, not caller input"
    );
    registry
        .attach_session(&mut host, std::slice::from_ref(&spec))
        .expect("attach session");
    let rows = registry.verdict_modules();
    let row = rows
        .iter()
        .find(|row| row["id"] == "system.permissions")
        .expect("permissions row");
    assert_eq!(row["auto"], "manifest declares android.permission.CAMERA");
    let status = registry.status_json();
    let module = status["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "system.permissions")
        .unwrap();
    assert_eq!(module["auto"], "manifest declares android.permission.CAMERA");
    let mut explicit_off = spec.clone();
    explicit_off.profile = Profile::Off;
    explicit_off.auto = None;
    let mut host2 = ServiceHost::new();
    let mut registry2 = ModuleRegistry::standard();
    registry2
        .attach_session(&mut host2, &[explicit_off])
        .expect("attach off");
    let rows = registry2.verdict_modules();
    let row = rows
        .iter()
        .find(|row| row["id"] == "system.permissions")
        .unwrap();
    assert!(row["auto"].is_null());
    assert_eq!(row["state"], "off");
}

#[test]
fn skipped_auto_attach_reports_reason_on_off_row() {
    let reason = "dex references android.webkit.WebView; auto-attach skipped: system APK \
                  com.android.webview is missing";
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    let mut spec = ModuleSpec::new("webview", Profile::Off);
    spec.auto = Some(reason.to_string());
    registry
        .attach_session(&mut host, &[spec])
        .expect("attach session");
    let rows = registry.verdict_modules();
    let row = rows
        .iter()
        .find(|row| row["id"] == "webview")
        .expect("webview row");
    assert_eq!(row["profile"], "off");
    assert_eq!(row["state"], "off");
    assert_eq!(row["auto"], reason);
    let status = registry.status_json();
    let module = status["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "webview")
        .unwrap();
    assert_eq!(module["profile"], "off");
    assert_eq!(module["attached"], false);
    assert_eq!(module["auto"], reason);
}

#[test]
fn detached_usb_off_node_answers_boolean_and_void_codes_with_the_right_wire_shape() {
    let mut host = host_with_off_nodes();
    for code in [39u32, 44] {
        let data = empty_request(&mut host, "usb");
        let mut reply = transact(&mut host, "usb", code, data);
        assert_eq!(reply.read_int32().unwrap(), 0, "boolean false for code {code}");
        assert!(
            reply.read_int32().is_err(),
            "boolean code {code} must write exactly one int32"
        );
    }
    let data = empty_request(&mut host, "usb");
    let mut reply = transact(&mut host, "usb", 43, data);
    assert!(
        reply.read_int32().is_err(),
        "void setUsbDeviceConnectionHandler writes no int32"
    );
}

#[test]
fn detached_role_serves_the_no_role_holder_state() {
    let mut host = host_with_off_nodes();
    let mut data = empty_request(&mut host, "role");
    data.write_string16("android.app.role.ROLE_SMS").unwrap();
    data.write_string16("dev.acos.fixtures.roleprobe").unwrap();
    let mut reply = transact(&mut host, "role", 2, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isRoleHeld false");

    let mut data = empty_request(&mut host, "role");
    data.write_string16("android.app.role.ROLE_SMS").unwrap();
    let mut reply = transact(&mut host, "role", 1, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isRoleAvailable false");

    let mut data = empty_request(&mut host, "role");
    data.write_string16("android.app.role.ROLE_SMS").unwrap();
    data.write_int32(0);
    let mut reply = transact(&mut host, "role", 3, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getRoleHoldersAsUser empty");

    let mut data = empty_request(&mut host, "role");
    data.write_int32(0);
    let mut reply = transact(&mut host, "role", 19, data);
    assert_eq!(reply.read_string16().unwrap(), None, "getSmsRoleHolder null");

    let mut data = empty_request(&mut host, "role");
    data.write_int32(0);
    let mut reply = transact(&mut host, "role", 17, data);
    assert_eq!(reply.read_string16().unwrap(), None, "getBrowserRoleHolder null");

    let mut data = empty_request(&mut host, "role");
    data.write_string16("android.app.role.ROLE_DIALER").unwrap();
    data.write_int32(0);
    let mut reply = transact(&mut host, "role", 7, data);
    assert_eq!(reply.read_string16().unwrap(), None, "getDefaultApplicationAsUser null");

    let mut data = empty_request(&mut host, "role");
    data.write_string16("dev.acos.fixtures.roleprobe").unwrap();
    let mut reply = transact(&mut host, "role", 16, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getHeldRolesFromController empty");

    let data = empty_request(&mut host, "role");
    let mut reply = transact(&mut host, "role", 11, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isBypassingRoleQualification false");

    let mut data = empty_request(&mut host, "role");
    data.write_strong_binder(BinderId((1u64 << 32) | 97));
    data.write_int32(0);
    let mut reply = transact(&mut host, "role", 9, data);
    assert!(reply.read_int32().is_err(), "listener registration is void");

    let binder = host.check_service("role").unwrap().unwrap();
    let mut data = empty_request(&mut host, "role");
    data.write_bool(true);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let error = host
        .transact(binder, 12, &mut data, &mut reply, 0)
        .expect_err("setBypassingRoleQualification is refused");
    assert!(matches!(error, ServiceError::UnsupportedAndroidApi { .. }));
}

#[test]
fn detached_dpm_serves_the_no_admin_no_owner_state() {
    let mut host = host_with_off_nodes();

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 64, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isAdminActive false");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 65, data);
    assert_eq!(reply.read_int32().unwrap(), -1, "getActiveAdmins null");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 51, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getStorageEncryptionStatus unsupported");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 66, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "packageHasActiveAdmins false");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 70, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "hasGrantedPolicy false");

    let data = empty_request(&mut host, "device_policy");
    let mut reply = transact(&mut host, "device_policy", 80, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "hasDeviceOwner false");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_bool(false);
    let mut reply = transact(&mut host, "device_policy", 79, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getDeviceOwnerComponent null");

    let data = empty_request(&mut host, "device_policy");
    let mut reply = transact(&mut host, "device_policy", 83, data);
    assert_eq!(reply.read_int32().unwrap(), -10000, "getDeviceOwnerUserId USER_NULL");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 85, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getProfileOwnerAsUser null");

    let data = empty_request(&mut host, "device_policy");
    let mut reply = transact(&mut host, "device_policy", 92, data);
    assert_eq!(reply.read_int32().unwrap(), 1, "hasUserSetupCompleted true");

    let data = empty_request(&mut host, "device_policy");
    let mut reply = transact(&mut host, "device_policy", 275, data);
    assert_eq!(reply.read_int32().unwrap(), 1, "isDeviceProvisioned true");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 47, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getGlobalProxyAdmin null");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_int32(0);
    data.write_bool(false);
    let mut reply = transact(&mut host, "device_policy", 22, data);
    assert_eq!(reply.read_int64().unwrap(), 0, "getPasswordExpiration 0");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_int32(0);
    data.write_bool(false);
    let mut reply = transact(&mut host, "device_policy", 62, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getKeyguardDisabledFeatures 0");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    let mut reply = transact(&mut host, "device_policy", 176, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getLockTaskPackages empty");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    let mut reply = transact(&mut host, "device_policy", 177, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isLockTaskPermitted false");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    let mut reply = transact(&mut host, "device_policy", 179, data);
    assert_eq!(reply.read_int32().unwrap(), 16, "getLockTaskFeatures default global actions");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 255, data);
    assert_eq!(reply.read_int32().unwrap(), -16746133, "getOrganizationColor default");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 261, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "getUserProvisioningState unmanaged");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    let mut reply = transact(&mut host, "device_policy", 127, data);
    assert_eq!(reply.read_int32().unwrap(), 1, "getApplicationRestrictions bundle present");
    let bundle = raydo_services::parcelable::read_bundle(&mut reply)
        .expect("bundle parse")
        .expect("non-null bundle");
    assert!(bundle.is_empty(), "empty restrictions");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 140, data);
    assert_eq!(reply.read_int32().unwrap(), -1, "getPermittedAccessibilityServices null");

    let mut data = empty_request(&mut host, "device_policy");
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.dpmprobe").unwrap();
    data.write_int32(0);
    let mut reply = transact(&mut host, "device_policy", 142, data);
    assert_eq!(reply.read_int32().unwrap(), 0, "isAccessibilityServicePermittedByAdmin false");

    let binder = host.check_service("device_policy").unwrap().unwrap();
    let mut data = empty_request(&mut host, "device_policy");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let error = host
        .transact(binder, 63, &mut data, &mut reply, 0)
        .expect_err("setActiveAdmin is refused");
    assert!(matches!(error, ServiceError::UnsupportedAndroidApi { .. }));
}

use std::sync::{Arc, Mutex};

use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::host::{ServiceObject, Wiring};

#[test]
fn get_device_configuration_info_returns_configured_gles_version() {
    let state = Arc::new(Mutex::new(AtmsState::new()));
    let mut service = AtmsService::new(
        AtmsInterface::ActivityTaskManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let method = raydo_aidl::lookup_by_name(
        "android.app.IActivityTaskManager",
        "getDeviceConfigurationInfo",
    )
    .expect("getDeviceConfigurationInfo in AIDL table")
    .clone();

    let reply = service
        .call("android.app.IActivityTaskManager", &method, &[])
        .expect("default call succeeds")
        .reply;
    let fields = reply[0]
        .as_parcelable()
        .and_then(|p| p.fields())
        .expect("ConfigurationInfo fields");
    assert_eq!(fields.len(), 5);
    assert_eq!(fields[4].as_int(), Some(0x0003_0000));

    service.set_gl_es_version(0);
    let reply = service
        .call("android.app.IActivityTaskManager", &method, &[])
        .expect("zero gles call succeeds")
        .reply;
    let fields = reply[0]
        .as_parcelable()
        .and_then(|p| p.fields())
        .expect("ConfigurationInfo fields");
    assert_eq!(fields[4].as_int(), Some(0));
}

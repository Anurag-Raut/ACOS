use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_services::client_transaction::process_configuration_with_ui_mode;
use raydo_services::declared::{
    ui_mode_for_night_mode, UiModeService, UiModeState, MODE_NIGHT_NO, MODE_NIGHT_YES,
    UI_MODE_NIGHT_YES, UI_MODE_TYPE_NORMAL,
};
use raydo_services::error::ServiceError;
use raydo_services::host::ServiceObject;
use raydo_services::value::{Parcelable, Value};
use raydo_services::wms::WmsState;

const IFACE: &str = "android.app.IUiModeManager";

fn method(name: &str) -> MethodInfo {
    MethodInfo {
        name: name.to_string(),
        signature: String::new(),
        return_type: "I".to_string(),
        code: 1,
        oneway: false,
        args: Vec::new(),
        reply: Vec::new(),
        incomplete: None,
    }
}

#[test]
fn night_mode_get_and_set_round_trip() {
    let mut service = UiModeService::new(Arc::new(Mutex::new(UiModeState::new())));
    let initial = service
        .call(IFACE, &method("getNightMode"), &[])
        .expect("getNightMode");
    assert_eq!(initial.reply, vec![Value::Int(MODE_NIGHT_NO)]);
    service
        .call(IFACE, &method("setNightMode"), &[Value::Int(MODE_NIGHT_YES)])
        .expect("setNightMode");
    let after = service
        .call(IFACE, &method("getNightMode"), &[])
        .expect("getNightMode");
    assert_eq!(after.reply, vec![Value::Int(MODE_NIGHT_YES)]);
    let activated = service
        .call(IFACE, &method("setNightModeActivated"), &[Value::Bool(false)])
        .expect("setNightModeActivated");
    assert_eq!(activated.reply, vec![Value::Bool(true)]);
    let final_mode = service
        .call(IFACE, &method("getNightMode"), &[])
        .expect("getNightMode");
    assert_eq!(final_mode.reply, vec![Value::Int(MODE_NIGHT_NO)]);
}

#[test]
fn unknown_night_mode_is_an_android_illegal_argument() {
    let mut service = UiModeService::new(Arc::new(Mutex::new(UiModeState::new())));
    let error = service
        .call(IFACE, &method("setNightMode"), &[Value::Int(99)])
        .expect_err("unknown mode must be refused");
    assert!(error.to_string().contains("Unknown mode: 99"));
    assert_eq!(error.exception_code(), raydo_services::exception::EX_ILLEGAL_ARGUMENT);
    assert!(matches!(error, ServiceError::Android { .. }));
}

#[test]
fn set_night_mode_updates_the_wms_configuration() {
    let wms = Arc::new(Mutex::new(WmsState::new()));
    assert_eq!(wms.lock().unwrap().wm.merged_configuration().global.ui_mode, 0x11);
    let mut service = UiModeService::new(Arc::new(Mutex::new(UiModeState::new())))
        .with_wms(Arc::clone(&wms));
    service
        .call(IFACE, &method("setNightMode"), &[Value::Int(MODE_NIGHT_YES)])
        .expect("setNightMode");
    assert_eq!(wms.lock().unwrap().wm.merged_configuration().global.ui_mode, 0x21);
}

#[test]
fn night_mode_propagates_into_configuration_ui_mode() {
    assert_eq!(
        ui_mode_for_night_mode(MODE_NIGHT_YES),
        UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES
    );
    assert_eq!(
        ui_mode_for_night_mode(MODE_NIGHT_NO),
        UI_MODE_TYPE_NORMAL | raydo_services::declared::UI_MODE_NIGHT_NO
    );
    let config = process_configuration_with_ui_mode(ui_mode_for_night_mode(MODE_NIGHT_YES));
    let bytes = raydo_services::client_transaction::encode(&config).expect("encode");
    let Parcelable::Ordered { values, .. } =
        raydo_services::client_transaction::decode(
            raydo_services::client_transaction::CONFIGURATION,
            &bytes,
        )
        .expect("decode")
    else {
        panic!("not a Configuration");
    };
    assert_eq!(values[14], Value::Int(UI_MODE_TYPE_NORMAL | UI_MODE_NIGHT_YES));
}

#[test]
fn set_application_night_mode_updates_per_uid_mode_and_wms() {
    let state = Arc::new(Mutex::new(UiModeState::new()));
    let wms = Arc::new(Mutex::new(WmsState::new()));
    let mut service = UiModeService::new(Arc::clone(&state)).with_wms(Arc::clone(&wms));

    raydo_parcel::push_calling_identity(10_042, 4242);
    service
        .call(IFACE, &method("setApplicationNightMode"), &[Value::Int(MODE_NIGHT_YES)])
        .expect("setApplicationNightMode YES");
    raydo_parcel::clear_calling_identity();

    assert_eq!(state.lock().unwrap().ui_mode_for_uid(10_042), 0x21);
    assert_eq!(state.lock().unwrap().ui_mode_for_uid(10_099), 0x11);
    assert_eq!(wms.lock().unwrap().wm.merged_configuration().global.ui_mode, 0x21);
    assert_eq!(
        state.lock().unwrap().take_pending_app_ui_mode(),
        Some((10_042, 0x21))
    );

    raydo_parcel::push_calling_identity(10_042, 4242);
    service
        .call(
            IFACE,
            &method("setApplicationNightMode"),
            &[Value::Int(raydo_services::declared::MODE_NIGHT_AUTO)],
        )
        .expect("setApplicationNightMode AUTO");
    raydo_parcel::clear_calling_identity();

    assert_eq!(state.lock().unwrap().ui_mode_for_uid(10_042), 0x11);
    assert_eq!(wms.lock().unwrap().wm.merged_configuration().global.ui_mode, 0x11);

    let err = service
        .call(IFACE, &method("setApplicationNightMode"), &[Value::Int(99)])
        .expect_err("invalid mode");
    assert_eq!(err.exception_code(), raydo_services::exception::EX_ILLEGAL_ARGUMENT);
}

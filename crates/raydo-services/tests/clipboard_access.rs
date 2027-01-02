//! Clipboard read gating, listener gating and DeviceConfig auto-clear.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;
use raydo_services::atms::AtmsState;
use raydo_services::clipboard::{ClipboardService, ClipboardState};
use raydo_services::host::ServiceObject;
use raydo_services::permissions::PermissionStore;
use raydo_services::provider::SettingsState;
use raydo_services::value::Value;

const DESCRIPTOR: &str = "android.content.IClipboard";
const PACKAGE: &str = "dev.raydo.app";
const UID: u32 = 10_123;
const OTHER_UID: u32 = 10_124;
const REAL_CLIP_DATA: &str =
    "01000000ffffffff010000000a00000074006500780074002f0070006c00610069006e00\
00000000ffffffff00000000000000000000000001000000000000000000000001000000\
01000000100000005368617265642066726f6d2041434f5300000000ffffffff00000000\
000000000000000000000000";

fn hex_bytes(hex: &str) -> Vec<u8> {
    let cleaned: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    (0..cleaned.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).expect("hex"))
        .collect()
}

fn code(method: &str) -> u32 {
    raydo_aidl::lookup_by_name(DESCRIPTOR, method)
        .unwrap_or_else(|| panic!("{method} is in the AIDL table"))
        .code
}

fn caller_tail(parcel: &mut Parcel, package: &str) {
    parcel.write_string16(package).unwrap();
    parcel.write_string16_opt(None).unwrap();
    parcel.write_int32(0);
    parcel.write_int32(0);
}

fn request_set(package: &str) -> Parcel {
    let mut p = Parcel::new();
    p.write_int32(1);
    p.write_raw_bytes(&hex_bytes(REAL_CLIP_DATA));
    caller_tail(&mut p, package);
    p.set_data_position(0);
    p
}

fn request_plain(package: &str) -> Parcel {
    let mut p = Parcel::new();
    caller_tail(&mut p, package);
    p.set_data_position(0);
    p
}

/// Build an ATMS state whose focused process owns `focused_uid`.
fn atms_focused_on(focused_uid: i32) -> Arc<Mutex<AtmsState>> {
    let mut atms = AtmsState::new();
    atms.process_started(0, PACKAGE, UID as i32, 100);
    atms.process_started(1, "com.raydo.launcher", OTHER_UID as i32, 101);
    let (tag, token, class) = if focused_uid == OTHER_UID as i32 {
        (1u32, 0x11u64, "com.raydo.launcher.Home")
    } else {
        (0u32, 0x12u64, "dev.raydo.app.Main")
    };
    let token = (token & 0xffff_ffff) | (u64::from(tag) << 34);
    atms.ensure_activity(token, class);
    atms.activity_resumed(token, true).expect("resume activity");
    Arc::new(Mutex::new(atms))
}

fn build_service(
    atms: Arc<Mutex<AtmsState>>,
    permissions: Arc<Mutex<PermissionStore>>,
    settings: Arc<Mutex<SettingsState>>,
) -> (ClipboardService, Arc<Mutex<ClipboardState>>) {
    let state = Arc::new(Mutex::new(ClipboardState::new()));
    (
        ClipboardService::new(Arc::clone(&state))
            .with_atms(atms)
            .with_permissions(permissions)
            .with_settings(settings),
        state,
    )
}

fn with_identity<T>(uid: u32, run: impl FnOnce() -> T) -> T {
    raydo_parcel::push_calling_identity(uid, 200);
    let out = run();
    let _ = raydo_parcel::registry::pop_calling_identity();
    out
}

fn raw_set(service: &mut ClipboardService, package: &str) {
    let mut reply = Parcel::new();
    service
        .raw_transact(
            DESCRIPTOR,
            code("setPrimaryClip"),
            &mut request_set(package),
            &mut reply,
        )
        .expect("setPrimaryClip");
}

fn raw_get_present(service: &mut ClipboardService, package: &str, method: &str) -> bool {
    let mut reply = Parcel::new();
    service
        .raw_transact(
            DESCRIPTOR,
            code(method),
            &mut request_plain(package),
            &mut reply,
        )
        .expect(method);
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    reply.read_int32().expect("object present") != 0
}

fn call_reply(service: &mut ClipboardService, name: &str, args: &[Value]) -> Vec<Value> {
    let method = raydo_aidl::lookup_by_name(DESCRIPTOR, name).expect(name);
    service.call(DESCRIPTOR, method, args).expect(name).reply
}

fn add_listener(service: &mut ClipboardService, listener: u64, uid: u32, package: &str) {
    with_identity(uid, || {
        call_reply(
            service,
            "addPrimaryClipChangedListener",
            &[
                Value::Binder(Some(BinderId(listener))),
                Value::Str(Some(package.to_string())),
                Value::Str(None),
                Value::Int(0),
                Value::Int(0),
            ],
        );
    });
}

#[test]
fn reads_are_denied_without_focus_permission_or_ime() {
    let atms = atms_focused_on(OTHER_UID as i32);
    let permissions = Arc::new(Mutex::new(PermissionStore::for_package(PACKAGE, &[])));
    let settings = Arc::new(Mutex::new(SettingsState::new()));
    let (mut service, state) = build_service(atms, permissions, settings);
    with_identity(UID, || {
        add_listener(&mut service, 0x77, UID, PACKAGE);
        raw_set(&mut service, PACKAGE);
        assert!(
            service.drain_raw_deliveries().is_empty(),
            "an unfocused listener must not get onPrimaryClipChanged"
        );
        assert!(state.lock().unwrap().has_primary_clip());
        assert!(!raw_get_present(&mut service, PACKAGE, "getPrimaryClip"));
        assert!(!raw_get_present(
            &mut service,
            PACKAGE,
            "getPrimaryClipDescription"
        ));
        let args = [
            Value::Str(Some(PACKAGE.to_string())),
            Value::Str(None),
            Value::Int(0),
            Value::Int(0),
        ];
        assert_eq!(call_reply(&mut service, "hasPrimaryClip", &args), vec![Value::Bool(false)]);
        assert_eq!(call_reply(&mut service, "hasClipboardText", &args), vec![Value::Bool(false)]);
        assert!(matches!(
            call_reply(&mut service, "getPrimaryClipDescription", &args).as_slice(),
            [Value::TypedObject(parcelable)] if *parcelable == raydo_services::value::Parcelable::Null
        ));
        assert!(matches!(
            call_reply(&mut service, "getPrimaryClipSource", &args).as_slice(),
            [Value::Str8(None)]
        ));
    });
}

#[test]
fn focus_permission_and_default_ime_each_grant_reads() {
    let args = [
        Value::Str(Some(PACKAGE.to_string())),
        Value::Str(None),
        Value::Int(0),
        Value::Int(0),
    ];

    // Focused uid.
    let atms = atms_focused_on(UID as i32);
    let permissions = Arc::new(Mutex::new(PermissionStore::for_package(PACKAGE, &[])));
    let settings = Arc::new(Mutex::new(SettingsState::new()));
    let (mut service, _state) = build_service(atms, permissions, settings);
    with_identity(UID, || {
        add_listener(&mut service, 0x11, UID, PACKAGE);
        raw_set(&mut service, PACKAGE);
        assert_eq!(service.drain_raw_deliveries().len(), 1, "focused listener notified");
        assert!(raw_get_present(&mut service, PACKAGE, "getPrimaryClip"));
        assert!(raw_get_present(&mut service, PACKAGE, "getPrimaryClipDescription"));
        assert_eq!(call_reply(&mut service, "hasPrimaryClip", &args), vec![Value::Bool(true)]);
    });

    // Background-read permission while another uid is focused.
    let atms = atms_focused_on(OTHER_UID as i32);
    let mut store = PermissionStore::for_package(PACKAGE, &[]);
    store.grant("android.permission.READ_CLIPBOARD_IN_BACKGROUND");
    let permissions = Arc::new(Mutex::new(store));
    let settings = Arc::new(Mutex::new(SettingsState::new()));
    let (mut service, _state) = build_service(atms, permissions, settings);
    with_identity(UID, || {
        raw_set(&mut service, PACKAGE);
        assert!(raw_get_present(&mut service, PACKAGE, "getPrimaryClip"));
        assert_eq!(call_reply(&mut service, "hasPrimaryClip", &args), vec![Value::Bool(true)]);
        assert_eq!(call_reply(&mut service, "hasClipboardText", &args), vec![Value::Bool(true)]);
    });

    // Default IME, no focus and no background permission.
    let atms = atms_focused_on(OTHER_UID as i32);
    let permissions = Arc::new(Mutex::new(PermissionStore::for_package("dev.raydo.ime", &[])));
    let mut settings_state = SettingsState::new();
    settings_state.put(
        raydo_services::provider::Namespace::Secure,
        "default_input_method",
        "dev.raydo.ime/.Ime",
    );
    let settings = Arc::new(Mutex::new(settings_state));
    let (mut service, _state) = build_service(atms, permissions, settings);
    with_identity(UID, || raw_set(&mut service, PACKAGE));
    with_identity(10_125, || {
        assert!(raw_get_present(&mut service, "dev.raydo.ime", "getPrimaryClip"));
        let ime_args = [
            Value::Str(Some("dev.raydo.ime".to_string())),
            Value::Str(None),
            Value::Int(0),
            Value::Int(0),
        ];
        assert_eq!(
            call_reply(&mut service, "hasPrimaryClip", &ime_args),
            vec![Value::Bool(true)]
        );
    });
}

#[test]
fn auto_clear_expires_notifies_allowed_listeners_and_clear_cancels() {
    let atms = atms_focused_on(UID as i32);
    let permissions = Arc::new(Mutex::new(PermissionStore::for_package(PACKAGE, &[])));
    let mut settings_state = SettingsState::new();
    settings_state.seed_config("clipboard/auto_clear_enabled", "true");
    settings_state.seed_config("clipboard/auto_clear_timeout", "40");
    let settings = Arc::new(Mutex::new(settings_state));
    let (mut service, state) = build_service(atms, permissions, settings);

    add_listener(&mut service, 0x21, UID, PACKAGE);
    add_listener(&mut service, 0x22, OTHER_UID, "dev.raydo.other");
    with_identity(UID, || {
        raw_set(&mut service, PACKAGE);
        let deliveries = service.drain_raw_deliveries();
        assert_eq!(deliveries.len(), 1, "only the focused owner's listener is notified");
        assert_eq!(deliveries[0].target, BinderId(0x21));

        let deadline = state.lock().unwrap().auto_clear_at.expect("auto-clear scheduled");
        service.advance_timed(deadline + Duration::from_millis(1));
        assert!(!state.lock().unwrap().has_primary_clip(), "auto-clear removed the clip");
        let deliveries = service.drain_raw_deliveries();
        assert_eq!(deliveries.len(), 1, "auto-clear notifies only allowed listeners");
        assert_eq!(deliveries[0].target, BinderId(0x21));

        // Explicit clear cancels the pending auto-clear.
        raw_set(&mut service, PACKAGE);
        let _ = service.drain_raw_deliveries();
        let mut reply = Parcel::new();
        service
            .raw_transact(
                DESCRIPTOR,
                code("clearPrimaryClip"),
                &mut request_plain(PACKAGE),
                &mut reply,
            )
            .expect("clearPrimaryClip");
        let _ = service.drain_raw_deliveries();
        assert!(state.lock().unwrap().auto_clear_at.is_none());
        service.advance_timed(Instant::now() + Duration::from_secs(60));
        assert!(service.drain_raw_deliveries().is_empty());
    });
}

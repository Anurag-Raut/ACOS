//! MODA11Y3 step 1: `getWindows` / `getWindow` and the relayed
//! `findAccessibilityNodeInfo*` requests.
//!
//! Every assertion runs against the real `ServiceHost` and the real LAYER1
//! window stack: a window is added through `WmsState`, the app registers its
//! `IAccessibilityInteractionConnection` through
//! `IAccessibilityManager.addAccessibilityInteractionConnection`, and the
//! service's `IAccessibilityServiceConnection` transactions are dispatched
//! through `ServiceHost::transact` exactly like the guest's binder does.

use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};
use raydo_services::host::ServiceHost;
use raydo_services::misc::{A11yService, A11yState};
use raydo_services::wms::WmsState;

const MANAGER: &str = "android.view.accessibility.IAccessibilityManager";
const CONNECTION: &str = "android.accessibilityservice.IAccessibilityServiceConnection";
const INTERACTION: &str = "android.view.accessibility.IAccessibilityInteractionConnection";
const PACKAGE: &str = "dev.acos.fixtures.a11yprobe";

/// A wire handle for an app-side (Java) binder, the way the peer encodes one.
fn java(wire: u32) -> u64 {
    1 << 32 | u64::from(wire)
}

fn a11y_state(host: &mut ServiceHost) -> Arc<Mutex<A11yState>> {
    host.ensure(MANAGER)
        .expect("A11yService")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<A11yService>())
        .expect("A11yService")
        .state()
}

/// Add a window to the session's LAYER1 stack.
/// The overlay window token `IAccessibilityServiceClient.init` hands a bound
/// service (MODA11Y5).
const OVERLAY_TOKEN: u64 = 0x0A11_0000_0000_7001;

fn add_window(state: &Arc<Mutex<A11yState>>, window: u64, type_: i32) {
    let wms = state
        .lock()
        .unwrap()
        .windows
        .clone()
        .expect("the host wires the LAYER1 window stack");
    let mut wms = wms.lock().unwrap();
    let session = wms.allocate_session();
    let mut params = raydo_wm::codec::LayoutParams {
        type_,
        width: 400,
        height: 400,
        ..raydo_wm::codec::LayoutParams::application(PACKAGE, "Probe")
    };
    // AOSP accepts a `TYPE_ACCESSIBILITY_OVERLAY` window only on the
    // accessibility manager's own overlay window token
    // (`WindowManagerService.java:1630-1640`, `sanitizeWindowType`
    // 9914-9928), so the fixture carries the token the bind hands the service.
    if type_ == raydo_wm::layers::TYPE_ACCESSIBILITY_OVERLAY {
        wms.wm.add_overlay_token(BinderId(OVERLAY_TOKEN));
        params.token = Some(BinderId(OVERLAY_TOKEN));
    }
    wms.wm
        .add_to_display_as_user(session, BinderId(window), params, 0)
        .expect("window add");
}

/// Register the app's interaction connection through the real transaction.
fn add_connection(host: &mut ServiceHost, window: u64, connection: u64) -> i32 {
    use raydo_services::value::Value;
    let method = raydo_aidl::lookup(MANAGER, 7).expect("addAccessibilityInteractionConnection row");
    let args = vec![
        Value::Binder(Some(BinderId(window))),
        Value::Binder(Some(BinderId(java(0x99)))),
        Value::Binder(Some(BinderId(connection))),
        Value::Str(Some(PACKAGE.to_string())),
        Value::Int(0),
    ];
    let mut data = raydo_services::codec::build_request(MANAGER, method, &args).expect("request");
    data.set_data_position(0);
    let binder = host
        .check_service("accessibility")
        .unwrap()
        .expect("accessibility binder");
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)
        .expect("addAccessibilityInteractionConnection");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    reply.read_int32().expect("window id")
}

fn service_transact(host: &mut ServiceHost, code: u32, args: impl FnOnce(&mut Parcel)) -> Parcel {
    let connection = {
        let state = a11y_state(host);
        let mut state = state.lock().unwrap();
        // MODA11Y6: the interaction surface is gated on the service's
        // `<accessibility-service>` meta-data
        // (`AccessibilitySecurityPolicy.canRetrieveWindowsLocked`), so a
        // fixture that expects windows declares the capability the way a real
        // service does. The parse itself is proven against the real APK in
        // tests/moda11y6_gate.rs.
        state.service_config = Some(raydo_services::a11y_config::A11yServiceConfig {
            capabilities: raydo_services::a11y_config::CAPABILITY_CAN_RETRIEVE_WINDOW_CONTENT,
            flags: raydo_services::a11y_config::FLAG_RETRIEVE_INTERACTIVE_WINDOWS,
            ..Default::default()
        });
        state.bind_service(
            &raydo_services::misc::A11yPendingBind {
                component: format!("{PACKAGE}/.ProbeService"),
                package: PACKAGE.to_string(),
                class: format!("{PACKAGE}.ProbeService"),
                token: 0x1A11_0000_0000_0001,
                seq: 0,
                info: raydo_services::value::Parcelable::Null,
            },
            java(0x41),
            1,
            0,
            0,
        );
        state.bound_service.as_ref().unwrap().connection
    };
    let connection = if connection == 0 {
        host.accessibility_connection_node().0
    } else {
        connection
    };
    let mut data = Parcel::new();
    data.write_interface_token(CONNECTION).unwrap();
    args(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(BinderId(connection), code, &mut data, &mut reply, 0)
        .expect("service transaction");
    reply
}

#[test]
fn get_windows_reports_the_layer1_stack_topmost_first() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    add_window(&state, 0x2000, raydo_wm::layers::TYPE_ACCESSIBILITY_OVERLAY);
    let activity_id = add_connection(&mut host, 0x1000, java(0x51));
    let overlay_id = add_connection(&mut host, 0x2000, java(0x52));

    let mut reply = service_transact(&mut host, 10, |_| {});
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "one typed object present");

    // `WindowListSparseArray.writeToParcel`: one display, its windows topmost
    // first, then the display id.
    assert_eq!(reply.read_int32().unwrap(), 1, "one display");
    assert_eq!(reply.read_int32().unwrap(), 2, "two windows");
    let first = read_window_info_with_class(&mut reply);
    let second = read_window_info_with_class(&mut reply);
    assert_eq!(reply.read_int32().unwrap(), 0, "display id");

    // The accessibility overlay is above the activity (LAYER1 policy layer 31,
    // layer index from the window count), and `getWindows` is topmost first.
    assert_eq!(first.2, 4, "TYPE_ACCESSIBILITY_OVERLAY first");
    assert_eq!(first.0, overlay_id);
    assert_eq!(first.1, 1, "the topmost window has the larger layer");
    assert_eq!(second.2, 1, "TYPE_APPLICATION below");
    assert_eq!(second.0, activity_id);
    assert_eq!(second.1, 0);
    // Both windows are the same 400x400 frame (the WMS centers it), and the
    // focused flag is on the top one.
    assert_eq!(
        (first.3 .2 - first.3 .0, first.3 .3 - first.3 .1),
        (400, 400),
        "the frame is the window's real 400x400 frame"
    );
    assert_eq!(first.3, second.3, "both windows share the activity frame");
    assert!(first.4 & 0x2 != 0, "the overlay holds focus");
    assert!(second.4 & 0x2 == 0, "the activity below does not");
    assert!(second.4 & 0x1 == 0, "only one window is active");

    // `getWindow(id)` answers the same record.
    let mut reply = service_transact(&mut host, 9, |data| data.write_int32(second.0));
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "present");
    let single = read_window_payload(&mut reply);
    assert_eq!(single.0, second.0);
    assert_eq!(single.2, 1);

    // An unknown id is `null`, never a fabricated window.
    let mut reply = service_transact(&mut host, 9, |data| data.write_int32(4242));
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 0, "null window");
}

/// `(id, layer, type, frame, booleanProperties)` from the payload.
fn read_window_info_with_class(parcel: &mut Parcel) -> (i32, i32, i32, (i32, i32, i32, i32), i32) {
    read_window_info_with_class_with_connection(parcel, 1)
}

fn read_window_info_with_class_with_connection(
    parcel: &mut Parcel,
    connection_id: i32,
) -> (i32, i32, i32, (i32, i32, i32, i32), i32) {
    // `writeParcelable` writes the item's class name.
    assert_eq!(
        parcel.read_string16().unwrap().as_deref(),
        Some("android.view.accessibility.AccessibilityWindowInfo")
    );
    read_window_payload_with_connection(parcel, connection_id)
}

/// The payload of one `AccessibilityWindowInfo` (no class name, no presence
/// marker): what `writeTypedObject` carries for `getWindow`.
fn read_window_payload(parcel: &mut Parcel) -> (i32, i32, i32, (i32, i32, i32, i32), i32) {
    read_window_payload_with_connection(parcel, 1)
}

fn read_window_payload_with_connection(
    parcel: &mut Parcel,
    connection_id: i32,
) -> (i32, i32, i32, (i32, i32, i32, i32), i32) {
    assert_eq!(parcel.read_int32().unwrap(), 0, "display id");
    let type_ = parcel.read_int32().unwrap();
    let layer = parcel.read_int32().unwrap();
    let properties = parcel.read_int32().unwrap();
    let id = parcel.read_int32().unwrap();
    assert_eq!(parcel.read_int32().unwrap(), -1, "parent id");
    assert_eq!(parcel.read_int32().unwrap(), -1, "task id");
    assert_eq!(parcel.read_int32().unwrap(), 4, "one region rect");
    let frame = (
        parcel.read_int32().unwrap(),
        parcel.read_int32().unwrap(),
        parcel.read_int32().unwrap(),
        parcel.read_int32().unwrap(),
    );
    assert_eq!(parcel.read_int32().unwrap(), 0, "no span marker");
    assert_eq!(parcel.read_string16().unwrap(), None, "no title");
    assert_eq!(parcel.read_int64().unwrap(), 0, "anchor id");
    assert_eq!(parcel.read_int64().unwrap(), 0, "transition time");
    assert_eq!(parcel.read_int32().unwrap(), 0, "no child ids");
    assert_eq!(
        parcel.read_int32().unwrap(),
        connection_id,
        "the window's connection id"
    );
    assert_eq!(parcel.read_int32().unwrap(), -1, "no LocaleList");
    (id, layer, type_, frame, properties)
}

#[test]
fn a_find_request_is_relayed_to_the_window_connection() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let window_id = add_connection(&mut host, 0x1000, java(0x51));
    let _ = host.take_deliveries();

    // `findAccessibilityNodeInfoByAccessibilityId(ACTIVE_WINDOW_ID, ROOT_NODE_ID,
    // interactionId=7, callback, flags=0, threadId=3, arguments=null)`.
    let callback = java(0x61);
    let mut reply = service_transact(&mut host, 3, |data| {
        data.write_int32(0x7fff_ffff); // ACTIVE_WINDOW_ID
        data.write_int64(0); // ROOT_NODE_ID
        data.write_int32(7);
        data.write_strong_binder(BinderId(callback));
        data.write_int32(0);
        data.write_int64(3);
        data.write_int32(0); // null Bundle
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(
        reply.read_string16_array().unwrap(),
        Some(vec![Some(PACKAGE.to_string())]),
        "the window's reported package names"
    );

    // The request went to the app's own connection binder, oneway, with the
    // framework's argument order.
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1, "one relayed interaction");
    let delivery = &deliveries[0];
    assert_eq!(delivery.interface, INTERACTION);
    assert_eq!(delivery.code, 1);
    assert_eq!(delivery.target, BinderId(java(0x51)));
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface(INTERACTION).unwrap();
    assert_eq!(data.read_int64().unwrap(), 0, "root node id");
    assert_eq!(data.read_int32().unwrap(), 0, "null Region bounds");
    assert_eq!(data.read_int32().unwrap(), 7, "interactionId");
    assert_eq!(
        data.read_strong_binder().unwrap().map(|b| b.0),
        Some(callback)
    );
    assert_eq!(data.read_int32().unwrap(), 0, "flags");
    assert_eq!(data.read_int32().unwrap(), 0, "interrogating pid");
    assert_eq!(data.read_int64().unwrap(), 3, "interrogating tid");
    assert_eq!(data.read_int32().unwrap(), 0, "null MagnificationSpec");
    assert_eq!(data.read_int32().unwrap(), -1, "null matrixValues");
    assert_eq!(data.read_int32().unwrap(), 0, "null Bundle");

    let recorded = state.lock().unwrap();
    assert_eq!(recorded.interactions.len(), 1);
    assert_eq!(recorded.interactions[0].window, window_id);
    assert_eq!(recorded.interactions[0].interaction_id, 7);
}

#[test]
fn a_find_by_text_request_uses_the_text_connection_code() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let window_id = add_connection(&mut host, 0x1000, java(0x51));
    let _ = host.take_deliveries();

    // `findAccessibilityNodeInfosByText(windowId, nodeId, text, interactionId,
    // callback, threadId)`.
    let mut reply = service_transact(&mut host, 4, |data| {
        data.write_int32(window_id);
        data.write_int64(0);
        data.write_string16("Send").unwrap();
        data.write_int32(9);
        data.write_strong_binder(BinderId(java(0x61)));
        data.write_int64(4);
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(
        reply.read_string16_array().unwrap(),
        Some(vec![Some(PACKAGE.to_string())])
    );
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(
        deliveries[0].code, 3,
        "IAccessibilityInteractionConnection by text"
    );
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    data.enforce_interface(INTERACTION).unwrap();
    assert_eq!(data.read_int64().unwrap(), 0);
    assert_eq!(data.read_string16().unwrap().as_deref(), Some("Send"));
    assert_eq!(data.read_int32().unwrap(), 0, "null Region bounds");
    assert_eq!(data.read_int32().unwrap(), 9, "interactionId");
}

#[test]
fn find_focus_and_focus_search_are_relayed_with_the_interaction_codes() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let window_id = add_connection(&mut host, 0x1000, java(0x51));
    let _ = host.take_deliveries();

    let mut reply = service_transact(&mut host, 6, |data| {
        data.write_int32(window_id);
        data.write_int64(0);
        data.write_int32(2);
        data.write_int32(11);
        data.write_strong_binder(BinderId(java(0x61)));
        data.write_int64(5);
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(
        reply.read_string16_array().unwrap(),
        Some(vec![Some(PACKAGE.to_string())])
    );
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 4, "findFocus interaction code");
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    data.enforce_interface(INTERACTION).unwrap();
    assert_eq!(data.read_int64().unwrap(), 0, "root node id");
    assert_eq!(data.read_int32().unwrap(), 2, "focus type");
    assert_eq!(data.read_int32().unwrap(), 0, "null Region bounds");
    assert_eq!(data.read_int32().unwrap(), 11, "interactionId");
    assert_eq!(
        data.read_strong_binder().unwrap().map(|b| b.0),
        Some(java(0x61))
    );
    assert_eq!(data.read_int32().unwrap(), 0, "flags");
    assert_eq!(data.read_int32().unwrap(), 0, "interrogating pid");
    assert_eq!(data.read_int64().unwrap(), 5, "interrogating tid");
    assert_eq!(data.read_int32().unwrap(), 0, "null MagnificationSpec");
    assert_eq!(data.read_int32().unwrap(), -1, "null matrixValues");

    let mut reply = service_transact(&mut host, 7, |data| {
        data.write_int32(window_id);
        data.write_int64(0);
        data.write_int32(130);
        data.write_int32(12);
        data.write_strong_binder(BinderId(java(0x62)));
        data.write_int64(6);
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(
        reply.read_string16_array().unwrap(),
        Some(vec![Some(PACKAGE.to_string())])
    );
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 5, "focusSearch interaction code");
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    data.enforce_interface(INTERACTION).unwrap();
    assert_eq!(data.read_int64().unwrap(), 0, "root node id");
    assert_eq!(data.read_int32().unwrap(), 130, "direction");
    assert_eq!(data.read_int32().unwrap(), 0, "null Region bounds");
    assert_eq!(data.read_int32().unwrap(), 12, "interactionId");
}

#[test]
fn a_window_without_a_connection_is_not_routed() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let _ = host.take_deliveries();

    // AOSP answers `null` when no connection is registered for the window: no
    // request goes out and no result is claimed.
    let mut reply = service_transact(&mut host, 3, |data| {
        data.write_int32(0x7fff_ffff);
        data.write_int64(0);
        data.write_int32(1);
        data.write_strong_binder(BinderId(java(0x61)));
        data.write_int32(0);
        data.write_int64(0);
        data.write_int32(0);
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), -1, "null String[]");
    assert!(host.take_deliveries().is_empty(), "nothing was routed");
}

#[test]
fn the_report_names_the_window_stack() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let _connection_id = add_connection(&mut host, 0x1000, java(0x51));
    let json = state.lock().unwrap().to_json();
    let windows = json["windows"].as_array().expect("windows array");
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["type"], 1);
    assert_eq!(windows[0]["layer"], 0);
    assert_eq!(windows[0]["focused"], true);
    assert_eq!(windows[0]["package"], PACKAGE);
}

#[test]
fn a_direct_state_without_a_window_source_reports_no_windows() {
    // A bare host (no LAYER1 state) must answer "no windows" instead of
    // inventing a list; `getWindows` still returns an empty WindowListSparseArray.
    let state = Arc::new(Mutex::new(A11yState::new()));
    assert!(state.lock().unwrap().window_snapshot().is_empty());
    // MODA11Y6: a service with no declared capability is refused the list
    // (`getWindows` -> null), so this fixture declares it — the claim here is
    // about an empty window *source*, not about the gate.
    state.lock().unwrap().service_config = Some(raydo_services::a11y_config::A11yServiceConfig {
        capabilities: raydo_services::a11y_config::CAPABILITY_CAN_RETRIEVE_WINDOW_CONTENT,
        flags: raydo_services::a11y_config::FLAG_RETRIEVE_INTERACTIVE_WINDOWS,
        ..Default::default()
    });
    let mut host = ServiceHost::standard();
    host.set_accessibility_state(Arc::clone(&state));
    let mut reply = service_transact(&mut host, 10, |_| {});
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "present");
    assert_eq!(reply.read_int32().unwrap(), 1, "one display");
    assert_eq!(reply.read_int32().unwrap(), 0, "no windows");
    assert_eq!(reply.read_int32().unwrap(), 0, "display id");
}

/// Keep the unused-import warning honest: `WmsState` is the type the module
/// reads and the assertion above relies on the host wiring it.
#[allow(dead_code)]
fn _window_source_is_a_wms_state(_: &Arc<Mutex<WmsState>>) {}

#[test]
fn a_perform_action_request_is_relayed_with_the_action_payload() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let window_id = add_connection(&mut host, 0x1000, java(0x51));
    let _ = host.take_deliveries();

    // `performAccessibilityAction(windowId, nodeId, ACTION_CLICK=16,
    // arguments=null, interactionId=11, callback, threadId=5)`.
    let callback = java(0x61);
    let mut reply = service_transact(&mut host, 8, |data| {
        data.write_int32(window_id);
        data.write_int64(0x42);
        data.write_int32(16);
        data.write_int32(0); // null Bundle
        data.write_int32(11);
        data.write_strong_binder(BinderId(callback));
        data.write_int64(5);
    });
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "the request went out");

    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 6);
    assert_eq!(deliveries[0].target, BinderId(java(0x51)));
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    data.enforce_interface(INTERACTION).unwrap();
    assert_eq!(data.read_int64().unwrap(), 0x42, "node id");
    assert_eq!(data.read_int32().unwrap(), 16, "action id");
    assert_eq!(data.read_int32().unwrap(), 0, "null Bundle");
    assert_eq!(data.read_int32().unwrap(), 11, "interactionId");
    assert_eq!(
        data.read_strong_binder().unwrap().map(|b| b.0),
        Some(callback)
    );
    assert_eq!(data.read_int32().unwrap(), 0, "flags");
    assert_eq!(data.read_int32().unwrap(), 0, "interrogating pid");
    assert_eq!(data.read_int64().unwrap(), 5, "interrogating tid");
    assert_eq!(state.lock().unwrap().interactions[0].code, 8);
}

#[test]
fn the_visible_keyboard_is_a_topmost_input_method_window() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state, 0x1000, raydo_wm::layers::TYPE_APPLICATION);
    let app_id = add_connection(&mut host, 0x1000, java(0x51));
    let windows = state.lock().unwrap().windows.clone().expect("window stack");
    windows.lock().unwrap().set_ime_visible(true).expect("ime show");

    let mut reply = service_transact(&mut host, 10, |_| {});
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "one typed object present");
    assert_eq!(reply.read_int32().unwrap(), 1, "one display");
    assert_eq!(reply.read_int32().unwrap(), 2, "app and keyboard windows");
    let keyboard = read_window_info_with_class_with_connection(&mut reply, -1);
    let app = read_window_info_with_class(&mut reply);
    assert_eq!(reply.read_int32().unwrap(), 0, "display id");
    assert_eq!(keyboard.2, 2, "TYPE_INPUT_METHOD");
    assert_eq!(keyboard.1, 1, "the keyboard is the topmost layer");
    assert_eq!(keyboard.4 & 0x3, 0, "the keyboard is neither focused nor active");
    assert_eq!(app.0, app_id);
    assert_eq!(app.2, 1, "TYPE_APPLICATION");
    assert_eq!(app.1, 0, "the app is below the keyboard");

    let mut reply = service_transact(&mut host, 9, |data| data.write_int32(keyboard.0));
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "present");
    let single = read_window_payload_with_connection(&mut reply, -1);
    assert_eq!(single.0, keyboard.0);
    assert_eq!(single.2, 2);

    windows.lock().unwrap().set_ime_visible(false).expect("ime hide");
    let mut reply = service_transact(&mut host, 10, |_| {});
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0);
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(reply.read_int32().unwrap(), 1, "one display");
    assert_eq!(reply.read_int32().unwrap(), 1, "only the app remains");
}

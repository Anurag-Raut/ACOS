//! The peer half of an `am instrument` run: the bind request carries the
//! watcher, tests may inject input, and results reach the run state.

use raydo_binder_peer::peer::{java_binder_id, BIND_APPLICATION_CODE, LAUNCH_NODE, LAUNCH_PUSH_BIND};
use raydo_binder_peer::{
    frame_from_parcel, import_parcel, peer_node, Frame, Peer, F_REQ, F_RSP, F_TXN, NODE_TAG,
};
use raydo_parcel::{BinderId, Parcel};
use raydo_services::input_channel::{InputMessage, LoopbackConsumer};
use raydo_services::instrumentation::{Instrumentation, WatcherEvent, WATCHER_DESCRIPTOR};
use raydo_services::ui_automation::UI_AUTOMATION_DESCRIPTOR;
use raydo_services::value::{Bundle, Value};
use raydo_services::window_session::input_dispatch::InputHost;

const WINDOW: BinderId = BinderId(0x9001);
const ACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const INPUT_MANAGER: &str = "android.hardware.input.IInputManager";

fn frame(target: u64, code: u32, parcel: &Parcel) -> Frame {
    let base = Frame {
        ty: F_REQ,
        seq: 41,
        code,
        target,
        ..Default::default()
    };
    frame_from_parcel(F_REQ, &base, parcel)
}

fn call(peer: &mut Peer, descriptor: &str, method: &str, fill: impl FnOnce(&mut Parcel)) -> Vec<(u32, Frame)> {
    call_from(peer, 0, descriptor, method, fill)
}

fn call_from(
    peer: &mut Peer,
    tag: u32,
    descriptor: &str,
    method: &str,
    fill: impl FnOnce(&mut Parcel),
) -> Vec<(u32, Frame)> {
    let node = peer.host().binder_for_descriptor(descriptor).expect("service");
    let code = raydo_aidl::lookup_by_name(descriptor, method).expect("method").code;
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).unwrap();
    fill(&mut data);
    peer.handle_tagged(tag, frame(NODE_TAG | node.0, code, &data))
}

fn reply(out: &[(u32, Frame)]) -> Option<Parcel> {
    out.iter()
        .find(|(_, f)| f.ty == F_RSP && f.seq == 41)
        .map(|(_, f)| import_parcel(f))
}

fn write_results(parcel: &mut Parcel, entries: &[(&str, &str)]) {
    let mut bundle = Bundle::new();
    for (key, value) in entries {
        bundle.put(*key, Value::Str(Some((*value).to_string())));
    }
    parcel.write_int32(1);
    raydo_services::parcelable::write_bundle(parcel, Some(&bundle)).unwrap();
}

fn write_key(parcel: &mut Parcel, action: i32, key_code: i32) {
    parcel.write_int32(1);
    parcel.write_int32(2);
    for value in [7, -1, 0x101, 0] {
        parcel.write_int32(value);
    }
    parcel.write_byte_array(None).unwrap();
    for value in [action, key_code, 0, 0, 0, 8] {
        parcel.write_int32(value);
    }
    parcel.write_int64(1_000_000);
    parcel.write_int64(2_000_000);
    parcel.write_int32(-1);
}

fn instrumented_peer() -> (Peer, Instrumentation, InputHost, LoopbackConsumer) {
    let mut peer = Peer::new();
    let run = Instrumentation::default();
    let input = InputHost::disabled();
    let fd = {
        let mut dispatch = input.state().lock().unwrap();
        dispatch.register_window(WINDOW, "activity").unwrap();
        dispatch.set_focus(Some(WINDOW)).unwrap();
        dispatch.duplicate_client_fd(WINDOW).unwrap()
    };
    peer.set_instrumentation(run.clone(), input.clone(), None);
    (peer, run, input, LoopbackConsumer::new(fd))
}

fn read_key(guest: &mut LoopbackConsumer) -> Option<u32> {
    while let Some(message) = guest.recv().unwrap() {
        if let InputMessage::Key { seq, .. } = message {
            return Some(seq);
        }
    }
    None
}

#[test]
fn bind_application_carries_the_watcher_and_ui_automation_nodes() {
    let (mut peer, run, _input, _guest) = instrumented_peer();
    let mut bind = Parcel::new();
    bind.write_int32(0x11);
    let watcher_at = bind.data_position();
    bind.write_strong_binder_opt(None);
    let mut bytes = frame(0, 0, &bind).data;
    let ui_at = bytes.len();
    let mut second = Parcel::new();
    second.write_strong_binder_opt(None);
    bytes.extend(frame(0, 0, &second).data);

    let mut push = Parcel::new();
    push.write_interface_token("dev.acos.art.ILaunch").unwrap();
    push.write_byte_array(Some(&bytes)).unwrap();
    push.write_int32(watcher_at as i32);
    push.write_int32(ui_at as i32);
    peer.handle_tagged(0, frame(NODE_TAG | LAUNCH_NODE, LAUNCH_PUSH_BIND, &push));

    let out = call(&mut peer, ACTIVITY_MANAGER, "attachApplication", |data| {
        data.write_strong_binder(java_binder_id(0, 0x77));
        data.write_int64(7);
    });
    let bound = out
        .iter()
        .map(|(_, f)| f)
        .find(|f| f.ty == F_TXN && f.code == BIND_APPLICATION_CODE)
        .expect("bindApplication");
    assert_eq!(bound.offs.len(), 2 * 8);
    let node_at = |offset: usize| {
        u64::from_le_bytes(bound.data[offset + 8..offset + 16].try_into().unwrap())
    };
    let find = |descriptor: &str| {
        (1..100_000u64)
            .map(BinderId)
            .find(|id| peer.host().descriptor_of(*id) == Some(descriptor))
            .map(peer_node)
            .expect("the node is registered")
    };
    let (watcher, ui) = (find(WATCHER_DESCRIPTOR), find(UI_AUTOMATION_DESCRIPTOR));
    assert_eq!(node_at(watcher_at), watcher);
    assert_eq!(node_at(ui_at), ui);

    let mut status = Parcel::new();
    status.write_interface_token(WATCHER_DESCRIPTOR).unwrap();
    status.write_int32(1);
    status.write_string16("dev.raydo.test").unwrap();
    status.write_string16("Runner").unwrap();
    status.write_int32(-2);
    write_results(&mut status, &[("test", "fails"), ("stack", "boom")]);
    let out = peer.handle_tagged(0, frame(watcher, 1, &status));
    assert_eq!(reply(&out).unwrap().read_int32().unwrap(), 0);
    assert!(matches!(
        &run.events()[0],
        WatcherEvent::Status { code: -2, results } if results["stack"] == "boom"
    ));

    let client = java_binder_id(0, 0x88);
    let mut connect = Parcel::new();
    connect.write_interface_token(UI_AUTOMATION_DESCRIPTOR).unwrap();
    connect.write_strong_binder(client);
    connect.write_int32(0);
    let out = peer.handle_tagged(0, frame(ui, 1, &connect));
    let mut connected = reply(&out).unwrap();
    assert_eq!(connected.read_int32().unwrap(), 0);
    let init = out
        .iter()
        .map(|(_, f)| f)
        .find(|f| f.ty == F_TXN && f.code == 1)
        .expect("IAccessibilityServiceClient.init delivery");
    assert_eq!(init.target, 0x88);
    let automation = peer
        .host()
        .accessibility_state()
        .unwrap()
        .lock()
        .unwrap()
        .automation
        .clone()
        .expect("automation registered");
    assert_eq!(automation.client, client.0);
    assert_eq!(automation.connection_id, 0x7A11_0001);
}

#[test]
fn finish_merges_the_added_results_and_counts_once() {
    let (mut peer, run, _input, _guest) = instrumented_peer();
    call(&mut peer, ACTIVITY_MANAGER, "addInstrumentationResults", |data| {
        data.write_strong_binder_opt(None);
        write_results(data, &[("added", "1"), ("stream", "old")]);
    });
    for _ in 0..2 {
        let out = call(&mut peer, ACTIVITY_MANAGER, "finishInstrumentation", |data| {
            data.write_strong_binder_opt(None);
            data.write_int32(-1);
            write_results(data, &[("stream", "OK")]);
        });
        assert_eq!(reply(&out).unwrap().read_int32().unwrap(), 0);
    }
    assert!(run.finished());
    assert!(!run.process_died());
    let events = run.events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].text(true),
        "INSTRUMENTATION_RESULT: added=1\nINSTRUMENTATION_RESULT: stream=OK\n\
         INSTRUMENTATION_CODE: -1\n"
    );
}

#[test]
fn a_waiting_injection_is_answered_after_the_window_finishes_the_event() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    let out = call(&mut peer, INPUT_MANAGER, "injectInputEvent", |data| {
        write_key(data, 0, 29);
        data.write_int32(2);
    });
    assert!(reply(&out).is_none(), "the caller waits for the window");
    assert!(peer.next_timed_deadline().is_some());
    let seq = read_key(&mut guest).expect("the window got the key");
    assert!(reply(&peer.tick()).is_none(), "the window has not finished");
    guest.send_finished(seq, true).unwrap();
    let mut answer = reply(&peer.tick()).expect("the late reply");
    assert_eq!(answer.read_int32().unwrap(), 0);
    assert_eq!(answer.read_int32().unwrap(), 1);
    assert!(peer.tick().is_empty(), "one reply for one call");
}

#[test]
fn an_injection_without_a_focused_window_answers_false() {
    let (mut peer, _run, input, _guest) = instrumented_peer();
    input.state().lock().unwrap().set_focus(None).unwrap();
    let out = call(&mut peer, INPUT_MANAGER, "injectInputEvent", |data| {
        write_key(data, 0, 29);
        data.write_int32(2);
    });
    let mut answer = reply(&out).expect("an immediate reply");
    assert_eq!(answer.read_int32().unwrap(), 0);
    assert_eq!(answer.read_int32().unwrap(), 0);
}

fn ui_automation_node(peer: &Peer) -> BinderId {
    (1..100_000u64)
        .map(BinderId)
        .find(|id| peer.host().descriptor_of(*id) == Some(UI_AUTOMATION_DESCRIPTOR))
        .expect("the ui automation node is registered")
}

fn call_ui_automation(
    peer: &mut Peer,
    tag: u32,
    euid: u32,
    code: u32,
    fill: impl FnOnce(&mut Parcel),
) -> Vec<(u32, Frame)> {
    let node = ui_automation_node(peer);
    let mut data = Parcel::new();
    data.write_interface_token(UI_AUTOMATION_DESCRIPTOR).unwrap();
    fill(&mut data);
    let mut request = frame(NODE_TAG | node.0, code, &data);
    request.sender_euid = euid;
    peer.handle_tagged(tag, request)
}

fn connect_automation(peer: &mut Peer, euid: u32) {
    let client = java_binder_id(0, 0x88);
    let out = call_ui_automation(peer, 0, euid, 1, |data| {
        data.write_strong_binder(client);
        data.write_int32(0);
    });
    assert_eq!(reply(&out).unwrap().read_int32().unwrap(), 0);
}

fn write_automation_key(data: &mut Parcel, action: i32, key_code: i32, sync: bool) {
    write_key(data, action, key_code);
    data.write_bool(sync);
    data.write_bool(false);
}

#[test]
fn automation_async_injection_publishes_the_key_immediately() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    connect_automation(&mut peer, 10100);
    let out = call_ui_automation(&mut peer, 0, 10100, 3, |data| {
        write_automation_key(data, 0, 29, false);
    });
    let mut answer = reply(&out).expect("an immediate reply");
    assert_eq!(answer.read_int32().unwrap(), 0);
    assert_eq!(answer.read_int32().unwrap(), 1);
    assert!(read_key(&mut guest).is_some());
}

#[test]
fn automation_sync_injection_waits_for_the_window() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    connect_automation(&mut peer, 10100);
    let out = call_ui_automation(&mut peer, 0, 10100, 3, |data| {
        write_automation_key(data, 0, 29, true);
    });
    assert!(reply(&out).is_none(), "the caller waits for the window");
    assert!(peer.next_timed_deadline().is_some());
    let seq = read_key(&mut guest).expect("the window got the key");
    assert!(reply(&peer.tick()).is_none(), "the window has not finished");
    guest.send_finished(seq, true).unwrap();
    let mut answer = reply(&peer.tick()).expect("the late reply");
    assert_eq!(answer.read_int32().unwrap(), 0);
    assert_eq!(answer.read_int32().unwrap(), 1);
    assert!(peer.tick().is_empty(), "one reply for one call");
}

#[test]
fn automation_injection_checks_the_connection_and_the_caller_uid() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    let out = call_ui_automation(&mut peer, 0, 0, 3, |data| {
        write_automation_key(data, 0, 29, false);
    });
    let mut refused = reply(&out).expect("refused");
    assert_eq!(refused.read_int32().unwrap(), -5);
    assert_eq!(
        refused.read_string16().unwrap().as_deref(),
        Some("Not connected!")
    );

    connect_automation(&mut peer, 10100);
    let out = call_ui_automation(&mut peer, 0, 10200, 3, |data| {
        write_automation_key(data, 0, 29, false);
    });
    let mut untrusted = reply(&out).expect("refused");
    assert_eq!(untrusted.read_int32().unwrap(), -1);
    assert_eq!(
        untrusted.read_string16().unwrap().as_deref(),
        Some("Calling from not trusted UID!")
    );
    assert_eq!(read_key(&mut guest), None);
}

#[test]
fn another_process_cannot_inject_through_the_automation_node() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    peer.register_process(1, "dev.raydo.other").unwrap();
    connect_automation(&mut peer, 10100);
    let out = call_ui_automation(&mut peer, 1, 10200, 3, |data| {
        write_automation_key(data, 0, 29, false);
    });
    assert_ne!(reply(&out).unwrap().read_int32().unwrap(), 0);
    assert_eq!(read_key(&mut guest), None);
}

#[test]
fn only_the_instrumented_process_may_inject() {
    let (mut peer, _run, _input, mut guest) = instrumented_peer();
    peer.register_process(1, "dev.raydo.other").unwrap();
    let mut plain = Peer::new();
    for (peer, tag) in [(&mut peer, 1), (&mut plain, 0)] {
        let out = call_from(peer, tag, INPUT_MANAGER, "injectInputEvent", |data| {
            write_key(data, 0, 29);
            data.write_int32(0);
        });
        assert_ne!(reply(&out).unwrap().read_int32().unwrap(), 0);
    }
    assert_eq!(read_key(&mut guest), None);
}

//! MPROC2 step 3a: N tagged guest connections, one per app process.
//!
//! The invariant these tests pin: a driver wire handle is only unique *inside
//! its own process*, so two processes must never be addressable through the same
//! [`BinderId`], and a delivery must reach the process that owns the target
//! binder — never another one that happens to use the same wire number.

use raydo_binder_peer::{
    import_parcel_for, java_binder_id, owner_process, peer::MAX_JAVA_BINDERS, Frame, Peer,
    ProcessConn, TagRefusal, F_REQ, F_TXN, JAVA_TAG, NODE_TAG, TAG_PRIMARY,
};
use raydo_parcel::Parcel;
use raydo_services::codec;
use raydo_services::value::Value;

/// Build a request frame the way process `tag`'s driver delivers one.
/// `tag` documents which process builds the frame; the binder ids in `args`
/// carry it (`java_binder_id`).
fn request_for(
    _tag: u32,
    target: u64,
    descriptor: &str,
    method: &str,
    args: &[Value],
    flags: u32,
) -> Frame {
    let info = raydo_aidl::lookup_by_name(descriptor, method)
        .unwrap_or_else(|| panic!("no AIDL entry for {descriptor}::{method}"));
    let parcel = codec::build_request(descriptor, info, args).expect("build request");
    let base = Frame {
        ty: F_REQ,
        seq: 1,
        code: info.code,
        flags,
        target,
        ..Default::default()
    };
    raydo_binder_peer::frame_from_parcel(F_REQ, &base, &parcel)
}

fn exception_code(p: &Parcel) -> i32 {
    let mut p = p.clone();
    p.set_data_position(0);
    p.read_int32().unwrap()
}

/// `addService(name, binder, isolated, priority)` from process `tag`.
fn add_service(peer: &mut Peer, tag: u32, wire: u32, name: &str) -> i32 {
    let req = request_for(
        tag,
        0,
        "android.os.IServiceManager",
        "addService",
        &[
            Value::Str(Some(name.to_string())),
            Value::Binder(Some(java_binder_id(tag, wire))),
            Value::Bool(false),
            Value::Int(0),
        ],
        0,
    );
    let out = peer.handle_tagged(tag, req);
    assert_eq!(out.len(), 1, "addService must be answered");
    assert_eq!(
        out[0].0, tag,
        "the reply goes back on the caller's connection"
    );
    exception_code(&import_parcel_for(tag, &out[0].1))
}

#[test]
fn a_handle_is_scoped_to_its_process() {
    // Wire handle 7 exists in *both* processes (each driver numbers from 1), and
    // they are different binders registered under different names.
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.proc-a")
        .unwrap();
    peer.register_process(2, "dev.acos.fixtures.proc-b")
        .unwrap();
    assert_eq!(peer.tags(), vec![0, 1, 2]);

    assert_eq!(add_service(&mut peer, 1, 7, "raydo.a"), 0);
    assert_eq!(add_service(&mut peer, 2, 7, "raydo.b"), 0);

    assert_eq!(
        peer.java_binders_for(1).get(&7).map(String::as_str),
        Some("raydo.a")
    );
    assert_eq!(
        peer.java_binders_for(2).get(&7).map(String::as_str),
        Some("raydo.b")
    );
    assert_eq!(
        peer.all_java_binders(),
        vec![(1, 7, "raydo.a".to_string()), (2, 7, "raydo.b".to_string())]
    );
    // The primary process never saw either of them.
    assert!(peer.java_binders().is_empty());

    // The ids differ, and each id names its owner.
    assert_ne!(java_binder_id(1, 7), java_binder_id(2, 7));
    assert_eq!(owner_process(java_binder_id(1, 7)), Some(1));
    assert_eq!(owner_process(java_binder_id(2, 7)), Some(2));
    assert_eq!(owner_process(java_binder_id(TAG_PRIMARY, 7)), Some(0));
    // A host node is not owned by any app process.
    assert_eq!(owner_process(raydo_parcel::BinderId(NODE_TAG | 5)), None);
}

#[test]
fn the_service_host_records_the_owner_of_every_app_binder() {
    let mut peer = Peer::new();
    peer.register_process(1, "a").unwrap();
    peer.register_process(2, "b").unwrap();
    assert_eq!(add_service(&mut peer, 1, 0x11, "raydo.a"), 0);
    assert_eq!(add_service(&mut peer, 2, 0x11, "raydo.b"), 0);

    let host = peer.host();
    assert_eq!(host.binder_owner(java_binder_id(1, 0x11)), Some(1));
    assert_eq!(host.binder_owner(java_binder_id(2, 0x11)), Some(2));
    assert_eq!(
        host.binders_of_process(2),
        vec![java_binder_id(2, 0x11)],
        "process 2 owns exactly its own binder"
    );
}

#[test]
fn a_parcel_imported_from_two_processes_never_collides() {
    let base = Frame {
        ty: F_REQ,
        seq: 3,
        code: 1,
        flags: 0,
        target: 0,
        ..Default::default()
    };
    let mut parcel = Parcel::new();
    parcel.write_strong_binder(java_binder_id(1, 7));
    let frame = raydo_binder_peer::frame_from_parcel(F_REQ, &base, &parcel);

    let from_one = import_parcel_for(1, &frame).binder_ids();
    let from_two = import_parcel_for(2, &frame).binder_ids();
    assert_eq!(from_one, vec![java_binder_id(1, 7)]);
    assert_eq!(from_two, vec![java_binder_id(2, 7)]);
    assert_ne!(from_one, from_two);
    // The legacy entry point is the primary process.
    assert_eq!(
        raydo_binder_peer::import_parcel(&frame).binder_ids(),
        vec![java_binder_id(TAG_PRIMARY, 7)]
    );
    // Whole-parcel equivalence: the tag lives in the object id, not the payload.
    assert_eq!(
        from_one[0].0 & 0xffff_ffff,
        from_two[0].0 & 0xffff_ffff,
        "the wire handle itself is the same number in both processes"
    );
    assert_eq!(from_one[0].0 & JAVA_TAG, JAVA_TAG);
}

/// Queue an `IResultReceiver.send` delivery to `target` the way a session
/// control op does (outside any handler call).
fn queue_result_delivery(peer: &mut Peer, target: raydo_parcel::BinderId, result_code: i32) {
    let info = raydo_aidl::lookup_by_name("com.android.internal.os.IResultReceiver", "send")
        .expect("IResultReceiver.send is in the AIDL table");
    let args = vec![Value::Int(result_code), Value::Bundle(None)];
    let data =
        codec::build_request("com.android.internal.os.IResultReceiver", info, &args).unwrap();
    peer.host_mut()
        .queue_delivery(raydo_services::PendingDelivery {
            target,
            interface: "com.android.internal.os.IResultReceiver".into(),
            code: info.code,
            method: info.name.clone(),
            data,
        });
}

#[test]
fn a_delivery_reaches_the_process_that_owns_the_target_binder() {
    // Both processes use wire handle 0xBBB2 for a different binder; the delivery
    // names process 2's, and the primary process must not see it (that is how a
    // second process's `IApplicationThread` used to be reachable by accident).
    let mut peer = Peer::new();
    peer.register_process(1, "a").unwrap();
    peer.register_process(2, "b").unwrap();
    queue_result_delivery(&mut peer, java_binder_id(2, 0xBBB2), 0);

    let out = peer.handle_tagged(1, Frame::default());
    assert_eq!(out.len(), 1, "exactly one delivery");
    let (dest, txn) = &out[0];
    assert_eq!(*dest, 2, "the delivery belongs to process 2's connection");
    assert_eq!(txn.ty, F_TXN);
    assert_eq!(txn.target, 0xBBB2, "process 2's wire handle");
    assert_eq!(peer.unsupported.len(), 0);

    // The same delivery shape owned by process 1 goes to process 1.
    queue_result_delivery(&mut peer, java_binder_id(1, 0xBBB2), 0);
    let out = peer.handle_tagged(2, Frame::default());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, 1);
}

#[test]
fn a_delivery_to_a_dead_process_is_a_structured_record_not_a_silent_drop() {
    let mut peer = Peer::new();
    peer.register_process(1, "a").unwrap();
    peer.register_process(2, "b").unwrap();
    queue_result_delivery(&mut peer, java_binder_id(2, 0xBBB2), 0);
    peer.disconnect_process(2);

    let out = peer.handle_tagged(1, Frame::default());
    assert!(
        out.is_empty(),
        "nothing can be written to a closed connection"
    );
    let record = peer.unsupported.last().expect("the drop must be recorded");
    assert!(
        record.message.contains("has no connection"),
        "record: {}",
        record.message
    );
}

#[test]
fn a_connection_without_a_handshake_is_the_primary_process() {
    // The pre-MPROC2 driver sends no hello. That must stay the primary process,
    // exactly as before, or an older guest would be silently mis-addressed.
    let mut peer = Peer::new();
    let req = request_for(
        TAG_PRIMARY,
        0,
        "android.os.IServiceManager",
        "addService",
        &[
            Value::Str(Some("raydo.java".into())),
            Value::Binder(Some(java_binder_id(TAG_PRIMARY, 0x77))),
            Value::Bool(false),
            Value::Int(0),
        ],
        0,
    );
    let out = peer.handle(req);
    assert_eq!(out.len(), 1);
    assert_eq!(
        peer.java_binders().get(&0x77).map(String::as_str),
        Some("raydo.java")
    );
    assert_eq!(
        peer.host().binder_owner(java_binder_id(0, 0x77)),
        Some(TAG_PRIMARY)
    );
}

#[test]
fn a_duplicate_tag_is_refused_and_the_first_connection_keeps_it() {
    let mut peer = Peer::new();
    assert!(peer.register_process(4, "a").is_ok());
    assert_eq!(
        peer.register_process(4, "b"),
        Err(TagRefusal::AlreadyConnected(4))
    );
    assert_eq!(peer.process_name(4), Some("a"), "the first name is kept");
    // Re-announcing the primary process (a driver reconnect) is not an error.
    assert!(peer.register_process(0, "primary-again").is_ok());
    assert_eq!(peer.process_name(0), Some("primary-again"));
}

#[test]
fn an_out_of_range_or_full_process_table_is_refused() {
    let mut peer = Peer::new();
    assert_eq!(
        peer.register_process(64, "too-high"),
        Err(TagRefusal::OutOfRange(64))
    );
    assert_eq!(raydo_binder_peer::MAX_PROCESS_TAG, 63);
    // Distinct reasons, distinct stable codes: never one generic failure.
    assert_eq!(TagRefusal::OutOfRange(9).code(), "PROCESS_TAG_OUT_OF_RANGE");
    assert_eq!(TagRefusal::AlreadyConnected(1).code(), "PROCESS_TAG_IN_USE");
    assert_eq!(
        TagRefusal::TooManyProcesses(64).code(),
        "PROCESS_TABLE_FULL"
    );
}

#[test]
fn a_disconnected_process_drops_only_its_own_binders() {
    let mut peer = Peer::new();
    peer.register_process(1, "a").unwrap();
    peer.register_process(2, "b").unwrap();
    assert_eq!(add_service(&mut peer, 1, 7, "raydo.a"), 0);
    assert_eq!(add_service(&mut peer, 2, 7, "raydo.b"), 0);

    let (binders, owners) = peer.disconnect_process(2);
    assert_eq!(binders, 1);
    assert_eq!(owners, 1);
    assert_eq!(peer.tags(), vec![0, 1], "process 2 is gone");
    assert!(peer.java_binders_for(2).is_empty());
    assert_eq!(
        peer.java_binders_for(1).get(&7).map(String::as_str),
        Some("raydo.a"),
        "process 1 is untouched"
    );
    assert_eq!(peer.host().binder_owner(java_binder_id(2, 7)), None);
    assert_eq!(peer.host().binder_owner(java_binder_id(1, 7)), Some(1));
}

#[test]
fn the_java_binder_cap_is_per_process() {
    // One process filling its table must not deny another process its own.
    let mut peer = Peer::new();
    peer.register_process(1, "a").unwrap();
    peer.register_process(2, "b").unwrap();
    for i in 0..MAX_JAVA_BINDERS {
        assert_eq!(add_service(&mut peer, 1, 0x1_0000 + i as u32, "filled"), 0);
    }
    assert_eq!(peer.java_binders_for(1).len(), MAX_JAVA_BINDERS);
    assert_eq!(add_service(&mut peer, 2, 1, "fresh"), 0);
    assert_eq!(peer.java_binders_for(2).len(), 1);
    // And the full process still refuses with a structured error.
    assert_eq!(
        add_service(&mut peer, 1, 0xffff_fffe, "overflow"),
        -7,
        "EX_UNSUPPORTED_OPERATION, i.e. a structured ART_RESOURCE_LIMIT"
    );
    assert!(peer.resource_limits() > 0);
}

#[test]
fn the_serve_loop_accepts_two_tagged_connections_and_answers_each() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // `AF_UNIX` paths are 108 bytes: keep the socket under the worktree's
    // scratch dir (never /tmp), with a short name.
    // `AF_UNIX` paths are 108 bytes: resolve the `..`s so the joined path is
    // the short one (worktree scratch, never /tmp).
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.cache/mproc2-socks");
    std::fs::create_dir_all(dir).expect("socket dir");
    let dir = std::fs::canonicalize(dir).expect("socket dir");
    let path = format!("{}/s{}.sock", dir.display(), std::process::id());
    let _ = std::fs::remove_file(&path);
    let listener = raydo_binder_peer::listen(&path).expect("listen");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new();
        let outcome =
            raydo_binder_peer::serve::serve(&mut peer, listener, &stop_thread).expect("serve");
        unsafe { libc::close(listener) };
        (outcome, peer.tags(), peer.all_java_binders())
    });

    // Two clients, each naming its process, each getting its own answer. The
    // transport is `SOCK_SEQPACKET`, like the driver's, so the test must open
    // that kind of socket (a `UnixStream` is SOCK_STREAM and cannot connect).
    let mut clients = Vec::new();
    for tag in 1..=2u32 {
        let fd = connect_seqpacket(&path);
        // The connection owns the fd again once `read_frame`/`write_frame` use it.
        raydo_binder_peer::write_frame(fd, &Frame::hello(tag, &format!("proc-{tag}"))).unwrap();
        raydo_binder_peer::write_frame(
            fd,
            &Frame::plain(
                raydo_binder_peer::F_REQ,
                100 + tag,
                raydo_binder_peer::PING_TRANSACTION,
                0,
                0,
                Vec::new(),
            ),
        )
        .unwrap();
        clients.push((tag, fd));
    }
    for (tag, fd) in &clients {
        let reply = raydo_binder_peer::read_frame(*fd).expect("reply");
        assert_eq!(
            reply.ty,
            raydo_binder_peer::F_RSP,
            "process {tag} got its reply"
        );
        assert_eq!(
            reply.seq,
            100 + tag,
            "the reply is correlated to its own request"
        );
    }
    for (_, fd) in &clients {
        unsafe { libc::close(*fd) };
    }
    stop.store(true, Ordering::Release);
    let (outcome, tags, binders) = server.join().expect("serve thread");
    assert_eq!(outcome.accepted, 2, "both handshakes were accepted");
    assert_eq!(outcome.peak_connections, 2);
    assert_eq!(outcome.closed, 2);
    assert_eq!(
        tags,
        vec![0],
        "both secondary processes closed their connections"
    );
    assert!(binders.is_empty());
    let _ = std::fs::remove_file(&path);
}

/// A connected `SOCK_SEQPACKET` client socket (what the driver uses).
fn connect_seqpacket(path: &str) -> std::os::fd::RawFd {
    use std::os::fd::RawFd;
    unsafe {
        let fd: RawFd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
        assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
        let mut sa: libc::sockaddr_un = std::mem::zeroed();
        sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (i, b) in path.as_bytes().iter().enumerate() {
            sa.sun_path[i] = *b as libc::c_char;
        }
        let len = (std::mem::size_of::<libc::sa_family_t>() + path.len() + 1) as libc::socklen_t;
        let rc = libc::connect(fd, &sa as *const _ as *const libc::sockaddr, len);
        assert_eq!(rc, 0, "connect {path}: {}", std::io::Error::last_os_error());
        fd
    }
}

/// MPROC7: the launch facts are evidence, not connection state.
///
/// The launcher classifies a run *after* the guest has ended, from
/// `PeerSummary::{bind_bytes, delivered, txn_bytes, txn_delivered}`. MPROC2
/// moved those facts into the per-connection `LaunchState` and wiped them in
/// `disconnect_process`, so an ordinary launch whose guest exits right after
/// `bindApplication` (the `until=application-created` watcher quits the looper)
/// reported `application_created=false` / `GUEST_EXITED` even though the bind
/// had been delivered. `launch_hang::ordinary_launch_to_application_created_stays_fast`
/// failed on `mproc5b`/`mproc5c` for exactly that reason and passes again with
/// the facts kept.
#[test]
fn launch_delivery_facts_survive_the_guest_connection() {
    let mut peer = Peer::new();
    // The primary process: `launch_bind_len`/`launch_txn_len` are that
    // process's launch facts (the secondary processes' first launch moves onto
    // the host encoder, MPROC7).
    peer.register_process(TAG_PRIMARY, "dev.acos.fixtures.proc-a")
        .unwrap();

    // The guest pushes the two marshalled requests the launch protocol carries
    // (`bindApplication`, then the one `ClientTransaction`).
    push_launch(
        &mut peer,
        TAG_PRIMARY,
        raydo_binder_peer::peer::LAUNCH_PUSH_BIND,
        b"bind-request-bytes",
    );
    push_launch(
        &mut peer,
        TAG_PRIMARY,
        raydo_binder_peer::peer::LAUNCH_PUSH_TRANSACTION,
        b"client-transaction-bytes",
    );
    assert_eq!(peer.launch_bind_len(), Some(18));
    assert_eq!(peer.launch_txn_len(), Some(24));

    peer.disconnect_process(TAG_PRIMARY);
    assert!(
        !peer
            .process(TAG_PRIMARY)
            .is_some_and(ProcessConn::connected),
        "the process is gone"
    );
    // The record of what the host delivered is still readable: it is what the
    // launcher reports for a guest that ended before the launcher stopped it.
    assert_eq!(
        peer.launch_bind_len(),
        Some(18),
        "the delivered bind request is evidence after the guest died"
    );
    assert_eq!(
        peer.launch_txn_len(),
        Some(24),
        "the delivered launch transaction is evidence after the guest died"
    );

    // A new guest under the same tag starts with a clean launch state: nothing
    // from the previous instance may be replayed into it.
    peer.register_process(TAG_PRIMARY, "dev.acos.fixtures.proc-a")
        .unwrap();
    assert_eq!(peer.launch_bind_len(), None);
    assert_eq!(peer.launch_txn_len(), None);
}

/// Push one `raydo.launch` request frame from process `tag` (the guest's
/// `pushToPeer` in `LaunchMain.java`).
fn push_launch(peer: &mut Peer, tag: u32, code: u32, bytes: &[u8]) {
    let mut parcel = Parcel::new();
    parcel
        .write_interface_token("dev.acos.art.ILaunch")
        .expect("interface token");
    parcel.write_byte_array(Some(bytes)).expect("byte array");
    let base = Frame {
        ty: F_REQ,
        seq: 7,
        code,
        flags: 0,
        target: NODE_TAG | raydo_binder_peer::peer::LAUNCH_NODE,
        ..Default::default()
    };
    let frame = raydo_binder_peer::frame_from_parcel(F_REQ, &base, &parcel);
    let out = peer.handle_tagged(tag, frame);
    assert_eq!(
        out.len(),
        1,
        "the push is answered on the caller's connection"
    );
    assert_eq!(out[0].0, tag);
    let mut reply = import_parcel_for(tag, &out[0].1);
    let code = reply.read_int32().expect("reply status");
    if code != 0 {
        let msg = reply.read_string16().ok().flatten();
        panic!("launch push refused: code={code} msg={msg:?}");
    }
}

/// MPROC8: `bindApplication` reaches a freshly attached process **before** the
/// work the host queued for it while answering that attach.
///
/// AOSP's `ActivityManagerService.attachApplicationLocked` sends
/// `IApplicationThread.bindApplication` and only then runs
/// `mServices.attachApplicationLocked` (`realStartServiceLocked` →
/// `scheduleCreateService` + `scheduleBindService`). Everything the app receives
/// is ordered behind `BIND_APPLICATION` on its main looper because AMS sent it
/// first. A process started for a bound service gets both in the *same* attach —
/// there is no activity launch in between — so if the peer flushes the host's
/// deliveries first, `ActivityThread.handleCreateService` runs before
/// `handleBindApplication` and dies on the null `Instrumentation` (measured: the
/// bind-only scenario failed with exactly that NPE).
#[test]
fn bind_application_is_delivered_before_the_service_work_queued_at_attach() {
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.procb").unwrap();
    // The guest pushes the `bindApplication` payload it will run (its launch
    // protocol, unchanged).
    push_launch(
        &mut peer,
        1,
        raydo_binder_peer::peer::LAUNCH_PUSH_BIND,
        b"bind-application-bytes",
    );
    // The host queued a delivery for this process while it was answering the
    // attach — a bound service's `scheduleCreateService` has the same shape
    // (a `system -> app` one-way transaction to the app thread the attach
    // names). `IResultReceiver.send` stands in for it here so the test needs no
    // service table.
    const WIRE: u32 = 0x77;
    let delivery_code =
        raydo_aidl::lookup_by_name("com.android.internal.os.IResultReceiver", "send")
            .expect("IResultReceiver.send")
            .code;
    queue_result_delivery(&mut peer, java_binder_id(1, WIRE), 0);

    let activity = peer
        .host()
        .binder_for_descriptor("android.app.IActivityManager")
        .expect("the activity service is registered");
    let attach = request_for(
        1,
        NODE_TAG | activity.0,
        "android.app.IActivityManager",
        "attachApplication",
        &[Value::Binder(Some(java_binder_id(1, WIRE))), Value::Long(7)],
        0,
    );
    let out = peer.handle_tagged(1, attach);
    let shape: Vec<(u32, u32, u32)> = out.iter().map(|(dest, f)| (*dest, f.ty, f.code)).collect();
    let bind_at = out
        .iter()
        .position(|(dest, f)| {
            *dest == 1 && f.ty == F_TXN && f.code == raydo_binder_peer::peer::BIND_APPLICATION_CODE
        })
        .unwrap_or_else(|| panic!("no bindApplication delivery: {shape:?}"));
    let work_at = out
        .iter()
        .position(|(dest, f)| *dest == 1 && f.ty == F_TXN && f.code == delivery_code)
        .unwrap_or_else(|| panic!("no host delivery: {shape:?}"));
    assert!(
        bind_at < work_at,
        "`bindApplication` must be the first thing a starting process runs: {shape:?}"
    );
}

#[test]
fn disconnect_drops_completion_node_for_an_owned_untagged_listener() {
    use raydo_services::alarm_manager::{
        AlarmCompleteListenerNode, AlarmCompletion, ALARM_COMPLETE_LISTENER_DESCRIPTOR,
    };
    use std::sync::Arc;

    let mut peer = Peer::new();
    peer.register_process(2, "b").unwrap();
    let listener = peer
        .host()
        .binder_registry()
        .register_local("android.app.IAlarmListener");
    assert_eq!(listener.0 & raydo_services::host::GUEST_BINDER_TAG, 0);
    let host = peer.host_mut();
    assert!(host.set_binder_owner(listener, 2));
    assert_eq!(host.retain_binder(listener), 1);
    let completion = Arc::new(AlarmCompletion::new(7, listener));
    let dynamic_before = host.dynamic_objects();
    host.register_dynamic(
        ALARM_COMPLETE_LISTENER_DESCRIPTOR,
        Box::new(AlarmCompleteListenerNode::with_retained_listener(
            Arc::clone(&completion),
            listener,
        )),
    );
    assert_eq!(host.dynamic_objects(), dynamic_before + 1);
    let _ = host.take_released_binders();

    peer.disconnect_process(2);

    let host = peer.host_mut();
    assert_eq!(host.dynamic_objects(), dynamic_before);
    assert!(completion.is_detached());
    assert!(!completion.is_completed());
    assert_eq!(host.held_refs(listener), 0);
    assert!(host.take_released_binders().contains(&listener));
}

mod process_died_delivery {
    use super::*;
    use raydo_parcel::BinderId;
    use raydo_services::host::{CallResult, PendingDelivery, ServiceObject};
    use raydo_services::ServiceHost;
    use std::sync::{Arc, Mutex};

    struct FocusOwner {
        target: BinderId,
        dead: Arc<Mutex<Vec<i32>>>,
        pending: Vec<PendingDelivery>,
    }

    impl ServiceObject for FocusOwner {
        fn call(
            &mut self,
            _interface: &str,
            _method: &raydo_aidl::MethodInfo,
            _args: &[Value],
        ) -> raydo_services::Result<CallResult> {
            Ok(CallResult::default())
        }

        fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
            std::mem::take(&mut self.pending)
        }

        fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
            self.dead.lock().expect("dead pids").push(pid);
            self.pending.push(PendingDelivery {
                target: self.target,
                interface: "android.media.IAudioFocusDispatcher".into(),
                code: 1,
                method: "dispatchAudioFocusChange".into(),
                data: Parcel::new(),
            });
            Vec::new()
        }
    }

    #[test]
    fn a_delivery_queued_by_process_died_is_flushed_at_once() {
        let dead = Arc::new(Mutex::new(Vec::new()));
        let target = java_binder_id(TAG_PRIMARY, 0x21);
        let mut host = ServiceHost::new();
        host.register_dynamic(
            "android.media.IAudioFocusDispatcher",
            Box::new(FocusOwner {
                target,
                dead: Arc::clone(&dead),
                pending: Vec::new(),
            }),
        );
        let mut peer = Peer::with_host(host, None);
        peer.register_process_with_pid(TAG_PRIMARY, "app", 4100)
            .expect("primary");
        peer.register_process_with_pid(2, "app:remote", 4242)
            .expect("second process");

        peer.disconnect_process(2);
        assert_eq!(*dead.lock().expect("dead pids"), vec![4242]);

        let out = peer.flush_deliveries();
        assert_eq!(
            out.len(),
            1,
            "the focus regain must be flushed without a tick: {out:?}"
        );
        let (tag, frame) = &out[0];
        assert_eq!(*tag, TAG_PRIMARY);
        assert_eq!(frame.ty, F_TXN);
        assert_eq!(frame.target, 0x21);
        assert_eq!(frame.code, 1);
        assert!(peer.flush_deliveries().is_empty());
    }
}

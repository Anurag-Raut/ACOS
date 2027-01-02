//! MPROC3 step 3c: a binder that lives in another app process.
//!
//! The invariant these tests pin: a process never receives another process's
//! driver handle. It receives a *node* (a synthetic peer node), a transaction on
//! that node is forwarded to the process that owns the binder, the owner's reply
//! comes back to the caller with the caller's own sequence number, the owner's
//! death notifies every holder, and a holder that releases the node frees it once
//! its owner is gone.

use raydo_binder_peer::{
    import_parcel_for, java_binder_id, owner_process, Frame, Peer, FOREIGN_FLAG, F_REQ, F_RSP,
    F_TXN, JAVA_TAG, PING_TRANSACTION, TAG_PRIMARY,
};
use raydo_parcel::{BinderId, Parcel};

/// A host reply the peer has to route: it carries process `1`'s binder (wire 7)
/// and is destined for `dest`. Returns the frame plus the node the receiver gets.
fn app_binder_reply(peer: &mut Peer, dest: u32) -> (Frame, u64) {
    // The peer has to know the object exists and who owns it; a real session
    // learns that from the process's own `addService`/parcel.
    peer.host_mut().set_binder_owner(java_binder_id(1, 7), 1);
    let mut parcel = Parcel::new();
    parcel.write_strong_binder(java_binder_id(1, 7));
    let exported = peer.export_for_process(dest, &parcel);
    let node = exported
        .binder_ids()
        .into_iter()
        .map(|id| id.0)
        .find(|id| id & FOREIGN_FLAG == FOREIGN_FLAG)
        .expect("the reply carries a foreign node");
    let frame = raydo_binder_peer::frame_from_parcel(
        F_RSP,
        &Frame::plain(F_RSP, 7, 0, 0, 0, Vec::new()),
        &exported,
    );
    (frame, node)
}

fn peer_with_a_service() -> (Peer, Frame, u64) {
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.proc-b")
        .unwrap();
    let (reply, node) = app_binder_reply(&mut peer, TAG_PRIMARY);
    (peer, reply, node)
}

/// The binder id a reply frame carries, as the receiving driver would import it.
fn reply_binder(tag: u32, frame: &Frame) -> BinderId {
    import_parcel_for(tag, frame)
        .binder_ids()
        .into_iter()
        .next()
        .expect("the reply carries a binder")
}

#[test]
fn a_binder_of_another_process_reaches_the_caller_as_a_node() {
    let (peer, reply, node) = peer_with_a_service();
    assert_eq!(peer.foreign_owner(node), Some((1, 7)));
    assert_eq!(
        reply_binder(TAG_PRIMARY, &reply),
        BinderId(node),
        "the caller imports the node it was handed"
    );
    assert_eq!(
        peer.foreign_nodes(),
        vec![(node, 1, 7, vec![TAG_PRIMARY])],
        "the node names its owner and the process that holds it"
    );
    // The reply frame is a *node* on the wire (BINDER_TYPE_BINDER): the driver
    // maps it to a local handle, never to wire handle 7 of another process.
    assert_eq!(
        peer.host().binder_owner(java_binder_id(1, 7)),
        Some(1),
        "the object itself still belongs to process 1"
    );
}

#[test]
fn a_transaction_on_the_node_is_forwarded_to_the_owner() {
    let (mut peer, _, node) = peer_with_a_service();
    let req = Frame::plain(F_REQ, 42, PING_TRANSACTION, 0, node, Vec::new());
    let out = peer.handle_tagged(TAG_PRIMARY, req);
    let (dest, forwarded) = out
        .iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("the transaction was forwarded");
    assert_eq!(*dest, 1, "to the process that owns the binder");
    assert_eq!(
        forwarded.target, 7,
        "addressed by the owner's own wire handle"
    );
    assert_eq!(forwarded.code, PING_TRANSACTION);
    assert_eq!(peer.foreign_forwards, 1);
}

/// BINDERPID: a guest -> guest transaction reaches the owner with the
/// **caller's** identity, not `system_server`'s.
///
/// On a device the kernel delivers `sender_uid`/`sender_pid` straight from the
/// calling process. Here the peer relays the transaction, so it must restamp the
/// `F_TXN` with the caller's own uid and host-visible pid; otherwise the target
/// service's `Binder.getCallingUid()` would answer 1000 for a call that came
/// from another app.
#[test]
fn a_forwarded_transaction_names_the_calling_app_not_the_host() {
    let mut peer = Peer::new();
    // The caller is a real connection: tag 1 is announced with the pid the
    // kernel reported for its socket, and its package's uid comes from the
    // activity manager's record.
    peer.register_process_with_pid(1, "dev.acos.fixtures.helloviews", 4242)
        .expect("tag 1 connects");
    let (_, node) = app_binder_reply(&mut peer, TAG_PRIMARY);
    let uid = peer.process_uid(1).expect("the process's uid");
    let req = Frame::plain(F_REQ, 42, PING_TRANSACTION, 0, node, Vec::new());
    let out = peer.handle_tagged(1, req);
    let (dest, forwarded) = out
        .iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("the transaction was forwarded");
    assert_eq!(*dest, 1, "to the process that owns the binder");
    assert_eq!(
        (forwarded.sender_euid, forwarded.sender_pid),
        (uid as u32, 4242),
        "the owner must see the calling app's uid and pid"
    );
    assert_ne!(forwarded.sender_euid, 1000, "not system_server");
}

#[test]
fn a_forwarded_transaction_keeps_the_callers_guest_pid() {
    let mut peer = Peer::new();
    peer.register_process_with_pid(1, "dev.acos.fixtures.helloviews", 4242)
        .expect("tag 1 connects");
    let (_, node) = app_binder_reply(&mut peer, TAG_PRIMARY);
    let uid = peer.process_uid(1).expect("the process's uid");
    let req = Frame::plain(F_REQ, 42, PING_TRANSACTION, 0, node, Vec::new()).sent_by(2, 0);
    let (_, forwarded) = peer
        .handle_tagged(1, req)
        .into_iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("the transaction was forwarded");
    assert_eq!(
        (forwarded.sender_euid, forwarded.sender_pid),
        (uid as u32, 2),
        "the target must see the caller's namespace-local pid"
    );
}

#[test]
fn the_owners_reply_is_relayed_back_as_the_callers_reply() {
    let (mut peer, _, node) = peer_with_a_service();
    let req = Frame::plain(F_REQ, 42, PING_TRANSACTION, 0, node, Vec::new());
    let forwarded = peer
        .handle_tagged(TAG_PRIMARY, req)
        .into_iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("forwarded")
        .1;
    // The owner answers the *forwarded* sequence with its own parcel.
    let mut reply_parcel = Parcel::new();
    reply_parcel.write_int32(0x1234);
    let owner_reply = raydo_binder_peer::frame_from_parcel(
        raydo_binder_peer::F_REP,
        &Frame::plain(raydo_binder_peer::F_REP, forwarded.seq, 0, 0, 0, Vec::new()),
        &reply_parcel,
    );
    let out = peer.handle_tagged(1, owner_reply);
    let (dest, relayed) = out
        .iter()
        .find(|(_, f)| f.ty == F_RSP)
        .expect("the reply was relayed");
    assert_eq!(*dest, TAG_PRIMARY, "back to the caller");
    assert_eq!(relayed.seq, 42, "with the caller's own sequence number");
    let mut data = import_parcel_for(TAG_PRIMARY, relayed);
    data.set_data_position(0);
    assert_eq!(data.read_int32().unwrap(), 0x1234, "and the owner's parcel");
}

#[test]
fn an_owner_status_reply_is_relayed_as_a_status_reply() {
    let (mut peer, _, node) = peer_with_a_service();
    let req = Frame::plain(F_REQ, 42, PING_TRANSACTION, 0, node, Vec::new());
    let out = peer.handle_tagged(TAG_PRIMARY, req);
    let (_, forwarded) = out
        .iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("the transaction was forwarded");
    let status = (-2147483646i32).to_le_bytes().to_vec();
    let owner_reply = Frame::plain(
        raydo_binder_peer::F_REP,
        forwarded.seq,
        0,
        raydo_binder_peer::TF_STATUS_CODE,
        0,
        status.clone(),
    );
    let out = peer.handle_tagged(1, owner_reply);
    let (dest, relayed) = out
        .iter()
        .find(|(_, f)| f.ty == F_RSP)
        .expect("the status reply was relayed");
    assert_eq!(*dest, TAG_PRIMARY);
    assert_eq!(relayed.seq, 42, "with the caller's own sequence number");
    assert_eq!(relayed.code, 0);
    assert_eq!(relayed.flags & raydo_binder_peer::TF_STATUS_CODE, raydo_binder_peer::TF_STATUS_CODE);
    assert_eq!(relayed.data, status, "the status payload is unchanged");
}

#[test]
fn a_one_way_transaction_is_forwarded_without_a_pending_reply() {
    let (mut peer, _, node) = peer_with_a_service();
    let req = Frame::plain(
        F_REQ,
        43,
        PING_TRANSACTION,
        raydo_binder_peer::TF_ONE_WAY,
        node,
        Vec::new(),
    );
    let out = peer.handle_tagged(TAG_PRIMARY, req);
    assert!(out.iter().any(|(dest, f)| *dest == 1 && f.ty == F_TXN));
    assert_eq!(peer.foreign_forwards, 1);
    // Nothing is waiting for a reply, so a stray F_REP must not be relayed.
    let stray = Frame::plain(raydo_binder_peer::F_REP, 1, 0, 0, 0, Vec::new());
    assert!(peer
        .handle_tagged(1, stray)
        .iter()
        .all(|(_, f)| f.ty != F_RSP));
}

#[test]
fn a_transaction_on_a_dead_owners_node_is_a_structured_refusal() {
    let (mut peer, _, node) = peer_with_a_service();
    peer.disconnect_process(1);
    let req = Frame::plain(F_REQ, 44, PING_TRANSACTION, 0, node, Vec::new());
    let out = peer.handle_tagged(TAG_PRIMARY, req);
    let (dest, reply) = out
        .iter()
        .find(|(_, f)| f.ty == F_RSP)
        .expect("a refusal, never a hang");
    assert_eq!(*dest, TAG_PRIMARY);
    assert_eq!(reply.seq, 44);
    let mut parcel = import_parcel_for(TAG_PRIMARY, reply);
    parcel.set_data_position(0);
    assert_ne!(
        parcel.read_int32().unwrap(),
        0,
        "a binder exception, not a success"
    );
    assert_eq!(peer.foreign_dead, 1);
}

#[test]
fn the_owner_dying_notifies_every_holder() {
    let (mut peer, _, node) = peer_with_a_service();
    peer.register_process(2, "dev.acos.fixtures.proc-c")
        .unwrap();
    // Process 2 asks for the same object: one node, two holders.
    assert_eq!(peer.foreign_node(1, 7, 2), Some(node));
    assert_eq!(peer.foreign_nodes()[0].3, vec![TAG_PRIMARY, 2]);

    peer.disconnect_process(1);
    let deaths: Vec<(u32, u64)> = peer
        .take_death_frames()
        .into_iter()
        .filter(|(_, f)| f.ty == raydo_binder_peer::F_DEATH)
        .map(|(dest, f)| (dest, f.target))
        .collect();
    assert_eq!(deaths, vec![(TAG_PRIMARY, node), (2, node)]);
    // The dead proxy stays addressable (a late call must fail, not resolve to a
    // reused handle); it is freed when its last holder releases it.
    assert_eq!(peer.foreign_owner(node), Some((1, 7)));
    assert_eq!(peer.foreign_node_count(), 1);
}

#[test]
fn a_request_waiting_on_a_dying_owner_is_refused_not_dropped() {
    let (mut peer, _, node) = peer_with_a_service();
    let req = Frame::plain(F_REQ, 45, PING_TRANSACTION, 0, node, Vec::new());
    let forwarded = peer
        .handle_tagged(TAG_PRIMARY, req)
        .into_iter()
        .find(|(_, f)| f.ty == F_TXN)
        .expect("forwarded")
        .1;
    assert!(forwarded.seq > 0);
    peer.disconnect_process(1);
    let out = peer.take_death_frames();
    let (dest, reply) = out
        .iter()
        .find(|(_, f)| f.ty == F_RSP)
        .expect("the waiting caller is answered");
    assert_eq!(*dest, TAG_PRIMARY);
    assert_eq!(reply.seq, 45);
    assert_eq!(peer.foreign_dead, 1);
}

#[test]
fn releasing_the_last_holder_frees_the_node_once_its_owner_is_gone() {
    let (mut peer, _, node) = peer_with_a_service();
    // Another process holds the same object: the caller's release keeps the node.
    peer.register_process(2, "dev.acos.fixtures.proc-c")
        .unwrap();
    assert_eq!(peer.foreign_node(1, 7, 2), Some(node));
    assert!(!peer.release_foreign_holder(node, TAG_PRIMARY));
    assert_eq!(peer.foreign_node_count(), 1);
    peer.disconnect_process(1);
    assert!(
        peer.release_foreign_holder(node, 2),
        "the last holder frees it"
    );
    assert_eq!(peer.foreign_node_count(), 0);
    assert_eq!(peer.foreign_released, 1);
}

#[test]
fn the_same_object_gets_one_node_whatever_the_number_of_holders() {
    let (mut peer, _, node) = peer_with_a_service();
    peer.register_process(2, "dev.acos.fixtures.proc-c")
        .unwrap();
    let again = peer.foreign_node(1, 7, TAG_PRIMARY);
    assert_eq!(again, Some(node), "the caller keeps the same node");
    assert_eq!(
        peer.foreign_node(1, 7, 2),
        Some(node),
        "and so does a second holder"
    );
    assert_eq!(
        peer.foreign_node(1, 8, TAG_PRIMARY),
        Some(FOREIGN_FLAG | 2),
        "a different binder is a different node"
    );
    assert_eq!(peer.foreign_node_count(), 2);
}

#[test]
fn a_local_binder_stays_a_wire_handle() {
    // The pre-MPROC3 path must be unchanged: a process's own binder reaches it as
    // its own handle, not as a node.
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.proc-b")
        .unwrap();
    peer.host_mut().set_binder_owner(java_binder_id(1, 7), 1);
    let mut parcel = Parcel::new();
    parcel.write_strong_binder(java_binder_id(1, 7));
    let exported = peer.export_for_process(1, &parcel);
    let id = exported.binder_ids().into_iter().next().expect("binder");
    assert_eq!(
        id.0 & JAVA_TAG,
        JAVA_TAG,
        "still a Java handle, got {:#x}",
        id.0
    );
    assert_eq!(owner_process(id), Some(1));
    assert_eq!(peer.foreign_node_count(), 0);
}

#[test]
fn a_bundle_with_a_binder_has_its_exact_wire_length_and_a_foreign_node() {
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.proc-b")
        .unwrap();
    peer.host_mut().set_binder_owner(java_binder_id(1, 7), 1);
    let mut bundle = raydo_services::Bundle::new();
    bundle.put(
        "remote",
        raydo_services::value::Value::Binder(Some(java_binder_id(1, 7))),
    );
    let mut parcel = Parcel::new();
    raydo_services::parcelable::write_bundle(&mut parcel, Some(&bundle)).unwrap();
    let exported = peer.export_for_process(TAG_PRIMARY, &parcel);
    let frame = raydo_binder_peer::frame_from_parcel(
        F_TXN,
        &Frame::plain(F_TXN, 7, 0, 0, 0, Vec::new()),
        &exported,
    );
    let declared = i32::from_le_bytes(frame.data[..4].try_into().unwrap());
    assert_eq!(
        declared as usize,
        frame.data.len() - 8,
        "AOSP skips the bundle by this length, stability record included"
    );
    let id = reply_binder(TAG_PRIMARY, &frame);
    assert_eq!(peer.foreign_owner(id.0), Some((1, 7)));
}

#[test]
fn a_synthetic_node_passed_back_to_the_peer_resolves_to_the_owners_binder() {
    let mut peer = Peer::new();
    peer.register_process(1, "dev.acos.fixtures.proc-b")
        .unwrap();
    let (_reply, node) = app_binder_reply(&mut peer, TAG_PRIMARY);
    let mut parcel = Parcel::new();
    parcel.write_strong_binder(BinderId(node));
    let frame = raydo_binder_peer::frame_from_parcel(
        F_REQ,
        &Frame::plain(F_REQ, 1, PING_TRANSACTION, 0, 0, Vec::new()),
        &parcel,
    );
    let imported = peer.import_parcel_for(TAG_PRIMARY, &frame);
    assert_eq!(
        imported.binder_ids(),
        vec![java_binder_id(1, 7)],
        "a node handed back to the host names the owner's canonical binder"
    );
}

#[test]
fn guest_unref_releases_a_foreign_node_without_an_unsupported_record() {
    let (mut peer, _, node) = peer_with_a_service();
    let unref = Frame::plain(raydo_binder_peer::F_UNREF, 0, 0, 0, node, Vec::new());
    let out = peer.handle_tagged(TAG_PRIMARY, unref);
    assert!(out.is_empty());
    assert_eq!(peer.foreign_node_count(), 0);
    assert_eq!(peer.foreign_released, 1);
    assert!(peer.unsupported.is_empty());
}

#[test]
fn guest_unref_keeps_a_foreign_node_held_by_another_process() {
    let (mut peer, _, node) = peer_with_a_service();
    peer.register_process(2, "dev.acos.fixtures.proc-c")
        .unwrap();
    assert_eq!(peer.foreign_node(1, 7, 2), Some(node));
    let unref = Frame::plain(raydo_binder_peer::F_UNREF, 0, 0, 0, node, Vec::new());
    peer.handle_tagged(TAG_PRIMARY, unref);
    assert_eq!(peer.foreign_node_count(), 1);
    assert_eq!(peer.foreign_nodes()[0].3, vec![2]);
    assert!(peer.unsupported.is_empty());
}

//! End-to-end wire tests for `IPackageInstaller` and `IPackageInstallerSession`.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::{BinderId, Parcel};
use raydo_services::alarm_manager::AlarmRecord;
use raydo_services::ams::{BroadcastSender, Extra, IntentFacts, ReceiverFilter};
use raydo_services::extras::ShortcutState;
use raydo_services::job_info::JobInfoFacts;
use raydo_services::job_scheduler::JobRecord;
use raydo_services::exception::{
    EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY, NO_EXCEPTION,
};
use raydo_services::host::GUEST_BINDER_TAG;
use raydo_services::package_installer::{
    PackageInstallerConfig, PackageLifecycleEvent, PACKAGE_INSTALLER_CALLBACK_DESCRIPTOR,
    PACKAGE_INSTALLER_DESCRIPTOR, PACKAGE_INSTALLER_SESSION_DESCRIPTOR,
};
use raydo_services::permissions::{PERMISSION_DENIED, PERMISSION_GRANTED};
use raydo_services::pms::FIXTURE_UID;
use raydo_services::{ServiceError, ServiceHost};

const IPACKAGE_MANAGER: &str = "android.content.pm.IPackageManager";
const CODE_GET_PACKAGE_INSTALLER: u32 = 133;
const TX_CREATE_SESSION: u32 = 1;
const TX_UPDATE_SESSION_APP_LABEL: u32 = 3;
const TX_ABANDON_SESSION: u32 = 4;
const TX_OPEN_SESSION: u32 = 5;
const TX_GET_SESSION_INFO: u32 = 6;
const TX_GET_ALL_SESSIONS: u32 = 7;
const TX_GET_MY_SESSIONS: u32 = 8;
const TX_REGISTER_CALLBACK: u32 = 10;
const TX_UNINSTALL: u32 = 12;
const TX_SET_PERMISSIONS_RESULT: u32 = 15;

const TX_SESSION_SET_CLIENT_PROGRESS: u32 = 1;
const TX_SESSION_ADD_CLIENT_PROGRESS: u32 = 2;
const TX_SESSION_GET_NAMES: u32 = 3;
const TX_SESSION_OPEN_WRITE: u32 = 4;
const TX_SESSION_OPEN_READ: u32 = 5;
const TX_SESSION_WRITE: u32 = 6;
const TX_SESSION_REMOVE_SPLIT: u32 = 10;
const TX_SESSION_CLOSE: u32 = 11;
const TX_SESSION_COMMIT: u32 = 12;
const TX_SESSION_ABANDON: u32 = 14;
const TX_SESSION_SEAL: u32 = 15;
const TX_SESSION_IS_MULTI_PACKAGE: u32 = 20;
const TX_SESSION_REQUEST_USER_PREAPPROVAL: u32 = 27;

const OWN_PACKAGE: &str = "dev.acos.fixtures.helloviews";
const TARGET_PACKAGE: &str = "dev.acos.fixtures.counter";
const PKG_TARGET: &str = "dev.acos.fixtures.pkgtarget";
const USER_SYSTEM: i32 = 0;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct CallingGuard;

impl CallingGuard {
    fn enter(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for CallingGuard {
    fn drop(&mut self) {
        let _ = pop_calling_identity();
    }
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("raydo-pi-test-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp root");
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn req(descriptor: &str, build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(descriptor).expect("token");
    build(&mut p);
    p.set_data_position(0);
    p
}

fn counter_apk_bytes() -> Option<Vec<u8>> {
    let path = raydo_services::workspace_path("fixtures/build/apps/counter.apk")?;
    std::fs::read(path).ok()
}

fn write_session_params(p: &mut Parcel, mode: i32, app_pkg: Option<&str>, size_bytes: i64) {
    p.write_int32(1);
    p.write_int32(mode);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int64(size_bytes);
    match app_pkg {
        Some(s) => p.write_string16(s).unwrap(),
        None => p.write_int32(-1),
    }
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(-1);
    p.write_int32(3);
    p.write_int32(-1);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int64(-1);
    p.write_int32(-1);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int32(0);
    p.write_int32(0);
}

fn installer_binder(host: &mut ServiceHost) -> BinderId {
    let pms = host
        .binder_for_descriptor(IPACKAGE_MANAGER)
        .expect("IPackageManager");
    let mut data = req(IPACKAGE_MANAGER, |_| {});
    let mut reply = Parcel::new();
    host.transact(pms, CODE_GET_PACKAGE_INSTALLER, &mut data, &mut reply, 0)
        .expect("getPackageInstaller");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), NO_EXCEPTION);
    reply.read_strong_binder().unwrap().unwrap()
}

fn make_broadcast_status_sender(
    host: &mut ServiceHost,
    receiver: BinderId,
    _uid: u32,
    action: &str,
) -> BinderId {
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    let _ = guard.ams.register_receiver(
        receiver.0,
        OWN_PACKAGE,
        vec![action.to_string()],
        Vec::new(),
        0,
    );
    let intent = IntentFacts::action(action);
    let sender = guard
        .ams
        .intent_senders
        .get_intent_sender(
            1,
            OWN_PACKAGE,
            0,
            0,
            vec![intent],
            vec![None],
            None,
            BroadcastSender::system(),
        )
        .expect("get_intent_sender")
        .expect("sender handle");
    drop(guard);
    host.install_pending_nodes();
    BinderId(sender)
}

fn send_via_file_bridge(reply: &mut Parcel, bytes: &[u8]) {
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), NO_EXCEPTION);
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(reply.read_int32().unwrap(), 0);
    let raw_fd = reply.read_file_descriptor().unwrap().expect("fd");
    let owned = reply
        .borrowed_file_descriptor(raw_fd)
        .expect("borrowed fd")
        .try_clone_to_owned()
        .expect("dup fd");
    let mut stream = UnixStream::from(owned);
    for chunk in bytes.chunks(16 * 1024) {
        let mut hdr = [0u8; 8];
        hdr[0..4].copy_from_slice(&1i32.to_be_bytes());
        hdr[4..8].copy_from_slice(&(chunk.len() as i32).to_be_bytes());
        stream.write_all(&hdr).unwrap();
        stream.write_all(chunk).unwrap();
    }
    let mut fsync_hdr = [0u8; 8];
    fsync_hdr[0..4].copy_from_slice(&2i32.to_be_bytes());
    stream.write_all(&fsync_hdr).unwrap();
    let mut ack = [0u8; 8];
    stream.read_exact(&mut ack).unwrap();
    assert_eq!(ack, fsync_hdr);

    let mut close_hdr = [0u8; 8];
    close_hdr[0..4].copy_from_slice(&3i32.to_be_bytes());
    stream.write_all(&close_hdr).unwrap();
    stream.read_exact(&mut ack).unwrap();
    assert_eq!(ack, close_hdr);
}

fn create_and_open_session(
    host: &mut ServiceHost,
    installer: BinderId,
    uid: u32,
    installer_pkg: &str,
    size_bytes: i64,
) -> (i32, BinderId) {
    create_and_open_session_mode(host, installer, uid, installer_pkg, size_bytes, 1)
}

fn create_and_open_session_mode(
    host: &mut ServiceHost,
    installer: BinderId,
    uid: u32,
    installer_pkg: &str,
    size_bytes: i64,
    mode: i32,
) -> (i32, BinderId) {
    let _g = CallingGuard::enter(uid, 42);
    let mut data = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
        write_session_params(d, mode, None, size_bytes);
        d.write_string16(installer_pkg).unwrap();
        d.write_int32(-1);
        d.write_int32(USER_SYSTEM);
    });
    let mut reply = Parcel::new();
    host.transact(installer, TX_CREATE_SESSION, &mut data, &mut reply, 0)
        .expect("createSession");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), NO_EXCEPTION);
    let session_id = reply.read_int32().unwrap();
    assert!(session_id > 0);

    let mut open_data = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
        d.write_int32(session_id);
    });
    let mut open_reply = Parcel::new();
    host.transact(installer, TX_OPEN_SESSION, &mut open_data, &mut open_reply, 0)
        .expect("openSession");
    open_reply.set_data_position(0);
    assert_eq!(open_reply.read_int32().unwrap(), NO_EXCEPTION);
    let session_binder = open_reply.read_strong_binder().unwrap().unwrap();
    (session_id, session_binder)
}


fn reverse_write_request(name: &str, fd: impl AsFd, offset: i64, length: i64) -> Parcel {
    req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
        d.write_string16(name).unwrap();
        d.write_int64(offset);
        d.write_int64(length);
        d.write_int32(1);
        d.write_int32(0);
        d.write_dup_file_descriptor(fd.as_fd()).unwrap();
    })
}

fn stage_bytes(
    host: &mut ServiceHost,
    session: BinderId,
    name: &str,
    bytes: &[u8],
    uid: u32,
) {
    let _g = CallingGuard::enter(uid, 42);
    let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
        d.write_string16(name).unwrap();
        d.write_int64(0);
        d.write_int64(bytes.len() as i64);
    });
    let mut ow_reply = Parcel::new();
    host.transact(session, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
        .unwrap();
    send_via_file_bridge(&mut ow_reply, bytes);
}

fn wait_commit_idle(host: &ServiceHost) {
    let state = host.package_installer_state().expect("package installer state");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_commit_idle()
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "commit worker did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn commit_session(
    host: &mut ServiceHost,
    session: BinderId,
    sender: BinderId,
    uid: u32,
    pid: i32,
) {
    let _g = CallingGuard::enter(uid, pid);
    let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
        d.write_int32(1);
        d.write_strong_binder(sender);
        d.write_int32(0);
    });
    let mut reply = Parcel::new();
    host.transact(session, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
        .unwrap();
    wait_commit_idle(host);
}

fn request_preapproval(
    host: &mut ServiceHost,
    session: BinderId,
    sender: BinderId,
    uid: u32,
    label: &str,
    package_name: &str,
) {
    let _g = CallingGuard::enter(uid, 42);
    let mut preapproval = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
        d.write_int32(1);
        d.write_byte(0);
        d.write_int32(1);
        d.write_string8(label).unwrap();
        d.write_string8("en_US").unwrap();
        d.write_string8(package_name).unwrap();
        d.write_int32(1);
        d.write_strong_binder(sender);
    });
    let mut reply = Parcel::new();
    host.transact(
        session,
        TX_SESSION_REQUEST_USER_PREAPPROVAL,
        &mut preapproval,
        &mut reply,
        0,
    )
    .unwrap();
}

fn set_permissions_result(host: &mut ServiceHost, installer: BinderId, session_id: i32, accepted: bool) {
    let _g = CallingGuard::enter(1000, 1);
    let mut result = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
        d.write_int32(session_id);
        d.write_int32(i32::from(accepted));
    });
    let mut reply = Parcel::new();
    host.transact(installer, TX_SET_PERMISSIONS_RESULT, &mut result, &mut reply, 0)
        .unwrap();
    wait_commit_idle(host);
}

fn receiver_intents(host: &mut ServiceHost, receiver: BinderId) -> Vec<IntentFacts> {
    drain_all_receiver_intents(host)
        .into_iter()
        .filter(|(target, _)| *target == receiver)
        .map(|(_, intent)| intent)
        .collect()
}

fn drain_all_receiver_intents(host: &mut ServiceHost) -> Vec<(BinderId, IntentFacts)> {
    let _ = host.ensure("android.app.IActivityManager");
    let deliveries = host.take_deliveries();
    deliveries
        .into_iter()
        .filter(|delivery| delivery.interface == "android.content.IIntentReceiver")
        .map(|delivery| {
            let mut data = delivery.data.clone();
            data.set_data_position(0);
            data.enforce_interface("android.content.IIntentReceiver")
                .expect("performReceive token");
            assert_eq!(data.read_int32().unwrap(), 1);
            let intent = raydo_services::parcelable::read_intent(&mut data).expect("intent");
            (delivery.target, IntentFacts::from_parcelable(&intent))
        })
        .collect()
}


fn register_test_receiver(
    host: &mut ServiceHost,
    binder: BinderId,
    package: &str,
    uid: u32,
    actions: &[&str],
) {
    register_test_receiver_with_schemes(host, binder, package, uid, actions, &["package"]);
}

fn register_test_receiver_with_schemes(
    host: &mut ServiceHost,
    binder: BinderId,
    package: &str,
    uid: u32,
    actions: &[&str],
    schemes: &[&str],
) {
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    guard.ams.install_accepted_receiver(
        binder.0,
        package,
        uid,
        None,
        ReceiverFilter {
            actions: actions.iter().map(|action| (*action).to_string()).collect(),
            schemes: schemes.iter().map(|scheme| (*scheme).to_string()).collect(),
            ..ReceiverFilter::default()
        },
        0,
    );
}

fn package_actions() -> &'static [&'static str] {
    &[
        "android.intent.action.PACKAGE_ADDED",
        "android.intent.action.PACKAGE_REMOVED",
        "android.intent.action.PACKAGE_REPLACED",
        "android.intent.action.PACKAGE_FULLY_REMOVED",
        "android.intent.action.PACKAGE_REMOVED_INTERNAL",
        "android.intent.action.MY_PACKAGE_REPLACED",
        "android.intent.action.UID_REMOVED",
    ]
}

fn package_owner_uid(host: &ServiceHost, package: &str) -> u32 {
    host.pms_state_arc()
        .expect("pms")
        .lock()
        .unwrap()
        .lookup(Some(package))
        .map(|record| record.app.uid as u32)
        .expect("package owner uid")
}

fn install_counter(host: &mut ServiceHost, installer: BinderId, bytes: &[u8]) -> (i32, BinderId) {
    let (sid, session) = create_and_open_session(host, installer, 1000, OWN_PACKAGE, bytes.len() as i64);
    stage_bytes(host, session, "base.apk", bytes, 1000);
    let receiver = BinderId(GUEST_BINDER_TAG | 0x9f10);
    let sender = make_broadcast_status_sender(host, receiver, 1000, "test.INSTALL");
    commit_session(host, session, sender, 1000, 10);
    (sid, session)
}

fn pkg_installer_asset(name: &str) -> Option<PathBuf> {
    raydo_services::workspace_path(&format!(
        "fixtures/build/apps/pkg-installer-work/assets/{name}"
    ))
}

#[test]
fn full_privileged_install_update_and_uninstall_lifecycle() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
        false,
        "package_installer_sessions",
        "fixtures/build/apps/counter.apk is missing",
    );
        return;
    };
    let tmp = TempRoot::new("lifecycle");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let cb = BinderId(GUEST_BINDER_TAG | 0x9001);
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut reg = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_strong_binder(cb);
            d.write_int32(USER_SYSTEM);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_REGISTER_CALLBACK, &mut reg, &mut reply, 0)
            .unwrap();
    }

    let (session_id, session) =
        create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, apk_bytes.len() as i64);

    {
        let _g = CallingGuard::enter(1000, 10);
        let mut label_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(session_id);
            d.write_string16("Counter App").unwrap();
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_UPDATE_SESSION_APP_LABEL, &mut label_req, &mut reply, 0)
            .unwrap();

        let mut prog = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_float(0.25);
        });
        host.transact(session, TX_SESSION_SET_CLIENT_PROGRESS, &mut prog, &mut reply, 0)
            .unwrap();

        let mut add_prog = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_float(0.25);
        });
        host.transact(session, TX_SESSION_ADD_CLIENT_PROGRESS, &mut add_prog, &mut reply, 0)
            .unwrap();

        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(apk_bytes.len() as i64);
        });
        let mut ow_reply = Parcel::new();
        host.transact(session, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
            .unwrap();
        send_via_file_bridge(&mut ow_reply, &apk_bytes);

        let mut names_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let mut names_reply = Parcel::new();
        host.transact(session, TX_SESSION_GET_NAMES, &mut names_req, &mut names_reply, 0)
            .unwrap();
        names_reply.set_data_position(0);
        assert_eq!(names_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(names_reply.read_int32().unwrap(), 1);
        assert_eq!(names_reply.read_string16().unwrap().as_deref(), Some("base.apk"));

        let mut or_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
        });
        let mut or_reply = Parcel::new();
        host.transact(session, TX_SESSION_OPEN_READ, &mut or_req, &mut or_reply, 0)
            .unwrap();
        or_reply.set_data_position(0);
        assert_eq!(or_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(or_reply.read_int32().unwrap(), 1);
        assert_eq!(or_reply.read_int32().unwrap(), 0);
        let read_raw = or_reply.read_file_descriptor().unwrap().unwrap();
        let mut read_file = std::fs::File::from(
            or_reply
                .borrowed_file_descriptor(read_raw)
                .unwrap()
                .try_clone_to_owned()
                .unwrap(),
        );
        let mut roundtrip = Vec::new();
        read_file.read_to_end(&mut roundtrip).unwrap();
        assert_eq!(roundtrip, apk_bytes);

        let mut multi_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let mut multi_reply = Parcel::new();
        host.transact(session, TX_SESSION_IS_MULTI_PACKAGE, &mut multi_req, &mut multi_reply, 0)
            .unwrap();
        multi_reply.set_data_position(0);
        assert_eq!(multi_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(multi_reply.read_int32().unwrap(), 0);

        let mut info_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(session_id);
        });
        let mut info_reply = Parcel::new();
        host.transact(installer, TX_GET_SESSION_INFO, &mut info_req, &mut info_reply, 0)
            .unwrap();
        info_reply.set_data_position(0);
        assert_eq!(info_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(info_reply.read_int32().unwrap(), 1);
        assert_eq!(info_reply.read_int32().unwrap(), session_id);

        let mut all_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(USER_SYSTEM);
        });
        let mut all_reply = Parcel::new();
        host.transact(installer, TX_GET_ALL_SESSIONS, &mut all_req, &mut all_reply, 0)
            .unwrap();
        all_reply.set_data_position(0);
        assert_eq!(all_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(all_reply.read_int32().unwrap(), 1);
        assert_eq!(all_reply.read_int32().unwrap(), 1);
    }

    let status_rcv = BinderId(GUEST_BINDER_TAG | 0x9002);
    let sender = make_broadcast_status_sender(&mut host, status_rcv, 1000, "test.INSTALL_STATUS");
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(sender);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        host.transact(session, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .unwrap();
    }

    let events = host.drain_package_lifecycle_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        PackageLifecycleEvent::Installed {
            package, replacing, ..
        } => {
            assert_eq!(package, TARGET_PACKAGE);
            assert!(!replacing);
        }
        other => panic!("expected Installed, got {other:?}"),
    }

    let deliveries = host.take_deliveries();
    assert!(
        deliveries.iter().any(|d| d.interface == PACKAGE_INSTALLER_CALLBACK_DESCRIPTOR
            && d.method == "onSessionFinished"),
        "expected onSessionFinished callback delivery"
    );

    let installed = host.pms_state_snapshot_has(TARGET_PACKAGE);
    assert!(installed, "target package must be installed in PMS");

    let uninst_sender =
        make_broadcast_status_sender(&mut host, status_rcv, 1000, "test.UNINSTALL_STATUS");
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut uninst = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_string8(TARGET_PACKAGE).unwrap();
            d.write_int64(-1);
            d.write_string16(OWN_PACKAGE).unwrap();
            d.write_int32(0);
            d.write_int32(1);
            d.write_strong_binder(uninst_sender);
            d.write_int32(USER_SYSTEM);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_UNINSTALL, &mut uninst, &mut reply, 0)
            .unwrap();
    }
    let removed_events = host.drain_package_lifecycle_events();
    assert!(matches!(
        removed_events.as_slice(),
        [PackageLifecycleEvent::Removed { package, .. }] if package == TARGET_PACKAGE
    ));
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
}

#[test]
fn rejects_path_traversal_oversized_writes_and_tampered_signatures() {
    let Some(mut tampered) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
        false,
        "package_installer_sessions",
        "fixtures/build/apps/counter.apk is missing",
    );
        return;
    };
    let tmp = TempRoot::new("security");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        max_session_bytes: 1024 * 1024,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let (_session_id, session) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);

    for bad_name in ["../evil.apk", "sub/base.apk", "..", ".", "", "a\\b.apk"] {
        let _g = CallingGuard::enter(1000, 10);
        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16(bad_name).unwrap();
            d.write_int64(0);
            d.write_int64(10);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(session, TX_SESSION_OPEN_WRITE, &mut ow, &mut reply, 0)
            .expect_err(&format!("bad name {bad_name} must fail"));
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    }

    {
        let _g = CallingGuard::enter(1000, 10);
        let mut huge = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(2 * 1024 * 1024);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(session, TX_SESSION_OPEN_WRITE, &mut huge, &mut reply, 0)
            .expect_err("oversized write must fail");
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    }

    tampered[64] ^= 0xff;
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(tampered.len() as i64);
        });
        let mut ow_reply = Parcel::new();
        host.transact(session, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
            .unwrap();
        send_via_file_bridge(&mut ow_reply, &tampered);

        let sender = make_broadcast_status_sender(
            &mut host,
            BinderId(GUEST_BINDER_TAG | 0x9101),
            1000,
            "test.BAD_SIG",
        );
        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(sender);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        host.transact(session, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .unwrap();
    }
    assert!(host.drain_package_lifecycle_events().is_empty());
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
}

#[test]
fn user_confirmation_flow_requires_stock_installer_and_honors_consent() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
        false,
        "package_installer_sessions",
        "fixtures/build/apps/counter.apk is missing",
    );
        return;
    };
    let tmp = TempRoot::new("consent");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: None,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;

    let (_sid0, s0) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let sender0 = make_broadcast_status_sender(
        &mut host,
        BinderId(GUEST_BINDER_TAG | 0x9201),
        own_uid,
        "test.NO_INSTALLER_UI",
    );
    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(apk_bytes.len() as i64);
        });
        let mut ow_reply = Parcel::new();
        host.transact(s0, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
            .unwrap();
        send_via_file_bridge(&mut ow_reply, &apk_bytes);

        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(sender0);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(s0, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .expect_err("without installer app, commit must answer unsupported");
        assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }));
    }

    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: Some("com.google.android.packageinstaller".to_string()),
        ..PackageInstallerConfig::default()
    });

    let (sid_deny, s_deny) =
        create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let sender_deny = make_broadcast_status_sender(
        &mut host,
        BinderId(GUEST_BINDER_TAG | 0x9202),
        own_uid,
        "test.DENY",
    );
    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(apk_bytes.len() as i64);
        });
        let mut ow_reply = Parcel::new();
        host.transact(s_deny, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
            .unwrap();
        send_via_file_bridge(&mut ow_reply, &apk_bytes);

        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(sender_deny);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        host.transact(s_deny, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .unwrap();
    }
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));

    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut unpriv = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid_deny);
            d.write_int32(1);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(installer, TX_SET_PERMISSIONS_RESULT, &mut unpriv, &mut reply, 0)
            .expect_err("unprivileged setPermissionsResult must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
    }

    {
        let _g = CallingGuard::enter(1000, 1);
        let mut deny = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid_deny);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_SET_PERMISSIONS_RESULT, &mut deny, &mut reply, 0)
            .unwrap();
    }
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));

    let (sid_ok, s_ok) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let sender_ok = make_broadcast_status_sender(
        &mut host,
        BinderId(GUEST_BINDER_TAG | 0x9203),
        own_uid,
        "test.ACCEPT",
    );
    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut ow = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(apk_bytes.len() as i64);
        });
        let mut ow_reply = Parcel::new();
        host.transact(s_ok, TX_SESSION_OPEN_WRITE, &mut ow, &mut ow_reply, 0)
            .unwrap();
        send_via_file_bridge(&mut ow_reply, &apk_bytes);

        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(sender_ok);
            d.write_int32(0);
        });
        let mut reply = Parcel::new();
        host.transact(s_ok, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .unwrap();
    }
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
    {
        let _g = CallingGuard::enter(1000, 1);
        let mut accept = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid_ok);
            d.write_int32(1);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_SET_PERMISSIONS_RESULT, &mut accept, &mut reply, 0)
            .unwrap();
    }
    wait_commit_idle(&host);
    assert!(host.pms_state_snapshot_has(TARGET_PACKAGE));
}

#[test]
fn preapproval_requires_consent_and_commit_installs_without_second_prompt() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
             false,
            "package_installer_sessions",
            "fixtures/build/apps/counter.apk is missing",
        );
        return;
    };
    let tmp = TempRoot::new("preapproval-ok");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: Some("com.google.android.packageinstaller".to_string()),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    stage_bytes(&mut host, session, "base.apk", &apk_bytes, own_uid);

    let preapproval_rx = BinderId(GUEST_BINDER_TAG | 0x9251);
    let preapproval_sender = make_broadcast_status_sender(
        &mut host,
        preapproval_rx,
        own_uid,
        "test.PREAPPROVAL",
    );
    request_preapproval(
        &mut host,
        session,
        preapproval_sender,
        own_uid,
        "Counter",
        TARGET_PACKAGE,
    );

    let intents = receiver_intents(&mut host, preapproval_rx);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(-1))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PRE_APPROVAL"),
        Some(&Extra::Bool(true))
    );
    let confirm = match intents[0].extras.get("android.intent.extra.INTENT") {
        Some(Extra::Parcelable(parcelable)) => IntentFacts::from_parcelable(parcelable),
        other => panic!("expected confirm intent, got {other:?}"),
    };
    assert_eq!(
        confirm.action.as_deref(),
        Some("android.content.pm.action.CONFIRM_PRE_APPROVAL")
    );
    assert_eq!(
        confirm.package.as_deref(),
        Some("com.google.android.packageinstaller")
    );
    assert_eq!(
        confirm.extras.get("android.content.pm.extra.SESSION_ID"),
        Some(&Extra::Int(sid))
    );
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));

    set_permissions_result(&mut host, installer, sid, true);
    let intents = receiver_intents(&mut host, preapproval_rx);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(0))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(1))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PRE_APPROVAL"),
        Some(&Extra::Bool(true))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PACKAGE_NAME"),
        Some(&Extra::String(TARGET_PACKAGE.to_string()))
    );
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));

    let commit_rx = BinderId(GUEST_BINDER_TAG | 0x9252);
    let commit_sender = make_broadcast_status_sender(
        &mut host,
        commit_rx,
        own_uid,
        "test.PREAPPROVAL_COMMIT",
    );
    commit_session(&mut host, session, commit_sender, own_uid, 10);
    assert!(host.pms_state_snapshot_has(TARGET_PACKAGE));
    let intents = receiver_intents(&mut host, commit_rx);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(0))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(1))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PRE_APPROVAL"),
        Some(&Extra::Bool(false))
    );
}

#[test]
fn preapproval_rejection_aborts_and_cleans_up_session() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "fixtures/build/apps/counter.apk is missing",
        );
        return;
    };
    let tmp = TempRoot::new("preapproval-reject");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: Some("com.google.android.packageinstaller".to_string()),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    stage_bytes(&mut host, session, "base.apk", &apk_bytes, own_uid);
    let receiver = BinderId(GUEST_BINDER_TAG | 0x9261);
    let sender = make_broadcast_status_sender(&mut host, receiver, own_uid, "test.PREAPPROVAL_REJECT");
    request_preapproval(&mut host, session, sender, own_uid, "Counter", TARGET_PACKAGE);
    assert_eq!(receiver_intents(&mut host, receiver).len(), 1);

    set_permissions_result(&mut host, installer, sid, false);
    let intents = receiver_intents(&mut host, receiver);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(3))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-115))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PRE_APPROVAL"),
        Some(&Extra::Bool(true))
    );
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
    assert!(!tmp.0.join("stage").join(format!("vmdl{sid}.tmp")).exists());
}


#[test]
fn preapproval_rejects_mismatched_label_and_package_at_commit() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "fixtures/build/apps/counter.apk is missing",
        );
        return;
    };
    let tmp = TempRoot::new("preapproval-mismatch");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: Some("com.google.android.packageinstaller".to_string()),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;

    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    stage_bytes(&mut host, session, "base.apk", &apk_bytes, own_uid);
    let preapproval_rx = BinderId(GUEST_BINDER_TAG | 0x9281);
    let preapproval_sender = make_broadcast_status_sender(
        &mut host,
        preapproval_rx,
        own_uid,
        "test.PREAPPROVAL_BAD_LABEL",
    );
    request_preapproval(
        &mut host,
        session,
        preapproval_sender,
        own_uid,
        "Not Counter",
        TARGET_PACKAGE,
    );
    assert_eq!(receiver_intents(&mut host, preapproval_rx).len(), 1);
    set_permissions_result(&mut host, installer, sid, true);
    receiver_intents(&mut host, preapproval_rx);
    let commit_rx = BinderId(GUEST_BINDER_TAG | 0x9282);
    let commit_sender = make_broadcast_status_sender(
        &mut host,
        commit_rx,
        own_uid,
        "test.PREAPPROVAL_BAD_LABEL_COMMIT",
    );
    commit_session(&mut host, session, commit_sender, own_uid, 10);
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
    let intents = receiver_intents(&mut host, commit_rx);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(1))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-110))
    );
    match intents[0].extras.get("android.content.pm.extra.STATUS_MESSAGE") {
        Some(Extra::String(message)) => assert!(
            message.contains(
                "PreapprovalDetails label Not Counter inconsistent with app label"
            ),
            "unexpected status message: {message}"
        ),
        other => panic!("expected status message, got {other:?}"),
    }

    let (sid_bad_pkg, session_bad_pkg) =
        create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    stage_bytes(&mut host, session_bad_pkg, "base.apk", &apk_bytes, own_uid);
    let pkg_rx = BinderId(GUEST_BINDER_TAG | 0x9283);
    let pkg_sender = make_broadcast_status_sender(
        &mut host,
        pkg_rx,
        own_uid,
        "test.PREAPPROVAL_BAD_PACKAGE",
    );
    request_preapproval(
        &mut host,
        session_bad_pkg,
        pkg_sender,
        own_uid,
        "Counter",
        "dev.acos.fixtures.other",
    );
    assert_eq!(receiver_intents(&mut host, pkg_rx).len(), 1);
    set_permissions_result(&mut host, installer, sid_bad_pkg, true);
    receiver_intents(&mut host, pkg_rx);
    let pkg_commit_rx = BinderId(GUEST_BINDER_TAG | 0x9284);
    let pkg_commit_sender = make_broadcast_status_sender(
        &mut host,
        pkg_commit_rx,
        own_uid,
        "test.PREAPPROVAL_BAD_PACKAGE_COMMIT",
    );
    commit_session(&mut host, session_bad_pkg, pkg_commit_sender, own_uid, 10);
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
    let intents = receiver_intents(&mut host, pkg_commit_rx);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-110))
    );
    match intents[0].extras.get("android.content.pm.extra.STATUS_MESSAGE") {
        Some(Extra::String(message)) => assert!(
            message.contains(
                "PreapprovalDetails package dev.acos.fixtures.other inconsistent with dev.acos.fixtures.counter"
            ),
            "unexpected status message: {message}"
        ),
        other => panic!("expected status message, got {other:?}"),
    }
}

#[test]
fn preapproval_validates_owner_state_and_availability() {
    let tmp = TempRoot::new("preapproval-errors");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: None,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let receiver = BinderId(GUEST_BINDER_TAG | 0x9271);
    let sender = make_broadcast_status_sender(&mut host, receiver, own_uid, "test.PREAPPROVAL_UNAVAILABLE");
    request_preapproval(&mut host, session, sender, own_uid, "Counter", TARGET_PACKAGE);
    let intents = receiver_intents(&mut host, receiver);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(2))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-129))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.PRE_APPROVAL"),
        Some(&Extra::Bool(true))
    );
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));

    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        installer_app_package: Some("com.google.android.packageinstaller".to_string()),
        ..PackageInstallerConfig::default()
    });
    let (sid_owner, session_owner) =
        create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let foreign_uid = own_uid + 1;
    {
        let _g = CallingGuard::enter(foreign_uid, 41);
        let mut preapproval = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_byte(0);
            d.write_int32(1);
            d.write_string8("Counter").unwrap();
            d.write_string8("en_US").unwrap();
            d.write_string8(TARGET_PACKAGE).unwrap();
            d.write_int32(1);
            d.write_strong_binder(sender);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(
                session_owner,
                TX_SESSION_REQUEST_USER_PREAPPROVAL,
                &mut preapproval,
                &mut reply,
                0,
            )
            .expect_err("foreign preapproval must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
    }
    request_preapproval(
        &mut host,
        session_owner,
        sender,
        own_uid,
        "Counter",
        TARGET_PACKAGE,
    );
    receiver_intents(&mut host, receiver);
    {
        let _g = CallingGuard::enter(own_uid, 42);
        let mut preapproval = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_byte(0);
            d.write_int32(1);
            d.write_string8("Counter").unwrap();
            d.write_string8("en_US").unwrap();
            d.write_string8(TARGET_PACKAGE).unwrap();
            d.write_int32(1);
            d.write_strong_binder(sender);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(
                session_owner,
                TX_SESSION_REQUEST_USER_PREAPPROVAL,
                &mut preapproval,
                &mut reply,
                0,
            )
            .expect_err("duplicate preapproval must fail");
        assert_eq!(err.exception_code(), EX_ILLEGAL_STATE);
    }
    assert_eq!(sid_owner, sid + 1);

    let (_sid_sealed, session_sealed) =
        create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    {
        let _g = CallingGuard::enter(own_uid, 43);
        let mut seal = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let mut reply = Parcel::new();
        host.transact(session_sealed, TX_SESSION_SEAL, &mut seal, &mut reply, 0)
            .unwrap();
    }
    {
        let _g = CallingGuard::enter(own_uid, 44);
        let mut preapproval = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_byte(0);
            d.write_int32(1);
            d.write_string8("Counter").unwrap();
            d.write_string8("en_US").unwrap();
            d.write_string8(TARGET_PACKAGE).unwrap();
            d.write_int32(1);
            d.write_strong_binder(sender);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(
                session_sealed,
                TX_SESSION_REQUEST_USER_PREAPPROVAL,
                &mut preapproval,
                &mut reply,
                0,
            )
            .expect_err("sealed preapproval must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
    }
}

#[test]
fn abandon_session_cleans_up_stage_and_hides_session_info() {
    let tmp = TempRoot::new("abandon");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;

    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let stage_dir = tmp.0.join("stage").join(format!("vmdl{sid}.tmp"));
    assert!(stage_dir.exists());

    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut remove_split = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("split_foo").unwrap();
        });
        let mut reply = Parcel::new();
        host.transact(session, TX_SESSION_REMOVE_SPLIT, &mut remove_split, &mut reply, 0)
            .unwrap();

        let mut close_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        host.transact(session, TX_SESSION_CLOSE, &mut close_req, &mut reply, 0)
            .unwrap();

        let mut abandon_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid);
        });
        host.transact(installer, TX_ABANDON_SESSION, &mut abandon_req, &mut reply, 0)
            .unwrap();

        let mut info_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid);
        });
        let mut info_reply = Parcel::new();
        host.transact(installer, TX_GET_SESSION_INFO, &mut info_req, &mut info_reply, 0)
            .unwrap();
        info_reply.set_data_position(0);
        assert_eq!(info_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(info_reply.read_int32().unwrap(), 0);
    }
    assert!(!stage_dir.exists());

    let (sid2, session2) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    {
        let _g = CallingGuard::enter(own_uid, 20);
        let mut abandon_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let mut reply = Parcel::new();
        host.transact(session2, TX_SESSION_ABANDON, &mut abandon_req, &mut reply, 0)
            .unwrap();
        let mut my_req = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_string16(OWN_PACKAGE).unwrap();
            d.write_int32(USER_SYSTEM);
        });
        let mut my_reply = Parcel::new();
        host.transact(installer, TX_GET_MY_SESSIONS, &mut my_req, &mut my_reply, 0)
            .unwrap();
        my_reply.set_data_position(0);
        assert_eq!(my_reply.read_int32().unwrap(), NO_EXCEPTION);
        assert_eq!(my_reply.read_int32().unwrap(), 1);
        assert_eq!(my_reply.read_int32().unwrap(), 0);
    }
    assert!(!tmp.0.join("stage").join(format!("vmdl{sid2}.tmp")).exists());
}

#[test]
fn can_request_package_installs_checks_permission_and_app_op() {
    let host = ServiceHost::standard();
    let appops = host.appops_state().expect("appops");
    let uid = FIXTURE_UID as u32;
    let pms = host.pms_state_arc().expect("pms");
    {
        let guard = pms.lock().unwrap();
        let err = guard.can_request_package_installs(OWN_PACKAGE, uid).unwrap_err();
        assert_eq!(err.exception_code(), EX_SECURITY);
    }
    {
        let mut guard = pms.lock().unwrap();
        guard
            .primary_mut()
            .package
            .requested_permissions
            .push("android.permission.REQUEST_INSTALL_PACKAGES".to_string());
        assert!(!guard.can_request_package_installs(OWN_PACKAGE, uid).unwrap());
    }
    {
        let mut ops = appops.lock().unwrap();
        ops.uid_modes.insert((uid as i32, 66), 0);
    }
    {
        let guard = pms.lock().unwrap();
        assert!(guard.can_request_package_installs(OWN_PACKAGE, uid).unwrap());
    }
    {
        let mut ops = appops.lock().unwrap();
        ops.uid_modes.insert((uid as i32, 66), 2);
    }
    {
        let guard = pms.lock().unwrap();
        assert!(!guard.can_request_package_installs(OWN_PACKAGE, uid).unwrap());
    }
}

#[test]
fn session_owner_filename_length_and_size_caps_are_enforced() {
    let tmp = TempRoot::new("owner-limits");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        max_session_bytes: 1024,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let foreign_uid = own_uid + 1;
    let (sid, session) = create_and_open_session(&mut host, installer, own_uid, OWN_PACKAGE, -1);
    let stage_dir = tmp.0.join("stage").join(format!("vmdl{sid}.tmp"));
    assert!(stage_dir.exists());

    {
        let _g = CallingGuard::enter(foreign_uid, 51);
        let mut progress = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_float(0.5);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(session, TX_SESSION_SET_CLIENT_PROGRESS, &mut progress, &mut reply, 0)
            .expect_err("foreign progress update must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut names = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let err = host
            .transact(session, TX_SESSION_GET_NAMES, &mut names, &mut reply, 0)
            .expect_err("foreign getNames must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut open_write = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
            d.write_int64(0);
            d.write_int64(10);
        });
        let err = host
            .transact(session, TX_SESSION_OPEN_WRITE, &mut open_write, &mut reply, 0)
            .expect_err("foreign openWrite must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut open_read = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("base.apk").unwrap();
        });
        let err = host
            .transact(session, TX_SESSION_OPEN_READ, &mut open_read, &mut reply, 0)
            .expect_err("foreign openRead must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut remove_split = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16("split_feat.apk").unwrap();
        });
        let err = host
            .transact(session, TX_SESSION_REMOVE_SPLIT, &mut remove_split, &mut reply, 0)
            .expect_err("foreign removeSplit must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut seal = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let err = host
            .transact(session, TX_SESSION_SEAL, &mut seal, &mut reply, 0)
            .expect_err("foreign seal must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut multi = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let err = host
            .transact(session, TX_SESSION_IS_MULTI_PACKAGE, &mut multi, &mut reply, 0)
            .expect_err("foreign isMultiPackage must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut commit_req = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_strong_binder(BinderId(GUEST_BINDER_TAG | 0x9f01));
            d.write_int32(0);
        });
        let err = host
            .transact(session, TX_SESSION_COMMIT, &mut commit_req, &mut reply, 0)
            .expect_err("foreign commit must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut abandon_session = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let err = host
            .transact(session, TX_SESSION_ABANDON, &mut abandon_session, &mut reply, 0)
            .expect_err("foreign session abandon must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut abandon = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid);
        });
        let err = host
            .transact(installer, TX_ABANDON_SESSION, &mut abandon, &mut reply, 0)
            .expect_err("foreign abandonSession must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);

        let mut open = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(sid);
        });
        let err = host
            .transact(installer, TX_OPEN_SESSION, &mut open, &mut reply, 0)
            .expect_err("foreign openSession must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
    }
    assert!(stage_dir.exists());

    {
        let _g = CallingGuard::enter(own_uid, 52);
        let long_name = "a".repeat(256);
        let mut open_write = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
            d.write_string16(&long_name).unwrap();
            d.write_int64(0);
            d.write_int64(10);
        });
        let mut reply = Parcel::new();
        let err = host
            .transact(session, TX_SESSION_OPEN_WRITE, &mut open_write, &mut reply, 0)
            .expect_err("overlong stage name must fail");
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);

        for (offset, length) in [(0, 1025), (1025, -1), (1, 1024), (1024, 1)] {
            let mut open_write = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |d| {
                d.write_string16("base.apk").unwrap();
                d.write_int64(offset);
                d.write_int64(length);
            });
            let err = host
                .transact(session, TX_SESSION_OPEN_WRITE, &mut open_write, &mut reply, 0)
                .expect_err("write range beyond cap must fail");
            assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
        }

        let mut create = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            write_session_params(d, 1, None, 1025);
            d.write_string16(OWN_PACKAGE).unwrap();
            d.write_int32(-1);
            d.write_int32(USER_SYSTEM);
        });
        let err = host
            .transact(installer, TX_CREATE_SESSION, &mut create, &mut reply, 0)
            .expect_err("oversized session must fail");
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);

        let mut names = req(PACKAGE_INSTALLER_SESSION_DESCRIPTOR, |_| {});
        let mut reply = Parcel::new();
        host.transact(session, TX_SESSION_GET_NAMES, &mut names, &mut reply, 0)
            .unwrap();
    }
}

#[test]
fn package_installer_updates_splits_and_rejects_bad_apks() {
    let names = [
        "pkg-target-v1.apk",
        "pkg-target-v2.apk",
        "pkg-target-badkey.apk",
        "pkg-target-tampered.apk",
        "pkg-target-split-base.apk",
        "pkg-target-split-feat.apk",
    ];
    let Some(assets) = names
        .iter()
        .map(|name| pkg_installer_asset(name).filter(|path| path.is_file()))
        .collect::<Option<Vec<_>>>()
    else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "package installer fixture APKs are missing",
        );
        return;
    };
    let apk_bytes = |idx: usize| std::fs::read(&assets[idx]).expect("read fixture APK");
    let v1 = apk_bytes(0);
    let v2 = apk_bytes(1);
    let badkey = apk_bytes(2);
    let tampered = apk_bytes(3);
    let split_base = apk_bytes(4);
    let split_feat = apk_bytes(5);

    let tmp = TempRoot::new("update-splits");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        max_session_bytes: 8 * 1024 * 1024,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let sender = make_broadcast_status_sender(
        &mut host,
        BinderId(GUEST_BINDER_TAG | 0x9301),
        1000,
        "test.PKG_RESULT",
    );

    let (sid1, s1) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
    stage_bytes(&mut host, s1, "base.apk", &v1, 1000);
    commit_session(&mut host, s1, sender, 1000, 10);
    assert!(host.pms_state_snapshot_has(PKG_TARGET));
    assert_eq!(host.pms_long_version(PKG_TARGET), Some(1));
    assert!(!tmp.0.join("stage").join(format!("vmdl{sid1}.tmp")).exists());
    let installed = host.drain_package_lifecycle_events();
    assert!(matches!(
        installed.as_slice(),
        [PackageLifecycleEvent::Installed { package, replacing, .. }]
            if package == PKG_TARGET && !replacing
    ));

    let (_sid2, s2) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
    stage_bytes(&mut host, s2, "base.apk", &v2, 1000);
    commit_session(&mut host, s2, sender, 1000, 10);
    assert_eq!(host.pms_long_version(PKG_TARGET), Some(2));
    let replaced = host.drain_package_lifecycle_events();
    assert!(matches!(
        replaced.as_slice(),
        [PackageLifecycleEvent::Installed { package, replacing, .. }]
            if package == PKG_TARGET && *replacing
    ));

    for (label, bytes) in [("downgrade", &v1), ("wrong key", &badkey), ("tampered", &tampered)] {
        let (sid, session) =
            create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
        stage_bytes(&mut host, session, "base.apk", bytes, 1000);
        commit_session(&mut host, session, sender, 1000, 10);
        assert_eq!(
            host.pms_long_version(PKG_TARGET),
            Some(2),
            "{label} must not change installed version"
        );
        assert!(
            !tmp.0.join("stage").join(format!("vmdl{sid}.tmp")).exists(),
            "{label} must remove staged files"
        );
        assert!(
            host.drain_package_lifecycle_events().is_empty(),
            "{label} must not emit an install event"
        );
    }

    let (_sid3, s3) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
    stage_bytes(&mut host, s3, "base.apk", &split_base, 1000);
    stage_bytes(&mut host, s3, "split_feat.apk", &split_feat, 1000);
    commit_session(&mut host, s3, sender, 1000, 10);
    assert_eq!(host.pms_long_version(PKG_TARGET), Some(3));
    assert_eq!(host.pms_split_names(PKG_TARGET).len(), 1);
    let split_events = host.drain_package_lifecycle_events();
    assert!(matches!(
        split_events.as_slice(),
        [PackageLifecycleEvent::Installed { package, replacing, splits, .. }]
            if package == PKG_TARGET && *replacing && splits.len() == 1
    ));

    let (sid4, s4) =
        create_and_open_session_mode(&mut host, installer, 1000, OWN_PACKAGE, -1, 2);
    stage_bytes(&mut host, s4, "feat.apk", &split_feat, 1000);
    commit_session(&mut host, s4, sender, 1000, 10);
    assert_eq!(host.pms_long_version(PKG_TARGET), Some(3));
    assert!(!tmp.0.join("stage").join(format!("vmdl{sid4}.tmp")).exists());
    let inherit_events = host.drain_package_lifecycle_events();
    assert!(matches!(
        inherit_events.as_slice(),
        [PackageLifecycleEvent::Installed { package, splits, .. }]
            if package == PKG_TARGET && splits.len() == 1
    ));

    let uninstall_sender = make_broadcast_status_sender(
        &mut host,
        BinderId(GUEST_BINDER_TAG | 0x9302),
        1000,
        "test.PKG_UNINSTALL",
    );
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut uninst = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_string8(PKG_TARGET).unwrap();
            d.write_int64(-1);
            d.write_string16(OWN_PACKAGE).unwrap();
            d.write_int32(0);
            d.write_int32(1);
            d.write_strong_binder(uninstall_sender);
            d.write_int32(USER_SYSTEM);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_UNINSTALL, &mut uninst, &mut reply, 0)
            .unwrap();
    }
    assert!(!host.pms_state_snapshot_has(PKG_TARGET));
    let removed_events = host.drain_package_lifecycle_events();
    assert!(matches!(
        removed_events.as_slice(),
        [PackageLifecycleEvent::Removed { package, .. }] if package == PKG_TARGET
    ));
}

#[test]
fn package_installer_rejects_invalid_manifest_package_and_split_names() {
    let names = [
        "pkg-target-split-base.apk",
        "pkg-target-bad-split.apk",
        "pkg-target-bad-package.apk",
    ];
    let Some(assets) = names
        .iter()
        .map(|name| pkg_installer_asset(name).filter(|path| path.is_file()))
        .collect::<Option<Vec<_>>>()
    else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "package installer malformed-name fixture APKs are missing",
        );
        return;
    };
    let split_base = std::fs::read(&assets[0]).expect("read split base");
    let bad_split = std::fs::read(&assets[1]).expect("read bad split");
    let bad_package = std::fs::read(&assets[2]).expect("read bad package");

    let tmp = TempRoot::new("bad-names");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("staged"),
        installed_root: tmp.0.join("installed"),
        max_session_bytes: 8 * 1024 * 1024,
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);

    let receiver = BinderId(GUEST_BINDER_TAG | 0x9401);
    let sender = make_broadcast_status_sender(
        &mut host,
        receiver,
        1000,
        "test.BAD_PACKAGE_NAME",
    );
    let (_sid1, s1) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
    stage_bytes(&mut host, s1, "base.apk", &bad_package, 1000);
    commit_session(&mut host, s1, sender, 1000, 10);
    let intents = receiver_intents(&mut host, receiver);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(4))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-106))
    );
    assert!(!host.pms_state_snapshot_has("../pkg-escape-root-abcdefgh"));
    assert!(!tmp.0.join("pkg-escape-root-abcdefgh-0").exists());
    assert!(host.drain_package_lifecycle_events().is_empty());

    let (_sid2, s2) = create_and_open_session(&mut host, installer, 1000, OWN_PACKAGE, -1);
    stage_bytes(&mut host, s2, "base.apk", &split_base, 1000);
    stage_bytes(&mut host, s2, "split_bad.apk", &bad_split, 1000);
    commit_session(&mut host, s2, sender, 1000, 10);
    let intents = receiver_intents(&mut host, receiver);
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.STATUS"),
        Some(&Extra::Int(4))
    );
    assert_eq!(
        intents[0].extras.get("android.content.pm.extra.LEGACY_STATUS"),
        Some(&Extra::Int(-106))
    );
    assert!(!host.pms_state_snapshot_has(PKG_TARGET));
    assert!(host.drain_package_lifecycle_events().is_empty());
    let installed_entries: Vec<_> = std::fs::read_dir(tmp.0.join("installed"))
        .map(|entries| entries.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();
    assert!(installed_entries.is_empty(), "bad names must not create install dirs");
}


#[test]
fn reverse_mode_write_requires_shell_root_or_system() {
    let tmp = TempRoot::new("reverse-uid");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let source = tmp.0.join("source.bin");
    std::fs::write(&source, b"reverse-payload").unwrap();

    let (sid, session) =
        create_and_open_session(&mut host, installer, FIXTURE_UID as u32, OWN_PACKAGE, -1);
    {
        let file = std::fs::File::open(&source).unwrap();
        let mut write = reverse_write_request("base.apk", &file, 0, -1);
        let mut reply = Parcel::new();
        let _g = CallingGuard::enter(FIXTURE_UID as u32, 42);
        let err = host
            .transact(session, TX_SESSION_WRITE, &mut write, &mut reply, 0)
            .expect_err("reverse-mode write from an app uid must fail");
        match err {
            ServiceError::Android { code, message } => {
                assert_eq!(code, EX_SECURITY);
                assert_eq!(message, "Reverse mode only supported from shell or system");
            }
            other => panic!("expected Android security error, got {other:?}"),
        }
    }
    let app_stage = tmp.0.join("stage").join(format!("vmdl{sid}.tmp"));
    assert!(!app_stage.join("base.apk").exists());

    for uid in [0u32, 1000, 2000] {
        let (sid, session) =
            create_and_open_session(&mut host, installer, uid, OWN_PACKAGE, -1);
        let file = std::fs::File::open(&source).unwrap();
        let mut write = reverse_write_request("base.apk", &file, 0, -1);
        let mut reply = Parcel::new();
        {
            let _g = CallingGuard::enter(uid, 42);
            host.transact(session, TX_SESSION_WRITE, &mut write, &mut reply, 0)
                .unwrap_or_else(|err| panic!("uid {uid} reverse write failed: {err:?}"));
        }
        let staged = tmp.0.join("stage").join(format!("vmdl{sid}.tmp")).join("base.apk");
        assert_eq!(std::fs::read(staged).unwrap(), b"reverse-payload");
    }
}

#[test]
fn reverse_mode_write_releases_installer_lock_while_copying() {
    let tmp = TempRoot::new("reverse-lock");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    let (sid, session) = create_and_open_session(&mut host, installer, 2000, OWN_PACKAGE, -1);
    let state = host.package_installer_state().expect("package installer state");
    let staged = tmp.0.join("stage").join(format!("vmdl{sid}.tmp")).join("base.apk");
    let (reader, writer) = UnixStream::pair().unwrap();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _g = CallingGuard::enter(2000, 42);
        let mut write = reverse_write_request("base.apk", &reader, 0, -1);
        let mut reply = Parcel::new();
        let result = host.transact(session, TX_SESSION_WRITE, &mut write, &mut reply, 0);
        let _ = done_tx.send(());
        result
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !staged.exists() {
        if done_rx.try_recv().is_ok() {
            let result = worker.join().unwrap();
            panic!("reverse write finished before opening the staged file: {:?}", result.err());
        }
        assert!(
            std::time::Instant::now() < deadline,
            "reverse write did not open the staged file"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        state.try_lock().is_ok(),
        "installer state lock must be free while the fd copy blocks"
    );
    drop(writer);
    worker
        .join()
        .unwrap()
        .expect("reverse write result");
    assert_eq!(std::fs::read(&staged).unwrap(), b"");
}


#[test]
fn uninstall_cleans_state_and_sends_aosp_broadcasts() {
    let Some(apk_bytes) = counter_apk_bytes() else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "fixtures/build/apps/counter.apk is missing",
        );
        return;
    };
    let tmp = TempRoot::new("uninstall-clean");
    let app_data = tmp.0.join("data");
    let storage = tmp.0.join("storage");
    let installed = tmp.0.join("installed");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: installed.clone(),
        app_data_root: Some(app_data.clone()),
        storage_root: Some(storage.clone()),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    install_counter(&mut host, installer, &apk_bytes);
    host.drain_package_lifecycle_events();
    let target_uid = package_owner_uid(&host, TARGET_PACKAGE);
    let owner_uid = package_owner_uid(&host, OWN_PACKAGE);

    let marker = app_data.join(TARGET_PACKAGE).join("files").join("state.txt");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"state").unwrap();
    let dp_marker = app_data
        .join(".device-protected")
        .join(TARGET_PACKAGE)
        .join("prefs.txt");
    std::fs::create_dir_all(dp_marker.parent().unwrap()).unwrap();
    std::fs::write(&dp_marker, b"prefs").unwrap();
    let storage_marker = storage
        .join(TARGET_PACKAGE)
        .join("Android/data")
        .join(TARGET_PACKAGE)
        .join("files/data.txt");
    std::fs::create_dir_all(storage_marker.parent().unwrap()).unwrap();
    std::fs::write(&storage_marker, b"data").unwrap();
    let stale_dir = installed.join(format!("{TARGET_PACKAGE}-77"));
    std::fs::create_dir_all(&stale_dir).unwrap();
    let decoy = installed.join("decoy.package-1");
    std::fs::create_dir_all(&decoy).unwrap();

    {
        let store = host.permission_store().expect("permission store");
        let mut guard = store.lock().unwrap();
        guard.grant_runtime(TARGET_PACKAGE, "android.permission.CAMERA");
        guard.set_all_files_access(TARGET_PACKAGE, true);
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.CAMERA"),
            PERMISSION_GRANTED
        );
        assert!(guard.all_files_access(TARGET_PACKAGE));
    }
    let atms = host.atms().expect("atms");
    {
        let mut guard = atms.lock().unwrap();
        guard.ams.shortcuts = Some(std::sync::Arc::new(std::sync::Mutex::new(ShortcutState {
            shortcuts: vec![(TARGET_PACKAGE.into(), "dynamic".into())],
            immutable_shortcuts: vec![(TARGET_PACKAGE.into(), "manifest".into())],
        })));
    }
    host.alarm_state()
        .expect("alarm state")
        .lock()
        .unwrap()
        .alarms
        .push(AlarmRecord {
            package: TARGET_PACKAGE.into(),
            uid: target_uid as i32,
            kind: 0,
            trigger_at_ms: 1234,
            window_ms: 0,
            interval_ms: 0,
            flags: 0,
            sender: None,
            listener: None,
            listener_process_tag: None,
            listener_tag: None,
            alarm_clock: None,
            has_work_source: false,
            set_at_ms: 0,
            seq: 0,
        });
    host.job_state()
        .expect("job state")
        .lock()
        .unwrap()
        .jobs
        .push(JobRecord {
            namespace: None,
            uid: target_uid as i32,
            package: TARGET_PACKAGE.into(),
            facts: JobInfoFacts::default(),
            raw: Vec::new(),
            work_items: 0,
            scheduled_at_ms: 0,
            seq: 0,
            attempt: 0,
            reschedule_in_ms: None,
            eligible_at_ms: None,
        });
    let notification = host.notification_state().expect("notification state");
    notification
        .lock()
        .unwrap()
        .posted
        .push((TARGET_PACKAGE.into(), 1));

    let visible_rx = BinderId(GUEST_BINDER_TAG | 0x9401);
    let targeted_rx = BinderId(GUEST_BINDER_TAG | 0x9402);
    let internal_rx = BinderId(GUEST_BINDER_TAG | 0x9403);
    let uid_rx = BinderId(GUEST_BINDER_TAG | 0x9405);
    register_test_receiver(&mut host, visible_rx, "test.visible", 1000, package_actions());
    register_test_receiver_with_schemes(
        &mut host,
        uid_rx,
        "test.visible",
        1000,
        &["android.intent.action.UID_REMOVED"],
        &[],
    );
    register_test_receiver(&mut host, targeted_rx, OWN_PACKAGE, owner_uid, package_actions());
    register_test_receiver(
        &mut host,
        internal_rx,
        "android",
        1000,
        &["android.intent.action.PACKAGE_REMOVED_INTERNAL"],
    );

    let uninstall_rx = BinderId(GUEST_BINDER_TAG | 0x9404);
    let uninstall_sender =
        make_broadcast_status_sender(&mut host, uninstall_rx, 1000, "test.UNINSTALL");
    {
        let _g = CallingGuard::enter(1000, 10);
        let mut uninst = req(PACKAGE_INSTALLER_DESCRIPTOR, |d| {
            d.write_int32(1);
            d.write_string8(TARGET_PACKAGE).unwrap();
            d.write_int64(-1);
            d.write_string16(OWN_PACKAGE).unwrap();
            d.write_int32(0);
            d.write_int32(1);
            d.write_strong_binder(uninstall_sender);
            d.write_int32(USER_SYSTEM);
        });
        let mut reply = Parcel::new();
        host.transact(installer, TX_UNINSTALL, &mut uninst, &mut reply, 0)
            .unwrap();
    }
    assert!(!host.pms_state_snapshot_has(TARGET_PACKAGE));
    assert!(!marker.exists(), "package data must be removed");
    assert!(!dp_marker.exists(), "device-protected data must be removed");
    assert!(!storage_marker.exists(), "emulated storage must be removed");
    assert!(!stale_dir.exists(), "stale install generation must be removed");
    assert!(decoy.exists(), "unrelated package directory must survive");
    {
        let store = host.permission_store().expect("permission store");
        let guard = store.lock().unwrap();
        assert!(!guard.all_files_access(TARGET_PACKAGE));
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.CAMERA"),
            PERMISSION_DENIED
        );
    }
    {
        let guard = atms.lock().unwrap();
        let shortcuts = guard.ams.shortcuts.as_ref().unwrap().lock().unwrap();
        assert!(shortcuts.shortcuts.is_empty());
        assert!(shortcuts.immutable_shortcuts.is_empty());
        assert!(!guard.ams.is_package_stopped(TARGET_PACKAGE));
    }
    assert!(host
        .alarm_state()
        .unwrap()
        .lock()
        .unwrap()
        .alarms
        .is_empty());
    assert_eq!(
        host.job_state()
            .unwrap()
            .lock()
            .unwrap()
            .count_for_uid(target_uid as i32),
        0
    );
    assert!(notification.lock().unwrap().posted.is_empty());
    assert!(host
        .permission_store()
        .unwrap()
        .lock()
        .unwrap()
        .take_pending_kills()
        .iter()
        .any(|kill| kill.package == TARGET_PACKAGE));

    let drained = drain_all_receiver_intents(&mut host);
    let intents_for = |receiver: BinderId| -> Vec<IntentFacts> {
        drained
            .iter()
            .filter(|(target, _)| *target == receiver)
            .map(|(_, intent)| intent.clone())
            .collect()
    };
    let expected = [
        "android.intent.action.PACKAGE_REMOVED",
        "android.intent.action.PACKAGE_FULLY_REMOVED",
    ];
    let visible = intents_for(visible_rx);
    let visible_actions: Vec<_> = visible.iter().filter_map(|i| i.action.clone()).collect();
    assert_eq!(visible_actions, expected);
    let uid_removed = intents_for(uid_rx);
    assert_eq!(uid_removed.len(), 1);
    assert_eq!(
        uid_removed[0].action.as_deref(),
        Some("android.intent.action.UID_REMOVED")
    );
    assert!(uid_removed[0].data.is_none(), "UID_REMOVED carries no package data");
    assert!(!uid_removed[0].extras.contains_key("android.intent.extra.PACKAGE_NAME"));
    let mut all_visible = visible.clone();
    all_visible.push(uid_removed[0].clone());
    for intent in &all_visible {
        assert_eq!(intent.extras.get("android.intent.extra.UID"), Some(&Extra::Int(target_uid as i32)));
        assert_eq!(intent.extras.get("android.intent.extra.DATA_REMOVED"), Some(&Extra::Bool(true)));
        assert_eq!(
            intent.extras.get("android.intent.extra.SYSTEM_UPDATE_UNINSTALL"),
            Some(&Extra::Bool(false))
        );
        assert_eq!(intent.extras.get("android.intent.extra.DONT_KILL_APP"), Some(&Extra::Bool(false)));
        assert_eq!(intent.extras.get("android.intent.extra.USER_INITIATED"), Some(&Extra::Bool(true)));
        assert_eq!(
            intent.extras.get("android.intent.extra.REMOVED_FOR_ALL_USERS"),
            Some(&Extra::Bool(true))
        );
        assert!(!intent.extras.contains_key("android.intent.extra.REPLACING"));
    }

    let targeted: Vec<_> = intents_for(targeted_rx)
        .into_iter()
        .filter(|intent| intent.package.as_deref() == Some(OWN_PACKAGE))
        .collect();
    assert_eq!(targeted.len(), 1);
    assert_eq!(
        targeted[0].action.as_deref(),
        Some("android.intent.action.PACKAGE_REMOVED")
    );
    assert_eq!(
        targeted[0].extras.get("android.intent.extra.REPLACING"),
        None
    );
    let internal = intents_for(internal_rx);
    assert_eq!(internal.len(), 1);
    assert_eq!(
        internal[0].action.as_deref(),
        Some("android.intent.action.PACKAGE_REMOVED_INTERNAL")
    );

    install_counter(&mut host, installer, &apk_bytes);
    assert!(host.pms_state_snapshot_has(TARGET_PACKAGE));
    assert!(!app_data.join(TARGET_PACKAGE).exists(), "reinstall starts clean");
    let guard = atms.lock().unwrap();
    assert!(!guard.ams.is_package_stopped(TARGET_PACKAGE));
}

#[test]
fn update_preserves_data_and_grants_and_sends_aosp_broadcasts() {
    let Some(apk_path) = raydo_services::workspace_path("fixtures/build/apps/camera-probe.apk")
        .filter(|path| path.is_file())
    else {
        raydo_test_support::require_prereq(
            false,
            "package_installer_sessions",
            "fixtures/build/apps/camera-probe.apk is missing",
        );
        return;
    };
    let apk_bytes = std::fs::read(&apk_path).expect("camera probe apk");
    let package = "dev.acos.fixtures.cameraprobe";
    let tmp = TempRoot::new("update-preserve");
    let app_data = tmp.0.join("data");
    let storage = tmp.0.join("storage");
    let mut host = ServiceHost::standard();
    host.configure_package_installer(PackageInstallerConfig {
        stage_root: tmp.0.join("stage"),
        installed_root: tmp.0.join("installed"),
        app_data_root: Some(app_data.clone()),
        storage_root: Some(storage.clone()),
        ..PackageInstallerConfig::default()
    });
    let installer = installer_binder(&mut host);
    install_counter(&mut host, installer, &apk_bytes);
    let events = host.drain_package_lifecycle_events();
    let old_dir = match events.as_slice() {
        [PackageLifecycleEvent::Installed {
            package: installed_package,
            base_apk,
            old_install_dir,
            ..
        }] => {
            assert_eq!(installed_package, package);
            assert!(old_install_dir.is_none());
            base_apk.parent().unwrap().to_path_buf()
        }
        other => panic!("expected initial install event, got {other:?}"),
    };
    assert!(old_dir.exists());
    let target_uid = package_owner_uid(&host, package);
    let owner_uid = package_owner_uid(&host, OWN_PACKAGE);
    let marker = app_data.join(package).join("files/keep.txt");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"keep").unwrap();
    let storage_marker = storage.join(package).join("Android/data").join(package).join("files/keep.txt");
    std::fs::create_dir_all(storage_marker.parent().unwrap()).unwrap();
    std::fs::write(&storage_marker, b"keep").unwrap();

    host.pms_state_arc()
        .expect("pms")
        .lock()
        .unwrap()
        .grant_package_permissions(package, &["android.permission.CAMERA"]);
    host.permission_store()
        .expect("permission store")
        .lock()
        .unwrap()
        .grant_runtime(package, "android.permission.CAMERA");
    host.permission_store()
        .expect("permission store")
        .lock()
        .unwrap()
        .grant_runtime(package, "android.permission.RECORD_AUDIO");
    {
        let store = host.permission_store().unwrap();
        let guard = store.lock().unwrap();
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.CAMERA"),
            PERMISSION_GRANTED
        );
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.RECORD_AUDIO"),
            PERMISSION_GRANTED
        );
    }

    let visible_rx = BinderId(GUEST_BINDER_TAG | 0x9501);
    let targeted_rx = BinderId(GUEST_BINDER_TAG | 0x9502);
    let internal_rx = BinderId(GUEST_BINDER_TAG | 0x9503);
    let my_rx = BinderId(GUEST_BINDER_TAG | 0x9504);
    register_test_receiver(&mut host, visible_rx, "test.visible", 1000, package_actions());
    register_test_receiver(&mut host, targeted_rx, OWN_PACKAGE, owner_uid, package_actions());
    register_test_receiver(
        &mut host,
        internal_rx,
        "android",
        1000,
        &["android.intent.action.PACKAGE_REMOVED_INTERNAL"],
    );
    register_test_receiver_with_schemes(
        &mut host,
        my_rx,
        package,
        target_uid,
        &["android.intent.action.MY_PACKAGE_REPLACED"],
        &[],
    );

    install_counter(&mut host, installer, &apk_bytes);
    let events = host.drain_package_lifecycle_events();
    match events.as_slice() {
        [PackageLifecycleEvent::Installed {
            package: installed_package,
            replacing,
            old_install_dir,
            base_apk,
            ..
        }] => {
            assert_eq!(installed_package, package);
            assert!(*replacing);
            assert!(old_install_dir.is_none(), "old install dir was deleted immediately");
            assert_ne!(base_apk.parent().unwrap(), old_dir.as_path());
        }
        other => panic!("expected update install event, got {other:?}"),
    }
    assert!(!old_dir.exists(), "old install generation must be deleted");
    assert!(marker.exists(), "package data must survive update");
    assert!(storage_marker.exists(), "emulated storage must survive update");
    {
        let pms = host.pms_state_arc().unwrap();
        let guard = pms.lock().unwrap();
        let record = guard.lookup(Some(package)).unwrap();
        assert!(record
            .package
            .requested_permissions
            .iter()
            .any(|permission| permission == "android.permission.CAMERA"));
        assert!(record
            .granted_permissions
            .iter()
            .any(|permission| permission == "android.permission.CAMERA"));
    }
    {
        let store = host.permission_store().unwrap();
        let guard = store.lock().unwrap();
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.CAMERA"),
            PERMISSION_GRANTED
        );
        assert_eq!(
            guard.check_uid_permission(target_uid, "android.permission.RECORD_AUDIO"),
            PERMISSION_GRANTED
        );
    }

    let drained = drain_all_receiver_intents(&mut host);
    let intents_for = |receiver: BinderId| -> Vec<IntentFacts> {
        drained
            .iter()
            .filter(|(target, _)| *target == receiver)
            .map(|(_, intent)| intent.clone())
            .collect()
    };
    let visible = intents_for(visible_rx);
    let visible_actions: Vec<_> = visible.iter().filter_map(|i| i.action.clone()).collect();
    assert_eq!(
        visible_actions,
        [
            "android.intent.action.PACKAGE_REMOVED",
            "android.intent.action.PACKAGE_ADDED",
            "android.intent.action.PACKAGE_REPLACED",
        ]
    );
    let removed = &visible[0];
    assert_eq!(removed.data.as_deref(), Some("package:dev.acos.fixtures.cameraprobe"));
    assert_eq!(removed.extras.get("android.intent.extra.DATA_REMOVED"), Some(&Extra::Bool(false)));
    assert_eq!(removed.extras.get("android.intent.extra.DONT_KILL_APP"), Some(&Extra::Bool(false)));
    assert_eq!(removed.extras.get("android.intent.extra.REPLACING"), Some(&Extra::Bool(true)));
    assert_eq!(
        removed.extras.get("android.intent.extra.REMOVED_FOR_ALL_USERS"),
        Some(&Extra::Bool(false))
    );
    assert_eq!(removed.extras.get("android.intent.extra.USER_INITIATED"), Some(&Extra::Bool(true)));
    let added = &visible[1];
    assert_eq!(added.extras.get("android.intent.extra.REPLACING"), Some(&Extra::Bool(true)));
    assert_eq!(added.extras.get("android.intent.extra.UID"), Some(&Extra::Int(target_uid as i32)));
    let replaced = &visible[2];
    assert_eq!(replaced.extras.get("android.intent.extra.REPLACING"), Some(&Extra::Bool(true)));

    let targeted: Vec<_> = intents_for(targeted_rx)
        .into_iter()
        .filter(|intent| intent.package.as_deref() == Some(OWN_PACKAGE))
        .collect();
    let targeted_actions: Vec<_> = targeted.iter().filter_map(|i| i.action.clone()).collect();
    assert_eq!(targeted_actions, visible_actions);
    for (target, visible_intent) in targeted.iter().zip(visible.iter()) {
        assert_eq!(target.extras, visible_intent.extras);
    }
    let internal = intents_for(internal_rx);
    assert_eq!(internal.len(), 1);
    assert_eq!(
        internal[0].action.as_deref(),
        Some("android.intent.action.PACKAGE_REMOVED_INTERNAL")
    );
    let my = intents_for(my_rx);
    assert_eq!(my.len(), 1);
    assert_eq!(
        my[0].action.as_deref(),
        Some("android.intent.action.MY_PACKAGE_REPLACED")
    );
    assert!(my[0].data.is_none());
    assert!(my[0].extras.is_empty());
}

trait HostTestExt {
    fn pms_state_arc(&self) -> Option<std::sync::Arc<std::sync::Mutex<raydo_services::pms::PmsState>>>;
    fn pms_state_snapshot_has(&self, pkg: &str) -> bool;
    fn pms_long_version(&self, pkg: &str) -> Option<i64>;
    fn pms_split_names(&self, pkg: &str) -> Vec<String>;
}

impl HostTestExt for ServiceHost {
    fn pms_state_arc(&self) -> Option<std::sync::Arc<std::sync::Mutex<raydo_services::pms::PmsState>>> {
        let atms = self.atms()?;
        let guard = atms.lock().unwrap();
        guard.ams.pms.clone()
    }

    fn pms_state_snapshot_has(&self, pkg: &str) -> bool {
        self.pms_state_arc()
            .is_some_and(|p| p.lock().unwrap().lookup(Some(pkg)).is_some())
    }

    fn pms_long_version(&self, pkg: &str) -> Option<i64> {
        self.pms_state_arc()
            .and_then(|p| p.lock().unwrap().long_version_code(pkg))
    }

    fn pms_split_names(&self, pkg: &str) -> Vec<String> {
        self.pms_state_arc()
            .and_then(|p| {
                p.lock()
                    .unwrap()
                    .lookup(Some(pkg))
                    .map(|record| record.app.split_names.clone())
            })
            .unwrap_or_default()
    }
}


use std::path::Path;
use std::sync::{Arc, Mutex};

use raydo_parcel::registry::pop_calling_identity;
use raydo_parcel::{push_calling_identity, BinderId, Parcel};
use raydo_services::ams::{
    DeclaredComponent, IntentFacts, ManifestDb, PackageRecord, START_SUCCESS,
};
use raydo_services::atms::{AtmsService, AtmsState};
use raydo_services::codec;
use raydo_services::host::ServiceHost;
use raydo_services::pms::{ActivityInfo, AppInfo};
use raydo_services::value::{Bundle, Parcelable, Value};

const CLIENT_CONTROLLER: &str = "android.app.IActivityClientController";
const TASK_MANAGER: &str = "android.app.IActivityTaskManager";
const PACKAGE_A: &str = "dev.acos.fixtures.launchera";
const PACKAGE_B: &str = "dev.acos.fixtures.launcheeb";
const ACTIVITY_B: &str = "dev.acos.fixtures.launcheeb.TargetActivity";
const UID_A: u32 = 10_100;
const PID_A: i32 = 4_101;
const UID_B: u32 = 10_200;
const PID_B: i32 = 4_102;
const TOKEN_A: u64 = 0x1000;
const TOKEN_B: u64 = (1u64 << 34) | 0x52;

struct IdentityGuard;

impl IdentityGuard {
    fn push(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        pop_calling_identity();
    }
}

fn setup() -> (ServiceHost, Arc<Mutex<AtmsState>>, BinderId) {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    let controller = host
        .aux(CLIENT_CONTROLLER)
        .expect("IActivityClientController registered");
    let state = {
        let obj = host
            .ensure(TASK_MANAGER)
            .expect("IActivityTaskManager registered");
        obj.as_any_mut()
            .and_then(|any| any.downcast_mut::<AtmsService>())
            .expect("AtmsService")
            .shared_state()
    };
    {
        let mut s = state.lock().unwrap();
        let declared = |package: &str, class: &str| DeclaredComponent {
            package: package.to_string(),
            class: class.to_string(),
            exported: true,
            permission: None,
            launch_mode: 0,
            filters: Vec::new(),
        };
        let mut db = ManifestDb::new();
        db.packages.push(PackageRecord {
            component_attribution_tags: Default::default(),
            package: PACKAGE_A.into(),
            uid: UID_A as i32,
            activities: vec![declared(PACKAGE_A, "dev.acos.fixtures.launchera.Caller")],
            services: Vec::new(),
            receivers: Vec::new(),
            providers: Vec::new(),
            disabled: Default::default(),
            target_sdk: None,
            component_splits: Default::default(),
        });
        db.packages.push(PackageRecord {
            component_attribution_tags: Default::default(),
            package: PACKAGE_B.into(),
            uid: UID_B as i32,
            activities: vec![declared(PACKAGE_B, ACTIVITY_B)],
            services: Vec::new(),
            receivers: Vec::new(),
            providers: Vec::new(),
            disabled: Default::default(),
            target_sdk: None,
            component_splits: Default::default(),
        });
        s.ams.manifests = db;
        s.process_started(0, PACKAGE_A, UID_A as i32, PID_A);
        s.process_started(1, PACKAGE_B, UID_B as i32, PID_B);
        s.ensure_activity(TOKEN_A, "dev.acos.fixtures.launchera.Caller");
    }
    (host, state, controller)
}

fn call(
    host: &mut ServiceHost,
    binder: BinderId,
    interface: &str,
    method_name: &str,
    args: Vec<Value>,
) -> Parcel {
    let method = raydo_aidl::lookup_by_name(interface, method_name).expect("method");
    let mut data = codec::build_request(interface, method, &args).expect("request");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("{method_name}: {error}"));
    reply.set_data_position(0);
    assert_eq!(
        reply.read_int32().expect("exception header"),
        0,
        "{method_name}"
    );
    reply
}

fn installed(package: &str, class: &str) -> (AppInfo, ActivityInfo) {
    let mut app = AppInfo::hello_views_fallback(Path::new("/data/app/base.apk"));
    app.package_name = package.to_string();
    app.class_name = format!("{package}.App");
    let activity = ActivityInfo {
        name: class.to_string(),
        package_name: package.to_string(),
        launch_mode: 0,
        document_launch_mode: 0,
        declared: Default::default(),
        max_recents: 0,
        flags: 0x200,
        theme: 0,
        label_res: 0,
        non_localized_label: None,
        exported: true,
        parent_activity_name: String::new(),
        meta_data: Vec::new(),
    };
    (app, activity)
}

fn start_target(host: &mut ServiceHost, share_identity: bool) {
    let _guard = IdentityGuard::push(UID_A, PID_A);
    let mut intent = IntentFacts::explicit(PACKAGE_B, ACTIVITY_B);
    intent.flags = 0x1800_0000;
    let mut options = Bundle::default();
    if share_identity {
        options.put("android:activity.shareIdentity", Value::Bool(true));
    }
    let args = vec![
        Value::Binder(None),
        Value::Str(Some(PACKAGE_A.into())),
        Value::Str(None),
        Value::TypedObject(intent.to_parcelable()),
        Value::Str(None),
        Value::Binder(None),
        Value::Str(None),
        Value::Int(-1),
        Value::Int(0),
        Value::TypedObject(Parcelable::Null),
        Value::TypedObject(options.parcelable()),
    ];
    let method = raydo_aidl::lookup_by_name(TASK_MANAGER, "startActivity").expect("startActivity");
    let mut data = codec::build_request(TASK_MANAGER, method, &args).expect("request");
    data.set_data_position(0);
    let binder = host
        .check_service("activity_task")
        .expect("lookup")
        .expect("binder");
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)
        .expect("startActivity");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0);
    assert_eq!(reply.read_int32().unwrap(), START_SUCCESS);
}

fn materialize(state: &Arc<Mutex<AtmsState>>, token: u64) {
    let mut s = state.lock().unwrap();
    assert!(!s.ams.pending_launches.is_empty());
    let (app, activity) = installed(PACKAGE_B, ACTIVITY_B);
    let transaction = s
        .take_launch_for_process(1, PACKAGE_B, &app, &activity, BinderId(token))
        .expect("encode launch")
        .expect("pending launch");
    assert_eq!(transaction.class(), Some("android.app.servertransaction.ClientTransaction"));
}

fn get_launched_from_uid(
    host: &mut ServiceHost,
    controller: BinderId,
    uid: u32,
    pid: i32,
    token: u64,
) -> i32 {
    let _guard = IdentityGuard::push(uid, pid);
    let mut reply = call(
        host,
        controller,
        CLIENT_CONTROLLER,
        "getLaunchedFromUid",
        vec![Value::Binder(Some(BinderId(token)))],
    );
    reply.read_int32().expect("launched uid")
}

#[test]
fn activity_client_flag_setters_store_live_records_and_ignore_unknown_tokens() {
    let (mut host, state, controller) = setup();
    let _guard = IdentityGuard::push(UID_A, PID_A);

    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setShowWhenLocked",
        vec![Value::Binder(Some(BinderId(TOKEN_A))), Value::Bool(true)],
    );
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setTurnScreenOn",
        vec![Value::Binder(Some(BinderId(TOKEN_A))), Value::Bool(true)],
    );
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setRecentsScreenshotEnabled",
        vec![Value::Binder(Some(BinderId(TOKEN_A))), Value::Bool(false)],
    );
    {
        let s = state.lock().unwrap();
        let record = s
            .activities
            .iter()
            .find(|a| a.token == TOKEN_A)
            .expect("activity");
        assert!(record.show_when_locked);
        assert!(record.turn_screen_on);
        assert!(!record.recents_screenshot_enabled);
    }

    let before = state.lock().unwrap().activities.len();
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setTurnScreenOn",
        vec![Value::Binder(Some(BinderId(0xdead_beef))), Value::Bool(true)],
    );
    assert_eq!(
        state.lock().unwrap().activities.len(),
        before,
        "an unknown token creates no record"
    );

    {
        let mut s = state.lock().unwrap();
        s.ensure_activity(0x2000, "dev.acos.fixtures.launchera.Finished");
        let record = s
            .activities
            .iter_mut()
            .find(|a| a.token == 0x2000)
            .unwrap();
        record.finished = true;
        s.ensure_activity(0x2001, "dev.acos.fixtures.launchera.Live");
    }
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setShowWhenLocked",
        vec![Value::Binder(Some(BinderId(0x2000))), Value::Bool(true)],
    );
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setTurnScreenOn",
        vec![Value::Binder(Some(BinderId(0x2000))), Value::Bool(true)],
    );
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "setRecentsScreenshotEnabled",
        vec![Value::Binder(Some(BinderId(0x2001))), Value::Bool(true)],
    );
    {
        let s = state.lock().unwrap();
        let finished = s.activities.iter().find(|a| a.token == 0x2000).unwrap();
        assert!(!finished.show_when_locked);
        assert!(!finished.turn_screen_on);
        let live = s.activities.iter().find(|a| a.token == 0x2001).unwrap();
        assert!(
            live.recents_screenshot_enabled,
            "the default starts enabled and the call sets it"
        );
    }

    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "reportActivityFullyDrawn",
        vec![Value::Binder(Some(BinderId(TOKEN_A))), Value::Bool(false)],
    );
    call(
        &mut host,
        controller,
        CLIENT_CONTROLLER,
        "overridePendingTransition",
        vec![
            Value::Binder(Some(BinderId(TOKEN_A))),
            Value::Str(Some(PACKAGE_A.into())),
            Value::Int(1),
            Value::Int(2),
            Value::Int(0),
        ],
    );
}

#[test]
fn get_launched_from_uid_returns_launcher_only_when_permitted() {
    assert_eq!(
        raydo_aidl::lookup_by_name(CLIENT_CONTROLLER, "getLaunchedFromUid")
            .expect("method")
            .code,
        27
    );
    let (mut host, state, controller) = setup();

    start_target(&mut host, false);
    materialize(&state, TOKEN_B);
    assert_eq!(get_launched_from_uid(&mut host, controller, UID_B, PID_B, TOKEN_B), -1);
    assert_eq!(
        get_launched_from_uid(&mut host, controller, UID_A, PID_A, TOKEN_B),
        UID_A as i32
    );
    assert_eq!(
        get_launched_from_uid(&mut host, controller, 1000, 1, TOKEN_B),
        UID_A as i32
    );
    assert_eq!(
        get_launched_from_uid(&mut host, controller, UID_A, PID_A, 0xdead_beef),
        -1
    );

    start_target(&mut host, true);
    materialize(&state, (1u64 << 34) | 0x53);
    assert_eq!(
        get_launched_from_uid(&mut host, controller, UID_B, PID_B, (1u64 << 34) | 0x53),
        UID_A as i32
    );
}

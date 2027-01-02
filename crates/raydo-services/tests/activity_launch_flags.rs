//! Unit and wire tests for activity launch flags (`CLEAR_TASK`, `CLEAR_TOP`,
//! `SINGLE_TOP`, `NEW_TASK`) on both guest `startActivity` and host `open_url`.

use std::sync::{Arc, Mutex};

use raydo_aidl::lookup_by_name;
use raydo_parcel::BinderId;
use raydo_services::ams::{
    dispatch_with_caller, AmsState, DataAuthority, DataPattern, DeclaredComponent, Filter,
    IntentFacts, LaunchOrigin, OpenUrlDelivery, PackageRecord, PendingLaunch,
    START_DELIVERED_TO_TOP, START_RETURN_INTENT_TO_CALLER, START_SUCCESS, START_TASK_TO_FRONT,
};
use raydo_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState, ClientTransactionItem, Transition,
};
use raydo_services::error::codes;
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::value::Value;

const NEW_TASK: i32 = 0x1000_0000;
const SINGLE_TOP: i32 = 0x2000_0000;
const CLEAR_TOP: i32 = 0x0400_0000;
const CLEAR_TASK: i32 = 0x0000_8000;
const NO_ANIMATION: i32 = 0x0001_0000;
const MULTIPLE_TASK: i32 = 0x0800_0000;
/// The exact K-9 Mail 26.0 `FeatureLauncherActivity` flag word (`0x10008000`).
const NEW_CLEAR: i32 = NEW_TASK | CLEAR_TASK;
/// `ActivityManager.START_FLAG_ONLY_IF_NEEDED` (a `startFlags` bit).
const ONLY_IF_NEEDED: i32 = 1;

const PKG: &str = "dev.raydo.flags";
const MAIN: &str = "dev.raydo.flags.MainActivity";
const STANDARD: &str = "dev.raydo.flags.StandardActivity";
const SINGLE_TOP_ACT: &str = "dev.raydo.flags.SingleTopActivity";
const SINGLE_TASK_ACT: &str = "dev.raydo.flags.SingleTaskActivity";
const SINGLE_INSTANCE_ACT: &str = "dev.raydo.flags.SingleInstanceActivity";

fn view_filter(host: &str, path: &str) -> Filter {
    Filter {
        actions: vec!["android.intent.action.VIEW".into()],
        categories: vec![
            "android.intent.category.DEFAULT".into(),
            "android.intent.category.BROWSABLE".into(),
        ],
        schemes: vec!["flags".into()],
        authorities: vec![DataAuthority {
            host: Some(host.into()),
            port: -1,
            wild: false,
        }],
        paths: vec![DataPattern {
            pattern: Some(path.into()),
            kind: 0, // PATTERN_LITERAL
        }],
        mime_types: Vec::new(),
        priority: 0,
    }
}

fn flags_ams() -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10042,
        activities: vec![
            DeclaredComponent {
                package: PKG.into(),
                class: MAIN.into(),
                exported: true,
                launch_mode: 0,
                filters: vec![view_filter("app", "/main")],
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: STANDARD.into(),
                exported: true,
                launch_mode: 0,
                filters: vec![view_filter("app", "/standard")],
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_TOP_ACT.into(),
                exported: true,
                launch_mode: 1,
                filters: vec![view_filter("app", "/singletop")],
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_TASK_ACT.into(),
                exported: true,
                launch_mode: 2,
                filters: vec![view_filter("app", "/singletask")],
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_INSTANCE_ACT.into(),
                exported: true,
                launch_mode: 3,
                filters: vec![view_filter("app", "/singleinstance")],
                permission: None,
            },
        ],
        ..PackageRecord::default()
    });
    ams
}

fn component_intent(class: &str, flags: i32) -> IntentFacts {
    IntentFacts {
        component: Some((PKG.into(), class.into())),
        flags,
        ..IntentFacts::default()
    }
}

/// The front activity, which is the source of an app's own start (`0`: none).
fn front_activity(ams: &AmsState) -> u64 {
    ams.tasks
        .iter()
        .rev()
        .flat_map(|task| task.activities.iter().rev())
        .copied()
        .find(|token| ams.activities.iter().any(|a| a.token == *token && !a.finished))
        .unwrap_or(0)
}

fn atm_start_activity_wire(
    ams: &mut AmsState,
    intent: &IntentFacts,
    start_flags: i32,
) -> raydo_services::error::Result<Option<raydo_services::host::CallResult>> {
    let iface = "android.app.IActivityTaskManager";
    let method = lookup_by_name(iface, "startActivity")
        .unwrap_or_else(|| panic!("{iface}::startActivity missing from AIDL table"));
    // Layout: caller, callingPackage, callingFeatureId, intent, resolvedType,
    // resultTo, resultWho, requestCode, startFlags, profilerInfo, bOptions.
    let args = vec![
        Value::Binder(None),
        Value::Str(Some(PKG.into())),
        Value::Str(None),
        Value::Parcelable(intent.to_parcelable()),
        Value::Str(None),
        Value::Binder(Some(BinderId(front_activity(ams)))),
        Value::Str(None),
        Value::Int(-1),
        Value::Int(start_flags),
    ];
    dispatch_with_caller(ams, iface, method, &args, Some(0))
}

#[test]
fn guest_single_top_clear_task_reuses_top_without_clearing() {
    let mut ams = flags_ams();
    let initial = component_intent(STANDARD, 0);
    assert_eq!(
        ams.start_activity_origin_tagged(&initial, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
            .unwrap(),
        START_SUCCESS
    );
    assert_eq!(ams.activities.len(), 1);
    let first_token = ams.activities[0].token;
    let first_task = ams.tasks[0].id;
    let _ = ams.take_pending_launches();

    // `Instrumentation.execStartActivity` places flags on `Intent` and passes
    // `startFlags = 0` on the wire (exact K-9 Mail `0x20008000` shape).
    let reuse_intent = component_intent(STANDARD, SINGLE_TOP | CLEAR_TASK);
    let reply = atm_start_activity_wire(&mut ams, &reuse_intent, 0)
        .expect("0x20008000 must succeed")
        .expect("startActivity handled");
    assert_eq!(reply.reply, vec![Value::Int(START_DELIVERED_TO_TOP)]);
    assert_eq!(ams.activities.len(), 1);
    assert!(!ams.activities[0].finished);
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.tasks[0].id, first_task);
    assert_eq!(ams.tasks[0].activities, vec![first_token]);
    assert!(ams.pending_launches.is_empty());
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, first_token);

    // When the target is NOT on top, `CLEAR_TASK` without `NEW_TASK` is still
    // ignored and the target launches normally without clearing `STANDARD`.
    let other_intent = component_intent(MAIN, SINGLE_TOP | CLEAR_TASK);
    let reply = atm_start_activity_wire(&mut ams, &other_intent, 0)
        .expect("start")
        .expect("handled");
    assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)]);
    assert_eq!(ams.activities.len(), 2);
    assert!(ams.activities.iter().all(|a| !a.finished));
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.pending_launches.len(), 1);
    assert_eq!(ams.pending_launches[0].class, MAIN);
}

fn guest_start(ams: &mut AmsState, class: &str, flags: i32) {
    let reply = atm_start_activity_wire(ams, &component_intent(class, flags), 0)
        .unwrap_or_else(|e| panic!("{class} {flags:#x}: {e}"))
        .expect("startActivity handled");
    assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)]);
}

/// Assert `task` holds only one fresh, launching `class` and nothing was reused.
fn assert_new_root(ams: &AmsState, task: i32, class: &str) {
    let tokens = &ams.tasks.last().expect("front task").activities;
    assert_eq!(ams.tasks.last().unwrap().id, task, "the cleared task is reused");
    assert_eq!(tokens.len(), 1, "the new activity is the task's only record");
    let root = ams.activities.iter().find(|a| a.token == tokens[0]).unwrap();
    assert_eq!((root.class.as_str(), root.finished), (class, false));
    let launch = ams.pending_launches.last().expect("a fresh launch");
    assert_eq!((launch.token, launch.task_id), (root.token, task));
    assert!(ams.new_intents.is_empty(), "no onNewIntent to an old activity");
    assert!(ams.pending_new_intents.is_empty());
    assert!(ams.pending_resumes.is_empty());
}

#[test]
fn guest_new_task_clear_task_replaces_every_activity_in_the_task() {
    // No task to clear: an ordinary first launch.
    let mut fresh = flags_ams();
    guest_start(&mut fresh, MAIN, NEW_CLEAR);
    assert_new_root(&fresh, 1, MAIN);
    assert!(fresh.take_pending_finishes().is_empty());

    // MAIN is the target *and* the old root; the others are siblings that only
    // share the affinity.
    for (class, flags) in [
        (MAIN, NEW_CLEAR),
        (STANDARD, NEW_CLEAR | SINGLE_TOP | CLEAR_TOP),
        (SINGLE_TOP_ACT, NEW_CLEAR),
    ] {
        let mut ams = flags_ams();
        guest_start(&mut ams, MAIN, 0);
        guest_start(&mut ams, STANDARD, 0);
        let _ = ams.take_pending_launches();
        let old: Vec<u64> = ams.activities.iter().map(|a| a.token).collect();
        let task = ams.tasks[0].id;

        guest_start(&mut ams, class, flags);
        assert_eq!(ams.tasks.len(), 1);
        assert_new_root(&ams, task, class);
        assert!(ams.activities[..2].iter().all(|a| a.finished), "{class}");
        assert_eq!(ams.take_pending_finishes(), old, "bottom to top");
        assert!(ams.take_pending_finishes().is_empty(), "drained once");
    }
}

#[test]
fn new_task_clear_task_overrides_launch_mode_reuse() {
    for class in [SINGLE_TASK_ACT, SINGLE_TOP_ACT, SINGLE_INSTANCE_ACT] {
        let mut ams = flags_ams();
        guest_start(&mut ams, class, 0);
        let task = ams.tasks[0].id;
        let old = ams.activities[0].token;
        let _ = ams.take_pending_launches();
        guest_start(&mut ams, class, NEW_CLEAR);
        assert_eq!(ams.tasks.len(), 1, "{class}");
        assert_new_root(&ams, task, class);
        assert_eq!(ams.take_pending_finishes(), vec![old], "{class}");
    }
}

#[test]
fn multiple_task_starts_a_fresh_task_and_clears_nothing() {
    let mut ams = flags_ams();
    guest_start(&mut ams, MAIN, 0);
    let _ = ams.take_pending_launches();
    guest_start(&mut ams, MAIN, NEW_CLEAR | MULTIPLE_TASK);
    assert_eq!(ams.tasks.len(), 2);
    assert_new_root(&ams, 2, MAIN);
    assert!(ams.activities.iter().all(|a| !a.finished));
    assert!(ams.take_pending_finishes().is_empty());

    // `getReusableTask`: singleTask goes into its existing task regardless.
    let mut single = flags_ams();
    guest_start(&mut single, SINGLE_TASK_ACT, 0);
    let _ = single.take_pending_launches();
    guest_start(&mut single, SINGLE_TASK_ACT, NEW_CLEAR | MULTIPLE_TASK);
    assert_eq!(single.tasks.len(), 1);
    assert_new_root(&single, 1, SINGLE_TASK_ACT);
    assert_eq!(single.take_pending_finishes().len(), 1);
}

#[test]
fn only_the_matching_task_is_cleared() {
    let affinity = |ams: &mut AmsState, class: &str, name: &str| {
        ams.manifests
            .activity_affinities
            .insert((PKG.into(), class.into()), name.into());
    };
    // A different affinity, or none, never clears the application's main task.
    for name in ["dev.raydo.other", ""] {
        let mut ams = flags_ams();
        affinity(&mut ams, STANDARD, name);
        guest_start(&mut ams, MAIN, 0);
        let _ = ams.take_pending_launches();
        guest_start(&mut ams, STANDARD, NEW_CLEAR);
        assert_eq!(ams.tasks.len(), 2, "{name:?}");
        assert_new_root(&ams, 2, STANDARD);
        assert!(ams.take_pending_finishes().is_empty());
        let _ = ams.take_pending_launches();

        // The same component's own (background) task is found by its root.
        assert_eq!(
            ams.start_activity_origin_tagged(
                &component_intent(MAIN, NEW_TASK),
                0,
                0,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(0),
            )
            .unwrap(),
            START_TASK_TO_FRONT
        );
        ams.pending_resumes.clear();
        let standard = ams.activities[1].token;
        guest_start(&mut ams, STANDARD, NEW_CLEAR);
        assert_eq!(ams.tasks.len(), 2, "{name:?}");
        assert_new_root(&ams, 2, STANDARD);
        assert_eq!(ams.take_pending_finishes(), vec![standard]);
        assert!(!ams.activities[0].finished, "MAIN's task is untouched");
    }

    // A task topped by a singleInstance activity is not an affinity match.
    let mut ams = flags_ams();
    guest_start(&mut ams, SINGLE_INSTANCE_ACT, 0);
    let _ = ams.take_pending_launches();
    guest_start(&mut ams, MAIN, NEW_CLEAR);
    assert_eq!(ams.tasks.len(), 2);
    assert!(ams.take_pending_finishes().is_empty());
}

/// A (affinity X) starts B (affinity Y) in its task and finishes. The task keeps
/// A's identity: Y does not select it, and a relaunch of A does.
#[test]
fn a_finished_root_keeps_the_identity_of_its_task() {
    let task_of_a_topped_by_b = || {
        let mut ams = flags_ams();
        for class in [STANDARD, SINGLE_TOP_ACT] {
            ams.manifests
                .activity_affinities
                .insert((PKG.into(), class.into()), "dev.raydo.y".into());
        }
        guest_start(&mut ams, MAIN, 0);
        guest_start(&mut ams, STANDARD, 0);
        let _ = ams.take_pending_launches();
        let tokens = ams.tasks[0].activities.clone();
        assert!(ams.finish_activity(tokens[0]));
        assert_eq!(ams.tasks[0].activities, vec![tokens[1]]);
        (ams, tokens[1])
    };

    // C shares B's affinity, not A's. B itself was never the root either.
    for class in [SINGLE_TOP_ACT, STANDARD] {
        let (mut ams, b) = task_of_a_topped_by_b();
        guest_start(&mut ams, class, NEW_CLEAR);
        assert_eq!(ams.tasks.len(), 2, "{class}");
        assert_eq!(ams.tasks[0].activities, vec![b], "{class}");
        assert_new_root(&ams, 2, class);
        assert!(ams.take_pending_finishes().is_empty(), "{class}");
    }

    let (mut ams, b) = task_of_a_topped_by_b();
    guest_start(&mut ams, MAIN, NEW_CLEAR);
    assert_eq!(ams.tasks.len(), 1);
    assert_new_root(&ams, 1, MAIN);
    assert_eq!(ams.take_pending_finishes(), vec![b]);

    // A sibling of A (affinity X) reuses the task. A new root does not change the
    // task's identity (`Task.setIntent`).
    let (mut ams, b) = task_of_a_topped_by_b();
    guest_start(&mut ams, SINGLE_TASK_ACT, NEW_CLEAR);
    assert_new_root(&ams, 1, SINGLE_TASK_ACT);
    assert_eq!(ams.take_pending_finishes(), vec![b]);
    assert_eq!(ams.tasks[0].root.as_ref().unwrap().class, MAIN);
}

/// The primary activity enters its task when the guest reports it. The task gets
/// the same identity as one the host created.
#[test]
fn an_adopted_root_keeps_the_identity_of_its_task() {
    let mut ams = flags_ams();
    ams.manifests
        .activity_affinities
        .insert((PKG.into(), STANDARD.into()), "dev.raydo.y".into());
    ams.register_adopted_activity(ROOT, PKG, MAIN);
    guest_start(&mut ams, STANDARD, 0);
    let _ = ams.take_pending_launches();
    let b = ams.tasks[0].activities[1];
    assert!(ams.finish_activity(ROOT));
    guest_start(&mut ams, MAIN, NEW_CLEAR);
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.take_pending_finishes(), vec![b]);
}

#[test]
fn clear_task_without_new_task_never_clears() {
    for flags in [CLEAR_TASK, SINGLE_TOP | CLEAR_TASK] {
        let mut ams = flags_ams();
        guest_start(&mut ams, MAIN, 0);
        guest_start(&mut ams, STANDARD, flags);
        guest_start(&mut ams, SINGLE_TOP_ACT, flags);
        assert_eq!(ams.tasks.len(), 1, "{flags:#x}");
        assert_eq!(ams.tasks[0].activities.len(), 3, "{flags:#x}");
        assert!(ams.activities.iter().all(|a| !a.finished), "{flags:#x}");
        assert!(ams.pending_finishes.is_empty(), "{flags:#x}");
    }
}

const ATM: &str = "android.app.IActivityTaskManager";
const CLIENT: &str = "android.app.IActivityClientController";
const GUEST_TAG: u64 = 1 << 32;
const ROOT: u64 = GUEST_TAG | 0x41;
const SECOND: u64 = GUEST_TAG | 0x42;
const FRESH: u64 = GUEST_TAG | 0x43;

/// An attached primary process running MAIN, driven through the real services.
struct Session {
    state: Arc<Mutex<AtmsState>>,
}

impl Session {
    fn new() -> Self {
        let mut state = AtmsState::new();
        state.ams.manifests = flags_ams().manifests;
        state.set_primary_activity(PKG, MAIN);
        state.attach_application(0x1000, 7, PKG);
        state.finish_attach_application(7).expect("attach");
        Self { state: Arc::new(Mutex::new(state)) }
    }

    fn try_call(
        &self,
        kind: AtmsInterface,
        iface: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Vec<String>, String> {
        let method = lookup_by_name(iface, name).expect("image table");
        AtmsService::new(kind, Arc::clone(&self.state), Wiring::default())
            .call(iface, method, args)
            .map(|result| result.deliveries.into_iter().map(|d| d.method).collect())
            .map_err(|e| format!("{name}: {e}"))
    }

    fn client(&self, name: &str, args: &[Value]) -> Vec<String> {
        self.try_call(AtmsInterface::ClientController, CLIENT, name, args)
            .expect("client call")
    }

    fn resumed(&self, token: u64) -> Vec<String> {
        self.client("activityResumed", &[Value::Binder(Some(BinderId(token))), Value::Bool(true)])
    }

    /// `startActivity` from `caller`; returns the encoded deliveries.
    fn start(&self, caller: u64, class: &str, flags: i32) -> Vec<String> {
        self.start_with(caller, class, flags, 0).expect("start")
    }

    fn start_with(
        &self,
        caller: u64,
        class: &str,
        flags: i32,
        start_flags: i32,
    ) -> Result<Vec<String>, String> {
        self.try_call(
            AtmsInterface::ActivityTaskManager,
            ATM,
            "startActivity",
            &[
                Value::Binder(None),
                Value::Str(Some(PKG.into())),
                Value::Str(None),
                Value::Parcelable(component_intent(class, flags).to_parcelable()),
                Value::Str(None),
                Value::Binder(Some(BinderId(caller))),
                Value::Str(None),
                Value::Int(-1),
                Value::Int(start_flags),
            ],
        )
    }

    /// The lifecycle items queued by `f`, as `(token, item)`.
    fn items(&self, f: impl FnOnce(&mut AtmsState)) -> Vec<(u64, ClientTransactionItem)> {
        let mut state = self.state.lock().unwrap();
        state.pending_lifecycle_calls.clear();
        f(&mut state);
        state
            .pending_lifecycle_calls
            .iter()
            .map(|c| (c.token, c.item.clone()))
            .collect()
    }
}

#[test]
fn cleared_activities_are_paused_and_destroyed_and_the_new_root_becomes_top() {
    let session = Session::new();
    session.resumed(ROOT);
    assert!(session.start(ROOT, STANDARD, 0).is_empty());
    session.client("activityPaused", &[Value::Binder(Some(BinderId(ROOT)))]);
    session.resumed(SECOND);

    let items = session.items(|state| {
        state
            .ams
            .start_activity_with_caller(
                &component_intent(SINGLE_TOP_ACT, NEW_CLEAR),
                0,
                SECOND,
                -1,
                None,
                Some(0),
            )
            .expect("clearing start");
        state.enqueue_pending_resumes();
    });
    assert_eq!(
        items,
        vec![
            (ROOT, ClientTransactionItem::DestroyActivity { finished: true }),
            (SECOND, ClientTransactionItem::PauseActivity { finished: true, user_leaving: false, auto_entering_pip: false }),
            (SECOND, ClientTransactionItem::DestroyActivity { finished: true }),
        ]
    );
    {
        let state = session.state.lock().unwrap();
        assert!(state.activities.iter().all(|a| a.finished));
        assert!(state.tops.is_empty(), "a cleared activity is not the top");
        assert!(!state.task_finished_proof(), "the new root is still owed");
        assert_eq!(state.ams.pending_launches[0].result_to, 0);
    }

    // The app finishing itself afterwards is a duplicate request, not a resume.
    let again = session.items(|state| state.finish_activity(SECOND, 0, None).expect("finish"));
    assert!(again.is_empty(), "{again:?}");

    for token in [ROOT, SECOND] {
        let out = session.client("activityDestroyed", &[Value::Binder(Some(BinderId(token)))]);
        assert!(out.is_empty(), "destroy resumes nothing: {out:?}");
    }
    session.resumed(FRESH);
    // K-9 Mail: a finished activity reports a late resume after the new root did.
    session.state.lock().unwrap().activities[0].lifecycle = ActivityLifecycle::Paused;
    session.resumed(ROOT);
    let state = session.state.lock().unwrap();
    assert_eq!(state.lifecycle_of(FRESH), Some(ActivityLifecycle::Resumed));
    assert_eq!(state.tops.get(&0), Some(&FRESH));
    assert_eq!(state.ams.tasks.len(), 1);
    assert_eq!(state.ams.tasks[0].activities, vec![FRESH]);
}

#[test]
fn a_clearing_start_from_on_create_destroys_its_unreported_caller() {
    let session = Session::new();
    // ROOT has reported nothing yet: the start itself names it. The wire call
    // must encode both transactions for the app thread.
    let sent = session.start(ROOT, STANDARD, NEW_CLEAR);
    assert_eq!(sent, vec!["scheduleTransaction"], "one Destroy, never resumed");
    session.resumed(FRESH);
    let state = session.state.lock().unwrap();
    assert!(state.activities.iter().any(|a| a.token == ROOT && a.finished));
    let fresh = state.activities.iter().find(|a| a.token == FRESH).unwrap();
    assert_eq!((fresh.activity.as_str(), fresh.finished), (STANDARD, false));
    assert_eq!(state.ams.tasks.last().unwrap().activities, vec![FRESH]);
}

#[test]
fn a_launch_overtaken_by_a_clear_is_destroyed_once_the_guest_reports_it() {
    let session = Session::new();
    session.resumed(ROOT);
    session.start(ROOT, STANDARD, 0);
    // STANDARD is still a placeholder; only ROOT can be torn down now.
    let sent = session.start(ROOT, SINGLE_TOP_ACT, NEW_CLEAR);
    assert_eq!(sent.len(), 2, "Pause + Destroy for ROOT: {sent:?}");
    assert_eq!(session.state.lock().unwrap().ams.pending_finishes.len(), 1);
    let sent = session.resumed(SECOND);
    assert_eq!(sent.len(), 2, "Pause + Destroy for STANDARD: {sent:?}");
    assert_eq!(
        session.resumed(FRESH),
        vec!["scheduleTransaction", "scheduleEnterAnimationComplete"],
        "top-resumed change, then the enter animation"
    );
    let state = session.state.lock().unwrap();
    assert!(state.ams.pending_finishes.is_empty());
    assert_eq!(state.tops.get(&0), Some(&FRESH));
    let live: Vec<&str> = state
        .activities
        .iter()
        .filter(|a| !a.finished)
        .map(|a| a.activity.as_str())
        .collect();
    assert_eq!(live, vec![SINGLE_TOP_ACT]);
}

#[test]
fn guest_clear_top_miss_creates_and_a_hit_clears_down_to_the_target() {
    // 1. Fresh state miss creates target normally.
    let mut fresh = flags_ams();
    let ct_std = component_intent(STANDARD, CLEAR_TOP);
    assert_eq!(
        atm_start_activity_wire(&mut fresh, &ct_std, 0)
            .unwrap()
            .unwrap()
            .reply,
        vec![Value::Int(START_SUCCESS)]
    );
    assert_eq!(fresh.activities.len(), 1);
    assert_eq!(fresh.activities[0].class, STANDARD);
    assert_eq!(fresh.pending_launches.len(), 1);

    // 2. Live task with a different activity -> miss creates target normally.
    let mut diff = flags_ams();
    diff.start_activity_origin_tagged(
        &component_intent(MAIN, 0),
        0,
        0,
        -1,
        None,
        LaunchOrigin::Guest,
        Some(0),
    )
    .unwrap();
    let _ = diff.take_pending_launches();
    assert_eq!(
        diff.start_activity_origin_tagged(&ct_std, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
            .unwrap(),
        START_SUCCESS
    );
    assert_eq!(diff.activities.len(), 2);
    assert_eq!(diff.pending_launches.len(), 1);
    assert_eq!(diff.pending_launches[0].class, STANDARD);

    // 3. Finished instance of target does not count as a live hit.
    diff.activities[1].finished = true;
    let _ = diff.take_pending_launches();
    assert_eq!(
        diff.start_activity_origin_tagged(&ct_std, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
            .unwrap(),
        START_SUCCESS
    );
    assert_eq!(diff.activities.len(), 3);
    assert_eq!(diff.pending_launches.len(), 1);

    // 4. Live hit on a standard target at the top: it finishes and a new
    // instance takes its place.
    let old = diff.activities[2].token;
    let _ = diff.take_pending_launches();
    atm_start_activity_wire(&mut diff, &ct_std, 0).expect("top standard hit");
    let fresh = diff.pending_launches[0].token;
    assert_eq!(diff.take_pending_finishes(), vec![old]);
    assert_eq!(diff.tasks[0].activities.last(), Some(&fresh));
    assert!(diff.new_intents.is_empty());

    // 5. A buried standard target finishes with everything above it, top first.
    let _ = diff.take_pending_launches();
    atm_start_activity_wire(&mut diff, &component_intent(MAIN, 0), 0).expect("bury it");
    let above = diff.pending_launches[0].token;
    let _ = diff.take_pending_launches();
    atm_start_activity_wire(&mut diff, &ct_std, 0).expect("buried standard hit");
    assert_eq!(diff.take_pending_finishes(), vec![above, fresh]);
    assert_eq!(diff.pending_launches.len(), 1);
    assert!(diff.new_intents.is_empty());

    // 6. CLEAR_TOP | SINGLE_TOP: top and buried hits get onNewIntent.
    let mut single_top = flags_ams();
    let ct_st = component_intent(SINGLE_TOP_ACT, CLEAR_TOP | SINGLE_TOP);
    single_top
        .start_activity_origin_tagged(&ct_st, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
        .unwrap();
    let top_tok = single_top.activities[0].token;
    let _ = single_top.take_pending_launches();
    assert_eq!(
        single_top
            .start_activity_origin_tagged(&ct_st, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
            .unwrap(),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(single_top.activities.len(), 1);
    assert_eq!(single_top.new_intents.len(), 1);
    assert_eq!(single_top.new_intents[0].0, top_tok);
    assert!(single_top.pending_launches.is_empty());

    // Bury SINGLE_TOP_ACT beneath MAIN: MAIN finishes, the instance is reused.
    atm_start_activity_wire(&mut single_top, &component_intent(MAIN, 0), 0).expect("bury it");
    let above = single_top.pending_launches[0].token;
    let _ = single_top.take_pending_launches();
    let reply = atm_start_activity_wire(&mut single_top, &ct_st, 0)
        .expect("buried hit")
        .expect("handled");
    assert_eq!(reply.reply, vec![Value::Int(START_DELIVERED_TO_TOP)]);
    assert_eq!(single_top.take_pending_finishes(), vec![above]);
    assert_eq!(single_top.new_intents.last().map(|(token, _)| *token), Some(top_tok));
    assert!(single_top.pending_launches.is_empty());

    // 7. NEW_TASK | CLEAR_TOP | SINGLE_TOP reuses the root.
    let mut root_reuse = flags_ams();
    root_reuse
        .start_activity_origin_tagged(
            &component_intent(MAIN, 0),
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0),
        )
        .unwrap();
    let root_tok = root_reuse.activities[0].token;
    root_reuse
        .start_activity_origin_tagged(
            &component_intent(STANDARD, 0),
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0),
        )
        .unwrap();
    let _ = root_reuse.take_pending_launches();
    assert_eq!(
        root_reuse
            .start_activity_origin_tagged(
                &component_intent(MAIN, NEW_TASK | CLEAR_TOP | SINGLE_TOP),
                0,
                0,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(0),
            )
            .unwrap(),
        START_DELIVERED_TO_TOP
    );
    assert!(root_reuse.activities[1].finished);
    assert_eq!(root_reuse.new_intents.len(), 1);
    assert_eq!(root_reuse.new_intents[0].0, root_tok);

    // 8. Existing singleTask reuse path with CLEAR_TOP is preserved.
    let mut stask = flags_ams();
    stask
        .start_activity_origin_tagged(
            &component_intent(SINGLE_TASK_ACT, 0),
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0),
        )
        .unwrap();
    let stask_tok = stask.activities[0].token;
    stask
        .start_activity_origin_tagged(
            &component_intent(MAIN, 0),
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0),
        )
        .unwrap();
    let _ = stask.take_pending_launches();
    assert_eq!(
        stask
            .start_activity_origin_tagged(
                &component_intent(SINGLE_TASK_ACT, CLEAR_TOP),
                0,
                0,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(0),
            )
            .unwrap(),
        START_DELIVERED_TO_TOP
    );
    assert!(stask.activities[1].finished);
    assert_eq!(stask.new_intents.len(), 1);
    assert_eq!(stask.new_intents[0].0, stask_tok);
}

#[test]
fn no_animation_no_user_action_and_plain_intent_flags_are_accepted() {
    const NO_USER_ACTION: i32 = 0x0004_0000;
    const PLAIN: [i32; 6] = [0x4, 0x8, 0x10, 0x20, 0x100, i32::MIN];
    for flag in [NO_ANIMATION, NO_USER_ACTION]
        .into_iter()
        .chain(PLAIN)
        .chain([NO_ANIMATION | NO_USER_ACTION | 0x4, NEW_CLEAR | NO_ANIMATION])
    {
        let mut ams = flags_ams();
        let intent = component_intent(MAIN, flag);
        let reply = atm_start_activity_wire(&mut ams, &intent, 0)
            .unwrap_or_else(|e| panic!("{flag:#x} must be accepted: {e}"))
            .expect("startActivity handled");
        assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)], "{flag:#x}");
        assert_eq!(ams.pending_launches.len(), 1, "{flag:#x}");
        assert_eq!(ams.pending_launches[0].intent.flags, flag | NEW_TASK, "{flag:#x}");
    }
}

#[test]
fn no_user_action_clears_user_leaving_and_default_keeps_it() {
    // The pause belongs to the process that loses the top (MPROC5): the new
    // top lives in process 1 and its launch facts carry the flag word.
    let token = |tag: u32, wire: u64| GUEST_TAG | (u64::from(tag) << 34) | wire;
    for (flags, expected) in [(0, true), (0x0004_0000, false)] {
        let mut atms = AtmsState::new();
        atms.process_started(0, PKG, 10_042, 0);
        atms.process_started(1, PKG, 10_043, 0);
        atms.attach_application_for(0, token(0, 0x10), 1, PKG);
        atms.attach_application_for(1, token(1, 0x10), 2, PKG);
        let previous = token(0, 0xa9);
        atms.ensure_activity(previous, MAIN);
        atms.transition(previous, Transition::Create).unwrap();
        atms.transition(previous, Transition::Start).unwrap();
        atms.activity_resumed(previous, true).unwrap();
        atms.pending_lifecycle_calls.clear();

        let next = token(1, 0xb9);
        atms.ams.launch_facts.insert(
            next,
            PendingLaunch {
                token: next,
                package: PKG.into(),
                class: MAIN.into(),
                intent: component_intent(MAIN, flags),
                task_id: 1,
                result_to: 0,
                request_code: -1,
                result_who: None,
                origin: LaunchOrigin::Guest,
                caller_tag: Some(1),
                launched_from_uid: 10_043,
                share_identity: false,
                state: None,
                persistent_state: None,
            },
        );
        atms.ensure_activity(next, MAIN);
        atms.transition(next, Transition::Create).unwrap();
        atms.transition(next, Transition::Start).unwrap();
        atms.activity_resumed(next, true).unwrap();
        let pause = atms
            .pending_lifecycle_calls
            .iter()
            .find(|call| {
                call.token == previous
                    && matches!(call.item, ClientTransactionItem::PauseActivity { .. })
            })
            .expect("the displaced activity is paused");
        let ClientTransactionItem::PauseActivity {
            finished,
            user_leaving,
            auto_entering_pip,
        } = pause.item
        else {
            unreachable!()
        };
        assert!(!finished, "{flags:#x}");
        assert_eq!(user_leaving, expected, "{flags:#x}");
        assert!(!auto_entering_pip, "{flags:#x}");
    }
}

/// `startFlags` is not a second `Intent` flag word: a launch flag in it is an
/// unknown start flag, alone or combined with a valid `Intent` word.
#[test]
fn unsupported_start_flags_are_refused_before_mutation() {
    for (intent_flags, start_flags) in [
        (0, NEW_CLEAR),
        (NEW_CLEAR, 2),
        (NEW_CLEAR, ONLY_IF_NEEDED | 2),
        (NEW_CLEAR, i32::MIN),
    ] {
        let mut ams = flags_ams();
        guest_start(&mut ams, MAIN, 0);
        guest_start(&mut ams, STANDARD, 0);
        let (tasks, activities) = (ams.tasks.clone(), ams.activities.clone());
        let launches = ams.pending_launches.clone();
        let err =
            atm_start_activity_wire(&mut ams, &component_intent(MAIN, intent_flags), start_flags)
                .expect_err("unsupported startFlags");
        assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
        assert!(err.to_string().contains(&format!("startFlags {start_flags:#x}")), "{err}");
        assert_eq!((&ams.tasks, &ams.activities), (&tasks, &activities));
        assert_eq!(ams.pending_launches, launches);
        assert!(ams.pending_finishes.is_empty());
    }
}

/// S1: ATMS adopts the `resultTo` of a clearing or if-needed start. That binds the
/// token to the first pending launch, so a refused start must not reach it.
#[test]
fn a_refused_start_does_not_adopt_its_caller() {
    let session = Session::new();
    session.resumed(ROOT);
    session.start(ROOT, STANDARD, 0);
    let snapshot = || {
        let state = session.state.lock().unwrap();
        (
            state.ams.pending_launches.clone(),
            state.ams.activities.clone(),
            state.ams.tasks.clone(),
            state.activities.iter().map(|a| (a.token, a.activity.clone())).collect::<Vec<_>>(),
        )
    };
    let before = snapshot();
    assert_eq!(before.0.len(), 1, "STANDARD waits for its guest token");
    for (flags, start_flags) in [
        (NEW_CLEAR, 2),
        (NEW_CLEAR, ONLY_IF_NEEDED | 2),
        (NEW_CLEAR | NO_ANIMATION, 4),
    ] {
        session
            .start_with(SECOND, SINGLE_TOP_ACT, flags, start_flags)
            .expect_err("a refused start");
        assert!(snapshot() == before, "{flags:#x}/{start_flags:#x} changed the state");
    }
    // The same call with valid words does adopt SECOND as STANDARD.
    session
        .start_with(SECOND, SINGLE_TOP_ACT, NEW_CLEAR, ONLY_IF_NEEDED)
        .expect("a valid start");
    let after = snapshot();
    assert!(after.3.contains(&(SECOND, STANDARD.to_string())), "{:?}", after.3);
}

/// `Activity.startActivityIfNeeded` passes `START_FLAG_ONLY_IF_NEEDED` in
/// `startFlags` (AnkiDroid 2.25.3's `IntentHandler`, intent flags `0x10008000`).
/// AOSP drops it when the caller is another component.
#[test]
fn only_if_needed_starts_a_component_other_than_the_caller() {
    let session = Session::new();
    // ROOT (MAIN) starts STANDARD from `onCreate`: it has reported nothing yet.
    let sent = session.start_with(ROOT, STANDARD, NEW_CLEAR, ONLY_IF_NEEDED);
    assert_eq!(sent.map(|sent| sent.len()), Ok(1), "Destroy for ROOT");
    let state = session.state.lock().unwrap();
    assert_new_root(&state.ams, state.ams.tasks[0].id, STANDARD);
    assert_eq!(state.ams.pending_launches[0].intent.flags, NEW_CLEAR);
}

/// "Not needed": when the caller component is the started component, AOSP
/// returns `START_RETURN_INTENT_TO_CALLER` (1) and does not launch.
#[test]
fn only_if_needed_for_the_callers_own_component_returns_intent_to_caller() {
    let session = Session::new();
    for flags in [0, NEW_CLEAR] {
        let sent = session
            .start_with(ROOT, MAIN, flags, ONLY_IF_NEEDED)
            .expect("the caller's own component is already there");
        assert!(sent.is_empty(), "{sent:?}");
        let state = session.state.lock().unwrap();
        assert!(state.ams.pending_launches.is_empty());
        assert_eq!(state.ams.tasks[0].activities, vec![ROOT], "nothing is cleared");
        assert!(state.ams.new_intents.is_empty());
    }
    // Negative twin: an unhonoured startFlags bit is still refused.
    assert!(
        session
            .start_with(ROOT, MAIN, 0, ONLY_IF_NEEDED | 2)
            .expect_err("an unhonoured startFlags bit")
            .contains("startFlags 0x3")
    );

    // An unknown caller counts as the front task's top activity.
    let mut ams = flags_ams();
    guest_start(&mut ams, MAIN, 0);
    let _ = ams.take_pending_launches();
    assert_eq!(
        ams.start_activity(&component_intent(MAIN, 0), ONLY_IF_NEEDED, 0, -1)
            .expect("the top activity's own component"),
        START_RETURN_INTENT_TO_CALLER
    );
    assert_eq!(ams.activities.len(), 1);
    assert!(ams.pending_launches.is_empty());
    assert_eq!(
        ams.start_activity(&component_intent(STANDARD, 0), ONLY_IF_NEEDED, 0, -1)
            .expect("another component"),
        START_SUCCESS
    );
    assert_eq!(ams.activities.len(), 2);
}

/// The four `Intent.FLAG_GRANT_*_URI_PERMISSION` bits are carried on the
/// launched intent (`0xc3` is KeePassDX's real grant word); they are not a
/// second `startFlags` word.
#[test]
fn intent_uri_grant_flags_are_accepted_and_recorded() {
    const GRANT: i32 = 0xc3;
    for grant in [0x1, 0x2, 0x40, 0x80, GRANT] {
        let mut ams = flags_ams();
        let intent = component_intent(MAIN, NEW_CLEAR | grant);
        let reply = atm_start_activity_wire(&mut ams, &intent, 0)
            .expect("URI grant flags are accepted")
            .expect("startActivity handled");
        assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)], "{grant:#x}");
        assert_eq!(ams.pending_launches.len(), 1, "{grant:#x}");
        assert_eq!(ams.pending_launches[0].intent.flags, NEW_CLEAR | grant);
    }
    // `ONLY_IF_NEEDED` in `startFlags` with the read-grant bit in `Intent`
    // still means the caller's own component: no launch, code 1.
    let mut ams = flags_ams();
    guest_start(&mut ams, MAIN, 0);
    let _ = ams.take_pending_launches();
    assert_eq!(
        ams.start_activity(&component_intent(MAIN, NEW_CLEAR | 0x1), ONLY_IF_NEEDED, 0, -1)
            .expect("grant read with only-if-needed"),
        START_RETURN_INTENT_TO_CALLER
    );
    assert!(ams.pending_launches.is_empty());

    // Negative twin: grant bits do not excuse an unhonoured start flag.
    let mut ams = flags_ams();
    let err = atm_start_activity_wire(&mut ams, &component_intent(MAIN, NEW_CLEAR | GRANT), 2)
        .expect_err("an unhonoured start flag");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert!(err.to_string().contains("startFlags 0x2"), "{err}");
    assert!(ams.activities.is_empty());
    assert!(ams.pending_launches.is_empty());
}

#[test]
fn host_open_url_launch_flags_cases() {
    // 1. A link has no source activity, so its start always has NEW_TASK, and
    // 0x20008000 (SINGLE_TOP | CLEAR_TASK) clears the task.
    let mut ams = flags_ams();
    let first = ams
        .open_url("flags://app/standard", None, None, SINGLE_TOP | CLEAR_TASK)
        .expect("fresh 0x20008000 launch");
    assert_eq!(first.delivery, OpenUrlDelivery::Launch);
    let _ = ams.take_pending_launches();
    let second = ams
        .open_url("flags://app/standard", None, None, SINGLE_TOP | CLEAR_TASK)
        .expect("0x20008000 again");
    assert_eq!(second.delivery, OpenUrlDelivery::Launch);
    assert_eq!(second.task_id, first.task_id);
    assert_eq!(ams.take_pending_finishes(), vec![first.token]);

    // 2. NEW_TASK | CLEAR_TASK clears the task, whatever the target's launch mode.
    for (path, class) in [("main", MAIN), ("standard", STANDARD), ("singletask", SINGLE_TASK_ACT)] {
        for _ in 0..2 {
            let old = *ams.tasks[0].activities.last().unwrap();
            let task = ams.tasks[0].id;
            let _ = ams.take_pending_launches();
            ams.new_intents.clear();
            ams.pending_new_intents.clear();
            let outcome = ams
                .open_url(&format!("flags://app/{path}"), None, None, NEW_CLEAR | SINGLE_TOP)
                .expect("task clearing deep link");
            assert_eq!(outcome.delivery, OpenUrlDelivery::Launch, "{path}");
            assert_eq!(outcome.task_id, task);
            assert_eq!(ams.tasks.len(), 1);
            assert_new_root(&ams, task, class);
            assert_eq!(ams.take_pending_finishes(), vec![old], "{path}");
        }
    }

    // 3. CLEAR_TOP fresh miss creates target.
    let mut ct = flags_ams();
    let miss = ct
        .open_url("flags://app/standard", None, None, CLEAR_TOP)
        .expect("CLEAR_TOP fresh miss");
    assert_eq!(miss.delivery, OpenUrlDelivery::Launch);
    assert_eq!(ct.activities.len(), 1);

    // 4. CLEAR_TOP miss on live task with different activity creates target.
    let other_miss = ct
        .open_url("flags://app/main", None, None, CLEAR_TOP)
        .expect("CLEAR_TOP different activity miss");
    assert_eq!(other_miss.delivery, OpenUrlDelivery::Launch);
    assert_eq!(ct.activities.len(), 2);
    let _ = ct.take_pending_launches();

    // 5. CLEAR_TOP live hit (buried standard activity): both activities finish and
    // a new instance starts in the task.
    let fresh = ct
        .open_url("flags://app/standard", None, None, CLEAR_TOP)
        .expect("CLEAR_TOP buried hit");
    assert_eq!(fresh.delivery, OpenUrlDelivery::Launch);
    assert_eq!(ct.tasks.len(), 1);
    assert_eq!(ct.tasks[0].activities, vec![fresh.token]);
    assert_eq!(ct.take_pending_finishes(), vec![other_miss.token, miss.token]);
    let _ = ct.take_pending_launches();

    // 6. CLEAR_TOP | SINGLE_TOP: a buried hit gets the link.
    let above = ct
        .open_url("flags://app/main", None, None, 0)
        .expect("an activity above");
    let _ = ct.take_pending_launches();
    let reused = ct
        .open_url("flags://app/standard", None, None, CLEAR_TOP | SINGLE_TOP)
        .expect("CLEAR_TOP | SINGLE_TOP buried hit");
    assert_eq!(reused.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(reused.token, fresh.token);
    assert_eq!(ct.take_pending_finishes(), vec![above.token]);
    let live = ct.activities.len();

    // 7. Unknown bit refused before mutation.
    for flag in [NO_ANIMATION, i32::MIN, NEW_CLEAR | 1, NEW_CLEAR | MULTIPLE_TASK] {
        let err = ct
            .open_url("flags://app/main", None, None, flag)
            .expect_err("unknown bit refused");
        assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API, "{flag:#x}");
        assert!(err.to_string().contains(&format!("{flag:#x}")), "{err}");
        assert_eq!(ct.activities.len(), live);
        assert!(ct.pending_launches.is_empty());
    }
}

fn auto_pip_session() -> Session {
    let session = Session::new();
    session.resumed(ROOT);
    let mut state = session.state.lock().unwrap();
    state.supports_picture_in_picture = true;
    state
        .ams
        .manifests
        .picture_in_picture_activities
        .insert((PKG.into(), MAIN.into()));
    let mut params = raydo_services::atms::PipParams::empty();
    params.auto_enter_enabled = Some(true);
    state.pip.params.insert(ROOT, params);
    state.pending_lifecycle_calls.clear();
    drop(state);
    session
}

fn no_user_action() -> i32 {
    0x0004_0000
}

#[test]
fn same_task_start_does_not_auto_enter_pip() {
    let session = auto_pip_session();
    let delivered = session.start(ROOT, STANDARD, 0);
    assert!(delivered.is_empty(), "primary local launch pauses itself: {delivered:?}");
    let mut state = session.state.lock().unwrap();
    assert!(state.pip.pinned.is_none(), "same-task start is not a task switch");
    let placeholder = state.ams.pending_launches.last().unwrap().token;
    assert!(!state.auto_pip_pending.contains(&placeholder));
    assert!(!state.take_local_launch_auto_pip(0));
    assert!(
        state.pending_lifecycle_calls.is_empty(),
        "the host queues no pause for a same-process local launch"
    );
}

#[test]
fn task_switch_start_auto_enters_pip_and_primary_guest_schedules_the_pause() {
    let session = auto_pip_session();
    let delivered = session.start(ROOT, STANDARD, NEW_TASK | MULTIPLE_TASK);
    assert!(
        delivered.is_empty(),
        "the guest schedules its own autoEnteringPip pause: {delivered:?}"
    );
    let mut state = session.state.lock().unwrap();
    let pinned = state.pip.pinned.as_ref().expect("old task is pinned");
    assert_eq!(pinned.token, ROOT);
    assert_eq!(pinned.activity, MAIN);
    let placeholder = state.ams.pending_launches.last().unwrap().token;
    assert!(state.auto_pip_pending.contains(&placeholder));
    assert!(state.pending_lifecycle_calls.is_empty());
    assert!(state.take_local_launch_auto_pip(0));
    assert!(!state.take_local_launch_auto_pip(0), "the flag is consumed once");
}

#[test]
fn no_user_action_suppresses_task_switch_auto_pip() {
    let session = auto_pip_session();
    let delivered = session.start(ROOT, STANDARD, NEW_TASK | MULTIPLE_TASK | no_user_action());
    assert!(delivered.is_empty());
    let mut state = session.state.lock().unwrap();
    assert!(state.pip.pinned.is_none());
    assert!(state.auto_pip_pending.is_empty());
    assert!(!state.take_local_launch_auto_pip(0));
}

#[test]
fn task_switch_from_another_process_queues_auto_enter_pip_pause() {
    let session = auto_pip_session();
    let caller_thread = GUEST_TAG | (1u64 << 34) | 0x20;
    let delivered = session
        .try_call(
            AtmsInterface::ActivityTaskManager,
            ATM,
            "startActivity",
            &[
                Value::Binder(Some(BinderId(caller_thread))),
                Value::Str(Some(PKG.into())),
                Value::Str(None),
                Value::Parcelable(component_intent(STANDARD, NEW_TASK | MULTIPLE_TASK).to_parcelable()),
                Value::Str(None),
                Value::Binder(Some(BinderId(ROOT))),
                Value::Str(None),
                Value::Int(-1),
                Value::Int(0),
            ],
        )
        .expect("start");
    assert_eq!(delivered, vec!["scheduleTransaction"]);
    let state = session.state.lock().unwrap();
    let pinned = state.pip.pinned.as_ref().expect("old task is pinned");
    assert_eq!(pinned.token, ROOT);
    assert!(state.auto_pip_pending.is_empty(), "host owns this pause");
    let messages: Vec<String> = state
        .protocol_events
        .iter()
        .filter_map(|event| match &event.body {
            raydo_protocol::EventBody::Log { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect();
    assert!(
        messages.iter().any(|message| message.contains(
            "PauseActivity { finished: false, user_leaving: false, auto_entering_pip: true }"
        )),
        "host queues the stock autoEnteringPip pause: {messages:?}"
    );
}

/// `flags_ams` with a second affinity for `SINGLE_TOP_ACT`, which is in front.
fn two_task_ams() -> (AmsState, i32, i32) {
    let mut ams = flags_ams();
    ams.manifests
        .activity_affinities
        .insert((PKG.into(), SINGLE_TOP_ACT.into()), "dev.raydo.other".into());
    guest_start(&mut ams, MAIN, 0);
    let first = ams.tasks[0].id;
    guest_start(&mut ams, SINGLE_TOP_ACT, NEW_TASK);
    let other = ams.tasks[1].id;
    let _ = ams.take_pending_launches();
    (ams, first, other)
}

#[test]
fn new_task_joins_the_task_of_its_affinity() {
    let (mut ams, first, other) = two_task_ams();
    guest_start(&mut ams, STANDARD, NEW_TASK);
    assert_eq!(ams.pending_launches[0].task_id, first);
    assert_eq!(ams.tasks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![other, first]);
    assert_eq!(ams.tasks[1].activities.len(), 2);

    // `singleTask` implies NEW_TASK and has no instance yet.
    let (mut ams, first, _) = two_task_ams();
    guest_start(&mut ams, SINGLE_TASK_ACT, 0);
    assert_eq!(ams.pending_launches[0].task_id, first);
}

#[test]
fn no_start_joins_a_single_instance_task() {
    let mut ams = flags_ams();
    guest_start(&mut ams, SINGLE_INSTANCE_ACT, 0);
    let single = ams.tasks[0].id;
    guest_start(&mut ams, STANDARD, NEW_TASK);
    guest_start(&mut ams, MAIN, 0);
    let tasks: Vec<i32> = ams.pending_launches.iter().map(|l| l.task_id).collect();
    assert_ne!(tasks[1], single);
    assert_eq!(tasks[1], tasks[2]);
}

#[test]
fn a_task_returns_as_it_is_only_for_its_own_intent() {
    let (mut ams, first, _) = two_task_ams();
    let same = atm_start_activity_wire(&mut ams, &component_intent(MAIN, NEW_TASK), 0)
        .expect("start")
        .expect("handled");
    assert_eq!(same.reply, vec![Value::Int(START_TASK_TO_FRONT)]);
    assert!(ams.pending_launches.is_empty() && ams.new_intents.is_empty());
    assert_eq!(ams.tasks.last().unwrap().id, first);

    let mut other_filter = component_intent(MAIN, NEW_TASK);
    other_filter.action = Some("android.intent.action.VIEW".into());
    let added = atm_start_activity_wire(&mut ams, &other_filter, 0)
        .expect("start")
        .expect("handled");
    assert_eq!(added.reply, vec![Value::Int(START_SUCCESS)]);
    assert_eq!(ams.pending_launches[0].task_id, first);
    assert!(ams.new_intents.is_empty());

    other_filter.flags |= SINGLE_TOP;
    let _ = ams.take_pending_launches();
    let delivered = atm_start_activity_wire(&mut ams, &other_filter, 0)
        .expect("start")
        .expect("handled");
    assert_eq!(delivered.reply, vec![Value::Int(START_DELIVERED_TO_TOP)]);
    assert_eq!(ams.new_intents.len(), 1);
}

#[test]
fn single_top_on_top_of_the_new_task_target_gets_the_intent() {
    let (mut ams, _, other) = two_task_ams();
    guest_start(&mut ams, STANDARD, NEW_TASK);
    let _ = ams.take_pending_launches();
    let reply = atm_start_activity_wire(&mut ams, &component_intent(SINGLE_TOP_ACT, NEW_TASK), 0)
        .expect("start")
        .expect("handled");
    assert_eq!(reply.reply, vec![Value::Int(START_TASK_TO_FRONT)]);
    assert!(ams.pending_launches.is_empty());
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.tasks.last().unwrap().id, other);
}

#[test]
fn a_cleared_top_is_destroyed_after_the_target_resumes() {
    let session = Session::new();
    session.resumed(ROOT);
    session.start(ROOT, STANDARD, 0);
    session.client("activityPaused", &[Value::Binder(Some(BinderId(ROOT)))]);
    session.resumed(SECOND);
    let items = session.items(|state| {
        state
            .ams
            .start_activity_with_caller(
                &component_intent(MAIN, CLEAR_TOP | SINGLE_TOP),
                0,
                SECOND,
                -1,
                None,
                Some(0),
            )
            .expect("clear top");
        state.enqueue_pending_resumes();
    });
    let pause = ClientTransactionItem::PauseActivity {
        finished: true,
        user_leaving: false,
        auto_entering_pip: false,
    };
    assert_eq!(items, vec![(SECOND, pause)]);
    {
        let state = session.state.lock().unwrap();
        assert_eq!(state.foreground_chain(0, SECOND), vec![ROOT]);
        assert_eq!(state.foreground_chain(0, ROOT), vec![ROOT]);
    }
    let after = session.items(|state| state.activity_resumed(ROOT, true).expect("resumed"));
    assert_eq!(after, vec![(SECOND, ClientTransactionItem::DestroyActivity { finished: true })]);
}

#[test]
fn a_host_start_pauses_the_top_of_the_same_process_first() {
    let session = Session::new();
    session.resumed(ROOT);
    let items = session.items(|state| state.pause_process_top_for(0, SECOND, true));
    let pause = ClientTransactionItem::PauseActivity {
        finished: false,
        user_leaving: true,
        auto_entering_pip: false,
    };
    assert_eq!(items, vec![(ROOT, pause)]);
    assert!(session.items(|state| state.pause_process_top_for(0, ROOT, true)).is_empty());
    assert!(session.items(|state| state.pause_process_top_for(1, SECOND, true)).is_empty());
}

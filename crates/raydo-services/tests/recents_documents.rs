//! AOSP behaviour of document launch flags, recents retention/trimming,
//! `FLAG_ACTIVITY_TASK_ON_HOME`, `FLAG_ACTIVITY_PREVIOUS_IS_TOP` and the
//! matching manifest attributes.

use raydo_services::ams::{
    AmsState, DeclaredComponent, IntentFacts, LaunchOrigin, PackageRecord, Task, TaskRoot,
    START_DELIVERED_TO_TOP, START_SUCCESS, START_TASK_TO_FRONT,
};
use raydo_services::atms::AtmsState;
use raydo_services::value::{Parcelable, Value};

const NEW_TASK: i32 = 0x1000_0000;
const MULTIPLE_TASK: i32 = 0x0800_0000;
const NEW_DOCUMENT: i32 = 0x0008_0000;
const RETAIN_IN_RECENTS: i32 = 0x0000_2000;
const TASK_ON_HOME: i32 = 0x0000_4000;
const PREVIOUS_IS_TOP: i32 = 0x0100_0000;
const EXCLUDE_FROM_RECENTS: i32 = 0x0080_0000;
const SINGLE_TOP: i32 = 0x2000_0000;
const RESET_TASK_IF_NEEDED: i32 = 0x0020_0000;
const RECENT_WITH_EXCLUDED: i32 = 1;

const PKG: &str = "dev.raydo.documents";
const MAIN: &str = "dev.raydo.documents.MainActivity";
const DOC: &str = "dev.raydo.documents.DocActivity";
const OTHER: &str = "dev.raydo.documents.OtherActivity";
const SINGLE_TASK: &str = "dev.raydo.documents.SingleTaskActivity";
const HOME: &str = "dev.raydo.documents.HomeActivity";

fn flags_ams() -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10_042,
        activities: vec![
            DeclaredComponent {
                package: PKG.into(),
                class: MAIN.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: DOC.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: OTHER.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_TASK.into(),
                exported: true,
                launch_mode: 2,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: HOME.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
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

fn document_intent(class: &str, data: &str, flags: i32) -> IntentFacts {
    IntentFacts {
        component: Some((PKG.into(), class.into())),
        data: Some(data.into()),
        flags,
        ..IntentFacts::default()
    }
}

fn start(intent: &IntentFacts) -> (AmsState, i32) {
    let mut ams = flags_ams();
    let code = ams
        .start_activity_origin_tagged(
            intent,
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0),
        )
        .expect("start");
    (ams, code)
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

fn start_on(
    ams: &mut AmsState,
    intent: &IntentFacts,
    result_to: u64,
    request_code: i32,
) -> i32 {
    let source = if result_to == 0 { front_activity(ams) } else { result_to };
    ams.start_activity_origin_tagged(
        intent,
        0,
        source,
        request_code,
        None,
        LaunchOrigin::Guest,
        Some(0),
    )
    .expect("start")
}

fn recent_info_values(atms: &AtmsState, task_id: i32) -> Vec<Value> {
    match atms.recent_task_info(task_id).expect("task info") {
        Parcelable::Ordered { values, .. } => values,
        other => panic!("unexpected task info {other:?}"),
    }
}

#[test]
fn exclude_from_recents_flag_and_manifest_apply_to_base_intent() {
    // Explicit flag.
    let (mut ams, _) = start(&component_intent(
        DOC,
        NEW_TASK | EXCLUDE_FROM_RECENTS,
    ));
    let task_id = ams.activities[0].task_id;
    assert_ne!(
        ams.tasks[0].base_intent.as_ref().unwrap().flags & EXCLUDE_FROM_RECENTS,
        0
    );
    assert_ne!(
        ams.pending_launches[0].intent.flags & EXCLUDE_FROM_RECENTS,
        0
    );
    let _ = ams.take_pending_launches();
    assert_eq!(
        start_on(&mut ams, &component_intent(OTHER, NEW_TASK | MULTIPLE_TASK), 0, -1),
        START_SUCCESS
    );
    let mut atms = AtmsState::new();
    atms.ams = ams;
    let other_task = atms.ams.tasks[1].id;
    assert_eq!(atms.recent_task_ids(10, 0), vec![other_task]);
    assert_eq!(
        atms.recent_task_ids(10, RECENT_WITH_EXCLUDED),
        vec![other_task, task_id]
    );

    // Manifest `android:excludeFromRecents` adds the flag at launch time.
    let mut ams = flags_ams();
    ams.manifests
        .activity_exclude_from_recents
        .insert((PKG.into(), DOC.into()));
    assert_eq!(
        start_on(&mut ams, &component_intent(DOC, NEW_TASK), 0, -1),
        START_SUCCESS
    );
    assert_ne!(
        ams.tasks[0].base_intent.as_ref().unwrap().flags & EXCLUDE_FROM_RECENTS,
        0
    );
    assert_ne!(
        ams.pending_launches[0].intent.flags & EXCLUDE_FROM_RECENTS,
        0
    );
}

#[test]
fn document_launch_mode_flags_create_reuse_and_ignore_as_configured() {
    // NEW_DOCUMENT with no result target implies NEW_TASK.
    let (ams, code) = start(&component_intent(DOC, NEW_DOCUMENT));
    assert_eq!(code, START_SUCCESS);
    assert_eq!(ams.tasks.len(), 1);
    let flags = ams.tasks[0].base_intent.as_ref().unwrap().flags;
    assert_ne!(flags & NEW_DOCUMENT, 0);
    assert_ne!(flags & NEW_TASK, 0);
    assert_eq!(
        ams.pending_launches[0].intent.flags & NEW_TASK,
        NEW_TASK
    );

    // Manifest intoExisting adds NEW_DOCUMENT and reuses the same root+data task.
    let mut ams = flags_ams();
    ams.manifests
        .activity_document_launch_modes
        .insert((PKG.into(), DOC.into()), 1);
    assert_eq!(
        start_on(&mut ams, &document_intent(DOC, "doc://one", 0), 0, -1),
        START_SUCCESS
    );
    let task_id = ams.tasks[0].id;
    let root = ams.tasks[0].activities[0];
    let first_flags = ams.tasks[0].base_intent.as_ref().unwrap().flags;
    assert_ne!(first_flags & NEW_DOCUMENT, 0);
    assert_ne!(first_flags & NEW_TASK, 0);
    assert_eq!(ams.tasks.len(), 1);
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();
    assert_eq!(
        start_on(&mut ams, &document_intent(DOC, "doc://one", 0), 0, -1),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.tasks[0].id, task_id);
    assert_eq!(ams.tasks[0].activities, vec![root]);
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, root);
    assert!(ams.pending_launches.is_empty());

    // Manifest always adds NEW_DOCUMENT, NEW_TASK and MULTIPLE_TASK: a fresh
    // task every time, even for the same document data.
    let mut ams = flags_ams();
    ams.manifests
        .activity_document_launch_modes
        .insert((PKG.into(), DOC.into()), 2);
    assert_eq!(
        start_on(&mut ams, &document_intent(DOC, "doc://one", 0), 0, -1),
        START_SUCCESS
    );
    assert_eq!(
        start_on(&mut ams, &document_intent(DOC, "doc://one", 0), 0, -1),
        START_SUCCESS
    );
    assert_eq!(ams.tasks.len(), 2);
    for task in &ams.tasks {
        let flags = task.base_intent.as_ref().unwrap().flags;
        assert_ne!(flags & NEW_DOCUMENT, 0);
        assert_ne!(flags & NEW_TASK, 0);
        assert_ne!(flags & MULTIPLE_TASK, 0);
    }

    // Manifest never strips the document flags and the extra MULTIPLE_TASK;
    // with no NEW_TASK left the activity starts in the current task.
    let mut ams = flags_ams();
    ams.manifests
        .activity_document_launch_modes
        .insert((PKG.into(), DOC.into()), 3);
    assert_eq!(
        start_on(&mut ams, &component_intent(OTHER, NEW_TASK), 0, -1),
        START_SUCCESS
    );
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(DOC, NEW_DOCUMENT | MULTIPLE_TASK),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.tasks[0].activities.len(), 2);
    let launched = ams.pending_launches.last().unwrap();
    assert_eq!(
        launched.intent.flags & (NEW_DOCUMENT | MULTIPLE_TASK),
        0
    );
    assert_eq!(ams.tasks[0].base_intent.as_ref().unwrap().flags & NEW_TASK, NEW_TASK);

    // NEW_DOCUMENT conflicts with singleTask: the manifest launch mode wins
    // and strips NEW_DOCUMENT | MULTIPLE_TASK.
    let mut ams = flags_ams();
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(SINGLE_TASK, NEW_TASK | NEW_DOCUMENT | MULTIPLE_TASK),
            0,
            -1
        ),
        START_SUCCESS
    );
    let task_id = ams.tasks[0].id;
    let first = ams.tasks[0].activities[0];
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(SINGLE_TASK, NEW_TASK | NEW_DOCUMENT | MULTIPLE_TASK),
            0,
            -1
        ),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.tasks[0].id, task_id);
    assert_eq!(ams.tasks[0].activities, vec![first]);
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, first);
    assert_eq!(
        ams.new_intents[0].1.flags & (NEW_DOCUMENT | MULTIPLE_TASK),
        0
    );
}

#[test]
fn document_task_reuse_matches_data_and_clears_above_root() {
    let mut ams = flags_ams();
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://one", NEW_DOCUMENT),
            0,
            -1
        ),
        START_SUCCESS
    );
    let task_id = ams.tasks[0].id;
    let doc_root = ams.tasks[0].activities[0];
    let _ = ams.take_pending_launches();
    assert_eq!(
        start_on(&mut ams, &component_intent(OTHER, 0), 0, -1),
        START_SUCCESS
    );
    assert_eq!(ams.tasks[0].activities.len(), 2);
    let other = ams.tasks[0].activities[1];
    let launch = ams.take_launch(other).expect("other launch");
    ams.remember_materialised_launch(&launch, other);
    ams.new_intents.clear();
    ams.pending_new_intents.clear();

    // Same root and data: bring the document task back, finish the activity
    // above its root, and deliver the new intent to the root.
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://one", NEW_DOCUMENT),
            0,
            -1
        ),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.tasks[0].id, task_id);
    assert_eq!(ams.tasks[0].activities, vec![doc_root]);
    assert!(ams.activities.iter().find(|a| a.token == other).unwrap().finished);
    assert_eq!(ams.take_pending_finishes(), vec![other]);
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, doc_root);
    assert!(ams.pending_launches.is_empty());

    // Different data does not match the existing document task.
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://two", NEW_DOCUMENT),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.tasks.len(), 2);
    assert_eq!(
        ams.pending_launches.last().unwrap().intent.data.as_deref(),
        Some("doc://two")
    );

    // MULTIPLE_TASK always creates a fresh task, even for the same data.
    let mut ams = flags_ams();
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://one", NEW_DOCUMENT | MULTIPLE_TASK),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://one", NEW_DOCUMENT | MULTIPLE_TASK),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.tasks.len(), 2);
}

#[test]
fn retain_in_recents_controls_empty_document_entries() {
    // Without RETAIN_IN_RECENTS, a plain document task auto-removes.
    let (mut ams, _) = start(&document_intent(DOC, "doc://one", NEW_DOCUMENT));
    let token = ams.activities[0].token;
    let task_id = ams.activities[0].task_id;
    assert!(ams.tasks[0].auto_remove_from_recents);
    assert!(ams.finish_activity(token));
    assert!(ams.tasks.is_empty());
    assert!(ams.retained_tasks.is_empty());
    let mut atms = AtmsState::new();
    atms.ams = ams;
    assert!(atms.recent_task_ids(10, 0).is_empty());
    assert_eq!(task_id, 1);

    // With RETAIN_IN_RECENTS, the finished document task stays as a recent
    // entry with isRunning=false, no top activity and no activities.
    let (mut ams, _) = start(&document_intent(
        DOC,
        "doc://one",
        NEW_DOCUMENT | RETAIN_IN_RECENTS,
    ));
    let token = ams.activities[0].token;
    let task_id = ams.activities[0].task_id;
    assert!(!ams.tasks[0].auto_remove_from_recents);
    assert!(ams.finish_activity(token));
    assert!(ams.tasks.is_empty());
    assert_eq!(ams.retained_tasks.len(), 1);
    let mut atms = AtmsState::new();
    atms.ams = ams;
    assert_eq!(atms.recent_task_ids(10, 0), vec![task_id]);
    let values = recent_info_values(&atms, task_id);
    assert_eq!(values[0], Value::Int(-1), "finished recent has id -1");
    assert_eq!(values[1], Value::Int(task_id));
    assert_eq!(values[9], Value::Bool(false), "isRunning=false");
    assert_eq!(values[15], Value::Int(0), "numActivities=0");
    assert_eq!(values[12], Value::Parcelable(Parcelable::Null), "topActivity=null");
    match &values[10] {
        Value::Parcelable(Parcelable::Ordered { values: intent, .. }) => {
            assert_ne!(
                intent
                    .iter()
                    .find_map(|v| match v {
                        Value::Int(flags) => Some(*flags),
                        _ => None,
                    })
                    .unwrap_or(0),
                0,
                "base intent keeps its flags"
            );
        }
        other => panic!("base intent missing: {other:?}"),
    }
    assert!(matches!(values[11], Value::Parcelable(Parcelable::Ordered { .. })));
    assert!(atms.remove_task(task_id));
    assert!(atms.recent_task_ids(10, 0).is_empty());

    // A manifest documentLaunchMode != NONE clears autoRemoveRecents unless
    // autoRemoveFromRecents is explicit.
    let mut ams = flags_ams();
    ams.manifests
        .activity_document_launch_modes
        .insert((PKG.into(), DOC.into()), 1);
    assert_eq!(
        start_on(&mut ams, &document_intent(DOC, "doc://x", 0), 0, -1),
        START_SUCCESS
    );
    assert!(!ams.tasks[0].auto_remove_from_recents);
    let token = ams.activities[0].token;
    assert!(ams.finish_activity(token));
    assert_eq!(ams.retained_tasks.len(), 1);

    let mut ams = flags_ams();
    ams.manifests
        .activity_auto_remove_from_recents
        .insert((PKG.into(), DOC.into()));
    assert_eq!(
        start_on(
            &mut ams,
            &document_intent(DOC, "doc://x", NEW_DOCUMENT | RETAIN_IN_RECENTS),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert!(ams.tasks[0].auto_remove_from_recents);
    let token = ams.activities[0].token;
    assert!(ams.finish_activity(token));
    assert!(ams.retained_tasks.is_empty());
}

#[test]
fn max_recents_trims_oldest_matching_document_task() {
    let mut ams = flags_ams();
    ams.manifests
        .activity_max_recents
        .insert((PKG.into(), DOC.into()), 2);
    for data in ["doc://a", "doc://b", "doc://c"] {
        assert_eq!(
            start_on(
                &mut ams,
                &document_intent(
                    DOC,
                    data,
                    NEW_DOCUMENT | MULTIPLE_TASK | RETAIN_IN_RECENTS
                ),
                0,
                -1
            ),
            START_SUCCESS
        );
        // Finish each document with retention so the recents entries persist
        // alongside the active tasks.
        let token = ams.tasks.last().unwrap().activities[0];
        assert!(ams.finish_activity(token));
    }
    assert_eq!(ams.retained_tasks.len(), 2);
    let retained_ids: Vec<i32> = ams.retained_tasks.iter().map(|t| t.id).collect();
    assert_eq!(retained_ids, vec![2, 3]);
    let mut atms = AtmsState::new();
    atms.ams = ams;
    assert_eq!(atms.recent_task_ids(10, 0), vec![3, 2]);
}

#[test]
fn max_recents_hides_active_trimmed_task() {
    let mut ams = flags_ams();
    ams.manifests
        .activity_max_recents
        .insert((PKG.into(), DOC.into()), 2);
    for data in ["doc://a", "doc://b", "doc://c"] {
        assert_eq!(
            start_on(
                &mut ams,
                &document_intent(DOC, data, NEW_DOCUMENT | MULTIPLE_TASK),
                0,
                -1
            ),
            START_SUCCESS
        );
    }
    assert_eq!(ams.tasks.len(), 3, "active tasks stay in the task stack");
    assert!(ams.hidden_recents.contains(&1));
    let mut atms = AtmsState::new();
    atms.ams = ams;
    assert_eq!(atms.recent_task_ids(10, 0), vec![3, 2]);
}

#[test]
fn task_on_home_moves_home_behind_the_task_and_updates_on_reuse() {
    let mut ams = flags_ams();
    let home_intent = IntentFacts {
        component: Some((PKG.into(), HOME.into())),
        action: Some("android.intent.action.MAIN".into()),
        categories: vec!["android.intent.category.HOME".into()],
        flags: NEW_TASK | RESET_TASK_IF_NEEDED,
        ..IntentFacts::default()
    };
    assert_eq!(start_on(&mut ams, &home_intent, 0, -1), START_SUCCESS);
    let home_id = ams.tasks[0].id;
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(MAIN, NEW_TASK | TASK_ON_HOME),
            0,
            -1
        ),
        START_SUCCESS
    );
    let main_id = ams.tasks.last().unwrap().id;
    assert_eq!(start_on(&mut ams, &component_intent(OTHER, NEW_TASK | MULTIPLE_TASK), 0, -1), START_SUCCESS);
    let other_id = ams.tasks.last().unwrap().id;
    assert_eq!(
        ams.tasks.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![home_id, main_id, other_id]
    );

    // Reusing MAIN with TASK_ON_HOME moves home directly behind MAIN.
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(MAIN, NEW_TASK | TASK_ON_HOME),
            0,
            -1
        ),
        START_TASK_TO_FRONT
    );
    assert_eq!(
        ams.tasks.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![other_id, home_id, main_id]
    );
    assert_ne!(
        ams.tasks
            .iter()
            .find(|t| t.id == main_id)
            .unwrap()
            .base_intent
            .as_ref()
            .unwrap()
            .flags
            & TASK_ON_HOME,
        0
    );

    // Reusing MAIN without TASK_ON_HOME clears the flag on the base intent and
    // no longer moves home behind it.
    assert_eq!(start_on(&mut ams, &component_intent(OTHER, NEW_TASK), 0, -1), START_TASK_TO_FRONT);
    assert_eq!(
        ams.tasks.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![home_id, main_id, other_id]
    );
    assert_eq!(
        start_on(&mut ams, &component_intent(MAIN, NEW_TASK), 0, -1),
        START_TASK_TO_FRONT
    );
    assert_eq!(
        ams.tasks.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![home_id, other_id, main_id]
    );
    assert_eq!(
        ams.tasks
            .iter()
            .find(|t| t.id == main_id)
            .unwrap()
            .base_intent
            .as_ref()
            .unwrap()
            .flags
            & TASK_ON_HOME,
        0
    );
}

#[test]
fn previous_is_top_uses_the_previous_activity_for_single_top() {
    // PREVIOUS_IS_TOP: the source B is not the top for the singleTop check,
    // so the previous activity A receives the new intent.
    let mut ams = flags_ams();
    assert_eq!(start_on(&mut ams, &component_intent(MAIN, 0), 0, -1), START_SUCCESS);
    assert_eq!(start_on(&mut ams, &component_intent(OTHER, 0), 0, -1), START_SUCCESS);
    let a = ams.activities[0].token;
    let b = ams.activities[1].token;
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(MAIN, SINGLE_TOP | PREVIOUS_IS_TOP),
            b,
            -1
        ),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.activities.len(), 2, "no new instance");
    assert!(ams.pending_launches.is_empty());
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, a);
    assert_eq!(ams.tasks[0].activities, vec![a, b]);

    // Without PREVIOUS_IS_TOP, B is the top and A starts as a new instance.
    let mut ams = flags_ams();
    assert_eq!(start_on(&mut ams, &component_intent(MAIN, 0), 0, -1), START_SUCCESS);
    assert_eq!(start_on(&mut ams, &component_intent(OTHER, 0), 0, -1), START_SUCCESS);
    let b = ams.activities[1].token;
    let _ = ams.take_pending_launches();
    assert_eq!(
        start_on(&mut ams, &component_intent(MAIN, SINGLE_TOP), b, -1),
        START_SUCCESS
    );
    assert_eq!(ams.activities.len(), 3);
    assert_eq!(ams.pending_launches.len(), 1);

    // Starting the source activity B itself with SINGLE_TOP | PREVIOUS_IS_TOP
    // compares against A (not B), so B starts a new instance too.
    let mut ams = flags_ams();
    assert_eq!(start_on(&mut ams, &component_intent(MAIN, 0), 0, -1), START_SUCCESS);
    assert_eq!(start_on(&mut ams, &component_intent(OTHER, 0), 0, -1), START_SUCCESS);
    let b = ams.activities[1].token;
    let _ = ams.take_pending_launches();
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(OTHER, SINGLE_TOP | PREVIOUS_IS_TOP),
            b,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.activities.len(), 3);
    assert_eq!(ams.pending_launches.len(), 1);
}

#[test]
fn manifest_lookups_clamp_max_recents_and_resolve_aliases() {
    let mut ams = flags_ams();
    ams.manifests
        .activity_aliases
        .insert((PKG.into(), "dev.raydo.documents.Alias".into()), DOC.into());
    ams.manifests
        .activity_max_recents
        .insert((PKG.into(), DOC.into()), 0);
    assert_eq!(ams.manifests.activity_max_recents(PKG, DOC), 1);
    ams.manifests
        .activity_max_recents
        .insert((PKG.into(), DOC.into()), 99);
    assert_eq!(ams.manifests.activity_max_recents(PKG, DOC), 24);
    ams.manifests.activity_max_recents.remove(&(PKG.into(), DOC.into()));
    assert_eq!(ams.manifests.activity_max_recents(PKG, DOC), 8);
    assert_eq!(
        ams.manifests
            .activity_max_recents(PKG, "dev.raydo.documents.Alias"),
        8
    );
    ams.manifests
        .activity_auto_remove_from_recents
        .insert((PKG.into(), DOC.into()));
    assert!(ams
        .manifests
        .activity_auto_remove_from_recents(PKG, "dev.raydo.documents.Alias"));
}

#[test]
fn task_literal_and_default_helpers_remain_compatible() {
    let task = Task {
        id: 7,
        activities: Vec::new(),
        root: Some(TaskRoot {
            package: PKG.into(),
            class: DOC.into(),
            affinity: Some(PKG.into()),
        }),
        base_intent: None,
        auto_remove_from_recents: true,
        max_recents: 2,
    };
    assert_eq!(task.recents_limit(), 2);
    let default_task = Task::default();
    assert_eq!(default_task.recents_limit(), 8);
    assert!(!default_task.auto_remove_from_recents);
}

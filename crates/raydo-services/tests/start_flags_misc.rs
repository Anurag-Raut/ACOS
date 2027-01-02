//! AOSP behaviour of the API 34 system and resolution flags:
//! `BROUGHT_TO_FRONT`, `LAUNCHED_FROM_HISTORY`, `LAUNCH_ADJACENT`,
//! `MATCH_EXTERNAL`, `REQUIRE_NON_BROWSER` and `REQUIRE_DEFAULT`.

use std::sync::{Arc, Mutex};

use raydo_services::ams::{
    AmsState, DataAuthority, DeclaredComponent, Filter, IntentFacts, LaunchOrigin,
    PackageRecord, START_DELIVERED_TO_TOP, START_NOT_FOUND, START_SUCCESS, START_TASK_TO_FRONT,
};
use raydo_services::atms::AtmsState;
use raydo_services::intents::IntentState;

const NEW_TASK: i32 = 0x1000_0000;
const CLEAR_TOP: i32 = 0x0400_0000;
const SINGLE_TOP: i32 = 0x2000_0000;
const MULTIPLE_TASK: i32 = 0x0800_0000;
const NEW_DOCUMENT: i32 = 0x0008_0000;
const RETAIN_IN_RECENTS: i32 = 0x0000_2000;
const BROUGHT_TO_FRONT: i32 = 0x0040_0000;
const LAUNCHED_FROM_HISTORY: i32 = 0x0010_0000;
const LAUNCH_ADJACENT: i32 = 0x0000_1000;
const MATCH_EXTERNAL: i32 = 0x0000_0800;
const REQUIRE_NON_BROWSER: i32 = 0x0000_0400;
const REQUIRE_DEFAULT: i32 = 0x0000_0200;

const PKG: &str = "dev.raydo.miscflags";
const MAIN: &str = "dev.raydo.miscflags.MainActivity";
const OTHER: &str = "dev.raydo.miscflags.OtherActivity";
const STANDARD: &str = "dev.raydo.miscflags.StandardActivity";
const SINGLE_TASK: &str = "dev.raydo.miscflags.SingleTaskActivity";
const DOC: &str = "dev.raydo.miscflags.DocActivity";
const BROWSER: &str = "dev.raydo.miscflags.BrowserActivity";
const NON_BROWSER: &str = "dev.raydo.miscflags.DeepLinkActivity";
const ONE: &str = "dev.raydo.miscflags.OneActivity";
const TWO_A: &str = "dev.raydo.miscflags.TwoAActivity";
const TWO_B: &str = "dev.raydo.miscflags.TwoBActivity";
const PRIOR_HIGH: &str = "dev.raydo.miscflags.PriorHighActivity";
const PRIOR_LOW: &str = "dev.raydo.miscflags.PriorLowActivity";

fn component(package: &str, class: &str, launch_mode: i32, filters: Vec<Filter>) -> DeclaredComponent {
    DeclaredComponent {
        package: package.into(),
        class: class.into(),
        exported: true,
        launch_mode,
        filters,
        permission: None,
    }
}

fn view_filter(schemes: &[&str], host: Option<&str>, priority: i32) -> Filter {
    Filter {
        actions: vec!["android.intent.action.VIEW".into()],
        categories: vec![
            "android.intent.category.DEFAULT".into(),
            "android.intent.category.BROWSABLE".into(),
        ],
        schemes: schemes.iter().map(|s| (*s).into()).collect(),
        authorities: host
            .map(|host| {
                vec![DataAuthority {
                    host: Some(host.into()),
                    port: -1,
                    wild: false,
                }]
            })
            .unwrap_or_default(),
        paths: Vec::new(),
        mime_types: Vec::new(),
        priority,
    }
}

fn action_filter(action: &str, priority: i32) -> Filter {
    Filter {
        actions: vec![action.into()],
        categories: vec!["android.intent.category.DEFAULT".into()],
        schemes: Vec::new(),
        authorities: Vec::new(),
        paths: Vec::new(),
        mime_types: Vec::new(),
        priority,
    }
}

fn base_ams() -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10_042,
        activities: vec![
            component(PKG, MAIN, 0, Vec::new()),
            component(PKG, OTHER, 0, Vec::new()),
            component(PKG, STANDARD, 0, Vec::new()),
            component(PKG, SINGLE_TASK, 2, Vec::new()),
            component(PKG, DOC, 0, Vec::new()),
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

fn start(ams: &mut AmsState, class: &str, flags: i32) -> i32 {
    start_on(ams, &component_intent(class, flags), 0, -1)
}

#[test]
fn brought_to_front_is_set_only_when_another_task_comes_front() {
    let mut ams = base_ams();
    assert_eq!(start(&mut ams, MAIN, NEW_TASK), START_SUCCESS);
    let main_task = ams.tasks[0].id;
    let main_token = ams.activities[0].token;
    assert_eq!(start(&mut ams, OTHER, NEW_TASK | MULTIPLE_TASK), START_SUCCESS);
    let other_task = ams.tasks[1].id;
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();

    // MAIN's task is not front: NEW_TASK|CLEAR_TOP|SINGLE_TOP reuses its root and marks
    // the intent delivered to it with BROUGHT_TO_FRONT.
    assert_eq!(
        start(&mut ams, MAIN, NEW_TASK | CLEAR_TOP | SINGLE_TOP),
        START_TASK_TO_FRONT
    );
    assert_eq!(ams.tasks.last().unwrap().id, main_task);
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, main_token);
    assert_ne!(
        ams.new_intents[0].1.flags & BROUGHT_TO_FRONT,
        0,
        "the reused task was behind {:?}",
        other_task
    );
    assert_ne!(
        ams.pending_new_intents[0].1.flags & BROUGHT_TO_FRONT,
        0
    );

    // Now MAIN's task is already front: no BROUGHT_TO_FRONT is added.
    ams.new_intents.clear();
    ams.pending_new_intents.clear();
    assert_eq!(
        start(&mut ams, MAIN, NEW_TASK | CLEAR_TOP | SINGLE_TOP),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.new_intents[0].0, main_token);
    assert_eq!(ams.new_intents[0].1.flags & BROUGHT_TO_FRONT, 0);

    // The singleTask path adds it too when its task is found in the back.
    let mut ams = base_ams();
    assert_eq!(start(&mut ams, SINGLE_TASK, NEW_TASK), START_SUCCESS);
    let single_token = ams.activities[0].token;
    assert_eq!(start(&mut ams, OTHER, NEW_TASK), START_SUCCESS);
    assert_eq!(start(&mut ams, OTHER, NEW_TASK | MULTIPLE_TASK), START_SUCCESS);
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();
    assert_eq!(start(&mut ams, SINGLE_TASK, 0), START_TASK_TO_FRONT);
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, single_token);
    assert_ne!(ams.new_intents[0].1.flags & BROUGHT_TO_FRONT, 0);

    // A fresh task never gets the flag added, but a caller-set flag is kept
    // on the delivered intent.
    let mut ams = base_ams();
    assert_eq!(
        start(
            &mut ams,
            STANDARD,
            NEW_TASK | MULTIPLE_TASK | BROUGHT_TO_FRONT
        ),
        START_SUCCESS
    );
    assert_ne!(
        ams.pending_launches[0].intent.flags & BROUGHT_TO_FRONT,
        0
    );
}

#[test]
fn launched_from_history_is_set_when_recents_restores_a_task() {
    let mut ams = base_ams();
    assert_eq!(
        start(
            &mut ams,
            DOC,
            NEW_DOCUMENT | RETAIN_IN_RECENTS
        ),
        START_SUCCESS
    );
    let token = ams.activities[0].token;
    let task_id = ams.activities[0].task_id;
    assert!(ams.finish_activity(token));
    assert_eq!(ams.retained_tasks.len(), 1);
    let mut atms = AtmsState::new();
    atms.ams = ams;

    assert!(atms.move_task_to_front(task_id));
    assert!(atms.ams.retained_tasks.is_empty());
    assert!(atms.ams.tasks.iter().any(|task| task.id == task_id));
    let task = atms
        .ams
        .tasks
        .iter()
        .find(|task| task.id == task_id)
        .expect("restored task is active");
    assert_ne!(
        task.base_intent.as_ref().unwrap().flags & LAUNCHED_FROM_HISTORY,
        0,
        "the task base intent records the recents launch"
    );
    let launch = atms.ams.pending_launches.last().expect("restored launch");
    assert_eq!(launch.task_id, task_id);
    assert_eq!(launch.class, DOC);
    assert_ne!(launch.intent.flags & LAUNCHED_FROM_HISTORY, 0);

    // An app-set flag is carried unchanged on a normal start.
    let mut ams = base_ams();
    assert_eq!(
        start(
            &mut ams,
            STANDARD,
            NEW_TASK | MULTIPLE_TASK | LAUNCHED_FROM_HISTORY
        ),
        START_SUCCESS
    );
    assert_ne!(
        ams.pending_launches[0].intent.flags & LAUNCHED_FROM_HISTORY,
        0
    );
}

#[test]
fn launch_adjacent_is_cleared_without_new_task_or_source_activity() {
    let mut ams = base_ams();
    assert_eq!(start(&mut ams, MAIN, NEW_TASK), START_SUCCESS);
    let source = ams.activities[0].token;
    let _ = ams.take_pending_launches();

    // Valid: source activity + NEW_TASK. On a phone without split screen the
    // flag stays on the intent and the start happens normally.
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(STANDARD, NEW_TASK | LAUNCH_ADJACENT),
            source,
            -1
        ),
        START_SUCCESS
    );
    assert_ne!(
        ams.pending_launches.last().unwrap().intent.flags & LAUNCH_ADJACENT,
        0
    );
    assert_eq!(
        ams.pending_launches.last().unwrap().class,
        STANDARD
    );

    // No NEW_TASK: ignored and removed from the delivered flags.
    assert_eq!(
        start_on(
            &mut ams,
            &component_intent(STANDARD, LAUNCH_ADJACENT),
            source,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(
        ams.pending_launches.last().unwrap().intent.flags & LAUNCH_ADJACENT,
        0
    );

    // No source activity (host / non-activity context): ignored even with
    // NEW_TASK.
    assert_eq!(
        ams.start_activity(&component_intent(OTHER, NEW_TASK | LAUNCH_ADJACENT), 0, 0, -1)
            .expect("start"),
        START_SUCCESS
    );
    assert_eq!(
        ams.pending_launches.last().unwrap().intent.flags & LAUNCH_ADJACENT,
        0
    );
}

#[test]
fn match_external_is_accepted_and_carried() {
    let mut ams = base_ams();
    assert_eq!(
        start(
            &mut ams,
            STANDARD,
            NEW_TASK | MULTIPLE_TASK | MATCH_EXTERNAL
        ),
        START_SUCCESS
    );
    assert_ne!(
        ams.pending_launches[0].intent.flags & MATCH_EXTERNAL,
        0
    );
}

fn capture_state(ams: &mut AmsState) -> Arc<Mutex<IntentState>> {
    let intents = Arc::new(Mutex::new(IntentState::new()));
    ams.intents = Some(Arc::clone(&intents));
    intents
}

fn assert_not_captured(intents: &Arc<Mutex<IntentState>>) {
    let state = intents.lock().unwrap();
    assert!(
        state.last().is_none(),
        "the capture stand-in must not answer a refused REQUIRE_* start"
    );
}

#[test]
fn require_default_launches_a_unique_or_priority_winner_and_refuses_ambiguity() {
    let mut ams = base_ams();
    let intents = capture_state(&mut ams);
    ams.manifests.packages[0].activities.extend([
        component(PKG, ONE, 0, vec![action_filter("dev.raydo.action.ONE", 0)]),
        component(PKG, TWO_A, 0, vec![action_filter("dev.raydo.action.TWO", 0)]),
        component(PKG, TWO_B, 0, vec![action_filter("dev.raydo.action.TWO", 0)]),
        component(
            PKG,
            PRIOR_HIGH,
            0,
            vec![action_filter("dev.raydo.action.PRIOR", 100)],
        ),
        component(
            PKG,
            PRIOR_LOW,
            0,
            vec![action_filter("dev.raydo.action.PRIOR", 0)],
        ),
    ]);

    let action_intent = |action: &str, flags: i32| IntentFacts {
        action: Some(action.into()),
        flags,
        ..IntentFacts::default()
    };

    // One matching result: launches even with REQUIRE_DEFAULT.
    assert_eq!(
        start_on(
            &mut ams,
            &action_intent("dev.raydo.action.ONE", REQUIRE_DEFAULT),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, ONE);
    assert_not_captured(&intents);

    // Two equal-priority results: AOSP returns no resolution
    // (ActivityNotFoundException), never the chooser (and never capture).
    let before = ams.pending_launches.len();
    assert_eq!(
        start_on(
            &mut ams,
            &action_intent("dev.raydo.action.TWO", REQUIRE_DEFAULT),
            0,
            -1
        ),
        START_NOT_FOUND
    );
    assert_eq!(ams.pending_launches.len(), before);
    assert_not_captured(&intents);

    // No matching result: AOSP returns null, ActivityNotFoundException.
    assert_eq!(
        start_on(
            &mut ams,
            &action_intent("dev.raydo.action.NONE", REQUIRE_DEFAULT),
            0,
            -1
        ),
        START_NOT_FOUND
    );
    assert_not_captured(&intents);

    // A strictly higher filter priority is AOSP's unique best choice.
    assert_eq!(
        start_on(
            &mut ams,
            &action_intent("dev.raydo.action.PRIOR", REQUIRE_DEFAULT),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, PRIOR_HIGH);

    // An explicit component resolves directly and ignores the requirement.
    assert_eq!(
        start(
            &mut ams,
            TWO_A,
            REQUIRE_DEFAULT
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, TWO_A);
}

#[test]
fn require_non_browser_refuses_browser_only_web_intents() {
    let web_intent = |data: &str, flags: i32| IntentFacts {
        action: Some("android.intent.action.VIEW".into()),
        data: Some(data.into()),
        flags,
        ..IntentFacts::default()
    };

    // A browser filter claims every HTTP(S) URI (VIEW + BROWSABLE + no host).
    let mut ams = base_ams();
    let intents = capture_state(&mut ams);
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.browser".into(),
        uid: 10_044,
        activities: vec![component(
            "dev.raydo.browser",
            BROWSER,
            0,
            vec![view_filter(&["http", "https"], None, 0)],
        )],
        ..PackageRecord::default()
    });

    // Normally the installed browser resolves and launches.
    assert_eq!(
        start_on(&mut ams, &web_intent("https://example.com/a", 0), 0, -1),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, BROWSER);

    // With REQUIRE_NON_BROWSER the same web intent only resolves to a browser:
    // START_NOT_FOUND, no launch and no capture.
    let before = ams.pending_launches.len();
    assert_eq!(
        start_on(
            &mut ams,
            &web_intent("https://example.com/a", REQUIRE_NON_BROWSER),
            0,
            -1
        ),
        START_NOT_FOUND
    );
    assert_eq!(ams.pending_launches.len(), before);
    assert_not_captured(&intents);

    // No matching activity at all is also AOSP's null resolution (never capture).
    let mut no_match = base_ams();
    let no_match_intents = capture_state(&mut no_match);
    assert_eq!(
        start_on(
            &mut no_match,
            &web_intent("https://no-match.invalid/a", REQUIRE_NON_BROWSER),
            0,
            -1
        ),
        START_NOT_FOUND
    );
    assert_not_captured(&no_match_intents);

    // A non-browser https filter with a host does not claim all web data, so it
    // is a valid non-browser target.
    let mut ams = base_ams();
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.deeplink".into(),
        uid: 10_045,
        activities: vec![component(
            "dev.raydo.deeplink",
            NON_BROWSER,
            0,
            vec![view_filter(&["https"], Some("example.com"), 0)],
        )],
        ..PackageRecord::default()
    });
    assert_eq!(
        start_on(
            &mut ams,
            &web_intent("https://example.com/a", REQUIRE_NON_BROWSER),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, NON_BROWSER);

    // With a browser and a host-specific deep link both installed, the more
    // specific non-browser match wins instead of falling through to capture.
    let mut ams = base_ams();
    let intents = capture_state(&mut ams);
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.browser".into(),
        uid: 10_044,
        activities: vec![component(
            "dev.raydo.browser",
            BROWSER,
            0,
            vec![view_filter(&["http", "https"], None, 0)],
        )],
        ..PackageRecord::default()
    });
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.deeplink".into(),
        uid: 10_045,
        activities: vec![component(
            "dev.raydo.deeplink",
            NON_BROWSER,
            0,
            vec![view_filter(&["https"], Some("example.com"), 0)],
        )],
        ..PackageRecord::default()
    });
    assert_eq!(
        start_on(
            &mut ams,
            &web_intent("https://example.com/a", REQUIRE_NON_BROWSER),
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, NON_BROWSER);
    assert_not_captured(&intents);

    // Explicit component resolution does not set handleAllWebDataURI in AOSP,
    // so REQUIRE_NON_BROWSER does not block an explicit browser start.
    let mut ams = base_ams();
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.browser".into(),
        uid: 10_044,
        activities: vec![component(
            "dev.raydo.browser",
            BROWSER,
            0,
            vec![view_filter(&["http", "https"], None, 0)],
        )],
        ..PackageRecord::default()
    });
    assert_eq!(
        start_on(
            &mut ams,
            &IntentFacts {
                component: Some(("dev.raydo.browser".into(), BROWSER.into())),
                data: Some("https://example.com/a".into()),
                flags: REQUIRE_NON_BROWSER,
                ..IntentFacts::default()
            },
            0,
            -1
        ),
        START_SUCCESS
    );
    assert_eq!(ams.pending_launches.last().unwrap().class, BROWSER);
}

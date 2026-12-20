//! Unit and wire tests for activity launch flags (`CLEAR_TASK`, `CLEAR_TOP`,
//! `SINGLE_TOP`, `NEW_TASK`) on both guest `startActivity` and host `open_url`.

use acos_aidl::lookup_by_name;
use acos_services::ams::{
    dispatch_with_caller, AmsState, DataAuthority, DataPattern, DeclaredComponent, Filter,
    IntentFacts, LaunchOrigin, OpenUrlDelivery, PackageRecord, START_SUCCESS,
};
use acos_services::error::codes;
use acos_services::value::Value;

const NEW_TASK: i32 = 0x1000_0000;
const SINGLE_TOP: i32 = 0x2000_0000;
const CLEAR_TOP: i32 = 0x0400_0000;
const CLEAR_TASK: i32 = 0x0000_8000;
const NO_ANIMATION: i32 = 0x0001_0000;

const PKG: &str = "dev.acos.flags";
const MAIN: &str = "dev.acos.flags.MainActivity";
const STANDARD: &str = "dev.acos.flags.StandardActivity";
const SINGLE_TOP_ACT: &str = "dev.acos.flags.SingleTopActivity";
const SINGLE_TASK_ACT: &str = "dev.acos.flags.SingleTaskActivity";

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

fn atm_start_activity_wire(
    ams: &mut AmsState,
    intent: &IntentFacts,
    start_flags: i32,
) -> acos_services::error::Result<Option<acos_services::host::CallResult>> {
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
        Value::Binder(None),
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
    assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)]);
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
    assert_eq!(
        ams.start_activity_origin_tagged(
            &other_intent,
            0,
            0,
            -1,
            None,
            LaunchOrigin::Guest,
            Some(0)
        )
        .unwrap(),
        START_SUCCESS
    );
    assert_eq!(ams.activities.len(), 2);
    assert!(ams.activities.iter().all(|a| !a.finished));
    assert_eq!(ams.tasks.len(), 1);
    assert_eq!(ams.pending_launches.len(), 1);
    assert_eq!(ams.pending_launches[0].class, MAIN);
}

#[test]
fn guest_new_task_plus_clear_task_refused_before_mutation() {
    let mut fresh = flags_ams();
    let combined = component_intent(MAIN, NEW_TASK | CLEAR_TASK);
    let err = atm_start_activity_wire(&mut fresh, &combined, 0).expect_err("combined clearing");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert!(err.to_string().contains("0x10008000"), "{err}");
    assert!(fresh.tasks.is_empty());
    assert!(fresh.activities.is_empty());
    assert!(fresh.pending_launches.is_empty());

    // Split across `startFlags` and `intent.flags` on a populated stack.
    let mut populated = flags_ams();
    let main = component_intent(MAIN, 0);
    populated
        .start_activity_origin_tagged(&main, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
        .unwrap();
    let _ = populated.take_pending_launches();

    let split_intent = component_intent(STANDARD, CLEAR_TASK);
    let err = atm_start_activity_wire(&mut populated, &split_intent, NEW_TASK)
        .expect_err("split NEW_TASK | CLEAR_TASK");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert!(err.to_string().contains("0x10008000"), "{err}");
    assert_eq!(populated.tasks.len(), 1);
    assert_eq!(populated.activities.len(), 1);
    assert!(!populated.activities[0].finished);
    assert!(populated.pending_launches.is_empty());
}

#[test]
fn guest_clear_top_miss_creates_and_unmodelled_hit_refuses_before_mutation() {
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

    // 4. Live hit on standard target (at top) is unmodelled -> refuse before mutation.
    let _ = diff.take_pending_launches();
    let err = atm_start_activity_wire(&mut diff, &ct_std, 0)
        .expect_err("CLEAR_TOP live standard hit must be refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(diff.activities.len(), 3);
    assert!(!diff.activities[2].finished);
    assert!(diff.pending_launches.is_empty());
    assert!(diff.new_intents.is_empty());

    // 5. Live hit on buried standard target is also refused before mutation.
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
    let err = diff
        .start_activity_origin_tagged(&ct_std, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
        .expect_err("buried CLEAR_TOP hit must be refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(diff.activities.len(), 4);
    assert!(diff.activities.iter().skip(2).all(|a| !a.finished));
    assert!(diff.pending_launches.is_empty());
    assert!(diff.new_intents.is_empty());

    // 6. CLEAR_TOP | SINGLE_TOP: top hit reuses via onNewIntent; buried hit refuses.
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
        START_SUCCESS
    );
    assert_eq!(single_top.activities.len(), 1);
    assert_eq!(single_top.new_intents.len(), 1);
    assert_eq!(single_top.new_intents[0].0, top_tok);
    assert!(single_top.pending_launches.is_empty());

    // Bury SINGLE_TOP_ACT beneath MAIN -> unmodelled hit must refuse before mutation.
    single_top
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
    let _ = single_top.take_pending_launches();
    let err = single_top
        .start_activity_origin_tagged(&ct_st, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
        .expect_err("buried CLEAR_TOP | SINGLE_TOP hit must be refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(single_top.activities.len(), 2);
    assert!(single_top.activities.iter().all(|a| !a.finished));
    assert!(single_top.pending_launches.is_empty());
    assert_eq!(single_top.new_intents.len(), 1);

    // Finished activity on top above a live target is also an unmodelled hit
    // because `ReuseTop` inspects `task.activities.last()`.
    single_top.activities[1].finished = true;
    let err = single_top
        .start_activity_origin_tagged(&ct_st, 0, 0, -1, None, LaunchOrigin::Guest, Some(0))
        .expect_err("CLEAR_TOP hit beneath finished top must be refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(single_top.activities.len(), 2);
    assert!(single_top.pending_launches.is_empty());

    // 7. Existing NEW_TASK | CLEAR_TOP root reuse path is preserved.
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
                &component_intent(MAIN, NEW_TASK | CLEAR_TOP),
                0,
                0,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(0),
            )
            .unwrap(),
        START_SUCCESS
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
        START_SUCCESS
    );
    assert!(stask.activities[1].finished);
    assert_eq!(stask.new_intents.len(), 1);
    assert_eq!(stask.new_intents[0].0, stask_tok);
}

#[test]
fn guest_unknown_flag_bit_refused_before_mutation() {
    for flag in [NO_ANIMATION, i32::MIN] {
        let mut ams = flags_ams();
        let err = atm_start_activity_wire(&mut ams, &component_intent(MAIN, flag), 0)
            .expect_err("unknown bit must fail");
        assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API, "{flag:#x}");
        assert!(err.to_string().contains(&format!("{flag:#x}")), "{err}");
        assert!(ams.tasks.is_empty());
        assert!(ams.activities.is_empty());
        assert!(ams.pending_launches.is_empty());
    }
}

#[test]
fn host_open_url_launch_flags_cases() {
    // 1. 0x20008000 (SINGLE_TOP | CLEAR_TASK) launches then reuses top without clearing.
    let mut ams = flags_ams();
    let first = ams
        .open_url("flags://app/standard", None, None, SINGLE_TOP | CLEAR_TASK)
        .expect("fresh 0x20008000 launch");
    assert_eq!(first.delivery, OpenUrlDelivery::Launch);
    let _ = ams.take_pending_launches();
    let second = ams
        .open_url("flags://app/standard", None, None, SINGLE_TOP | CLEAR_TASK)
        .expect("0x20008000 reuse");
    assert_eq!(second.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(second.token, first.token);
    assert_eq!(ams.activities.len(), 1);
    assert!(!ams.activities[0].finished);
    assert!(ams.pending_launches.is_empty());

    // 2. NEW_TASK | CLEAR_TASK refused before mutation on populated state.
    let err = ams
        .open_url("flags://app/main", None, None, NEW_TASK | CLEAR_TASK)
        .expect_err("combined clearing refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert!(err.to_string().contains("0x10008000"), "{err}");
    assert_eq!(ams.activities.len(), 1);
    assert!(!ams.activities[0].finished);
    assert!(ams.pending_launches.is_empty());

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

    // 5. CLEAR_TOP live hit (buried standard activity) refuses before mutation.
    let err = ct
        .open_url("flags://app/standard", None, None, CLEAR_TOP)
        .expect_err("CLEAR_TOP buried hit refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(ct.activities.len(), 2);
    assert!(ct.activities.iter().all(|a| !a.finished));
    assert!(ct.pending_launches.is_empty());
    assert!(ct.new_intents.is_empty());

    // 6. CLEAR_TOP | SINGLE_TOP: top hit reuses; buried hit refuses before mutation.
    let reused = ct
        .open_url("flags://app/main", None, None, CLEAR_TOP | SINGLE_TOP)
        .expect("CLEAR_TOP | SINGLE_TOP top hit reuses");
    assert_eq!(reused.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(reused.token, other_miss.token);
    let err = ct
        .open_url("flags://app/standard", None, None, CLEAR_TOP | SINGLE_TOP)
        .expect_err("CLEAR_TOP | SINGLE_TOP buried hit refused");
    assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API);
    assert_eq!(ct.activities.len(), 2);
    assert!(ct.activities.iter().all(|a| !a.finished));
    assert!(ct.pending_launches.is_empty());

    // 7. Unknown bit refused before mutation.
    for flag in [NO_ANIMATION, i32::MIN] {
        let err = ct
            .open_url("flags://app/main", None, None, flag)
            .expect_err("unknown bit refused");
        assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API, "{flag:#x}");
        assert!(err.to_string().contains(&format!("{flag:#x}")), "{err}");
        assert_eq!(ct.activities.len(), 2);
        assert!(ct.pending_launches.is_empty());
    }
}

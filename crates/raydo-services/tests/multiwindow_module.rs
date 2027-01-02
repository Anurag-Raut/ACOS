//! Unit and integration tests for the `multiwindow` module and the
//! `ServiceHost` guest-command outbox (ADR-0029, 2026-11-18 amendment).

use std::sync::{Arc, Mutex};

use raydo_services::modules::multiwindow::{MultiwindowModule, MODULE_ID};
use raydo_services::wms::WmsState;
use raydo_services::{
    GuestCommand, ModuleConfig, ModuleRegistry, Profile, ServiceError, ServiceHost,
};
use raydo_wm::{
    RectI, DEFAULT_TASK_ID, WINDOWING_MODE_FREEFORM, WINDOWING_MODE_FULLSCREEN,
    WINDOWING_MODE_MULTI_WINDOW, WINDOWING_MODE_PINNED,
};
use serde_json::json;

fn host_with_live_wms() -> (ServiceHost, Arc<Mutex<WmsState>>, ModuleRegistry) {
    let mut host = ServiceHost::new();
    let wms = Arc::new(Mutex::new(WmsState::new()));
    host.set_wms(Arc::clone(&wms));
    let registry = ModuleRegistry::standard();
    (host, wms, registry)
}

#[test]
fn pip_system_feature_and_atms_support_follow_the_module() {
    let feature = "android.software.picture_in_picture";
    let mut host = ServiceHost::new();
    let mut registry = raydo_services::module::install_standard(&mut host);
    assert!(!host
        .pms_state()
        .expect("core installs the package manager")
        .lock()
        .unwrap()
        .has_system_feature(feature));
    assert!(!host.atms().expect("core installs ATMS").lock().unwrap().supports_picture_in_picture);

    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach real multiwindow");
    assert!(host
        .pms_state()
        .unwrap()
        .lock()
        .unwrap()
        .has_system_feature(feature));
    assert!(host.atms().unwrap().lock().unwrap().supports_picture_in_picture);

    registry
        .detach(&mut host, MODULE_ID)
        .expect("detach multiwindow");
    assert!(!host
        .pms_state()
        .unwrap()
        .lock()
        .unwrap()
        .has_system_feature(feature));
    assert!(!host.atms().unwrap().lock().unwrap().supports_picture_in_picture);
}

#[test]
fn off_profile_refuses_controls_and_unsupported_profiles_are_rejected() {
    let (mut host, _wms, mut registry) = host_with_live_wms();

    // Default (detached / off): control fails closed with ModuleRejected naming attach call.
    let err = registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({}))
        .expect_err("off multiwindow must refuse enter_split");
    match err {
        ServiceError::ModuleRejected { module, detail } => {
            assert_eq!(module, MODULE_ID);
            assert!(detail.contains("module is off"), "{detail}");
            assert!(detail.contains("multiwindow"), "{detail}");
        }
        other => panic!("expected ModuleRejected for off module, got {other:?}"),
    }

    // Stub and scripted profiles are deliberately absent (no fake split).
    for profile in [Profile::Stub, Profile::Scripted] {
        let err = registry
            .attach(&mut host, MODULE_ID, profile, &ModuleConfig::default())
            .expect_err("multiwindow must reject stub/scripted profiles");
        assert!(matches!(err, ServiceError::ModuleRejected { .. }), "{err:?}");
    }
}

#[test]
fn real_profile_without_live_wms_refuses_mutations_with_unsupported_api() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("real attach on bare host succeeds");

    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status succeeds without live WMS");
    assert_eq!(status["live_wms"], false);
    assert_eq!(status["active"], false);

    for op in ["enter_split", "exit"] {
        let err = registry
            .control(&mut host, MODULE_ID, op, &json!({}))
            .expect_err("mutation without live WMS must fail closed");
        match err {
            ServiceError::UnsupportedAndroidApi { method, .. } => {
                assert!(
                    method.contains("ART engine"),
                    "error must name ART engine, got: {method}"
                );
            }
            other => panic!("expected UnsupportedAndroidApi, got {other:?}"),
        }
    }
    assert!(host.drain_guest_commands().is_empty());
}

#[test]
fn enter_split_resize_exit_mutate_wms_and_queue_guest_commands() {
    let (mut host, wms, mut registry) = host_with_live_wms();
    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach real");

    // 1. enter_split top 0.5
    let enter = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"position": "top", "ratio": 0.5}),
        )
        .expect("enter_split");
    assert_eq!(enter["task_id"], DEFAULT_TASK_ID);
    assert_eq!(enter["position"], "top");
    assert_eq!(enter["windowing_mode"], WINDOWING_MODE_MULTI_WINDOW);
    assert_eq!(enter["in_multi_window_mode"], true);
    assert_eq!(enter["bounds"], json!([0, 0, 1080, 1200]));
    assert_eq!(enter["app_bounds"], json!([0, 128, 1080, 1200]));
    assert_eq!(enter["width_dp"], 411);
    assert_eq!(enter["height_dp"], 408);

    // WMS holds the task bounds.
    let task_record = wms
        .lock()
        .unwrap()
        .task_bounds(DEFAULT_TASK_ID)
        .expect("WMS task bounds set");
    assert_eq!(task_record.windowing_mode, WINDOWING_MODE_MULTI_WINDOW);
    assert_eq!(task_record.bounds, RectI::new(0, 0, 1080, 1200));
    assert_eq!(task_record.app_bounds, RectI::new(0, 128, 1080, 1200));

    // Outbox has the typed GuestCommand::Window, drained exactly once.
    let cmds = host.drain_guest_commands();
    assert_eq!(
        cmds,
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 1200),
            app_bounds: RectI::new(0, 128, 1080, 1200),
            windowing_mode: WINDOWING_MODE_MULTI_WINDOW,
            activity: None,
        }]
    );
    assert!(host.drain_guest_commands().is_empty());

    // 2. resize 0.35
    let resized = registry
        .control(&mut host, MODULE_ID, "resize", &json!({"ratio": 0.35}))
        .expect("resize");
    assert_eq!(resized["bounds"], json!([0, 0, 1080, 840]));
    assert_eq!(resized["app_bounds"], json!([0, 128, 1080, 840]));
    assert_eq!(resized["width_dp"], 411);
    assert_eq!(resized["height_dp"], 271);

    let cmds = host.drain_guest_commands();
    assert_eq!(
        cmds,
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 840),
            app_bounds: RectI::new(0, 128, 1080, 840),
            windowing_mode: WINDOWING_MODE_MULTI_WINDOW,
            activity: None,
        }]
    );

    // 3. exit restores fullscreen (matching reference_merged_configuration under InsetsMode::Report)
    let exited = registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    assert_eq!(exited["windowing_mode"], WINDOWING_MODE_FULLSCREEN);
    assert_eq!(exited["in_multi_window_mode"], false);
    assert_eq!(exited["bounds"], json!([0, 0, 1080, 2400]));
    assert_eq!(exited["app_bounds"], json!([0, 0, 1080, 2400]));
    assert_eq!(exited["width_dp"], 411);
    assert_eq!(exited["height_dp"], 914);
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());

    let cmds = host.drain_guest_commands();
    assert_eq!(
        cmds,
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 2400),
            app_bounds: RectI::new(0, 0, 1080, 2400),
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: None,
        }]
    );
}

#[test]
fn validation_and_detach_cleanup() {
    let (mut host, wms, mut registry) = host_with_live_wms();
    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach real");

    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"bottom": "dev.raydo.second/.Main"}),
        )
        .expect_err("two-activity split without `top` must be refused");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // Resize before enter_split fails with IllegalState.
    let err = registry
        .control(&mut host, MODULE_ID, "resize", &json!({"ratio": 0.4}))
        .expect_err("resize before enter_split must fail");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");

    // Invalid ratios and positions fail with BadRequest.
    for bad in [
        json!({"ratio": 0.1}),
        json!({"ratio": 0.9}),
        json!({"position": "center"}),
    ] {
        let err = registry
            .control(&mut host, MODULE_ID, "enter_split", &bad)
            .expect_err("invalid args must fail");
        assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
    }

    // Detach while active clears WMS task bounds and queues fullscreen restore.
    registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({"position": "left", "ratio": 0.5}))
        .expect("enter_split left");
    let _ = host.drain_guest_commands();
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_some());

    registry.detach(&mut host, MODULE_ID).expect("detach");
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());
    let restore = host.drain_guest_commands();
    assert_eq!(restore.len(), 1);
    match &restore[0] {
        GuestCommand::Window { windowing_mode, .. } => {
            assert_eq!(*windowing_mode, WINDOWING_MODE_FULLSCREEN);
        }
        other => panic!("expected a fullscreen Window restore, got {other:?}"),
    }

    // Manifest sanity: real-only, hot, in-process.
    let m = MultiwindowModule::manifest_ref();
    assert_eq!(m.id, MODULE_ID);
    assert_eq!(m.profiles, &[Profile::Real]);
}

const PKG: &str = "dev.acos.fixtures.twoactivity";
const MAIN: &str = "dev.acos.fixtures.twoactivity.MainActivity";
const DETAIL: &str = "dev.acos.fixtures.twoactivity.DetailActivity";
const PINNED: &str = "dev.acos.fixtures.twoactivity.PinnedActivity";
const MAIN_TOKEN: u64 = 0x1_0000_0042;

fn host_with_two_activity_app() -> (ServiceHost, Arc<Mutex<WmsState>>, ModuleRegistry) {
    let (mut host, wms, mut registry) = host_with_live_wms();
    let mut atms = raydo_services::atms::AtmsState::new();
    atms.process_started(0, PKG, 10_000, 1);
    atms.set_primary_package(PKG);
    atms.set_primary_activity(PKG, MAIN);
    atms.ensure_activity(MAIN_TOKEN, MAIN).lifecycle =
        raydo_services::atms::ActivityLifecycle::Resumed;
    atms.tops.insert(0, MAIN_TOKEN);
    let activity = |class: &str| raydo_services::ams::DeclaredComponent {
        package: PKG.to_string(),
        class: class.to_string(),
        exported: true,
        launch_mode: 0,
        filters: Vec::new(),
        permission: None,
    };
    atms.ams.manifests.packages.push(raydo_services::ams::PackageRecord {
        package: PKG.to_string(),
        uid: 10_000,
        activities: vec![activity(MAIN), activity(DETAIL), activity(PINNED)],
        ..Default::default()
    });
    atms.ams
        .manifests
        .non_resizeable_activities
        .insert((PKG.to_string(), PINNED.to_string()));
    atms.ams
        .manifests
        .picture_in_picture_activities
        .insert((PKG.to_string(), MAIN.to_string()));
    atms.wms = Some(Arc::clone(&wms));
    host.set_atms(Arc::new(Mutex::new(atms)));
    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach real");
    (host, wms, registry)
}

#[test]
fn two_activity_split_places_both_tasks_launches_bottom_and_resizes_both() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let secondary = DEFAULT_TASK_ID + 1;

    let enter = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": format!("{PKG}/.MainActivity"), "bottom": format!("{PKG}/.DetailActivity"), "ratio": 0.5}),
        )
        .expect("two-activity enter_split");
    assert_eq!(enter["mode"], "two_activity");
    assert_eq!(enter["focused"], "top");
    assert_eq!(enter["top"]["activity"], MAIN);
    assert_eq!(enter["top"]["bounds"], json!([0, 0, 1080, 1200]));
    assert_eq!(enter["top"]["app_bounds"], json!([0, 128, 1080, 1200]));
    assert_eq!(enter["top"]["top_resumed"], true);
    assert_eq!(enter["bottom"]["activity"], DETAIL);
    assert_eq!(enter["bottom"]["task_id"], secondary);
    assert_eq!(enter["bottom"]["bounds"], json!([0, 1200, 1080, 2400]));
    assert_eq!(enter["top"]["resumed"], true);
    assert_eq!(enter["bottom"]["resumed"], false);
    assert_eq!(enter["bottom"]["top_resumed"], false);

    {
        let guard = wms.lock().unwrap();
        assert_eq!(guard.task_bounds(DEFAULT_TASK_ID).unwrap().bounds, RectI::new(0, 0, 1080, 1200));
        assert_eq!(guard.task_bounds(secondary).unwrap().bounds, RectI::new(0, 1200, 1080, 2400));
        assert_eq!(guard.task_activity(secondary).as_deref(), Some(DETAIL));
        assert_eq!(guard.focused_task(), Some(DEFAULT_TASK_ID));
    }

    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 3);
    assert_eq!(
        cmds[0].control_line(),
        format!("WINDOW 6 0 0 1080 1200 0 128 1080 1200 {MAIN}")
    );
    assert!(matches!(&cmds[1], GuestCommand::LaunchAdjacent { activity, task, .. } if activity == DETAIL && *task == secondary));
    assert!(cmds[1].control_line().starts_with(&format!("SPLITLAUNCH {DETAIL} 6 0 1200 1080 2400 ")));
    assert_eq!(cmds[2].control_line(), format!("TOPRESUMED {MAIN} 1"));

    let resized = registry
        .control(&mut host, MODULE_ID, "resize", &json!({"ratio": 0.3}))
        .expect("resize both panes");
    assert_eq!(resized["top"]["bounds"], json!([0, 0, 1080, 720]));
    assert_eq!(resized["bottom"]["bounds"], json!([0, 720, 1080, 2400]));
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 2);
    assert!(cmds[0].control_line().starts_with("WINDOW 6 0 0 1080 720 "));
    assert!(cmds[1].control_line().starts_with("WINDOW 6 0 720 1080 2400 "));
    assert!(cmds[1].control_line().ends_with(DETAIL));

    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "two_activity");
    assert_eq!(status["split"]["bottom"]["bounds"], json!([0, 720, 1080, 2400]));
    assert_eq!(status["split"]["bottom"]["resumed"], false);
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        guard.attach_application(0x1000, 7, PKG);
        guard.finish_attach_application(7).expect("finish attach");
        guard.activity_resumed((1 << 32) | 0x77, true).expect("adopt the adjacent token");
        let adopted = guard
            .activities
            .iter()
            .find(|record| record.token == (1 << 32) | 0x77)
            .expect("adopted record");
        assert_eq!(adopted.activity, DETAIL);
        assert!(guard.expected_guest_activities.is_empty());
    }
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status after bottom resumed");
    assert_eq!(status["split"]["top"]["resumed"], true);
    assert_eq!(status["split"]["bottom"]["resumed"], true);

    wms.lock().unwrap().focus_task(secondary);
    let exited = registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    assert_eq!(exited["activity"], MAIN);
    assert_eq!(exited["finished"], DETAIL);
    assert_eq!(exited["windowing_mode"], WINDOWING_MODE_FULLSCREEN);
    assert_eq!(exited["bounds"], json!([0, 0, 1080, 2400]));
    let cmds = host.drain_guest_commands();
    assert_eq!(
        cmds.iter().map(GuestCommand::control_line).collect::<Vec<_>>(),
        vec![
            format!("WINDOW 1 0 0 1080 2400 0 0 1080 2400 {MAIN}"),
            format!("SPLITFINISH {DETAIL}"),
            format!("TOPRESUMED {MAIN} 1"),
        ]
    );
    let guard = wms.lock().unwrap();
    assert!(guard.tasks().is_empty());
    assert_eq!(guard.focused_task(), None);
}

#[test]
fn non_resizable_activity_is_refused_and_nothing_moves() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".PinnedActivity"}),
        )
        .expect_err("non-resizable bottom must be refused");
    assert_eq!(err.code(), "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE");
    assert!(err.to_string().contains(PINNED), "{err}");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());

    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".Missing"}),
        )
        .expect_err("undeclared bottom must be refused");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": "other.pkg/.Main"}),
        )
        .expect_err("cross-package split must be refused");
    assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }), "{err:?}");
    assert!(host.drain_guest_commands().is_empty());
}

#[test]
fn paired_split_refuses_a_top_that_is_not_live_before_mutating() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".DetailActivity", "bottom": ".MainActivity"}),
        )
        .expect_err("a top that is not running must be refused");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    assert!(err.to_string().contains(DETAIL), "{err}");
    assert!(host.drain_guest_commands().is_empty());
    let guard = wms.lock().unwrap();
    assert!(guard.tasks().is_empty());
    assert_eq!(guard.task_activity(DEFAULT_TASK_ID), None);
    assert_eq!(guard.focused_task(), None);
}

#[test]
fn paired_split_refuses_a_stopped_top_before_mutating() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    {
        let atms = host.atms().expect("atms");
        atms.lock().unwrap().ensure_activity(MAIN_TOKEN, MAIN).lifecycle =
            raydo_services::atms::ActivityLifecycle::Stopped;
    }
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".DetailActivity"}),
        )
        .expect_err("a stopped top must be refused");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    assert!(err.to_string().contains("not resumed"), "{err}");
    assert!(host.drain_guest_commands().is_empty());
    let guard = wms.lock().unwrap();
    assert!(guard.tasks().is_empty());
    assert_eq!(guard.task_activity(DEFAULT_TASK_ID), None);
    assert_eq!(guard.focused_task(), None);
}

#[test]
fn single_task_split_accepts_a_launcher_alias_of_the_current_activity() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    {
        let atms = host.atms().expect("atms");
        atms.lock().unwrap().ams.manifests.activity_aliases.insert(
            (PKG.to_string(), format!("{PKG}.EntryAlias")),
            MAIN.to_string(),
        );
    }
    let entered = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".EntryAlias", "position": "top"}),
        )
        .expect("an alias that targets the current activity must pass");
    assert_eq!(entered["task_id"], DEFAULT_TASK_ID);
    assert!(!wms.lock().unwrap().tasks().is_empty());
    assert!(!host.drain_guest_commands().is_empty());
    registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    host.drain_guest_commands();
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".DetailActivity", "position": "top"}),
        )
        .expect_err("a genuinely different activity must still be refused");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
}

#[test]
fn single_task_split_validates_the_activity_that_receives_the_window() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".PinnedActivity", "position": "top"}),
        )
        .expect_err("a top other than the current activity must be refused");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());

    let pinned_token = MAIN_TOKEN + 1;
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        guard.ensure_activity(pinned_token, PINNED).lifecycle =
            raydo_services::atms::ActivityLifecycle::Resumed;
        guard.tops.insert(0, pinned_token);
    }
    let err = registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({"position": "top"}))
        .expect_err("the current non-resizable activity must be refused");
    assert_eq!(err.code(), "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE");
    assert!(err.to_string().contains(PINNED), "{err}");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());
}

fn add_alias(host: &ServiceHost, alias: &str, target: &str) {
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    guard
        .ams
        .manifests
        .activity_aliases
        .insert((PKG.to_string(), alias.to_string()), target.to_string());
    guard.ams.manifests.packages[0]
        .activities
        .push(raydo_services::ams::DeclaredComponent {
            package: PKG.to_string(),
            class: alias.to_string(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        });
}

#[test]
fn paired_split_resolves_a_bottom_activity_alias_to_its_target() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    add_alias(&host, &format!("{PKG}.DetailAlias"), DETAIL);
    add_alias(&host, &format!("{PKG}.PinnedAlias"), PINNED);
    add_alias(&host, &format!("{PKG}.MainAlias"), MAIN);

    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".PinnedAlias"}),
        )
        .expect_err("an alias of a non-resizable activity must be refused");
    assert_eq!(err.code(), "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE");
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".MainAlias"}),
        )
        .expect_err("an alias of the top activity is the same pane");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());

    let enter = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".DetailAlias"}),
        )
        .expect("an alias of a resizable activity enters the split");
    assert_eq!(enter["bottom"]["activity"], DETAIL);
    assert_eq!(
        wms.lock().unwrap().task_activity(DEFAULT_TASK_ID + 1).as_deref(),
        Some(DETAIL)
    );
    let cmds = host.drain_guest_commands();
    assert!(cmds[1].control_line().starts_with(&format!("SPLITLAUNCH {DETAIL} ")));
    let atms = host.atms().expect("atms");
    assert_eq!(
        atms.lock().unwrap().expected_guest_activities.front(),
        Some(&(DETAIL.to_string(), DEFAULT_TASK_ID + 1))
    );
}

#[test]
fn paired_split_records_each_activity_task_for_get_task_for_activity() {
    let (mut host, _wms, mut registry) = host_with_two_activity_app();
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".DetailActivity"}),
        )
        .expect("enter_split");
    let bottom_token = (1u64 << 32) | 0x77;
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    guard.attach_application(0x1000, 7, PKG);
    guard.finish_attach_application(7).expect("finish attach");
    guard.activity_resumed(bottom_token, true).expect("adopt the adjacent token");
    assert_eq!(guard.task_for_token(MAIN_TOKEN), DEFAULT_TASK_ID);
    assert_eq!(guard.task_for_token(bottom_token), DEFAULT_TASK_ID + 1);
    assert_eq!(guard.task_for_token(0xdead_beef), -1);
}

#[test]
fn failed_paired_entry_rolls_back_to_a_clean_retryable_state() {
    use raydo_services::modules::multiwindow::{
        COMMIT_ROLLBACK_ENTER_SPLIT_OP, ROLLBACK_ENTER_SPLIT_OP,
    };
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let nothing = registry
        .control(&mut host, MODULE_ID, ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("rollback without a split");
    assert_eq!(nothing["rolled_back"], false);
    assert!(host.drain_guest_commands().is_empty());

    let args = json!({"top": ".MainActivity", "bottom": ".DetailActivity"});
    registry
        .control(&mut host, MODULE_ID, "enter_split", &args)
        .expect("enter_split");
    host.drain_guest_commands();

    let rolled = registry
        .control(&mut host, MODULE_ID, ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("rollback");
    assert_eq!(rolled["rolled_back"], false);
    assert_eq!(rolled["restore_queued"], true);
    assert_eq!(rolled["bottom"], DETAIL);
    assert_eq!(
        host.drain_guest_commands()
            .iter()
            .map(GuestCommand::control_line)
            .collect::<Vec<_>>(),
        vec![
            format!("WINDOW 1 0 0 1080 2400 0 0 1080 2400 {MAIN}"),
            format!("SPLITFINISH {DETAIL}"),
            format!("TOPRESUMED {MAIN} 1"),
        ]
    );
    assert!(wms.lock().unwrap().tasks().is_empty());
    let committed = registry
        .control(&mut host, MODULE_ID, COMMIT_ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("commit rollback");
    assert_eq!(committed["rolled_back"], true);
    assert_eq!(committed["bottom"], DETAIL);
    {
        let guard = wms.lock().unwrap();
        assert!(guard.tasks().is_empty());
        assert_eq!(guard.task_activity(DEFAULT_TASK_ID), None);
        assert_eq!(guard.task_activity(DEFAULT_TASK_ID + 1), None);
        assert_eq!(guard.focused_task(), None);
    }
    assert!(host
        .atms()
        .expect("atms")
        .lock()
        .unwrap()
        .expected_guest_activities
        .is_empty());
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["active"], false);
    assert_eq!(status["mode"], "fullscreen");

    registry
        .control(&mut host, MODULE_ID, "enter_split", &args)
        .expect("a rolled-back split can be retried");
    assert_eq!(host.drain_guest_commands().len(), 3);
    let again = registry
        .control(&mut host, MODULE_ID, COMMIT_ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("commit without a queued rollback");
    assert_eq!(again["rolled_back"], true);
    let stale = registry
        .control(&mut host, MODULE_ID, COMMIT_ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("commit after the split is gone");
    assert_eq!(stale["rolled_back"], false);
}

#[test]
fn an_unconfirmed_rollback_keeps_the_paired_recovery_state() {
    use raydo_services::modules::multiwindow::{
        COMMIT_ROLLBACK_ENTER_SPLIT_OP, ROLLBACK_ENTER_SPLIT_OP,
    };
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let args = json!({"top": ".MainActivity", "bottom": ".DetailActivity"});
    registry
        .control(&mut host, MODULE_ID, "enter_split", &args)
        .expect("enter_split");
    host.drain_guest_commands();

    for _ in 0..2 {
        let attempt = registry
            .control(&mut host, MODULE_ID, ROLLBACK_ENTER_SPLIT_OP, &json!(null))
            .expect("rollback attempt");
        assert_eq!(attempt["rolled_back"], false);
        assert_eq!(attempt["restore_queued"], true);
        assert_eq!(host.drain_guest_commands().len(), 3);
        assert!(!wms.lock().unwrap().multi_window_active());
        assert!(wms.lock().unwrap().tasks().is_empty());
    }
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["active"], true);
    assert_ne!(status["mode"], "fullscreen");

    let exit = registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit still runs the paired cleanup");
    assert_eq!(exit["mode"], "two_activity");
    assert_eq!(exit["finished"], DETAIL);
    let cmds = host
        .drain_guest_commands()
        .iter()
        .map(GuestCommand::control_line)
        .collect::<Vec<_>>();
    assert_eq!(cmds[0], format!("WINDOW 1 0 0 1080 2400 0 0 1080 2400 {MAIN}"));
    assert_eq!(cmds[1], format!("SPLITFINISH {DETAIL}"));
    assert!(wms.lock().unwrap().tasks().is_empty());
    let late = registry
        .control(&mut host, MODULE_ID, COMMIT_ROLLBACK_ENTER_SPLIT_OP, &json!(null))
        .expect("late commit");
    assert_eq!(late["rolled_back"], false);
}

#[test]
fn an_active_split_blocks_display_rotation() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    assert!(!wms.lock().unwrap().multi_window_active());
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".DetailActivity"}),
        )
        .expect("enter_split");
    assert!(wms.lock().unwrap().multi_window_active());
    registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    assert!(!wms.lock().unwrap().multi_window_active());
    registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({"position": "left"}))
        .expect("single-task split");
    assert!(wms.lock().unwrap().multi_window_active());
}

#[test]
fn freeform_enter_move_resize_status_exit_mutate_wms_and_queue_mode_5_windows() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "fullscreen");
    assert_eq!(status["active"], false);

    let entered = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect("enter_freeform");
    assert_eq!(entered["mode"], "freeform");
    assert_eq!(entered["task_id"], DEFAULT_TASK_ID);
    assert_eq!(entered["activity"], MAIN);
    assert_eq!(entered["windowing_mode"], WINDOWING_MODE_FREEFORM);
    assert_eq!(entered["in_multi_window_mode"], true);
    assert_eq!(entered["bounds"], json!([120, 200, 720, 1000]));
    assert_eq!(entered["app_bounds"], json!([120, 200, 720, 1000]));
    assert_eq!(entered["width_dp"], 229);
    assert_eq!(entered["height_dp"], 305);
    assert_eq!(entered["smallest_width_dp"], 229);
    let record = wms
        .lock()
        .unwrap()
        .task_bounds(DEFAULT_TASK_ID)
        .expect("freeform task bounds");
    assert_eq!(record.windowing_mode, WINDOWING_MODE_FREEFORM);
    assert_eq!(record.bounds, RectI::new(120, 200, 720, 1000));
    assert!(wms.lock().unwrap().multi_window_active());
    assert_eq!(
        host.drain_guest_commands(),
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(120, 200, 720, 1000),
            app_bounds: RectI::new(120, 200, 720, 1000),
            windowing_mode: WINDOWING_MODE_FREEFORM,
            activity: None,
        }]
    );
    assert_eq!(
        GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(120, 200, 720, 1000),
            app_bounds: RectI::new(120, 200, 720, 1000),
            windowing_mode: WINDOWING_MODE_FREEFORM,
            activity: None,
        }
        .control_line(),
        "WINDOW 5 120 200 720 1000 120 200 720 1000"
    );

    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "freeform");
    assert_eq!(status["active"], true);
    assert_eq!(status["windowing_mode"], WINDOWING_MODE_FREEFORM);
    assert_eq!(status["bounds"], json!([120, 200, 720, 1000]));
    assert_eq!(status["app_bounds"], json!([120, 200, 720, 1000]));
    assert_eq!(status["width_dp"], 229);
    assert_eq!(status["height_dp"], 305);
    assert_eq!(status["smallest_width_dp"], 229);

    let moved = registry
        .control(
            &mut host,
            MODULE_ID,
            "move_resize",
            &json!({"bounds": [240, 500, 960, 1500]}),
        )
        .expect("move_resize");
    assert_eq!(moved["bounds"], json!([240, 500, 960, 1500]));
    assert_eq!(moved["width_dp"], 274);
    assert_eq!(moved["height_dp"], 381);
    assert_eq!(moved["smallest_width_dp"], 274);
    assert_eq!(
        wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).unwrap().bounds,
        RectI::new(240, 500, 960, 1500)
    );
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(
        cmds[0].control_line(),
        "WINDOW 5 240 500 960 1500 240 500 960 1500"
    );

    let err = registry
        .control(&mut host, MODULE_ID, "resize", &json!({"ratio": 0.5}))
        .expect_err("resize is a split op");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    let err = registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({"position": "top"}))
        .expect_err("split while freeform");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_split",
            &json!({"top": ".MainActivity", "bottom": ".DetailActivity"}),
        )
        .expect_err("paired split while freeform");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect_err("second freeform");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "move_resize",
            &json!({"bounds": [240, 500, 960, 1500], "task_id": 99}),
        )
        .expect_err("other task");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
    assert!(host.drain_guest_commands().is_empty());

    let exited = registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    assert_eq!(exited["mode"], "fullscreen");
    assert_eq!(exited["exited"], "freeform");
    assert_eq!(exited["windowing_mode"], WINDOWING_MODE_FULLSCREEN);
    assert_eq!(exited["in_multi_window_mode"], false);
    assert_eq!(exited["bounds"], json!([0, 0, 1080, 2400]));
    assert_eq!(exited["width_dp"], 411);
    assert_eq!(exited["height_dp"], 914);
    assert!(wms.lock().unwrap().tasks().is_empty());
    assert!(!wms.lock().unwrap().multi_window_active());
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(
        cmds[0].control_line(),
        "WINDOW 1 0 0 1080 2400 0 0 1080 2400"
    );
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "fullscreen");
    assert_eq!(status["active"], false);
    assert_eq!(status["windowing_mode"], WINDOWING_MODE_FULLSCREEN);

    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "move_resize",
            &json!({"bounds": [240, 500, 960, 1500]}),
        )
        .expect_err("move_resize without freeform");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
}

#[test]
fn freeform_refuses_invalid_bounds_and_non_resizable_targets_without_mutating() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    add_alias(&host, &format!("{PKG}.PinnedAlias"), PINNED);
    for args in [
        json!({}),
        json!({"bounds": [120, 200, 720]}),
        json!({"bounds": "120,200,720,1000"}),
        json!({"bounds": [120.5, 200, 720, 1000]}),
        json!({"bounds": [720, 200, 120, 1000]}),
        json!({"bounds": [120, 1000, 720, 200]}),
        json!({"bounds": [-10, 200, 720, 1000]}),
        json!({"bounds": [600, 200, 1200, 1000]}),
        json!({"bounds": [120, 2000, 720, 2600]}),
        json!({"bounds": [120, 200, 320, 400]}),
        json!({"bounds": [120, 200, 720, 1000], "ratio": 0.5}),
        json!({"bounds": [120, 200, 720, 1000], "activity": ".DetailActivity"}),
    ] {
        let err = registry
            .control(&mut host, MODULE_ID, "enter_freeform", &args)
            .expect_err("invalid freeform request");
        assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{args} -> {err:?}");
    }
    for target in [".PinnedActivity", ".PinnedAlias"] {
        let err = registry
            .control(
                &mut host,
                MODULE_ID,
                "enter_freeform",
                &json!({"bounds": [120, 200, 720, 1000], "activity": target}),
            )
            .expect_err("non-resizable freeform target");
        assert_eq!(err.code(), "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE", "{target}");
        assert!(err.to_string().contains("Pinned"), "{err}");
    }
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());

    let pinned_token = MAIN_TOKEN + 1;
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        guard.ensure_activity(pinned_token, PINNED).lifecycle =
            raydo_services::atms::ActivityLifecycle::Resumed;
        guard.tops.insert(0, pinned_token);
    }
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect_err("current non-resizable activity");
    assert_eq!(err.code(), "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().tasks().is_empty());
}

#[test]
fn freeform_accepts_an_alias_of_the_current_activity_and_rejects_bad_move_bounds() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    add_alias(&host, &format!("{PKG}.MainAlias"), MAIN);
    let entered = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000], "activity": ".MainAlias", "task_id": DEFAULT_TASK_ID}),
        )
        .expect("alias of the current activity");
    assert_eq!(entered["activity"], MAIN);
    host.drain_guest_commands();
    for args in [
        json!({"bounds": [0, 0, 1081, 2400]}),
        json!({"bounds": [500, 500, 400, 1500]}),
        json!({"bounds": [240, 500, 960, 1500], "activity": ".MainActivity"}),
    ] {
        let err = registry
            .control(&mut host, MODULE_ID, "move_resize", &args)
            .expect_err("invalid move_resize");
        assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{args} -> {err:?}");
    }
    assert!(host.drain_guest_commands().is_empty());
    assert_eq!(
        wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).unwrap().bounds,
        RectI::new(120, 200, 720, 1000)
    );
}

fn register_pip_action_sender(host: &ServiceHost, binder: u64) -> u64 {
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    guard.ams.intent_senders.bind_nodes(vec![binder]);
    let intent = raydo_services::ams::IntentFacts::explicit(PKG, MAIN);
    guard
        .ams
        .intent_senders
        .get_intent_sender(
            raydo_services::pending_intent::TYPE_ACTIVITY,
            PKG,
            0,
            raydo_services::pending_intent::FLAG_IMMUTABLE,
            vec![intent],
            vec![None],
            None,
            raydo_services::ams::BroadcastSender::system(),
        )
        .expect("getIntentSender")
        .expect("sender binder")
}

fn pip_action(
    title: &str,
    sender: u64,
    enabled: bool,
) -> raydo_services::atms::PipAction {
    raydo_services::atms::PipAction {
        title: Some(title.to_string()),
        description: Some(format!("{title} description")),
        enabled,
        should_show_icon: true,
        pending_intent: sender,
    }
}

#[test]
fn pip_enter_status_expand_and_guards_use_live_wms_and_guest_commands() {
    use raydo_services::atms::ClientTransactionItem;
    let (mut host, wms, mut registry) = host_with_two_activity_app();

    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "fullscreen");
    assert_eq!(status["active"], false);
    assert!(status.get("pip").is_none());

    let entered = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect("enter_pip");
    assert_eq!(entered["mode"], "pinned");
    assert_eq!(entered["active"], true);
    assert_eq!(entered["entered"], true);
    assert_eq!(entered["task_id"], DEFAULT_TASK_ID);
    assert_eq!(entered["activity"], MAIN);
    assert_eq!(entered["process"], 0);
    assert_eq!(entered["windowing_mode"], WINDOWING_MODE_PINNED);
    assert_eq!(entered["in_picture_in_picture_mode"], true);
    assert_eq!(entered["bounds"], json!([440, 1959, 1038, 2295]));
    assert_eq!(entered["app_bounds"], json!([440, 1959, 1038, 2295]));
    assert_eq!(entered["transitions"], 1);
    assert_eq!(entered["params"]["actions"], json!([]));
    assert_eq!(entered["params"]["auto_enter_enabled"], false);
    assert_eq!(entered["params"]["seamless_resize_enabled"], true);
    let task = wms
        .lock()
        .unwrap()
        .task_bounds(DEFAULT_TASK_ID)
        .expect("pinned WMS task bounds");
    assert_eq!(task.windowing_mode, WINDOWING_MODE_PINNED);
    assert_eq!(task.bounds, RectI::new(440, 1959, 1038, 2295));
    assert_eq!(task.app_bounds, RectI::new(440, 1959, 1038, 2295));
    assert_eq!(
        host.drain_guest_commands(),
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(440, 1959, 1038, 2295),
            app_bounds: RectI::new(440, 1959, 1038, 2295),
            windowing_mode: WINDOWING_MODE_PINNED,
            activity: Some(MAIN.to_string()),
        }]
    );
    {
        let atms = host.atms().expect("atms");
        let guard = atms.lock().unwrap();
        assert!(guard.pip.commands.lock().unwrap().is_empty());
        assert!(guard
            .pending_lifecycle_calls
            .iter()
            .any(|call| call.token == MAIN_TOKEN
                && matches!(call.item, ClientTransactionItem::PauseActivity { .. })));
    }

    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status while pinned");
    assert_eq!(status["mode"], "pinned");
    assert_eq!(status["active"], true);
    assert_eq!(status["windowing_mode"], WINDOWING_MODE_PINNED);
    assert_eq!(status["bounds"], json!([440, 1959, 1038, 2295]));
    assert_eq!(status["app_bounds"], json!([440, 1959, 1038, 2295]));
    assert_eq!(status["pip"]["mode"], "pinned");
    assert_eq!(status["pip"]["task_id"], DEFAULT_TASK_ID);
    assert_eq!(status["pip"]["activity"], MAIN);
    assert_eq!(status["pip"]["in_picture_in_picture_mode"], true);

    for (op, args) in [
        ("enter_split", json!({})),
        ("enter_freeform", json!({"bounds": [120, 200, 720, 1000]})),
        ("resize", json!({"ratio": 0.5})),
        ("move_resize", json!({"bounds": [120, 200, 720, 1000]})),
        ("exit", json!({})),
    ] {
        let err = registry
            .control(&mut host, MODULE_ID, op, &args)
            .expect_err("split/freeform controls must refuse while pinned");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{op}: {err:?}");
        assert!(err.to_string().contains("expand_pip"), "{op}: {err}");
    }
    let err = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect_err("a second enter_pip must refuse");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    assert!(host.drain_guest_commands().is_empty());

    // The guest reports the PiP pause before the agent expands the task.
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        let record = guard
            .activities
            .iter_mut()
            .find(|record| record.token == MAIN_TOKEN)
            .expect("activity");
        record.lifecycle = raydo_services::atms::ActivityLifecycle::Paused;
        guard.pip.menu_open = true;
    }
    let expanded = registry
        .control(&mut host, MODULE_ID, "expand_pip", &json!({}))
        .expect("expand_pip");
    assert_eq!(expanded["mode"], "fullscreen");
    assert_eq!(expanded["expanded"], true);
    assert_eq!(expanded["task_id"], DEFAULT_TASK_ID);
    assert_eq!(expanded["activity"], MAIN);
    assert_eq!(expanded["windowing_mode"], WINDOWING_MODE_FULLSCREEN);
    assert_eq!(expanded["in_picture_in_picture_mode"], false);
    assert_eq!(expanded["bounds"], json!([0, 0, 1080, 2400]));
    assert_eq!(expanded["app_bounds"], json!([0, 0, 1080, 2400]));
    assert_eq!(expanded["transitions"], 2);
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());
    assert_eq!(wms.lock().unwrap().focused_task(), Some(DEFAULT_TASK_ID));
    assert_eq!(
        host.drain_guest_commands(),
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 2400),
            app_bounds: RectI::new(0, 0, 1080, 2400),
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: Some(MAIN.to_string()),
        }]
    );
    {
        let atms = host.atms().expect("atms");
        let guard = atms.lock().unwrap();
        assert!(guard.pip.pinned.is_none());
        assert!(!guard.pip.menu_open);
        assert_eq!(guard.activities[0].lifecycle, raydo_services::atms::ActivityLifecycle::Resumed);
        assert!(guard.pending_lifecycle_calls.iter().any(|call| {
            call.token == MAIN_TOKEN
                && matches!(call.item, ClientTransactionItem::ResumeActivity)
        }));
    }
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status after expand");
    assert_eq!(status["mode"], "fullscreen");
    assert_eq!(status["active"], false);
    assert!(status.get("pip").is_none());

    registry
        .control(&mut host, MODULE_ID, "close_pip", &json!({}))
        .expect_err("close without a pinned task fails");
}

#[test]
fn pip_close_finishes_the_activity_and_detach_restores_fullscreen() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect("enter_pip");
    host.drain_guest_commands();
    {
        let atms = host.atms().expect("atms");
        atms.lock().unwrap().pip.menu_open = true;
    }
    let closed = registry
        .control(&mut host, MODULE_ID, "close_pip", &json!({}))
        .expect("close_pip");
    assert_eq!(closed["mode"], "fullscreen");
    assert_eq!(closed["closed"], true);
    assert_eq!(closed["finished"], true);
    assert_eq!(closed["task_id"], DEFAULT_TASK_ID);
    assert_eq!(closed["activity"], MAIN);
    assert_eq!(closed["windowing_mode"], WINDOWING_MODE_FULLSCREEN);
    assert_eq!(closed["transitions"], 2);
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());
    assert_eq!(
        host.drain_guest_commands(),
        vec![GuestCommand::FinishActivity {
            process: 0,
            activity: MAIN.to_string(),
        }]
    );
    {
        let atms = host.atms().expect("atms");
        let guard = atms.lock().unwrap();
        assert!(guard.pip.pinned.is_none());
        assert!(!guard.pip.menu_open);
        assert!(guard.activities[0].finished);
    }
    let err = registry
        .control(&mut host, MODULE_ID, "expand_pip", &json!({}))
        .expect_err("expand after close fails");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");

    // A fresh session detaches while pinned: bounds clear and the pinned
    // window gets a counted fullscreen restore.
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect("enter_pip");
    host.drain_guest_commands();
    registry.detach(&mut host, MODULE_ID).expect("detach");
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());
    assert_eq!(
        host.drain_guest_commands(),
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 2400),
            app_bounds: RectI::new(0, 0, 1080, 2400),
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: Some(MAIN.to_string()),
        }]
    );
    let atms = host.atms().expect("atms");
    let guard = atms.lock().unwrap();
    assert!(guard.pip.pinned.is_none());
    assert!(!guard.supports_picture_in_picture);
}

#[test]
fn pip_refuses_split_active_and_stock_unsupported_errors() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    registry
        .control(&mut host, MODULE_ID, "enter_split", &json!({"position": "top"}))
        .expect("single-task split");
    host.drain_guest_commands();
    let err = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect_err("split blocks PiP entry");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    assert!(err.to_string().contains("split"), "{err}");
    registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit split");
    host.drain_guest_commands();
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect("freeform");
    host.drain_guest_commands();
    let err = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect_err("freeform blocks PiP entry");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    assert!(err.to_string().contains("freeform"), "{err}");
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_some());

    // A non-PiP activity keeps the stock IllegalState message.
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    {
        let atms = host.atms().expect("atms");
        atms.lock()
            .unwrap()
            .ams
            .manifests
            .picture_in_picture_activities
            .clear();
    }
    let err = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect_err("non-PiP activity is refused");
    assert_eq!(err.code(), "SERVICE_ANDROID_EXCEPTION", "{err:?}");
    assert!(
        err.to_string()
            .contains("Current activity does not support picture-in-picture."),
        "{err}"
    );
    assert!(host.drain_guest_commands().is_empty());
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());

    // Missing device feature also keeps the stock message.
    let (mut host, _wms, mut registry) = host_with_two_activity_app();
    {
        let atms = host.atms().expect("atms");
        atms.lock().unwrap().supports_picture_in_picture = false;
    }
    let err = registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect_err("missing feature is refused");
    assert_eq!(err.code(), "SERVICE_ANDROID_EXCEPTION", "{err:?}");
    assert!(
        err.to_string()
            .contains("Device doesn't support picture-in-picture mode."),
        "{err}"
    );
    assert!(host.drain_guest_commands().is_empty());
}

#[test]
fn pip_action_control_fires_remote_actions_and_reports_bad_targets() {
    use raydo_services::atms::PipParams;
    let (mut host, _wms, mut registry) = host_with_two_activity_app();
    let sender = register_pip_action_sender(&host, 501);
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        let mut params = PipParams::empty();
        params.aspect_ratio = Some((16, 9));
        params.actions_set = true;
        params.actions = vec![
            pip_action("Pause", sender, true),
            pip_action("Disabled", sender, false),
            pip_action("Missing sender", 0x999, true),
            pip_action("No sender", 0, true),
        ];
        guard.pip.params.insert(MAIN_TOKEN, params);
    }
    registry
        .control(&mut host, MODULE_ID, "enter_pip", &json!({}))
        .expect("enter_pip");
    host.drain_guest_commands();

    let missing = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({}))
        .expect_err("index is required");
    assert!(matches!(missing, ServiceError::BadRequest { .. }), "{missing:?}");
    let negative = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": -1}))
        .expect_err("negative index is refused");
    assert!(matches!(negative, ServiceError::BadRequest { .. }), "{negative:?}");
    let out_of_range = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 4}))
        .expect_err("out-of-range index is refused");
    assert!(matches!(out_of_range, ServiceError::BadRequest { .. }), "{out_of_range:?}");

    let disabled = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 1}))
        .expect_err("disabled action is refused");
    assert!(matches!(disabled, ServiceError::IllegalState { .. }), "{disabled:?}");
    assert!(disabled.to_string().contains("disabled"), "{disabled}");

    let unknown = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 2}))
        .expect_err("unknown sender is refused");
    assert!(matches!(unknown, ServiceError::IllegalState { .. }), "{unknown:?}");
    assert!(unknown.to_string().contains("not a live pending-intent sender"), "{unknown}");

    let no_sender = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 3}))
        .expect_err("missing sender is refused");
    assert!(matches!(no_sender, ServiceError::IllegalState { .. }), "{no_sender:?}");
    assert!(no_sender.to_string().contains("no PendingIntent"), "{no_sender}");

    {
        let atms = host.atms().expect("atms");
        atms.lock().unwrap().pip.menu_open = true;
    }
    let fired = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 0}))
        .expect("enabled action fires");
    assert_eq!(fired["mode"], "pinned");
    assert_eq!(fired["action"], 0);
    assert_eq!(fired["title"], "Pause");
    assert_eq!(fired["fired"], true);
    assert_eq!(fired["sender"], sender);
    assert!(fired["start_result"].as_i64().is_some_and(|code| code >= 0), "{fired}");
    assert_eq!(fired["menu_open"], false);
    assert_eq!(fired["pip"]["menu_open"], false);
    {
        let atms = host.atms().expect("atms");
        let mut guard = atms.lock().unwrap();
        assert!(!guard.pip.menu_open);
        assert_eq!(guard.ams.intent_senders.record(sender).unwrap().sends.len(), 1);
        assert!(guard.ams.intent_senders.cancel(sender));
    }
    let cancelled = registry
        .control(&mut host, MODULE_ID, "pip_action", &json!({"index": 0}))
        .expect_err("cancelled sender is refused");
    assert!(matches!(cancelled, ServiceError::IllegalState { .. }), "{cancelled:?}");
    assert!(cancelled.to_string().contains("cancelled"), "{cancelled}");
}

#[test]
fn freeform_blocks_display_rotation_and_detach_restores_fullscreen() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect("enter_freeform");
    assert!(wms.lock().unwrap().multi_window_active());
    host.drain_guest_commands();
    registry.detach(&mut host, MODULE_ID).expect("detach");
    assert!(!wms.lock().unwrap().multi_window_active());
    assert!(wms.lock().unwrap().tasks().is_empty());
    let cmds = host.drain_guest_commands();
    assert_eq!(
        cmds,
        vec![GuestCommand::Window {
            task: DEFAULT_TASK_ID,
            process: 0,
            rect: RectI::new(0, 0, 1080, 2400),
            app_bounds: RectI::new(0, 0, 1080, 2400),
            windowing_mode: WINDOWING_MODE_FULLSCREEN,
            activity: None,
        }]
    );
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect_err("detached module refuses");
    assert!(matches!(err, ServiceError::ModuleRejected { .. }), "{err:?}");
}

fn set_top_process(host: &ServiceHost, process: u32) -> Arc<std::sync::atomic::AtomicU32> {
    let atms = host.atms().expect("atms");
    let mut guard = atms.lock().unwrap();
    let top = guard
        .top_process
        .get_or_insert_with(|| Arc::new(std::sync::atomic::AtomicU32::new(0)))
        .clone();
    top.store(process, std::sync::atomic::Ordering::Relaxed);
    top
}

#[test]
fn secondary_process_enter_freeform_is_unsupported_and_mutates_nothing() {
    let (mut host, wms, mut registry) = host_with_two_activity_app();
    set_top_process(&host, 2);
    let err = registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect_err("secondary process freeform refused");
    assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API", "{err:?}");
    assert!(wms.lock().unwrap().tasks().is_empty());
    assert!(!wms.lock().unwrap().multi_window_active());
    assert!(wms.lock().unwrap().task_bounds(DEFAULT_TASK_ID).is_none());
    assert!(host.drain_guest_commands().is_empty());
    let status = registry
        .control(&mut host, MODULE_ID, "status", &json!({}))
        .expect("status");
    assert_eq!(status["mode"], "fullscreen");
    assert_eq!(status["active"], false);
}

#[test]
fn freeform_move_resize_exit_and_detach_target_the_owning_process() {
    let (mut host, _wms, mut registry) = host_with_two_activity_app();
    let top = set_top_process(&host, 0);
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect("enter_freeform");
    host.drain_guest_commands();
    top.store(3, std::sync::atomic::Ordering::Relaxed);

    let moved = registry
        .control(
            &mut host,
            MODULE_ID,
            "move_resize",
            &json!({"bounds": [100, 300, 900, 1500]}),
        )
        .expect("move_resize");
    assert_eq!(moved["process"], 0);
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 1);
    assert!(
        matches!(&cmds[0], GuestCommand::Window { process: 0, windowing_mode, .. } if *windowing_mode == WINDOWING_MODE_FREEFORM),
        "{cmds:?}"
    );

    let exited = registry
        .control(&mut host, MODULE_ID, "exit", &json!({}))
        .expect("exit");
    assert_eq!(exited["process"], 0);
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 1);
    assert!(
        matches!(&cmds[0], GuestCommand::Window { process: 0, windowing_mode, .. } if *windowing_mode == WINDOWING_MODE_FULLSCREEN),
        "{cmds:?}"
    );

    top.store(0, std::sync::atomic::Ordering::Relaxed);
    registry
        .control(
            &mut host,
            MODULE_ID,
            "enter_freeform",
            &json!({"bounds": [120, 200, 720, 1000]}),
        )
        .expect("re-enter freeform");
    host.drain_guest_commands();
    top.store(3, std::sync::atomic::Ordering::Relaxed);
    registry.detach(&mut host, MODULE_ID).expect("detach");
    let cmds = host.drain_guest_commands();
    assert_eq!(cmds.len(), 1);
    assert!(
        matches!(&cmds[0], GuestCommand::Window { process: 0, windowing_mode, .. } if *windowing_mode == WINDOWING_MODE_FULLSCREEN),
        "{cmds:?}"
    );
}

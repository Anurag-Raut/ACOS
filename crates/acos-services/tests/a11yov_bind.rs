//! A11YOV: a service in another package starts its process on bind, extra
//! enabled services are reported, and app events reach the bound service only
//! through AOSP's filter.

use std::sync::{Arc, Mutex};

use acos_services::a11y_bind;
use acos_services::a11y_event::{drop, relay};
use acos_services::host::ServiceHost;
use acos_services::misc::{A11yService, A11yState};
use acos_services::module::{ModuleRegistry, ModuleSpec};
use acos_services::pms::ServiceInfo;

const MANAGER: &str = "android.view.accessibility.IAccessibilityManager";
const PRIMARY: &str = "dev.acos.fixtures.a11ytarget";
const SERVICE_PACKAGE: &str = "dev.acos.fixtures.a11ybubble";
const SERVICE_CLASS: &str = "dev.acos.fixtures.a11ybubble.BubbleService";
const COMPONENT: &str = "dev.acos.fixtures.a11ybubble/.BubbleService";

fn state_with_two_packages() -> (ServiceHost, Arc<Mutex<A11yState>>) {
    let mut host = ServiceHost::standard();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach_session(
            &mut host,
            &[ModuleSpec::parse("accessibility:real").expect("spec")],
        )
        .expect("attach");
    let state = host
        .ensure(MANAGER)
        .expect("A11yService")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<A11yService>())
        .expect("A11yService")
        .state();
    {
        let guard = state.lock().unwrap();
        let pms = guard.pms.clone().expect("package manager");
        let mut pms = pms.lock().unwrap();
        let primary = pms.primary_mut();
        primary.app.package_name = PRIMARY.to_string();
        primary.package.package_name = PRIMARY.to_string();
        let mut second = pms.primary().clone();
        second.app.package_name = SERVICE_PACKAGE.to_string();
        second.package.package_name = SERVICE_PACKAGE.to_string();
        second.services = vec![ServiceInfo {
            name: SERVICE_CLASS.to_string(),
            package_name: SERVICE_PACKAGE.to_string(),
            process_name: SERVICE_PACKAGE.to_string(),
            permission: "android.permission.BIND_ACCESSIBILITY_SERVICE".to_string(),
            exported: true,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
        }];
        pms.packages.push(second);
    }
    (host, state)
}

#[test]
fn a_service_in_a_package_with_no_process_requests_one_and_binds_at_attach() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    state.set_app_thread_for_package(PRIMARY, 0x1000_0002);
    state.enable_services(&[COMPONENT.to_string()]).unwrap();

    let first = a11y_bind::plan_bind(&mut state).expect("plan");
    assert!(first.is_empty(), "no process yet, so no delivery");
    assert_eq!(
        state.spawn_requests,
        vec![(SERVICE_PACKAGE.to_string(), SERVICE_CLASS.to_string())]
    );
    assert_eq!(state.awaiting_process.as_deref(), Some(COMPONENT));

    state.take_spawn_requests();
    let again = a11y_bind::plan_bind(&mut state).expect("plan");
    assert!(again.is_empty());
    assert!(
        state.spawn_requests.is_empty(),
        "a retry before the process attaches must not request a second spawn"
    );

    state.set_app_thread_for_package(SERVICE_PACKAGE, 0x5000_0002);
    let after = a11y_bind::plan_bind(&mut state).expect("plan");
    assert_eq!(
        after.len(),
        2,
        "scheduleCreateService + scheduleBindService"
    );
    assert_eq!(after[0].target.0, 0x5000_0002);
    assert!(state.awaiting_process.is_none());
}

#[test]
fn a_service_nobody_installed_is_refused_not_spawned() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    state.set_app_thread_for_package(PRIMARY, 0x1000_0002);
    state
        .enable_services(&["dev.acos.fixtures.missing/.Nope".to_string()])
        .unwrap();
    let error = a11y_bind::plan_bind(&mut state).expect_err("not installed");
    assert!(format!("{error}").contains("no installed package declares"));
    assert!(state.spawn_requests.is_empty());
}

#[test]
fn extra_enabled_services_are_reported_not_bound() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    state
        .enable_services(&[COMPONENT.to_string(), "p/.Other".to_string()])
        .unwrap();
    assert_eq!(
        state.not_bound_services(),
        vec![("p/.Other".to_string(), "single-service limit")]
    );
    let json = state.to_json();
    assert_eq!(json["not_bound"][0]["reason"], "single-service limit");
    assert_eq!(json["bound_services"].as_array().unwrap().len(), 0);
}

#[test]
fn an_event_with_no_bound_service_is_a_counted_drop() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    let verdict = relay(&mut state, Some(&[0u8; 64]), 32);
    assert!(verdict.delivery.is_none());
    assert_eq!(verdict.dropped_by, Some(drop::NOT_BOUND));
    state.record_event_outcome(32, 1, verdict.dropped_by);
    assert_eq!(state.dropped_counts.get(drop::NOT_BOUND), Some(&1));
    assert_eq!(state.events.last().unwrap().delivered, false);
}

const GUEST: u64 = 1 << 32;

fn guest(tag: u64, n: u64) -> u64 {
    GUEST | (tag << 34) | n
}

fn bound_state(state: &mut A11yState) {
    state.set_app_thread_for_package(PRIMARY, guest(0, 2));
    state.set_app_thread_for_package(SERVICE_PACKAGE, guest(1, 2));
    state.enable_services(&[COMPONENT.to_string()]).unwrap();
    let plan = a11y_bind::plan_bind(state).expect("plan");
    assert_eq!(plan.len(), 2);
    let pending = state.pending_bind.clone().expect("pending");
    state.bind_service(&pending, guest(1, 3), 1, 0xf1, 0x1a11_0000_0000_0001);
    state.pending_bind = None;
    state.register_overlay_token(0x1a11_0000_0000_0001);
    state.clients.push(guest(0, 9));
    state.clients.push(guest(1, 9));
    state.refs.hold(acos_parcel::BinderId(guest(1, 9)));
    state.connections.push(acos_services::misc::A11yConnection {
        window: guest(1, 20),
        connection: guest(1, 21),
        package: SERVICE_PACKAGE.to_string(),
    });
    state.connections.push(acos_services::misc::A11yConnection {
        window: guest(0, 20),
        connection: guest(0, 21),
        package: PRIMARY.to_string(),
    });
}

#[test]
fn the_death_of_the_service_process_unbinds_it_and_keeps_the_other_process() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    bound_state(&mut state);
    assert!(state.to_json()["service_bound"].as_bool().unwrap());

    let (drop_node, released) = state.process_died(1, &[]);
    assert!(drop_node);
    assert!(released.iter().any(|b| b.0 == guest(1, 3)));
    let json = state.to_json();
    assert_eq!(json["service_bound"], false);
    assert!(state.bound_service.is_none());
    assert!(state.pending_bind.is_none());
    assert!(state.awaiting_process.is_none());
    assert!(state.spawn_requests.is_empty() && state.spawn_requested.is_empty());
    assert_eq!(state.app_thread_for(SERVICE_PACKAGE), None);
    assert_eq!(state.app_thread_for(PRIMARY), Some(guest(0, 2)));
    assert_eq!(state.clients, vec![guest(0, 9)]);
    assert_eq!(state.connections.len(), 1);
    assert_eq!(state.connections[0].package, PRIMARY);
    assert!(!state.refs.holds(acos_parcel::BinderId(guest(1, 9))));

    let verdict = relay(&mut state, Some(&[0u8; 64]), 32);
    assert!(verdict.delivery.is_none());
    assert_eq!(verdict.dropped_by, Some(drop::NOT_BOUND));
}

#[test]
fn the_death_of_an_unrelated_process_changes_nothing() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    bound_state(&mut state);
    let (drop_node, _released) = state.process_died(5, &[]);
    assert!(!drop_node);
    assert!(state.bound_service.is_some());
    assert_eq!(state.clients.len(), 2);
}

#[test]
fn an_unbind_while_the_process_is_awaited_forgets_the_request() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    state.set_app_thread_for_package(PRIMARY, guest(0, 2));
    state.enable_services(&[COMPONENT.to_string()]).unwrap();
    a11y_bind::plan_bind(&mut state).expect("plan");
    assert!(state.awaiting_process.is_some());
    let unbind = a11y_bind::plan_unbind(&mut state);
    assert!(unbind.is_empty());
    assert!(state.awaiting_process.is_none());
    assert!(state.spawn_requests.is_empty());
    assert!(state.drop_connection_node);
}

#[test]
fn disable_resets_every_bind_spawn_and_filter_field() {
    let (_host, state) = state_with_two_packages();
    let mut state = state.lock().unwrap();
    bound_state(&mut state);
    state.awaiting_process = Some(COMPONENT.to_string());
    state.spawn_requests.push(("p".into(), "c".into()));
    state.spawn_requested.push(COMPONENT.to_string());
    state.service_uses_cache = true;
    state.service_package_names.push("x".into());
    state.disable();
    assert!(state.bound_service.is_none() && state.pending_bind.is_none());
    assert!(state.awaiting_process.is_none());
    assert!(state.spawn_requests.is_empty() && state.spawn_requested.is_empty());
    assert!(state.service_config.is_none());
    assert!(!state.service_uses_cache && state.service_package_names.is_empty());
}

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

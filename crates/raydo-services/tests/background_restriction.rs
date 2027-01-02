use std::sync::{Arc, Mutex};

use raydo_services::ams::PackageRecord;
use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, NO_EXCEPTION};
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::value::Value;

const PACKAGE: &str = "dev.acos.fixtures.counter";
const OTHER_PACKAGE: &str = "dev.acos.fixtures.other";
const UID: u32 = 10_001;

fn service() -> AtmsService {
    let mut state = AtmsState::new();
    state.ams.manifests.packages.push(PackageRecord {
        component_attribution_tags: Default::default(),
        package: PACKAGE.into(),
        component_splits: Default::default(),
        uid: UID as i32,
        target_sdk: Some(34),
        activities: Vec::new(),
        services: Vec::new(),
        receivers: Vec::new(),
        providers: Vec::new(),
        disabled: Default::default(),
    });
    AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::new(Mutex::new(state)),
        Wiring::default(),
    )
}

fn call(service: &mut AtmsService, package: &str, uid: u32) -> (i32, Option<bool>) {
    let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "isBackgroundRestricted")
        .expect("isBackgroundRestricted is in the image tables")
        .clone();
    raydo_parcel::set_process_identity(uid, 4_001);
    let result = service.call(
        "android.app.IActivityManager",
        &method,
        &[Value::Str(Some(package.to_string()))],
    );
    raydo_parcel::set_process_identity(0, 0);
    match result {
        Ok(reply) => (
            NO_EXCEPTION,
            reply.reply.first().and_then(Value::as_bool),
        ),
        Err(error) => (error.exception_code(), None),
    }
}

#[test]
fn own_package_is_not_restricted() {
    let mut service = service();
    assert_eq!(call(&mut service, PACKAGE, UID), (NO_EXCEPTION, Some(false)));
}

#[test]
fn platform_package_is_not_restricted_for_system_uid() {
    let mut service = service();
    assert_eq!(call(&mut service, "android", 1000), (NO_EXCEPTION, Some(false)));
}

#[test]
fn another_package_or_unknown_package_is_rejected() {
    let mut service = service();
    assert_eq!(call(&mut service, OTHER_PACKAGE, UID).0, EX_ILLEGAL_ARGUMENT);
    assert_eq!(call(&mut service, PACKAGE, 10_002).0, EX_ILLEGAL_ARGUMENT);
    assert_eq!(call(&mut service, "missing.package", UID).0, EX_ILLEGAL_ARGUMENT);
}

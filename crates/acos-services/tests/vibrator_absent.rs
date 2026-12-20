//! Wire and capability tests for absent `vibrator_manager` (`feedback.vibrator` off).

use acos_parcel::Parcel;
use acos_services::module::{
    self, AospReaction, ModuleConfig, ModuleRegistry, Profile, TOMBSTONES,
};
use acos_services::modules::vibrator::{VibratorModule, DESCRIPTOR, MODULE_ID, SERVICE_NAME};
use acos_services::{ServiceError, ServiceHost};

fn transact_with_token(
    host: &mut ServiceHost,
    name: &str,
    code: u32,
    write_args: impl FnOnce(&mut Parcel),
) -> Result<Parcel, ServiceError> {
    let binder = host
        .check_service(name)
        .expect("lookup is infallible")
        .unwrap_or_else(|| panic!("{name} did not resolve"));
    let descriptor = host
        .descriptor_of(binder)
        .unwrap_or("<unknown>")
        .to_string();
    let mut data = Parcel::new();
    data.write_interface_token(&descriptor).expect("token");
    write_args(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    Ok(reply)
}

#[test]
fn vibrator_manager_is_absent_when_off_and_other_tombstones_stay_installed() {
    let mut host = ServiceHost::new();
    let _registry = module::install_standard(&mut host);

    assert!(
        host.check_service(SERVICE_NAME)
            .expect("lookup is infallible")
            .is_none(),
        "vibrator_manager must stay absent (null) when feedback.vibrator is off"
    );
    assert!(
        host.check_service("vibrator")
            .expect("lookup is infallible")
            .is_none(),
        "vibrator must stay absent (null) when feedback.vibrator is off"
    );

    // A real remaining tombstone must still publish and refuse transactions.
    let error = transact_with_token(&mut host, "launcherapps", 1, |_| {})
        .expect_err("remaining tombstone must still refuse");
    assert_eq!(error.code(), "UNSUPPORTED_ANDROID_API");
    match error {
        ServiceError::ModuleUnavailable {
            service,
            module,
            attach,
            ..
        } => {
            assert_eq!(service, "launcherapps");
            assert_eq!(module, "system.launcherapps");
            assert!(attach.contains("acos_launch") && attach.contains("system.launcherapps"));
        }
        other => panic!("expected ModuleUnavailable, got {other:?}"),
    }
}

#[test]
fn capabilities_and_manifest_describe_absent_vibrator_and_relaunch_requirement() {
    let row = TOMBSTONES
        .iter()
        .find(|row| row.name == SERVICE_NAME)
        .expect("vibrator_manager decision row");
    assert_eq!(row.reaction, AospReaction::Null);
    assert_eq!(row.module, MODULE_ID);
    assert!(row.reason.contains("hasVibrator=false"), "{}", row.reason);
    assert!(row.reason.contains("relaunch"), "{}", row.reason);
    assert!(!row.reason.contains("silent no-op"), "{}", row.reason);
    assert!(row.evidence.contains("SystemVibratorManager.java:57-83"));
    assert!(row.evidence.contains("SystemVibrator.java:65-79"));
    assert!(row.evidence.contains("SystemServiceRegistry.java:760-772"));

    let legacy_row = TOMBSTONES
        .iter()
        .find(|row| row.name == "vibrator")
        .expect("vibrator decision row");
    assert_eq!(legacy_row.reaction, AospReaction::Null);
    assert!(
        !legacy_row.evidence.contains("tombstone there"),
        "{}",
        legacy_row.evidence
    );

    let summary = VibratorModule::manifest_ref().summary;
    assert!(summary.contains("hasVibrator=false"), "{summary}");
    assert!(summary.contains("relaunch"), "{summary}");

    let caps = module::capabilities_json();
    let gap = caps["gaps"]
        .as_array()
        .expect("gaps array")
        .iter()
        .find(|gap| gap["service"] == SERVICE_NAME)
        .expect("vibrator_manager gap");
    assert_eq!(gap["state"], "off");
    assert_eq!(gap["aosp"], "null");
    assert!(gap["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("hasVibrator=false"));
    assert!(gap["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("relaunch"));

    let docs = ModuleRegistry::standard().modules_markdown();
    assert!(docs.contains("`vibrator_manager` | `feedback.vibrator` | Android's missing path (`null`)"));
}

#[test]
fn cached_absent_lookup_stays_absent_across_hot_attach_and_fresh_lookup_sees_scripted() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry.install_tombstones(&mut host);

    // Simulates SystemVibratorManager caching mService on first lookup.
    let cached_service = host
        .check_service(SERVICE_NAME)
        .expect("first lookup is infallible");
    assert!(cached_service.is_none(), "initial lookup must be absent");

    // Hot-attach feedback.vibrator after the client already cached null.
    registry
        .attach_live(
            &mut host,
            MODULE_ID,
            Profile::Scripted,
            &ModuleConfig::default(),
        )
        .expect("hot attach succeeds");

    // The previously cached wrapper keeps its original null reference.
    assert!(
        cached_service.is_none(),
        "cached absent reference must remain absent after hot attach"
    );

    // A fresh lookup (new Guest App Process) receives the scripted service.
    let mut reply = transact_with_token(&mut host, SERVICE_NAME, 1, |_| {})
        .expect("fresh lookup after hot attach resolves vibrator_manager");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int32().expect("id count"), 1);
    assert_eq!(reply.read_int32().expect("first id"), 0);

    // Detaching returns the name to absent (null), not a throwing tombstone.
    registry
        .detach_live(&mut host, MODULE_ID)
        .expect("hot detach succeeds");
    assert!(host
        .check_service(SERVICE_NAME)
        .expect("lookup after detach is infallible")
        .is_none());
}

#[test]
fn scripted_vibrator_returns_id_zero_and_rejects_vibrator_info_wrong_id_twin() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry
        .attach(&mut host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect("scripted vibrator attaches");

    // Positive: getVibratorIds() returns [0].
    let mut reply =
        transact_with_token(&mut host, SERVICE_NAME, 1, |_| {}).expect("getVibratorIds");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int32().expect("id count"), 1);
    let id = reply.read_int32().expect("vibrator id");
    assert_eq!(id, 0);
    assert_ne!(id, 1, "scripted vibrator must not report wrong id 1");

    // Wrong-ID twin: getVibratorInfo(99) is honestly unsupported (never fabricated).
    let info_err = transact_with_token(&mut host, SERVICE_NAME, 2, |data| {
        data.write_int32(99);
    })
    .expect_err("getVibratorInfo(99) must not fabricate VibratorInfo");
    assert_eq!(info_err.code(), "UNSUPPORTED_ANDROID_API");
    match info_err {
        ServiceError::UnsupportedAndroidApi { interface, .. } => {
            assert_eq!(interface, DESCRIPTOR);
        }
        other => panic!("expected UnsupportedAndroidApi, got {other:?}"),
    }
}

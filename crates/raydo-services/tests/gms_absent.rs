//! S1b/S1c/S3 (docs/PLAY_SERVICES_PLAN.md): the package manager answers the
//! "Google Play services is absent" questions the way stock Android does, from
//! the same tables the activity manager resolves services against, and counts
//! the probes. Fixture: `gms-probe` (framework calls only), which declares its own
//! `EchoService` (action `...gmsprobe.ECHO`) and `PingReceiver` (`...PING`) so the
//! controls prove a matching component DOES resolve.

use std::sync::{Arc, Mutex};

use raydo_services::capability_prompts::{CapabilityPromptState, PromptTrigger};
use raydo_services::host::Wiring;
use raydo_services::parcelable::{self, INTENT_ACTION, INTENT_PACKAGE};
use raydo_services::pms::{
    compare_signatures, PmsService, PmsState, GET_SIGNING_CERTIFICATES, SIGNATURE_FIRST_NOT_SIGNED,
    SIGNATURE_MATCH, SIGNATURE_NEITHER_SIGNED, SIGNATURE_NO_MATCH, SIGNATURE_SECOND_NOT_SIGNED,
    SIGNATURE_UNKNOWN_PACKAGE,
};
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceObject;

const OWN: &str = "dev.acos.fixtures.gmsprobe";
const GMS: &str = "com.google.android.gms";

fn state() -> PmsState {
    let rel = "fixtures/build/apps/gms-probe.apk";
    let path = raydo_services::workspace_path(rel).unwrap_or_else(|| rel.into());
    assert!(
        path.is_file(),
        "{rel} is not built; run tools/build/build-apps.sh (fixtures/build is gitignored)"
    );
    PmsState::from_apk(path).expect("gms-probe installs")
}

fn session() -> (PmsService, Arc<Mutex<CapabilityPromptState>>) {
    let prompts = Arc::new(Mutex::new(CapabilityPromptState::new()));
    let mut state = state();
    state.prompts = Some(Arc::clone(&prompts));
    (
        PmsService::new(Arc::new(Mutex::new(state)), Wiring::default()),
        prompts,
    )
}

fn call(pms: &mut PmsService, name: &str, args: &[Value]) -> Vec<Value> {
    let method =
        raydo_aidl::lookup_by_name("android.content.pm.IPackageManager", name).expect("AIDL entry");
    pms.call("android.content.pm.IPackageManager", method, args)
        .expect("a supported method, never UNSUPPORTED_ANDROID_API")
        .reply
}

fn intent(action: &str, package: Option<&str>) -> Value {
    let mut fields: Vec<Value> = (0..14).map(|_| Value::Str(None)).collect();
    fields[INTENT_ACTION] = Value::Str(Some(action.to_string()));
    fields[4] = Value::Int(0);
    fields[INTENT_PACKAGE] = Value::Str(package.map(str::to_string));
    fields[7] = Value::Parcelable(Parcelable::Null);
    fields[8] = Value::StringArray(None);
    for index in [9, 10, 13] {
        fields[index] = Value::Parcelable(Parcelable::Null);
    }
    fields[11] = Value::Int(-1);
    fields[12] = Value::Parcelable(Parcelable::Null);
    Value::Parcelable(Parcelable::ordered("android.content.Intent", fields))
}

fn query_args(action: &str, package: &str) -> Vec<Value> {
    vec![
        intent(action, Some(package)),
        Value::Str(None),
        Value::Long(0),
        Value::Int(0),
    ]
}

fn slice_items(value: &Value) -> &[Value] {
    let Value::TypedObject(slice) = value else {
        panic!("expected a typed ParceledListSlice, got {value:?}");
    };
    parcelable::parceled_list_items(slice).expect("a ParceledListSlice")
}

fn component_of(resolve_info: &Parcelable) -> &Parcelable {
    assert_eq!(resolve_info.class(), Some("android.content.pm.ResolveInfo"));
    let Some(Value::Cond {
        present: true,
        values,
    }) = resolve_info.field(0)
    else {
        panic!("ResolveInfo carries no component: {resolve_info:?}");
    };
    let Some(Value::Parcelable(component)) = values.first() else {
        panic!("component body missing: {values:?}");
    };
    component
}

#[test]
fn gms_service_and_receiver_queries_answer_null_and_empty() {
    let (mut pms, prompts) = session();
    let reg = "com.google.android.c2dm.intent.REGISTER";

    let resolved = call(&mut pms, "resolveService", &query_args(reg, GMS));
    assert_eq!(
        resolved[0],
        Value::TypedObject(Parcelable::Null),
        "resolveService is null when nothing matches, never UNSUPPORTED"
    );
    let services = call(&mut pms, "queryIntentServices", &query_args(reg, GMS));
    assert!(slice_items(&services[0]).is_empty());
    let receivers = call(
        &mut pms,
        "queryIntentReceivers",
        &query_args("com.google.iid.TOKEN_REQUEST", GMS),
    );
    assert!(slice_items(&receivers[0]).is_empty());

    let guard = prompts.lock().unwrap();
    assert_eq!(guard.gms_probes().total, 3, "each query is one probe");
    assert_eq!(guard.recent(8).len(), 1);
    assert_eq!(guard.recent(8)[0].trigger, PromptTrigger::GmsProbed);
}

#[test]
fn the_probes_own_service_and_receiver_do_resolve() {
    let (mut pms, prompts) = session();

    let echo = format!("{OWN}.ECHO");
    let services = call(&mut pms, "queryIntentServices", &query_args(&echo, OWN));
    let items = slice_items(&services[0]);
    assert_eq!(items.len(), 1, "the declared service matches: {items:?}");
    let Value::Parcelable(ri) = &items[0] else {
        panic!("ResolveInfo expected");
    };
    let component = component_of(ri);
    assert_eq!(component.class(), Some("android.content.pm.ServiceInfo"));
    assert_eq!(
        component.field(0).and_then(Value::as_str),
        Some("dev.acos.fixtures.gmsprobe.EchoService")
    );
    assert_eq!(component.field(1).and_then(Value::as_str), Some(OWN));

    // The component union survives the wire: marker 2 + ServiceInfo.
    let mut parcel = raydo_parcel::Parcel::new();
    parcelable::write_payload(&mut parcel, ri).expect("service ResolveInfo encodes");
    parcel.set_data_position(0);
    let decoded =
        parcelable::read_payload("android.content.pm.ResolveInfo", &mut parcel).expect("decodes");
    assert_eq!(
        component_of(&decoded).class(),
        Some("android.content.pm.ServiceInfo")
    );

    let one = call(&mut pms, "resolveService", &query_args(&echo, OWN));
    let Value::TypedObject(ri) = &one[0] else {
        panic!(
            "resolveService must find the declared service: {:?}",
            one[0]
        );
    };
    assert_eq!(
        component_of(ri).field(0).and_then(Value::as_str),
        Some("dev.acos.fixtures.gmsprobe.EchoService")
    );

    let ping = format!("{OWN}.PING");
    let receivers = call(&mut pms, "queryIntentReceivers", &query_args(&ping, OWN));
    let items = slice_items(&receivers[0]);
    assert_eq!(items.len(), 1);
    let Value::Parcelable(ri) = &items[0] else {
        panic!("ResolveInfo expected");
    };
    let component = component_of(ri);
    assert_eq!(component.class(), Some("android.content.pm.ActivityInfo"));
    assert_eq!(
        component.field(0).and_then(Value::as_str),
        Some("dev.acos.fixtures.gmsprobe.PingReceiver")
    );

    // A different action under the same package does not match.
    let none = call(
        &mut pms,
        "queryIntentServices",
        &query_args(&format!("{OWN}.NOPE"), OWN),
    );
    assert!(slice_items(&none[0]).is_empty());

    // Matching queries are not GMS probes; the non-matching one named no GMS name.
    assert_eq!(prompts.lock().unwrap().gms_probes().total, 0);
}

#[test]
fn check_signatures_is_unknown_for_a_missing_package_and_match_for_itself() {
    let (mut pms, prompts) = session();
    let check = |pms: &mut PmsService, a: &str, b: &str| {
        let reply = call(
            pms,
            "checkSignatures",
            &[
                Value::Str(Some(a.to_string())),
                Value::Str(Some(b.to_string())),
                Value::Int(0),
            ],
        );
        reply[0].as_int().expect("an int")
    };
    assert_eq!(check(&mut pms, OWN, GMS), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(check(&mut pms, GMS, OWN), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(
        check(&mut pms, "no.such.pkg", OWN),
        SIGNATURE_UNKNOWN_PACKAGE
    );
    assert_eq!(check(&mut pms, OWN, ""), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(check(&mut pms, OWN, OWN), SIGNATURE_MATCH);
    assert_eq!(
        prompts.lock().unwrap().gms_probes().total,
        2,
        "two GMS probes"
    );
}

#[test]
fn compare_signatures_follows_compare_signature_arrays() {
    let a = vec![vec![1u8, 2, 3]];
    let b = vec![vec![9u8, 9]];
    let none: Vec<Vec<u8>> = Vec::new();
    assert_eq!(compare_signatures(&a, &a), SIGNATURE_MATCH);
    assert_eq!(compare_signatures(&a, &b), SIGNATURE_NO_MATCH);
    assert_eq!(compare_signatures(&none, &none), SIGNATURE_NEITHER_SIGNED);
    assert_eq!(compare_signatures(&none, &a), SIGNATURE_FIRST_NOT_SIGNED);
    assert_eq!(compare_signatures(&a, &none), SIGNATURE_SECOND_NOT_SIGNED);
    let ab = vec![vec![1u8, 2, 3], vec![9u8, 9]];
    let ba = vec![vec![9u8, 9], vec![1u8, 2, 3]];
    assert_eq!(
        compare_signatures(&ab, &ba),
        SIGNATURE_MATCH,
        "a set, not a sequence"
    );
    assert_eq!(
        compare_signatures(&ab, &a),
        SIGNATURE_NO_MATCH,
        "length differs"
    );
}

#[test]
fn get_installed_packages_lists_this_session_and_no_gms() {
    let (mut pms, prompts) = session();
    let reply = call(
        &mut pms,
        "getInstalledPackages",
        &[Value::Long(0), Value::Int(0)],
    );
    let names: Vec<String> = slice_items(&reply[0])
        .iter()
        .map(|item| {
            let Value::Parcelable(info) = item else {
                panic!("PackageInfo expected");
            };
            assert_eq!(info.class(), Some("android.content.pm.PackageInfo"));
            info.field(0).and_then(Value::as_str).unwrap().to_string()
        })
        .collect();
    assert_eq!(names, [OWN, "android"]);
    assert_eq!(
        prompts.lock().unwrap().gms_probes().total,
        0,
        "listing is not a probe"
    );
}

#[test]
fn signing_info_follows_the_flag_and_matches_the_legacy_signatures() {
    let (mut pms, _) = session();
    let own = |pms: &mut PmsService, flags: i64| {
        let reply = call(
            pms,
            "getPackageInfo",
            &[
                Value::Str(Some(OWN.into())),
                Value::Long(flags),
                Value::Int(0),
            ],
        );
        let Value::TypedObject(info) = &reply[0] else {
            panic!("PackageInfo expected");
        };
        info.clone()
    };

    // Without the flag `signingInfo` is absent (field 38), exactly as AOSP leaves it.
    let plain = own(&mut pms, 0);
    assert!(matches!(
        plain.field(38),
        Some(Value::Cond { present: false, .. })
    ));

    let flagged = own(&mut pms, GET_SIGNING_CERTIFICATES);
    let Some(Value::Cond {
        present: true,
        values,
    }) = flagged.field(38)
    else {
        panic!(
            "signingInfo must be present under GET_SIGNING_CERTIFICATES: {:?}",
            flagged.field(38)
        );
    };
    let Some(Value::Parcelable(signing_info)) = values.first() else {
        panic!("SigningInfo body missing");
    };
    assert_eq!(signing_info.class(), Some("android.content.pm.SigningInfo"));
    let Some(Value::Parcelable(details)) = signing_info.field(0) else {
        panic!("SigningDetails missing");
    };
    assert_eq!(details.field(0), Some(&Value::Bool(false)), "not UNKNOWN");
    let Some(Value::List(Some(signers))) = details.field(1) else {
        panic!("signer array missing");
    };
    let Some(Value::List(Some(legacy))) = flagged.field(21) else {
        panic!("legacy signatures missing");
    };
    assert_eq!(signers.len(), 1, "the fixture is signed by one signer");
    assert_eq!(
        signers, legacy,
        "signingInfo and signatures describe one certificate set"
    );
    let scheme = details.field(2).and_then(Value::as_int).expect("scheme");
    assert!(
        (1..=3).contains(&scheme),
        "a detected signature scheme: {scheme}"
    );

    // The whole PackageInfo (including the new SigningInfo branch) round-trips the wire.
    let mut parcel = raydo_parcel::Parcel::new();
    parcelable::write_payload(&mut parcel, &flagged).expect("PackageInfo encodes");
    parcel.set_data_position(0);
    let decoded = parcelable::read_payload("android.content.pm.PackageInfo", &mut parcel)
        .expect("PackageInfo decodes");
    assert!(matches!(
        decoded.field(38),
        Some(Value::Cond { present: true, .. })
    ));
}

#[test]
fn name_not_found_probes_of_gms_are_counted() {
    let (mut pms, prompts) = session();
    for (method, args) in [
        (
            "getPackageInfo",
            vec![Value::Str(Some(GMS.into())), Value::Long(0), Value::Int(0)],
        ),
        (
            "getApplicationInfo",
            vec![
                Value::Str(Some("com.android.vending".into())),
                Value::Long(0),
                Value::Int(0),
            ],
        ),
        (
            "getPackageInfo",
            vec![
                Value::Str(Some("com.example.other".into())),
                Value::Long(0),
                Value::Int(0),
            ],
        ),
    ] {
        let reply = call(&mut pms, method, &args);
        assert_eq!(
            reply[0],
            Value::TypedObject(Parcelable::Null),
            "null -> NameNotFoundException"
        );
    }
    let guard = prompts.lock().unwrap();
    assert_eq!(
        guard.gms_probes().total,
        2,
        "only the two GMS names are probes"
    );
    assert_eq!(guard.gms_probes().packages.get(GMS), Some(&1));
    assert_eq!(
        guard.gms_probes().packages.get("com.android.vending"),
        Some(&1)
    );
}

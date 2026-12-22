//! App-defined `Parcelable` and `Serializable` extras are carried as opaque
//! bytes, the way `system_server` carries a lazy `Bundle` value.
//!
//! The wire bodies are assembled by hand in the layout of AOSP android-14
//! `Parcel.writeValue` (`Parcel.java:2458-2481`): the tag, the byte length of
//! everything after it, then the class name and the payload. No ACOS writer
//! takes part in the input, so a writer that changes a byte fails here.

use acos_parcel::{BinderId, Parcel};
use acos_services::ams::{
    self, AmsState, BroadcastSender, DeclaredComponent, Extra, IntentFacts, ManifestDb,
    PackageRecord, START_SUCCESS,
};
use acos_services::atms::AtmsState;
use acos_services::client_transaction as ctx;
use acos_services::parcelable::{self, val, INTENT_CLASS};
use acos_services::pending_intent::{FillIn, FLAG_MUTABLE, TYPE_ACTIVITY};
use acos_services::value::{DynamicValue, Parcelable, Value};
use acos_services::{codec, ServiceError};

const ATMS: &str = "android.app.IActivityTaskManager";
const PACKAGE: &str = "dev.acos.fixtures.opaqueextras";
const TARGET: &str = "dev.acos.fixtures.opaqueextras.TargetActivity";
const ENUM_CLASS: &str = "dev.acos.fixtures.opaqueextras.Choice";
const NESTED_CLASS: &str = "dev.acos.fixtures.opaqueextras.Args";

fn value(tag: i32, body: impl FnOnce(&mut Parcel)) -> Vec<u8> {
    let mut inner = Parcel::new();
    body(&mut inner);
    let inner = inner.marshall();
    let mut out = Parcel::new();
    out.write_int32(tag);
    out.write_int32(inner.len() as i32);
    out.write_raw_bytes(&inner);
    out.marshall()
}

/// A Parcelable enum: `dest.writeString(name())`.
fn enum_value() -> Vec<u8> {
    value(val::PARCELABLE, |p| {
        p.write_string16(ENUM_CLASS).unwrap();
        p.write_string16("SECOND").unwrap();
    })
}

/// A Parcelable with booleans, a string and a `writeParcelable` child.
fn nested_value() -> Vec<u8> {
    value(val::PARCELABLE, |p| {
        p.write_string16(NESTED_CLASS).unwrap();
        p.write_int32(1);
        p.write_int32(0);
        p.write_string16("odd").unwrap();
        p.write_string16(ENUM_CLASS).unwrap();
        p.write_string16("FIRST").unwrap();
    })
}

/// `writeSerializable`: the class name, then a byte array whose length is not a
/// multiple of four, so the body ends in padding.
fn serializable_value() -> Vec<u8> {
    value(val::SERIALIZABLE, |p| {
        p.write_string16("dev.acos.fixtures.opaqueextras.Note").unwrap();
        p.write_byte_array(Some(&[0xac, 0xed, 0x00, 0x05, 0x73, 0x72, 0x01]))
            .unwrap();
    })
}

/// A `VAL_LIST` of one app Parcelable (`putParcelableArrayListExtra`).
fn list_value() -> Vec<u8> {
    value(val::LIST, |p| {
        p.write_int32(1);
        p.write_raw_bytes(&enum_value());
    })
}

/// One key per value; the keys ascend by `String.hashCode`, as `ArrayMap` does.
fn entries() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a", enum_value()),
        ("b", nested_value()),
        ("c", serializable_value()),
        ("d", list_value()),
        ("e", value_null()),
    ]
}

fn value_null() -> Vec<u8> {
    val::NULL.to_le_bytes().to_vec()
}

fn bundle_wire(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut payload = Parcel::new();
    payload.write_int32(entries.len() as i32);
    for (key, value) in entries {
        payload.write_string16(key).unwrap();
        payload.write_raw_bytes(value);
    }
    let payload = payload.marshall();
    let mut out = Parcel::new();
    out.write_int32(payload.len() as i32);
    out.write_int32(parcelable::BUNDLE_MAGIC as i32);
    out.write_raw_bytes(&payload);
    out.marshall()
}

fn rewound(bytes: &[u8]) -> Parcel {
    let mut parcel = Parcel::new();
    parcel.unmarshall(bytes);
    parcel.set_data_position(0);
    parcel
}

/// The intent `system_server` would hold after it read the caller's request.
fn received_intent(action: &str) -> IntentFacts {
    let extras = parcelable::read_bundle(&mut rewound(&bundle_wire(&entries())))
        .expect("the extras decode without the app's classes")
        .expect("a bundle");
    let mut base = IntentFacts::explicit(PACKAGE, TARGET);
    base.action = Some(action.into());
    let mut intent = base.to_parcelable();
    let Parcelable::Ordered { values, .. } = &mut intent else {
        panic!("an Intent is ordered");
    };
    values[parcelable::INTENT_EXTRAS] = Value::Bundle(Some(extras));
    IntentFacts::from_parcelable(&intent)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn assert_delivers_the_extras(path: &str, bytes: &[u8]) {
    assert!(
        contains(bytes, &bundle_wire(&entries())),
        "{path} must deliver the caller's extras byte for byte"
    );
}

fn manifests() -> ManifestDb {
    let mut db = ManifestDb::new();
    db.packages.push(PackageRecord {
        package: PACKAGE.into(),
        uid: 10_200,
        activities: vec![DeclaredComponent {
            package: PACKAGE.into(),
            class: TARGET.into(),
            exported: true,
            launch_mode: 0,
            filters: vec![],
            permission: None,
        }],
        services: vec![],
        receivers: vec![],
        providers: vec![],
        disabled: Default::default(),
        target_sdk: None,
    });
    db
}

fn atms() -> AtmsState {
    let mut atms = AtmsState::new();
    atms.ams.manifests = manifests();
    atms.process_started(1, PACKAGE, 10_200, 0);
    atms.attach_application_for(1, 0x1000, 7, PACKAGE);
    atms.process_mut(1).expect("process").attached = true;
    atms
}

#[test]
fn unknown_values_round_trip_byte_for_byte() {
    for (key, wire) in entries() {
        let mut input = rewound(&wire);
        let decoded = parcelable::read_dynamic(&mut input).expect(key);
        assert_eq!(input.data_avail(), 0, "`{key}` consumes its whole body");
        let mut output = Parcel::new();
        parcelable::write_dynamic(&mut output, &decoded).expect(key);
        assert_eq!(output.marshall(), wire, "`{key}`");
    }
    let decoded = parcelable::read_dynamic(&mut rewound(&enum_value())).unwrap();
    assert!(
        matches!(&decoded, DynamicValue::Parcelable(Parcelable::Opaque { class, .. }) if class == ENUM_CLASS),
        "{decoded:?}"
    );
}

#[test]
fn a_body_with_a_binder_or_a_descriptor_is_refused() {
    let fd = acos_parcel::ParcelFd::memfd("opaque-extras").expect("memfd");
    for tag in [val::PARCELABLE, val::SERIALIZABLE] {
        for with_fd in [false, true] {
            let mut parcel = Parcel::new();
            parcel.write_int32(tag);
            parcel.write_int32(0);
            let start = parcel.data_size();
            parcel.write_string16(ENUM_CLASS).unwrap();
            if with_fd {
                parcel.write_file_descriptor(fd.as_fd()).unwrap();
            } else {
                parcel.write_strong_binder(BinderId(31));
            }
            let end = parcel.data_size();
            parcel.set_data_position(4);
            parcel.write_int32((end - start) as i32);
            parcel.set_data_position(0);
            let error = parcelable::read_dynamic(&mut parcel).expect_err("objects need translation");
            assert!(
                matches!(error, ServiceError::UnsupportedParcelable { .. }),
                "tag {tag} fd {with_fd}: {error:?}"
            );
            assert!(error.to_string().contains("binder or a file descriptor"));
        }
    }
}

#[test]
fn an_object_after_the_body_does_not_refuse_it() {
    let mut parcel = Parcel::new();
    parcel.write_raw_bytes(&enum_value());
    parcel.write_strong_binder(BinderId(31));
    parcel.set_data_position(0);
    parcelable::read_dynamic(&mut parcel).expect("the binder belongs to the next value");
    assert_eq!(parcel.read_strong_binder().unwrap(), Some(BinderId(31)));
}

#[test]
fn a_length_beyond_the_parcel_is_refused() {
    for mut wire in [enum_value(), serializable_value()] {
        let declared = i32::from_le_bytes(wire[4..8].try_into().unwrap());
        wire[4..8].copy_from_slice(&(declared + 4).to_le_bytes());
        let error = parcelable::read_dynamic(&mut rewound(&wire)).expect_err("too long");
        assert!(matches!(error, ServiceError::BadReply { .. }), "{error:?}");
        assert!(error.to_string().contains("exceeds"), "{error}");
    }
}

#[test]
fn a_known_codec_with_a_wrong_length_never_becomes_opaque() {
    let point = value(val::PARCELABLE, |p| {
        p.write_string16("android.graphics.Point").unwrap();
        p.write_int32(3);
        p.write_int32(4);
        p.write_int32(5);
    });
    let error = parcelable::read_dynamic(&mut rewound(&point)).expect_err("a trailing word");
    assert!(matches!(error, ServiceError::BadReply { .. }), "{error:?}");
    assert!(error.to_string().contains("android.graphics.Point"), "{error}");
}

#[test]
fn start_activity_delivers_the_extras_from_the_wire_request() {
    let method = acos_aidl::lookup_by_name(ATMS, "startActivity").expect("the image's table");
    let mut parcel = Parcel::new();
    parcel.write_strong_binder_opt(Some(BinderId(0x4000)));
    parcel.write_string16(PACKAGE).unwrap();
    parcel.write_string16_opt(None).unwrap();
    parcel.write_int32(1);
    parcelable::write_intent(&mut parcel, &received_intent("start").to_parcelable()).unwrap();
    parcel.write_string16_opt(None).unwrap();
    parcel.write_strong_binder_opt(None);
    parcel.write_string16_opt(None).unwrap();
    parcel.write_int32(7);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int32(0);
    assert_delivers_the_extras("the request itself", &parcel.marshall());
    parcel.set_data_position(0);
    let args = codec::read_args(&mut parcel, &method.args, ATMS, "startActivity")
        .expect("the request decodes");

    let mut state = AmsState::new();
    state.manifests = manifests();
    let reply = ams::dispatch(&mut state, ATMS, method, &args)
        .expect("startActivity is served")
        .expect("an ATMS method");
    assert_eq!(reply.reply, vec![Value::Int(START_SUCCESS)]);
    let launch = &state.take_pending_launches()[0];
    assert_eq!(launch.request_code, 7);
    let delivered = ctx::intent(&launch.intent).expect("every extra has a value");
    assert_delivers_the_extras("startActivity", &ctx::encode(&delivered).unwrap());
}

#[test]
fn on_new_intent_and_activity_results_deliver_the_extras() {
    const FLAG_ACTIVITY_SINGLE_TOP: i32 = 0x2000_0000;
    const TOKEN: u64 = 0x4_0000_004d;
    let mut atms = atms();
    atms.ams
        .start_activity(&IntentFacts::explicit(PACKAGE, TARGET), 0, 0, -1)
        .expect("first start");
    let placeholder = atms.ams.pending_launches[0].token;
    atms.ams.take_launch(placeholder);
    atms.ams.bind_launch_token(placeholder, TOKEN);
    atms.ensure_activity(TOKEN, TARGET);
    atms.activity_resumed(TOKEN, true).expect("resumed");
    let mut again = received_intent("again");
    again.flags = FLAG_ACTIVITY_SINGLE_TOP;
    atms.ams
        .start_activity(&again, 0, 0, -1)
        .expect("singleTop start");
    let transaction = atms.take_new_intent_for_tag(1).expect("a NewIntentItem");
    assert_delivers_the_extras("onNewIntent", &ctx::encode(&transaction).unwrap());

    let data = ctx::intent(&received_intent("result")).expect("the result data encodes");
    let result = ctx::activity_result_item(vec![ctx::result_info(None, 7, -1, Some(data))]);
    assert_delivers_the_extras("onActivityResult", &ctx::encode(&result).unwrap());
}

#[test]
fn a_pending_intent_delivers_stored_updated_and_fill_in_extras() {
    let received = received_intent("fill");
    let extras = parcelable::read_bundle(&mut rewound(&bundle_wire(&entries())))
        .unwrap()
        .unwrap();
    let plain = IntentFacts::explicit(PACKAGE, TARGET);
    let cases = [
        ("the stored intent", received.clone(), None, FillIn::None),
        ("the updated extras", plain.clone(), Some(extras), FillIn::None),
        ("the fill-in", plain, None, FillIn::Intent(&received)),
    ];
    for (path, stored, updated, fill_in) in cases {
        let mut atms = atms();
        atms.ams.intent_senders.bind_nodes(vec![500]);
        let binder = atms
            .ams
            .intent_senders
            .get_intent_sender(
                TYPE_ACTIVITY,
                PACKAGE,
                0,
                FLAG_MUTABLE,
                vec![stored],
                vec![None],
                updated,
                BroadcastSender::system(),
            )
            .expect(path)
            .expect(path);
        let evidence = atms
            .ams
            .send_pending_intent_with_fill_in(binder, 0, fill_in)
            .expect(path);
        assert_eq!(evidence.outcome, Ok(START_SUCCESS), "{path}");
        let launch = &atms.ams.pending_launches[0];
        let delivered = ctx::intent(&launch.intent).expect(path);
        assert_delivers_the_extras(path, &ctx::encode(&delivered).unwrap());
    }
}

#[test]
fn a_broadcast_delivers_the_extras() {
    let mut atms = atms();
    atms.ams
        .register_receiver(0x77, PACKAGE, vec!["ping".into()], vec![], 0);
    let mut intent = received_intent("ping");
    intent.component = None;
    atms.ams
        .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
        .expect("broadcast");
    let delivery = atms.ams.pending_receivers[0]
        .receiver_delivery()
        .expect("performReceive encodes");
    assert_delivers_the_extras("performReceive", &delivery.data.marshall());
}

#[test]
fn an_extra_that_holds_a_binder_is_not_claimed_as_deliverable() {
    let mut bundle = acos_services::Bundle::new();
    bundle.put("binder", Value::Binder(Some(BinderId(31))));
    bundle.put(
        "list",
        Value::List(Some(vec![Value::Binder(Some(BinderId(31)))])),
    );
    let mut intent = IntentFacts::default().to_parcelable();
    let Parcelable::Ordered { class, values } = &mut intent else {
        panic!("an Intent is ordered");
    };
    assert_eq!(class, INTENT_CLASS);
    values[parcelable::INTENT_EXTRAS] = Value::Bundle(Some(bundle));
    let facts = IntentFacts::from_parcelable(&intent);
    assert_eq!(facts.extras.get("binder"), Some(&Extra::Present));
    assert_eq!(facts.extras.get("list"), Some(&Extra::Present));
    ctx::intent(&facts).expect_err("a launch without the binder would be a false delivery");

    let mut merged = IntentFacts::explicit(PACKAGE, TARGET);
    merged.fill_in(&facts, 0);
    ctx::intent(&merged).expect_err("a fill-in must not turn the missing value into null");
}

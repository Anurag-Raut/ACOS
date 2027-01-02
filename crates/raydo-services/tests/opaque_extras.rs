//! App-defined `Parcelable` and `Serializable` extras are carried as opaque
//! bytes, the way `system_server` carries a lazy `Bundle` value.
//!
//! The wire bodies are assembled by hand in the layout of AOSP android-14
//! `Parcel.writeValue` (`Parcel.java:2458-2481`): the tag, the byte length of
//! everything after it, then the class name and the payload. No Raydo writer
//! takes part in the input, so a writer that changes a byte fails here.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::ams::{
    self, AmsState, BroadcastSender, DeclaredComponent, Extra, IntentFacts, ManifestDb,
    PackageRecord, START_SUCCESS,
};
use raydo_services::atms::AtmsState;
use raydo_services::client_transaction as ctx;
use raydo_services::host::PendingDelivery;
use raydo_services::parcelable::{self, val, INTENT_CLASS};
use raydo_services::pending_intent::{FillIn, FLAG_MUTABLE, FLAG_UPDATE_CURRENT, TYPE_ACTIVITY};
use raydo_services::pms::{AppInfo, ServiceInfo};
use raydo_services::service_bind::HostServices;
use raydo_services::service_start::ProcessHandle;
use raydo_services::value::{DynamicValue, Parcelable, Value};
use raydo_services::{codec, ServiceError};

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

/// A value without a length word: the tag, then the body.
fn plain_value(tag: i32, body: impl FnOnce(&mut Parcel)) -> Vec<u8> {
    let mut out = Parcel::new();
    out.write_int32(tag);
    body(&mut out);
    out.marshall()
}

/// A `Parcelable[]` of one app element and one null (`writeParcelableArray`).
fn app_array_value() -> Vec<u8> {
    value(val::PARCELABLEARRAY, |p| {
        p.write_int32(2);
        p.write_string16(ENUM_CLASS).unwrap();
        p.write_string16("SECOND").unwrap();
        p.write_string16_opt(None).unwrap();
    })
}

/// A `Parcelable[]` whose class has a codec.
fn point_array_value() -> Vec<u8> {
    value(val::PARCELABLEARRAY, |p| {
        p.write_int32(3);
        for (x, y) in [(3, 4), (5, 6)] {
            p.write_string16("android.graphics.Point").unwrap();
            p.write_int32(x);
            p.write_int32(y);
        }
        p.write_string16_opt(None).unwrap();
    })
}

/// A list of lists: every nested value carries its own tag and length.
fn nested_list_value() -> Vec<u8> {
    value(val::LIST, |p| {
        p.write_int32(3);
        p.write_raw_bytes(&list_value());
        p.write_raw_bytes(&plain_value(val::SHORT, |p| p.write_int32(-7)));
        p.write_raw_bytes(&value_null());
    })
}

/// One key per value; the keys ascend by `String.hashCode`, as `ArrayMap` does.
fn entries() -> Vec<(&'static str, Vec<u8>)> {
    let ints = |tag, items: &[i32]| {
        plain_value(tag, |p| {
            p.write_int32(items.len() as i32);
            items.iter().for_each(|item| p.write_int32(*item));
        })
    };
    vec![
        ("a", enum_value()),
        ("b", nested_value()),
        ("c", serializable_value()),
        ("d", list_value()),
        ("e", value_null()),
        ("f", plain_value(val::BYTE, |p| p.write_int32(-2))),
        ("g", plain_value(val::SHORT, |p| p.write_int32(-300))),
        ("h", plain_value(val::CHAR, |p| p.write_int32(0x20ac))),
        ("i", plain_value(val::LONG, |p| p.write_int64(5_000_000_000))),
        ("j", plain_value(val::FLOAT, |p| p.write_int32(1.5_f32.to_bits() as i32))),
        ("k", plain_value(val::DOUBLE, |p| p.write_int64(2.5_f64.to_bits() as i64))),
        ("l", plain_value(val::BOOLEAN, |p| p.write_int32(1))),
        (
            "m",
            plain_value(val::BYTEARRAY, |p| p.write_byte_array(Some(&[1, 2, 3])).unwrap()),
        ),
        ("n", ints(val::BOOLEANARRAY, &[1, 0, 1])),
        ("o", ints(val::SHORTARRAY, &[7, -7])),
        ("p", ints(val::CHARARRAY, &[0x41, 0x20ac])),
        (
            "q",
            plain_value(val::LONGARRAY, |p| {
                p.write_int32(2);
                p.write_int64(5_000_000_000);
                p.write_int64(-1);
            }),
        ),
        (
            "r",
            ints(val::FLOATARRAY, &[1.5_f32.to_bits() as i32, (-0.0_f32).to_bits() as i32]),
        ),
        (
            "s",
            plain_value(val::DOUBLEARRAY, |p| {
                p.write_int32(1);
                p.write_int64(2.5_f64.to_bits() as i64);
            }),
        ),
        (
            "t",
            plain_value(val::CHARSEQUENCEARRAY, |p| {
                p.write_int32(2);
                p.write_int32(1);
                p.write_string8("plain").unwrap();
                p.write_int32(1);
                p.write_string8_opt(None).unwrap();
            }),
        ),
        (
            "u",
            plain_value(val::STRINGARRAY, |p| {
                p.write_int32(2);
                p.write_string16("one").unwrap();
                p.write_string16_opt(None).unwrap();
            }),
        ),
        ("v", app_array_value()),
        ("w", point_array_value()),
        ("x", nested_list_value()),
        (
            "y",
            plain_value(val::PERSISTABLEBUNDLE, |p| {
                p.write_raw_bytes(&bundle_wire(&[(
                    "k",
                    plain_value(val::INTEGER, |p| p.write_int32(1)),
                )]));
            }),
        ),
        (
            "z",
            plain_value(val::SIZEF, |p| {
                p.write_int32(1.5_f32.to_bits() as i32);
                p.write_int32(2.5_f32.to_bits() as i32);
            }),
        ),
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
        component_attribution_tags: Default::default(),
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
        component_splits: Default::default(),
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
    let fd = raydo_parcel::ParcelFd::memfd("opaque-extras").expect("memfd");
    for tag in [val::PARCELABLE, val::SERIALIZABLE, val::PARCELABLEARRAY] {
        for with_fd in [false, true] {
            let mut parcel = Parcel::new();
            parcel.write_int32(tag);
            parcel.write_int32(0);
            let start = parcel.data_size();
            if tag == val::PARCELABLEARRAY {
                parcel.write_int32(1);
            }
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
    for mut wire in [enum_value(), serializable_value(), app_array_value()] {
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
    let method = raydo_aidl::lookup_by_name(ATMS, "startActivity").expect("the image's table");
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
    let mut plain = IntentFacts::explicit(PACKAGE, TARGET);
    plain.action = received.action.clone();
    let cases = [
        ("the stored intent", received.clone(), None, FillIn::None),
        ("the updated extras", plain.clone(), Some(received.clone()), FillIn::None),
        ("the fill-in", plain, None, FillIn::Intent(&received)),
    ];
    for (path, stored, updated, fill_in) in cases {
        let mut atms = atms();
        atms.ams.intent_senders.bind_nodes(vec![500]);
        let mut get = |flags, intent| {
            atms.ams
                .intent_senders
                .get_intent_sender(
                    TYPE_ACTIVITY,
                    PACKAGE,
                    0,
                    FLAG_MUTABLE | flags,
                    vec![intent],
                    vec![None],
                    None,
                    BroadcastSender::system(),
                )
                .expect(path)
                .expect(path)
        };
        let binder = get(0, stored);
        if let Some(updated) = updated {
            assert_eq!(get(FLAG_UPDATE_CURRENT, updated), binder, "{path}");
        }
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
fn a_styled_element_and_an_impossible_count_are_refused() {
    let styled = plain_value(val::CHARSEQUENCEARRAY, |p| {
        p.write_int32(1);
        p.write_int32(0);
        p.write_string8("styled").unwrap();
        p.write_int32(30);
    });
    let error = parcelable::read_dynamic(&mut rewound(&styled)).expect_err("spans have no length");
    assert!(matches!(error, ServiceError::UnsupportedParcelable { .. }), "{error:?}");
    for tag in [val::FLOATARRAY, val::DOUBLEARRAY, val::LONGARRAY, val::CHARSEQUENCEARRAY] {
        let wire = plain_value(tag, |p| p.write_int32(i32::MAX));
        parcelable::read_dynamic(&mut rewound(&wire)).expect_err("the count passes the parcel");
    }
}

/// An intent with a raw binder and a list that holds one, as the codec reads it.
fn binder_intent() -> IntentFacts {
    let mut bundle = raydo_services::Bundle::new();
    bundle.put("binder", Value::Binder(Some(BinderId(31))));
    bundle.put(
        "list",
        Value::List(Some(vec![Value::Binder(Some(BinderId(32)))])),
    );
    let mut parcel = Parcel::new();
    parcelable::write_bundle(&mut parcel, Some(&bundle)).unwrap();
    parcel.set_data_position(0);
    let declared = parcel.read_int32().unwrap() as usize;
    assert_eq!(
        declared,
        parcel.data_size() - 8 + 2 * 4,
        "the length counts the stability record of each binder"
    );
    let mut intent = IntentFacts::explicit(PACKAGE, TARGET).to_parcelable();
    let Parcelable::Ordered { class, values } = &mut intent else {
        panic!("an Intent is ordered");
    };
    assert_eq!(class, INTENT_CLASS);
    values[parcelable::INTENT_EXTRAS] = Value::Bundle(Some(bundle));
    IntentFacts::from_parcelable(&intent)
}

fn assert_delivers_the_binders(path: &str, data: &Parcel) {
    let ids: Vec<u64> = data.binder_ids().into_iter().map(|id| id.0).collect();
    assert!(ids.contains(&31) && ids.contains(&32), "{path}: {ids:?}");
}

#[test]
fn raw_binder_extras_are_delivered_by_every_path() {
    let intent = binder_intent();
    let mut launch = Parcel::new();
    parcelable::write_payload(&mut launch, &ctx::intent(&intent).expect("a launch")).unwrap();
    assert_delivers_the_binders("startActivity", &launch);

    let mut atms = atms();
    atms.ams
        .register_receiver(0x77, PACKAGE, vec!["ping".into()], vec![], 0);
    let mut ping = intent.clone();
    ping.component = None;
    ping.action = Some("ping".into());
    atms.ams
        .broadcast(&ping, 0, 0, None, &BroadcastSender::system())
        .expect("broadcast");
    let delivery = atms.ams.pending_receivers[0].receiver_delivery().unwrap();
    assert_delivers_the_binders("performReceive", &delivery.data);

    assert_delivers_the_binders("scheduleServiceArgs", &start(&mut services(), &intent)[1].data);
    assert_delivers_the_binders(
        "scheduleBindService",
        &bind(&mut services(), CLIENT, &intent).unwrap()[1].data,
    );
}

#[test]
fn an_extra_without_a_value_is_refused_by_every_path_and_never_null() {
    let mut intent = IntentFacts::explicit(PACKAGE, TARGET);
    intent.extras.insert("lost".into(), Extra::Present);
    ctx::intent(&intent).expect_err("a launch without the value would be a false delivery");

    let mut merged = IntentFacts::explicit(PACKAGE, TARGET);
    merged.fill_in(&intent, 0);
    ctx::intent(&merged).expect_err("a fill-in must not turn the missing value into null");

    let mut atms = atms();
    atms.ams
        .register_receiver(0x77, PACKAGE, vec!["ping".into()], vec![], 0);
    let mut ping = intent.clone();
    ping.component = None;
    ping.action = Some("ping".into());
    atms.ams
        .broadcast(&ping, 0, 0, None, &BroadcastSender::system())
        .expect("broadcast");
    atms.ams.pending_receivers[0]
        .receiver_delivery()
        .expect_err("performReceive");

    let mut started = services();
    assert!(start(&mut started, &intent).is_empty());
    assert_eq!(started.starts.events()[0].kind, "delivery_failed");
    let mut bound = services();
    let error = bind(&mut bound, CLIENT, &intent).expect_err("scheduleBindService");
    assert!(matches!(error, ServiceError::UnsupportedParcelable { .. }), "{error:?}");
    assert!(bound.services.is_empty());
}

const THREAD: u64 = 0x1000;
const SERVICE_TOKEN: BinderId = BinderId(0x2000);
/// `IServiceConnection` binders of two client processes (tags 2 and 3).
const CLIENT: u64 = (1 << 32) | (2 << 34) | 7;
const OTHER_CLIENT: u64 = (1 << 32) | (3 << 34) | 8;
const PUBLISHED: u64 = 0x3000;

fn services() -> HostServices {
    let mut services = HostServices::new();
    services.enabled = true;
    services
}

fn service_infos() -> (ServiceInfo, AppInfo) {
    (
        ServiceInfo {
            attribution_tags: Default::default(),
            name: TARGET.into(),
            package_name: PACKAGE.into(),
            process_name: PACKAGE.into(),
            permission: String::new(),
            exported: true,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
        },
        AppInfo::hello_views_fallback(std::path::Path::new("/data/app/probe.apk")),
    )
}

fn start(services: &mut HostServices, intent: &IntentFacts) -> Vec<PendingDelivery> {
    let key = format!("{PACKAGE}/{TARGET}");
    services.record_start(PACKAGE, TARGET, intent, false, Some(1));
    services.apply_starts(
        &[ProcessHandle {
            tag: 1,
            package: PACKAGE.into(),
            process_name: PACKAGE.into(),
            thread: THREAD,
        }],
        &[(key.clone(), service_infos())].into(),
        &[(key, SERVICE_TOKEN)].into(),
        std::time::Instant::now(),
    )
}

fn bind(
    services: &mut HostServices,
    connection: u64,
    intent: &IntentFacts,
) -> raydo_services::Result<Vec<PendingDelivery>> {
    let (service, app) = service_infos();
    services.bind(
        &manifests().packages[0].activities[0],
        SERVICE_TOKEN,
        connection,
        intent,
        &service,
        &app,
        Some((1, THREAD)),
        true,
    )
}

fn methods(deliveries: &[PendingDelivery]) -> Vec<&str> {
    deliveries.iter().map(|d| d.method.as_str()).collect()
}

/// The `rebind` argument of a `scheduleBindService` and its Intent.
fn bind_arguments(delivery: &PendingDelivery) -> (IntentFacts, bool) {
    let method = raydo_aidl::lookup_by_name("android.app.IApplicationThread", &delivery.method)
        .expect("the image's table");
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface(&delivery.interface).unwrap();
    let args = codec::read_args(&mut data, &method.args, &delivery.interface, &delivery.method)
        .expect("the delivery decodes");
    (
        IntentFacts::from_parcelable(args[1].as_parcelable().expect("an Intent")),
        args.get(2) == Some(&Value::Bool(true)),
    )
}

#[test]
fn a_started_service_gets_the_extras() {
    let out = start(&mut services(), &received_intent("start"));
    assert_eq!(methods(&out), ["scheduleCreateService", "scheduleServiceArgs"]);
    assert_delivers_the_extras("onStartCommand", &out[1].data.marshall());
}

#[test]
fn a_bound_service_gets_the_whole_first_intent_in_every_callback() {
    let mut services = services();
    let mut first = received_intent("bind");
    first.data = Some("content://probe/1".into());
    first.mime_type = Some("text/plain".into());
    first.categories = vec!["dev.raydo.CATEGORY".into()];
    let out = bind(&mut services, CLIENT, &first).unwrap();
    assert_eq!(methods(&out), ["scheduleCreateService", "scheduleBindService"]);
    assert_delivers_the_extras("onBind", &out[1].data.marshall());
    assert_eq!(bind_arguments(&out[1]), (first.clone(), false));
    let published = services
        .publish_service(SERVICE_TOKEN.0, &first, PUBLISHED)
        .unwrap()
        .unwrap();
    assert_eq!(methods(&published), ["connected"]);

    start(&mut services, &IntentFacts::explicit(PACKAGE, TARGET));
    let (out, gone) = services.unbind(CLIENT);
    assert_eq!(methods(&out), ["scheduleUnbindService"]);
    assert!(gone.is_empty(), "the start keeps the service");
    assert_eq!(bind_arguments(&out[0]).0, first, "onUnbind");
    assert!(services
        .unbind_finished(SERVICE_TOKEN.0, &first)
        .unwrap()
        .is_empty());

    let mut second = first.clone();
    second.extras = [("other".to_string(), Extra::Int(1))].into();
    let out = bind(&mut services, OTHER_CLIENT, &second).unwrap();
    assert_eq!(methods(&out), ["connected", "scheduleBindService"]);
    assert_eq!(
        bind_arguments(&out[1]),
        (first, true),
        "onRebind gets the first Intent; extras do not make a new binding"
    );
}

#[test]
fn a_second_client_shares_a_binding_only_when_the_filter_is_equal() {
    let mut services = services();
    let first = received_intent("bind");
    bind(&mut services, CLIENT, &first).unwrap();
    services
        .publish_service(SERVICE_TOKEN.0, &first, PUBLISHED)
        .unwrap();

    let mut other_extras = first.clone();
    other_extras.extras.clear();
    let out = bind(&mut services, OTHER_CLIENT, &other_extras).unwrap();
    assert_eq!(methods(&out), ["connected"], "onBind does not run again");

    let mut other_action = other_extras.clone();
    other_action.action = Some("other".into());
    let out = bind(&mut services, OTHER_CLIENT, &other_action).unwrap();
    assert_eq!(methods(&out), ["scheduleBindService"]);
    assert_eq!(bind_arguments(&out[0]), (other_action, false));
}

#[test]
fn a_service_whose_on_unbind_returned_false_gets_no_rebind() {
    let mut services = services();
    let first = received_intent("bind");
    bind(&mut services, CLIENT, &first).unwrap();
    services
        .publish_service(SERVICE_TOKEN.0, &first, PUBLISHED)
        .unwrap();
    start(&mut services, &IntentFacts::explicit(PACKAGE, TARGET));
    services.unbind(CLIENT);
    let out = bind(&mut services, OTHER_CLIENT, &first).unwrap();
    assert_eq!(methods(&out), ["connected"]);
}

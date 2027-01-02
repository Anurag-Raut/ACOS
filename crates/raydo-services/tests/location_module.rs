//! The `location` module at the wire: exactly what a framework client sends and
//! exactly what it reads back.
//!
//! Every request here is built the way the AIDL-generated proxy builds it
//! (`ILocationManager.aidl`, `android-14.0.0_r75`), and every reply is read the
//! way the generated stub reads it, so a field-order mistake fails here instead
//! of silently on ART. The end-to-end proof (a real app on ART) is
//! `results/handoff/MODLOC/`.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::host::FireSender;
use raydo_services::module::{ModuleConfig, ModuleRegistry, ModuleSpec, Profile};
use raydo_services::{ServiceError, ServiceHost};
use serde_json::json;

const DESCRIPTOR: &str = "android.location.ILocationManager";
const LISTENER: &str = "android.location.ILocationListener";

fn spec(config: serde_json::Value) -> ModuleSpec {
    let mut spec = ModuleSpec::new("location", Profile::Scripted);
    spec.config = ModuleConfig::from_json("location", &config).expect("config");
    spec
}

/// A host with `core` + the location module attached, and its binder.
fn host_with(config: serde_json::Value) -> (ServiceHost, BinderId) {
    host_with_fire(config, None).0
}

/// The same, with the session's `IIntentSender` path published before the
/// module attaches (a `PendingIntent` registration reads it at `attach`).
fn host_with_fire(
    config: serde_json::Value,
    fire: Option<FireSender>,
) -> ((ServiceHost, BinderId), ModuleRegistry) {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    if let Some(fire) = fire {
        host.set_pending_intent_fire(fire);
    }
    registry
        .attach(
            &mut host,
            "location",
            Profile::Scripted,
            &spec(config).config,
        )
        .expect("location attaches");
    let binder = host
        .check_service("location")
        .expect("lookup is infallible")
        .expect("location must resolve");
    ((host, binder), registry)
}

fn transact(
    host: &mut ServiceHost,
    binder: BinderId,
    code: u32,
    fill: impl FnOnce(&mut Parcel),
) -> Result<Parcel, ServiceError> {
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    fill(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    Ok(reply)
}

fn write_last_location_request(data: &mut Parcel) {
    data.write_string16("gps").expect("provider");
    // AIDL parcelable argument: int32 presence word (writeTypedObject), then
    // LastLocationRequest's three booleans.
    data.write_int32(1);
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.locationprobe")
        .expect("package");
    data.write_string16_opt(None).expect("attribution tag");
}

/// `android.location.GeocoderParams` the way the image's `Geocoder` writes it:
/// presence word, uid, package String8, attribution String8, locale
/// language/country/variant String8.
fn write_geocoder_params(data: &mut Parcel) {
    data.write_int32(1); // parcelable presence
    data.write_int32(10000); // uid
    data.write_string8("dev.acos.fixtures.locationprobe")
        .expect("package");
    data.write_string8_opt(None).expect("tag");
    data.write_string8("en").expect("language");
    data.write_string8("US").expect("country");
    data.write_string8("").expect("variant");
}

/// One `LocationRequest` argument the way the generated proxy writes it:
/// presence word, then the parcelable body.
fn write_location_request(data: &mut Parcel, provider: &str) {
    data.write_int32(1);
    data.write_string16(provider).expect("request provider");
    data.write_int64(1000);
    data.write_int32(0);
    data.write_int64(0);
    data.write_int64(0);
    data.write_int32(i32::MAX);
    data.write_int64(0);
    data.write_float(0.0);
    data.write_int64(0);
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
}

/// The `Location` fields in `Location.writeToParcel` order.
fn read_location(reply: &mut Parcel) -> (String, i32, f64, f64, f32) {
    let provider = reply.read_string8().expect("provider").expect("provider");
    let mask = reply.read_int32().expect("mask");
    let _time = reply.read_int64().expect("time");
    let _elapsed = reply.read_int64().expect("elapsed");
    let latitude = reply.read_double().expect("lat");
    let longitude = reply.read_double().expect("lng");
    if mask & 1 != 0 {
        let _altitude = reply.read_double().expect("altitude");
    }
    if mask & 2 != 0 {
        let _speed = reply.read_float().expect("speed");
    }
    if mask & 4 != 0 {
        let _bearing = reply.read_float().expect("bearing");
    }
    let accuracy = reply.read_float().expect("accuracy");
    assert_eq!(reply.read_int32().expect("extras"), -1, "null Bundle");
    (provider, mask, latitude, longitude, accuracy)
}

#[test]
fn get_last_known_location_writes_the_location_parcel_layout() {
    let (mut host, binder) = host_with(json!({
        "initial": {"lat": 37.4220, "lng": -122.0841, "accuracy": 4.0,
                    "altitude": 12.5, "provider": "gps"}
    }));
    let mut reply = transact(&mut host, binder, 1, write_last_location_request).expect("reply");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    let (provider, mask, latitude, longitude, accuracy) = read_location(&mut reply);
    assert_eq!(provider, "gps");
    assert_eq!(mask & 8, 8, "accuracy is always present");
    assert_eq!(mask & 1, 1, "altitude was scripted");
    assert_eq!(latitude, 37.4220);
    assert_eq!(longitude, -122.0841);
    assert_eq!(accuracy, 4.0);
}

#[test]
fn a_coarse_grant_gets_a_coarsened_fix_and_a_missing_grant_gets_a_security_exception() {
    let (mut host, binder) = host_with(json!({
        "permissions": "coarse",
        "initial": {"lat": 37.4220, "lng": -122.0841, "accuracy": 4.0, "bearing": 90.0}
    }));
    let mut reply = transact(&mut host, binder, 1, write_last_location_request).expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    let (_provider, mask, latitude, longitude, accuracy) = read_location(&mut reply);
    assert_eq!(mask & 4, 0, "a coarse fix carries no bearing");
    assert!(accuracy >= 200.0, "coarse accuracy floor, got {accuracy}");
    assert!((latitude - 37.4220).abs() < 0.01);
    assert!((longitude + 122.0841).abs() < 0.02);

    let (mut host, binder) = host_with(json!({"permissions": "none"}));
    let error = transact(&mut host, binder, 1, write_last_location_request)
        .expect_err("no location grant must throw");
    match &error {
        ServiceError::Android { code, message } => {
            assert_eq!(
                *code, -1,
                "Parcel.EX_SECURITY is java.lang.SecurityException"
            );
            assert!(
                message.contains("ACCESS_FINE_LOCATION"),
                "the message must name the permission, got {message}"
            );
        }
        other => panic!("expected a SecurityException, got {other:?}"),
    }
    assert_eq!(error.exception_code(), -1);
}

#[test]
fn an_unknown_provider_is_a_null_location_and_provider_queries_follow_the_setting() {
    let (mut host, binder) = host_with(json!({}));
    let reply = transact(&mut host, binder, 1, |data| {
        data.write_string16("nonesuch").expect("provider");
        data.write_int32(1); // LastLocationRequest presence
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_string16("p").expect("package");
        data.write_string16_opt(None).expect("tag");
    })
    .expect_err("an unknown provider is an IllegalArgumentException");
    assert_eq!(reply.exception_code(), -3);

    // `hasProvider` = 36.
    for (provider, expected) in [("gps", 1), ("passive", 1), ("nonesuch", 0)] {
        let mut reply = transact(&mut host, binder, 36, |data| {
            data.write_string16(provider).expect("provider");
        })
        .expect("reply");
        assert_eq!(reply.read_int32().expect("header"), 0);
        assert_eq!(
            reply.read_int32().expect("hasProvider"),
            expected,
            "{provider}"
        );
    }
    // isLocationEnabledForUser = 48.
    let mut reply = transact(&mut host, binder, 48, |data| data.write_int32(0)).expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("enabled"), 1);
    // isProviderEnabledForUser = 47.
    let mut reply = transact(&mut host, binder, 47, |data| {
        data.write_string16("gps").expect("provider");
        data.write_int32(0);
    })
    .expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("enabled"), 1);
}

#[test]
fn a_location_request_with_a_real_work_source_keeps_the_listener_aligned() {
    // `LocationRequest.Builder` builds a non-null empty WorkSource, so the real
    // proxy writes `writeTypedObject(workSource)` = presence 1, mNum 0, int[]
    // null, String[] null, chains null (16 bytes). The listener binder follows.
    let (mut host, binder) = host_with(json!({"initial": "none"}));
    let listener = BinderId(0x1000_0010);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        data.write_int32(1); // LocationRequest presence
        data.write_string16("gps").expect("request provider");
        data.write_int64(1000);
        data.write_int32(0);
        data.write_int64(0);
        data.write_int64(0);
        data.write_int32(i32::MAX);
        data.write_int64(0);
        data.write_float(0.0);
        data.write_int64(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(1); // WorkSource present
        data.write_int32(0); // mNum
        data.write_int32(-1); // int[] mUids null
        data.write_int32(-1); // String[] mNames null
        data.write_int32(-1); // chains null
        data.write_strong_binder(listener);
        data.write_string16("p").expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("a non-null WorkSource must keep the listener aligned");
    let deliveries = host.take_deliveries();
    assert_eq!(
        deliveries.len(),
        1,
        "the registration emits the provider state"
    );
    assert_eq!(deliveries[0].target, listener);
}

#[test]
fn get_all_providers_lists_the_four_phone_providers() {
    let (mut host, binder) = host_with(json!({}));
    let mut reply = transact(&mut host, binder, 37, |_| {}).expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    let names: Vec<String> = names.into_iter().flatten().collect();
    assert_eq!(names, vec!["fused", "gps", "network", "passive"]);
}

#[test]
fn provider_selection_queries_follow_the_location_setting() {
    let (mut host, binder) = host_with(json!({
        "permissions": "fine",
        "location_enabled": false
    }));
    let mut reply = transact(&mut host, binder, 38, |data| {
        data.write_int32(1);
        for _ in 0..9 {
            data.write_int32(1);
        }
        data.write_int32(0);
    })
    .expect("getProviders");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    let names: Vec<String> = names.into_iter().flatten().collect();
    assert_eq!(names, vec!["fused", "gps", "network", "passive"]);

    let mut reply = transact(&mut host, binder, 38, |data| {
        data.write_int32(0);
        data.write_int32(1);
    })
    .expect("getProviders enabledOnly");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    let names: Vec<String> = names.into_iter().flatten().collect();
    assert_eq!(names, vec!["passive"]);

    let mut reply = transact(&mut host, binder, 39, |data| {
        data.write_int32(1);
        for _ in 0..9 {
            data.write_int32(1);
        }
        data.write_int32(0);
    })
    .expect("getBestProvider");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(
        reply.read_string16().expect("provider"),
        Some("fused".to_string())
    );

    let mut reply = transact(&mut host, binder, 39, |data| {
        data.write_int32(0);
        data.write_int32(1);
    })
    .expect("getBestProvider enabledOnly");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(
        reply.read_string16().expect("provider"),
        Some("passive".to_string())
    );
}

#[test]
fn the_geocoder_answers_the_scripted_addresses_and_the_no_geocoder_path_sends_on_error() {
    let (mut host, binder) = host_with(json!({
        "geocoder": {
            "present": true,
            "places": [{
                "lat": 37.4220, "lng": -122.0841, "max_distance_m": 500,
                "addresses": [{"lines": ["1600 Amphitheatre Parkway"],
                               "locality": "Mountain View", "country_code": "US"}]
            }]
        }
    }));
    // isGeocodeAvailable = 12.
    let mut reply = transact(&mut host, binder, 12, |_| {}).expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    // reverseGeocode = 13; the callback binder is a node this module never
    // transacts in this test, so the delivery stays queued and can be read.
    let callback = BinderId(0x1000_0001);
    let mut reply = transact(&mut host, binder, 13, |data| {
        // The image's geocoder ABI: getFromLocation(double, double, int,
        // GeocoderParams, IGeocodeListener).
        data.write_double(37.4221);
        data.write_double(-122.0840);
        data.write_int32(3);
        write_geocoder_params(data);
        data.write_strong_binder(callback);
    })
    .expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let deliveries = host.take_deliveries();
    eprintln!(
        "geocode deliveries: {:?}",
        deliveries
            .iter()
            .map(|d| (d.interface.clone(), d.code, d.method.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(deliveries.len(), 1, "one geocode callback");
    let delivery = &deliveries[0];
    assert_eq!(delivery.code, 1, "onResults");
    assert_eq!(delivery.target, callback);
    let mut body = delivery.data.clone();
    body.set_data_position(0);
    body.enforce_interface("android.location.IGeocodeListener")
        .expect("token");
    assert!(
        body.read_string16().expect("error").is_none(),
        "successful geocode has a null error string"
    );
    assert_eq!(body.read_int32().expect("list size"), 1);
    assert_eq!(body.read_int32().expect("present"), 1);
    assert_eq!(body.read_string16().expect("lang").expect("lang"), "en");
    assert_eq!(
        body.read_string16().expect("country").expect("country"),
        "US"
    );
    assert_eq!(body.read_int32().expect("line count"), 1);
    assert_eq!(body.read_int32().expect("line index"), 0);
    assert_eq!(
        body.read_string16().expect("line").expect("line"),
        "1600 Amphitheatre Parkway"
    );
    assert!(body.read_string16().expect("feature").is_none());
    assert!(body.read_string16().expect("admin").is_none());
    assert!(body.read_string16().expect("sub-admin").is_none());
    assert_eq!(
        body.read_string16().expect("locality").expect("locality"),
        "Mountain View"
    );

    // No geocoder: the framework answers no addresses (`onResults(null, null)`),
    // which `Geocoder.GeocodeImpl` turns into `GeocodeListener.onError(null)`.
    let (mut host, binder) = host_with(json!({}));
    let mut reply = transact(&mut host, binder, 12, |_| {}).expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);
    let callback = BinderId(0x1000_0002);
    transact(&mut host, binder, 13, |data| {
        data.write_double(0.0);
        data.write_double(0.0);
        data.write_int32(1);
        write_geocoder_params(data);
        data.write_strong_binder(callback);
    })
    .expect("reply");
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 1, "onResults");
    assert_eq!(deliveries[0].method, "onResults");
    let mut body = deliveries[0].data.clone();
    body.set_data_position(0);
    body.enforce_interface("android.location.IGeocodeListener")
        .expect("token");
    assert!(
        body.read_string16().expect("error").is_none(),
        "the no-geocoder path answers onResults(null, null)"
    );
    assert_eq!(body.read_int32().expect("list"), -1, "null address list");
}

#[test]
fn play_track_delivers_at_real_timing_and_the_session_records_each_fix() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry
        .attach(
            &mut host,
            "location",
            Profile::Scripted,
            &spec(json!({"initial": "none"})).config,
        )
        .expect("location attaches");
    let binder = host
        .check_service("location")
        .expect("lookup")
        .expect("binder");

    // Register a listener exactly as `LocationManager.requestLocationUpdates`
    // does: LocationRequest, ILocationListener, package, attribution tag, id.
    let listener = BinderId(0x1000_0003);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(listener);
        data.write_string16("dev.acos.fixtures.locationprobe")
            .expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("listener-id").expect("listener id");
    })
    .expect("registerLocationListener");

    // The registration itself emits `onProviderEnabledChanged(gps, true)`.
    let initial = host.take_deliveries();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].code, 2);
    let mut body = initial[0].data.clone();
    body.set_data_position(0);
    body.enforce_interface(LISTENER).expect("token");
    assert_eq!(body.read_string16().expect("provider").expect("p"), "gps");
    assert_eq!(body.read_int32().expect("enabled"), 1);

    let started = registry
        .control(
            &mut host,
            "location",
            "play_track",
            &json!({
                "points": [{"lat": 37.4221, "lng": -122.0842},
                           {"lat": 37.4222, "lng": -122.0843},
                           {"lat": 37.4223, "lng": -122.0844}],
                "interval_ms": 40
            }),
        )
        .expect("play_track");
    assert_eq!(started["points"], 3);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut fixes: Vec<(f64, f64)> = Vec::new();
    while std::time::Instant::now() < deadline && fixes.len() < 3 {
        // The module delivers from its own thread: `take_timed_deliveries` is the
        // drain the peer's idle tick uses (see `ServiceHost::take_timed_deliveries`).
        for delivery in host.take_timed_deliveries() {
            if delivery.code != 1 {
                continue;
            }
            let mut body = delivery.data.clone();
            body.set_data_position(0);
            body.enforce_interface(LISTENER).expect("token");
            assert_eq!(body.read_int32().expect("list size"), 1);
            assert_eq!(body.read_int32().expect("present"), 1);
            let provider = body.read_string8().expect("provider").expect("provider");
            assert_eq!(provider, "gps");
            let mask = body.read_int32().expect("mask");
            let _time = body.read_int64().expect("time");
            let elapsed = body.read_int64().expect("elapsed");
            let latitude = body.read_double().expect("lat");
            let longitude = body.read_double().expect("lng");
            if mask & 1 != 0 {
                let _altitude = body.read_double().expect("altitude");
            }
            if mask & 2 != 0 {
                let _speed = body.read_float().expect("speed");
            }
            if mask & 4 != 0 {
                let _bearing = body.read_float().expect("bearing");
            }
            let _accuracy = body.read_float().expect("accuracy");
            assert_eq!(body.read_int32().expect("extras"), -1);
            assert!(elapsed > 0);
            fixes.push((latitude, longitude));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        fixes.len(),
        3,
        "the three track points must arrive: {fixes:?}"
    );
    assert!((fixes[2].0 - 37.4223).abs() < 1e-9);
    assert!((fixes[2].1 + 122.0844).abs() < 1e-9);

    let record = registry
        .control(&mut host, "location", "delivered", &json!(null))
        .expect("delivered");
    assert_eq!(
        record["count"], 3,
        "every delivered fix is recorded: {record}"
    );
    assert_eq!(record["fixes"][2]["lat"], 37.4223);
    let report = registry
        .reports()
        .into_iter()
        .find(|report| report.id == "location")
        .expect("report");
    let reason = report.reason.expect("an attached module explains itself");
    assert!(
        reason.contains("3 fix(es) delivered"),
        "the report cites the deliveries: {reason}"
    );
    registry
        .control(&mut host, "location", "stop_track", &json!(null))
        .expect("stop_track");
}

#[test]
fn a_provider_toggle_notifies_its_listeners_and_a_detached_module_is_honest() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry.install_tombstones(&mut host);
    // Off: the name keeps the framework's disabled device answer (a phone with
    // location off still publishes `ILocationManager`): no last fix, and
    // `isGeocodeAvailable` = false.
    let off_binder = host
        .check_service("location")
        .expect("lookup")
        .expect("the off node is registered");
    let mut reply = transact(&mut host, off_binder, 1, write_last_location_request)
        .expect("an off module answers getLastLocation");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null Location"), 0);
    let mut reply =
        transact(&mut host, off_binder, 12, |_| {}).expect("geocoder presence is a fixed truth");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);

    registry
        .attach(
            &mut host,
            "location",
            Profile::Scripted,
            &spec(json!({"initial": "none"})).config,
        )
        .expect("attach");
    let binder = host
        .check_service("location")
        .expect("lookup")
        .expect("binder");
    // ADR-0029 note (MODSENS): the attach fills `core`'s node, it does not replace
    // it (a guest's `LocationManager` caches the proxy for the process's life).
    assert_eq!(
        binder, off_binder,
        "an attach must reuse the binder core published, not register a new one"
    );
    let listener = BinderId(0x1000_0004);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(listener);
        data.write_string16("p").expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("register");
    host.take_deliveries();

    let toggled = registry
        .control(
            &mut host,
            "location",
            "set_provider_enabled",
            &json!({"provider": "gps", "enabled": false}),
        )
        .expect("set_provider_enabled");
    assert_eq!(toggled["enabled"], false);
    assert_eq!(toggled["listeners_notified"], 1);
    let deliveries = host.take_timed_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 2);
    let mut body = deliveries[0].data.clone();
    body.set_data_position(0);
    body.enforce_interface(LISTENER).expect("token");
    assert_eq!(body.read_string16().expect("provider").expect("p"), "gps");
    assert_eq!(body.read_int32().expect("enabled"), 0);

    // Detach: the node is **emptied in place**, back to the honest disabled
    // device answer. A handle the guest still holds keeps working on the same
    // binder and now gets that answer — never a stale fix, never a dead handle.
    registry.detach(&mut host, "location").expect("detach");
    let emptied = host
        .check_service("location")
        .expect("lookup")
        .expect("the node core published stays registered");
    assert_eq!(
        emptied, binder,
        "a detach must empty the node in place, not free the binder"
    );
    let mut stale = transact(&mut host, binder, 1, write_last_location_request)
        .expect("the emptied node answers getLastLocation");
    assert_eq!(stale.read_int32().expect("header"), 0);
    assert_eq!(stale.read_int32().expect("null Location"), 0);
    // The geocoder truth is still answered on the same binder (a phone with
    // location off has no geocoder provider either).
    let mut reply = transact(&mut host, binder, 12, |_| {}).expect("geocoder presence");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);
    // Control on a detached module refuses (no fake success).
    assert!(matches!(
        registry.control(
            &mut host,
            "location",
            "set_location",
            &json!({"lat": 1.0, "lng": 2.0})
        ),
        Err(ServiceError::ModuleRejected { .. })
    ));
}

#[test]
fn off_transact_answers_disabled_location_status_and_data_apis() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry.install_tombstones(&mut host);
    let off_binder = host
        .check_service("location")
        .expect("lookup")
        .expect("the off node is registered");

    // `isProviderEnabledForUser(String, int)` (47): consume both arguments and
    // answer false like a phone with location off.
    let mut reply = transact(&mut host, off_binder, 47, |data| {
        data.write_string16("gps").expect("provider");
        data.write_int32(0);
    })
    .expect("isProviderEnabledForUser answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("enabled"), 0);

    // `isLocationEnabledForUser(int)` (48): answer false for the user.
    let mut reply = transact(&mut host, off_binder, 48, |data| {
        data.write_int32(0);
    })
    .expect("isLocationEnabledForUser answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("enabled"), 0);

    // `getLastLocation` (1): a phone with location off has no last fix.
    let mut reply = transact(&mut host, off_binder, 1, write_last_location_request)
        .expect("getLastLocation answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null Location"), 0);

    // `getCurrentLocation` (2): deliver null to the callback and return no
    // cancellation signal.
    let callback = BinderId(0x1000_0006);
    let mut reply = transact(&mut host, off_binder, 2, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(callback);
        data.write_string16("dev.acos.fixtures.locationprobe")
            .expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("getCurrentLocation answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null cancellation"), 0);
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, callback);
    assert_eq!(deliveries[0].code, 1, "ILocationCallback.onLocation");

    // `registerLocationListener` (3): accept the request and report the
    // provider disabled, like a phone with location off.
    let listener = BinderId(0x1000_0007);
    let mut reply = transact(&mut host, off_binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(listener);
        data.write_string16("dev.acos.fixtures.locationprobe")
            .expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("registerLocationListener answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, listener);
    assert_eq!(deliveries[0].code, 2, "onProviderEnabledChanged");

    // `sendExtraCommand` (59): accept the command and leave the Bundle alone.
    let mut reply = transact(&mut host, off_binder, 59, |data| {
        data.write_string16("gps").expect("provider");
        data.write_string16("force_xtra_injection").expect("command");
        data.write_int32(0); // null Bundle
    })
    .expect("sendExtraCommand answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null Bundle"), 0);

    // `getGnssCapabilities` (15): an empty capabilities parcelable.
    let mut reply = transact(&mut host, off_binder, 15, |_| {})
        .expect("getGnssCapabilities answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    for _ in 0..5 {
        assert_eq!(reply.read_int32().expect("capability field"), 0);
    }

    // `getGnssTimeMillis` (58): no GNSS fix, so null.
    let mut reply = transact(&mut host, off_binder, 58, |_| {})
        .expect("getGnssTimeMillis answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null LocationTime"), 0);

    // `getBackgroundThrottlingWhitelist` (60): empty array.
    let mut reply = transact(&mut host, off_binder, 60, |_| {})
        .expect("getBackgroundThrottlingWhitelist answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("array")
        .expect("non-null array");
    assert!(names.is_empty());

    let mut reply = transact(&mut host, off_binder, 12, |_| {})
        .expect("isGeocodeAvailable answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);

    for (provider, expected) in [("gps", 1), ("passive", 1), ("nonesuch", 0)] {
        let mut reply = transact(&mut host, off_binder, 36, |data| {
            data.write_string16(provider).expect("provider");
        })
        .expect("hasProvider answers on the off node");
        assert_eq!(reply.read_int32().expect("header"), 0);
        assert_eq!(reply.read_int32().expect("hasProvider"), expected);
    }

    let mut reply = transact(&mut host, off_binder, 37, |_| {})
        .expect("getAllProviders answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    let names: Vec<String> = names.into_iter().flatten().collect();
    assert_eq!(names, vec!["fused", "gps", "network", "passive"]);

    let mut reply = transact(&mut host, off_binder, 38, |data| {
        data.write_int32(0);
        data.write_int32(1);
    })
    .expect("getProviders answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    assert!(names.is_empty());

    let mut reply = transact(&mut host, off_binder, 38, |data| {
        data.write_int32(1);
        for _ in 0..9 {
            data.write_int32(1);
        }
        data.write_int32(0);
    })
    .expect("getProviders with criteria answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let names = reply
        .read_string16_array()
        .expect("list")
        .expect("non-null list");
    assert!(names.is_empty());

    let mut reply = transact(&mut host, off_binder, 39, |data| {
        data.write_int32(0);
        data.write_int32(1);
    })
    .expect("getBestProvider answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_string16().expect("provider"), None);

    let mut reply = transact(&mut host, off_binder, 16, |_| {})
        .expect("getGnssYearOfHardware answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("year"), 0);

    let mut reply = transact(&mut host, off_binder, 17, |_| {})
        .expect("getGnssHardwareModelName answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_string16().expect("model"), Some(String::new()));

    let mut reply = transact(&mut host, off_binder, 18, |_| {})
        .expect("getGnssAntennaInfos answers on the off node");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("antenna infos"), -1);

    let err = transact(&mut host, off_binder, 54, |_| {})
        .expect_err("addTestProvider must stay unsupported");
    assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
}

/// PIFILLIN: `requestLocationUpdates(PendingIntent)` (transaction 5) keeps the
/// caller's `IIntentSender` and fires it with a **fill-in** intent carrying the
/// fix, exactly like `LocationProviderManager$LocationPendingIntentTransport`
/// (`results/handoff/MODLOC3/pending-intent-dex.txt`):
///
/// * registration answers the void success and fires `providerEnabled`, the
///   transport's `deliverOnProviderEnabledChanged` payload;
/// * every `set_location` fires the sender once with
///   `putExtra("location", fix)` — the extra the framework uses
///   (`LocationManager.KEY_LOCATION_CHANGED`);
/// * a provider toggle fires `providerEnabled` again;
/// * unregistering stops the fires.
///
/// The merged accessor (`p.merge(...)`) is a handler returning `None` and no
/// start result; the module's contract is "queue the fill-in, fire it once".
#[test]
fn the_pending_intent_form_keeps_the_sender_and_fires_the_fix_as_a_fill_in() {
    use raydo_services::ams::Extra;
    use raydo_services::modules::location::{
        KEY_LOCATION_CHANGED, KEY_PROVIDER_ENABLED, LOCATION_CLASS, LOCATION_LATITUDE,
        LOCATION_LONGITUDE, LOCATION_PROVIDER,
    };
    use raydo_services::value::Value;
    use std::sync::{Arc, Mutex};

    let fired: Arc<Mutex<Vec<(u64, Option<raydo_services::ams::IntentFacts>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&fired);
    let fire: FireSender = Arc::new(move |sender, _code, fill_in| {
        sink.lock().expect("fired").push((sender, fill_in));
        Ok(raydo_services::pending_intent::SendEvidence {
            code: 0,
            outcome: Ok(0),
            intent: raydo_services::ams::IntentFacts::default(),
            refused_cancelled: false,
            fill_in_ignored: false,
            fill_in: None,
            fill_in_changes: 0,
        })
    });
    let ((mut host, binder), mut registry) =
        host_with_fire(json!({"initial": "none"}), Some(fire));

    let sender = BinderId(0x1000_0005);
    let register = |host: &mut ServiceHost| {
        transact(host, binder, 5, |data| {
            data.write_string16("gps").expect("provider");
            write_location_request(data, "gps");
            data.write_int32(1);
            data.write_strong_binder(sender);
            data.write_string16("dev.acos.fixtures.locationprobe")
                .expect("package");
            data.write_string16_opt(None).expect("attribution tag");
        })
    };
    let mut reply = register(&mut host).expect("the pending-intent form registers");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    {
        let fired = fired.lock().expect("fired");
        assert_eq!(fired.len(), 1, "registration reports the provider state");
        assert_eq!(fired[0].0, sender.0);
        let fill_in = fired[0].1.clone().expect("a fill-in");
        assert_eq!(
            fill_in.extras.get(KEY_PROVIDER_ENABLED),
            Some(&Extra::Bool(true)),
            "deliverOnProviderEnabledChanged: putExtra(\"providerEnabled\", enabled)"
        );
    }

    // A fix fires the sender once with the Location under the framework's key.
    let value = registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"provider": "gps", "lat": 37.4220, "lng": -122.0841, "accuracy": 4.0}),
        )
        .expect("set_location");
    assert_eq!(value["delivered"], 1);
    assert_eq!(value["pending_intent_fires"], 1);
    {
        let fired = fired.lock().expect("fired");
        assert_eq!(fired.len(), 2, "one registration fire + one fix fire");
        let fill_in = fired[1].1.clone().expect("a fill-in");
        let Some(Extra::Parcelable(location)) = fill_in.extras.get(KEY_LOCATION_CHANGED) else {
            panic!(
                "the fix must travel under {KEY_LOCATION_CHANGED}: {:?}",
                fill_in.extras
            );
        };
        assert_eq!(location.class(), Some(LOCATION_CLASS));
        let fields = location.fields().expect("Location fields");
        assert_eq!(fields[LOCATION_PROVIDER], Value::Str8(Some("gps".into())));
        assert_eq!(fields[LOCATION_LATITUDE], Value::Double(37.4220));
        assert_eq!(fields[LOCATION_LONGITUDE], Value::Double(-122.0841));
        // The extra re-encodes to the image's `Location.writeToParcel` bytes, so
        // the guest's `Location.CREATOR` is what reads it.
        let mut parcel = Parcel::new();
        raydo_services::parcelable::write_payload(&mut parcel, location).expect("encode Location");
        parcel.set_data_position(0);
        assert_eq!(
            parcel.read_string8().expect("provider").as_deref(),
            Some("gps")
        );
    }

    // A provider toggle fires `providerEnabled` for the registration.
    let toggled = registry
        .control(
            &mut host,
            "location",
            "set_provider_enabled",
            &json!({"provider": "gps", "enabled": false}),
        )
        .expect("set_provider_enabled");
    assert_eq!(toggled["pending_intent_fires"], 1);
    {
        let fired = fired.lock().expect("fired");
        let (_, fill_in) = fired.last().expect("a fire");
        assert_eq!(
            fill_in
                .as_ref()
                .and_then(|f| f.extras.get(KEY_PROVIDER_ENABLED)),
            Some(&Extra::Bool(false))
        );
    }

    // Unregistering the sender stops it: no more fires for a fix.
    transact(&mut host, binder, 6, |data| {
        data.write_int32(1);
        data.write_strong_binder(sender);
    })
    .expect("unregister");
    registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"provider": "gps", "lat": 1.0, "lng": 2.0, "accuracy": 5.0}),
        )
        .expect("set_location after unregister");
    assert_eq!(
        fired.lock().expect("fired").len(),
        3,
        "an unregistered sender is not fired"
    );
}

fn write_last_location_request_for(data: &mut Parcel, provider: &str) {
    data.write_string16(provider).expect("provider");
    data.write_int32(1);
    data.write_int32(0);
    data.write_int32(0);
    data.write_int32(0);
    data.write_string16("dev.acos.fixtures.locationprobe")
        .expect("package");
    data.write_string16_opt(None).expect("attribution tag");
}

#[test]
fn the_default_googleplex_fix_answers_every_provider_and_new_listener() {
    let ((mut host, binder), _registry) = host_with_fire(json!({}), None);
    for provider in ["gps", "network", "fused", "passive"] {
        let mut reply = transact(&mut host, binder, 1, |data| {
            write_last_location_request_for(data, provider);
        })
        .expect("reply");
        assert_eq!(reply.read_int32().expect("header"), 0);
        assert_eq!(reply.read_int32().expect("present"), 1);
        let (name, _mask, latitude, longitude, accuracy) = read_location(&mut reply);
        assert_eq!(name, provider);
        assert_eq!(latitude, 37.4220);
        assert_eq!(longitude, -122.0841);
        assert_eq!(accuracy, 4.0);
    }

    let listener = BinderId(0x1000_0020);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(listener);
        data.write_string16("p").expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("register");
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 2, "provider state then the cached fix");
    assert_eq!(deliveries[0].code, 2, "onProviderEnabledChanged");
    assert_eq!(deliveries[1].code, 1, "onLocationChanged");
    assert_eq!(deliveries[1].target, listener);
    let mut body = deliveries[1].data.clone();
    body.set_data_position(0);
    body.enforce_interface(LISTENER).expect("token");
    assert_eq!(body.read_int32().expect("list size"), 1);
    assert_eq!(body.read_int32().expect("present"), 1);
    assert_eq!(body.read_string8().expect("provider").expect("p"), "gps");
    let _mask = body.read_int32().expect("mask");
    let _time = body.read_int64().expect("time");
    let _elapsed = body.read_int64().expect("elapsed");
    assert_eq!(body.read_double().expect("lat"), 37.4220);
    assert_eq!(body.read_double().expect("lng"), -122.0841);
}

#[test]
fn a_none_initial_config_disables_the_default_fix() {
    for initial in [json!(null), json!("none")] {
        let ((mut host, binder), _registry) = host_with_fire(json!({"initial": initial}), None);
        let mut reply = transact(&mut host, binder, 1, write_last_location_request)
            .expect("reply");
        assert_eq!(reply.read_int32().expect("header"), 0);
        assert_eq!(
            reply.read_int32().expect("present"),
            0,
            "initial {initial} must leave no fix"
        );
        let listener = BinderId(0x1000_0021);
        transact(&mut host, binder, 3, |data| {
            data.write_string16("gps").expect("provider");
            write_location_request(data, "gps");
            data.write_strong_binder(listener);
            data.write_string16("p").expect("package");
            data.write_string16_opt(None).expect("tag");
            data.write_string16("id").expect("listener id");
        })
        .expect("register");
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1, "only the provider state is emitted");
        assert_eq!(deliveries[0].code, 2);
    }
}

#[test]
fn reset_restores_the_attach_time_fix_and_clears_delivered_fixes() {
    let ((mut host, binder), mut registry) = host_with_fire(json!({}), None);
    let listener = BinderId(0x1000_0022);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("gps").expect("provider");
        write_location_request(data, "gps");
        data.write_strong_binder(listener);
        data.write_string16("p").expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("register");
    registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"lat": 10.0, "lng": 20.0, "provider": "gps"}),
        )
        .expect("set_location");
    assert_eq!(
        registry
            .control(&mut host, "location", "delivered", &json!(null))
            .expect("delivered")["count"],
        2,
        "the registration fix plus the set_location fix"
    );
    registry
        .control(&mut host, "location", "reset", &json!(null))
        .expect("reset");
    assert_eq!(
        registry
            .control(&mut host, "location", "delivered", &json!(null))
            .expect("delivered")["count"],
        0
    );
    let mut reply = transact(&mut host, binder, 1, write_last_location_request)
        .expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    let (provider, _, latitude, longitude, accuracy) = read_location(&mut reply);
    assert_eq!(provider, "gps");
    assert_eq!(latitude, 37.4220);
    assert_eq!(longitude, -122.0841);
    assert_eq!(accuracy, 4.0);

    let ((mut host, binder), mut registry) =
        host_with_fire(json!({"initial": {"lat": 11.0, "lng": 22.0, "provider": "network"}}), None);
    registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"lat": 10.0, "lng": 20.0, "provider": "network"}),
        )
        .expect("set_location");
    registry
        .control(&mut host, "location", "reset", &json!(null))
        .expect("reset");
    let mut reply = transact(&mut host, binder, 1, |data| {
        write_last_location_request_for(data, "network");
    })
    .expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    let (provider, _, latitude, longitude, _) = read_location(&mut reply);
    assert_eq!(provider, "network");
    assert_eq!(latitude, 11.0);
    assert_eq!(longitude, 22.0);

    let ((mut host, binder), mut registry) =
        host_with_fire(json!({"initial": "none"}), None);
    registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"lat": 10.0, "lng": 20.0, "provider": "gps"}),
        )
        .expect("set_location");
    registry
        .control(&mut host, "location", "reset", &json!(null))
        .expect("reset");
    let mut reply = transact(&mut host, binder, 1, write_last_location_request)
        .expect("reply");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);
}

/// `system.time` shifts the app's wall clock, so a new fix must carry the
/// shifted time: with the Host's, an app sees a fresh fix as stale.
#[test]
fn fix_times_follow_the_guest_clock_offset() {
    let last_time = |host: &mut ServiceHost, binder| {
        let mut reply = transact(host, binder, 1, write_last_location_request).expect("reply");
        assert_eq!(reply.read_int32().expect("header"), 0);
        assert_eq!(reply.read_int32().expect("present"), 1);
        assert_eq!(reply.read_string8().expect("p").as_deref(), Some("gps"));
        let _mask = reply.read_int32().expect("mask");
        reply.read_int64().expect("time")
    };
    let host_now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    let close = |time: i64, expected: i64| (time - expected).abs() < 60_000;
    const OFFSET: i64 = 10 * 365 * 86_400_000;

    let ((mut host, binder), mut registry) = host_with_fire(json!({}), None);
    assert!(close(last_time(&mut host, binder), host_now()), "no offset");
    host.guest_clock_offset_ms()
        .store(OFFSET, std::sync::atomic::Ordering::Relaxed);
    assert!(
        close(last_time(&mut host, binder), host_now()),
        "a fix taken before the change keeps its own time, as on a device"
    );
    registry
        .control(
            &mut host,
            "location",
            "set_location",
            &json!({"lat": 1.0, "lng": 2.0}),
        )
        .expect("set_location");
    assert!(close(last_time(&mut host, binder), host_now() + OFFSET));
    registry
        .control(&mut host, "location", "reset", &json!(null))
        .expect("reset");
    assert!(
        close(last_time(&mut host, binder), host_now() + OFFSET),
        "the default fix is stamped again on reset"
    );
    registry
        .control(
            &mut host,
            "location",
            "play_track",
            &json!({"points": [{"lat": 3.0, "lng": 4.0}], "interval_ms": 1}),
        )
        .expect("play_track");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let _ = host.take_timed_deliveries();
    assert!(close(last_time(&mut host, binder), host_now() + OFFSET));
}

#[test]
fn get_provider_properties_answers_static_properties_and_rejects_unknown() {
    let (mut host, binder) = host_with(json!({}));
    let expected = [
        ("gps", [false, true, false, false, true, true, true], 3, 1),
        ("network", [true, false, false, false, false, false, false], 1, 2),
        ("fused", [false, false, false, false, true, true, true], 1, 1),
        ("passive", [false, false, false, false, false, false, false], 1, 1),
    ];
    for (provider, flags, power, accuracy) in expected {
        let mut reply = transact(&mut host, binder, 40, |data| {
            data.write_string16(provider).expect("provider");
        })
        .expect("reply");
        assert_eq!(reply.read_int32().expect("exception header"), 0);
        assert_eq!(reply.read_int32().expect("presence"), 1);
        for (index, flag) in flags.into_iter().enumerate() {
            assert_eq!(
                reply.read_int32().expect("flag") != 0,
                flag,
                "{provider} flag {index}"
            );
        }
        assert_eq!(reply.read_int32().expect("power"), power, "{provider}");
        assert_eq!(
            reply.read_int32().expect("accuracy"),
            accuracy,
            "{provider}"
        );
    }

    for provider in ["nonesuch", ""] {
        let error = transact(&mut host, binder, 40, |data| {
            data.write_string16(provider).expect("provider");
        })
        .expect_err("an unknown provider is an IllegalArgumentException");
        match &error {
            ServiceError::Android { code, message } => {
                assert_eq!(*code, -3, "{provider}");
                assert_eq!(message, &format!("provider \"{provider}\" does not exist"));
            }
            other => panic!("expected an IllegalArgumentException, got {other:?}"),
        }
        assert_eq!(error.exception_code(), -3);
    }
}

#[test]
fn off_node_answers_provider_properties_and_rejects_unknown_provider() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry.install_tombstones(&mut host);
    let off_binder = host
        .check_service("location")
        .expect("lookup")
        .expect("the off node is registered");

    let mut reply = transact(&mut host, off_binder, 40, |data| {
        data.write_string16("gps").expect("provider");
    })
    .expect("getProviderProperties answers on the off node");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int32().expect("presence"), 1);
    assert_eq!(reply.read_int32().expect("network"), 0);
    assert_eq!(reply.read_int32().expect("satellite"), 1);
    assert_eq!(reply.read_int32().expect("cell"), 0);
    assert_eq!(reply.read_int32().expect("monetary"), 0);
    assert_eq!(reply.read_int32().expect("altitude"), 1);
    assert_eq!(reply.read_int32().expect("speed"), 1);
    assert_eq!(reply.read_int32().expect("bearing"), 1);
    assert_eq!(reply.read_int32().expect("power"), 3);
    assert_eq!(reply.read_int32().expect("accuracy"), 1);

    let error = transact(&mut host, off_binder, 40, |data| {
        data.write_string16("nonesuch").expect("provider");
    })
    .expect_err("an unknown provider is an IllegalArgumentException");
    assert_eq!(error.exception_code(), -3);
}

fn write_test_provider_properties(data: &mut Parcel) {
    data.write_int32(1);
    for flag in [true, false, false, false, true, true, true] {
        data.write_int32(i32::from(flag));
    }
    data.write_int32(2);
    data.write_int32(1);
}

fn write_mock_location(
    data: &mut Parcel,
    provider: &str,
    time: i64,
    elapsed: i64,
    accuracy: Option<f32>,
) {
    data.write_string8(provider).expect("provider");
    let mask = if accuracy.is_some() { 8 } else { 0 };
    data.write_int32(mask);
    data.write_int64(time);
    data.write_int64(elapsed);
    data.write_double(12.5);
    data.write_double(34.5);
    if let Some(accuracy) = accuracy {
        data.write_float(accuracy);
    }
    data.write_int32(-1);
}

fn set_mock_location_mode(host: &ServiceHost, uid: i32, package: &str, mode: i32) {
    let state = host.appops_state().expect("location attach publishes appops");
    let mut state = state.lock().expect("appops");
    state
        .package_modes
        .insert((uid, package.to_string(), 58), mode);
}

fn add_test_provider(
    host: &mut ServiceHost,
    binder: BinderId,
    provider: &str,
    package: &str,
) -> Result<Parcel, ServiceError> {
    transact(host, binder, 54, |data| {
        data.write_string16(provider).expect("provider");
        write_test_provider_properties(data);
        data.write_int32(0);
        data.write_string16(package).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
}

fn set_test_provider_enabled(
    host: &mut ServiceHost,
    binder: BinderId,
    provider: &str,
    enabled: bool,
    package: &str,
) -> Result<Parcel, ServiceError> {
    transact(host, binder, 57, |data| {
        data.write_string16(provider).expect("provider");
        data.write_int32(i32::from(enabled));
        data.write_string16(package).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
}

fn set_test_provider_location(
    host: &mut ServiceHost,
    binder: BinderId,
    provider: &str,
    location: Option<(&str, i64, i64, Option<f32>)>,
    package: &str,
) -> Result<Parcel, ServiceError> {
    transact(host, binder, 56, |data| {
        data.write_string16(provider).expect("provider");
        match location {
            Some((provider, time, elapsed, accuracy)) => {
                data.write_int32(1);
                write_mock_location(data, provider, time, elapsed, accuracy);
            }
            None => data.write_int32(0),
        }
        data.write_string16(package).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
}

fn remove_test_provider(
    host: &mut ServiceHost,
    binder: BinderId,
    provider: &str,
    package: &str,
) -> Result<Parcel, ServiceError> {
    transact(host, binder, 55, |data| {
        data.write_string16(provider).expect("provider");
        data.write_string16(package).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
}

#[test]
fn test_provider_requires_mock_location_app_op_and_refuses_passive() {
    use raydo_services::declared::{MODE_ALLOWED, MODE_IGNORED};
    const UID: u32 = 10_234;
    const PACKAGE: &str = "dev.acos.fixtures.locationprobe";
    raydo_parcel::registry::set_process_identity(UID, 100);
    let (mut host, binder) = host_with(json!({"initial": "none"}));

    let error = add_test_provider(&mut host, binder, "test", PACKAGE)
        .expect_err("default app-op mode denies mock location");
    match &error {
        ServiceError::Android { code, message } => {
            assert_eq!(*code, -1);
            assert_eq!(
                message,
                &format!("{PACKAGE} from uid {UID} not allowed to perform MOCK_LOCATION")
            );
        }
        other => panic!("expected SecurityException, got {other:?}"),
    }

    set_mock_location_mode(&host, UID as i32, PACKAGE, MODE_IGNORED);
    let mut reply = add_test_provider(&mut host, binder, "test", PACKAGE)
        .expect("ignored app-op returns silently");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let mut reply = transact(&mut host, binder, 36, |data| {
        data.write_string16("test").expect("provider");
    })
    .expect("hasProvider");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("has test"), 0);

    set_mock_location_mode(&host, UID as i32, PACKAGE, MODE_ALLOWED);
    let error = add_test_provider(&mut host, binder, "passive", PACKAGE)
        .expect_err("passive cannot be mocked");
    match &error {
        ServiceError::Android { code, message } => {
            assert_eq!(*code, -3);
            assert_eq!(message, "Cannot mock the passive provider");
        }
        other => panic!("expected IllegalArgumentException, got {other:?}"),
    }

    let mut reply =
        add_test_provider(&mut host, binder, "test", PACKAGE).expect("test provider added");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let mut reply = transact(&mut host, binder, 36, |data| {
        data.write_string16("test").expect("provider");
    })
    .expect("hasProvider");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("has test"), 1);

    let mut reply = transact(&mut host, binder, 40, |data| {
        data.write_string16("test").expect("provider");
    })
    .expect("getProviderProperties");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("presence"), 1);
    for flag in [true, false, false, false, true, true, true] {
        assert_eq!(reply.read_int32().expect("flag") != 0, flag);
    }
    assert_eq!(reply.read_int32().expect("power"), 2);
    assert_eq!(reply.read_int32().expect("accuracy"), 1);
    raydo_parcel::registry::set_process_identity(0, 0);
}

#[test]
fn test_provider_location_is_delivered_as_mock_and_removed_cleanly() {
    use raydo_services::declared::MODE_ALLOWED;
    const UID: u32 = 10_235;
    const PACKAGE: &str = "dev.acos.fixtures.locationprobe";
    raydo_parcel::registry::set_process_identity(UID, 100);
    let (mut host, binder) = host_with(json!({"initial": "none"}));
    set_mock_location_mode(&host, UID as i32, PACKAGE, MODE_ALLOWED);
    add_test_provider(&mut host, binder, "test", PACKAGE).expect("add test provider");

    let listener = BinderId(0x1000_0040);
    transact(&mut host, binder, 3, |data| {
        data.write_string16("test").expect("provider");
        write_location_request(data, "test");
        data.write_strong_binder(listener);
        data.write_string16(PACKAGE).expect("package");
        data.write_string16_opt(None).expect("tag");
        data.write_string16("id").expect("listener id");
    })
    .expect("register listener");
    host.take_deliveries();

    set_test_provider_enabled(&mut host, binder, "test", true, PACKAGE)
        .expect("enable test provider");
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 2);

    let mut reply = set_test_provider_location(
        &mut host,
        binder,
        "test",
        Some(("test", 1234, 5678, Some(6.0))),
        PACKAGE,
    )
    .expect("set test provider location");
    assert_eq!(reply.read_int32().expect("header"), 0);
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, listener);
    assert_eq!(deliveries[0].code, 1);
    let mut body = deliveries[0].data.clone();
    body.set_data_position(0);
    body.enforce_interface(LISTENER).expect("token");
    assert_eq!(body.read_int32().expect("list size"), 1);
    assert_eq!(body.read_int32().expect("present"), 1);
    let (provider, mask, latitude, longitude, accuracy) = read_location(&mut body);
    assert_eq!(provider, "test");
    assert_eq!(mask & 8, 8);
    assert_eq!(mask & 16, 16, "delivered location is marked mock");
    assert_eq!(latitude, 12.5);
    assert_eq!(longitude, 34.5);
    assert_eq!(accuracy, 6.0);

    let mut reply = transact(&mut host, binder, 1, |data| {
        data.write_string16("test").expect("provider");
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_string16(PACKAGE).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
    .expect("getLastLocation");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    let provider = reply.read_string8().expect("provider").expect("provider");
    let mask = reply.read_int32().expect("mask");
    let time = reply.read_int64().expect("time");
    let elapsed = reply.read_int64().expect("elapsed");
    assert_eq!(provider, "test");
    assert_eq!(mask & 16, 16);
    assert_eq!(time, 1234);
    assert_eq!(elapsed, 5678);

    let error = set_test_provider_location(
        &mut host,
        binder,
        "test",
        Some(("test", 1234, 5678, None)),
        PACKAGE,
    )
    .expect_err("incomplete location");
    assert_eq!(error.exception_code(), -3);
    let error = set_test_provider_location(
        &mut host,
        binder,
        "test",
        Some(("test", 0, 5678, Some(5.0))),
        PACKAGE,
    )
    .expect_err("missing timestamp");
    assert_eq!(error.exception_code(), -3);
    let error = set_test_provider_location(
        &mut host,
        binder,
        "test",
        None,
        PACKAGE,
    )
    .expect_err("null location");
    assert_eq!(error.exception_code(), -3);
    let error = set_test_provider_location(
        &mut host,
        binder,
        "nope",
        Some(("nope", 1234, 5678, Some(5.0))),
        PACKAGE,
    )
    .expect_err("missing provider");
    assert_eq!(error.exception_code(), -3);
    let error = set_test_provider_enabled(&mut host, binder, "gps", true, PACKAGE)
        .expect_err("real provider is not a test provider");
    assert_eq!(error.exception_code(), -3);
    let error = set_test_provider_location(
        &mut host,
        binder,
        "gps",
        Some(("gps", 1234, 5678, Some(5.0))),
        PACKAGE,
    )
    .expect_err("real provider is not a test provider");
    assert_eq!(error.exception_code(), -3);

    set_test_provider_enabled(&mut host, binder, "test", false, PACKAGE)
        .expect("disable test provider");
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 2);
    let mut body = deliveries[0].data.clone();
    body.set_data_position(0);
    body.enforce_interface(LISTENER).expect("token");
    assert_eq!(body.read_string16().expect("provider").expect("p"), "test");
    assert_eq!(body.read_int32().expect("enabled"), 0);
    let mut reply = transact(&mut host, binder, 1, |data| {
        data.write_string16("test").expect("provider");
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_string16(PACKAGE).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
    .expect("getLastLocation after disable");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("null after disable"), 0);

    remove_test_provider(&mut host, binder, "test", PACKAGE).expect("remove test provider");
    let mut reply = transact(&mut host, binder, 36, |data| {
        data.write_string16("test").expect("provider");
    })
    .expect("hasProvider after removal");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("removed"), 0);

    add_test_provider(&mut host, binder, "gps", PACKAGE).expect("mock gps");
    set_test_provider_enabled(&mut host, binder, "gps", true, PACKAGE).expect("enable gps mock");
    set_test_provider_location(
        &mut host,
        binder,
        "gps",
        Some(("gps", 99, 100, Some(4.0))),
        PACKAGE,
    )
    .expect("mock gps location");
    remove_test_provider(&mut host, binder, "gps", PACKAGE).expect("remove gps mock");
    let mut reply = transact(&mut host, binder, 1, |data| {
        data.write_string16("gps").expect("provider");
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(0);
        data.write_int32(0);
        data.write_string16(PACKAGE).expect("package");
        data.write_string16_opt(None).expect("tag");
    })
    .expect("getLastLocation after removing mock gps");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("mock last cleared"), 0);
    let mut reply = transact(&mut host, binder, 40, |data| {
        data.write_string16("gps").expect("provider");
    })
    .expect("getProviderProperties after removing mock gps");
    assert_eq!(reply.read_int32().expect("header"), 0);
    assert_eq!(reply.read_int32().expect("presence"), 1);
    assert_eq!(reply.read_int32().expect("network"), 0);
    assert_eq!(reply.read_int32().expect("satellite"), 1);
    assert_eq!(reply.read_int32().expect("cell"), 0);
    assert_eq!(reply.read_int32().expect("monetary"), 0);
    assert_eq!(reply.read_int32().expect("altitude"), 1);
    assert_eq!(reply.read_int32().expect("speed"), 1);
    assert_eq!(reply.read_int32().expect("bearing"), 1);
    assert_eq!(reply.read_int32().expect("power"), 3);
    assert_eq!(reply.read_int32().expect("accuracy"), 1);
    raydo_parcel::registry::set_process_identity(0, 0);
}

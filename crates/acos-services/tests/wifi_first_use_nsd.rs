
use acos_parcel::{BinderId, Parcel};
use acos_services::module::{ModuleRegistry, ModuleSpec, Profile, SessionModules};
use acos_services::{ServiceError, ServiceHost};

const WIFI_SERVICE: &str = "wifi";
const NSD_SERVICE: &str = "servicediscovery";
const NSD_MANAGER: &str = "android.net.nsd.INsdManager";
const NSD_CONNECTOR: &str = "android.net.connectivity.android.net.nsd.INsdServiceConnector";
const NSD_CALLBACK: &str = "android.net.connectivity.android.net.nsd.INsdManagerCallback";
const AUTO: &str = "first wifi service lookup";
const LABEL: &str = "net.wifi:simulated(first-use)";

fn guest(wire: u64) -> BinderId {
    BinderId((1u64 << 32) | wire)
}

fn module_row(rows: &[serde_json::Value], id: &str) -> serde_json::Value {
    rows.iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("no row for {id}"))
        .clone()
}

fn status_row(status: &serde_json::Value, id: &str) -> serde_json::Value {
    status["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("no status row for {id}"))
        .clone()
}

fn has_feature(host: &mut ServiceHost) -> bool {
    let state = host.pms_state().expect("pms");
    let state = state.lock().unwrap();
    state.has_system_feature("android.hardware.wifi")
}

#[test]
fn first_wifi_lookup_attaches_simulated_and_labels_every_surface() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    assert_eq!(session.registry().profile("net.wifi"), Some(Profile::Off));
    assert!(!has_feature(session.host_mut()));
    assert!(session.host().has_service_lookup_hook(WIFI_SERVICE));
    assert!(session.host().has_service_lookup_hook(NSD_SERVICE));

    let binder = session
        .host_mut()
        .check_service(WIFI_SERVICE)
        .expect("lookup")
        .expect("first use attaches wifi");
    assert!(has_feature(session.host_mut()), "feature is on before binder return");
    assert_eq!(
        session.registry().profile("net.wifi"),
        Some(Profile::Scripted)
    );
    assert_eq!(
        session.host().descriptor_of(binder),
        Some("android.net.wifi.IWifiManager")
    );
    assert!(session
        .host_mut()
        .check_service(NSD_SERVICE)
        .expect("lookup")
        .is_some());
    assert!(!session.host().has_service_lookup_hook(WIFI_SERVICE));
    assert!(!session.host().has_service_lookup_hook(NSD_SERVICE));

    let rows = session.registry().verdict_modules();
    let row = module_row(&rows, "net.wifi");
    assert_eq!(row["profile"], "scripted");
    assert_eq!(row["state"], "attached");
    assert_eq!(row["auto"], AUTO);
    assert_eq!(row["fidelity_label"], LABEL);
    assert_eq!(row["details"]["simulated"], true);
    assert_eq!(row["details"]["first_use"], true);
    assert_eq!(row["details"]["label"], LABEL);
    assert!(row["reason"]
        .as_str()
        .unwrap_or_default()
        .starts_with(LABEL));

    let report = session
        .registry()
        .reports()
        .into_iter()
        .find(|report| report.id == "net.wifi")
        .expect("report");
    let details = report.details.expect("details");
    assert_eq!(details["label"], LABEL);
    assert!(report.reason.unwrap_or_default().starts_with(LABEL));

    let status = session.registry().status_json();
    let srow = status_row(&status, "net.wifi");
    assert_eq!(srow["auto"], AUTO);
    assert_eq!(srow["fidelity_label"], LABEL);
    assert_eq!(srow["details"]["fidelity"], LABEL);

    assert_eq!(session.registry().attached().len(), 2);
}

#[test]
fn nsd_first_lookup_attaches_wifi_and_keeps_feature_and_manager_agreeing() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    let nsd = session
        .host_mut()
        .check_service(NSD_SERVICE)
        .expect("lookup")
        .expect("first use attaches servicediscovery");
    assert_eq!(session.host().descriptor_of(nsd), Some(NSD_MANAGER));
    assert!(has_feature(session.host_mut()));
    assert!(session
        .host_mut()
        .check_service(WIFI_SERVICE)
        .expect("lookup")
        .is_some());
    assert_eq!(
        session.registry().profile("net.wifi"),
        Some(Profile::Scripted)
    );
    let row = module_row(&session.registry().verdict_modules(), "net.wifi");
    assert_eq!(row["auto"], AUTO);
    assert_eq!(row["fidelity_label"], LABEL);
}

#[test]
fn explicit_off_wins_and_installs_no_hook() {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new("net.wifi", Profile::Off)])
        .expect("attach off");
    assert!(!session.host().has_service_lookup_hook(WIFI_SERVICE));
    assert!(!session.host().has_service_lookup_hook(NSD_SERVICE));
    assert!(session
        .host_mut()
        .check_service(WIFI_SERVICE)
        .expect("lookup")
        .is_none());
    assert!(session
        .host_mut()
        .check_service(NSD_SERVICE)
        .expect("lookup")
        .is_none());
    assert!(!has_feature(session.host_mut()));
    assert_eq!(session.registry().profile("net.wifi"), Some(Profile::Off));
    let row = module_row(&session.registry().verdict_modules(), "net.wifi");
    assert!(row["auto"].is_null());
    assert!(row.get("fidelity_label").is_none());
}

#[test]
fn unused_wifi_costs_no_registration_and_no_feature() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    let status = session.registry().status_json();
    assert_eq!(status_row(&status, "net.wifi")["profile"], "off");
    assert!(!has_feature(session.host_mut()));
    assert_eq!(session.registry().attached().len(), 1, "only core");
    assert!(session.host().has_service_lookup_hook(WIFI_SERVICE));
    assert!(session.host().has_service_lookup_hook(NSD_SERVICE));
}

fn token(descriptor: &str) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).expect("token");
    data
}

fn transact(host: &mut ServiceHost, binder: BinderId, code: u32, mut data: Parcel) -> Parcel {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("code {code} failed: {error}"));
    reply.set_data_position(0);
    assert_eq!(
        reply.read_int32().expect("exception header"),
        0,
        "code {code} replied with a binder exception"
    );
    reply
}

fn write_info(
    data: &mut Parcel,
    name: Option<&str>,
    service_type: Option<&str>,
    port: i32,
    txt: &[(&str, Option<&[u8]>)],
) {
    data.write_int32(1);
    data.write_string16_opt(name).unwrap();
    data.write_string16_opt(service_type).unwrap();
    data.write_string16_array(Some(&[])).unwrap();
    data.write_int32(port);
    data.write_int32(txt.len() as i32);
    for (key, value) in txt {
        match value {
            Some(bytes) => {
                data.write_int32(1);
                data.write_int32(bytes.len() as i32);
                data.write_byte_array(Some(bytes)).unwrap();
            }
            None => data.write_int32(0),
        }
        data.write_string16(key).unwrap();
    }
    data.write_string16_opt(None).unwrap();
    data.write_int32(0);
    data.write_int32(0);
    data.write_string16_opt(None).unwrap();
    data.write_int64(-1);
}

struct ParsedInfo {
    name: Option<String>,
    service_type: Option<String>,
    port: i32,
    txt: Vec<(String, Option<Vec<u8>>)>,
    addresses: Vec<Vec<u8>>,
    hostname: Option<String>,
}

fn read_info(data: &mut Parcel) -> ParsedInfo {
    assert_eq!(data.read_int32().unwrap(), 1, "typed object present");
    let name = data.read_string16().unwrap();
    let service_type = data.read_string16().unwrap();
    let _subtypes = data.read_string16_array().unwrap();
    let port = data.read_int32().unwrap();
    let count = data.read_int32().unwrap();
    let mut txt = Vec::new();
    for _ in 0..count {
        let value = if data.read_int32().unwrap() == 1 {
            let _declared = data.read_int32().unwrap();
            data.read_byte_array().unwrap()
        } else {
            None
        };
        let key = data.read_string16().unwrap().unwrap();
        txt.push((key, value));
    }
    let network_class = data.read_string16().unwrap();
    if network_class.is_some() {
        data.read_int32().unwrap();
    }
    data.read_int32().unwrap();
    let address_count = data.read_int32().unwrap();
    let mut addresses = Vec::new();
    for _ in 0..address_count {
        let bytes = data.read_byte_array().unwrap().unwrap_or_default();
        if bytes.len() == 16 && data.read_bool().unwrap() {
            data.read_int32().unwrap();
        }
        addresses.push(bytes);
    }
    let hostname = data.read_string16().unwrap();
    data.read_int64().unwrap();
    ParsedInfo {
        name,
        service_type,
        port,
        txt,
        addresses,
        hostname,
    }
}

struct Delivery {
    target: u64,
    code: u32,
    method: String,
    data: Parcel,
}

fn take_nsd_deliveries(host: &mut ServiceHost) -> Vec<Delivery> {
    host.take_deliveries()
        .into_iter()
        .filter(|delivery| delivery.interface == NSD_CALLBACK)
        .map(|delivery| Delivery {
            target: delivery.target.0,
            code: delivery.code,
            method: delivery.method,
            data: delivery.data,
        })
        .collect()
}

fn connect(host: &mut ServiceHost, callback: BinderId) -> BinderId {
    let manager = host
        .check_service(NSD_SERVICE)
        .expect("lookup")
        .expect("nsd manager");
    let mut data = token(NSD_MANAGER);
    data.write_strong_binder(callback);
    data.write_bool(false);
    let mut reply = transact(host, manager, 1, data);
    let connector = reply.read_strong_binder().expect("read").expect("connector");
    assert_eq!(reply.data_position(), reply.data_size());
    connector
}

#[test]
fn nsd_register_discover_resolve_and_empty_discovery_in_session() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    let callback = guest(900);
    let connector = connect(session.host_mut(), callback);
    assert_eq!(
        session.host().descriptor_of(connector),
        Some(NSD_CONNECTOR)
    );
    assert_eq!(session.host().held_refs(callback), 1);

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(77);
    write_info(&mut data, Some("Probe"), Some("_acos._tcp"), 12345, &[("path", Some(b"/x"))]);
    transact(session.host_mut(), connector, 1, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, callback.0);
    assert_eq!(deliveries[0].code, 8);
    assert_eq!(deliveries[0].method, "onRegisterServiceSucceeded");
    let mut payload = deliveries[0].data.clone();
    payload.set_data_position(0);
    payload.enforce_interface(NSD_CALLBACK).unwrap();
    assert_eq!(payload.read_int32().unwrap(), 77);
    let info = read_info(&mut payload);
    assert_eq!(info.name.as_deref(), Some("Probe"));
    assert_eq!(info.port, 12345);

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(88);
    write_info(&mut data, None, Some("_acos._tcp"), 0, &[]);
    transact(session.host_mut(), connector, 3, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    let codes: Vec<u32> = deliveries.iter().map(|delivery| delivery.code).collect();
    assert_eq!(codes, vec![1, 3], "started then one found");
    let mut started = deliveries[0].data.clone();
    started.set_data_position(0);
    started.enforce_interface(NSD_CALLBACK).unwrap();
    assert_eq!(started.read_int32().unwrap(), 88);
    let request = read_info(&mut started);
    assert_eq!(request.service_type.as_deref(), Some("_acos._tcp"));
    let mut found = deliveries[1].data.clone();
    found.set_data_position(0);
    found.enforce_interface(NSD_CALLBACK).unwrap();
    assert_eq!(found.read_int32().unwrap(), 88);
    let found_info = read_info(&mut found);
    assert_eq!(found_info.name.as_deref(), Some("Probe"));

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(99);
    write_info(&mut data, Some("Probe"), Some("_acos._tcp"), 0, &[]);
    transact(session.host_mut(), connector, 5, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 12);
    assert_eq!(deliveries[0].method, "onResolveServiceSucceeded");
    let mut resolved = deliveries[0].data.clone();
    resolved.set_data_position(0);
    resolved.enforce_interface(NSD_CALLBACK).unwrap();
    assert_eq!(resolved.read_int32().unwrap(), 99);
    let info = read_info(&mut resolved);
    assert_eq!(info.name.as_deref(), Some("Probe"));
    assert_eq!(info.service_type.as_deref(), Some("_acos._tcp"));
    assert_eq!(info.port, 12345);
    assert_eq!(info.addresses, vec![vec![127, 0, 0, 1]]);
    assert_eq!(info.hostname.as_deref(), Some("localhost"));
    assert_eq!(info.txt, vec![("path".to_string(), Some(b"/x".to_vec()))]);

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(89);
    write_info(&mut data, None, Some("_none._tcp"), 0, &[]);
    transact(session.host_mut(), connector, 3, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 1);
    assert_eq!(deliveries[0].method, "onDiscoverServicesStarted");

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(77);
    transact(session.host_mut(), connector, 2, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    let codes: Vec<u32> = deliveries.iter().map(|delivery| delivery.code).collect();
    assert_eq!(codes, vec![10, 4], "unregistered then onServiceLost");

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(88);
    transact(session.host_mut(), connector, 4, data);
    let deliveries = take_nsd_deliveries(session.host_mut());
    assert_eq!(deliveries[0].code, 6);

    let mut data = token(NSD_CONNECTOR);
    data.write_int32(70);
    write_info(&mut data, Some("Probe"), Some("_acos._tcp"), 12345, &[]);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let error = session
        .host_mut()
        .transact(connector, 8, &mut data, &mut reply, 0)
        .expect_err("registerServiceInfoCallback is unsupported");
    assert!(matches!(error, ServiceError::UnsupportedAndroidApi { .. }), "{error:?}");

}

#[test]
fn nsd_detach_removes_nodes_and_releases_callback() {
    let mut host = ServiceHost::standard();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "net.wifi", Profile::Scripted, &Default::default())
        .expect("attach");
    let callback = guest(901);
    let connector = connect(&mut host, callback);
    assert_eq!(host.held_refs(callback), 1);
    registry.detach(&mut host, "net.wifi").expect("detach");
    assert!(host.check_service(NSD_SERVICE).unwrap().is_none());
    assert!(host.check_service(WIFI_SERVICE).unwrap().is_none());
    assert_eq!(host.held_refs(callback), 0);
    let mut data = token(NSD_CONNECTOR);
    data.write_int32(1);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    assert!(host.transact(connector, 6, &mut data, &mut reply, 0).is_err());
}

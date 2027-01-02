use super::*;

const EFFECT: &str = "android.media.IEffect";
const DP_TYPE: (i32, i32, i32, i32, [u8; 6]) =
    (0x7261_676f, 0x6d75, 0x7369, 0x6364, [0x28, 0xe2, 0xfd, 0x3a, 0xc3, 0x9e]);
const EQUALIZER_TYPE: (i32, i32, i32, i32, [u8; 6]) =
    (0x0bed_4300, 0xddd6, 0x11db, 0x8f34, [0x00, 0x02, 0xa5, 0xd5, 0xc5, 0x1b]);
const BASS_BOOST_TYPE: (i32, i32, i32, i32, [u8; 6]) =
    (0x0634_f220, 0xddd4, 0x11db, 0xa0fc, [0x00, 0x02, 0xa5, 0xd5, 0xc5, 0x1b]);
const NULL_TYPE: (i32, i32, i32, i32, [u8; 6]) =
    (0xec71_78ec_u32 as i32, 0xe5e1, 0x4432, 0xa3f4, [0x46, 0x57, 0xe6, 0x79, 0x52, 0x10]);

struct Created {
    binder: Option<BinderId>,
    enabled: bool,
    already_exists: bool,
}

fn write_uuid(p: &mut Parcel, uuid: (i32, i32, i32, i32, [u8; 6])) {
    p.write_parcelable_marker(true);
    write_parcelable_sized(p, |p| {
        for word in [uuid.0, uuid.1, uuid.2, uuid.3] {
            p.write_int32(word);
        }
        p.write_byte_array(Some(&uuid.4))?;
        Ok(())
    })
    .unwrap();
}

fn effect_request(
    kind: (i32, i32, i32, i32, [u8; 6]),
    session: i32,
    priority: i32,
    client: Option<BinderId>,
    probe: bool,
) -> Parcel {
    let mut req = Parcel::new();
    req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR).unwrap();
    req.write_parcelable_marker(true);
    write_parcelable_sized(&mut req, |p| {
        p.write_parcelable_marker(true);
        write_parcelable_sized(p, |p| {
            write_uuid(p, kind);
            write_uuid(p, NULL_TYPE);
            Ok(())
        })?;
        p.write_strong_binder_opt(client);
        p.write_int32(priority);
        p.write_int32(0);
        p.write_int32(session);
        p.write_parcelable_marker(false);
        p.write_parcelable_marker(false);
        p.write_bool(probe);
        p.write_bool(false);
        Ok(())
    })
    .unwrap();
    req.set_data_position(0);
    req
}

fn create(
    host: &mut ServiceHost,
    session: i32,
    priority: i32,
    client: Option<BinderId>,
    probe: bool,
) -> Created {
    let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
    let mut rep = Parcel::new();
    let mut req = effect_request(DP_TYPE, session, priority, client, probe);
    host.transact(af, TX_AF_CREATE_EFFECT, &mut req, &mut rep, 0).unwrap();
    rep.set_data_position(0);
    assert_eq!(rep.read_int32().unwrap(), 0);
    assert!(rep.read_parcelable_marker().unwrap());
    let _len = rep.read_int32().unwrap();
    let _id = rep.read_int32().unwrap();
    let enabled = rep.read_bool().unwrap();
    let binder = rep.read_strong_binder().unwrap();
    assert!(rep.read_parcelable_marker().unwrap());
    skip_sized(&mut rep);
    let already_exists = rep.read_bool().unwrap();
    Created { binder, enabled, already_exists }
}

fn skip_sized(p: &mut Parcel) {
    read_parcelable_bounded(p, |_, _| Ok(())).unwrap();
}

fn effect_tx(host: &mut ServiceHost, effect: BinderId, code: u32) -> i32 {
    let mut req = Parcel::new();
    req.write_interface_token(EFFECT).unwrap();
    req.set_data_position(0);
    let mut rep = Parcel::new();
    host.transact(effect, code, &mut req, &mut rep, 0).unwrap();
    rep.set_data_position(0);
    assert_eq!(rep.read_int32().unwrap(), 0);
    rep.read_int32().unwrap_or(0)
}

fn command(
    host: &mut ServiceHost,
    effect: BinderId,
    code: i32,
    cmd: &[u8],
    max: i32,
) -> (i32, Vec<u8>) {
    let mut req = Parcel::new();
    req.write_interface_token(EFFECT).unwrap();
    req.write_int32(code);
    req.write_byte_array(Some(cmd)).unwrap();
    req.write_int32(max);
    req.set_data_position(0);
    let mut rep = Parcel::new();
    host.transact(effect, 3, &mut req, &mut rep, 0).unwrap();
    rep.set_data_position(0);
    assert_eq!(rep.read_int32().unwrap(), 0);
    (rep.read_int32().unwrap(), rep.read_byte_array().unwrap().unwrap())
}

fn set(host: &mut ServiceHost, effect: BinderId, param: &[u32], value: &[u32]) -> (i32, i32) {
    let mut cmd = vec![0u32, param.len() as u32 * 4, value.len() as u32 * 4];
    cmd.extend(param);
    cmd.extend(value);
    let bytes: Vec<u8> = cmd.iter().flat_map(|w| w.to_le_bytes()).collect();
    let (status, reply) = command(host, effect, 5, &bytes, 4);
    let engine = reply.try_into().map_or(i32::MIN, i32::from_le_bytes);
    (status, engine)
}

fn get(host: &mut ServiceHost, effect: BinderId, param: &[u32], count: u32) -> (i32, Vec<u32>) {
    let mut cmd = vec![0u32, param.len() as u32 * 4, count * 4];
    cmd.extend(param);
    let bytes: Vec<u8> = cmd.iter().flat_map(|w| w.to_le_bytes()).collect();
    let max = bytes.len() as i32 + count as i32 * 4;
    let (status, reply) = command(host, effect, 8, &bytes, max);
    assert_eq!(status, 0);
    let words: Vec<u32> = reply
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect();
    (words[0] as i32, words[3 + param.len()..].to_vec())
}

fn notices(host: &mut ServiceHost) -> Vec<(BinderId, String)> {
    host.take_deliveries()
        .into_iter()
        .filter(|d| d.interface == "android.media.IEffectClient")
        .map(|mut d| {
            d.data.set_data_position(0);
            d.data.enforce_interface(&d.interface).unwrap();
            let what = if d.code == 3 {
                d.method.clone()
            } else {
                format!("{}={}", d.method, d.data.read_bool().unwrap())
            };
            (d.target, what)
        })
        .collect()
}

const ARCHITECTURE: [u32; 9] = [0, 0x4120_0000, 1, 2, 1, 1, 0, 5, 1];

#[test]
fn parameters_are_kept_given_back_and_reset_by_the_architecture() {
    let (_reg, mut host) = attached(Profile::Real);
    let dp = create(&mut host, 1, 0, None, false).binder.unwrap();
    assert_eq!(get(&mut host, dp, &[0x10], 1), (0, vec![2]));
    assert_eq!(get(&mut host, dp, &[0x20, 0], 1).0, -22, "no architecture yet");
    assert_eq!(set(&mut host, dp, &[0x20, 0], &[1]), (0, -22));

    assert_eq!(set(&mut host, dp, &[0x30], &ARCHITECTURE), (0, 0));
    assert_eq!(get(&mut host, dp, &[0x30], 9), (0, ARCHITECTURE.to_vec()));
    let gain = 3.5f32.to_bits();
    assert_eq!(set(&mut host, dp, &[0x20, 1], &[gain]), (0, 0));
    assert_eq!(get(&mut host, dp, &[0x20, 1], 1), (0, vec![gain]));
    assert_eq!(get(&mut host, dp, &[0x20, 0], 1), (0, vec![0]), "channels are separate");
    assert_eq!(set(&mut host, dp, &[0x20, 2], &[gain]), (0, -22), "no third channel");

    assert_eq!(set(&mut host, dp, &[0x40, 0], &[0, 1, 9]), (0, 0));
    assert_eq!(get(&mut host, dp, &[0x40, 0], 3), (0, vec![1, 1, 2]));
    assert_eq!(get(&mut host, dp, &[0x60, 0], 3), (0, vec![0, 0, 0]), "stage not in use");
    let band = [1, 440f32.to_bits(), gain];
    assert_eq!(set(&mut host, dp, &[0x45, 0, 1], &band), (0, 0));
    assert_eq!(get(&mut host, dp, &[0x45, 0, 1], 3), (0, band.to_vec()));
    assert_eq!(set(&mut host, dp, &[0x45, 0, 2], &band), (0, 0), "ignored like AOSP");
    assert_eq!(get(&mut host, dp, &[0x45, 0, 2], 3).0, -22);
    let limiter = get(&mut host, dp, &[0x70, 0], 8).1;
    assert_eq!(limiter[..3], [1, 0, 0]);
    assert_eq!(f32::from_bits(limiter[6]), -30.0);
    assert_eq!(f32::from_bits(get(&mut host, dp, &[0x55, 0, 0], 11).1[1]), 1000.0);

    assert_eq!(set(&mut host, dp, &[0x30], &ARCHITECTURE), (0, 0));
    assert_eq!(get(&mut host, dp, &[0x20, 1], 1), (0, vec![0]), "values are reset");
}

#[test]
fn malformed_commands_are_refused() {
    let (_reg, mut host) = attached(Profile::Real);
    let dp = create(&mut host, 1, 0, None, false).binder.unwrap();
    assert_eq!(set(&mut host, dp, &[0x30], &ARCHITECTURE[..8]), (0, -22));
    assert_eq!(set(&mut host, dp, &[0x99], &[0]), (0, -22));
    let huge: Vec<u8> = [0u32, u32::MAX, u32::MAX, 0x30].iter().flat_map(|w| w.to_le_bytes()).collect();
    for code in [5, 8] {
        assert_eq!(command(&mut host, dp, code, &huge, 4), (-22, Vec::new()));
        assert_eq!(command(&mut host, dp, code, &[], 4), (-22, Vec::new()));
    }
    assert_eq!(command(&mut host, dp, 3, &[], 0).0, -22);
    assert_eq!(command(&mut host, dp, 0x10000, &[], 4).0, -22);
}

#[test]
fn control_follows_priority_and_the_other_handles_are_told() {
    let (mut reg, mut host) = attached(Profile::Real);
    let clients: Vec<BinderId> = (0..3).map(|n| BinderId(0x7000 + n)).collect();
    let low = create(&mut host, 1, 0, Some(clients[0]), false);
    assert!(!low.already_exists && !low.enabled);
    let low = low.binder.unwrap();
    assert_eq!(effect_tx(&mut host, low, 1), 0);
    assert_eq!(notices(&mut host), vec![]);

    let high = create(&mut host, 1, 5, Some(clients[1]), false);
    assert!(high.enabled && !high.already_exists, "the effect is shared and enabled");
    let high = high.binder.unwrap();
    assert_eq!(notices(&mut host), vec![(clients[0], "controlStatusChanged=false".into())]);
    assert_eq!(effect_tx(&mut host, low, 2), -38, "no control");
    assert_eq!(set(&mut host, low, &[0x30], &ARCHITECTURE).0, -38);
    assert_eq!(get(&mut host, low, &[0x10], 1), (0, vec![2]), "reading is allowed");

    let middle = create(&mut host, 1, 3, Some(clients[2]), false);
    assert!(middle.already_exists, "a higher handle has control");
    assert_eq!(notices(&mut host), vec![]);
    let probe = create(&mut host, 1, 9, None, true);
    assert!(probe.binder.is_none());
    assert_eq!(notices(&mut host), vec![], "a probe takes no control");

    assert_eq!(set(&mut host, high, &[0x30], &ARCHITECTURE), (0, 0));
    assert_eq!(effect_tx(&mut host, high, 2), 0);
    let told = notices(&mut host);
    assert_eq!(told.len(), 4);
    assert_eq!(told[0], (clients[2], "commandExecuted".into()));
    assert_eq!(told[2], (clients[2], "enableStatusChanged=false".into()));

    effect_tx(&mut host, high, 4);
    assert_eq!(notices(&mut host), vec![(clients[2], "controlStatusChanged=true".into())]);
    effect_tx(&mut host, middle.binder.unwrap(), 4);
    effect_tx(&mut host, low, 4);
    let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
    assert_eq!(status["effects"], json!([]));
}

#[test]
fn a_dead_process_loses_its_handles() {
    let (mut reg, mut host) = attached(Profile::Real);
    let survivor = BinderId(0x7001);
    create(&mut host, 1, 0, Some(survivor), false);
    raydo_parcel::push_calling_identity(10_100, 4242);
    create(&mut host, 1, 5, None, false);
    create(&mut host, 2, 0, None, false);
    raydo_parcel::registry::pop_calling_identity();
    notices(&mut host);
    host.objects_process_died(4242);
    let told: Vec<_> = host.take_timed_deliveries().into_iter().map(|d| (d.target, d.method)).collect();
    assert_eq!(told, vec![(survivor, "controlStatusChanged".to_string())]);
    let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
    assert_eq!(status["effects"].as_array().unwrap().len(), 1);
    assert_eq!(status["effects"][0]["handles"], 1);
}

#[test]
fn a_level_measured_with_an_enabled_effect_says_not_processed() {
    let (mut reg, mut host) = attached(Profile::Real);
    let dp = create(&mut host, 1, 0, None, false).binder.unwrap();
    let audio = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
    assert_eq!(audio["effects"][0]["processed"], false);
    assert_eq!(audio["effects_note"], JsonValue::Null, "the effect is not enabled");
    assert_eq!(audio["fidelity"], "real(swcodec,null-audio-sink)");

    effect_tx(&mut host, dp, 1);
    effect_tx(&mut host, dp, 4);
    let label = "real(swcodec,null-audio-sink,effects-unprocessed:DynamicsProcessing)";
    let dir = std::env::temp_dir().join(format!("raydo-effects-{}", std::process::id()));
    let args = json!({ "path": dir.join("a.wav") });
    let capture = reg.control(&mut host, MODULE_ID, "capture_audio", &args).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    for op in ["audio", "status"] {
        let reply = reg.control(&mut host, MODULE_ID, op, &json!({})).unwrap();
        assert_eq!(reply["fidelity"], label);
        assert_eq!(reply["effects_note"], capture["effects_note"]);
    }
    let note = capture["effects_note"].as_str().unwrap();
    assert!(note.contains("DynamicsProcessing") && note.contains("processed: false"));
    let report = reg.reports().into_iter().find(|r| r.id == MODULE_ID).unwrap();
    assert!(report.reason.unwrap().starts_with(&format!("{label}:")));

    reg.control(&mut host, MODULE_ID, "reset", &json!({})).unwrap();
    let audio = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
    assert_eq!(audio["effects_note"], JsonValue::Null, "a new measurement");
}

#[test]
fn only_dynamics_processing_exists_and_a_refusal_names_the_effect() {
    let (_reg, mut host) = attached(Profile::Real);
    let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
    let mut ask = |code: u32, req: &mut Parcel| {
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(af, code, req, &mut rep, 0).map(|_| {
            rep.set_data_position(0);
            (rep.read_int32().unwrap(), rep)
        })
    };
    let token = || {
        let mut p = Parcel::new();
        p.write_interface_token(AUDIO_FLINGER_DESCRIPTOR).unwrap();
        p
    };
    let (_, mut rep) = ask(TX_AF_QUERY_NUMBER_EFFECTS, &mut token()).unwrap();
    assert_eq!(rep.read_int32().unwrap(), 2);
    for (index, exception) in [(0, 0), (1, 0), (2, EX_SERVICE_SPECIFIC)] {
        let mut req = token();
        req.write_int32(index);
        assert_eq!(ask(TX_AF_QUERY_EFFECT, &mut req).unwrap().0, exception);
    }
    for (kind, exception) in [
        (DP_TYPE, 0),
        (EQUALIZER_TYPE, 0),
        (BASS_BOOST_TYPE, EX_SERVICE_SPECIFIC),
    ] {
        let mut req = token();
        write_uuid(&mut req, NULL_TYPE);
        write_uuid(&mut req, kind);
        req.write_int32(0);
        assert_eq!(ask(TX_AF_GET_EFFECT_DESCRIPTOR, &mut req).unwrap().0, exception);
    }
    let refused = |err: ServiceError, name: &str| {
        let ServiceError::UnsupportedAndroidApi { method, .. } = err else {
            panic!("not a named refusal: {err:?}");
        };
        assert!(method.contains(name), "{method}");
    };
    let mut req = effect_request(BASS_BOOST_TYPE, 1, 0, None, false);
    refused(ask(TX_AF_CREATE_EFFECT, &mut req).err().unwrap(), "BassBoost");
    raydo_parcel::push_calling_identity(10_042, 4242);
    let mut req = effect_request(DP_TYPE, 0, 0, None, false);
    let session0 = ask(TX_AF_CREATE_EFFECT, &mut req).unwrap().0;
    raydo_parcel::clear_calling_identity();
    assert_eq!(session0, EX_SERVICE_SPECIFIC);
    let mut req = effect_request(DP_TYPE, -1, 0, None, false);
    assert_eq!(ask(TX_AF_CREATE_EFFECT, &mut req).unwrap().0, EX_SERVICE_SPECIFIC);
}

#[test]
fn equalizer_round_trips_presets_and_band_levels_without_processing() {
    let (mut reg, mut host) = attached(Profile::Real);
    let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
    let mut req = effect_request(EQUALIZER_TYPE, 7, 0, None, false);
    let mut rep = Parcel::new();
    host.transact(af, TX_AF_CREATE_EFFECT, &mut req, &mut rep, 0).unwrap();
    rep.set_data_position(0);
    assert_eq!(rep.read_int32().unwrap(), 0);
    assert!(rep.read_parcelable_marker().unwrap());
    let _len = rep.read_int32().unwrap();
    let _id = rep.read_int32().unwrap();
    assert!(!rep.read_bool().unwrap());
    let binder = rep.read_strong_binder().unwrap().unwrap();

    let eq_cmd = |param: &[u32], val_bytes: &[u8], vsize: u32| -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend(0u32.to_le_bytes());
        buf.extend((param.len() as u32 * 4).to_le_bytes());
        buf.extend(vsize.to_le_bytes());
        for w in param {
            buf.extend(w.to_le_bytes());
        }
        buf.extend(val_bytes);
        buf
    };

    let (status, out) = command(&mut host, binder, 8, &eq_cmd(&[0], &[], 2), 64);
    assert_eq!(status, 0);
    assert_eq!(u16::from_le_bytes([out[16], out[17]]), 5);

    let (status, out) = command(
        &mut host,
        binder,
        5,
        &eq_cmd(&[6], &3u16.to_le_bytes(), 2),
        4,
    );
    assert_eq!(status, 0);
    assert_eq!(i32::from_le_bytes(out[..4].try_into().unwrap()), 0);

    let (status, out) = command(&mut host, binder, 8, &eq_cmd(&[6], &[], 2), 64);
    assert_eq!(status, 0);
    assert_eq!(u16::from_le_bytes([out[16], out[17]]), 3);

    let (status, out) = command(
        &mut host,
        binder,
        5,
        &eq_cmd(&[2, 1], &400i16.to_le_bytes(), 2),
        4,
    );
    assert_eq!(status, 0);
    assert_eq!(i32::from_le_bytes(out[..4].try_into().unwrap()), 0);

    let (status, out) = command(&mut host, binder, 8, &eq_cmd(&[2, 1], &[], 2), 64);
    assert_eq!(status, 0);
    assert_eq!(i16::from_le_bytes([out[20], out[21]]), 400);

    assert_eq!(effect_tx(&mut host, binder, 1), 0);
    let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
    let fidelity = status["fidelity"].as_str().unwrap();
    assert!(fidelity.contains("effects-unprocessed:Equalizer"), "{fidelity}");
}

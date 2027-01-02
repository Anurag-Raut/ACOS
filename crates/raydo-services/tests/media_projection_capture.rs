#[path = "support/c1_rig.rs"]
mod c1_rig;

use std::sync::Arc;

use raydo_parcel::{BinderId, Parcel};
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile};
use raydo_services::modules::camera::{
    sink_code, RAYDO_FRAME_BLOB_MAGIC, RAYDO_FRAME_BLOB_VERSION, FRAME_SINK_DESCRIPTOR,
    FRAME_SINK_SERVICE, SURFACE_PARCEL_MAGIC_BQUE,
};
use raydo_services::projection::{
    CLIENT_CALLBACK_DESCRIPTOR, MANAGER_DESCRIPTOR, SERVICE_NAME, TOKEN_DESCRIPTOR,
};
use raydo_services::service_bind::BoundService;
use raydo_services::{Parcelable, ServiceHost};

const IDISPLAY_MANAGER: &str = "android.hardware.display.IDisplayManager";
const IVIRTUAL_DISPLAY_CALLBACK: &str =
    "android.hardware.display.IVirtualDisplayCallback";
const CREATE_VIRTUAL_DISPLAY: u32 = 21;
const RESIZE_VIRTUAL_DISPLAY: u32 = 22;
const SET_VIRTUAL_DISPLAY_SURFACE: u32 = 23;
const RELEASE_VIRTUAL_DISPLAY: u32 = 24;
const SET_VIRTUAL_DISPLAY_STATE: u32 = 25;
const APP_TAG: u32 = 7;
const SCREEN_CAPTURE: i32 = 3;
const TOKEN_TIMEOUT_REUSE_ERROR: &str = "Don't re-use the resultData to retrieve the same projection instance, and don't use a token that has timed out. Don't take multiple captures by invoking MediaProjection#createVirtualDisplay multiple times on the same instance.";

struct CaptureRig {
    rig: c1_rig::Rig,
    atms: Arc<std::sync::Mutex<raydo_services::atms::AtmsState>>,
    manager: BinderId,
    package: String,
}

fn call(
    host: &mut ServiceHost,
    binder: BinderId,
    descriptor: &str,
    code: u32,
    build: impl FnOnce(&mut Parcel),
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).expect("token");
    build(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn setup() -> CaptureRig {
    let mut host = ServiceHost::new();
    let handles = raydo_services::registry::install_with_handles(&mut host);
    let atms = Arc::clone(&handles.atms);
    let mut rig = c1_rig::connect(host, handles.compositor);
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(
            &mut rig.host,
            raydo_services::modules::media_projection::MODULE_ID,
            Profile::Real,
            &ModuleConfig::default(),
        )
        .expect("attach media projection");
    let pms = rig.host.pms_state().expect("pms state");
    let package = pms
        .lock()
        .expect("pms")
        .primary()
        .package
        .package_name
        .clone();
    let manager = rig
        .host
        .check_service(SERVICE_NAME)
        .expect("check")
        .expect("manager");
    CaptureRig {
        rig,
        atms,
        manager,
        package,
    }
}

impl CaptureRig {
    fn start_media_projection_fgs(&self) -> u64 {
        let mut atms = self.atms.lock().expect("atms");
        atms.ams.host_services.enabled = true;
        atms.ams.host_services.services.push(BoundService {
            package: self.package.clone(),
            class: "CaptureService".into(),
            process_name: self.package.clone(),
            token: 4242,
            connections: Vec::new(),
            created: true,
            bindings: Vec::new(),
            owner_tag: Some(APP_TAG),
            app_thread: 0,
            host_owned: false,
        });
        atms.ams
            .host_services
            .set_service_foreground(
                4242,
                1,
                Some(Parcelable::ordered("android.app.Notification", Vec::new())),
                0,
                32,
            )
            .expect("startForeground");
        4242
    }

    fn create_token(&mut self, uid: i32) -> BinderId {
        let package = self.package.clone();
        let mut reply = call(
            &mut self.rig.host,
            self.manager,
            MANAGER_DESCRIPTOR,
            2,
            |data| {
                data.write_int32(uid);
                data.write_string16(&package).expect("package");
                data.write_int32(SCREEN_CAPTURE);
                data.write_bool(false);
            },
        );
        assert_eq!(reply.read_int32().expect("exception"), 0);
        reply
            .read_strong_binder()
            .expect("binder")
            .expect("token")
    }

    fn start_token(&mut self, token: BinderId, callback: BinderId) {
        let mut reply = call(
            &mut self.rig.host,
            token,
            TOKEN_DESCRIPTOR,
            1,
            |data| {
                data.write_strong_binder_opt(Some(callback));
            },
        );
        assert_eq!(reply.read_int32().expect("exception"), 0);
    }

    fn ensure_sink(&mut self) -> (BinderId, BinderId, BinderId) {
        let sink = BinderId((1u64 << 32) | 9001);
        let display_callback = BinderId((1u64 << 32) | 9002);
        let start_callback = BinderId((1u64 << 32) | 9003);
        let igbp = BinderId((1u64 << 32) | 9004);
        let igbp2 = BinderId((1u64 << 32) | 9005);
        self.rig
            .host
            .register_guest_service(APP_TAG, FRAME_SINK_SERVICE.to_string(), sink);
        for binder in [display_callback, start_callback, igbp, igbp2] {
            self.rig.host.set_binder_owner(binder, APP_TAG);
        }
        (sink, display_callback, igbp)
    }

    fn display_binder(&mut self) -> BinderId {
        self.rig
            .host
            .check_service("display")
            .expect("check")
            .expect("display")
    }

    fn write_config(
        &self,
        p: &mut Parcel,
        name: &str,
        width: i32,
        height: i32,
        density: i32,
        flags: i32,
        surface: Option<(&str, BinderId)>,
    ) {
        p.write_int32(1);
        p.write_string8(name).expect("name");
        p.write_int32(width);
        p.write_int32(height);
        p.write_int32(density);
        p.write_int32(flags);
        match surface {
            Some((surface_name, igbp)) => {
                p.write_int32(1);
                p.write_string16_opt(Some(surface_name)).expect("surface");
                p.write_int32(0);
                p.write_int32(SURFACE_PARCEL_MAGIC_BQUE as i32);
                p.write_strong_binder_opt(Some(igbp));
                p.write_strong_binder_opt(None);
            }
            None => p.write_int32(0),
        }
        p.write_string8("unique").expect("uniqueId");
        p.write_int32(-1);
        p.write_bool(false);
        p.write_int32(0);
        p.write_float(0.0);
    }

    fn create_virtual_display(
        &mut self,
        token: BinderId,
        display_callback: BinderId,
        surface: Option<(&str, BinderId)>,
        width: i32,
        height: i32,
    ) -> Parcel {
        let display = self.display_binder();
        let mut data = Parcel::new();
        data.write_interface_token(IDISPLAY_MANAGER).expect("token");
        self.write_config(
            &mut data,
            "ProjectionDisplay",
            width,
            height,
            320,
            16,
            surface,
        );
        data.write_strong_binder_opt(Some(display_callback));
        data.write_strong_binder_opt(Some(token));
        data.write_string16_opt(Some(&self.package))
            .expect("package");
        data.set_data_position(0);
        let mut reply = Parcel::new();
        let _ = self
            .rig
            .host
            .transact(display, CREATE_VIRTUAL_DISPLAY, &mut data, &mut reply, 0);
        reply.set_data_position(0);
        reply
    }

    fn resize_virtual_display(
        &mut self,
        callback: BinderId,
        width: i32,
        height: i32,
        density: i32,
    ) {
        let display = self.display_binder();
        let mut data = Parcel::new();
        data.write_interface_token(IDISPLAY_MANAGER).expect("token");
        data.write_strong_binder_opt(Some(callback));
        data.write_int32(width);
        data.write_int32(height);
        data.write_int32(density);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.rig
            .host
            .transact(display, RESIZE_VIRTUAL_DISPLAY, &mut data, &mut reply, 0)
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
    }

    fn set_virtual_display_surface(
        &mut self,
        callback: BinderId,
        surface: Option<(&str, BinderId)>,
    ) {
        let display = self.display_binder();
        let mut data = Parcel::new();
        data.write_interface_token(IDISPLAY_MANAGER).expect("token");
        data.write_strong_binder_opt(Some(callback));
        match surface {
            Some((name, igbp)) => {
                data.write_int32(1);
                data.write_string16_opt(Some(name)).expect("surface name");
                data.write_int32(0);
                data.write_int32(SURFACE_PARCEL_MAGIC_BQUE as i32);
                data.write_strong_binder_opt(Some(igbp));
                data.write_strong_binder_opt(None);
            }
            None => data.write_int32(0),
        }
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.rig
            .host
            .transact(
                display,
                SET_VIRTUAL_DISPLAY_SURFACE,
                &mut data,
                &mut reply,
                0,
            )
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
    }

    fn set_virtual_display_state(&mut self, callback: BinderId, on: bool) {
        let display = self.display_binder();
        let mut data = Parcel::new();
        data.write_interface_token(IDISPLAY_MANAGER).expect("token");
        data.write_strong_binder_opt(Some(callback));
        data.write_bool(on);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.rig
            .host
            .transact(display, SET_VIRTUAL_DISPLAY_STATE, &mut data, &mut reply, 0)
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
    }

    fn release_virtual_display(&mut self, callback: BinderId) {
        let display = self.display_binder();
        let mut data = Parcel::new();
        data.write_interface_token(IDISPLAY_MANAGER).expect("token");
        data.write_strong_binder_opt(Some(callback));
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.rig
            .host
            .transact(display, RELEASE_VIRTUAL_DISPLAY, &mut data, &mut reply, 0)
            .expect("transact");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
    }
}

fn frame_blob(fd: i32) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::fd::FromRawFd;
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.seek(SeekFrom::Start(0)).expect("seek blob");
    let mut blob = Vec::new();
    file.read_to_end(&mut blob).expect("read blob");
    std::mem::forget(file);
    blob
}

fn read_u32(blob: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(blob[off..off + 4].try_into().expect("u32"))
}

fn deliver_frame(delivery: &raydo_services::PendingDelivery) -> (i32, i32, i32, i64, i64, i32, Vec<u8>) {
    let mut dp = delivery.data.clone();
    dp.set_data_position(0);
    dp.enforce_interface(FRAME_SINK_DESCRIPTOR).expect("iface");
    let stream_id = dp.read_int32().expect("stream");
    let width = dp.read_int32().expect("width");
    let height = dp.read_int32().expect("height");
    let frame_number = dp.read_int64().expect("frame");
    let timestamp_ns = dp.read_int64().expect("timestamp");
    let pattern = dp.read_int32().expect("pattern");
    let raw_fd = dp.read_file_descriptor().expect("fd").expect("frame fd");
    let blob = frame_blob(raw_fd);
    (stream_id, width, height, frame_number, timestamp_ns, pattern, blob)
}

#[test]
fn create_virtual_display_delivers_session_frames_to_the_guest_surface_sink() {
    let mut rig = setup();
    let _fgs = rig.start_media_projection_fgs();
    let token = rig.create_token(10_001);
    let (sink, display_callback, igbp) = rig.ensure_sink();
    let start_callback = BinderId((1u64 << 32) | 9003);
    rig.start_token(token, start_callback);
    let _ = rig.rig.host.take_deliveries();

    let mut reply = rig.create_virtual_display(
        token,
        display_callback,
        Some(("ImageReader", igbp)),
        2,
        2,
    );
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let display_id = reply.read_int32().expect("display id");
    assert_eq!(display_id, 2);

    let deliveries = rig.rig.host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, sink);
    assert_eq!(deliveries[0].interface, FRAME_SINK_DESCRIPTOR);
    assert_eq!(deliveries[0].code, sink_code::REGISTER_STREAM);
    let mut reg = deliveries[0].data.clone();
    reg.set_data_position(0);
    reg.enforce_interface(FRAME_SINK_DESCRIPTOR).expect("iface");
    assert_eq!(reg.read_int32().expect("stream"), display_id);
    assert_eq!(
        reg.read_string16().expect("name").as_deref(),
        Some("ImageReader")
    );
    assert_eq!(reg.read_int32().expect("single"), 0);
    assert_eq!(
        reg.read_int32().expect("magic") as u32,
        SURFACE_PARCEL_MAGIC_BQUE
    );
    assert_eq!(reg.read_strong_binder().expect("igbp"), Some(igbp));
    assert_eq!(reg.read_strong_binder().expect("control"), None);
    assert_eq!(reg.read_int32().expect("width"), 2);
    assert_eq!(reg.read_int32().expect("height"), 2);

    assert_eq!(rig.rig.host.held_refs(sink), 1);
    assert_eq!(rig.rig.host.held_refs(igbp), 1);

    let (handle, layer_id) = rig.rig.create_surface("session-app", None);
    let buffer = c1_rig::Buf::solid(4, 4, 4, 0x2_0000_0401, [10, 20, 30, 255]);
    let mut transaction = c1_rig::transaction(&[c1_rig::buffered(handle, layer_id, 0, &buffer)]);
    rig.rig.apply(&mut transaction);

    let deliveries = rig.rig.host.take_timed_deliveries();
    let frame_delivery = deliveries
        .iter()
        .find(|delivery| delivery.target == sink && delivery.code == sink_code::DELIVER_FRAME_FD)
        .expect("frame delivery");
    let (stream_id, width, height, frame_number, timestamp_ns, pattern, blob) =
        deliver_frame(frame_delivery);
    assert_eq!(stream_id, display_id);
    assert_eq!((width, height), (2, 2));
    assert_eq!(frame_number, 1);
    assert!(timestamp_ns > 0);
    assert_eq!(pattern, 0);
    assert_eq!(read_u32(&blob, 0), RAYDO_FRAME_BLOB_MAGIC);
    assert_eq!(read_u32(&blob, 4), RAYDO_FRAME_BLOB_VERSION);
    assert_eq!(read_u32(&blob, 8), 2);
    assert_eq!(read_u32(&blob, 12), 2);
    assert_eq!(read_u32(&blob, 20), 48);
    assert_eq!(read_u32(&blob, 24), 16);
    assert_eq!(read_u32(&blob, 32), 0);
    assert_eq!(read_u32(&blob, 40), 0);
    for pixel in blob[48..].chunks_exact(4) {
        assert_eq!(pixel, &[10, 20, 30, 255]);
    }

    rig.resize_virtual_display(display_callback, 3, 2, 320);
    let deliveries = rig.rig.host.take_deliveries();
    let resize_delivery = deliveries
        .iter()
        .find(|delivery| {
            delivery.target == start_callback
                && delivery.code == 2
                && delivery.interface == CLIENT_CALLBACK_DESCRIPTOR
        })
        .expect("resize callback");
    let mut rp = resize_delivery.data.clone();
    rp.set_data_position(0);
    rp.enforce_interface(CLIENT_CALLBACK_DESCRIPTOR).expect("iface");
    assert_eq!(rp.read_int32().expect("width"), 3);
    assert_eq!(rp.read_int32().expect("height"), 2);

    let deliveries = rig.rig.host.take_timed_deliveries();
    let frame_delivery = deliveries
        .iter()
        .find(|delivery| delivery.target == sink && delivery.code == sink_code::DELIVER_FRAME_FD)
        .expect("resized frame");
    let (_, width, height, frame_number, _, _, blob) = deliver_frame(frame_delivery);
    assert_eq!((width, height), (3, 2));
    assert_eq!(frame_number, 2);
    assert_eq!(read_u32(&blob, 8), 3);
    assert_eq!(read_u32(&blob, 12), 2);
    assert_eq!(blob.len(), 48 + 3 * 2 * 4);

    let igbp2 = BinderId((1u64 << 32) | 9005);
    rig.set_virtual_display_surface(display_callback, Some(("ImageReader2", igbp2)));
    let deliveries = rig.rig.host.take_deliveries();
    let codes: Vec<u32> = deliveries
        .iter()
        .filter(|delivery| delivery.target == sink)
        .map(|delivery| delivery.code)
        .collect();
    assert_eq!(codes, vec![sink_code::RELEASE_STREAM, sink_code::REGISTER_STREAM]);
    let mut reg = deliveries
        .iter()
        .find(|delivery| delivery.target == sink && delivery.code == sink_code::REGISTER_STREAM)
        .expect("register")
        .data
        .clone();
    reg.set_data_position(0);
    reg.enforce_interface(FRAME_SINK_DESCRIPTOR).expect("iface");
    assert_eq!(reg.read_int32().expect("stream"), display_id);
    assert_eq!(
        reg.read_string16().expect("name").as_deref(),
        Some("ImageReader2")
    );
    assert_eq!(reg.read_int32().expect("single"), 0);
    assert_eq!(reg.read_int32().expect("magic") as u32, SURFACE_PARCEL_MAGIC_BQUE);
    assert_eq!(reg.read_strong_binder().expect("igbp"), Some(igbp2));

    rig.set_virtual_display_state(display_callback, false);
    let deliveries = rig.rig.host.take_timed_deliveries();
    assert!(!deliveries
        .iter()
        .any(|delivery| delivery.target == sink && delivery.code == sink_code::DELIVER_FRAME_FD));
    rig.set_virtual_display_state(display_callback, true);
    let deliveries = rig.rig.host.take_timed_deliveries();
    assert!(deliveries
        .iter()
        .any(|delivery| delivery.target == sink && delivery.code == sink_code::DELIVER_FRAME_FD));

    rig.release_virtual_display(display_callback);
    let deliveries = rig.rig.host.take_deliveries();
    assert!(deliveries
        .iter()
        .any(|delivery| delivery.target == sink && delivery.code == sink_code::RELEASE_STREAM));
    let stopped = deliveries
        .iter()
        .find(|delivery| {
            delivery.target == display_callback
                && delivery.interface == IVIRTUAL_DISPLAY_CALLBACK
                && delivery.code == 3
        })
        .expect("onStopped callback");
    assert_eq!(stopped.method, "onStopped");
}

#[test]
fn virtual_display_callbacks_follow_state_transitions_and_release() {
    let mut rig = setup();
    let _fgs = rig.start_media_projection_fgs();
    let token = rig.create_token(10_003);
    let (_sink, display_callback, igbp) = rig.ensure_sink();
    let start_callback = BinderId((1u64 << 32) | 9003);
    rig.start_token(token, start_callback);
    let _ = rig.rig.host.take_deliveries();

    let mut reply = rig.create_virtual_display(
        token,
        display_callback,
        Some(("ImageReader", igbp)),
        2,
        2,
    );
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let _ = rig.rig.host.take_deliveries();

    rig.set_virtual_display_state(display_callback, false);
    let deliveries = rig.rig.host.take_deliveries();
    let paused: Vec<_> = deliveries
        .iter()
        .filter(|delivery| {
            delivery.target == display_callback
                && delivery.interface == IVIRTUAL_DISPLAY_CALLBACK
        })
        .collect();
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].code, 1);
    assert_eq!(paused[0].method, "onPaused");

    rig.set_virtual_display_state(display_callback, false);
    let deliveries = rig.rig.host.take_deliveries();
    assert!(!deliveries.iter().any(|delivery| {
        delivery.target == display_callback && delivery.interface == IVIRTUAL_DISPLAY_CALLBACK
    }));

    rig.set_virtual_display_state(display_callback, true);
    let deliveries = rig.rig.host.take_deliveries();
    let resumed: Vec<_> = deliveries
        .iter()
        .filter(|delivery| {
            delivery.target == display_callback
                && delivery.interface == IVIRTUAL_DISPLAY_CALLBACK
        })
        .collect();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].code, 2);
    assert_eq!(resumed[0].method, "onResumed");

    rig.release_virtual_display(display_callback);
    let deliveries = rig.rig.host.take_deliveries();
    let stopped: Vec<_> = deliveries
        .iter()
        .filter(|delivery| {
            delivery.target == display_callback
                && delivery.interface == IVIRTUAL_DISPLAY_CALLBACK
        })
        .collect();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].code, 3);
    assert_eq!(stopped[0].method, "onStopped");
}

#[test]
fn a_capture_without_a_frame_sink_records_one_unsupported_note() {
    let mut rig = setup();
    let _fgs = rig.start_media_projection_fgs();
    let token = rig.create_token(10_004);
    let (_sink, display_callback, igbp) = rig.ensure_sink();
    let start_callback = BinderId((1u64 << 32) | 9003);
    rig.start_token(token, start_callback);
    let _ = rig.rig.host.take_deliveries();
    let _ = rig.rig.host.take_unsupported_notes();

    let mut reply = rig.create_virtual_display(
        token,
        display_callback,
        Some(("ImageReader", igbp)),
        2,
        2,
    );
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert!(rig.rig.host.take_unsupported_notes().is_empty());

    rig.set_virtual_display_surface(display_callback, None);
    let notes = rig.rig.host.take_unsupported_notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].interface, IDISPLAY_MANAGER);
    assert_eq!(notes[0].code, SET_VIRTUAL_DISPLAY_SURFACE);
    assert_eq!(notes[0].method, "setVirtualDisplaySurface");
    assert_eq!(
        notes[0].message,
        "virtual display capture has no frame sink; frames are not delivered to the app Surface"
    );

    rig.set_virtual_display_surface(display_callback, None);
    assert!(rig.rig.host.take_unsupported_notes().is_empty());

    rig.release_virtual_display(display_callback);
    let _ = rig.rig.host.take_deliveries();

    let token = rig.create_token(10_005);
    rig.start_token(token, start_callback);
    let _ = rig.rig.host.take_deliveries();
    let _ = rig.rig.host.take_unsupported_notes();

    let mut reply = rig.create_virtual_display(token, display_callback, None, 2, 2);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let _ = reply.read_int32().expect("display id");
    let notes = rig.rig.host.take_unsupported_notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].interface, IDISPLAY_MANAGER);
    assert_eq!(notes[0].code, CREATE_VIRTUAL_DISPLAY);
    assert_eq!(notes[0].method, "createVirtualDisplay");

    rig.set_virtual_display_surface(display_callback, None);
    assert!(rig.rig.host.take_unsupported_notes().is_empty());
}

#[test]
fn projection_authorization_errors_match_aosp_permission_enforcer() {
    let mut rig = setup();
    let _fgs = rig.start_media_projection_fgs();
    let package = rig.package.clone();
    raydo_parcel::push_calling_identity(10_500, 0);

    let mut reply = call(
        &mut rig.rig.host,
        rig.manager,
        MANAGER_DESCRIPTOR,
        3,
        |data| {
            data.write_int32(10_500);
            data.write_string16(&package).expect("package");
        },
    );
    assert_eq!(
        reply.read_int32().expect("exception"),
        raydo_services::exception::EX_SECURITY
    );
    assert_eq!(
        reply.read_string16().expect("message").as_deref(),
        Some("Access denied, requires: android.permission.MANAGE_MEDIA_PROJECTION")
    );

    let mut reply = call(
        &mut rig.rig.host,
        rig.manager,
        MANAGER_DESCRIPTOR,
        13,
        |data| {
            data.write_int32(0);
            data.write_strong_binder_opt(Some(BinderId(123)));
        },
    );
    assert_eq!(
        reply.read_int32().expect("exception"),
        raydo_services::exception::EX_SECURITY
    );
    assert_eq!(
        reply.read_string16().expect("message").as_deref(),
        Some("Access denied, requires: android.permission.MANAGE_MEDIA_PROJECTION")
    );
    raydo_parcel::registry::pop_calling_identity();
}

#[test]
fn projection_requires_a_current_token_and_one_use_per_token() {
    let mut rig = setup();
    let _fgs = rig.start_media_projection_fgs();
    let token = rig.create_token(10_002);
    let (sink, display_callback, igbp) = rig.ensure_sink();
    let start_callback = BinderId((1u64 << 32) | 9003);

    let mut reply =
        rig.create_virtual_display(token, display_callback, Some(("ImageReader", igbp)), 2, 2);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("unstarted"), -1);

    rig.start_token(token, start_callback);
    let _ = rig.rig.host.take_deliveries();
    let mut reply =
        rig.create_virtual_display(token, display_callback, Some(("ImageReader", igbp)), 2, 2);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("display id"), 2);
    let _ = rig.rig.host.take_deliveries();

    let mut reply =
        rig.create_virtual_display(token, display_callback, Some(("ImageReader", igbp)), 2, 2);
    let exception = reply.read_int32().expect("exception");
    assert_eq!(exception, raydo_services::exception::EX_SECURITY);
    let message = reply.read_string16().expect("message").unwrap_or_default();
    assert_eq!(message, TOKEN_TIMEOUT_REUSE_ERROR);
    let deliveries = rig.rig.host.take_timed_deliveries();
    assert!(deliveries
        .iter()
        .any(|delivery| delivery.target == sink && delivery.code == sink_code::RELEASE_STREAM));
    assert!(deliveries.iter().any(|delivery| {
        delivery.target == start_callback && delivery.interface == CLIENT_CALLBACK_DESCRIPTOR
    }));

    let display = rig.display_binder();
    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    data.write_int32(2);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    rig.rig
        .host
        .transact(display, 1, &mut data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    rig.release_virtual_display(display_callback);
    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    data.write_int32(2);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    rig.rig
        .host
        .transact(display, 1, &mut data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("present"), 0);
}

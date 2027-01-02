//! A C1 client over the real `SurfaceFlinger` wire: create layers and post
//! buffers. Shared by the layer lifetime tests and the `raydo-art` settle tests.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};
use raydo_services::compositor_client::{self, DisplayDescriptor};
use raydo_services::surface_client::{self, FrameCapture, SurfaceState};
use raydo_services::ServiceHost;

const ISURFACE_COMPOSER: &str = "android.gui.ISurfaceComposer";
const ISURFACE_COMPOSER_LEGACY: &str = "android.ui.ISurfaceComposer";
pub const ISURFACE_COMPOSER_CLIENT: &str = "android.gui.ISurfaceComposerClient";

const CREATE_CONNECTION: u32 = 3;
pub const CREATE_SURFACE: u32 = 1;
const SET_TRANSACTION_STATE: u32 = 8;

static NEXT: AtomicU64 = AtomicU64::new(1);

pub struct Rig {
    pub host: ServiceHost,
    pub state: Arc<Mutex<SurfaceState>>,
    pub sf: BinderId,
    pub client: BinderId,
}

pub fn rig() -> Rig {
    let mut host = ServiceHost::new();
    let (_pool, state) = compositor_client::install_full(&mut host, DisplayDescriptor::reference());
    connect(host, state)
}

/// A client of the C1 state that `host` already serves.
pub fn connect(mut host: ServiceHost, state: Arc<Mutex<SurfaceState>>) -> Rig {
    let sf = host
        .check_service("SurfaceFlinger")
        .expect("lookup infallible")
        .expect("SurfaceFlinger resolves");
    let mut data = Parcel::new();
    data.write_interface_token(ISURFACE_COMPOSER)
        .expect("token");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(sf, CREATE_CONNECTION, &mut data, &mut reply, 0)
        .expect("createConnection");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let client = reply
        .read_strong_binder()
        .expect("binder")
        .expect("ISurfaceComposerClient");
    Rig {
        host,
        state,
        sf,
        client,
    }
}

impl Rig {
    /// `ISurfaceComposerClient.createSurface` with an optional parent binder.
    pub fn create_surface(&mut self, name: &str, parent: Option<BinderId>) -> (BinderId, i32) {
        let mut data = Parcel::new();
        data.write_interface_token(ISURFACE_COMPOSER_CLIENT)
            .expect("token");
        data.write_string16(name).expect("name");
        data.write_int32(0);
        data.write_strong_binder_opt(parent);
        data.write_int32(1); // non-null LayerMetadata
        data.write_int32(0); // empty
        data.set_data_position(0);
        let mut reply = Parcel::new();
        self.host
            .transact(self.client, CREATE_SURFACE, &mut data, &mut reply, 0)
            .expect("createSurface");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), 0);
        assert_eq!(reply.read_int32().expect("marker"), 1);
        let _size = reply.read_int32().expect("size");
        let handle = reply
            .read_strong_binder()
            .expect("binder")
            .expect("layer handle");
        let layer_id = reply.read_int32().expect("layer id");
        (handle, layer_id)
    }

    pub fn apply(&mut self, parcel: &mut Parcel) {
        let mut reply = Parcel::new();
        self.host
            .transact(self.sf, SET_TRANSACTION_STATE, parcel, &mut reply, 0)
            .expect("setTransactionState");
    }

    pub fn capture(&self) -> Result<FrameCapture, surface_client::CompositeError> {
        self.state.lock().expect("state").capture_composite()
    }
}

pub struct Buf {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub id: u64,
    /// The producer's frame number (the buffer queue's own counter).
    pub frame: u64,
}

impl Buf {
    pub fn solid(width: u32, height: u32, stride: u32, id: u64, rgba: [u8; 4]) -> Self {
        let len = u64::from(stride) * 4 * u64::from(height);
        let fd = anon_file(len);
        let mut row = vec![0u8; stride as usize * 4];
        for px in row.chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
        let file = std::fs::File::from(fd.try_clone().expect("dup"));
        use std::os::unix::fs::FileExt;
        for y in 0..height {
            file.write_at(&row, u64::from(y) * row.len() as u64)
                .expect("write row");
        }
        Self {
            fd,
            width,
            height,
            stride,
            id,
            frame: 1,
        }
    }
}

fn anon_file(len: u64) -> OwnedFd {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.cache/w42-tests");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join(format!(
        "anon-{}-{}.bin",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("scratch file");
    file.set_len(len).expect("size");
    std::fs::remove_file(&path).expect("unlink");
    file.into()
}

/// One layer in a transaction. `buffer: None` writes a bufferless composer
/// state (what `setVisibility`/`reparent` transactions do).
pub struct Layer<'a> {
    pub handle: BinderId,
    pub layer_id: i32,
    pub x: f32,
    pub y: f32,
    pub z: i32,
    pub what_extra: u64,
    pub flags: u32,
    pub reparent: Option<Option<BinderId>>,
    pub buffer: Option<&'a Buf>,
}

fn write_rect(data: &mut Parcel, r: [i32; 4]) {
    for v in r {
        data.write_int32(v);
    }
}

fn write_light_blob(data: &mut Parcel, words: &[i32]) {
    data.write_int32((words.len() * 4) as i32);
    for w in words {
        data.write_int32(*w);
    }
}

fn write_buffer(data: &mut Parcel, b: &Buf) {
    data.write_int32(1); // Parcelable BufferData
    data.write_int32(0x07); // cached|frame|fence changed
    data.write_bool(true);
    data.write_int32(88);
    data.write_int32(1);
    data.write_int32(i32::from_le_bytes(*b"GB01"));
    data.write_int32(b.width as i32);
    data.write_int32(b.height as i32);
    data.write_int32(b.stride as i32);
    data.write_int32(1); // format RGBA_8888
    data.write_int32(1); // layerCount
    data.write_int32(0); // usage lo
    data.write_int32((b.id >> 32) as i32);
    data.write_int32(b.id as i32);
    data.write_int32(0); // generation
    data.write_int32(1); // handle numFds
    data.write_int32(9); // handle numInts
    data.write_int32(0); // usage hi
    for _ in 0..9 {
        data.write_int32(0); // gralloc-shim handle ints
    }
    data.write_file_descriptor(b.fd.as_fd()).expect("fd");
    data.write_bool(false); // no acquire fence
    data.write_uint64(b.frame); // frameNumber
    data.write_strong_binder(BinderId(0)); // releaseBufferListener
    data.write_strong_binder(BinderId(0)); // releaseBufferEndpoint
    data.write_strong_binder(BinderId(0)); // cachedBufferToken
    data.write_uint64(b.id);
    data.write_bool(false); // hasBarrier
    data.write_uint64(0);
    data.write_uint32(1); // producerId
}

fn write_nullable_surface_control(data: &mut Parcel, handle: Option<BinderId>) {
    match handle {
        None => data.write_bool(false),
        Some(handle) => {
            data.write_bool(true);
            data.write_strong_binder(handle); // client
            data.write_strong_binder(handle); // handle
            data.write_int32(0); // layerId
            data.write_string16("parent").expect("name");
            data.write_uint32(0); // transformHint
            data.write_uint32(0); // width
            data.write_uint32(0); // height
            data.write_uint32(1); // format
        }
    }
}

fn write_layer(data: &mut Parcel, layer: &Layer<'_>) {
    data.write_strong_binder(layer.handle);
    data.write_int32(layer.layer_id);
    let mut what = surface_client::what::LAYER | layer.what_extra;
    if layer.buffer.is_some() {
        what |= surface_client::what::BUFFER;
    }
    if layer.reparent.is_some() {
        what |= surface_client::what::REPARENT;
    }
    data.write_uint64(what);
    data.write_float(layer.x);
    data.write_float(layer.y);
    data.write_int32(layer.z);
    data.write_uint32(0); // layerStack
    data.write_uint32(layer.flags);
    data.write_uint32(0xffff_ffff); // mask (every flag bit meaningful)
    for _ in 0..4 {
        data.write_float(0.0); // matrix
    }
    write_rect(data, [0, 0, 0, 0]); // crop
    write_nullable_surface_control(data, None); // relativeLayerSurfaceControl
    write_nullable_surface_control(data, layer.reparent.flatten()); // parent
    for _ in 0..4 {
        data.write_float(0.0); // color
    }
    data.write_int32(0); // empty gui::WindowInfo
    write_light_blob(data, &[0]); // transparentRegion
    data.write_uint32(0); // bufferTransform
    data.write_bool(false); // transformToDisplayInverse
    data.write_bool(false); // borderEnabled
    data.write_float(0.0);
    for _ in 0..4 {
        data.write_float(0.0); // borderColor
    }
    data.write_uint32(0); // dataspace
    write_light_blob(data, &[0]); // hdrMetadata
    write_light_blob(data, &[0]); // surfaceDamageRegion
    data.write_int32(0); // api
    data.write_bool(false); // no sideband stream
    for _ in 0..16 {
        data.write_float(0.0); // colorTransform
    }
    data.write_float(0.0); // cornerRadius
    data.write_uint32(0); // backgroundBlurRadius
    data.write_int32(1); // LayerMetadata marker
    data.write_int32(0); // empty
    for _ in 0..4 {
        data.write_float(0.0); // bgColor
    }
    data.write_uint32(0);
    data.write_bool(false); // colorSpaceAgnostic
    data.write_int32(0); // listeners
    data.write_float(0.0); // shadowRadius
    data.write_int32(0); // frameRateSelectionPriority
    data.write_float(60.0); // frameRate
    data.write_byte(0);
    data.write_byte(0);
    data.write_byte(0);
    data.write_uint32(0); // fixedTransformHint
    data.write_bool(false); // autoRefresh
    data.write_bool(false); // dimmingEnabled
    data.write_uint32(0); // blurRegions
    for _ in 0..10 {
        data.write_float(0.0); // StretchEffect
    }
    write_rect(data, [0, 0, 0, 0]); // bufferCrop
    write_rect(data, [0, 0, 0, 0]); // destinationFrame
    data.write_bool(false); // isTrustedOverlay
    data.write_uint32(0); // dropInputMode
    match layer.buffer {
        Some(buffer) => {
            data.write_bool(true); // has BufferData
            write_buffer(data, buffer);
        }
        None => data.write_bool(false),
    }
    data.write_int32(1); // TrustedPresentationThresholds marker
    data.write_int32(16); // counts itself: 12-byte payload
    data.write_float(-1.0);
    data.write_float(-1.0);
    data.write_int32(0);
    data.write_int32(1); // TrustedPresentationListener marker
    data.write_strong_binder(BinderId(0));
    data.write_int32(-1);
    data.write_float(1.0); // currentHdrSdrRatio
    data.write_float(1.0); // desiredHdrSdrRatio
    data.write_int32(0); // cachingHint
}

pub fn transaction(layers: &[Layer<'_>]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(ISURFACE_COMPOSER_LEGACY)
        .expect("token");
    write_light_blob(&mut data, &[0]); // FrameTimelineInfo
    data.write_uint32(layers.len() as u32);
    for layer in layers {
        write_layer(&mut data, layer);
    }
    data.write_uint32(0); // displays
    data.write_uint32(0); // flags
    data.write_strong_binder_opt(None); // applyToken
    data.write_int32(0); // InputWindowCommands.focusRequests
    data.write_int32(0); // InputWindowCommands.windowInfosReportedListeners
    data.write_int64(0); // desiredPresentTime
    data.write_bool(true); // isAutoTimestamp
    data.write_uint32(0); // uncacheBuffers
    data.write_bool(false); // hasListenerCallbacks
    data.write_int32(0); // no listener callback entries
    data.write_uint64(1); // transactionId
    data.write_uint32(0); // mergedTransactionIds
    data.set_data_position(0);
    data
}

/// A layer with a buffer at the origin, z given by the caller.
pub fn buffered<'a>(handle: BinderId, layer_id: i32, z: i32, buffer: &'a Buf) -> Layer<'a> {
    Layer {
        handle,
        layer_id,
        x: 0.0,
        y: 0.0,
        z,
        what_extra: 0,
        flags: 0,
        reparent: None,
        buffer: Some(buffer),
    }
}

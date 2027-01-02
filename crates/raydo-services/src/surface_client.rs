//! `android.gui.ISurfaceComposerClient` + the transaction applier — the part of
//! the compositor a *client-side* SurfaceControl needs (W-R option A, C1).
//!
//! `SurfaceComposerClient` reaches this node through
//! `ISurfaceComposer.createConnection()` (code 3), then calls `createSurface`
//! (code 1) to turn a name/size/format into an opaque layer handle + layer id.
//! Stock `SurfaceControl`/`Transaction`/`BLASTBufferQueue` then talk to the
//! compositor with a **legacy** interface, `android.ui.ISurfaceComposer`
//! `SET_TRANSACTION_STATE` (code 8), whose parcel is
//! `FrameTimelineInfo, ComposerState[], DisplayState[], flags, applyToken,
//! InputWindowCommands, desiredPresentTime, isAutoTimestamp, uncacheBuffers,
//! listenerCallbacks, transactionId, mergedTransactionIds`.
//!
//! This module decodes that parcel field for field (the image's own
//! `layer_state_t::write`/`read`, `BufferData::writeToParcel`, `WindowInfo::
//! writeToParcel` and `BpSurfaceComposer::setTransactionState`), stores the
//! newest `GraphicBuffer` (memfd + metadata) per layer for the later frame
//! capture, and queues the two reverse callbacks `BLASTBufferQueue` needs:
//!
//! * `ITransactionCompletedListener.onTransactionCompleted` for every callback
//!   id the transaction registered, and
//! * `ITransactionCompletedListener.onReleaseBuffer` for the **previous**
//!   buffer, so the producer's `BufferQueue` gets its slot back.
//!
//! # What is real, what is not
//!
//! Real: the AIDL request/reply shapes, the legacy transaction parcel, the
//! `GraphicBuffer` flatten form (1 fd + 9 handle ints, the gralloc shim wire
//! form from G1), the release callback id (`bufferId`, `frameNumber`), and the
//! fact that the newest pixels are a live `memfd` this process can read.
//!
//! Not real: there is no compositor. Applying a transaction records state and
//! never composes or presents; `displayId`/`latchTime` are synthesized. There is
//! no sync group, so `eOneWay` vs synchronous is recorded but both reply
//! immediately (what W-R calls the "sink" half). Pixels are captured from the
//! latest-buffer store by a later task, not from a display.
//!
//! # Image facts this file depends on (and why they are not the r75 tag)
//!
//! * `ISurfaceComposerClient` codes: createSurface 1, clearLayerFrameStats 2,
//!   getLayerFrameStats 3, mirrorSurface 4, mirrorDisplay 5 (proxy immediates
//!   at `0x165d70`, `0x166071`, `0x1662c7`, `0x166537`, `0x1667a7`).
//! * The transaction path is the **legacy** interface
//!   `android.ui.ISurfaceComposer` with `SET_TRANSACTION_STATE = 8` and the
//!   r75 `ISurfaceComposer.cpp` write order (proxy at `0xd038f` writes the
//!   descriptor from `android::ISurfaceComposer::descriptor`, `0xd06ae` passes
//!   code 8).
//! * `layer_state_t` follows the r75 `LayerState.cpp` order with three measured
//!   image deltas (all from `libgui.so` disassembly and the captured parcels in
//!   `tests/fixtures/`): the frame-rate group is **three** bytes instead of
//!   four-plus-bool-plus-byte (−8 bytes), the `GraphicBuffer` magic is written
//!   in reverse byte order, and `TrustedPresentationListener` carries one extra
//!   int32 after its binder. An AIDL parcelable's size word counts itself, so
//!   `TrustedPresentationThresholds`/`FocusRequest` payloads are `size - 4`.
//!   These four facts are what let a real BLAST transaction decode at all (W9).
//! * The image's `gui::WindowInfo` is **older than r75**: it has no
//!   `contentSize`, no `canOccludePresentation`, and its
//!   `InputApplicationInfo`/`FrameTimelineInfo`/`FocusRequest` parcelables
//!   carry an inline size word. See [`read_window_info`].
//! * `FrameEventHistoryStats` in the image has the
//!   `frametimestamps_previousrelease` flag **off** (its writer has one
//!   `uint64` then the fence bool), so the callback stats match that shape.

use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel};
use raydo_sfgeom::{Display, LayerIn, Snapshot};

use crate::compositor_client::DisplayDescriptor;
use crate::display_events::now_ns;
use crate::error::{Result as SResult, ServiceError};
use crate::exception;
use crate::frame_hash::{fnv1a_pixels, frame_hash};
use crate::host::{PendingDelivery, ServiceObject};

/// `ISurfaceComposerClient` transaction codes in the API-34 image.
pub mod codes {
    /// `createSurface(name, flags, parent, LayerMetadata)` -> `CreateSurfaceResult`.
    pub const CREATE_SURFACE: u32 = 1;
    /// `clearLayerFrameStats(handle)`.
    pub const CLEAR_LAYER_FRAME_STATS: u32 = 2;
    /// `getLayerFrameStats(handle)` -> `FrameStats`.
    pub const GET_LAYER_FRAME_STATS: u32 = 3;
    /// `mirrorSurface(mirrorFromHandle)` -> `CreateSurfaceResult`.
    pub const MIRROR_SURFACE: u32 = 4;
    /// `mirrorDisplay(displayId)` -> `CreateSurfaceResult`.
    pub const MIRROR_DISPLAY: u32 = 5;
    /// `getSchedulingPolicy()` -> `SchedulingPolicy`.
    pub const GET_SCHEDULING_POLICY: u32 = 6;
}

/// The AIDL descriptor of the client connection node.
pub const CLIENT_DESCRIPTOR: &str = "android.gui.ISurfaceComposerClient";
/// The **legacy** descriptor `Transaction::apply` writes its token with.
pub const LEGACY_COMPOSER_DESCRIPTOR: &str = "android.ui.ISurfaceComposer";
/// The image's legacy transaction code (`BnSurfaceComposer::SET_TRANSACTION_STATE`).
pub const SET_TRANSACTION_STATE: u32 = 8;
/// The descriptor a layer handle binder is registered under.
pub const LAYER_HANDLE_DESCRIPTOR: &str = "android.gui.LayerHandle";
/// The reverse-callback descriptor (`IMPLEMENT_META_INTERFACE` in the image).
pub const TRANSACTION_LISTENER_DESCRIPTOR: &str = "android.gui.ITransactionComposerListener";
/// `ITransactionCompletedListener` tags (legacy enum, `FIRST_CALL_TRANSACTION` = 1).
pub mod listener_codes {
    /// `onTransactionCompleted(ListenerStats)` (oneway).
    pub const ON_TRANSACTION_COMPLETED: u32 = 1;
    /// `onReleaseBuffer(ReleaseCallbackId, Fence, uint32_t)` (oneway).
    pub const ON_RELEASE_BUFFER: u32 = 2;
    /// `onTransactionQueueStalled(String8)` (oneway).
    pub const ON_TRANSACTION_QUEUE_STALLED: u32 = 3;
}

/// How many layer-handle binders are pre-allocated at install time.
pub const LAYER_HANDLE_POOL: usize = 128;

// ---------------------------------------------------------------------------
// Bounds on guest-controlled sizes (S7 sandbox certification)
//
// Everything below arrives in a trampoline parcel from a process Raydo does not
// trust. A compositor must never let a *declared* size become an allocation or
// a read loop that the host pays for, so each shape has a hard ceiling here and
// a rejected parcel is a structured error, never a guess. The ceilings are
// deliberately far above a real BLAST transaction (measured: 88-byte
// `GraphicBuffer` header, 1 fd, 1 composer, one callback per transaction,
// 1080x2209 stride 1088); they bound the host, not the app.

/// Largest accepted `GraphicBuffer` width or height, in pixels.
pub const MAX_BUFFER_DIMENSION: u32 = 8192;
/// Largest accepted `GraphicBuffer` stride, in pixels.
pub const MAX_BUFFER_STRIDE: u32 = 8192;
/// Largest accepted frame, in bytes (`stride * 4 * height`). 64 MiB covers 4K
/// RGBA_8888 (33 MiB) with headroom; the live session's frame is 9.6 MiB.
pub const MAX_BUFFER_BYTES: u64 = 64 * 1024 * 1024;
/// Largest accepted flattened `GraphicBuffer` header (the image writes 88).
pub const MAX_GRAPHIC_BUFFER_HEADER_BYTES: i32 = 4096;
/// Largest accepted fd count in one `GraphicBuffer` (the image writes 1).
pub const MAX_GRAPHIC_BUFFER_FDS: i32 = 8;
/// Largest accepted `CallbackId[]` in one listener entry.
pub const MAX_CALLBACK_IDS: i32 = 4096;
/// Largest accepted listener entries on one layer/top-level vector.
pub const MAX_LISTENERS: i32 = 64;
/// Largest accepted `ComposerState[]` (one per changed layer).
pub const MAX_COMPOSERS: u32 = 256;
/// Largest accepted `DisplayState[]` (Raydo has one display).
pub const MAX_DISPLAYS: u32 = 16;
/// Largest accepted top-level `uncacheBuffers` count.
pub const MAX_UNCACHE_BUFFERS: u32 = 1024;
/// Largest number of layers one C1 composite may draw. A live session has two
/// or three (Activity, dialog, popup); 16 leaves room for a menu with submenus
/// and still bounds the per-frame work a hostile guest can ask for.
pub const MAX_COMPOSITE_LAYERS: usize = 16;
/// Largest total of the layers' own buffers a composite may read, in bytes.
/// Four 64 MiB frames; a real session is 9.6 MiB per layer.
pub const MAX_COMPOSITE_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// `WindowManager.LayoutParams.FLAG_DIM_BEHIND`, as the image writes it in
/// `gui::WindowInfo.layoutParamsFlags`. The dim **layer** is the window
/// manager's (`mDimLayer` in the real `WindowManagerService`), so Raydo draws it
/// from the host's own `LayoutParams` (`flags` + `dimAmount`) at composite
/// time; see [`SurfaceState::capture_composite`].
pub const FLAG_DIM_BEHIND: i32 = 0x0000_0002;

/// `WindowManager.LayoutParams.FLAG_SECURE`: the window's pixels may not be
/// captured or shown on a non-secure display. Raydo's live view is a separate
/// stream, so it blanks any frame while a secure window is visible
/// ([`SurfaceState::has_secure_window`]).
pub const FLAG_SECURE: i32 = 0x0000_2000;

/// `layer_state_t` change flags used by this task.
pub mod what {
    /// `ePositionChanged`.
    pub const POSITION: u64 = 0x0000_0001;
    /// `eLayerChanged`.
    pub const LAYER: u64 = 0x0000_0002;
    /// `eAlphaChanged`.
    pub const ALPHA: u64 = 0x0000_0008;
    /// `eFlagsChanged` (carries `flags`/`mask`, incl. [`super::LAYER_HIDDEN`]).
    pub const FLAGS: u64 = 0x0000_0040;
    /// `eReparent` (`parentSurfaceControlForChild` on the wire).
    ///
    /// `Transaction::reparent(sc, nullptr)` is what `SurfaceControl::destroy()`
    /// in the image does first: the layer is detached from its parent and the
    /// client drops the handle. A **window surface** layer (one the window manager
    /// created) is destroyed at that moment; any other layer is destroyed once
    /// its handle is released as well.
    pub const REPARENT: u64 = 0x0000_8000;
    /// `eBufferChanged`.
    pub const BUFFER: u64 = 0x0020_0000;
    /// `eDataspaceChanged`.
    pub const DATASPACE: u64 = 0x0080_0000;
    /// `eMatrixChanged`.
    pub const MATRIX: u64 = 0x0000_0010;
    /// `eBufferCropChanged`.
    pub const BUFFER_CROP: u64 = 0x0000_2000;
    /// `eBufferTransformChanged`.
    pub const BUFFER_TRANSFORM: u64 = 0x0004_0000;
    /// `eTransformToDisplayInverseChanged`.
    pub const TRANSFORM_TO_DISPLAY_INVERSE: u64 = 0x0008_0000;
    /// `eCropChanged`.
    pub const CROP: u64 = 0x0010_0000;
    /// `eDestinationFrameChanged` (bit 32; `what` is a `uint64_t`).
    pub const DESTINATION_FRAME: u64 = 0x0000_0001_0000_0000;
}

/// `layer_state_t::eLayerHidden` (the bit in `flags` when `eFlagsChanged` is
/// set). `SurfaceControl.Transaction.hide()`/`setVisibility(..., false)` and a
/// stopped Activity's window surface both arrive this way.
pub const LAYER_HIDDEN: u32 = 0x0000_0001;

/// A rectangle as `ui::Rect` flattens (four `int32`s).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge.
    pub right: i32,
    /// Bottom edge.
    pub bottom: i32,
}

fn rect_is_empty(rect: Rect) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

/// `Some(rect)` when the wire rect has area; an empty `ui::Rect` is "unset"
/// (`RequestedLayerState.cpp:363` tests `destinationFrame.isEmpty()`).
fn rect_option(rect: Rect) -> Option<Rect> {
    (!rect_is_empty(rect)).then_some(rect)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffectiveCrop {
    Crop(Option<Rect>),
    Excluded,
}

fn effective_crop(record: &LayerRecord) -> EffectiveCrop {
    let (Some(task), Some(placement)) = (record.task_crop, record.placement) else {
        return EffectiveCrop::Crop(record.crop);
    };
    let local = Rect {
        left: task.left - placement.x,
        top: task.top - placement.y,
        right: task.right - placement.x,
        bottom: task.bottom - placement.y,
    };
    let crop = match record.crop {
        Some(own) => Rect {
            left: own.left.max(local.left),
            top: own.top.max(local.top),
            right: own.right.min(local.right),
            bottom: own.bottom.min(local.bottom),
        },
        None => local,
    };
    if rect_is_empty(crop) {
        EffectiveCrop::Excluded
    } else {
        EffectiveCrop::Crop(Some(crop))
    }
}

fn rect_array(rect: Rect) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

/// C1 frame identity with no pixel payload (see
/// [`SurfaceState::latest_frame_metadata`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMetadata {
    /// C1 layer id the buffer belongs to.
    pub layer_id: i32,
    /// C1 layer name when known.
    pub layer_name: String,
    /// Buffer width in pixels.
    pub width: u32,
    /// Buffer height in pixels.
    pub height: u32,
    /// `BufferData.frameNumber` (the producer's own frame number).
    pub frame_number: u64,
    /// `GraphicBuffer.id`.
    pub buffer_id: u64,
    /// `BufferData.producerId`.
    pub producer_id: u32,
    /// C1 store counter at the time this buffer became `latest`.
    pub generation: u64,
}

/// One host-side copy of the newest C1 buffer, read from the guest's memfd.
///
/// W10's live session uses this as its screenshot: it is labelled as an
/// **Raydo C1 buffer capture**, never as a physical-device capture.
#[derive(Debug, Clone)]
pub struct FrameCapture {
    /// C1 layer id the buffer belongs to.
    pub layer_id: i32,
    /// C1 layer name (the window's `SurfaceControl` name when known).
    pub layer_name: String,
    /// Buffer width in pixels.
    pub width: u32,
    /// Buffer height in pixels.
    pub height: u32,
    /// Row stride in pixels.
    pub stride: u32,
    /// `HAL_PIXEL_FORMAT_*`.
    pub format: i32,
    /// `BufferData.frameNumber` (the producer's own frame number).
    pub frame_number: u64,
    /// `GraphicBuffer.id` (`ReleaseCallbackId.bufferId`).
    pub buffer_id: u64,
    /// `BufferData.producerId`.
    pub producer_id: u32,
    /// C1 store counter at the time this buffer became `latest`.
    pub generation: u64,
    /// [`SurfaceState::composite_revision`] at the time of this capture.
    pub revision: u64,
    /// Bytes per row (`stride * 4`).
    pub row_bytes: usize,
    /// Raw pixels (`row_bytes * height`, RGBA_8888-class layout).
    pub rgba: Vec<u8>,
    /// Fast in-process pixel identity (never serialized).
    pub pixel_hash: u128,
    /// Identity of the picture the guest controls: `pixel_hash` without the
    /// opt-in status strip, whose clock changes by itself. Compare this one to
    /// decide "the pixels changed". Equal to `pixel_hash` while the strip is off.
    pub change_hash: u128,
    /// Pixels with any non-zero byte (0 means a blank buffer).
    pub non_zero_pixels: usize,
    /// How many layers this frame is composed of (1 for a single-layer pass
    /// through, more once a dialog/popup is visible).
    pub layers: u32,
    /// `true` when `rgba` is the composite of the visible layers in z-order,
    /// `false` when it is one layer's buffer passed through unchanged.
    pub composite: bool,
}

/// The newest buffer a layer has posted.
#[derive(Debug)]
pub struct LatestBuffer {
    /// The buffer's memfd (`GraphicBuffer`'s `BINDER_TYPE_FD`), owned here.
    pub fd: OwnedFd,
    /// `GraphicBuffer.width`.
    pub width: u32,
    /// `GraphicBuffer.height`.
    pub height: u32,
    /// `GraphicBuffer.stride` in pixels.
    pub stride: u32,
    /// `GraphicBuffer.format` (`HAL_PIXEL_FORMAT_*`).
    pub format: i32,
    /// `BufferData.frameNumber`.
    pub frame_number: u64,
    /// `GraphicBuffer.id` (the release-callback `bufferId`).
    pub buffer_id: u64,
    /// `cachedBuffer.token` (the owning process's `BufferCache` binder).
    pub cached_token: BinderId,
    /// Monotonic `SurfaceState::buffer_cache` entry generation (`0` when uncached).
    pub cache_gen: u64,
    /// `BufferData.producerId`.
    pub producer_id: u32,
    /// `BufferData.crop` if the transaction carried one.
    pub crop: Option<Rect>,
}

impl LatestBuffer {
    /// Borrow the memfd for a capture.
    #[must_use]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Byte size of one row (`stride * 4`) for RGBA_8888-class formats.
    #[must_use]
    pub fn row_bytes(&self) -> usize {
        self.stride as usize * 4
    }

    /// The `ReleaseCallbackId` the client keyed its release callback with.
    #[must_use]
    pub fn release_id(&self) -> ReleaseCallbackId {
        ReleaseCallbackId {
            buffer_id: self.buffer_id,
            frame_number: self.frame_number,
        }
    }
}

/// The compositor-visible placement of one layer, in display coordinates.
///
/// The guest sends everything a *client* can know on the wire
/// (`layer_state_t.x/y/z`, `gui::WindowInfo.alpha`); the window's frame origin,
/// its z-order against other windows and its dim amount belong to the window
/// manager, so the host's `WmsState` pushes those into the registry on every
/// `relayout` ([`crate::wms::WmsState::publish_layer_placement`]). A placement
/// overrides the guest's own values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerPlacement {
    /// Frame left edge on the display.
    pub x: i32,
    /// Frame top edge on the display.
    pub y: i32,
    /// Z-order (higher draws later; stock: `windows.len()+1` at add time).
    pub z: i32,
    /// Window alpha (`WindowManager.LayoutParams.alpha`).
    pub alpha: f32,
    /// Dim amount drawn *below* this layer (`0.0` = no dim layer).
    pub dim_amount: f32,
    /// The window carries `FLAG_SECURE`: its pixels must not be published.
    pub secure: bool,
}

/// The layer geometry a client can set on its own surface
/// (`SurfaceControl.Transaction.setPosition`/`setLayer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerGeometry {
    /// `layer_state_t.x` (pixels).
    pub x: i32,
    /// `layer_state_t.y` (pixels).
    pub y: i32,
    /// `layer_state_t.z`.
    pub z: i32,
}

/// Why a C1 composite could not be produced. Structured, never a blank frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeError {
    /// No layer has posted a buffer yet.
    NoFrame,
    /// More visible layers than [`MAX_COMPOSITE_LAYERS`].
    TooManyLayers {
        /// Layers offered.
        layers: usize,
        /// The cap.
        max: usize,
    },
    /// The union of the layer frames is larger than
    /// [`MAX_BUFFER_DIMENSION`] on a side, or degenerate.
    CanvasTooLarge {
        /// Union width.
        width: i64,
        /// Union height.
        height: i64,
    },
    /// The composite (or the layers it reads) is larger than the byte caps.
    BytesTooLarge {
        /// Bytes required.
        bytes: u64,
        /// The cap that refused it.
        max: u64,
    },
    /// A layer buffer's format is not RGBA_8888, RGBX_8888, RGB_565,
    /// YCbCr_420_888 or YV12 (the layouts a C1 capture can interpret).
    UnsupportedFormat {
        /// The image's `HAL_PixelFormat`.
        format: i32,
    },
    /// A layer's buffer could not be read in full.
    Unreadable {
        /// C1 layer id.
        layer_id: i32,
    },
    ShortBuffer {
        needed: u64,
        got: u64,
    },
}

impl CompositeError {
    /// The stable code for evidence lines.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoFrame => "COMPOSITE_NO_FRAME",
            Self::TooManyLayers { .. } => "COMPOSITE_TOO_MANY_LAYERS",
            Self::CanvasTooLarge { .. } => "COMPOSITE_CANVAS_TOO_LARGE",
            Self::BytesTooLarge { .. } => "COMPOSITE_BYTES_TOO_LARGE",
            Self::UnsupportedFormat { .. } => "COMPOSITE_UNSUPPORTED_FORMAT",
            Self::Unreadable { .. } => "COMPOSITE_UNREADABLE",
            Self::ShortBuffer { .. } => "COMPOSITE_SHORT_BUFFER",
        }
    }
}

impl std::fmt::Display for CompositeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFrame => write!(f, "no layer has posted a buffer"),
            Self::TooManyLayers { layers, max } => {
                write!(f, "{layers} visible layers exceeds the cap of {max}")
            }
            Self::CanvasTooLarge { width, height } => {
                write!(f, "composite canvas {width}x{height} is out of bounds")
            }
            Self::BytesTooLarge { bytes, max } => {
                write!(f, "composite needs {bytes} bytes, cap is {max}")
            }
            Self::UnsupportedFormat { format } => {
                write!(
                    f,
                    "layer buffer format {format:#x} is not RGBA_8888, RGBX_8888, RGB_565, YCbCr_420_888 or YV12"
                )
            }
            Self::Unreadable { layer_id } => {
                write!(f, "layer {layer_id}'s buffer could not be read in full")
            }
            Self::ShortBuffer { needed, got } => {
                write!(f, "YUV buffer holds {got} bytes, its layout needs {needed}")
            }
        }
    }
}

/// `BufferData::generateReleaseCallbackId()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseCallbackId {
    /// `GraphicBuffer.id`.
    pub buffer_id: u64,
    /// `BufferData.frameNumber`.
    pub frame_number: u64,
}

/// One `ListenerCallbacks` entry from `layer_state_t.listeners`.
#[derive(Clone, Debug)]
pub struct ListenerCallbacks {
    /// The `ITransactionCompletedListener` binder (null is recorded as 0).
    pub listener: BinderId,
    /// Callback ids this listener registered for this transaction.
    pub callback_ids: Vec<CallbackId>,
}

/// One `CallbackId` (`{int64 id; int32 type;}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallbackId {
    /// Client-assigned id.
    pub id: i64,
    /// 0 = `ON_COMPLETE`, 1 = `ON_COMMIT`.
    pub kind: i32,
}

/// One layer as the B1b geometry kernel sees it: the record, the buffer whose
/// size feeds `getBufferSize`, and the input row handed to `raydo_sfgeom`.
struct KernelRow<'a> {
    record: &'a LayerRecord,
    buffer: Option<&'a LatestBuffer>,
    /// Window-manager dim for this layer (inherited from its window surface).
    dim_amount: f32,
    input: LayerIn,
}

/// The compositor's per-layer record.
#[derive(Debug)]
pub struct LayerRecord {
    /// The binder the client holds (`SurfaceControl.mHandle`).
    pub handle: BinderId,
    /// `CreateSurfaceResult.layerId`.
    pub layer_id: i32,
    /// `CreateSurfaceResult.layerName`.
    pub name: String,
    /// Requested width.
    pub width: u32,
    /// Requested height.
    pub height: u32,
    /// Requested format.
    pub format: i32,
    /// `createSurface` flags.
    pub flags: i32,
    /// The parent handle, when one was supplied.
    pub parent: Option<BinderId>,
    /// The newest posted buffer (what a live-frame capture reads).
    pub latest: Option<LatestBuffer>,
    /// The listener that owns `latest`'s release callback.
    pub latest_listener: BinderId,
    /// Transactions applied to this layer.
    pub transactions: u64,
    /// Frame numbers posted, in order (bounded to 32).
    pub posted_frames: Vec<u64>,
    /// C1's monotonic store counter for `latest`: one increment per stored
    /// `BufferData` buffer, across all layers. A capture is a new observation
    /// when this is greater than the previous capture's value.
    pub latest_generation: u64,
    /// Monotonic time C1 stored `latest`.
    pub latest_stored_ns: i64,
    /// The first display refresh that no buffer of this layer has taken yet.
    next_refresh: Option<Instant>,
    /// The client's own position/z for this layer (`setPosition`/`setLayer`).
    pub geometry: LayerGeometry,
    /// Window alpha from `gui::WindowInfo` (1.0 when the transaction carried no
    /// window info, i.e. a BLAST child layer).
    pub alpha: f32,
    /// The window manager's placement, when this layer is a window surface.
    pub placement: Option<LayerPlacement>,
    /// The owning window's chrome bits for the optional status bar strip.
    pub chrome: Option<crate::status_strip::WindowChrome>,
    /// `layer_state_t.destinationFrame` (BLAST's `Rect(mSize)`, the buffer's
    /// display size). Empty means "no destination frame", i.e. the
    /// position/matrix path (`RequestedLayerState.cpp:363`).
    pub destination_frame: Option<Rect>,
    /// `layer_state_t.crop`: the window crop, distinct from `bufferCrop`.
    pub crop: Option<Rect>,
    pub task_crop: Option<Rect>,
    /// `layer_state_t.bufferCrop`: the crop inside the buffer, distinct from
    /// `crop`. A `BufferData.crop` on a newer buffer supersedes it for that
    /// buffer (kept in [`LatestBuffer::crop`]).
    pub buffer_crop: Option<Rect>,
    /// `layer_state_t.bufferTransform` (`ui::Transform::RotationFlags`).
    pub buffer_transform: u32,
    /// `layer_state_t.transformToDisplayInverse`.
    pub transform_to_display_inverse: bool,
    /// `layer_state_t.matrix` in wire order `(dsdx, dtdx, dtdy, dsdy)`.
    /// Identity unless the transaction carried `eMatrixChanged`.
    pub matrix: [f32; 4],
    /// `layer_state_t.flags & eLayerHidden`: the client hid the layer.
    ///
    /// A hidden layer is not drawn at all (stock: `Layer::setFlags` → not in
    /// the visible set), but its stored buffer stays until it is replaced or
    /// the layer is destroyed. `W42` made this a first-class state so a
    /// stopped Activity's surface stops appearing in the composite before its
    /// window is removed.
    pub hidden: bool,
    /// `RequestedLayerState::canBeRoot`: false after the first `eReparent`. A
    /// layer with no parent that cannot be a root is offscreen, not drawn.
    pub can_be_root: bool,
}

/// Everything of a [`LayerRecord`] that the composite reads, except the chrome
/// of the opt-in status strip.
#[derive(PartialEq)]
struct CompositeInputs {
    parent: Option<BinderId>,
    generation: u64,
    geometry: LayerGeometry,
    alpha: f32,
    placement: Option<LayerPlacement>,
    destination_frame: Option<Rect>,
    crop: Option<Rect>,
    task_crop: Option<Rect>,
    buffer_crop: Option<Rect>,
    buffer_transform: u32,
    transform_to_display_inverse: bool,
    matrix: [f32; 4],
    hidden: bool,
    can_be_root: bool,
}

impl CompositeInputs {
    fn of(layer: &LayerRecord) -> Self {
        Self {
            parent: layer.parent,
            generation: layer.latest_generation,
            geometry: layer.geometry,
            alpha: layer.alpha,
            placement: layer.placement,
            destination_frame: layer.destination_frame,
            crop: layer.crop,
            task_crop: layer.task_crop,
            buffer_crop: layer.buffer_crop,
            buffer_transform: layer.buffer_transform,
            transform_to_display_inverse: layer.transform_to_display_inverse,
            matrix: layer.matrix,
            hidden: layer.hidden,
            can_be_root: layer.can_be_root,
        }
    }
}

/// A `GraphicBuffer` the client sent inline, kept so a later `client_cache_t`
/// reference to the same id can be resolved (`Transaction::cacheBuffers`).
#[derive(Debug)]
struct CachedBuffer {
    /// A duplicate of the guest's memfd, absent when the entry could not be kept.
    fd: Option<OwnedFd>,
    /// Width.
    width: u32,
    /// Height.
    height: u32,
    /// Row stride in bytes.
    stride: u32,
    /// `PixelFormat`.
    format: i32,
    /// `GraphicBuffer::getId()`.
    id: u64,
    /// Monotonic generation assigned when inserted into `SurfaceState::buffer_cache`.
    cache_gen: u64,
}

impl CachedBuffer {
    /// A private duplicate so the cache entry outlives one transaction.
    fn duplicate(&self) -> Option<Self> {
        Some(Self {
            fd: Some(self.fd.as_ref()?.try_clone().ok()?),
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
            id: self.id,
            cache_gen: self.cache_gen,
        })
    }
}

/// `android.gui.FrameStats` counters for `getLayerFrameStats`.
#[derive(Clone, Debug, Default)]
struct FrameStats {
    /// Posted buffer frame numbers.
    posted: Vec<i64>,
    /// No presentation exists, so this is always empty.
    actual: Vec<i64>,
    /// Nanoseconds.
    frame_ready: Vec<i64>,
}

/// Shared state of the compositor-client surface (one per `ServiceHost`).
#[derive(Debug)]
pub struct SurfaceState {
    /// The `ISurfaceComposerClient` binder `createConnection` answers.
    pub client_binder: BinderId,
    /// Layers by handle binder id.
    layers: HashMap<u64, LayerRecord>,
    /// Pre-allocated layer-handle binders (see [`LAYER_HANDLE_POOL`]).
    handle_pool: Vec<BinderId>,
    /// `binder id -> frame stats`.
    stats: HashMap<u64, FrameStats>,
    /// Reverse calls queued for the runtime to deliver (`PENDING` deliveries).
    deliveries: Vec<PendingDelivery>,
    /// Buffer releases that wait for their display refresh. A producer without
    /// its own frame clock (`lockCanvas` or `eglSwapBuffers` in a loop) is
    /// paced only by these, as `eEnableBackpressure` does in SurfaceFlinger.
    paced: Vec<(Instant, PendingDelivery)>,
    next_layer_id: i32,
    /// `getMaxAcquiredBufferCount()` — the same value the compositor node
    /// reports (BLAST's buffer pool is sized from it; see W10).
    pub max_acquired_buffers: u32,
    /// Number of legacy transaction parcels decoded.
    pub transactions_decoded: u64,
    /// Monotonic counter: one increment per stored `BufferData` buffer. This is
    /// the compositor-client's own "a new frame landed" signal (the W10 live
    /// session binds its captures to it).
    buffer_generations: u64,
    /// See [`SurfaceState::composite_revision`].
    composite_revision: u64,
    /// `BufferCache` entries keyed by `(cachedBuffer.token, GraphicBuffer.id)`
    /// (matching AOSP `ClientCache::getBuffer` on `client_cache_t { token, id }`;
    /// see [`SurfaceState::cache_buffer`]). Each process runs in its own PID
    /// namespace, so `GraphicBuffer::getId()` (`pid << 32 | counter`) collides
    /// across processes (e.g. `0x2_0000_0000` in both Counter and Launcher);
    /// keying by `(token, id)` keeps each process's memfds isolated.
    buffer_cache: HashMap<(BinderId, u64), CachedBuffer>,
    /// Insertion order for [`SurfaceState::buffer_cache`] (drop-oldest).
    buffer_cache_order: Vec<(BinderId, u64)>,
    /// Monotonic entry generation for [`SurfaceState::buffer_cache`] so
    /// destroying an older layer cannot evict a newer replacement entry.
    next_cache_gen: u64,
    /// The opt-in status bar strip; `None` while off.
    status_strip: Option<std::sync::Arc<std::sync::Mutex<crate::status_strip::StatusStripState>>>,
    /// Layer-handle binder ids that were destroyed (W42). A transaction that
    /// still names one must not resurrect the record: the auto-insert in
    /// [`apply_layer_state`] is how a destroyed layer would otherwise come back
    /// with no placement and its old pixels. Entries are removed when the
    /// handle is handed out again ([`SurfaceState::create_layer`]).
    destroyed: std::collections::HashSet<u64>,
    /// Layers dropped by [`SurfaceState::destroy_layer_tree`] (evidence).
    destroyed_layers: u64,
    /// Layer handles the guest released whose layer must stay until superseded.
    released: std::collections::HashSet<u64>,
    /// Layer handles that one guest process passed to another. One process that
    /// releases such a handle does not end it, so its layer is never retired by
    /// a release.
    shared: std::collections::HashSet<u64>,
    /// Stored buffers dropped with their layer (evidence: memfds released).
    released_buffers: u64,
    video_frames_posted: u64,
    /// The display C1 composites onto (`DisplayState.layerStackSpaceRect`).
    ///
    /// SurfaceFlinger clips every layer to the display viewport; a window whose
    /// surface is larger than its frame (one with surface insets, W54) extends
    /// past the display edge on purpose, and the frame must stay display-sized.
    display: DisplayDescriptor,
}

impl SurfaceState {
    fn new(
        client_binder: BinderId,
        handle_pool: Vec<BinderId>,
        display: DisplayDescriptor,
    ) -> Self {
        Self {
            client_binder,
            layers: HashMap::new(),
            handle_pool,
            stats: HashMap::new(),
            deliveries: Vec::new(),
            paced: Vec::new(),
            next_layer_id: 1,
            max_acquired_buffers: std::env::var("RAYDO_MAX_ACQUIRED_BUFFERS")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|v| *v > 0 && *v <= 64)
                .unwrap_or(crate::compositor_client::DEFAULT_MAX_ACQUIRED_BUFFERS),
            transactions_decoded: 0,
            buffer_generations: 0,
            composite_revision: 0,
            buffer_cache: HashMap::new(),
            buffer_cache_order: Vec::new(),
            next_cache_gen: 1,
            status_strip: None,
            destroyed: std::collections::HashSet::new(),
            destroyed_layers: 0,
            released: std::collections::HashSet::new(),
            shared: std::collections::HashSet::new(),
            released_buffers: 0,
            video_frames_posted: 0,
            display,
        }
    }

    #[must_use]
    pub fn video_frames_posted(&self) -> u64 {
        self.video_frames_posted
    }

    #[must_use]
    pub fn display(&self) -> DisplayDescriptor {
        self.display
    }

    /// Update the display viewport after a WMS rotation.
    pub fn set_display_geometry(&mut self, width: i32, height: i32, orientation: i32) {
        if (self.display.width, self.display.height, self.display.orientation)
            != (width, height, orientation)
        {
            self.raise_revision();
        }
        self.display.width = width;
        self.display.height = height;
        self.display.orientation = orientation;
    }

    /// Layers dropped by [`SurfaceState::destroy_layer_tree`] so far.
    #[must_use]
    pub fn destroyed_layers(&self) -> u64 {
        self.destroyed_layers
    }

    /// Stored buffers whose memfd was released with their layer.
    #[must_use]
    pub fn released_buffers(&self) -> u64 {
        self.released_buffers
    }

    /// Layers that currently retain a buffer (each holds one memfd).
    #[must_use]
    pub fn retained_buffers(&self) -> usize {
        self.layers.values().filter(|l| l.latest.is_some()).count()
    }

    /// Every memfd the compositor-client registry keeps alive: one per stored
    /// layer buffer plus one per `BufferCache` entry. A destroy must lower
    /// this; a leak shows up as a count that only grows.
    #[must_use]
    pub fn open_buffer_fds(&self) -> usize {
        self.retained_buffers()
            + self
                .buffer_cache
                .values()
                .filter(|c| c.fd.is_some())
                .count()
    }

    /// Destroy a layer and every layer below it, dropping their retained
    /// buffers (memfds) and their frame stats.
    ///
    /// This is the stock `Layer` teardown Raydo can observe: the window manager
    /// destroys the window's `SurfaceControl` (`IWindowSession.remove`) or the
    /// client reparents the window surface to null, and SurfaceFlinger removes
    /// the layer **and its children** — including the BLAST child that holds the
    /// pixels. Returns the number of layers dropped; each was added to the
    /// tombstone set so a late transaction cannot resurrect it.
    pub fn destroy_layer_tree(&mut self, root: BinderId) -> usize {
        let mut doomed = vec![root.0];
        let mut index = 0;
        while index < doomed.len() {
            let current = doomed[index];
            let children: Vec<u64> = self
                .layers
                .iter()
                .filter(|(handle, layer)| {
                    layer.parent == Some(BinderId(current)) && !doomed.contains(handle)
                })
                .map(|(handle, _)| *handle)
                .collect();
            doomed.extend(children);
            index += 1;
        }
        let mut dropped = 0usize;
        let mut released = 0u64;
        for handle in doomed {
            if let Some(buffer_released) = self.drop_layer_record(handle) {
                dropped += 1;
                released += u64::from(buffer_released);
            }
        }
        self.destroyed_layers += dropped as u64;
        self.released_buffers += released;
        if std::env::var_os("RAYDOC1_TRACE").is_some() {
            eprintln!(
                "RAYDOC1 destroy handle={:#x} layers={} buffers={} retained={} fds={}",
                root.0,
                dropped,
                released,
                self.retained_buffers(),
                self.open_buffer_fds()
            );
        }
        dropped
    }

    /// Drop one layer record, its retained buffer and frame stats, add its
    /// handle to the tombstone set and return the handle to the pool.
    ///
    /// Evicts the client `BufferCache` entry only when it still holds this
    /// exact buffer generation and no other live layer retains it: dropping
    /// `layer.latest` closes this process's memfd dup. Returns
    /// `Some(buffer_released)` when the record existed.
    ///
    /// The handle goes back to the FIFO pool because a destroyed layer that
    /// kept it leaked a pre-allocated `LAYER_HANDLE_POOL` slot (`createSurface`
    /// has no `&mut ServiceHost` to mint a node) until `layer-handle pool
    /// exhausted` -> `BLASTBufferQueue: mSurfaceControl must not be NULL` ->
    /// SIGABRT. The `destroyed` tombstone stays until `create_layer` reissues
    /// the id, so a late transaction naming the dead layer is still refused.
    fn drop_layer_record(&mut self, handle: u64) -> Option<bool> {
        let layer = self.layers.remove(&handle)?;
        self.raise_revision();
        let released = if let Some(buffer) = layer.latest.as_ref() {
            let key = (buffer.cached_token, buffer.buffer_id);
            let still_shared = self.layers.values().any(|other| {
                other.latest.as_ref().is_some_and(|b| {
                    b.cached_token == buffer.cached_token
                        && b.buffer_id == buffer.buffer_id
                        && b.cache_gen == buffer.cache_gen
                })
            });
            let matches_current = buffer.cache_gen != 0
                && self
                    .buffer_cache
                    .get(&key)
                    .is_some_and(|entry| entry.cache_gen == buffer.cache_gen);
            if matches_current && !still_shared && self.buffer_cache.remove(&key).is_some() {
                self.buffer_cache_order.retain(|k| *k != key);
            }
            true
        } else {
            false
        };
        self.stats.remove(&handle);
        self.destroyed.insert(handle);
        self.released.remove(&handle);
        self.shared.remove(&handle);
        self.handle_pool.insert(0, BinderId(handle));
        Some(released)
    }

    fn layer_root(&self, handle: u64) -> Option<u64> {
        if !self.layers.contains_key(&handle) {
            return None;
        }
        let mut current = handle;
        for _ in 0..64 {
            let Some(layer) = self.layers.get(&current) else {
                break;
            };
            let Some(parent) = layer.parent else {
                break;
            };
            if !self.layers.contains_key(&parent.0) {
                break;
            }
            current = parent.0;
        }
        Some(current)
    }

    /// Retire the released UI layers of a window that a newer drawn one
    /// replaced. The guest hangs the window's bounds layer, and every
    /// `SurfaceView` below it, under the UI layer of its first `Surface`, so
    /// the children of a retired layer move to the drawn one.
    fn reap_released(&mut self, root: BinderId) -> usize {
        if self.released.is_empty() {
            return 0;
        }
        let Some((carrier, carrier_id)) = self
            .window_ui_layer(root)
            .map(|layer| (layer.handle, layer.layer_id))
        else {
            return 0;
        };
        let doomed: Vec<BinderId> = self
            .window_ui_layers(root)
            .filter(|layer| self.released.contains(&layer.handle.0) && layer.placement.is_none())
            .filter(|layer| layer.layer_id < carrier_id)
            .map(|layer| layer.handle)
            .collect();
        for handle in &doomed {
            for child in self.layers.values_mut() {
                if child.parent == Some(*handle) {
                    child.parent = Some(carrier);
                }
            }
            self.retire_layer(*handle);
        }
        doomed.len()
    }

    /// Drop a layer that nobody can show again: its handle is released and it
    /// has no parent (`RequestedLayerState::canBeDestroyed`). Its children lose
    /// their parent, and each of them goes too when its own handle is released
    /// (`LayerLifecycleManager::onHandlesDestroyed`). A window surface stays,
    /// because the window manager owns it.
    fn destroy_unreachable(&mut self, handle: BinderId) -> usize {
        let mut queue = vec![handle];
        let mut dropped = 0;
        while let Some(handle) = queue.pop() {
            let unreachable = self.released.contains(&handle.0)
                && self
                    .layers
                    .get(&handle.0)
                    .is_some_and(|layer| layer.parent.is_none() && layer.placement.is_none());
            if !unreachable {
                continue;
            }
            for child in self.layers.values_mut() {
                if child.parent == Some(handle) {
                    child.parent = None;
                    child.can_be_root = false;
                    queue.push(child.handle);
                }
            }
            self.retire_layer(handle);
            dropped += 1;
        }
        dropped
    }

    fn retire_layer(&mut self, handle: BinderId) {
        if let Some(buffer_released) = self.drop_layer_record(handle.0) {
            self.destroyed_layers += 1;
            self.released_buffers += u64::from(buffer_released);
        }
    }

    /// The guest dropped its last reference to a layer handle. The layer goes
    /// when it has no parent, or when a newer drawn UI layer of its window
    /// replaced it. Otherwise it stays, and can still be shown.
    pub fn release_layer_handle(&mut self, handle: BinderId) -> usize {
        if self.shared.contains(&handle.0) {
            return 0;
        }
        let Some(root) = self.layer_root(handle.0) else {
            return 0;
        };
        self.released.insert(handle.0);
        match self.destroy_unreachable(handle) {
            0 => self.reap_released(BinderId(root)),
            dropped => dropped,
        }
    }

    /// Record that a guest process passed this layer handle to another one.
    pub fn share_layer_handle(&mut self, handle: BinderId) {
        if self.layers.contains_key(&handle.0) {
            self.shared.insert(handle.0);
        }
    }

    /// Set a layer's `eLayerHidden` state. `false` when the handle is not a
    /// live layer (destroyed or never created).
    pub fn set_layer_hidden(&mut self, handle: BinderId, hidden: bool) -> bool {
        self.update_layer(handle, |layer| layer.hidden = hidden)
    }

    /// Change one layer and raise the revision when the change can alter the
    /// composite. `false` when the handle is not a live layer.
    fn update_layer(&mut self, handle: BinderId, update: impl FnOnce(&mut LayerRecord)) -> bool {
        let Some(layer) = self.layers.get_mut(&handle.0) else {
            return false;
        };
        let before = CompositeInputs::of(layer);
        update(layer);
        if CompositeInputs::of(layer) != before {
            self.raise_revision();
        }
        true
    }

    fn raise_revision(&mut self) {
        self.composite_revision = self.composite_revision.saturating_add(1);
    }

    /// Remember a buffer the client sent inline so a later `client_cache_t`
    /// reference to `(owner, GraphicBuffer.id)` can be resolved.
    ///
    /// Keyed by `(owner, meta.id)` like AOSP `ClientCache::getBuffer` (`{token,
    /// id}`): separate guest processes in separate PID namespaces mint the same
    /// `GraphicBuffer::getId()` values (`0x2_0000_0000`, ...), so `owner`
    /// (`cachedBuffer.token`) keeps them separate. On a collision for the same
    /// `(owner, id)` key, the stale entry is replaced with the new buffer.
    /// Returns the assigned monotonic `cache_gen` (`0` when not cached).
    fn cache_buffer(state: &mut SurfaceState, owner: BinderId, meta: &GraphicBufferMeta) -> u64 {
        const MAX_CACHED_BUFFERS: usize = 64;
        const MAX_CACHED_BUFFERS_TOTAL: usize = 512;
        if meta.id == 0 {
            return 0;
        }
        // A descriptor limit (EMFILE) must not abort the host: an entry that
        // cannot be duplicated is simply not cached, and a later `client_cache_t`
        // reference to it is the same structured miss as an unknown id.
        let Some(fd) = meta.fd.try_clone().ok() else {
            return 0;
        };
        let key = (owner, meta.id);
        if state.buffer_cache.contains_key(&key) {
            state.buffer_cache_order.retain(|k| *k != key);
        } else {
            let owner_count = state
                .buffer_cache_order
                .iter()
                .filter(|(t, _)| *t == owner)
                .count();
            if owner_count >= MAX_CACHED_BUFFERS {
                if let Some(pos) = state.buffer_cache_order.iter().position(|(t, _)| *t == owner) {
                    let oldest = state.buffer_cache_order.remove(pos);
                    state.buffer_cache.remove(&oldest);
                }
            }
            while state.buffer_cache_order.len() >= MAX_CACHED_BUFFERS_TOTAL {
                let oldest = state.buffer_cache_order.remove(0);
                state.buffer_cache.remove(&oldest);
            }
        }
        let cache_gen = state.next_cache_gen;
        state.next_cache_gen = state.next_cache_gen.wrapping_add(1).max(1);
        state.buffer_cache_order.push(key);
        state.buffer_cache.insert(
            key,
            CachedBuffer {
                fd: Some(fd),
                width: meta.width,
                height: meta.height,
                stride: meta.stride,
                format: meta.format,
                id: meta.id,
                cache_gen,
            },
        );
        cache_gen
    }

    /// Evict a single `(token, id)` entry requested by `uncacheBuffers`.
    pub fn uncache_buffer(&mut self, owner: BinderId, id: u64) -> bool {
        let key = (owner, id);
        if self.buffer_cache.remove(&key).is_some() {
            self.buffer_cache_order.retain(|k| *k != key);
            true
        } else {
            false
        }
    }

    /// Drop every `BufferCache` entry owned by process `tag` or any of its
    /// recorded binder tokens (AOSP `ClientCache::removeProcess` on death).
    pub fn release_process_buffers(&mut self, tag: u32, owned_binders: &[BinderId]) -> usize {
        let mut released = 0usize;
        self.buffer_cache.retain(|(token, _), _| {
            let by_token = !token.is_null() && owned_binders.contains(token);
            let by_tag = token.0 & crate::host::GUEST_BINDER_TAG != 0
                && crate::atms::process_tag_of(token.0) == tag;
            if by_token || by_tag {
                released += 1;
                false
            } else {
                true
            }
        });
        if released > 0 {
            self.buffer_cache_order
                .retain(|key| self.buffer_cache.contains_key(key));
        }
        released
    }

    /// The nearest `z` and dim amount on this layer's ancestor chain.
    ///
    /// B1b feeds the kernel one flat layer list, while stock gets stacking from
    /// the layer hierarchy (`LayerHierarchy::traverseInZOrder`). A BLAST child
    /// has no `layer_state_t.z` of its own; its window surface does, and the
    /// window manager owns it. So the child takes the nearest ancestor's
    /// placement z (the old `placement_of` did the same, for x/y too). The dim
    /// layer is the window manager's, not a kernel input, so it stays here.
    #[must_use]
    fn inherited_stacking(&self, layer: &LayerRecord) -> (i32, f32) {
        const MAX_DEPTH: usize = 8;
        let mut current = layer;
        for _ in 0..MAX_DEPTH {
            if let Some(placement) = current.placement {
                return (placement.z, placement.dim_amount);
            }
            let Some(parent) = current.parent else {
                break;
            };
            let Some(next) = self.layers.get(&parent.0) else {
                break;
            };
            if next.handle == current.handle {
                break;
            }
            current = next;
        }
        (layer.geometry.z, 0.0)
    }

    /// Build the kernel's geometry input for every layer in the registry.
    ///
    /// Values come from what the transaction applier stored:
    /// * `x`/`y`/`z`/`alpha` — the window manager's [`LayerPlacement`] when the
    ///   layer has one, otherwise the guest's `layer_state_t`/`WindowInfo`;
    /// * `destinationFrame`, `crop`, `bufferCrop`, `bufferTransform`,
    ///   `transformToDisplayInverse`, `matrix` — the decoded transaction;
    /// * buffer `(w, h)` — the newest stored `LatestBuffer`;
    /// * `hidden` — `eLayerHidden` (`LayerRecord::hidden`), or a detached layer
    ///   (stock keeps it below the offscreen root, `LayerHierarchy.cpp:220-226`).
    ///
    /// `eIgnoreDestinationFrame` is always false: C1 does not decode that flag
    /// (it is not on the wire for the app windows Raydo runs), so the kernel
    /// takes the destination-frame path whenever one is set, as stock does by
    /// default (`RequestedLayerState.cpp:363`).
    fn kernel_rows(&self) -> Vec<KernelRow<'_>> {
        let id_by_handle: HashMap<u64, i32> = self
            .layers
            .iter()
            .map(|(handle, record)| (*handle, record.layer_id))
            .collect();
        let mut rows = Vec::with_capacity(self.layers.len());
        for record in self.layers.values() {
            let parent = record
                .parent
                .and_then(|handle| id_by_handle.get(&handle.0).copied());
            let (z, dim_amount) = self.inherited_stacking(record);
            let (x, y, alpha) = match record.placement {
                Some(placement) => (placement.x as f32, placement.y as f32, placement.alpha),
                None => (
                    record.geometry.x as f32,
                    record.geometry.y as f32,
                    record.alpha,
                ),
            };
            // `BufferData.crop` is the newest buffer's own crop; otherwise the
            // layer's `bufferCrop` applies (stock: `getBufferCrop`, RLS:481).
            let buffer_crop = record
                .latest
                .as_ref()
                .and_then(|buffer| buffer.crop)
                .filter(|rect| !rect_is_empty(*rect))
                .or(record.buffer_crop);
            let (crop, task_excluded) = match effective_crop(record) {
                EffectiveCrop::Crop(crop) => (crop, false),
                EffectiveCrop::Excluded => (None, true),
            };
            rows.push(KernelRow {
                record,
                buffer: record.latest.as_ref(),
                dim_amount,
                input: LayerIn {
                    id: record.layer_id,
                    parent,
                    z,
                    x,
                    y,
                    matrix: record.matrix,
                    destination_frame: record.destination_frame.map(rect_array),
                    crop: crop.map(rect_array),
                    buffer_crop: buffer_crop.map(rect_array),
                    buffer_size: record.latest.as_ref().map(|b| (b.width, b.height)),
                    buffer_transform: record.buffer_transform,
                    transform_to_display_inverse: record.transform_to_display_inverse,
                    alpha,
                    hidden: record.hidden
                        || task_excluded
                        || (record.parent.is_none() && !record.can_be_root),
                },
            });
        }
        rows
    }

    /// The layers that carry a window's own UI buffers: the window surface
    /// `root`, and one BLAST child per `Surface` the window had. `SurfaceView`
    /// layers hang below the window's bounds layer and never match.
    fn window_ui_layers(&self, root: BinderId) -> impl Iterator<Item = &LayerRecord> {
        self.layers
            .values()
            .filter(move |layer| {
                layer.handle == root
                    || (layer.parent == Some(root)
                        && (layer.name == "bbq-wrapper"
                            || (layer.name.ends_with("(BLAST)")
                                && !layer.name.starts_with("SurfaceView"))))
            })
    }

    /// The window's UI layer with the newest store.
    #[must_use]
    pub fn window_ui_layer(&self, root: BinderId) -> Option<&LayerRecord> {
        self.window_ui_layers(root)
            .filter(|layer| layer.latest.is_some())
            .max_by_key(|layer| layer.latest_generation)
    }

    /// The UI layer of the window's `Surface` that `replaced` newer ones
    /// followed (0 = the current one). Layer ids grow with every created layer.
    #[must_use]
    pub fn window_surface_layer(&self, root: BinderId, replaced: usize) -> Option<&LayerRecord> {
        let mut layers: Vec<_> = self.window_ui_layers(root).collect();
        layers.sort_by_key(|layer| std::cmp::Reverse(layer.layer_id));
        layers.into_iter().nth(replaced)
    }

    /// The newest UI layer of the window that already holds a buffer.
    #[must_use]
    pub fn window_surface_drawn_layer(&self, root: BinderId) -> Option<&LayerRecord> {
        let mut layers: Vec<_> = self.window_ui_layers(root).collect();
        layers.sort_by_key(|layer| std::cmp::Reverse(layer.layer_id));
        layers.into_iter().find(|layer| layer.latest.is_some())
    }

    /// C1's monotonic buffer store counter (0 = no frame has landed yet).
    #[must_use]
    pub fn latest_generation(&self) -> u64 {
        self.buffer_generations
    }

    /// Identity of the newest stored buffer **without copying its pixels**.
    ///
    /// A tree-only observation needs to say which frame it is bound to
    /// (`generation`, producer `frame_number`, buffer/layer ids) but never
    /// returns pixels, so it must not clone the RGBA buffer or encode a PNG
    /// (P3: capture was 34.5 ms of a 186 ms tree request). This is a pure
    /// metadata read under the caller's compositor lock.
    #[must_use]
    pub fn latest_frame_metadata(&self) -> Option<FrameMetadata> {
        self.newest_frame_layer()
            .map(|(layer, buffer)| FrameMetadata {
                layer_id: layer.layer_id,
                layer_name: layer.name.clone(),
                width: buffer.width,
                height: buffer.height,
                frame_number: buffer.frame_number,
                buffer_id: buffer.buffer_id,
                producer_id: buffer.producer_id,
                generation: layer.latest_generation,
            })
    }

    /// The layer whose newest stored buffer is the newest across all layers.
    ///
    /// A live session has one app window layer, so this is deterministic: the
    /// most recent buffer any layer posted is the frame the app drew last.
    #[must_use]
    pub fn newest_frame_layer(&self) -> Option<(&LayerRecord, &LatestBuffer)> {
        self.layers
            .values()
            .filter_map(|layer| layer.latest.as_ref().map(|buffer| (layer, buffer)))
            .max_by_key(|(layer, _)| layer.latest_generation)
    }

    /// Counts every change that can alter the composite: a stored buffer, and a
    /// layer that goes away, hides, moves, or gets another parent, crop, alpha
    /// or z, and a new display geometry. Two captures with the same revision
    /// show the same picture (except the clock of the opt-in status strip).
    ///
    /// [`Self::latest_generation`] answers another question: "was a buffer
    /// stored?". A layer that goes away does not raise it.
    #[must_use]
    pub fn composite_revision(&self) -> u64 {
        self.composite_revision
    }

    /// Copy the newest stored C1 buffer out of its memfd.
    ///
    /// This is the **Raydo C1 buffer capture** (`capture_source`): the pixels
    /// are read through this process's own duplicate of the `GraphicBuffer` fd
    /// the guest produced, not from a device framebuffer and not from the
    /// preview renderer. `None` means no buffer has landed yet.
    #[must_use]
    pub fn capture_latest(&self) -> Option<FrameCapture> {
        match self.capture_composite() {
            Ok(frame) => Some(frame),
            Err(err) => {
                // Fail closed with a named code. `None` means "no frame" to the
                // caller, so the *reason* must be visible in the host log
                // instead of the frame silently missing from the evidence.
                if !matches!(err, CompositeError::NoFrame) {
                    eprintln!("RAYDOC1 composite refused: {} ({err})", err.code());
                }
                None
            }
        }
    }

    /// Capture the newest visible buffer of `root` or one of its descendants.
    ///
    /// A window's `SurfaceControl` usually has no buffer of its own: the BLAST
    /// child layer it parents holds the drawn pixels.
    pub fn capture_window_layer(
        &self,
        root: BinderId,
    ) -> Result<FrameCapture, CompositeError> {
        let mut queue = vec![root.0];
        let mut seen = std::collections::HashSet::new();
        let mut chosen: Option<&LayerRecord> = None;
        let mut index = 0;
        while index < queue.len() && seen.len() < MAX_COMPOSITE_LAYERS {
            let handle = queue[index];
            index += 1;
            if !seen.insert(handle) {
                continue;
            }
            let Some(record) = self.layers.get(&handle) else {
                continue;
            };
            for child in self.layers.values() {
                if child.parent == Some(record.handle) {
                    queue.push(child.handle.0);
                }
            }
            if record.hidden || record.latest.is_none() {
                continue;
            }
            if chosen.map_or(true, |best| record.latest_generation > best.latest_generation) {
                chosen = Some(record);
            }
        }
        let record = chosen.ok_or(CompositeError::NoFrame)?;
        let buffer = record.latest.as_ref().ok_or(CompositeError::NoFrame)?;
        Self::capture_layer(record, buffer, self.composite_revision)
    }

    /// The frame the app shows: **every visible layer in z-order**, composited.
    ///
    /// W35 replaces the W10/W32 "newest buffer of one layer" rule. A dialog,
    /// popup or menu is its own top-level `TYPE_APPLICATION` window with its own
    /// compositor layer and a frame above the Activity (W32 §1), so capturing
    /// one layer loses it. The inputs are the state C1 already decoded:
    ///
    /// * pixels — each layer's newest stored `GraphicBuffer` (memfd);
    /// * crop — `BufferData.crop`/`layer_state_t.bufferCrop` (empty = whole
    ///   buffer);
    /// * position/z — the window manager's placement when the layer is a window
    ///   surface ([`LayerPlacement`], pushed on `relayout`), else the client's
    ///   own `layer_state_t.x/y/z`;
    /// * alpha — `WindowManager.LayoutParams.alpha` (window layers) or
    ///   `gui::WindowInfo.alpha` for a layer the guest positions itself;
    /// * dim — the dialog's `FLAG_DIM_BEHIND` + `dimAmount` from the host's own
    ///   `LayoutParams`. The image sends those two values (never a dim layer:
    ///   the dim layer is the *window manager's*, `mDimLayer` in the real
    ///   `WindowManagerService`, and the window manager is the host here), so
    ///   the dim is drawn per its flags: the canvas already drawn is darkened by
    ///   `dimAmount` before the window above it is drawn. Stock bounds the dim
    ///   layer to the display, so the whole canvas is dimmed.
    ///
    /// The canvas is the union of the visible layer frames. A single full-window
    /// layer at the origin passes through unchanged (its own stride included),
    /// so a one-layer session's frame stays byte-identical to W10–W32.
    ///
    /// Every guest-controlled shape is bounded ([`MAX_COMPOSITE_LAYERS`],
    /// [`MAX_COMPOSITE_INPUT_BYTES`], the S7 [`MAX_BUFFER_DIMENSION`]/
    /// [`MAX_BUFFER_BYTES`] ceilings); a refusal is a structured
    /// [`CompositeError`], never a blank or partial frame.
    ///
    /// Agent captures (`raydo observe`, scenarios, MCP) read the real pixels.
    /// App-facing captures mask `FLAG_SECURE` windows through
    /// [`Self::capture_composite_secure_masked`].
    pub fn capture_composite(&self) -> Result<FrameCapture, CompositeError> {
        self.capture_composite_inner(false)
    }

    /// Composite for an app-facing consumer (`MediaProjection`, virtual
    /// display, `UiAutomation.takeScreenshot`): visible `FLAG_SECURE` layers
    /// are painted opaque black.
    pub fn capture_composite_secure_masked(&self) -> Result<FrameCapture, CompositeError> {
        self.capture_composite_inner(true)
    }

    fn capture_composite_inner(&self, mask_secure: bool) -> Result<FrameCapture, CompositeError> {
        // B1b: where pixels go is decided by the vendored Android 14 SurfaceFlinger
        // geometry (`raydo_sfgeom`), not by `placement_of`/`drawn_region`/a local
        // canvas sort. C1 still decodes the wire, owns the buffers, and supplies
        // the window manager's placement (x/y/z/alpha/dim) as kernel *inputs*.
        //
        // One display: WMS rotates the display frame and the app draws in the
        // rotated coordinate space, so `rotation_flags` is 0 and the display
        // viewport is `self.display` (the current rotated area, W58).
        let rows = self.kernel_rows();
        let inputs: Vec<LayerIn> = rows.iter().map(|row| row.input).collect();
        let mut snapshots = raydo_sfgeom::compute(
            &inputs,
            Display {
                width: self.display.width.max(0).unsigned_abs(),
                height: self.display.height.max(0).unsigned_abs(),
                rotation_flags: 0,
            },
        );
        for (row, snapshot) in rows.iter().zip(snapshots.iter_mut()) {
            if let (Some(placement), Some(_)) = (row.record.placement, row.record.destination_frame) {
                apply_parent_translation(snapshot, placement.x as f32, placement.y as f32);
            }
        }

        let mut placed: Vec<Placed<'_>> = Vec::new();
        for (row, snapshot) in rows.iter().zip(snapshots) {
            let Some(buffer) = row.buffer else {
                // No pixels (a window surface or a destroyed layer): its geometry
                // still matters to its children, which the kernel already used.
                continue;
            };
            // `hidden_by_policy` is the kernel's inherited hidden bit (stock
            // LayerSnapshotBuilder.cpp:717-719): own hidden, an ancestor's
            // hidden, or an ancestor's invalid transform.
            if snapshot.hidden_by_policy || snapshot.alpha <= 0.0 {
                continue;
            }
            if snapshot.invalid_transform {
                // No old-path fallback: a singular transform is not drawn and the
                // reason is a structured trace line (stock resets it and hides
                // the layer, LayerSnapshotBuilder.cpp:950-976).
                if std::env::var_os("RAYDOC1_TRACE").is_some() {
                    eprintln!(
                        "RAYDOC1 snapshot-skip layer={} invalidTransform=1 geom={:?} name={:?}",
                        row.record.layer_id, snapshot.geom_transform, row.record.name
                    );
                }
                continue;
            }
            let source = source_crop(&snapshot, buffer);
            let extent = if is_yuv420(buffer.format) && row.record.destination_frame.is_some() {
                (0, 0, buffer.width, buffer.height)
            } else {
                source
            };
            let dest = placed_rect_from_kernel(&snapshot, extent);
            placed.push(Placed {
                row,
                snapshot,
                source,
                dest,
            });
        }
        if placed.is_empty() {
            return Err(CompositeError::NoFrame);
        }
        if placed.len() > MAX_COMPOSITE_LAYERS {
            return Err(CompositeError::TooManyLayers {
                layers: placed.len(),
                max: MAX_COMPOSITE_LAYERS,
            });
        }
        // Bottom-to-top: the kernel's ascending (z, id) draw order. The id is the
        // C1 layer id, which is the same stable tie-break the old path used.
        placed.sort_by_key(|p| (p.snapshot.draw_order, p.row.record.layer_id));

        let mut min_x = i64::MAX;
        let mut min_y = i64::MAX;
        let mut max_x = i64::MIN;
        let mut max_y = i64::MIN;
        let mut input_bytes = 0u64;
        for p in &placed {
            if let Some(clipped) = clip_to_display(p.dest, self.display) {
                min_x = min_x.min(clipped.0);
                min_y = min_y.min(clipped.1);
                max_x = max_x.max(clipped.2);
                max_y = max_y.max(clipped.3);
            }
            let bytes = checked_buffer_bytes_for_format(
                p.row.buffer.expect("placed has a buffer").format,
                p.row.buffer.expect("placed has a buffer").width,
                p.row.buffer.expect("placed has a buffer").height,
                p.row.buffer.expect("placed has a buffer").stride,
            )
            .ok_or(CompositeError::CanvasTooLarge {
                width: i64::from(p.row.buffer.expect("placed has a buffer").width),
                height: i64::from(p.row.buffer.expect("placed has a buffer").height),
            })?;
            input_bytes = input_bytes.saturating_add(bytes);
        }
        if min_x == i64::MAX {
            // Every visible layer lies entirely outside the display.
            return Err(CompositeError::NoFrame);
        }
        let canvas_width = max_x - min_x;
        let canvas_height = max_y - min_y;
        if canvas_width <= 0 || canvas_height <= 0 {
            return Err(CompositeError::NoFrame);
        }
        if canvas_width > i64::from(MAX_BUFFER_DIMENSION)
            || canvas_height > i64::from(MAX_BUFFER_DIMENSION)
        {
            return Err(CompositeError::CanvasTooLarge {
                width: canvas_width,
                height: canvas_height,
            });
        }
        let row_bytes = (canvas_width as u64).saturating_mul(4);
        let bytes = row_bytes.saturating_mul(canvas_height as u64);
        if bytes > MAX_BUFFER_BYTES {
            return Err(CompositeError::BytesTooLarge {
                bytes,
                max: MAX_BUFFER_BYTES,
            });
        }
        if input_bytes > MAX_COMPOSITE_INPUT_BYTES {
            return Err(CompositeError::BytesTooLarge {
                bytes: input_bytes,
                max: MAX_COMPOSITE_INPUT_BYTES,
            });
        }

        // One layer, at the origin, whole buffer, opaque: the W10-W32
        // pass-through (the buffer's own stride is preserved). The kernel's
        // dest rect is exactly the buffer rect and no crop/dim applies.
        if placed.len() == 1 {
            let p = &placed[0];
            let buffer = p.row.buffer.expect("placed has a buffer");
            let full_buffer = p.source == (0, 0, buffer.width, buffer.height);
            if p.dest == (0, 0, i64::from(buffer.width), i64::from(buffer.height))
                && full_buffer
                && p.row.dim_amount <= 0.0
                && p.snapshot.alpha >= 1.0
                && !(mask_secure && self.is_layer_secure(p.row.record))
            {
                let mut frame = Self::capture_layer(p.row.record, buffer, self.composite_revision)?;
                if let (Some(strip), Some(chrome)) = (
                    &self.status_strip,
                    self.inherited_chrome(p.row.record).filter(|chrome| chrome.is_app),
                ) {
                    let state = strip
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    crate::status_strip::draw_status_strip(
                        &mut frame.rgba,
                        frame.row_bytes,
                        frame.width,
                        frame.height,
                        0,
                        0,
                        self.display.width,
                        &state,
                        chrome,
                        crate::status_strip::host_now_ms(),
                    );
                    frame.change_hash = strip_change_hash(frame.pixel_hash, chrome);
                    let (pixel_hash, non_zero_pixels) = frame_hash(&frame.rgba);
                    frame.pixel_hash = pixel_hash;
                    frame.non_zero_pixels = non_zero_pixels;
                }
                return Ok(frame);
            }
        }

        let width = canvas_width as u32;
        let height = canvas_height as u32;
        let row = width as usize * 4;
        // One line per composited frame under `RAYDOC1_TRACE=1`: the kernel's
        // snapshot for every layer that draws (the B1b replacement for the old
        // placement/crop line).
        if std::env::var_os("RAYDOC1_TRACE").is_some() {
            let list: Vec<String> = placed
                .iter()
                .map(|p| {
                    let buffer = p.row.buffer.expect("placed has a buffer");
                    format!(
                        "layer{}(buf={}x{} geom={:?} transformed={:?} cropped={:?} \
                         bufferCrop={:?} alpha={:.3} draw={} dest=[{},{}+{}x{}]{} parent={:?} \
                         name={:?})",
                        p.row.record.layer_id,
                        buffer.width,
                        buffer.height,
                        p.snapshot.geom_transform,
                        p.snapshot.transformed_bounds,
                        p.snapshot.cropped_buffer_size,
                        p.snapshot.buffer_crop,
                        p.snapshot.alpha,
                        p.snapshot.draw_order,
                        p.dest.0,
                        p.dest.1,
                        p.dest.2 - p.dest.0,
                        p.dest.3 - p.dest.1,
                        if p.row.dim_amount > 0.0 {
                            format!(" dim={}", p.row.dim_amount)
                        } else {
                            String::new()
                        },
                        p.row.record.parent.map(|h| h.0),
                        p.row.record.name
                    )
                })
                .collect();
            eprintln!(
                "RAYDOC1 composite {}x{} origin=({},{}) of {}",
                width,
                height,
                min_x,
                min_y,
                list.join(" + ")
            );
        }
        let strip_chrome = placed
            .iter()
            .rev()
            .find_map(|p| self.inherited_chrome(p.row.record).filter(|chrome| chrome.is_app));
        let mut canvas = vec![0u8; row * height as usize];
        let (top_layer, top_buffer) = {
            let last = placed.last().expect("non-empty");
            (
                last.row.record.layer_id,
                last.row.buffer.expect("placed has a buffer"),
            )
        };
        let mut drawn = 0u32;
        for p in placed {
            if p.row.dim_amount > 0.0 && drawn > 0 {
                dim_canvas(&mut canvas, p.row.dim_amount.clamp(0.0, 1.0));
            }
            let spec = DrawSpec {
                crop: p.source,
                dst_x: p.dest.0 - min_x,
                dst_y: p.dest.1 - min_y,
                dst_w: (p.dest.2 - p.dest.0).max(0) as u32,
                dst_h: (p.dest.3 - p.dest.1).max(0) as u32,
                alpha: (p.snapshot.alpha.clamp(0.0, 1.0) * 255.0).round() as u32,
            };
            if mask_secure && self.is_layer_secure(p.row.record) {
                fill_black_layer(&mut canvas, row, width, height, &spec);
                drawn += 1;
                continue;
            }
            let buffer = p.row.buffer.expect("placed has a buffer");
            let (pixels, src_stride) = layer_rgba(p.row.record.layer_id, buffer)?;
            if p.row.record.buffer_transform & 4 != 0 && std::env::var_os("RAYDOC1_TRACE").is_some()
            {
                // Known B1b gap: a 90-degree buffer rotation is carried by the
                // kernel's size/bounds, but the blit below does not rotate pixel
                // data. No live Raydo surface sets it; logged, never silent.
                eprintln!(
                    "RAYDOC1 snapshot-buffer-transform layer={} flags={} (pixel rotation not \
                     implemented; drawn unrotated)",
                    p.row.record.layer_id, p.row.record.buffer_transform
                );
            }
            blend_layer(&mut canvas, row, width, height, &pixels, src_stride, &spec);
            drawn += 1;
        }
        let mut change_hash = None;
        if let (Some(strip), Some(chrome)) = (&self.status_strip, strip_chrome) {
            change_hash = Some(strip_change_hash(frame_hash(&canvas).0, chrome));
            let state = strip
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::status_strip::draw_status_strip(
                &mut canvas,
                row,
                width,
                height,
                min_x,
                min_y,
                self.display.width,
                &state,
                chrome,
                crate::status_strip::host_now_ms(),
            );
        }
        let (pixel_hash, non_zero_pixels) = frame_hash(&canvas);
        Ok(FrameCapture {
            layer_id: top_layer,
            layer_name: format!("composite({drawn})"),
            width,
            height,
            // The composite's rows are packed: `width * 4` bytes, no stride
            // padding.
            stride: width,
            format: 1,
            frame_number: top_buffer.frame_number,
            buffer_id: top_buffer.buffer_id,
            producer_id: top_buffer.producer_id,
            generation: self.buffer_generations,
            revision: self.composite_revision,
            row_bytes: row,
            rgba: canvas,
            pixel_hash,
            change_hash: change_hash.unwrap_or(pixel_hash),
            non_zero_pixels,
            layers: drawn,
            composite: true,
        })
    }

    /// The pre-W35 capture: one layer's stored buffer, read in full.
    fn capture_layer(
        layer: &LayerRecord,
        buffer: &LatestBuffer,
        revision: u64,
    ) -> Result<FrameCapture, CompositeError> {
        let (pixels, stride, format) = if is_yuv420(buffer.format)
            || buffer.format == HAL_PIXEL_FORMAT_RGB_565
            || buffer.format == HAL_PIXEL_FORMAT_RGBX_8888
        {
                let (rgba, stride) = layer_rgba(layer.layer_id, buffer)?;
                (rgba, stride, HAL_PIXEL_FORMAT_RGBA_8888)
            } else {
            let rgba = read_buffer_pixels(buffer).ok_or(CompositeError::Unreadable {
                layer_id: layer.layer_id,
            })?;
            (rgba, buffer.stride, buffer.format)
        };
        let row = stride as usize * 4;
        let (pixel_hash, non_zero_pixels) = frame_hash(&pixels);
        Ok(FrameCapture {
            layer_id: layer.layer_id,
            layer_name: layer.name.clone(),
            width: buffer.width,
            height: buffer.height,
            stride,
            format,
            frame_number: buffer.frame_number,
            buffer_id: buffer.buffer_id,
            producer_id: buffer.producer_id,
            generation: layer.latest_generation,
            revision,
            row_bytes: row,
            rgba: pixels,
            pixel_hash,
            change_hash: pixel_hash,
            non_zero_pixels,
            layers: 1,
            composite: false,
        })
    }

    pub fn set_layer_task_crop(&mut self, handle: BinderId, task_crop: Option<Rect>) -> bool {
        self.update_layer(handle, |layer| layer.task_crop = task_crop)
    }

    /// Record the window manager's placement for a layer (W35).
    ///
    /// Called on every `relayout` so a dialog's frame, a window's z-order and the
    /// dim amount follow the window, not the guest's own transaction. Returns
    /// `false` when the handle is not a layer of this registry.
    pub fn set_layer_placement(&mut self, handle: BinderId, placement: LayerPlacement) -> bool {
        self.update_layer(handle, |layer| layer.placement = Some(placement))
    }

    pub fn place_drag_shadow(
        &mut self,
        handle: BinderId,
        x: i32,
        y: i32,
        z: i32,
        alpha: f32,
    ) -> bool {
        self.update_layer(handle, |layer| {
            layer.parent = None;
            layer.can_be_root = true;
            layer.hidden = false;
            layer.placement = Some(LayerPlacement {
                x,
                y,
                z,
                alpha,
                dim_amount: 0.0,
                secure: false,
            });
        })
    }

    /// Record the owning window's status bar chrome bits for a bound layer.
    pub fn set_layer_chrome(
        &mut self,
        handle: BinderId,
        chrome: crate::status_strip::WindowChrome,
    ) -> bool {
        let redraws_strip = self.status_strip.is_some()
            && self
                .layer(handle)
                .is_some_and(|layer| layer.chrome != Some(chrome));
        if redraws_strip {
            self.raise_revision();
        }
        self.update_layer(handle, |layer| layer.chrome = Some(chrome))
    }

    /// Install or remove the opt-in status bar strip; `None` keeps capture
    /// pixel-identical and does no strip work.
    pub fn set_status_strip(
        &mut self,
        strip: Option<std::sync::Arc<std::sync::Mutex<crate::status_strip::StatusStripState>>>,
    ) {
        self.status_strip = strip;
        self.raise_revision();
    }

    /// True while the opt-in status bar strip is installed.
    #[must_use]
    pub const fn status_strip_enabled(&self) -> bool {
        self.status_strip.is_some()
    }

    /// Create a host-owned RGBA_8888 layer with one already-rendered buffer,
    /// for a SystemUI-style overlay (the pinned PiP menu). The layer has no
    /// parent and carries its own placement, so it draws above the app windows
    /// at the requested z without touching any guest window or surface.
    pub fn create_host_layer(
        &mut self,
        name: &str,
        placement: LayerPlacement,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Option<BinderId> {
        use std::io::Write as _;
        let bytes = checked_buffer_bytes(width, height, width)?;
        if bytes != rgba.len() as u64 {
            return None;
        }
        let memfd = raydo_parcel::ParcelFd::memfd_sized("raydo-host-overlay", bytes).ok()?;
        let mut writer = std::fs::File::from(memfd.try_clone().ok()?.into_owned());
        writer.write_all(rgba).ok()?;
        writer.flush().ok()?;
        let fd = memfd.into_owned();
        let (handle, _layer_id) = self.create_layer(
            name,
            width,
            height,
            HAL_PIXEL_FORMAT_RGBA_8888,
            0,
            None,
        )?;
        self.buffer_generations = self.buffer_generations.saturating_add(1);
        let generation = self.buffer_generations;
        let record = self.layers.get_mut(&handle.0)?;
        record.placement = Some(placement);
        record.alpha = 1.0;
        record.latest = Some(LatestBuffer {
            fd,
            width,
            height,
            stride: width,
            format: HAL_PIXEL_FORMAT_RGBA_8888,
            frame_number: generation,
            buffer_id: generation,
            cached_token: BinderId(0),
            cache_gen: 0,
            producer_id: 0,
            crop: None,
        });
        record.latest_generation = generation;
        record.transactions += 1;
        record.posted_frames.push(generation);
        self.raise_revision();
        Some(handle)
    }

    /// A layer by its handle binder.
    #[must_use]
    pub fn layer(&self, handle: BinderId) -> Option<&LayerRecord> {
        self.layers.get(&handle.0)
    }

    /// `true` when a **visible** window with `FLAG_SECURE` is on screen.
    ///
    /// `FLAG_SECURE` is the window manager's (`LayoutParams.flags`), so the
    /// compositor learns it from [`Self::set_layer_placement`] on every
    /// `relayout`; a layer the guest positions itself has no placement and can
    /// never be marked secure (so it cannot hide a secure window either). The
    /// live view publishes a blank frame while this is true instead of the app's
    /// pixels ([`FLAG_SECURE`]).
    #[must_use]
    pub fn has_secure_window(&self) -> bool {
        self.layers
            .values()
            .any(|layer| layer.placement.is_some_and(|placement| placement.secure) && !layer.hidden)
    }

    fn is_layer_secure(&self, layer: &LayerRecord) -> bool {
        const MAX_DEPTH: usize = 8;
        let mut current = layer;
        for _ in 0..MAX_DEPTH {
            if current.placement.is_some_and(|placement| placement.secure) {
                return true;
            }
            let Some(parent) = current.parent else {
                break;
            };
            let Some(next) = self.layers.get(&parent.0) else {
                break;
            };
            if next.handle == current.handle {
                break;
            }
            current = next;
        }
        false
    }

    /// `true` when `root`, an ancestor, or a descendant layer is a visible
    /// `FLAG_SECURE` window layer.
    #[must_use]
    pub fn layer_is_secure(&self, root: BinderId) -> bool {
        let secure = |record: &LayerRecord| {
            record.placement.is_some_and(|placement| placement.secure) && !record.hidden
        };
        let mut current = Some(root);
        for _ in 0..8 {
            let Some(record) = current.and_then(|handle| self.layers.get(&handle.0)) else {
                break;
            };
            if secure(record) {
                return true;
            }
            current = record.parent;
        }
        let mut queue = vec![root.0];
        let mut seen = std::collections::HashSet::new();
        while let Some(handle) = queue.pop() {
            if !seen.insert(handle) {
                continue;
            }
            let Some(record) = self.layers.get(&handle) else {
                continue;
            };
            if secure(record) {
                return true;
            }
            for child in self.layers.values() {
                if child.parent == Some(record.handle) {
                    queue.push(child.handle.0);
                }
            }
        }
        false
    }

    /// The status bar chrome bits of `layer` or its nearest ancestor window
    /// surface (the buffer may sit on a BLAST child layer).
    fn inherited_chrome(&self, layer: &LayerRecord) -> Option<crate::status_strip::WindowChrome> {
        const MAX_DEPTH: usize = 8;
        let mut current = layer;
        for _ in 0..MAX_DEPTH {
            if let Some(chrome) = current.chrome {
                return Some(chrome);
            }
            let Some(parent) = current.parent else {
                break;
            };
            let Some(next) = self.layers.get(&parent.0) else {
                break;
            };
            if next.handle == current.handle {
                break;
            }
            current = next;
        }
        None
    }

    /// Every layer (callers should key by handle; the map order is not a
    /// contract).
    pub fn layers(&self) -> impl Iterator<Item = &LayerRecord> + '_ {
        self.layers.values()
    }

    /// The newest buffer for `handle`, the thing the live-frame capture reads.
    #[must_use]
    pub fn latest_buffer(&self, handle: BinderId) -> Option<&LatestBuffer> {
        self.layers.get(&handle.0).and_then(|l| l.latest.as_ref())
    }

    /// Reverse calls produced so far. The host drains them; tests can read them
    /// directly to assert the release callback without a guest.
    pub fn take_deliveries(&mut self) -> Vec<PendingDelivery> {
        let now = Instant::now();
        let mut out = Vec::new();
        for (due, delivery) in std::mem::take(&mut self.paced) {
            if due <= now {
                out.push(delivery);
            } else {
                self.paced.push((due, delivery));
            }
        }
        out.append(&mut self.deliveries);
        out
    }

    /// When the next paced buffer release is due.
    #[must_use]
    pub fn next_delivery_deadline(&self) -> Option<Instant> {
        self.paced.iter().map(|(due, _)| *due).min()
    }

    fn deliver_at(&mut self, due: Option<Instant>, delivery: PendingDelivery) {
        match due {
            Some(due) => self.paced.push((due, delivery)),
            None => self.deliveries.push(delivery),
        }
    }

    fn take_handle(&mut self) -> Option<BinderId> {
        self.handle_pool.pop()
    }

    /// Create a layer record and return `(layer-handle binder, layer id)` (W5).
    ///
    /// This is the **one** allocation path for layers. `createSurface` uses it
    /// for the client's own layers (BLAST's `bbq-wrapper` child), and
    /// `IWindowSession.relayout` uses it to bind the window's `SurfaceControl`
    /// to a real record, so the parent handle BLAST passes to `createSurface`
    /// and every transaction the client applies against a layer handle land in
    /// this registry.
    ///
    /// `None` means the bounded handle pool is exhausted; the caller reports
    /// that as a structured error rather than inventing an id.
    pub fn create_layer(
        &mut self,
        name: &str,
        width: u32,
        height: u32,
        format: i32,
        flags: i32,
        parent: Option<BinderId>,
    ) -> Option<(BinderId, i32)> {
        let handle = self.take_handle()?;
        // A recycled handle is a *new* layer: it must not stay tombstoned.
        self.destroyed.remove(&handle.0);
        self.released.remove(&handle.0);
        let layer_id = self.next_layer_id;
        self.next_layer_id += 1;
        let record = LayerRecord {
            handle,
            layer_id,
            name: name.to_string(),
            width,
            height,
            format,
            flags,
            parent,
            latest: None,
            latest_listener: BinderId(0),
            transactions: 0,
            posted_frames: Vec::new(),
            latest_generation: 0,
            latest_stored_ns: 0,
            next_refresh: None,
            geometry: LayerGeometry::default(),
            alpha: 1.0,
            placement: None,
            chrome: None,
            destination_frame: None,
            crop: None,
            task_crop: None,
            buffer_crop: None,
            buffer_transform: 0,
            transform_to_display_inverse: false,
            matrix: [1.0, 0.0, 0.0, 1.0],
            hidden: false,
            can_be_root: true,
        };
        self.layers.insert(handle.0, record);
        self.stats.entry(handle.0).or_default();
        Some((handle, layer_id))
    }
}

/// The `ISurfaceComposerClient` node.
pub struct SurfaceClientService {
    state: Arc<Mutex<SurfaceState>>,
    display: DisplayDescriptor,
}

impl SurfaceClientService {
    /// Serve `state` for `display`.
    #[must_use]
    pub fn new(state: Arc<Mutex<SurfaceState>>, display: DisplayDescriptor) -> Self {
        Self { state, display }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SurfaceState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ServiceObject for SurfaceClientService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[crate::value::Value],
    ) -> SResult<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        self.lock().take_deliveries()
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        self.lock().next_delivery_deadline()
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> SResult<bool> {
        if interface != CLIENT_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            codes::CREATE_SURFACE => {
                let name = data.read_string16().map_err(perr)?.unwrap_or_default();
                let flags = data.read_int32().map_err(perr)?;
                let parent = data.read_strong_binder().map_err(perr)?;
                // `Parcel::writeParcelable(LayerMetadata)`: non-null marker,
                // then `count`, then `(uint32 key, byte[] value)` pairs.
                read_layer_metadata(data)?;

                let mut state = self.lock();
                let (handle, layer_id) = state
                    .create_layer(&name, 0, 0, 0, flags, parent)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: CLIENT_DESCRIPTOR.to_string(),
                        method: "createSurface".into(),
                        detail: format!(
                            "layer-handle pool exhausted ({} handles); a real compositor allocates one per layer",
                            LAYER_HANDLE_POOL
                        ),
                    })?;

                exception::write_no_exception(reply);
                // `CreateSurfaceResult` is an AIDL parcelable: marker 1, then
                // the inline size word, then
                // IBinder handle, int layerId, String layerName, int transformHint.
                // The binder must be written directly into the reply, not
                // copied out of a scratch parcel (see `write_aidl_parcelable`).
                write_aidl_parcelable(reply, |p| {
                    write_create_surface_result(p, handle, layer_id, &name, 0)
                })?;
                Ok(true)
            }
            codes::CLEAR_LAYER_FRAME_STATS => {
                let handle = data.read_strong_binder().map_err(perr)?;
                if let Some(handle) = handle {
                    self.lock().stats.remove(&handle.0);
                    if let Some(layer) = self.lock().layers.get_mut(&handle.0) {
                        layer.posted_frames.clear();
                    }
                }
                exception::write_no_exception(reply);
                Ok(true)
            }
            codes::GET_LAYER_FRAME_STATS => {
                let handle = data.read_strong_binder().map_err(perr)?;
                let stats = handle
                    .and_then(|h| self.lock().stats.get(&h.0).cloned())
                    .unwrap_or_default();
                exception::write_no_exception(reply);
                write_frame_stats(reply, &stats, self.display.period_ns());
                Ok(true)
            }
            codes::MIRROR_SURFACE | codes::MIRROR_DISPLAY | codes::GET_SCHEDULING_POLICY => {
                Err(ServiceError::UnsupportedAndroidApi {
                    interface: CLIENT_DESCRIPTOR.to_string(),
                    code,
                    method: method_name(code)
                        .unwrap_or("mirror/getSchedulingPolicy")
                        .into(),
                })
            }
            _ => Err(ServiceError::UnsupportedAndroidApi {
                interface: CLIENT_DESCRIPTOR.to_string(),
                code,
                method: method_name(code).map_or_else(|| format!("code {code}"), str::to_string),
            }),
        }
    }
}

impl DisplayDescriptor {
    /// The 60 Hz vblank period the frame clock uses (kept here so the client
    /// node can answer `getLayerFrameStats.refreshPeriodNano` without importing
    /// the clock module).
    #[must_use]
    pub fn period_ns(self) -> i64 {
        crate::display_events::PERIOD_NS_60HZ
    }
}

/// Best-effort method name for the structured-unsupported record.
#[must_use]
pub fn method_name(code: u32) -> Option<&'static str> {
    Some(match code {
        codes::CREATE_SURFACE => "createSurface",
        codes::CLEAR_LAYER_FRAME_STATS => "clearLayerFrameStats",
        codes::GET_LAYER_FRAME_STATS => "getLayerFrameStats",
        codes::MIRROR_SURFACE => "mirrorSurface",
        codes::MIRROR_DISPLAY => "mirrorDisplay",
        codes::GET_SCHEDULING_POLICY => "getSchedulingPolicy",
        _ => return None,
    })
}

fn perr(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::Internal(format!("{CLIENT_DESCRIPTOR}: parcel: {e}"))
}

/// Write an AIDL `Parcelable` body into `reply` as `(marker, size, fields...)`.
///
/// The size word has to be known before the body, so the fields are measured in
/// a scratch parcel first and then **written again into the reply through the
/// normal `Parcel` writers**. Copying the marshalled scratch bytes instead
/// (what C1 originally did) loses the reply parcel's object-table entry for the
/// binder: the guest's libbinder then reads a `flat_binder_object` at an offset
/// that is not in the object list and reports
/// `Attempt to read object ... that is not in the object list`, which is what
/// made `SurfaceComposerClient::createSurface` fail with `UNKNOWN_ERROR` while
/// every in-process `raydo-parcel` test still passed (W5).
fn write_aidl_parcelable(
    reply: &mut Parcel,
    write: impl Fn(&mut Parcel) -> std::result::Result<(), raydo_parcel::ParcelError>,
) -> SResult<()> {
    let mut scratch = Parcel::new();
    write(&mut scratch).map_err(perr)?;
    let size = scratch.data_size();
    reply.write_int32(1); // AIDL parcelable / typed-object marker
    reply.write_int32(size as i32);
    write(reply).map_err(perr)
}

/// Build the `CreateSurfaceResult` body (the fields after the size word).
fn write_create_surface_result(
    p: &mut Parcel,
    handle: BinderId,
    layer_id: i32,
    name: &str,
    transform_hint: u32,
) -> std::result::Result<(), raydo_parcel::ParcelError> {
    p.write_strong_binder(handle);
    p.write_int32(layer_id);
    p.write_string16(name)?;
    p.write_uint32(transform_hint);
    Ok(())
}

fn write_words(parcel: &mut Parcel, bytes: &[u8]) {
    for word in bytes.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..word.len()].copy_from_slice(word);
        parcel.write_int32(i32::from_le_bytes(buf));
    }
}

/// Encode `gui::FrameStats` as the client reads it: AIDL marker + size word,
/// `long refreshPeriod`, then three `long[]` (`desired`, `actual`,
/// `frameReady`).
fn write_frame_stats(parcel: &mut Parcel, stats: &FrameStats, period_ns: i64) {
    let mut body = Parcel::new();
    body.write_int64(period_ns);
    body.write_int64_array(Some(&stats.posted)).ok();
    body.write_int64_array(Some(&stats.actual)).ok();
    body.write_int64_array(Some(&stats.frame_ready)).ok();
    let bytes = body.marshall();
    parcel.write_int32(1);
    parcel.write_int32(bytes.len() as i32);
    write_words(parcel, &bytes);
}

/// Install the `ISurfaceComposerClient` node and return the shared state.
///
/// `createConnection` (`android.gui.ISurfaceComposer`, code 3) answers
/// `state.client_binder`; the composer node is installed by
/// [`crate::compositor_client::install`].
pub fn install(
    host: &mut crate::host::ServiceHost,
    display: DisplayDescriptor,
) -> Arc<Mutex<SurfaceState>> {
    // Pre-allocate handles because `createSurface` cannot register a binder
    // (`raw_transact` has no `&mut ServiceHost`). A bounded pool is honest: the
    // error says the pool is exhausted rather than fabricating an id.
    let pool = (0..LAYER_HANDLE_POOL)
        .map(|_| host.register_aux(LAYER_HANDLE_DESCRIPTOR))
        .collect::<Vec<_>>();
    let state = Arc::new(Mutex::new(SurfaceState::new(BinderId(0), pool, display)));
    let binder = host.register_dynamic(
        CLIENT_DESCRIPTOR,
        Box::new(SurfaceClientService::new(Arc::clone(&state), display)),
    );
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .client_binder = binder;
    host.set_compositor(Arc::clone(&state));
    state
}

/// Decode the legacy `SET_TRANSACTION_STATE` parcel and apply it to `state`.
///
/// This is called from [`crate::compositor_client::SurfaceComposerService`]
/// because the same `SurfaceFlinger` binder serves both the AIDL interface and
/// the legacy transaction path.
pub fn apply_transaction_state(
    state: &Arc<Mutex<SurfaceState>>,
    data: &mut Parcel,
    reply: &mut Parcel,
) -> SResult<bool> {
    let transaction = match read_transaction_state(data) {
        Ok(t) => t,
        Err(e) => {
            // Diagnostic (opt-in): dump the request parcel that failed to
            // decode so a wire-shape mismatch can be compared with the
            // decoder. Off by default: a failed transaction already produces a
            // structured `UNSUPPORTED_ANDROID_API` line.
            if std::env::var_os("RAYDO_W5_DUMP").is_some() {
                let mut probe = data.clone();
                probe.set_data_position(0);
                let bytes = probe.marshall();
                eprintln!(
                    "Raydo W5: setTransactionState decode failed size={} at pos {}: {e}; bytes={:02x?}",
                    bytes.len(),
                    data.data_position(),
                    bytes
                );
            }
            return Err(e);
        }
    };
    let mut s = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    s.transactions_decoded += 1;
    let latch_time = now_ns();
    let dbg = std::env::var_os("RAYDO_W5_BUF").is_some();
    let mut delivered: HashSet<(u64, i64)> = HashSet::new();
    let mut completions: Vec<LayerCompletion> = Vec::new();
    for composer in &transaction.composers {
        let handle = composer.surface.map_or(0, |handle| handle.0);
        let before = s.layers.get(&handle).map(CompositeInputs::of);
        completions.extend(apply_layer_state(
            &mut s,
            composer,
            transaction.desired_present_time,
            latch_time,
            &mut delivered,
        ));
        if s.layers.get(&handle).map(CompositeInputs::of) != before {
            s.raise_revision();
        }
    }
    let mut grouped: Vec<GroupedCompletion> = Vec::new();
    for completion in completions {
        if let Some(group) = grouped.iter_mut().find(|group| {
            group.listener == completion.listener
                && group.callback_ids == completion.callback_ids
        }) {
            group.surfaces.push(completion.surface);
            group.release_at = group.release_at.max(completion.release_at);
        } else {
            grouped.push(GroupedCompletion {
                listener: completion.listener,
                callback_ids: completion.callback_ids,
                surfaces: vec![completion.surface],
                release_at: completion.release_at,
            });
        }
    }
    let max_acquired = s.max_acquired_buffers;
    for group in grouped {
        if dbg {
            eprintln!(
                "RAYDODBG COMPLETED target={:#x} ids={:?} handles={:?}",
                group.listener.0,
                group
                    .callback_ids
                    .iter()
                    .map(|c| c.id)
                    .collect::<Vec<_>>(),
                group
                    .surfaces
                    .iter()
                    .map(|surface| surface.handle.0)
                    .collect::<Vec<_>>()
            );
        }
        let delivery = on_transaction_completed_delivery(
            group.listener,
            &group.callback_ids,
            &group.surfaces,
            latch_time,
            max_acquired,
        );
        s.deliver_at(group.release_at, delivery);
    }
    for listener in &transaction.listener_callbacks {
        if listener.listener.is_null() {
            continue;
        }
        let callback_ids: Vec<CallbackId> = listener
            .callback_ids
            .iter()
            .copied()
            .filter(|cb| delivered.insert((listener.listener.0, cb.id)))
            .collect();
        if callback_ids.is_empty() {
            continue;
        }
        s.deliveries.push(on_empty_transaction_completed_delivery(
            listener.listener,
            &callback_ids,
        ));
    }
    for &(token, id) in &transaction.uncached_buffers {
        if id != 0 {
            s.uncache_buffer(token, id);
        }
    }
    if dbg {
        eprintln!(
            "RAYDODBG TXN t={latch_time} composers={} displays={} has_buffer={} total_transactions={} deliveries={}",
            transaction.composers.len(),
            transaction.displays,
            transaction
                .composers
                .iter()
                .any(|c| c.buffer.as_ref().is_some_and(|b| b.buffer.is_some())),
            s.transactions_decoded,
            s.deliveries.len()
        );
    }
    // The legacy path has no AIDL status header; the proxy ignores the reply.
    reply.reset();
    Ok(true)
}

/// One decoded `ComposerState` (the image's `layer_state_t`).
#[derive(Debug, Default)]
pub struct LayerState {
    /// `SurfaceControl` handle (the layer binder).
    pub surface: Option<BinderId>,
    /// `layerId`.
    pub layer_id: i32,
    /// Change flags.
    pub what: u64,
    /// X position.
    pub x: f32,
    /// Y position.
    pub y: f32,
    /// Z order.
    pub z: i32,
    /// Layer stack id.
    pub layer_stack: u32,
    /// Layer flags.
    pub flags: u32,
    /// Flag mask.
    pub mask: u32,
    /// 2x2 matrix.
    pub matrix: [f32; 4],
    /// Crop.
    pub crop: Rect,
    /// `transparentRegion` size (the body is skipped; this struct does not
    /// interpret regions).
    pub transparent_region_size: i32,
    /// Buffer transform.
    pub buffer_transform: u32,
    /// Transform-to-display-inverse.
    pub transform_to_display_inverse: bool,
    /// Dataspace.
    pub dataspace: u32,
    /// API.
    pub api: i32,
    /// Corner radius.
    pub corner_radius: f32,
    /// Background blur radius.
    pub background_blur_radius: u32,
    /// `bufferCrop`.
    pub buffer_crop: Rect,
    /// `destinationFrame`.
    pub destination_frame: Rect,
    /// Drop-input mode.
    pub drop_input_mode: u32,
    /// The buffer state, when `eBufferChanged` carried one.
    pub buffer: Option<BufferData>,
    /// `layer_state_t.listeners`.
    pub listeners: Vec<ListenerCallbacks>,
    /// `gui::WindowInfo`, when the transaction carried one (`null` for a plain
    /// BLAST child layer).
    pub window_info: Option<WindowInfo>,
    /// `layer_state_t.parentSurfaceControlForChild` when `eReparent` was set:
    /// `Some(layer handle)` for a new parent, `None` for a reparent **to null**
    /// (what `SurfaceControl::destroy()` applies before dropping the handle).
    pub reparent: Option<Option<BinderId>>,
}

/// The fields of `gui::WindowInfo` this compositor uses.
///
/// The image's struct is **older than r75** (no `contentSize`, no
/// `canOccludePresentation`); [`read_window_info`] consumes the whole shape and
/// keeps only what a C1 composite needs. `layoutParamsFlags` is where the
/// dialog's `FLAG_DIM_BEHIND` arrives, and `alpha` is the only alpha the image
/// puts on the wire — `layer_state_t` itself has no alpha field in this tag.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    /// `WindowInfo.id` (the window id).
    pub id: i32,
    /// `WindowInfo.name` (String16).
    pub name: String,
    /// `WindowInfo.layoutParamsFlags`.
    pub layout_params_flags: i32,
    /// `WindowInfo.layoutParamsType`.
    pub layout_params_type: i32,
    /// `WindowInfo.frame` (the window frame on the display).
    pub frame: Rect,
    /// `WindowInfo.alpha`.
    pub alpha: f32,
}

/// One decoded `BufferData`.
#[derive(Debug)]
pub struct BufferData {
    /// Change flags.
    pub flags: i32,
    /// The `GraphicBuffer`, if present.
    pub buffer: Option<GraphicBufferMeta>,
    /// Frame number.
    pub frame_number: u64,
    /// `releaseBufferListener` binder.
    pub release_buffer_listener: BinderId,
    /// `releaseBufferEndpoint` binder.
    pub release_buffer_endpoint: BinderId,
    /// `cachedBuffer.token` (per-process `BufferCache` binder identity).
    pub cached_token: BinderId,
    /// `cachedBuffer.id`.
    pub cached_buffer_id: u64,
    /// `hasBarrier`.
    pub has_barrier: bool,
    /// `barrierFrameNumber`.
    pub barrier_frame_number: u64,
    /// `producerId`.
    pub producer_id: u32,
    /// The buffer's crop (from the layer state, retained for capture).
    pub crop: Option<Rect>,
}

/// The fields of a flattened `GraphicBuffer` this task needs.
#[derive(Debug)]
pub struct GraphicBufferMeta {
    /// The memfd (owned by the `BufferData`).
    pub fd: OwnedFd,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Stride in pixels.
    pub stride: u32,
    /// Pixel format.
    pub format: i32,
    /// `GraphicBuffer.id`.
    pub id: u64,
    /// `usage` (the 64-bit value the image flattens as two words).
    pub usage: u64,
}

/// The decoded legacy transaction parcel.
#[derive(Debug, Default)]
pub struct TransactionState {
    /// `FrameTimelineInfo` size word (body skipped).
    pub frame_timeline_size: i32,
    /// `ComposerState[]`.
    pub composers: Vec<LayerState>,
    /// `DisplayState[]` count (bodies skipped; Raydo has no display transaction).
    pub displays: usize,
    /// `stateFlags`.
    pub flags: u32,
    /// `applyToken` (a binder the client uses as a token).
    pub apply_token: Option<BinderId>,
    /// `desiredPresentTime`.
    pub desired_present_time: i64,
    /// `isAutoTimestamp`.
    pub is_auto_timestamp: bool,
    /// `uncacheBuffers` count.
    pub uncache_buffers: usize,
    /// `(token, id)` entries from `uncacheBuffers`.
    pub uncached_buffers: Vec<(BinderId, u64)>,
    /// `hasListenerCallbacks`.
    pub has_listener_callbacks: bool,
    /// Top-level `listenerCallbacks`.
    pub listener_callbacks: Vec<ListenerCallbacks>,
    /// `transactionId`.
    pub transaction_id: u64,
    /// `mergedTransactionIds`.
    pub merged_transaction_ids: Vec<u64>,
}

struct SurfaceCompletion {
    handle: BinderId,
    latched_frame_number: u64,
    previous: ReleaseCallbackId,
}

impl LayerRecord {
    /// Give the new buffer its display refresh and say when its release is due.
    /// A producer that is at most one refresh ahead is not held: that is the
    /// jitter of an app that draws on vsync.
    fn take_refresh(&mut self, now: Instant, period: Duration) -> Option<Instant> {
        let refresh = self.next_refresh.map_or(now, |next| next.max(now));
        self.next_refresh = Some(refresh + period);
        refresh
            .checked_sub(period)
            .filter(|due| *due > now)
    }
}

struct LayerCompletion {
    listener: BinderId,
    callback_ids: Vec<CallbackId>,
    surface: SurfaceCompletion,
    release_at: Option<Instant>,
}

struct GroupedCompletion {
    listener: BinderId,
    callback_ids: Vec<CallbackId>,
    surfaces: Vec<SurfaceCompletion>,
    release_at: Option<Instant>,
}

fn apply_layer_state(
    state: &mut SurfaceState,
    layer: &LayerState,
    _desired_present_time: i64,
    latch_time: i64,
    delivered: &mut HashSet<(u64, i64)>,
) -> Vec<LayerCompletion> {
    let Some(handle) = layer.surface.filter(|h| !h.is_null()) else {
        return Vec::new();
    };
    // A destroyed layer must stay destroyed: a late transaction that still
    // names its handle is dropped (never resurrected with the auto-insert
    // below, which would draw stale pixels at the origin).
    if state.destroyed.contains(&handle.0) {
        if std::env::var_os("RAYDOC1_TRACE").is_some() {
            eprintln!(
                "RAYDOC1 ignored-transaction handle={:#x} layer={} what={:#x}",
                handle.0, layer.layer_id, layer.what
            );
        }
        return Vec::new();
    }
    if std::env::var_os("RAYDOC1_TRACE").is_some() {
        eprintln!(
            "RAYDOC1 txn-layer handle={:#x} layer={} what={:#x} flags={:#x} mask={:#x} \
             buffer={} reparent={:?}",
            handle.0,
            layer.layer_id,
            layer.what,
            layer.flags,
            layer.mask,
            if layer.buffer.is_some() {
                "present"
            } else {
                "none"
            },
            layer.reparent
        );
        // W54: the full geometry a compositor must honour. `crop` is the
        // legacy `setCrop` rect, `buffer_crop` the BLAST/BBQ buffer crop in
        // **buffer** coordinates, `destination_frame` BLAST's `Rect(mSize)`.
        eprintln!(
            "RAYDOC1 layer-state handle={:#x} layer={} pos=({},{}) z={} matrix={:?} crop={:?} \
             buffer_crop={:?} destination_frame={:?} buffer_dim={:?} corner_radius={}",
            handle.0,
            layer.layer_id,
            layer.x,
            layer.y,
            layer.z,
            layer.matrix,
            layer.crop,
            layer.buffer_crop,
            layer.destination_frame,
            layer
                .buffer
                .as_ref()
                .and_then(|b| b.buffer.as_ref())
                .map(|b| (b.width, b.height)),
            layer.corner_radius
        );
        eprintln!(
            "RAYDOC1 layer-graphic handle={:#x} layer={} buffer={:?} cached={:?} frame={:?} \
             dataspace={} transform={} drop_input={}",
            handle.0,
            layer.layer_id,
            layer
                .buffer
                .as_ref()
                .and_then(|b| b.buffer.as_ref())
                .map(|m| (m.width, m.height, m.stride, m.format, m.id)),
            layer.buffer.as_ref().map(|b| b.cached_buffer_id),
            layer.buffer.as_ref().map(|b| b.frame_number),
            layer.dataspace,
            layer.buffer_transform,
            layer.drop_input_mode
        );
    }
    state.layers.entry(handle.0).or_insert_with(|| LayerRecord {
        handle,
        layer_id: layer.layer_id,
        name: format!("layer-{}", layer.layer_id),
        width: 0,
        height: 0,
        format: 0,
        flags: 0,
        parent: None,
        latest: None,
        latest_listener: BinderId(0),
        transactions: 0,
        posted_frames: Vec::new(),
        latest_generation: 0,
        latest_stored_ns: 0,
        next_refresh: None,
        geometry: LayerGeometry::default(),
        alpha: 1.0,
        placement: None,
        chrome: None,
        destination_frame: None,
        crop: None,
        task_crop: None,
        buffer_crop: None,
        buffer_transform: 0,
        transform_to_display_inverse: false,
        matrix: [1.0, 0.0, 0.0, 1.0],
        hidden: false,
        can_be_root: true,
    });

    // `eFlagsChanged`: the client's own visibility bit. A stopped Activity's
    // ViewRootImpl hides its surface (`setVisibility(false)`) before the window
    // is removed, and a dialog's dim/close toggles it too.
    if layer.what & what::FLAGS != 0 {
        if let Some(record) = state.layers.get_mut(&handle.0) {
            record.hidden = layer.flags & LAYER_HIDDEN != 0;
        }
    }

    // `eReparent`: a *window surface* layer (one the window manager created and
    // placed) reparented to null is being destroyed — that is exactly what the
    // image's `SurfaceControl::destroy()` applies (`reparent(sc, nullptr)`) when
    // `ViewRootImpl` releases a destroyed Activity's surface; the layer's pixels
    // and memfd must go with it. A client layer with no placement is detached:
    // stock does not draw it, and destroys it when its handle is released too.
    if let Some(parent) = layer.reparent {
        let is_window_surface = state
            .layers
            .get(&handle.0)
            .is_some_and(|record| record.placement.is_some());
        if parent.is_none() && is_window_surface {
            state.destroy_layer_tree(handle);
            return Vec::new();
        }
        if let Some(record) = state.layers.get_mut(&handle.0) {
            record.parent = parent;
            record.can_be_root = false;
        }
    }

    // The client's own geometry (W35): `Transaction.setPosition`/`setLayer`
    // land in `layer_state_t.x/y/z`. They are the honest fallback when no window
    // manager placement exists (a layer the guest owns directly); a window
    // layer's placement is pushed by `WmsState::publish_layer_placement`.
    if layer.what & (what::POSITION | what::LAYER) != 0 {
        if let Some(record) = state.layers.get_mut(&handle.0) {
            record.geometry = LayerGeometry {
                x: layer.x.round() as i32,
                y: layer.y.round() as i32,
                z: layer.z,
            };
        }
    }
    // B1b: the geometry inputs the AOSP kernel needs that C1 used to decode and
    // drop. Each field is latched only on its own change flag, exactly like
    // `RequestedLayerState::merge` (RequestedLayerState.cpp:311-317, 2420-2450
    // analogues); an unchanged field keeps its previous value.
    if let Some(record) = state.layers.get_mut(&handle.0) {
        if layer.what & what::DESTINATION_FRAME != 0 {
            record.destination_frame = rect_option(layer.destination_frame);
        }
        if layer.what & what::CROP != 0 {
            record.crop = rect_option(layer.crop);
        }
        if layer.what & what::BUFFER_CROP != 0 {
            record.buffer_crop = rect_option(layer.buffer_crop);
        }
        if layer.what & what::BUFFER_TRANSFORM != 0 {
            record.buffer_transform = layer.buffer_transform;
        }
        if layer.what & what::TRANSFORM_TO_DISPLAY_INVERSE != 0 {
            record.transform_to_display_inverse = layer.transform_to_display_inverse;
        }
        if layer.what & what::MATRIX != 0 {
            record.matrix = layer.matrix;
        }
    }
    if let Some(info) = &layer.window_info {
        if let Some(record) = state.layers.get_mut(&handle.0) {
            record.alpha = info.alpha.clamp(0.0, 1.0);
        }
    }

    // A transaction can name the same listener/callback id both on the layer
    // (`layer_state_t.listeners`) and at the top level
    // (`listenerCallbacks`). The client's `TransactionCompletedListener` keys
    // by `(listener, id)`, so collapse duplicates before queueing; otherwise a
    // synchronous transaction would fire the same callback twice.
    let mut callbacks: Vec<ListenerCallbacks> = Vec::new();
    for group in &layer.listeners {
        if let Some(existing) = callbacks.iter_mut().find(|c| c.listener == group.listener) {
            for cb in &group.callback_ids {
                if !existing.callback_ids.contains(cb) {
                    existing.callback_ids.push(*cb);
                }
            }
        } else {
            callbacks.push(group.clone());
        }
    }

    // The previous buffer is released only once the replacement is applied;
    // this is what returns a slot to the producer's BufferQueue.
    if std::env::var_os("RAYDO_W5_BUF").is_some() {
        if let Some(b) = &layer.buffer {
            eprintln!(
                "RAYDODBG BUFFERDATA flags={:#x} has_buffer={} frame={} cached_token={:#x} cached_id={} has_barrier={} barrier_frame={} producer={}",
                b.flags,
                b.buffer.is_some(),
                b.frame_number,
                b.cached_token.0,
                b.cached_buffer_id,
                b.has_barrier,
                b.barrier_frame_number,
                b.producer_id
            );
        }
    }
    let refresh_period = Duration::from_nanos(state.display.period_ns().max(0) as u64);
    let mut release: Option<(BinderId, ReleaseCallbackId)> = None;
    let mut latched_frame_number = 0u64;
    let mut stored = false;
    let mut release_at = None;
    if let Some(buffer) = &layer.buffer {
        // The client strips a `GraphicBuffer` it has already sent from later
        // parcels: `Transaction::cacheBuffers()` replaces it with a
        // `client_cache_t` (`{token, id}`) whose `id` **is** the `GraphicBuffer`
        // id and whose `token` identifies the client process's `BufferCache`.
        let resolved: Option<CachedBuffer> = match &buffer.buffer {
            Some(meta) => {
                let cache_gen = SurfaceState::cache_buffer(state, buffer.cached_token, meta);
                Some(CachedBuffer {
                    fd: try_clone(meta),
                    width: meta.width,
                    height: meta.height,
                    stride: meta.stride,
                    format: meta.format,
                    id: meta.id,
                    cache_gen,
                })
            }
            None if buffer.cached_buffer_id != 0 => state
                .buffer_cache
                .get(&(buffer.cached_token, buffer.cached_buffer_id))
                .and_then(CachedBuffer::duplicate),
            None => None,
        };
        if let Some(CachedBuffer {
            fd: Some(fd),
            width: cached_width,
            height: cached_height,
            stride: cached_stride,
            format: cached_format,
            id: cached_id,
            cache_gen,
        }) = resolved
        {
            // The generation is reserved before the record is borrowed mutably:
            // a stored buffer always advances C1's monotonic store counter.
            state.buffer_generations = state.buffer_generations.saturating_add(1);
            let generation = state.buffer_generations;
            stored = true;
            let record = state.layers.get_mut(&handle.0).expect("inserted above");
            let previous = record.latest.take();
            let old_listener = record.latest_listener;
            let listener = if !buffer.release_buffer_listener.is_null() {
                buffer.release_buffer_listener
            } else {
                old_listener
            };
            if let Some(previous) = &previous {
                let target = if !old_listener.is_null() {
                    old_listener
                } else {
                    listener
                };
                if !target.is_null() {
                    release = Some((target, previous.release_id()));
                }
            }
            latched_frame_number = buffer.frame_number;
            record.latest = Some(LatestBuffer {
                fd,
                width: cached_width,
                height: cached_height,
                stride: cached_stride,
                format: cached_format,
                frame_number: buffer.frame_number,
                buffer_id: cached_id,
                cached_token: buffer.cached_token,
                cache_gen,
                producer_id: buffer.producer_id,
                crop: buffer.crop.or(Some(layer.buffer_crop)),
            });
            record.latest_generation = generation;
            record.latest_stored_ns = latch_time;
            release_at = record.take_refresh(Instant::now(), refresh_period);
            if std::env::var_os("RAYDO_W6_DUMP").is_some() {
                if let (Some(dir), Some(stored)) =
                    (std::env::var_os("RAYDO_W6_DUMP"), record.latest.as_ref())
                {
                    dump_latest_buffer(record.layer_id, stored, std::path::Path::new(&dir));
                }
            }
            if std::env::var_os("RAYDO_W5_BUF").is_some() {
                eprintln!(
                    "RAYDODBG BUFFER layer={} frame={} {}x{} stride={} fmt={} id={}{}",
                    record.layer_id,
                    buffer.frame_number,
                    cached_width,
                    cached_height,
                    cached_stride,
                    cached_format,
                    cached_id,
                    if buffer.buffer.is_none() {
                        " (from client cache)"
                    } else {
                        ""
                    }
                );
            }
            record.latest_listener = listener;
            record.transactions += 1;
            record.posted_frames.push(buffer.frame_number);
            if record.posted_frames.len() > 32 {
                record.posted_frames.remove(0);
            }
            let is_video_layer = is_yuv420(cached_format);
            let stats = state.stats.entry(handle.0).or_default();
            stats.posted.push(buffer.frame_number as i64);
            stats.frame_ready.push(buffer.frame_number as i64);
            if stats.posted.len() > 32 {
                stats.posted.remove(0);
                stats.frame_ready.remove(0);
            }
            if is_video_layer {
                state.video_frames_posted = state.video_frames_posted.saturating_add(1);
            }
        }
    } else if let Some(record) = state.layers.get_mut(&handle.0) {
        record.transactions += 1;
    }
    // The completion stats carry two different frame numbers and the client
    // (`BLASTBufferQueue`) uses both:
    //
    // * `FrameEventHistoryStats.frameNumber` is the frame **this transaction
    //   latched** (`SurfaceFlinger`'s `Layer::setTransactionCompletedListeners`
    //   copies `mDrawingState.frameNumber`, the *new* buffer's number).
    //   `BLASTBufferQueue::transactionCommittedCallback` removes exactly that
    //   number from `mSyncedFrameNumbers` and only flushes the shadow queue
    //   once the set is empty, and `transactionCallback` releases every
    //   submitted buffer whose frame is **older** than it
    //   (`currFrameNumber > key.framenumber`, `fakeRelease`). Reporting the
    //   replaced (one-behind) buffer's number here suppresses both: no slot of
    //   a merged/dropped frame is ever returned, the acquired set only grows,
    //   and the producer starves once `2 + maxAcquired` buffers are allocated
    //   (W11: with maxAcquired 2 the fourth allocation is followed by a dequeue
    //   that never returns).
    // * `previousReleaseCallbackId` is the buffer this transaction replaced
    //   (`Layer::mPreviousReleaseCallbackId`), i.e. the one the client may now
    //   recycle.
    let previous_id = release.map_or(
        ReleaseCallbackId {
            buffer_id: 0,
            frame_number: 0,
        },
        |(_, id)| id,
    );

    // Stock `SurfaceFlinger` reports the replaced buffer inside the completion
    // stats (`previousReleaseCallbackId`); it sends a standalone
    // `onReleaseBuffer` only for a buffer it releases without such a
    // transaction (`Layer::callReleaseBufferCallback`). Sending both would pop
    // the client's release callback twice (the second pop finds nothing and
    // logs "buffer not found"), so pick the same path stock does.
    let stats_carry_the_release = callbacks
        .iter()
        .any(|c| !c.listener.is_null() && !c.callback_ids.is_empty());
    if let Some((target, id)) = release {
        if std::env::var_os("RAYDO_W5_BUF").is_some() {
            eprintln!(
                "RAYDODBG RELEASE target={:#x} buffer={} frame={} via={}",
                target.0,
                id.buffer_id,
                id.frame_number,
                if stats_carry_the_release {
                    "stats"
                } else {
                    "onReleaseBuffer"
                }
            );
        }
        if !stats_carry_the_release {
            let delivery = on_release_buffer_delivery(target, id, state.max_acquired_buffers);
            state.deliver_at(release_at, delivery);
        }
    }
    let mut completions = Vec::new();
    for listener in callbacks {
        if listener.listener.is_null() || listener.callback_ids.is_empty() {
            continue;
        }
        for cb in &listener.callback_ids {
            delivered.insert((listener.listener.0, cb.id));
        }
        completions.push(LayerCompletion {
            listener: listener.listener,
            callback_ids: listener.callback_ids,
            surface: SurfaceCompletion {
                handle,
                latched_frame_number,
                previous: previous_id,
            },
            release_at,
        });
    }
    if layer.reparent == Some(None) {
        state.destroy_unreachable(handle);
    }
    if stored {
        if let Some(root) = state.layer_root(handle.0) {
            state.reap_released(BinderId(root));
        }
    }
    completions
}

fn try_clone(meta: &GraphicBufferMeta) -> Option<OwnedFd> {
    // `dup` can fail on a descriptor limit (EMFILE); the caller treats that as
    // "no frame stored", never as a panic in the host.
    meta.fd.try_clone().ok()
}

/// The display-space rectangle a layer draws into (**W54**).
///
/// `crop` is the buffer region the layer shows, `p` its placement (a window
/// layer's placement is `frame − surfaceInsets`, pushed by the window
/// manager). The result is clipped to the display viewport, which is
/// what SurfaceFlinger does for every layer
/// (`Layer::setGeometry`/`composeSurfaces` intersect with the display clip); a
/// window surface is `frame + surfaceInsets` so it deliberately overhangs the
/// display edge. `None` when nothing of the layer is on the display.
#[must_use]
pub fn placed_rect(
    crop: (u32, u32, u32, u32),
    placement: &LayerPlacement,
    display: DisplayDescriptor,
) -> Option<(i64, i64, i64, i64)> {
    let (crop_left, crop_top, width, height) = crop;
    let x0 = i64::from(placement.x) + i64::from(crop_left);
    let y0 = i64::from(placement.y) + i64::from(crop_top);
    let clipped_x0 = x0.max(0);
    let clipped_y0 = y0.max(0);
    let clipped_x1 = (x0 + i64::from(width)).min(i64::from(display.width.max(0)));
    let clipped_y1 = (y0 + i64::from(height)).min(i64::from(display.height.max(0)));
    (clipped_x1 > clipped_x0 && clipped_y1 > clipped_y0)
        .then_some((clipped_x0, clipped_y0, clipped_x1, clipped_y1))
}

/// The buffer region a kernel snapshot draws: stock `getBufferCrop()`
/// (`RequestedLayerState.cpp:481-494`), which is already intersected with the
/// buffer bounds. `(left, top, width, height)`.
fn source_crop(snapshot: &Snapshot, buffer: &LatestBuffer) -> (u32, u32, u32, u32) {
    let [left, top, right, bottom] = snapshot.buffer_crop;
    let left = left.max(0).unsigned_abs().min(buffer.width);
    let top = top.max(0).unsigned_abs().min(buffer.height);
    let right = right.max(0).unsigned_abs().clamp(left, buffer.width);
    let bottom = bottom.max(0).unsigned_abs().clamp(top, buffer.height);
    if right <= left || bottom <= top {
        (0, 0, buffer.width, buffer.height)
    } else {
        (left, top, right - left, bottom - top)
    }
}

/// Transform a rectangle with the kernel's composed transform, min/max of the
/// four corners exactly like `ui::Transform::transform(const FloatRect&)`
/// (`Transform.cpp:281-303`).
fn transform_rect(transform: &[f32; 9], rect: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let (left, top, right, bottom) = rect;
    let corners = [(left, top), (right, top), (left, bottom), (right, bottom)];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        // `Transform::transform(const vec2&)` (Transform.cpp:229-236); geom is
        // column-major, so geom[0]=dsdx, geom[3]=dtdx, geom[6]=tx.
        let tx = transform[0] * x + transform[3] * y + transform[6];
        let ty = transform[1] * x + transform[4] * y + transform[7];
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    (min_x, min_y, max_x, max_y)
}

/// Prefix a layer's kernel transform with the window manager's placement
/// translation.
///
/// Stock puts the window position on the window container layer above the
/// BLAST surface; Raydo binds the window's surface directly. A layer with both
/// a placement and BLAST's `destinationFrame` loses x/y in
/// `RequestedLayerState.getTransform`, so the parent translation is composed
/// onto the snapshot to keep the window at its frame.
fn apply_parent_translation(snapshot: &mut Snapshot, x: f32, y: f32) {
    snapshot.geom_transform[6] += x;
    snapshot.geom_transform[7] += y;
    snapshot.transformed_bounds[0] += x;
    snapshot.transformed_bounds[1] += y;
    snapshot.transformed_bounds[2] += x;
    snapshot.transformed_bounds[3] += y;
}

/// The kernel's display-space rectangle for one layer, clipped to the layer's
/// `transformedBounds` but **not** to the display: the blit clips per pixel, so
/// `x0` may be negative (a surface-inset window overhangs the display, W54).
/// Keeping the unclipped rectangle is what makes the source:destination scale
/// correct; clipping first would squeeze the buffer into the visible part.
fn placed_rect_from_kernel(
    snapshot: &Snapshot,
    extent: (u32, u32, u32, u32),
) -> (i64, i64, i64, i64) {
    let (left, top, width, height) = extent;
    let dest = transform_rect(
        &snapshot.geom_transform,
        (
            left as f32,
            top as f32,
            (left + width) as f32,
            (top + height) as f32,
        ),
    );
    let bounds = snapshot.transformed_bounds;
    // `ui::Transform::transform(const Rect&)` rounds to nearest
    // (`Transform.cpp:258-276`); finding the same ints for 1:1 placement keeps
    // W10-W54 frames byte-identical.
    let round = |v: f32| (v + 0.5).floor() as i64;
    let x0 = round(dest.0.max(bounds[0]));
    let y0 = round(dest.1.max(bounds[1]));
    let x1 = round(dest.2.min(bounds[2]));
    let y1 = round(dest.3.min(bounds[3]));
    (x0, y0, x1, y1)
}

/// Clip a display-space rectangle to the display viewport (W54: the canvas is
/// never larger than the display). `None` means the layer draws nothing.
fn clip_to_display(
    rect: (i64, i64, i64, i64),
    display: DisplayDescriptor,
) -> Option<(i64, i64, i64, i64)> {
    let clipped = (
        rect.0.max(0),
        rect.1.max(0),
        rect.2.min(i64::from(display.width.max(0))),
        rect.3.min(i64::from(display.height.max(0))),
    );
    (clipped.2 > clipped.0 && clipped.3 > clipped.1).then_some(clipped)
}

/// Copy one layer's stored buffer out of its memfd.
///
/// The bytes are read through **this process's own dup** of the guest's
/// `GraphicBuffer` fd, never from a device framebuffer. A short read is not a
/// frame (`None`), and the geometry is bounded before it becomes an allocation.
fn read_buffer_pixels(buffer: &LatestBuffer) -> Option<Vec<u8>> {
    let bytes = checked_buffer_bytes_for_format(
        buffer.format,
        buffer.width,
        buffer.height,
        buffer.stride,
    )?;
    read_buffer_bytes(buffer, usize::try_from(bytes).ok()?)
}

fn read_buffer_bytes(buffer: &LatestBuffer, size: usize) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;

    if size == 0 {
        return None;
    }
    let owned = rustix::io::dup(buffer.fd()).ok()?;
    let file = std::fs::File::from(owned);
    let mut pixels = vec![0u8; size];
    let mut read = 0usize;
    while read < size {
        match file.read_at(&mut pixels[read..], read as u64) {
            Ok(0) | Err(_) => break,
            Ok(n) => read += n,
        }
    }
    (read == size).then_some(pixels)
}

const HAL_PIXEL_FORMAT_RGBA_8888: i32 = 1;
const HAL_PIXEL_FORMAT_RGBX_8888: i32 = 2;
const HAL_PIXEL_FORMAT_RGB_565: i32 = 4;
const HAL_PIXEL_FORMAT_YCBCR_420_888: i32 = 0x23;
const HAL_PIXEL_FORMAT_YV12: i32 = 0x3231_5659;

fn is_yuv420(format: i32) -> bool {
    format == HAL_PIXEL_FORMAT_YCBCR_420_888 || format == HAL_PIXEL_FORMAT_YV12
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Yuv420Layout {
    y_stride: usize,
    c_stride: usize,
    chroma_rows: usize,
    cb_offset: usize,
    cr_offset: usize,
    total: usize,
}

fn align16(v: u64) -> u64 {
    (v + 15) & !15
}

fn yuv420_layout(
    format: i32,
    width: u32,
    height: u32,
    stride: u32,
) -> Result<Yuv420Layout, CompositeError> {
    let too_large = CompositeError::CanvasTooLarge {
        width: i64::from(width),
        height: i64::from(height),
    };
    if width == 0 || height == 0 {
        return Err(too_large);
    }
    let rgba = checked_buffer_bytes(width, height, width).ok_or(too_large)?;
    if rgba > MAX_BUFFER_BYTES || stride < width || stride > MAX_BUFFER_STRIDE {
        return Err(too_large);
    }
    let y_stride = u64::from(stride);
    let (c_stride, chroma_rows) = match format {
        HAL_PIXEL_FORMAT_YV12 => (align16(y_stride / 2), u64::from(height) / 2),
        HAL_PIXEL_FORMAT_YCBCR_420_888 => (
            align16((u64::from(width) + 1) / 2),
            (u64::from(height) + 1) / 2,
        ),
        _ => return Err(CompositeError::UnsupportedFormat { format }),
    };
    let y_bytes = y_stride * u64::from(height);
    let c_bytes = c_stride * chroma_rows;
    let total = y_bytes + 2 * c_bytes;
    if total > MAX_BUFFER_BYTES {
        return Err(CompositeError::BytesTooLarge {
            bytes: total,
            max: MAX_BUFFER_BYTES,
        });
    }
    let (cb, cr) = if format == HAL_PIXEL_FORMAT_YV12 {
        (y_bytes + c_bytes, y_bytes)
    } else {
        (y_bytes, y_bytes + c_bytes)
    };
    Ok(Yuv420Layout {
        y_stride: y_stride as usize,
        c_stride: c_stride as usize,
        chroma_rows: chroma_rows as usize,
        cb_offset: cb as usize,
        cr_offset: cr as usize,
        total: total as usize,
    })
}

fn clamp_channel(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn yuv_to_rgba(y: u8, u: u8, v: u8) -> [u8; 4] {
    let c = 298 * (i32::from(y) - 16);
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    [
        clamp_channel((c + 409 * e + 128) >> 8),
        clamp_channel((c - 100 * d - 208 * e + 128) >> 8),
        clamp_channel((c + 516 * d + 128) >> 8),
        255,
    ]
}

fn yuv420_to_rgba(
    format: i32,
    width: u32,
    height: u32,
    stride: u32,
    data: &[u8],
) -> Result<Vec<u8>, CompositeError> {
    let layout = yuv420_layout(format, width, height, stride)?;
    let short = CompositeError::ShortBuffer {
        needed: layout.total as u64,
        got: data.len() as u64,
    };
    if data.len() < layout.total {
        return Err(short);
    }
    let w = width as usize;
    let h = height as usize;
    let chroma_w = ((w + 1) / 2).min(layout.c_stride);
    let mut out = vec![0u8; w * h * 4];
    for (row, dst) in out.chunks_exact_mut(w * 4).enumerate() {
        let y_start = row * layout.y_stride;
        let y_row = data.get(y_start..y_start + w).ok_or(short)?;
        let chroma = if layout.chroma_rows == 0 || chroma_w == 0 {
            None
        } else {
            let cy = (row / 2).min(layout.chroma_rows - 1) * layout.c_stride;
            let cb = data
                .get(layout.cb_offset + cy..layout.cb_offset + cy + chroma_w)
                .ok_or(short)?;
            let cr = data
                .get(layout.cr_offset + cy..layout.cr_offset + cy + chroma_w)
                .ok_or(short)?;
            Some((cb, cr))
        };
        for (col, px) in dst.chunks_exact_mut(4).enumerate() {
            let (u, v) = chroma.map_or((128, 128), |(cb, cr)| {
                let i = (col / 2).min(chroma_w - 1);
                (cb[i], cr[i])
            });
            px.copy_from_slice(&yuv_to_rgba(y_row[col], u, v));
        }
    }
    Ok(out)
}

fn rgb565_to_rgba(
    width: u32,
    height: u32,
    stride: u32,
    data: &[u8],
) -> Result<Vec<u8>, CompositeError> {
    if width == 0 || height == 0 {
        return Err(CompositeError::CanvasTooLarge {
            width: i64::from(width),
            height: i64::from(height),
        });
    }
    let needed = checked_buffer_bytes_for_format(
        HAL_PIXEL_FORMAT_RGB_565,
        width,
        height,
        stride,
    )
    .ok_or(CompositeError::CanvasTooLarge {
        width: i64::from(width),
        height: i64::from(height),
    })?;
    if (data.len() as u64) < needed {
        return Err(CompositeError::ShortBuffer {
            needed,
            got: data.len() as u64,
        });
    }
    let w = width as usize;
    let h = height as usize;
    let stride = stride as usize;
    let mut out = vec![0u8; w * h * 4];
    for (row, dst_row) in out.chunks_exact_mut(w * 4).enumerate() {
        let src_start = row * stride * 2;
        let src_row = &data[src_start..src_start + w * 2];
        for (src, dst) in src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(4)) {
            let v = u16::from_le_bytes([src[0], src[1]]);
            let r5 = (v >> 11) & 0x1f;
            let g6 = (v >> 5) & 0x3f;
            let b5 = v & 0x1f;
            dst[0] = ((r5 << 3) | (r5 >> 2)) as u8;
            dst[1] = ((g6 << 2) | (g6 >> 4)) as u8;
            dst[2] = ((b5 << 3) | (b5 >> 2)) as u8;
            dst[3] = 255;
        }
    }
    Ok(out)
}

fn layer_rgba(layer_id: i32, buffer: &LatestBuffer) -> Result<(Vec<u8>, u32), CompositeError> {
    if buffer.format == HAL_PIXEL_FORMAT_RGBA_8888 {
        let pixels = read_buffer_pixels(buffer).ok_or(CompositeError::Unreadable { layer_id })?;
        return Ok((pixels, buffer.stride));
    }
    if buffer.format == HAL_PIXEL_FORMAT_RGBX_8888 {
        let mut pixels =
            read_buffer_pixels(buffer).ok_or(CompositeError::Unreadable { layer_id })?;
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        return Ok((pixels, buffer.stride));
    }
    if buffer.format == HAL_PIXEL_FORMAT_RGB_565 {
        let raw = read_buffer_pixels(buffer).ok_or(CompositeError::Unreadable { layer_id })?;
        let rgba = rgb565_to_rgba(buffer.width, buffer.height, buffer.stride, &raw)?;
        return Ok((rgba, buffer.width));
    }
    if !is_yuv420(buffer.format) {
        return Err(CompositeError::UnsupportedFormat {
            format: buffer.format,
        });
    }
    let layout = yuv420_layout(buffer.format, buffer.width, buffer.height, buffer.stride)?;
    let raw =
        read_buffer_bytes(buffer, layout.total).ok_or(CompositeError::Unreadable { layer_id })?;
    let rgba = yuv420_to_rgba(
        buffer.format,
        buffer.width,
        buffer.height,
        buffer.stride,
        &raw,
    )?;
    Ok((rgba, buffer.width))
}

fn strip_change_hash(guest_hash: u128, chrome: crate::status_strip::WindowChrome) -> u128 {
    guest_hash.wrapping_mul(4)
        + u128::from(chrome.visible())
        + 2 * u128::from(chrome.light_icons())
}

/// Darken the pixels already drawn by `amount` (`0.0..=1.0`), the window
/// manager's dim layer for a window with `FLAG_DIM_BEHIND`.
fn dim_canvas(canvas: &mut [u8], amount: f32) {
    let keep = (1.0 - amount).clamp(0.0, 1.0);
    for px in canvas.chunks_exact_mut(4) {
        for channel in &mut px[..3] {
            *channel = (f32::from(*channel) * keep).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Fill a secure layer's destination with opaque black, source-over.
fn fill_black_layer(
    canvas: &mut [u8],
    row: usize,
    canvas_width: u32,
    canvas_height: u32,
    spec: &DrawSpec,
) {
    let a = spec.alpha.min(255);
    let inv = 255 - a;
    for dy in 0..spec.dst_h as usize {
        let y = spec.dst_y + dy as i64;
        if y < 0 || y >= i64::from(canvas_height) {
            continue;
        }
        let dst_row = y as usize * row;
        for dx in 0..spec.dst_w as usize {
            let x = spec.dst_x + dx as i64;
            if x < 0 || x >= i64::from(canvas_width) {
                continue;
            }
            let dst = dst_row + x as usize * 4;
            let dst_px = &mut canvas[dst..dst + 4];
            if a >= 255 {
                dst_px.copy_from_slice(&[0, 0, 0, 255]);
                continue;
            }
            for channel in &mut dst_px[..3] {
                *channel = (u32::from(*channel) * inv / 255) as u8;
            }
            dst_px[3] = (a + u32::from(dst_px[3]) * inv / 255) as u8;
        }
    }
}

/// One layer the composite will draw, with the kernel snapshot that decided it.
struct Placed<'a> {
    row: &'a KernelRow<'a>,
    snapshot: Snapshot,
    /// Source region in raw buffer pixels.
    source: (u32, u32, u32, u32),
    /// Display-space destination `(x0, y0, x1, y1)`, already clipped.
    dest: (i64, i64, i64, i64),
}

/// Where one layer's pixels go on the canvas.
struct DrawSpec {
    /// Source region in buffer pixels `(left, top, width, height)`.
    crop: (u32, u32, u32, u32),
    /// Canvas column of the source region's left edge.
    dst_x: i64,
    /// Canvas row of the source region's top edge.
    dst_y: i64,
    /// Destination width in canvas pixels (`== crop.2` on the 1:1 path).
    dst_w: u32,
    /// Destination height in canvas pixels (`== crop.3` on the 1:1 path).
    dst_h: u32,
    /// Layer alpha, `0..=255`.
    alpha: u32,
}

/// Blend one layer's pixels into the canvas, source-over, alpha-weighted.
///
/// A destination that is not the source size is sampled **nearest-neighbour**
/// (deterministic, no extra state; B1b's `destinationFrame` scale path). The
/// 1:1 path below is the pre-B1b loop byte for byte.
fn blend_layer(
    canvas: &mut [u8],
    row: usize,
    canvas_width: u32,
    canvas_height: u32,
    pixels: &[u8],
    src_stride: u32,
    spec: &DrawSpec,
) {
    let (crop_left, crop_top, crop_width, crop_height) = spec.crop;
    let stride = src_stride as usize;
    let one_to_one = spec.dst_w == crop_width && spec.dst_h == crop_height;
    for dy in 0..spec.dst_h as usize {
        let y = spec.dst_y + dy as i64;
        if y < 0 || y >= i64::from(canvas_height) {
            continue;
        }
        let src_y = if one_to_one {
            crop_top as usize + dy
        } else {
            crop_top as usize
                + (dy as u64 * u64::from(crop_height) / u64::from(spec.dst_h.max(1))) as usize
        };
        let src_row = src_y * stride * 4;
        let dst_row = y as usize * row;
        for dx in 0..spec.dst_w as usize {
            let x = spec.dst_x + dx as i64;
            if x < 0 || x >= i64::from(canvas_width) {
                continue;
            }
            let src_x = if one_to_one {
                crop_left as usize + dx
            } else {
                crop_left as usize
                    + (dx as u64 * u64::from(crop_width) / u64::from(spec.dst_w.max(1))) as usize
            };
            let src = src_row + src_x * 4;
            let Some(src_px) = pixels.get(src..src + 4) else {
                return;
            };
            // The layer's own alpha times the pixel's alpha, per the image's
            // premultiplied-free RGBA_8888 layout.
            let a = spec.alpha * u32::from(src_px[3]) / 255;
            let dst = dst_row + x as usize * 4;
            let dst_px = &mut canvas[dst..dst + 4];
            if a >= 255 {
                dst_px.copy_from_slice(src_px);
                continue;
            }
            let inv = 255 - a;
            for channel in 0..3 {
                dst_px[channel] = ((u32::from(src_px[channel]) * a
                    + u32::from(dst_px[channel]) * inv)
                    / 255) as u8;
            }
            dst_px[3] = (a + u32::from(dst_px[3]) * inv / 255) as u8;
        }
    }
}

/// `stride * 4 * height`, checked, and `None` when the geometry is outside the
/// S7 bounds (dimension/stride ceilings, byte ceiling, or arithmetic overflow).
fn checked_buffer_bytes(width: u32, height: u32, stride: u32) -> Option<u64> {
    checked_buffer_bytes_for_format(HAL_PIXEL_FORMAT_RGBA_8888, width, height, stride)
}

/// `stride * bytes_per_pixel * height`, checked against the S7 bounds.
fn checked_buffer_bytes_for_format(
    format: i32,
    width: u32,
    height: u32,
    stride: u32,
) -> Option<u64> {
    if width > MAX_BUFFER_DIMENSION
        || height > MAX_BUFFER_DIMENSION
        || stride > MAX_BUFFER_STRIDE
        || (width != 0 && stride < width)
    {
        return None;
    }
    let bpp = if format == HAL_PIXEL_FORMAT_RGB_565 { 2 } else { 4 };
    let row = u64::from(stride).checked_mul(bpp)?;
    let bytes = row.checked_mul(u64::from(height))?;
    (bytes <= MAX_BUFFER_BYTES).then_some(bytes)
}

/// W6 diagnostic: copy the stored buffer's pixels out of the memfd that C1 kept.
///
/// The bytes are read through **this process's own dup** of the guest's
/// `GraphicBuffer` fd (`LatestBuffer::fd`), so a dump is evidence that the
/// buffer reached C1 in full, not a copy the producer made. Writes
/// `<dir>/frame-<n>.rgba` (stride × height × 4) plus a `.meta` line with the
/// dimensions, the FNV-1a of the pixels and the count of non-zero bytes (a
/// blank buffer has 0). Diagnostic only: nothing is dumped unless the env var
/// names a directory.
fn dump_latest_buffer(layer_id: i32, buf: &LatestBuffer, dir: &std::path::Path) {
    use std::io::Write;
    use std::os::unix::fs::FileExt;

    let Some(size) =
        checked_buffer_bytes_for_format(buf.format, buf.width, buf.height, buf.stride)
            .and_then(|b| usize::try_from(b).ok())
    else {
        return;
    };
    if size == 0 {
        return;
    }
    let Ok(owned) = rustix::io::dup(buf.fd()) else {
        eprintln!("RAYDOW6 dump: dup fd failed");
        return;
    };
    let file = std::fs::File::from(owned);
    let mut pixels = vec![0u8; size];
    let mut read = 0usize;
    while read < size {
        match file.read_at(&mut pixels[read..], read as u64) {
            Ok(0) | Err(_) => break,
            Ok(n) => read += n,
        }
    }
    let (hash, non_zero) = fnv1a_pixels(&pixels[..read]);
    let mut distinct = std::collections::HashSet::new();
    for px in pixels[..read].chunks_exact(4) {
        distinct.insert([px[0], px[1], px[2], px[3]]);
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("RAYDOW6 dump: {e}");
        return;
    }
    let stem = format!("frame-{}", buf.frame_number);
    let rgba = dir.join(format!("{stem}.rgba"));
    if let Err(e) = std::fs::write(&rgba, &pixels[..read]) {
        eprintln!("RAYDOW6 dump: {e}");
        return;
    }
    let meta = format!(
        "layer={layer_id} frame={} width={} height={} stride={} format={} bytes={} \
         fnv1a={hash:016x} non_zero_pixels={non_zero} distinct_pixels={}\n",
        buf.frame_number,
        buf.width,
        buf.height,
        buf.stride,
        buf.format,
        read,
        distinct.len()
    );
    let _ = std::fs::File::create(dir.join(format!("{stem}.meta")))
        .and_then(|mut f| f.write_all(meta.as_bytes()));
    eprintln!("RAYDOW6 dump {}", meta.trim_end());
}

/// Build `onReleaseBuffer(ReleaseCallbackId, Fence::NO_FENCE, maxAcquired)`.
fn on_release_buffer_delivery(
    target: BinderId,
    id: ReleaseCallbackId,
    max_acquired: u32,
) -> PendingDelivery {
    let mut data = Parcel::new();
    data.write_interface_token(TRANSACTION_LISTENER_DESCRIPTOR)
        .ok();
    // Parcelable `ReleaseCallbackId`: marker then two uint64s.
    data.write_int32(1);
    data.write_uint64(id.buffer_id);
    data.write_uint64(id.frame_number);
    // `Fence::NO_FENCE`: Flattenable write = len 4, fd count 0, body {0}.
    data.write_int32(4);
    data.write_int32(0);
    data.write_int32(0);
    data.write_uint32(max_acquired);
    data.set_data_position(0);
    PendingDelivery {
        target,
        interface: TRANSACTION_LISTENER_DESCRIPTOR.into(),
        code: listener_codes::ON_RELEASE_BUFFER,
        method: "onReleaseBuffer".into(),
        data,
    }
}

/// Build `onTransactionCompleted(ListenerStats)` for a top-level listener with
/// no layer state, matching `TransactionCallbackInvoker::addEmptyTransaction`:
/// one `TransactionStats` with the callback ids, `latchTime = -1` and no
/// `SurfaceStats` (the synchronous `Instrumentation` empty transaction).
fn on_empty_transaction_completed_delivery(
    target: BinderId,
    callback_ids: &[CallbackId],
) -> PendingDelivery {
    let mut data = Parcel::new();
    data.write_interface_token(TRANSACTION_LISTENER_DESCRIPTOR)
        .ok();
    data.write_int32(1);
    data.write_int32(1);
    data.write_int32(1);
    data.write_int32(callback_ids.len() as i32);
    for cb in callback_ids {
        data.write_int32(1);
        data.write_int64(cb.id);
        data.write_int32(cb.kind);
    }
    data.write_int64(-1);
    data.write_bool(false);
    data.write_int32(0);
    data.set_data_position(0);
    PendingDelivery {
        target,
        interface: TRANSACTION_LISTENER_DESCRIPTOR.into(),
        code: listener_codes::ON_TRANSACTION_COMPLETED,
        method: "onTransactionCompleted".into(),
        data,
    }
}

/// Build `onTransactionCompleted(ListenerStats)` for one listener and callback
/// set, with one `SurfaceStats` for each layer that registered the callbacks.
fn on_transaction_completed_delivery(
    target: BinderId,
    callback_ids: &[CallbackId],
    surfaces: &[SurfaceCompletion],
    latch_time: i64,
    max_acquired: u32,
) -> PendingDelivery {
    let mut data = Parcel::new();
    data.write_interface_token(TRANSACTION_LISTENER_DESCRIPTOR)
        .ok();
    data.write_int32(1);
    data.write_int32(1);
    data.write_int32(1);
    data.write_int32(callback_ids.len() as i32);
    for cb in callback_ids {
        data.write_int32(1);
        data.write_int64(cb.id);
        data.write_int32(cb.kind);
    }
    data.write_int64(latch_time);
    data.write_bool(false);
    data.write_int32(surfaces.len() as i32);
    for surface in surfaces {
        data.write_int32(1);
        data.write_strong_binder(surface.handle);
        data.write_bool(false);
        data.write_int64(latch_time);
        data.write_bool(false);
        data.write_bool(false);
        data.write_uint32(max_acquired);
        data.write_int32(1);
        data.write_uint64(surface.latched_frame_number);
        data.write_bool(false);
        for _ in 0..5 {
            data.write_int64(0);
        }
        data.write_int32(0);
        data.write_int32(1);
        data.write_uint64(surface.previous.buffer_id);
        data.write_uint64(surface.previous.frame_number);
    }
    data.set_data_position(0);
    PendingDelivery {
        target,
        interface: TRANSACTION_LISTENER_DESCRIPTOR.into(),
        code: listener_codes::ON_TRANSACTION_COMPLETED,
        method: "onTransactionCompleted".into(),
        data,
    }
}

// ---------------------------------------------------------------------------
// transaction decoding
// ---------------------------------------------------------------------------

/// Decode one legacy `SET_TRANSACTION_STATE` parcel (positioned after the
/// interface token). Public for the byte-exact tests; the host goes through
/// [`apply_transaction_state`].
pub fn decode_transaction_state(data: &mut Parcel) -> SResult<TransactionState> {
    read_transaction_state(data)
}

fn read_transaction_state(data: &mut Parcel) -> SResult<TransactionState> {
    let start = data.data_position();
    let mut probe = data.clone();
    let size_word = probe.read_int32().map_err(perr)?;
    let body = usize::try_from(size_word.max(0)).unwrap_or(0);
    // `FrameTimelineInfo` is an AIDL parcelable written directly (no presence
    // marker): an `int32` size word then the fields. The image's writer counts
    // the size word **itself** (measured from a live `Transaction::apply`:
    // word 28, fields `int64 vsyncId, int32 inputEventId, int64
    // startTimeNanos, bool` = 24; with 24 the composer count and the layer's
    // `flat_binder_object` line up, with 28 the binder read starts on the
    // object's flags word). Hand-built parcels (C1's tests, and a future
    // writer that flattens body-only) use the body length, so both
    // interpretations are tried and the one that consumes the parcel exactly
    // wins. Before W5 the decoder always skipped the raw word, which put every
    // `setTransactionState` four bytes late and made the buffer transaction
    // undecodable.
    let mut candidates = vec![body.saturating_sub(4), body];
    candidates.dedup();
    let mut last_error: Option<ServiceError> = None;
    let mut inexact: Option<TransactionState> = None;
    for skip in candidates {
        data.set_data_position(start);
        let frame_timeline_size = data.read_int32().map_err(perr)?;
        match read_transaction_state_body(data, frame_timeline_size, skip) {
            Ok(t) if data.data_avail() == 0 => return Ok(t),
            Ok(t) => {
                if std::env::var_os("RAYDO_W5_DUMP").is_some() {
                    eprintln!(
                        "RAYDODBG timeline skip={skip} size_word={frame_timeline_size} parses but leaves {} bytes",
                        data.data_avail()
                    );
                }
                inexact = inexact.or(Some(t));
            }
            Err(e) => {
                if std::env::var_os("RAYDO_W5_DUMP").is_some() {
                    eprintln!(
                        "RAYDODBG timeline skip={skip} size_word={frame_timeline_size} failed at {}: {e}",
                        data.data_position()
                    );
                }
                last_error = Some(e);
            }
        }
    }
    if let Some(t) = inexact {
        return Ok(t);
    }
    Err(last_error.unwrap_or_else(|| {
        ServiceError::Internal(format!("{CLIENT_DESCRIPTOR}: empty transaction parcel"))
    }))
}

/// The body of a transaction after `FrameTimelineInfo` (see the caller for the
/// size-word rule).
fn read_transaction_state_body(
    data: &mut Parcel,
    frame_timeline_size: i32,
    timeline_body: usize,
) -> SResult<TransactionState> {
    skip_bytes(data, i32::try_from(timeline_body).unwrap_or(0))?;

    let composer_count = data.read_uint32().map_err(perr)?;
    if composer_count > MAX_COMPOSERS {
        return Err(bad_transaction(format!(
            "composer count {composer_count} exceeds {MAX_COMPOSERS}"
        )));
    }
    let mut composers = Vec::with_capacity(composer_count.min(64) as usize);
    for _ in 0..composer_count {
        composers.push(read_layer_state(data)?);
    }

    let display_count = data.read_uint32().map_err(perr)?;
    if display_count > MAX_DISPLAYS {
        return Err(bad_transaction(format!(
            "display count {display_count} exceeds {MAX_DISPLAYS}"
        )));
    }
    for _ in 0..display_count {
        read_display_state(data)?;
    }

    let dbg = std::env::var_os("RAYDO_W5_TAIL").is_some();
    if dbg {
        eprintln!("RAYDODBG tail displays at {}", data.data_position());
    }
    let flags = data.read_uint32().map_err(perr)?;
    let apply_token = data.read_strong_binder().map_err(perr)?;
    if dbg {
        eprintln!("RAYDODBG tail iwc at {}", data.data_position());
    }
    read_input_window_commands(data)?;
    if dbg {
        eprintln!("RAYDODBG tail desired at {}", data.data_position());
    }
    let desired_present_time = data.read_int64().map_err(perr)?;
    let is_auto_timestamp = data.read_bool().map_err(perr)?;
    if dbg {
        eprintln!("RAYDODBG tail uncache at {}", data.data_position());
    }

    let uncache_count = data.read_uint32().map_err(perr)?;
    if uncache_count > MAX_UNCACHE_BUFFERS {
        return Err(bad_transaction(format!(
            "uncacheBuffers count {uncache_count} exceeds {MAX_UNCACHE_BUFFERS}"
        )));
    }
    let uncache_count = uncache_count as usize;
    let mut uncached_buffers = Vec::with_capacity(uncache_count.min(64));
    for _ in 0..uncache_count {
        let token = data
            .read_strong_binder()
            .map_err(perr)?
            .unwrap_or(BinderId(0));
        let id = data.read_uint64().map_err(perr)?;
        uncached_buffers.push((token, id));
    }

    if dbg {
        eprintln!("RAYDODBG tail listeners at {}", data.data_position());
    }
    let has_listener_callbacks = data.read_bool().map_err(perr)?;
    let listener_count = data.read_int32().map_err(perr)?;
    if listener_count > MAX_LISTENERS {
        return Err(bad_transaction(format!(
            "listener count {listener_count} exceeds {MAX_LISTENERS}"
        )));
    }
    let mut listener_callbacks = Vec::new();
    for _ in 0..listener_count.max(0) {
        let listener = data
            .read_strong_binder()
            .map_err(perr)?
            .unwrap_or(BinderId(0));
        let callback_ids = read_callback_id_vector(data)?;
        listener_callbacks.push(ListenerCallbacks {
            listener,
            callback_ids,
        });
    }

    if dbg {
        eprintln!("RAYDODBG tail txnid at {}", data.data_position());
    }
    let transaction_id = data.read_uint64().map_err(perr)?;
    let merged_count = data.read_uint32().map_err(perr)? as usize;
    let mut merged_transaction_ids = Vec::with_capacity(merged_count.min(64));
    for _ in 0..merged_count {
        merged_transaction_ids.push(data.read_uint64().map_err(perr)?);
    }

    Ok(TransactionState {
        frame_timeline_size,
        composers,
        displays: display_count as usize,
        flags,
        apply_token,
        desired_present_time,
        is_auto_timestamp,
        uncache_buffers: uncache_count,
        uncached_buffers,
        has_listener_callbacks,
        listener_callbacks,
        transaction_id,
        merged_transaction_ids,
    })
}

fn read_layer_state(data: &mut Parcel) -> SResult<LayerState> {
    if std::env::var_os("RAYDO_W5_DUMP").is_some() {
        let start = data.data_position();
        let mut probe = data.clone();
        let mut bytes = Vec::new();
        for _ in 0..64 {
            match probe.read_byte() {
                Ok(b) => bytes.push(b),
                Err(_) => break,
            }
        }
        eprintln!(
            "RAYDODBG layer_state size={} at {start}: {bytes:02x?}",
            data.data_size()
        );
    }
    let surface = data.read_strong_binder().map_err(perr)?;
    let layer_id = data.read_int32().map_err(perr)?;
    let what = data.read_uint64().map_err(perr)?;
    let x = data.read_float().map_err(perr)?;
    let y = data.read_float().map_err(perr)?;
    let z = data.read_int32().map_err(perr)?;
    let layer_stack = data.read_uint32().map_err(perr)?;
    let flags = data.read_uint32().map_err(perr)?;
    let mask = data.read_uint32().map_err(perr)?;
    let matrix = [
        data.read_float().map_err(perr)?,
        data.read_float().map_err(perr)?,
        data.read_float().map_err(perr)?,
        data.read_float().map_err(perr)?,
    ];
    let crop = read_rect(data)?;

    // `SurfaceControl::readNullableFromParcel` twice: first
    // `relativeLayerSurfaceControl`, then `parentSurfaceControlForChild` (the
    // eReparent target). Both carry (client binder, handle binder, int32
    // layerId, String name, uint32 transformHint, uint32 width, uint32 height,
    // uint32 format).
    let _relative_parent = read_nullable_surface_control(data)?;
    let parent_handle = read_nullable_surface_control(data)?;
    let reparent = (what & what::REPARENT != 0).then_some(parent_handle);
    let dbg = std::env::var_os("RAYDO_W5_LS").is_some();
    if dbg {
        eprintln!("RAYDODBG ls nsc at {}", data.data_position());
    }

    for _ in 0..4 {
        let _ = data.read_float().map_err(perr)?;
    }
    if dbg {
        eprintln!("RAYDODBG ls color at {}", data.data_position());
    }
    let window_info = read_window_info(data)?;
    if dbg {
        eprintln!("RAYDODBG ls windowinfo at {}", data.data_position());
    }

    let transparent_region_size = data.read_int32().map_err(perr)?;
    skip_bytes(data, transparent_region_size)?;
    if dbg {
        eprintln!("RAYDODBG ls region at {}", data.data_position());
    }
    let buffer_transform = data.read_uint32().map_err(perr)?;
    let transform_to_display_inverse = data.read_bool().map_err(perr)?;
    let _border_enabled = data.read_bool().map_err(perr)?;
    let _border_width = data.read_float().map_err(perr)?;
    for _ in 0..4 {
        let _ = data.read_float().map_err(perr)?;
    }
    let dataspace = data.read_uint32().map_err(perr)?;

    // HdrMetadata is a variable-size `LightFlattenable`: int32 size then body.
    let hdr_size = data.read_int32().map_err(perr)?;
    skip_bytes(data, hdr_size)?;
    // `surfaceDamageRegion`: same shape.
    let damage_size = data.read_int32().map_err(perr)?;
    skip_bytes(data, damage_size)?;

    let api = data.read_int32().map_err(perr)?;
    if data.read_bool().map_err(perr)? {
        // `NativeHandle::flatten` writes `int32 numFds, int32 numInts`, then
        // inline ints and (outside the body) the descriptors. No path in the
        // launch set uses a sideband stream; consume the shape so the rest of
        // the parcel stays aligned.
        let num_fds = data.read_int32().map_err(perr)?;
        let num_ints = data.read_int32().map_err(perr)?;
        for _ in 0..num_ints.max(0) {
            let _ = data.read_int32().map_err(perr)?;
        }
        for _ in 0..num_fds.max(0) {
            let _ = data.read_file_descriptor().map_err(perr)?;
        }
    }

    // `mat4` (16 floats) is a fixed-size LightFlattenable.
    for _ in 0..16 {
        let _ = data.read_float().map_err(perr)?;
    }
    let corner_radius = data.read_float().map_err(perr)?;
    let background_blur_radius = data.read_uint32().map_err(perr)?;

    read_layer_metadata(data)?;
    if dbg {
        eprintln!("RAYDODBG ls metadata at {}", data.data_position());
    }

    for _ in 0..4 {
        let _ = data.read_float().map_err(perr)?;
    }
    let _ = data.read_uint32().map_err(perr)?; // bgColorDataspace
    let _ = data.read_bool().map_err(perr)?; // colorSpaceAgnostic

    let listener_count = data.read_int32().map_err(perr)?;
    if listener_count > MAX_LISTENERS {
        return Err(bad_transaction(format!(
            "layer listener count {listener_count} exceeds {MAX_LISTENERS}"
        )));
    }
    let mut listeners = Vec::new();
    for _ in 0..listener_count.max(0) {
        let listener = data
            .read_strong_binder()
            .map_err(perr)?
            .unwrap_or(BinderId(0));
        let callback_ids = read_callback_id_vector(data)?;
        listeners.push(ListenerCallbacks {
            listener,
            callback_ids,
        });
    }

    if dbg {
        eprintln!("RAYDODBG ls listeners at {}", data.data_position());
    }
    let _shadow_radius = data.read_float().map_err(perr)?;
    let _frame_rate_selection_priority = data.read_int32().map_err(perr)?;
    let _frame_rate = data.read_float().map_err(perr)?;
    // The image's frame-rate group is **three** bytes, not r75's four bytes plus
    // `frameRateCategorySmoothSwitchOnly` (bool) and `frameRateSelectionStrategy`
    // (byte). Measured from `layer_state_t::{write,read}` in
    // `libgui.so` (`writeByte` @0xd1c56/0xd1c6e/0xd1c86) and from the captured
    // parcels (fixtures README, body 448..464). r75 would read 8 bytes too many
    // here, which is why every real BLAST transaction failed to decode.
    let _ = data.read_byte().map_err(perr)?;
    let _ = data.read_byte().map_err(perr)?;
    let _ = data.read_byte().map_err(perr)?;
    let _ = data.read_uint32().map_err(perr)?; // fixedTransformHint
    let _ = data.read_bool().map_err(perr)?; // autoRefresh
    let _ = data.read_bool().map_err(perr)?; // dimmingEnabled

    let blur_region_count = data.read_uint32().map_err(perr)?;
    for _ in 0..blur_region_count.min(1024) {
        let _ = data.read_uint32().map_err(perr)?;
        for _ in 0..5 {
            let _ = data.read_float().map_err(perr)?;
        }
        for _ in 0..4 {
            let _ = data.read_int32().map_err(perr)?;
        }
    }

    if dbg {
        eprintln!("RAYDODBG ls blur at {}", data.data_position());
    }
    // `StretchEffect` is fixed-size (6 floats + 4-float bounds = 40 bytes).
    for _ in 0..10 {
        let _ = data.read_float().map_err(perr)?;
    }
    let buffer_crop = read_rect(data)?;
    let destination_frame = read_rect(data)?;
    let _is_trusted_overlay = data.read_bool().map_err(perr)?;
    let drop_input_mode = data.read_uint32().map_err(perr)?;
    if dbg {
        eprintln!("RAYDODBG ls trusted at {}", data.data_position());
    }

    let has_buffer_data = data.read_bool().map_err(perr)?;
    if dbg {
        eprintln!(
            "RAYDODBG ls hasbuf={has_buffer_data} at {}",
            data.data_position()
        );
    }
    let buffer = if has_buffer_data {
        Some(read_buffer_data(data, buffer_crop)?)
    } else {
        None
    };
    if dbg {
        eprintln!("RAYDODBG ls buffer at {}", data.data_position());
    }

    // Parcelable TrustedPresentationThresholds (AIDL: marker + size + payload).
    read_aidl_parcelable(data)?;
    if dbg {
        eprintln!("RAYDODBG ls tpt at {}", data.data_position());
    }
    // Parcelable TrustedPresentationListener (C++: marker + binder + int32).
    //
    // The binder is **null** in the real BLAST transactions, and libbinder
    // appends a 4-byte `Stability::Level` record after a null binder. A null
    // binder is never in the parcel's object table, so the peer's import cannot
    // strip that record (`crates/raydo-binder-peer` strips four bytes only after
    // table-listed binder objects) and instead marks the parcel
    // `wire_null_stability`; `read_strong_binder` consumes the record. W8 read
    // that word as an image-only field; it is the stability record (fixed by W9:
    // reading it twice put `displayCount`/`applyToken` four bytes late, which is
    // why the captured 700-byte transactions failed at the tail).
    let _present = data.read_int32().map_err(perr)?;
    let _listener = data.read_strong_binder().map_err(perr)?;
    let _id = data.read_int32().map_err(perr)?;
    if dbg {
        eprintln!("RAYDODBG ls tpl2 at {}", data.data_position());
    }

    if dbg {
        eprintln!("RAYDODBG ls tpl at {}", data.data_position());
    }
    let _current_hdr_sdr_ratio = data.read_float().map_err(perr)?;
    let _desired_hdr_sdr_ratio = data.read_float().map_err(perr)?;
    let _caching_hint = data.read_int32().map_err(perr)?;

    Ok(LayerState {
        surface,
        layer_id,
        what,
        x,
        y,
        z,
        layer_stack,
        flags,
        mask,
        matrix,
        crop,
        transparent_region_size,
        buffer_transform,
        transform_to_display_inverse,
        dataspace,
        api,
        corner_radius,
        background_blur_radius,
        buffer_crop,
        destination_frame,
        drop_input_mode,
        buffer,
        listeners,
        window_info,
        reparent,
    })
}

fn read_display_state(data: &mut Parcel) -> SResult<()> {
    let _token = data.read_strong_binder().map_err(perr)?;
    let _surface = data.read_strong_binder().map_err(perr)?;
    for _ in 0..4 {
        let _ = data.read_uint32().map_err(perr)?;
    }
    read_rect(data)?;
    read_rect(data)?;
    let _width = data.read_uint32().map_err(perr)?;
    let _height = data.read_uint32().map_err(perr)?;
    Ok(())
}

fn read_input_window_commands(data: &mut Parcel) -> SResult<()> {
    // `writeParcelableVector(focusRequests)`: int32 count then marker+size+body.
    let focus_count = data.read_int32().map_err(perr)?;
    for _ in 0..focus_count.max(0) {
        read_aidl_parcelable(data)?;
    }
    // `int32 listenerCount` then binders.
    let listener_count = data.read_int32().map_err(perr)?;
    for _ in 0..listener_count.max(0) {
        let _ = data.read_strong_binder().map_err(perr)?;
    }
    Ok(())
}

fn read_buffer_data(data: &mut Parcel, crop: Rect) -> SResult<BufferData> {
    // `Parcel::writeParcelable(BufferData)`: non-null marker first.
    let present = data.read_int32().map_err(perr)?;
    if present == 0 {
        return Err(ServiceError::BadRequest {
            interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
            method: "setTransactionState".into(),
            detail: "null BufferData in a present-buffer transaction".into(),
        });
    }
    let dbg = std::env::var_os("RAYDO_W5_BD").is_some();
    let flags = data.read_int32().map_err(perr)?;
    let has_buf = data.read_bool().map_err(perr)?;
    if dbg {
        eprintln!(
            "RAYDODBG bd flags at {} hasbuf={has_buf}",
            data.data_position()
        );
    }
    let buffer = if has_buf {
        Some(read_graphic_buffer(data)?)
    } else {
        None
    };
    if dbg {
        eprintln!("RAYDODBG bd gb at {}", data.data_position());
    }
    let has_fence = data.read_bool().map_err(perr)?;
    if dbg {
        eprintln!(
            "RAYDODBG bd fenceflag={has_fence} at {}",
            data.data_position()
        );
    }
    if has_fence {
        // An acquire fence: `Parcel::write(Fence)`.
        read_fence(data)?;
        if dbg {
            eprintln!("RAYDODBG bd fence at {}", data.data_position());
        }
    }
    let frame_number = data.read_uint64().map_err(perr)?;
    if dbg {
        eprintln!(
            "RAYDODBG bd frame={frame_number} at {}",
            data.data_position()
        );
    }
    let release_buffer_listener = data
        .read_strong_binder()
        .map_err(perr)?
        .unwrap_or(BinderId(0));
    if dbg {
        eprintln!("RAYDODBG bd listener at {}", data.data_position());
    }
    let release_buffer_endpoint = data
        .read_strong_binder()
        .map_err(perr)?
        .unwrap_or(BinderId(0));
    if dbg {
        eprintln!("RAYDODBG bd endpoint at {}", data.data_position());
    }
    let cached_token = data
        .read_strong_binder()
        .map_err(perr)?
        .unwrap_or(BinderId(0));
    if dbg {
        eprintln!("RAYDODBG bd cachedtok at {}", data.data_position());
    }
    let cached_buffer_id = data.read_uint64().map_err(perr)?;
    let has_barrier = data.read_bool().map_err(perr)?;
    let barrier_frame_number = data.read_uint64().map_err(perr)?;
    let producer_id = data.read_uint32().map_err(perr)?;
    if dbg {
        eprintln!("RAYDODBG bd producer at {}", data.data_position());
    }
    Ok(BufferData {
        flags,
        buffer,
        frame_number,
        release_buffer_listener,
        release_buffer_endpoint,
        cached_token,
        cached_buffer_id,
        has_barrier,
        barrier_frame_number,
        producer_id,
        crop: Some(crop),
    })
}

/// Obtain an owned descriptor for a number that arrived in a peer frame
/// (`SCM_RIGHTS`) but that the imported `Parcel` does not own.
///
/// `raydo-binder-peer::import_parcel_raw` rewrites a `BINDER_TYPE_FD` object's id
/// to the received descriptor and then imports the data with
/// `Parcel::unmarshall`, which does not build an fd table, so
/// [`Parcel::borrowed_file_descriptor`] misses. The number is live in this
/// process while the frame is being handled (the peer closes a received frame's
/// descriptors only after it has handled the frame). Re-opening
/// `/proc/self/fd/<n>` is a safe way to duplicate it from this crate, which is
/// `#![forbid(unsafe_code)]`; a `GraphicBuffer` is a memfd, which supports that
/// reopen. Anything else (closed number, non-reopenable descriptor) is an error
/// the caller turns into a structured failure — never a blank buffer.
fn received_file_descriptor(raw: RawFd) -> std::io::Result<OwnedFd> {
    let file = std::fs::File::open(format!("/proc/self/fd/{raw}"))?;
    Ok(file.into())
}

fn read_graphic_buffer(data: &mut Parcel) -> SResult<GraphicBufferMeta> {
    let len = data.read_int32().map_err(perr)?;
    let fd_count = data.read_int32().map_err(perr)?;
    if std::env::var_os("RAYDO_W5_BD").is_some() {
        eprintln!(
            "RAYDODBG gb header len={len} fdc={fd_count} at {}",
            data.data_position()
        );
    }
    if len < 13 * 4 || fd_count < 0 {
        return Err(ServiceError::BadRequest {
            interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
            method: "setTransactionState".into(),
            detail: format!("bad GraphicBuffer flatten header len={len} fds={fd_count}"),
        });
    }
    // The header length and fd count are guest-declared sizes: bound them before
    // they become an allocation (`vec![0i32; len/4]`) or a read loop.
    if len % 4 != 0 || len > MAX_GRAPHIC_BUFFER_HEADER_BYTES {
        return Err(bad_transaction(format!(
            "GraphicBuffer header len {len} is outside 52..={MAX_GRAPHIC_BUFFER_HEADER_BYTES} bytes"
        )));
    }
    if fd_count > MAX_GRAPHIC_BUFFER_FDS {
        return Err(bad_transaction(format!(
            "GraphicBuffer fd count {fd_count} exceeds {MAX_GRAPHIC_BUFFER_FDS}"
        )));
    }
    let words = len as usize / 4;
    let mut header = vec![0i32; words];
    for w in &mut header {
        *w = data.read_int32().map_err(perr)?;
    }
    if std::env::var_os("RAYDO_W5_BD").is_some() {
        eprintln!("RAYDODBG gb len={len} fdc={fd_count} words={header:?}");
    }
    let magic = header[0];
    // The image's `libui` writes the magic word in the reverse byte order of the
    // r75 tag: the bytes `31 30 42 47` (uint32 `0x47423031`), where a tag-built
    // `'GB01'` literal is `47 42 30 31` (`0x31304247`). Both are accepted; any
    // other value is still rejected (never guess past a bad header).
    let tag_gb01 = i32::from_le_bytes(*b"GB01");
    let image_gb01 = i32::from_be_bytes(*b"GB01");
    let tag_gbfr = i32::from_le_bytes(*b"GBFR");
    if magic != tag_gb01 && magic != image_gb01 && magic != tag_gbfr {
        return Err(ServiceError::BadRequest {
            interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
            method: "setTransactionState".into(),
            detail: format!("unknown GraphicBuffer magic 0x{magic:08x}"),
        });
    }
    let width = header[1] as u32;
    let height = header[2] as u32;
    let stride = header[3] as u32;
    let format = header[4];
    if checked_buffer_bytes_for_format(format, width, height, stride).is_none() {
        return Err(bad_transaction(format!(
            "GraphicBuffer geometry {width}x{height} stride {stride} is outside the accepted \
             {MAX_BUFFER_DIMENSION}px / {MAX_BUFFER_STRIDE}px / {MAX_BUFFER_BYTES}-byte bounds \
             (or overflows)"
        )));
    }
    let usage_lo = header[6] as u32 as u64;
    let id = ((header[7] as u32 as u64) << 32) | (header[8] as u32 as u64);
    let usage_hi = if magic == tag_gbfr {
        0
    } else {
        header[12] as u32 as u64
    };
    let mut fd: Option<OwnedFd> = None;
    for _ in 0..fd_count {
        if let Some(raw) = data.read_file_descriptor().map_err(perr)? {
            // Normally the parcel owns the descriptor (`borrowed_file_descriptor`
            // finds it). A parcel imported by `raydo-binder-peer` has its
            // `BINDER_TYPE_FD` object id rewritten to the descriptor that arrived
            // in `SCM_RIGHTS`, but the import goes through `Parcel::unmarshall`,
            // which does not build an owned fd table — so fall back to dup'ing the
            // number directly. The peer keeps a received frame's descriptors open
            // until it has handled the frame, so the number is live for exactly
            // this call; `dup` reads only the number. If it is not a live
            // descriptor the dup fails and this stays a structured error (never a
            // silently zero-filled buffer).
            //
            // Type check first: a frame must be an anonymous (memfd/unlinked)
            // regular file, never a live path or a non-file descriptor. Otherwise a guest could make the compositor
            // read a named file (its own APK, a framework file) or a
            // pipe/socket/device as "pixels". A file of the shared storage mount
            // is worse: this process serves the mount, so an open or a read of it
            // can wait for this process itself.
            validate_guest_buffer_fd(raw)?;
            let cloned = match data.borrowed_file_descriptor(raw) {
                Some(borrowed) => borrowed.try_clone_to_owned().map_err(|e| e.to_string()),
                None => received_file_descriptor(raw).map_err(|e| e.to_string()),
            };
            let cloned = cloned
                .map_err(|e| ServiceError::Internal(format!("dup(GraphicBuffer fd {raw}): {e}")))?;
            fd = Some(cloned);
        }
    }
    let fd = fd.ok_or_else(|| ServiceError::BadRequest {
        interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
        method: "setTransactionState".into(),
        detail: "GraphicBuffer had no fd (gralloc shim should send one memfd)".into(),
    })?;
    Ok(GraphicBufferMeta {
        fd,
        width,
        height,
        stride,
        format,
        id,
        usage: usage_lo | (usage_hi << 32),
    })
}

/// Reject a descriptor that is not an anonymous regular file.
///
/// The guest sends `BINDER_TYPE_FD` numbers and the compositor duplicates them
/// by number (`/proc/self/fd/<n>`). Without a type check that reopen is a
/// confused deputy: it would happily read a directory, a pipe, a socket (logd,
/// binder) or a **linked** file inside the guest's view (the app's own APK, a
/// framework resource) and store its bytes as a "frame". A `GraphicBuffer` is
/// always a `memfd_create()` object (the Raydo gralloc shim) or an unlinked
/// scratch file, so the accepted set is: regular file **and** an anonymous path
/// (`/memfd:...` or `... (deleted)`), but no file of the shared storage mount.
/// The name is checked first, because reading it sends no request to a mount.
fn validate_guest_buffer_fd(raw: RawFd) -> SResult<()> {
    if raw < 0 {
        return Err(bad_transaction(format!(
            "GraphicBuffer fd number {raw} is negative"
        )));
    }
    let proc_path = format!("/proc/self/fd/{raw}");
    let target = std::fs::read_link(&proc_path).map_err(|e| {
        ServiceError::Internal(format!("readlink({proc_path}) for a GraphicBuffer fd: {e}"))
    })?;
    let shown = target.to_string_lossy();
    let anonymous = shown.starts_with("/memfd:") || shown.ends_with(" (deleted)");
    if !anonymous || shown.starts_with("/storage/") {
        return Err(bad_transaction(format!(
            "GraphicBuffer fd {raw} names a live path ({shown}); a frame must be an anonymous \
             memfd/unlinked regular file"
        )));
    }
    let meta = std::fs::metadata(&proc_path).map_err(|e| {
        ServiceError::Internal(format!("stat({proc_path}) for a GraphicBuffer fd: {e}"))
    })?;
    if !meta.is_file() {
        return Err(bad_transaction(format!(
            "GraphicBuffer fd {raw} is not a regular file (mode {:o})",
            std::os::unix::fs::MetadataExt::mode(&meta)
        )));
    }
    // Keep the borrow honest: the descriptor we validated is the descriptor the
    // caller stores.
    Ok(())
}

/// A malformed guest `setTransactionState` (bounds, type or shape).
fn bad_transaction(detail: String) -> ServiceError {
    ServiceError::BadRequest {
        interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
        method: "setTransactionState".into(),
        detail,
    }
}

fn read_fence(data: &mut Parcel) -> SResult<()> {
    let len = data.read_int32().map_err(perr)?;
    let fd_count = data.read_int32().map_err(perr)?;
    if len < 4 {
        return Err(ServiceError::Internal(format!("bad Fence len {len}")));
    }
    let _num_fds = data.read_int32().map_err(perr)?;
    skip_bytes(data, len - 4)?;
    for _ in 0..fd_count.max(0) {
        let _ = data.read_file_descriptor().map_err(perr)?;
    }
    Ok(())
}

fn read_nullable_surface_control(data: &mut Parcel) -> SResult<Option<BinderId>> {
    if !data.read_bool().map_err(perr)? {
        return Ok(None);
    }
    let _client = data.read_strong_binder().map_err(perr)?;
    let handle = data.read_strong_binder().map_err(perr)?;
    let _layer_id = data.read_int32().map_err(perr)?;
    let _name = data.read_string16().map_err(perr)?;
    let _transform_hint = data.read_uint32().map_err(perr)?;
    let _width = data.read_uint32().map_err(perr)?;
    let _height = data.read_uint32().map_err(perr)?;
    let _format = data.read_uint32().map_err(perr)?;
    Ok(handle)
}

/// The image's `gui::WindowInfo` (older than r75: no `contentSize`, no
/// trailing `canOccludePresentation`). Returns `None` for the `int32 0` "no
/// window info" marker a BLAST child layer's transaction carries.
fn read_window_info(data: &mut Parcel) -> SResult<Option<WindowInfo>> {
    if data.read_int32().map_err(perr)? == 0 {
        return Ok(None);
    }
    let _token = data.read_strong_binder().map_err(perr)?;
    let _dispatching_timeout = data.read_int64().map_err(perr)?;
    let id = data.read_int32().map_err(perr)?;
    let name = data.read_string16().map_err(perr)?.unwrap_or_default();
    let layout_params_flags = data.read_int32().map_err(perr)?;
    let layout_params_type = data.read_int32().map_err(perr)?;
    let frame = read_rect(data)?;
    let _surface_inset = data.read_int32().map_err(perr)?;
    let _global_scale = data.read_float().map_err(perr)?;
    let alpha = data.read_float().map_err(perr)?;
    for _ in 0..6 {
        let _ = data.read_float().map_err(perr)?; // transform
    }
    let _touch_occlusion_mode = data.read_int32().map_err(perr)?;
    let _owner_pid = data.read_int32().map_err(perr)?;
    let _owner_uid = data.read_int32().map_err(perr)?;
    let _package_name = data.read_string16().map_err(perr)?;
    let _input_config = data.read_int32().map_err(perr)?;
    let _display_id = data.read_int32().map_err(perr)?;
    // `InputApplicationInfo` is written by `writeToParcel` directly (not via
    // `writeParcelable`), so its AIDL size word is the first thing here — there
    // is **no** non-null marker in front of it.
    read_sized_blob(data)?;
    let region_size = data.read_int32().map_err(perr)?;
    skip_bytes(data, region_size)?;
    let _replace = data.read_bool().map_err(perr)?;
    let _crop_handle = data.read_strong_binder().map_err(perr)?;
    let _window_token = data.read_strong_binder().map_err(perr)?;
    let _focus_transfer_target = data.read_strong_binder().map_err(perr)?;
    Ok(Some(WindowInfo {
        id,
        name,
        layout_params_flags,
        layout_params_type,
        frame,
        alpha,
    }))
}

fn read_layer_metadata(data: &mut Parcel) -> SResult<()> {
    let present = data.read_int32().map_err(perr)?;
    if present == 0 {
        return Ok(());
    }
    let count = data.read_int32().map_err(perr)?;
    for _ in 0..count.max(0) {
        let _key = data.read_uint32().map_err(perr)?;
        let len = data.read_int32().map_err(perr)?;
        skip_padded(data, len)?;
    }
    Ok(())
}

fn read_callback_id_vector(data: &mut Parcel) -> SResult<Vec<CallbackId>> {
    let count = data.read_int32().map_err(perr)?;
    // A guest-declared count must not size the allocation before any element
    // has been read (`with_capacity(i32::MAX)` is a 34 GiB reservation).
    if count > MAX_CALLBACK_IDS {
        return Err(bad_transaction(format!(
            "callback id count {count} exceeds {MAX_CALLBACK_IDS}"
        )));
    }
    let mut out = Vec::with_capacity(count.max(0) as usize);
    for _ in 0..count.max(0) {
        let present = data.read_int32().map_err(perr)?;
        if present == 0 {
            continue;
        }
        let id = data.read_int64().map_err(perr)?;
        let kind = data.read_int32().map_err(perr)?;
        out.push(CallbackId { id, kind });
    }
    Ok(out)
}

/// Read an AIDL parcelable as `marker, int32 size, payload`.
///
/// A generated AIDL `writeToParcel` size word **counts itself** (`size >= 4`, the
/// reader rejects anything smaller and then seeks to `start + size`), so the
/// payload is `size - 4` bytes. Measured on the image's
/// `TrustedPresentationThresholds` (`blast_txn_1028.bin` body 816: size 16 with a
/// 12-byte payload) and on the same shape in `FocusRequest`.
fn read_aidl_parcelable(data: &mut Parcel) -> SResult<()> {
    let present = data.read_int32().map_err(perr)?;
    if present == 0 {
        return Ok(());
    }
    let size = data.read_int32().map_err(perr)?;
    if size < 4 {
        return Err(ServiceError::BadRequest {
            interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
            method: "setTransactionState".into(),
            detail: format!("AIDL parcelable size {size} cannot include its own size word"),
        });
    }
    skip_bytes(data, size - 4)
}

/// Read `int32 size` then skip that many bytes (a direct AIDL `writeToParcel`
/// call, with no outer `Parcelable` marker).
fn read_sized_blob(data: &mut Parcel) -> SResult<()> {
    let size = data.read_int32().map_err(perr)?;
    skip_bytes(data, size)
}

fn read_rect(data: &mut Parcel) -> SResult<Rect> {
    Ok(Rect {
        left: data.read_int32().map_err(perr)?,
        top: data.read_int32().map_err(perr)?,
        right: data.read_int32().map_err(perr)?,
        bottom: data.read_int32().map_err(perr)?,
    })
}

/// Skip `bytes` of already-aligned parcel data. Every skipped blob in this
/// format is 4-byte aligned (AIDL payloads, `LightFlattenable` bodies and
/// `Region` rects); a non-multiple is a malformed parcel, not a fudge.
fn skip_bytes(data: &mut Parcel, bytes: i32) -> SResult<()> {
    if bytes < 0 {
        return Err(ServiceError::BadRequest {
            interface: LEGACY_COMPOSER_DESCRIPTOR.to_string(),
            method: "setTransactionState".into(),
            detail: format!("negative inline blob length {bytes}"),
        });
    }
    let words = (bytes as usize).div_ceil(4);
    for _ in 0..words {
        let _ = data.read_int32().map_err(perr)?;
    }
    Ok(())
}

/// Skip a byte vector payload (`int32 len` already read) with 4-byte padding.
fn skip_padded(data: &mut Parcel, bytes: i32) -> SResult<()> {
    skip_bytes(data, bytes)
}

#[cfg(test)]
mod task_crop_tests {
    use super::*;

    fn placed_layer(state: &mut SurfaceState, x: i32, y: i32) -> BinderId {
        let (handle, _) = state
            .create_layer("app", 1080, 1200, 1, 0, None)
            .expect("layer");
        state.set_layer_placement(
            handle,
            LayerPlacement {
                x,
                y,
                z: 1,
                alpha: 1.0,
                dim_amount: 0.0,
                secure: false,
            },
        );
        handle
    }

    fn row(state: &SurfaceState, handle: BinderId) -> LayerIn {
        state
            .kernel_rows()
            .into_iter()
            .find(|row| row.record.handle == handle)
            .expect("row")
            .input
    }

    #[test]
    fn surface_client_disjoint_task_crop_excludes_the_layer() {
        let pool = (1..=4).map(BinderId).collect();
        let mut state = SurfaceState::new(BinderId(0), pool, DisplayDescriptor::reference());
        let overlapping = placed_layer(&mut state, 0, 1200);
        state.set_layer_task_crop(
            overlapping,
            Some(Rect { left: 0, top: 1200, right: 1080, bottom: 2400 }),
        );
        let input = row(&state, overlapping);
        assert!(!input.hidden);
        assert_eq!(input.crop, Some([0, 0, 1080, 1200]));

        let disjoint = placed_layer(&mut state, 0, 0);
        state.set_layer_task_crop(
            disjoint,
            Some(Rect { left: 0, top: 1200, right: 1080, bottom: 2400 }),
        );
        if let Some(layer) = state.layers.get_mut(&disjoint.0) {
            layer.crop = Some(Rect { left: 0, top: 0, right: 1080, bottom: 600 });
        }
        let input = row(&state, disjoint);
        assert!(input.hidden);
        assert_eq!(input.crop, None);

        let untouched = placed_layer(&mut state, 0, 0);
        let input = row(&state, untouched);
        assert!(!input.hidden);
        assert_eq!(input.crop, None);
    }
}

#[cfg(test)]
mod yuv_tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    const RED: (u8, u8, u8) = (81, 90, 240);
    const GREEN: (u8, u8, u8) = (145, 54, 34);
    const BLUE: (u8, u8, u8) = (41, 240, 110);
    const WHITE: (u8, u8, u8) = (235, 128, 128);
    const BLACK: (u8, u8, u8) = (16, 128, 128);
    const COLORS: [(u8, u8, u8); 5] = [RED, GREEN, BLUE, WHITE, BLACK];
    const EXPECTED: [[u8; 4]; 5] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
        [0, 0, 0, 255],
    ];

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn assert_close(got: &[u8], want: [u8; 4], what: &str) {
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert!(
                (i32::from(*g) - i32::from(*w)).abs() <= 2,
                "{what}: channel {i} got {got:?} want {want:?}"
            );
        }
        assert_eq!(got[3], 255, "{what}: alpha");
    }

    fn planar(format: i32, width: u32, height: u32, stride: u32, block: usize) -> Vec<u8> {
        let layout = yuv420_layout(format, width, height, stride).expect("layout");
        let mut data = vec![0u8; layout.total];
        for row in 0..height as usize {
            for col in 0..width as usize {
                data[row * layout.y_stride + col] = COLORS[(col / block) % 5].0;
            }
        }
        for crow in 0..layout.chroma_rows {
            for ccol in 0..(width as usize).div_ceil(2) {
                let c = COLORS[((ccol * 2) / block) % 5];
                data[layout.cb_offset + crow * layout.c_stride + ccol] = c.1;
                data[layout.cr_offset + crow * layout.c_stride + ccol] = c.2;
            }
        }
        data
    }

    fn pixel(rgba: &[u8], stride: u32, x: u32, y: u32) -> &[u8] {
        let i = (y as usize * stride as usize + x as usize) * 4;
        &rgba[i..i + 4]
    }

    fn file_with(bytes: &[u8]) -> OwnedFd {
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.cache/yuv-tests");
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join(format!(
            "buf-{}-{}.bin",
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
        file.write_all_at(bytes, 0).expect("write");
        std::fs::remove_file(&path).expect("unlink");
        file.into()
    }

    fn post(
        state: &mut SurfaceState,
        handle: u64,
        z: i32,
        meta: (u32, u32, u32, i32),
        bytes: &[u8],
    ) {
        let (width, height, stride, format) = meta;
        let layer = LayerState {
            surface: Some(BinderId(handle)),
            layer_id: handle as i32,
            what: what::BUFFER | what::LAYER | what::POSITION,
            z,
            matrix: [1.0, 0.0, 0.0, 1.0],
            buffer: Some(BufferData {
                flags: 0x07,
                buffer: Some(GraphicBufferMeta {
                    fd: file_with(bytes),
                    width,
                    height,
                    stride,
                    format,
                    id: handle << 8,
                    usage: 0,
                }),
                frame_number: 1,
                release_buffer_listener: BinderId(0),
                release_buffer_endpoint: BinderId(0),
                cached_token: BinderId(0),
                cached_buffer_id: handle << 8,
                has_barrier: false,
                barrier_frame_number: 0,
                producer_id: 1,
                crop: None,
            }),
            ..LayerState::default()
        };
        let _ = apply_layer_state(state, &layer, 0, 0, &mut std::collections::HashSet::new());
    }

    fn state() -> SurfaceState {
        SurfaceState::new(BinderId(0), Vec::new(), DisplayDescriptor::reference())
    }

    #[test]
    fn yuv_buffers_count_as_video_frames_and_rgba_buffers_do_not() {
        let mut s = state();
        let rgba = vec![0u8; 8 * 8 * 4];
        post(&mut s, 1, 0, (8, 8, 8, 1), &rgba);
        assert_eq!(s.video_frames_posted(), 0);
        let yuv = planar(HAL_PIXEL_FORMAT_YV12, 16, 16, 16, 2);
        post(&mut s, 2, 0, (16, 16, 16, HAL_PIXEL_FORMAT_YV12), &yuv);
        post(&mut s, 3, 0, (16, 16, 16, HAL_PIXEL_FORMAT_YCBCR_420_888), &yuv);
        assert_eq!(s.video_frames_posted(), 2);
    }

    #[test]
    fn buffer_cache_keeps_a_codec_sized_working_set_per_owner() {
        let mut s = state();
        let owner = BinderId(9);
        let make = |id: u64| GraphicBufferMeta {
            fd: file_with(&[0u8; 16]),
            width: 2,
            height: 2,
            stride: 2,
            format: 1,
            id,
            usage: 0,
        };
        for id in 1..=40u64 {
            assert_ne!(SurfaceState::cache_buffer(&mut s, owner, &make(id)), 0);
        }
        for id in 1..=40u64 {
            assert!(
                s.buffer_cache.contains_key(&(owner, id)),
                "buffer {id} was evicted while the client still owns it"
            );
        }
    }

    #[test]
    fn i420_known_colors_keep_cb_before_cr() {
        let (w, h, stride) = (10, 2, 16);
        let layout = yuv420_layout(HAL_PIXEL_FORMAT_YCBCR_420_888, w, h, stride).expect("layout");
        assert_eq!(layout.c_stride, 16);
        assert_eq!(layout.cb_offset, 32);
        assert_eq!(layout.cr_offset, 48);
        let data = planar(HAL_PIXEL_FORMAT_YCBCR_420_888, w, h, stride, 2);
        let rgba =
            yuv420_to_rgba(HAL_PIXEL_FORMAT_YCBCR_420_888, w, h, stride, &data).expect("convert");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        for (i, want) in EXPECTED.iter().enumerate() {
            for y in 0..h {
                assert_close(pixel(&rgba, w, i as u32 * 2, y), *want, "i420");
                assert_close(pixel(&rgba, w, i as u32 * 2 + 1, y), *want, "i420");
            }
        }
    }

    #[test]
    fn yv12_unaligned_width_uses_android_strides_and_cr_before_cb() {
        let (w, h) = (20, 12);
        let layout = yuv420_layout(HAL_PIXEL_FORMAT_YV12, w, h, 32).expect("layout");
        assert_eq!(layout.y_stride, 32);
        assert_eq!(layout.c_stride, 16);
        assert_eq!(layout.chroma_rows, 6);
        assert_eq!(layout.cr_offset, 32 * 12);
        assert_eq!(layout.cb_offset, 32 * 12 + 16 * 6);
        assert_eq!(layout.total, 32 * 12 + 2 * 16 * 6);
        let data = planar(HAL_PIXEL_FORMAT_YV12, w, h, 32, 4);
        let rgba = yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, w, h, 32, &data).expect("convert");
        for (i, want) in EXPECTED.iter().enumerate() {
            for y in [0, 5, 11] {
                for dx in 0..4 {
                    assert_close(pixel(&rgba, w, i as u32 * 4 + dx, y), *want, "yv12");
                }
            }
        }
        let swapped = yuv420_to_rgba(HAL_PIXEL_FORMAT_YCBCR_420_888, w, h, 32, &data)
            .expect("same-size I420 view");
        assert_ne!(pixel(&swapped, w, 0, 0), pixel(&rgba, w, 0, 0));
    }

    #[test]
    fn short_or_bogus_yuv_buffers_are_errors_not_panics() {
        let data = planar(HAL_PIXEL_FORMAT_YV12, 20, 12, 32, 4);
        for cut in [0, 1, 100, 384, 480, data.len() - 1] {
            let err = yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 20, 12, 32, &data[..cut])
                .expect_err("short buffer");
            assert_eq!(err.code(), "COMPOSITE_SHORT_BUFFER");
        }
        let i420 = planar(HAL_PIXEL_FORMAT_YCBCR_420_888, 21, 13, 32, 3);
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YCBCR_420_888, 21, 13, 32, &i420).is_ok());
        assert!(yuv420_to_rgba(
            HAL_PIXEL_FORMAT_YCBCR_420_888,
            21,
            13,
            32,
            &i420[..i420.len() - 1]
        )
        .is_err());
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 33, 3, 33, &[0u8; 4096]).is_ok());
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 20, 12, 8, &data).is_err());
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 0, 12, 32, &data).is_err());
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 9000, 12, 9000, &data).is_err());
        assert!(yuv420_to_rgba(HAL_PIXEL_FORMAT_YV12, 8192, 8192, 8192, &data).is_err());
        assert_eq!(
            yuv420_to_rgba(0x11, 20, 12, 32, &data),
            Err(CompositeError::UnsupportedFormat { format: 0x11 })
        );
    }

    #[test]
    fn single_yv12_layer_capture_is_converted_rgba() {
        let mut s = state();
        let data = planar(HAL_PIXEL_FORMAT_YV12, 20, 12, 32, 4);
        post(&mut s, 0x100, 0, (20, 12, 32, HAL_PIXEL_FORMAT_YV12), &data);
        let frame = s.capture_composite().expect("capture");
        assert!(!frame.composite);
        assert_eq!(frame.format, HAL_PIXEL_FORMAT_RGBA_8888);
        assert_eq!((frame.width, frame.height, frame.stride), (20, 12, 20));
        assert_eq!(frame.row_bytes, 80);
        assert_eq!(frame.rgba.len(), 20 * 12 * 4);
        assert_close(pixel(&frame.rgba, 20, 1, 1), EXPECTED[0], "red");
        assert_close(pixel(&frame.rgba, 20, 9, 7), EXPECTED[2], "blue");
    }

    #[test]
    fn cropped_video_fills_destination_without_sampling_padding() {
        for format in [HAL_PIXEL_FORMAT_YV12, HAL_PIXEL_FORMAT_YCBCR_420_888] {
            let mut s = state();
            let video = planar(format, 20, 12, 32, 4);
            post(&mut s, 1, 0, (20, 12, 32, format), &video);
            let layer = s.layers.get_mut(&1).unwrap();
            layer.latest.as_mut().unwrap().crop = Some(Rect {
                left: 4,
                top: 2,
                right: 12,
                bottom: 10,
            });
            layer.destination_frame = Some(Rect {
                left: 0,
                top: 0,
                right: 32,
                bottom: 32,
            });
            let frame = s.capture_composite().unwrap();
            assert_eq!((frame.width, frame.height), (32, 32));
            for y in [0, 31] {
                for x in [0, 15, 16, 31] {
                    let band = if x < 16 { 1 } else { 2 };
                    assert_close(pixel(&frame.rgba, 32, x, y), EXPECTED[band], "video band");
                }
            }
        }
    }

    #[test]
    fn video_layer_composites_behind_rgba_overlay() {
        for format in [HAL_PIXEL_FORMAT_YV12, HAL_PIXEL_FORMAT_YCBCR_420_888] {
            let mut s = state();
            let video = planar(format, 20, 12, 32, 4);
            post(&mut s, 0x100, 0, (20, 12, 32, format), &video);
            let mut overlay = vec![0u8; 20 * 12 * 4];
            for (i, px) in overlay.chunks_exact_mut(4).enumerate() {
                if i / 20 < 4 {
                    px.copy_from_slice(&[10, 200, 30, 255]);
                }
            }
            post(
                &mut s,
                0x101,
                1,
                (20, 12, 20, HAL_PIXEL_FORMAT_RGBA_8888),
                &overlay,
            );
            let frame = s.capture_composite().expect("composite");
            assert!(frame.composite, "format {format:#x}");
            assert_eq!(frame.layers, 2);
            assert_eq!((frame.width, frame.height), (20, 12));
            assert_eq!(pixel(&frame.rgba, 20, 2, 1), &[10, 200, 30, 255]);
            assert_close(pixel(&frame.rgba, 20, 2, 8), EXPECTED[0], "video red");
            assert_close(pixel(&frame.rgba, 20, 6, 8), EXPECTED[1], "video green");
            assert_close(pixel(&frame.rgba, 20, 10, 11), EXPECTED[2], "video blue");
            assert_close(pixel(&frame.rgba, 20, 14, 4), EXPECTED[3], "video white");
        }
    }

    fn rgb565_bytes(width: u32, height: u32, stride: u32, colors: &[[u8; 3]]) -> Vec<u8> {
        let mut data = vec![0u8; stride as usize * height as usize * 2];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let c = colors[(x / 2) % colors.len()];
                let r5 = u16::from(c[0] >> 3);
                let g6 = u16::from(c[1] >> 2);
                let b5 = u16::from(c[2] >> 3);
                let v = (r5 << 11) | (g6 << 5) | b5;
                let i = (y * stride as usize + x) * 2;
                data[i..i + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        data
    }

    #[test]
    fn rgb565_layers_convert_to_rgba_for_capture_and_composite() {
        let colors = [
            [255u8, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 255],
        ];
        let data = rgb565_bytes(8, 4, 16, &colors);
        let mut s = state();
        post(&mut s, 0x100, 0, (8, 4, 16, HAL_PIXEL_FORMAT_RGB_565), &data);
        let frame = s.capture_composite().expect("capture");
        assert!(!frame.composite);
        assert_eq!(frame.format, HAL_PIXEL_FORMAT_RGBA_8888);
        assert_eq!((frame.width, frame.height, frame.stride), (8, 4, 8));
        assert_eq!(frame.row_bytes, 32);
        assert_eq!(frame.rgba.len(), 8 * 4 * 4);
        for (i, want) in EXPECTED[..4].iter().enumerate() {
            assert_eq!(pixel(&frame.rgba, 8, i as u32 * 2, 1), want, "rgb565");
        }

        let mut s = state();
        post(&mut s, 0x100, 0, (8, 4, 16, HAL_PIXEL_FORMAT_RGB_565), &data);
        let mut overlay = vec![0u8; 8 * 4 * 4];
        for (i, px) in overlay.chunks_exact_mut(4).enumerate() {
            if i / 8 < 2 {
                px.copy_from_slice(&[10, 200, 30, 255]);
            }
        }
        post(
            &mut s,
            0x101,
            1,
            (8, 4, 8, HAL_PIXEL_FORMAT_RGBA_8888),
            &overlay,
        );
        let frame = s.capture_composite().expect("composite");
        assert!(frame.composite);
        assert_eq!(frame.layers, 2);
        assert_eq!(pixel(&frame.rgba, 8, 0, 0), &[10, 200, 30, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 0, 3), &[255, 0, 0, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 2, 3), &[0, 255, 0, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 4, 3), &[0, 0, 255, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 6, 3), &[255, 255, 255, 255]);

        let mut s = state();
        post(
            &mut s,
            0x100,
            0,
            (8, 4, 16, HAL_PIXEL_FORMAT_RGB_565),
            &data[..data.len() - 1],
        );
        assert_eq!(
            s.capture_composite().err(),
            Some(CompositeError::Unreadable { layer_id: 0x100 })
        );
    }

    #[test]
    fn rgbx8888_layers_are_opaque_rgba_for_capture_and_composite() {
        let mut data = vec![0u8; 8 * 4 * 4];
        for (i, px) in data.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[10, 200, 30, 0]);
            if i % 8 == 0 && i / 8 == 3 {
                px.copy_from_slice(&[255, 0, 0, 0]);
            }
        }
        let mut s = state();
        post(&mut s, 0x100, 0, (8, 4, 8, HAL_PIXEL_FORMAT_RGBX_8888), &data);
        let frame = s.capture_composite().expect("capture");
        assert!(!frame.composite);
        assert_eq!(frame.format, HAL_PIXEL_FORMAT_RGBA_8888);
        assert_eq!(pixel(&frame.rgba, 8, 0, 0), &[10, 200, 30, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 0, 3), &[255, 0, 0, 255]);

        let mut s = state();
        post(&mut s, 0x100, 0, (8, 4, 8, HAL_PIXEL_FORMAT_RGBX_8888), &data);
        post(
            &mut s,
            0x101,
            1,
            (8, 4, 8, HAL_PIXEL_FORMAT_RGBA_8888),
            &[0u8; 8 * 4 * 4],
        );
        let frame = s.capture_composite().expect("composite");
        assert!(frame.composite);
        assert_eq!(frame.format, HAL_PIXEL_FORMAT_RGBA_8888);
        assert_eq!(pixel(&frame.rgba, 8, 0, 0), &[10, 200, 30, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 1, 0), &[10, 200, 30, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 0, 3), &[255, 0, 0, 255]);
    }

    #[test]
    fn placement_translates_a_blast_destination_frame_layer() {
        let mut s = state();
        let background = [10u8, 200, 30, 255].repeat(8 * 4);
        post(&mut s, 0x100, 0, (8, 4, 8, HAL_PIXEL_FORMAT_RGBA_8888), &background);
        let dialog = [255u8, 0, 0, 255].repeat(2 * 2);
        post(&mut s, 0x101, 1, (2, 2, 2, HAL_PIXEL_FORMAT_RGBA_8888), &dialog);
        let layer = s.layers.get_mut(&0x101).expect("dialog layer");
        layer.destination_frame = Some(Rect {
            left: 0,
            top: 0,
            right: 2,
            bottom: 2,
        });
        assert!(s.set_layer_placement(
            BinderId(0x101),
            LayerPlacement {
                x: 4,
                y: 1,
                z: 1,
                alpha: 1.0,
                dim_amount: 0.0,
                secure: false,
            },
        ));
        let frame = s.capture_composite().expect("composite");
        assert_eq!((frame.width, frame.height), (8, 4));
        assert_eq!(pixel(&frame.rgba, 8, 0, 0), &[10, 200, 30, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 4, 1), &[255, 0, 0, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 5, 2), &[255, 0, 0, 255]);
        assert_eq!(pixel(&frame.rgba, 8, 3, 1), &[10, 200, 30, 255]);
    }

    #[test]
    fn truncated_yuv_layer_and_unknown_format_refuse_the_composite() {
        let mut s = state();
        let video = planar(HAL_PIXEL_FORMAT_YV12, 20, 12, 32, 4);
        post(
            &mut s,
            0x100,
            0,
            (20, 12, 32, HAL_PIXEL_FORMAT_YV12),
            &video[..500],
        );
        assert_eq!(
            s.capture_composite().err(),
            Some(CompositeError::Unreadable { layer_id: 0x100 })
        );
        post(
            &mut s,
            0x101,
            1,
            (20, 4, 20, HAL_PIXEL_FORMAT_RGBA_8888),
            &[255u8; 320],
        );
        assert_eq!(
            s.capture_composite().err(),
            Some(CompositeError::Unreadable { layer_id: 0x100 })
        );
        let mut s = state();
        post(&mut s, 0x100, 0, (20, 12, 32, 0x11), &video);
        post(
            &mut s,
            0x101,
            1,
            (20, 4, 20, HAL_PIXEL_FORMAT_RGBA_8888),
            &[255u8; 320],
        );
        assert_eq!(
            s.capture_composite().err(),
            Some(CompositeError::UnsupportedFormat { format: 0x11 })
        );
    }
}

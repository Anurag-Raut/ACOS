use std::collections::{BTreeMap, BTreeSet};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use raydo_parcel::{BinderId, Parcel, ParcelFd};

use crate::error::{Result, ServiceError};
use crate::exception::{
    write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT, EX_SECURITY,
    EX_UNSUPPORTED_OPERATION,
};
use crate::host::{CallResult, NodeRegistrar, PendingDelivery, ServiceObject};
use crate::modules::camera::{
    sink_code, RAYDO_FRAME_BLOB_MAGIC, RAYDO_FRAME_BLOB_VERSION, FRAME_SINK_DESCRIPTOR,
    FRAME_SINK_SERVICE, SURFACE_PARCEL_MAGIC_BQUE,
};

pub const SERVICE_NAME: &str = "media_projection";
pub const MANAGER_DESCRIPTOR: &str = "android.media.projection.IMediaProjectionManager";
pub const TOKEN_DESCRIPTOR: &str = "android.media.projection.IMediaProjection";
pub const CLIENT_CALLBACK_DESCRIPTOR: &str = "android.media.projection.IMediaProjectionCallback";
pub const WATCHER_CALLBACK_DESCRIPTOR: &str =
    "android.media.projection.IMediaProjectionWatcherCallback";
pub const SYSTEMUI_PACKAGE: &str = "com.android.systemui";
const CAPTURE_VIDEO_OUTPUT: &str = "android.permission.CAPTURE_VIDEO_OUTPUT";
const TYPE_MIRRORING: i32 = 1;
const TYPE_PRESENTATION: i32 = 2;
const TYPE_SCREEN_CAPTURE: i32 = 3;
const INVALID_DISPLAY: i32 = -1;
const TOKEN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION: i32 = 32;
const REUSE_ERROR: &str = "Don't re-use the resultData to retrieve the same projection instance, and don't use a token that has timed out. Don't take multiple captures by invoking MediaProjection#createVirtualDisplay multiple times on the same instance.";
const CAPTURE_FRAME_INTERVAL: Duration = Duration::from_millis(100);
const FRAME_BLOB_HEADER_LEN: u32 = 48;

#[derive(Debug)]
pub(crate) enum CaptureStartError {
    Denied,
    Android(ServiceError),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RecordingSession {
    pub(crate) waiting_for_consent: bool,
    pub(crate) virtual_display_id: i32,
    pub(crate) content_to_record: i32,
    pub(crate) display_to_record: i32,
    pub(crate) token_to_record: Option<BinderId>,
}

#[derive(Debug)]
struct ProjectionToken {
    binder: BinderId,
    uid: i32,
    package: String,
    target_sdk: i32,
    is_privileged: bool,
    grant_type: i32,
    created: Instant,
    count_starts: u32,
    virtual_display_id: i32,
    launch_cookie: Option<BinderId>,
    callback: Option<BinderId>,
    session: Option<RecordingSession>,
}

impl ProjectionToken {
    fn requires_foreground_service(&self) -> bool {
        self.target_sdk >= 29 && !self.is_privileged
    }

    fn info(&self) -> (String, i32) {
        (self.package.clone(), self.uid / 100_000)
    }
}

#[derive(Debug)]
pub(crate) struct Capture {
    pub(crate) token: u64,
    pub(crate) display_id: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) surface_name: String,
    pub(crate) surface_igbp: Option<u64>,
    pub(crate) owner_tag: Option<u32>,
    pub(crate) sink: Option<u64>,
    pub(crate) next_frame: Instant,
    pub(crate) frame_number: u64,
    pub(crate) active: bool,
    pub(crate) missing_sink_noted: bool,
}

#[derive(Debug, Default)]
struct ProjectionInner {
    tokens: BTreeMap<u64, ProjectionToken>,
    current: Option<u64>,
    client_callbacks: Vec<u64>,
    watcher_callbacks: Vec<u64>,
    captures: BTreeMap<i32, Capture>,
    pending_deliveries: Vec<PendingDelivery>,
    host_refs: BTreeSet<u64>,
    queued_retain: BTreeSet<u64>,
    queued_release: BTreeSet<u64>,
}

impl ProjectionInner {
    fn desired_refs(&self) -> BTreeSet<u64> {
        let mut desired = BTreeSet::new();
        desired.extend(self.client_callbacks.iter().copied());
        desired.extend(self.watcher_callbacks.iter().copied());
        for token in self.tokens.values() {
            if let Some(cookie) = token.launch_cookie {
                if !cookie.is_null() {
                    desired.insert(cookie.0);
                }
            }
            if let Some(session) = &token.session {
                if let Some(record) = session.token_to_record {
                    if !record.is_null() {
                        desired.insert(record.0);
                    }
                }
            }
        }
        for capture in self.captures.values() {
            if let Some(igbp) = capture.surface_igbp {
                if igbp != 0 {
                    desired.insert(igbp);
                }
            }
            if let Some(sink) = capture.sink {
                if sink != 0 {
                    desired.insert(sink);
                }
            }
        }
        desired
    }

    fn sync_refs(&mut self) {
        let desired = self.desired_refs();
        for id in &desired {
            self.queued_release.remove(id);
            if !self.host_refs.contains(id) {
                self.queued_retain.insert(*id);
            }
        }
        let stale: Vec<u64> = self
            .host_refs
            .iter()
            .copied()
            .filter(|id| !desired.contains(id))
            .collect();
        for id in stale {
            self.queued_retain.remove(&id);
            self.queued_release.insert(id);
        }
        let cancel_retain: Vec<u64> = self
            .queued_retain
            .iter()
            .copied()
            .filter(|id| !desired.contains(id))
            .collect();
        for id in cancel_retain {
            self.queued_retain.remove(&id);
        }
        let cancel_release: Vec<u64> = self
            .queued_release
            .iter()
            .copied()
            .filter(|id| !self.host_refs.contains(id))
            .collect();
        for id in cancel_release {
            self.queued_release.remove(&id);
        }
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        let ready: Vec<u64> = self
            .queued_retain
            .iter()
            .copied()
            .filter(|id| !self.host_refs.contains(id))
            .collect();
        let mut out = Vec::new();
        for id in ready {
            self.queued_retain.remove(&id);
            if self.host_refs.insert(id) {
                out.push(BinderId(id));
            }
        }
        out
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        let queued = std::mem::take(&mut self.queued_release);
        let mut out = Vec::new();
        for id in queued {
            if self.host_refs.remove(&id) {
                out.push(BinderId(id));
            }
        }
        out
    }

    fn release_all(&mut self) -> Vec<BinderId> {
        let held: Vec<BinderId> = self.host_refs.iter().copied().map(BinderId).collect();
        self.host_refs.clear();
        self.queued_retain.clear();
        self.queued_release.clear();
        self.tokens.clear();
        self.current = None;
        self.client_callbacks.clear();
        self.watcher_callbacks.clear();
        self.captures.clear();
        self.pending_deliveries.clear();
        held
    }

    fn queue_oneway(
        &mut self,
        target: u64,
        descriptor: &str,
        code: u32,
        method: &str,
        write_args: impl FnOnce(&mut Parcel),
    ) {
        if target == 0 {
            return;
        }
        let mut data = Parcel::new();
        let _ = data.write_interface_token(descriptor);
        write_args(&mut data);
        self.pending_deliveries.push(PendingDelivery {
            target: BinderId(target),
            interface: descriptor.to_string(),
            code,
            method: method.to_string(),
            data,
        });
    }

    fn dispatch_stop(&mut self, package: &str, user_id: i32) {
        let clients = self.client_callbacks.clone();
        for cb in clients {
            self.queue_oneway(cb, CLIENT_CALLBACK_DESCRIPTOR, 1, "onStop", |_| {});
        }
        let watchers = self.watcher_callbacks.clone();
        for cb in watchers {
            self.queue_oneway(cb, WATCHER_CALLBACK_DESCRIPTOR, 2, "onStop", |data| {
                let _ = data.write_string16(package);
                data.write_int32(user_id);
            });
        }
    }

    fn dispatch_start(&mut self, package: &str, user_id: i32) {
        let watchers = self.watcher_callbacks.clone();
        for cb in watchers {
            self.queue_oneway(cb, WATCHER_CALLBACK_DESCRIPTOR, 1, "onStart", |data| {
                let _ = data.write_string16(package);
                data.write_int32(user_id);
            });
        }
    }

    fn dispatch_resize(&mut self, width: i32, height: i32) {
        let clients = self.client_callbacks.clone();
        for cb in clients {
            self.queue_oneway(
                cb,
                CLIENT_CALLBACK_DESCRIPTOR,
                2,
                "onCapturedContentResize",
                |data| {
                    data.write_int32(width);
                    data.write_int32(height);
                },
            );
        }
    }

    fn dispatch_visibility(&mut self, visible: bool) {
        let clients = self.client_callbacks.clone();
        for cb in clients {
            self.queue_oneway(
                cb,
                CLIENT_CALLBACK_DESCRIPTOR,
                3,
                "onCapturedContentVisibilityChanged",
                |data| {
                    data.write_bool(visible);
                },
            );
        }
    }

    fn queue_sink_release(&mut self, sink: u64, stream_id: i32) {
        if sink == 0 {
            return;
        }
        let mut data = Parcel::new();
        let _ = data.write_interface_token(FRAME_SINK_DESCRIPTOR);
        data.write_int32(stream_id);
        self.pending_deliveries.push(PendingDelivery {
            target: BinderId(sink),
            interface: FRAME_SINK_DESCRIPTOR.to_string(),
            code: sink_code::RELEASE_STREAM,
            method: "releaseStream".to_string(),
            data,
        });
    }

    fn stop_current(&mut self) -> bool {
        let Some(id) = self.current.take() else {
            return false;
        };
        let Some((package, user_id)) = self.tokens.get(&id).map(ProjectionToken::info) else {
            self.sync_refs();
            return false;
        };
        self.dispatch_stop(&package, user_id);
        if let Some(cb) = self
            .tokens
            .get_mut(&id)
            .and_then(|token| token.callback.take())
        {
            self.client_callbacks.retain(|binder| *binder != cb.0);
        }
        let stream_ids: Vec<i32> = self
            .captures
            .iter()
            .filter(|(_, capture)| capture.token == id)
            .map(|(display_id, _)| *display_id)
            .collect();
        for display_id in stream_ids {
            if let Some(capture) = self.captures.remove(&display_id) {
                if let Some(sink) = capture.sink {
                    self.queue_sink_release(sink, display_id);
                }
            }
        }
        self.sync_refs();
        true
    }
}

fn queue_register_stream(
    deliveries: &mut Vec<PendingDelivery>,
    sink: u64,
    stream_id: i32,
    surface_name: &str,
    igbp: u64,
    width: i32,
    height: i32,
) {
    if sink == 0 || igbp == 0 {
        return;
    }
    let mut data = Parcel::new();
    let _ = data.write_interface_token(FRAME_SINK_DESCRIPTOR);
    data.write_int32(stream_id);
    let _ = data.write_string16(surface_name);
    data.write_int32(0);
    data.write_int32(SURFACE_PARCEL_MAGIC_BQUE as i32);
    data.write_strong_binder(BinderId(igbp));
    data.write_strong_binder(BinderId::NULL);
    data.write_int32(width);
    data.write_int32(height);
    deliveries.push(PendingDelivery {
        target: BinderId(sink),
        interface: FRAME_SINK_DESCRIPTOR.to_string(),
        code: sink_code::REGISTER_STREAM,
        method: "registerStream".to_string(),
        data,
    });
}

fn queue_release_stream(deliveries: &mut Vec<PendingDelivery>, sink: u64, stream_id: i32) {
    if sink == 0 {
        return;
    }
    let mut data = Parcel::new();
    let _ = data.write_interface_token(FRAME_SINK_DESCRIPTOR);
    data.write_int32(stream_id);
    deliveries.push(PendingDelivery {
        target: BinderId(sink),
        interface: FRAME_SINK_DESCRIPTOR.to_string(),
        code: sink_code::RELEASE_STREAM,
        method: "releaseStream".to_string(),
        data,
    });
}

fn build_frame_memfd(
    rgba: &[u8],
    width: i32,
    height: i32,
) -> std::result::Result<ParcelFd, ServiceError> {
    let header_len = FRAME_BLOB_HEADER_LEN;
    let rgba_len = u32::try_from(rgba.len()).map_err(|_| {
        ServiceError::Internal("projection frame is too large for the blob header".into())
    })?;
    let total = u64::from(header_len) + u64::from(rgba_len);
    let memfd = ParcelFd::memfd_sized("raydo-projection-frame", total).map_err(|e| {
        ServiceError::Internal(format!("projection frame memfd failed: {e}"))
    })?;
    let dup = memfd
        .try_clone()
        .map_err(|e| ServiceError::Internal(format!("projection frame memfd dup failed: {e}")))?;
    let mut file = std::fs::File::from(dup.into_owned());
    let mut hdr = [0u8; 48];
    let yuv_off = header_len + rgba_len;
    let fields: [u32; 12] = [
        RAYDO_FRAME_BLOB_MAGIC,
        RAYDO_FRAME_BLOB_VERSION,
        width as u32,
        height as u32,
        0,
        header_len,
        rgba_len,
        yuv_off,
        0,
        yuv_off,
        0,
        0,
    ];
    for (i, word) in fields.iter().enumerate() {
        hdr[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(&hdr))
        .and_then(|_| file.write_all(rgba))
        .and_then(|_| file.flush())
        .map_err(|e| ServiceError::Internal(format!("projection frame memfd write failed: {e}")))?;
    Ok(memfd)
}

fn scale_frame_rgba(
    frame: &crate::surface_client::FrameCapture,
    width: i32,
    height: i32,
) -> Vec<u8> {
    let dst_w = width.max(0) as usize;
    let dst_h = height.max(0) as usize;
    if dst_w == 0 || dst_h == 0 || dst_w > 8192 || dst_h > 8192 {
        return Vec::new();
    }
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    let row_bytes = frame.row_bytes;
    if src_w == 0
        || src_h == 0
        || row_bytes < src_w * 4
        || frame.rgba.len() < row_bytes * src_h
    {
        return Vec::new();
    }
    let Some(total) = dst_w.checked_mul(dst_h).and_then(|n| n.checked_mul(4)) else {
        return Vec::new();
    };
    let mut out = vec![0u8; total];
    for y in 0..dst_h {
        let sy = (y * src_h / dst_h).min(src_h - 1);
        let src_row = &frame.rgba[sy * row_bytes..sy * row_bytes + src_w * 4];
        let dst_row = &mut out[y * dst_w * 4..(y + 1) * dst_w * 4];
        for x in 0..dst_w {
            let sx = (x * src_w / dst_w).min(src_w - 1);
            dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[sx * 4..sx * 4 + 4]);
        }
    }
    out
}

#[derive(Debug)]
pub struct ProjectionState {
    inner: Mutex<ProjectionInner>,
    pub(crate) pms: Arc<Mutex<crate::pms::PmsState>>,
    pub(crate) atms: Arc<Mutex<crate::atms::AtmsState>>,
    pub(crate) compositor: Arc<Mutex<crate::surface_client::SurfaceState>>,
    nodes: NodeRegistrar,
}

impl ProjectionState {
    #[must_use]
    pub fn new(
        pms: Arc<Mutex<crate::pms::PmsState>>,
        atms: Arc<Mutex<crate::atms::AtmsState>>,
        compositor: Arc<Mutex<crate::surface_client::SurfaceState>>,
        nodes: NodeRegistrar,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ProjectionInner::default()),
            pms,
            atms,
            compositor,
            nodes,
        })
    }

    fn inner(&self) -> MutexGuard<'_, ProjectionInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn authorized(&self) -> bool {
        let uid = raydo_parcel::calling_uid() as i32;
        if matches!(uid, 0 | 1000) {
            return true;
        }
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages_for_uid(uid)
            .iter()
            .any(|package| package == SYSTEMUI_PACKAGE)
    }

    fn has_media_projection_fgs(&self, package: &str) -> bool {
        self.atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ams
            .host_services
            .starts
            .records()
            .iter()
            .any(|record| {
                record.package == package
                    && record.foreground.active
                    && (record.foreground.service_type
                        & FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
                        != 0
            })
    }

    pub(crate) fn start_capture(
        &self,
        token: BinderId,
        callback: BinderId,
        display_id: i32,
        width: i32,
        height: i32,
        surface: Option<(String, Option<u64>)>,
    ) -> std::result::Result<bool, CaptureStartError> {
        let mut inner = self.inner();
        let (target_sdk, invalid) = {
            let Some(record) = inner.tokens.get(&token.0) else {
                return Err(CaptureStartError::Denied);
            };
            if inner.current != Some(token.0) {
                return Err(CaptureStartError::Denied);
            }
            let timed_out = record.created.elapsed() > TOKEN_TIMEOUT;
            let invalid = timed_out
                || record.count_starts > 1
                || record.virtual_display_id != INVALID_DISPLAY;
            (record.target_sdk, invalid)
        };
        if invalid {
            if target_sdk >= 34 {
                inner.stop_current();
                return Err(CaptureStartError::Android(ServiceError::android(
                    EX_SECURITY,
                    REUSE_ERROR,
                )));
            }
            return Err(CaptureStartError::Denied);
        }
        if let Some(record) = inner.tokens.get_mut(&token.0) {
            record.virtual_display_id = display_id;
            if let Some(session) = record.session.as_mut() {
                if session.virtual_display_id == INVALID_DISPLAY {
                    session.virtual_display_id = display_id;
                }
            }
        }
        let (surface_name, surface_igbp) = match surface {
            Some((name, igbp)) => (name, igbp.filter(|id| *id != 0)),
            None => (String::new(), None),
        };
        let owner_tag = self.nodes.binder_owner(callback).or_else(|| {
            surface_igbp.and_then(|id| self.nodes.binder_owner(BinderId(id)))
        });
        let sink = if surface_igbp.is_some() {
            owner_tag.and_then(|tag| self.nodes.guest_service_for_tag(tag, FRAME_SINK_SERVICE))
        } else {
            None
        }
        .map(|binder| binder.0);
        let has_sink = sink.is_some();
        let capture = Capture {
            token: token.0,
            display_id,
            width,
            height,
            surface_name,
            surface_igbp,
            owner_tag,
            sink,
            next_frame: Instant::now(),
            frame_number: 0,
            active: true,
            missing_sink_noted: !has_sink,
        };
        if let (Some(sink), Some(igbp)) = (capture.sink, capture.surface_igbp) {
            queue_register_stream(
                &mut inner.pending_deliveries,
                sink,
                display_id,
                &capture.surface_name,
                igbp,
                width,
                height,
            );
        }
        inner.captures.insert(display_id, capture);
        inner.sync_refs();
        Ok(has_sink)
    }

    pub(crate) fn update_capture_surface(
        &self,
        display_id: i32,
        surface: Option<(String, Option<u64>)>,
    ) -> bool {
        let mut inner = self.inner();
        let Some(existing) = inner.captures.get(&display_id) else {
            return false;
        };
        let old_sink = existing.sink;
        let owner_tag = existing.owner_tag;
        let width = existing.width;
        let height = existing.height;
        let (surface_name, surface_igbp) = match surface {
            Some((name, igbp)) => (name, igbp.filter(|id| *id != 0)),
            None => (String::new(), None),
        };
        let sink = if surface_igbp.is_some() {
            owner_tag.and_then(|tag| self.nodes.guest_service_for_tag(tag, FRAME_SINK_SERVICE))
        } else {
            None
        }
        .map(|binder| binder.0);
        if let Some(sink) = old_sink {
            queue_release_stream(&mut inner.pending_deliveries, sink, display_id);
        }
        if let (Some(sink), Some(igbp)) = (sink, surface_igbp) {
            queue_register_stream(
                &mut inner.pending_deliveries,
                sink,
                display_id,
                &surface_name,
                igbp,
                width,
                height,
            );
        }
        let mut note_missing = false;
        if let Some(capture) = inner.captures.get_mut(&display_id) {
            capture.surface_name = surface_name;
            capture.surface_igbp = surface_igbp;
            capture.sink = sink;
            capture.next_frame = Instant::now();
            if capture.sink.is_none() && !capture.missing_sink_noted {
                capture.missing_sink_noted = true;
                note_missing = true;
            }
        }
        inner.sync_refs();
        note_missing
    }

    pub(crate) fn resize_capture(&self, display_id: i32, width: i32, height: i32) {
        let mut inner = self.inner();
        let Some(capture) = inner.captures.get_mut(&display_id) else {
            return;
        };
        capture.width = width;
        capture.height = height;
        capture.next_frame = Instant::now();
        inner.dispatch_resize(width, height);
    }

    pub(crate) fn release_capture(&self, display_id: i32) {
        let mut inner = self.inner();
        let Some(capture) = inner.captures.remove(&display_id) else {
            return;
        };
        if let Some(sink) = capture.sink {
            queue_release_stream(&mut inner.pending_deliveries, sink, display_id);
        }
        inner.sync_refs();
    }

    pub(crate) fn set_capture_active(&self, display_id: i32, active: bool) {
        let mut inner = self.inner();
        if let Some(capture) = inner.captures.get_mut(&display_id) {
            capture.active = active;
            if active {
                capture.next_frame = Instant::now();
            }
        }
    }

    pub(crate) fn advance_captures(&self, now: Instant) {
        let due: Vec<(i32, u64, i32, i32, u64, u64)> = {
            let inner = self.inner();
            inner
                .captures
                .values()
                .filter(|capture| capture.active && capture.sink.is_some() && now >= capture.next_frame)
                .map(|capture| {
                    (
                        capture.display_id,
                        capture.token,
                        capture.width,
                        capture.height,
                        capture.sink.unwrap_or(0),
                        capture.frame_number,
                    )
                })
                .collect()
        };
        if due.is_empty() {
            return;
        }
        let composite = self
            .compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .capture_composite_secure_masked();
        let Ok(frame) = composite else {
            let mut inner = self.inner();
            for (display_id, ..) in &due {
                if let Some(capture) = inner.captures.get_mut(display_id) {
                    capture.next_frame = now + CAPTURE_FRAME_INTERVAL;
                }
            }
            return;
        };
        for (display_id, token, width, height, sink, frame_number) in due {
            let rgba = scale_frame_rgba(&frame, width, height);
            if rgba.is_empty() {
                let mut inner = self.inner();
                if let Some(capture) = inner.captures.get_mut(&display_id) {
                    capture.next_frame = now + CAPTURE_FRAME_INTERVAL;
                }
                continue;
            }
            let memfd = match build_frame_memfd(&rgba, width, height) {
                Ok(fd) => fd,
                Err(_) => {
                    let mut inner = self.inner();
                    if let Some(capture) = inner.captures.get_mut(&display_id) {
                        capture.next_frame = now + CAPTURE_FRAME_INTERVAL;
                    }
                    continue;
                }
            };
            let next_number = frame_number.saturating_add(1);
            let timestamp_ns = crate::input_channel::monotonic_nanos();
            let mut inner = self.inner();
            let Some(capture) = inner.captures.get_mut(&display_id) else {
                continue;
            };
            if capture.token != token
                || capture.sink != Some(sink)
                || capture.width != width
                || capture.height != height
            {
                continue;
            }
            capture.frame_number = next_number;
            capture.next_frame = now + CAPTURE_FRAME_INTERVAL;
            let mut data = Parcel::new();
            let _ = data.write_interface_token(FRAME_SINK_DESCRIPTOR);
            data.write_int32(display_id);
            data.write_int32(width);
            data.write_int32(height);
            data.write_int64(next_number as i64);
            data.write_int64(timestamp_ns);
            data.write_int32(0);
            if data.write_file_descriptor(memfd.as_fd()).is_ok() {
                inner.pending_deliveries.push(PendingDelivery {
                    target: BinderId(sink),
                    interface: FRAME_SINK_DESCRIPTOR.to_string(),
                    code: sink_code::DELIVER_FRAME_FD,
                    method: "deliverFrameFd".to_string(),
                    data,
                });
            }
        }
    }

    pub(crate) fn take_pending_deliveries(&self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.inner().pending_deliveries)
    }

    pub(crate) fn can_project_audio(&self, projection: BinderId) -> bool {
        if projection.is_null() {
            return false;
        }
        let inner = self.inner();
        let Some(token) = inner.tokens.get(&projection.0) else {
            return false;
        };
        inner.current == Some(projection.0)
            && matches!(
                token.grant_type,
                TYPE_MIRRORING | TYPE_PRESENTATION | TYPE_SCREEN_CAPTURE
            )
    }

    pub(crate) fn drain_retained(&self) -> Vec<BinderId> {
        self.inner().drain_retained()
    }

    pub(crate) fn drain_released(&self) -> Vec<BinderId> {
        self.inner().drain_released()
    }

    pub(crate) fn release_all_refs(&self) -> Vec<BinderId> {
        self.inner().release_all()
    }

    fn create_projection(
        state: &Arc<Self>,
        uid: i32,
        package: &str,
        grant_type: i32,
    ) -> std::result::Result<BinderId, (i32, String)> {
        if package.is_empty() {
            return Err((
                EX_ILLEGAL_ARGUMENT,
                "package name must not be empty".to_string(),
            ));
        }
        let (target_sdk, is_privileged) = {
            let pms = state
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(installed) = pms.lookup(Some(package)) else {
                return Err((
                    EX_ILLEGAL_ARGUMENT,
                    format!("No package matching :{package}"),
                ));
            };
            (
                installed.app.target_sdk,
                installed.app.private_flags & (1 << 3) != 0,
            )
        };
        let owner = Arc::clone(state);
        let binder = state.nodes.register_with(TOKEN_DESCRIPTOR, move |binder| {
            Box::new(ProjectionTokenNode {
                state: Arc::clone(&owner),
                binder,
            }) as Box<dyn ServiceObject>
        });
        let mut inner = state.inner();
        inner.tokens.insert(
            binder.0,
            ProjectionToken {
                binder,
                uid,
                package: package.to_string(),
                target_sdk,
                is_privileged,
                grant_type,
                created: Instant::now(),
                count_starts: 0,
                virtual_display_id: INVALID_DISPLAY,
                launch_cookie: None,
                callback: None,
                session: None,
            },
        );
        Ok(binder)
    }
}

fn fail(reply: &mut Parcel, code: i32, message: &str) -> Result<bool> {
    write_exception(reply, code, message)?;
    Ok(true)
}

pub struct ProjectionManagerNode {
    state: Arc<ProjectionState>,
}

impl ProjectionManagerNode {
    #[must_use]
    pub fn new(state: Arc<ProjectionState>) -> Self {
        Self { state }
    }
}

impl ServiceObject for ProjectionManagerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != MANAGER_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            1 => {
                let uid = data.read_int32()?;
                let package = data.read_string16()?.unwrap_or_default();
                let granted = !package.is_empty()
                    && self
                        .state
                        .pms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .check_permission_for(Some(&package), CAPTURE_VIDEO_OUTPUT)
                        == crate::permissions::PERMISSION_GRANTED;
                let _ = uid;
                write_no_exception(reply);
                reply.write_int32(i32::from(granted));
                Ok(true)
            }
            2 => {
                let uid = data.read_int32()?;
                let package = data.read_string16()?.unwrap_or_default();
                let grant_type = data.read_int32()?;
                let _is_permanent = data.read_bool()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to grant projection permission",
                    );
                }
                match ProjectionState::create_projection(&self.state, uid, &package, grant_type) {
                    Ok(binder) => {
                        write_no_exception(reply);
                        reply.write_strong_binder(binder);
                        Ok(true)
                    }
                    Err((code, message)) => fail(reply, code, &message),
                }
            }
            3 => {
                let uid = data.read_int32()?;
                let package = data.read_string16()?.unwrap_or_default();
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Access denied, requires: android.permission.MANAGE_MEDIA_PROJECTION",
                    );
                }
                if package.is_empty() {
                    return fail(reply, EX_ILLEGAL_ARGUMENT, "package name must not be empty");
                }
                let inner = self.state.inner();
                let reuse = inner.current.and_then(|current| {
                    let token = inner.tokens.get(&current)?;
                    let session = token.session.as_ref()?;
                    (session.waiting_for_consent
                        && token.uid == uid
                        && token.package == package)
                        .then_some(token.binder)
                });
                write_no_exception(reply);
                reply.write_strong_binder_opt(reuse);
                Ok(true)
            }
            4 => {
                let projection = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to check if the given projection is current.",
                    );
                }
                let current = self.state.inner().current;
                let is_current =
                    current.is_some() && current == projection.map(|binder| binder.0);
                write_no_exception(reply);
                reply.write_int32(i32::from(is_current));
                Ok(true)
            }
            5 => {
                let projection = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to check if the given projection is valid.",
                    );
                }
                let inner = self.state.inner();
                let matched = inner.current.is_some()
                    && inner.current == projection.map(|binder| binder.0);
                if matched {
                    eprintln!("raydo-services: media_projection reusing token: consent review recorded");
                }
                write_no_exception(reply);
                Ok(true)
            }
            6 => {
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to get active projection info",
                    );
                }
                let inner = self.state.inner();
                let info = inner
                    .current
                    .and_then(|current| inner.tokens.get(&current))
                    .map(ProjectionToken::info);
                write_no_exception(reply);
                match info {
                    Some((package, user_id)) => {
                        reply.write_int32(1);
                        reply.write_string16(&package)?;
                        reply.write_int32(user_id);
                    }
                    None => {
                        reply.write_int32(0);
                    }
                }
                Ok(true)
            }
            7 => {
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to stop the active projection",
                    );
                }
                let mut inner = self.state.inner();
                inner.stop_current();
                write_no_exception(reply);
                Ok(true)
            }
            8 => {
                let width = data.read_int32()?;
                let height = data.read_int32()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to notify on captured content resize",
                    );
                }
                let mut inner = self.state.inner();
                if inner.current.is_some() {
                    inner.dispatch_resize(width, height);
                }
                write_no_exception(reply);
                Ok(true)
            }
            9 => {
                let visible = data.read_bool()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to notify on captured content visibility changed",
                    );
                }
                let mut inner = self.state.inner();
                if inner.current.is_some() {
                    inner.dispatch_visibility(visible);
                }
                write_no_exception(reply);
                Ok(true)
            }
            10 => {
                let callback = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to add projection callbacks",
                    );
                }
                if let Some(callback) = callback {
                    let mut inner = self.state.inner();
                    if !inner.watcher_callbacks.contains(&callback.0) {
                        inner.watcher_callbacks.push(callback.0);
                    }
                    inner.sync_refs();
                }
                write_no_exception(reply);
                Ok(true)
            }
            11 => {
                let callback = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION in order to remove projection callbacks",
                    );
                }
                if let Some(callback) = callback {
                    let mut inner = self.state.inner();
                    inner.watcher_callbacks.retain(|binder| *binder != callback.0);
                    inner.sync_refs();
                }
                write_no_exception(reply);
                Ok(true)
            }
            12 => {
                let present = data.read_int32()?;
                let session = if present != 0 {
                    let flags = data.read_int32()?;
                    let virtual_display_id = data.read_int32()?;
                    let content_to_record = data.read_int32()?;
                    let display_to_record = data.read_int32()?;
                    let token_to_record = if flags & 8 != 0 {
                        data.read_strong_binder()?
                    } else {
                        None
                    };
                    Some(RecordingSession {
                        waiting_for_consent: flags & 16 != 0,
                        virtual_display_id,
                        content_to_record,
                        display_to_record,
                        token_to_record,
                    })
                } else {
                    None
                };
                let projection = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to set session details.",
                    );
                }
                let mut inner = self.state.inner();
                let current = inner.current;
                if current.is_none()
                    || current != projection.map(|binder| binder.0)
                {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Unable to set ContentRecordingSession on non-current MediaProjection",
                    );
                }
                let stored = if let Some(current) = current {
                    if let Some(token) = inner.tokens.get_mut(&current) {
                        token.session = session;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                inner.sync_refs();
                write_no_exception(reply);
                reply.write_int32(i32::from(stored));
                Ok(true)
            }
            13 => {
                let _consent_result = data.read_int32()?;
                let projection = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Access denied, requires: android.permission.MANAGE_MEDIA_PROJECTION",
                    );
                }
                let inner = self.state.inner();
                if inner.current.is_some() && inner.current == projection.map(|binder| binder.0) {
                    eprintln!("raydo-services: media_projection review consent result recorded");
                }
                write_no_exception(reply);
                Ok(true)
            }
            other => fail(
                reply,
                EX_UNSUPPORTED_OPERATION,
                &format!("unsupported IMediaProjectionManager transaction code {other}"),
            ),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.state.inner().pending_deliveries)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state.inner().drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state.inner().drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.state.inner().release_all()
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        let inner = self.state.inner();
        if !inner.pending_deliveries.is_empty() {
            return Some(Instant::now());
        }
        inner
            .captures
            .values()
            .filter(|capture| capture.active && capture.sink.is_some())
            .map(|capture| capture.next_frame)
            .min()
    }

    fn advance_timed(&mut self, now: Instant) {
        self.state.advance_captures(now);
    }
}

struct ProjectionTokenNode {
    state: Arc<ProjectionState>,
    binder: BinderId,
}

impl ProjectionTokenNode {
    fn apply_flags(grant_type: i32, flags: i32) -> std::result::Result<i32, (i32, String)> {
        match grant_type {
            TYPE_SCREEN_CAPTURE => Ok((flags & !8) | 16 | 2),
            TYPE_MIRRORING => Ok((flags & !(1 | 16)) | 8 | 2),
            TYPE_PRESENTATION => Ok((flags & !8) | 1 | 2 | 16),
            _ => Err((
                EX_ILLEGAL_ARGUMENT,
                "Unknown MediaProjection type".to_string(),
            )),
        }
    }

    fn handle_start(
        &self,
        callback: Option<BinderId>,
        reply: &mut Parcel,
    ) -> Result<bool> {
        let Some(callback) = callback else {
            return fail(reply, EX_ILLEGAL_ARGUMENT, "callback must not be null");
        };
        let (uid, package, requires_fgs, already_current) = {
            let inner = self.state.inner();
            let Some(token) = inner.tokens.get(&self.binder.0) else {
                return fail(reply, EX_SECURITY, "MediaProjection is not valid");
            };
            (
                token.uid,
                token.package.clone(),
                token.requires_foreground_service(),
                inner.current == Some(self.binder.0),
            )
        };
        let has_fgs = self.state.has_media_projection_fgs(&package);
        let mut inner = self.state.inner();
        if already_current {
            if let Some(token) = inner.tokens.get_mut(&self.binder.0) {
                token.count_starts = token.count_starts.saturating_add(1);
            }
            eprintln!(
                "raydo-services: media_projection UID {uid} attempted to start already started MediaProjection"
            );
            write_no_exception(reply);
            return Ok(true);
        }
        if requires_fgs && !has_fgs {
            return fail(
                reply,
                EX_SECURITY,
                "Media projections require a foreground service of type ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION",
            );
        }
        if let Some(token) = inner.tokens.get_mut(&self.binder.0) {
            token.callback = Some(callback);
        }
        if !inner.client_callbacks.contains(&callback.0) {
            inner.client_callbacks.push(callback.0);
        }
        inner.stop_current();
        inner.current = Some(self.binder.0);
        if let Some(token) = inner.tokens.get_mut(&self.binder.0) {
            token.count_starts = token.count_starts.saturating_add(1);
        }
        let info = inner
            .tokens
            .get(&self.binder.0)
            .map(ProjectionToken::info)
            .unwrap_or((package, uid / 100_000));
        inner.dispatch_start(&info.0, info.1);
        inner.sync_refs();
        write_no_exception(reply);
        Ok(true)
    }

    fn handle_is_valid(&self, reply: &mut Parcel) -> Result<bool> {
        if !self.state.authorized() {
            return fail(
                reply,
                EX_SECURITY,
                "Requires MANAGE_MEDIA_PROJECTION to check if this projection is valid.",
            );
        }
        let mut inner = self.state.inner();
        let Some(token) = inner.tokens.get(&self.binder.0) else {
            return fail(reply, EX_SECURITY, "MediaProjection is not valid");
        };
        let timed_out = token.created.elapsed() > TOKEN_TIMEOUT;
        let virtual_display_created = token.virtual_display_id != INVALID_DISPLAY;
        let valid = !timed_out && token.count_starts <= 1 && !virtual_display_created;
        if valid {
            write_no_exception(reply);
            reply.write_int32(1);
            return Ok(true);
        }
        if token.target_sdk >= 34 {
            inner.stop_current();
            return fail(reply, EX_SECURITY, REUSE_ERROR);
        }
        write_no_exception(reply);
        reply.write_int32(0);
        Ok(true)
    }
}

impl ServiceObject for ProjectionTokenNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != TOKEN_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            1 => {
                let callback = data.read_strong_binder()?;
                self.handle_start(callback, reply)
            }
            2 => {
                let mut inner = self.state.inner();
                if inner.current == Some(self.binder.0) {
                    inner.stop_current();
                }
                write_no_exception(reply);
                Ok(true)
            }
            3 | 4 | 5 => {
                let inner = self.state.inner();
                let Some(token) = inner.tokens.get(&self.binder.0) else {
                    return fail(reply, EX_SECURITY, "MediaProjection is not valid");
                };
                let value = match code {
                    3 => matches!(
                        token.grant_type,
                        TYPE_MIRRORING | TYPE_PRESENTATION | TYPE_SCREEN_CAPTURE
                    ),
                    4 => matches!(token.grant_type, TYPE_MIRRORING | TYPE_SCREEN_CAPTURE),
                    _ => false,
                };
                write_no_exception(reply);
                reply.write_int32(i32::from(value));
                Ok(true)
            }
            6 => {
                let flags = data.read_int32()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to apply virtual display flags.",
                    );
                }
                let inner = self.state.inner();
                let Some(token) = inner.tokens.get(&self.binder.0) else {
                    return fail(reply, EX_SECURITY, "MediaProjection is not valid");
                };
                match Self::apply_flags(token.grant_type, flags) {
                    Ok(applied) => {
                        write_no_exception(reply);
                        reply.write_int32(applied);
                        Ok(true)
                    }
                    Err((error_code, message)) => fail(reply, error_code, &message),
                }
            }
            7 => {
                let callback = data.read_strong_binder()?;
                let Some(callback) = callback else {
                    return fail(reply, EX_ILLEGAL_ARGUMENT, "callback must not be null");
                };
                let mut inner = self.state.inner();
                if !inner.client_callbacks.contains(&callback.0) {
                    inner.client_callbacks.push(callback.0);
                }
                inner.sync_refs();
                write_no_exception(reply);
                Ok(true)
            }
            8 => {
                let callback = data.read_strong_binder()?;
                let Some(callback) = callback else {
                    return fail(reply, EX_ILLEGAL_ARGUMENT, "callback must not be null");
                };
                let mut inner = self.state.inner();
                inner
                    .client_callbacks
                    .retain(|binder| *binder != callback.0);
                inner.sync_refs();
                write_no_exception(reply);
                Ok(true)
            }
            9 => {
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to get launch cookie.",
                    );
                }
                let inner = self.state.inner();
                let Some(token) = inner.tokens.get(&self.binder.0) else {
                    return fail(reply, EX_SECURITY, "MediaProjection is not valid");
                };
                write_no_exception(reply);
                reply.write_strong_binder_opt(token.launch_cookie);
                Ok(true)
            }
            10 => {
                let cookie = data.read_strong_binder()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to set launch cookie.",
                    );
                }
                let mut inner = self.state.inner();
                let Some(token) = inner.tokens.get_mut(&self.binder.0) else {
                    return fail(reply, EX_SECURITY, "MediaProjection is not valid");
                };
                token.launch_cookie = cookie;
                inner.sync_refs();
                write_no_exception(reply);
                Ok(true)
            }
            11 => self.handle_is_valid(reply),
            12 => {
                let display_id = data.read_int32()?;
                if !self.state.authorized() {
                    return fail(
                        reply,
                        EX_SECURITY,
                        "Requires MANAGE_MEDIA_PROJECTION to notify virtual display created.",
                    );
                }
                let mut inner = self.state.inner();
                let Some(token) = inner.tokens.get_mut(&self.binder.0) else {
                    return fail(reply, EX_SECURITY, "MediaProjection is not valid");
                };
                token.virtual_display_id = display_id;
                if let Some(session) = token.session.as_mut() {
                    if session.virtual_display_id == INVALID_DISPLAY {
                        session.virtual_display_id = display_id;
                    }
                }
                inner.sync_refs();
                write_no_exception(reply);
                Ok(true)
            }
            other => fail(
                reply,
                EX_UNSUPPORTED_OPERATION,
                &format!("unsupported IMediaProjection transaction code {other}"),
            ),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.state.inner().pending_deliveries)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state.inner().drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state.inner().drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.state.inner().release_all()
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        let inner = self.state.inner();
        if !inner.pending_deliveries.is_empty() {
            return Some(Instant::now());
        }
        inner
            .captures
            .values()
            .filter(|capture| capture.active && capture.sink.is_some())
            .map(|capture| capture.next_frame)
            .min()
    }

    fn advance_timed(&mut self, now: Instant) {
        self.state.advance_captures(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ModuleConfig, ModuleRegistry, Profile};
    use crate::ServiceHost;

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

    fn setup() -> (ServiceHost, Arc<ProjectionState>, BinderId, String) {
        let mut host = ServiceHost::standard();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach(
                &mut host,
                crate::modules::media_projection::MODULE_ID,
                Profile::Real,
                &ModuleConfig::default(),
            )
            .expect("attach");
        let state = host.projection_state().expect("projection state");
        let package = state
            .pms
            .lock()
            .expect("pms")
            .primary()
            .package
            .package_name
            .clone();
        let manager = host
            .check_service(SERVICE_NAME)
            .expect("check")
            .expect("manager");
        (host, state, manager, package)
    }

    fn create_token(
        host: &mut ServiceHost,
        manager: BinderId,
        uid: i32,
        package: &str,
    ) -> BinderId {
        let mut reply = call(host, manager, MANAGER_DESCRIPTOR, 2, |data| {
            data.write_int32(uid);
            data.write_string16(package).expect("package");
            data.write_int32(TYPE_SCREEN_CAPTURE);
            data.write_bool(false);
        });
        assert_eq!(reply.read_int32().expect("exception"), 0);
        reply.read_strong_binder().expect("binder").expect("token")
    }

    fn start_token(host: &mut ServiceHost, token: BinderId, callback: BinderId) -> Parcel {
        call(host, token, TOKEN_DESCRIPTOR, 1, |data| {
            data.write_strong_binder_opt(Some(callback));
        })
    }

    fn is_current(host: &mut ServiceHost, manager: BinderId, token: BinderId) -> bool {
        let mut reply = call(host, manager, MANAGER_DESCRIPTOR, 4, |data| {
            data.write_strong_binder_opt(Some(token));
        });
        assert_eq!(reply.read_int32().expect("exception"), 0);
        reply.read_int32().expect("bool") != 0
    }

    #[test]
    fn create_projection_validates_package_and_permission() {
        let (mut host, _state, manager, package) = setup();
        let mut reply = call(&mut host, manager, MANAGER_DESCRIPTOR, 2, |data| {
            data.write_int32(1);
            data.write_string16("").expect("pkg");
            data.write_int32(TYPE_SCREEN_CAPTURE);
            data.write_bool(false);
        });
        assert_eq!(
            reply.read_int32().expect("exception"),
            EX_ILLEGAL_ARGUMENT
        );
        let mut reply = call(&mut host, manager, MANAGER_DESCRIPTOR, 2, |data| {
            data.write_int32(1);
            data.write_string16("no.such.pkg").expect("pkg");
            data.write_int32(TYPE_SCREEN_CAPTURE);
            data.write_bool(false);
        });
        assert_eq!(call_exception(&reply), EX_ILLEGAL_ARGUMENT);
        let token = create_token(&mut host, manager, 10_555, &package);
        assert!(!is_current(&mut host, manager, token));

        raydo_parcel::registry::push_calling_identity(10_555, 100);
        let mut reply = call(&mut host, manager, MANAGER_DESCRIPTOR, 2, |data| {
            data.write_int32(10_555);
            data.write_string16(&package).expect("pkg");
            data.write_int32(TYPE_SCREEN_CAPTURE);
            data.write_bool(false);
        });
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(call_exception(&reply), EX_SECURITY);
    }

    fn call_exception(reply: &Parcel) -> i32 {
        let mut reply = reply.clone();
        reply.set_data_position(0);
        reply.read_int32().expect("exception")
    }

    #[test]
    fn token_start_rules_callbacks_and_stop_dispatch() {
        let (mut host, state, manager, package) = setup();
        let token = create_token(&mut host, manager, 1, &package);
        let mut flags = call(&mut host, token, TOKEN_DESCRIPTOR, 6, |data| {
            data.write_int32(8);
        });
        assert_eq!(flags.read_int32().expect("exception"), 0);
        assert_eq!(flags.read_int32().expect("flags"), 18);
        for (code, expected) in [(3, 1), (4, 1), (5, 0)] {
            let mut reply = call(&mut host, token, TOKEN_DESCRIPTOR, code, |_| {});
            assert_eq!(reply.read_int32().expect("exception"), 0);
            assert_eq!(reply.read_int32().expect("bool"), expected);
        }
        let callback = BinderId(0x9001);
        let mut no_cb = call(&mut host, token, TOKEN_DESCRIPTOR, 1, |data| {
            data.write_strong_binder_opt(None);
        });
        assert_eq!(call_exception(&no_cb), EX_ILLEGAL_ARGUMENT);

        let mut denied = start_token(&mut host, token, callback);
        assert_eq!(call_exception(&denied), EX_SECURITY);
        {
            let mut inner = state.inner();
            let record = inner.tokens.get_mut(&token.0).expect("token");
            record.is_privileged = true;
        }
        let watcher = BinderId(0x9100);
        let mut registered = call(&mut host, manager, MANAGER_DESCRIPTOR, 10, |data| {
            data.write_strong_binder_opt(Some(watcher));
        });
        assert_eq!(registered.read_int32().expect("exception"), 0);
        let _ = host.take_deliveries();
        let mut started = start_token(&mut host, token, callback);
        assert_eq!(started.read_int32().expect("exception"), 0);
        assert!(is_current(&mut host, manager, token));
        let deliveries = host.take_deliveries();
        assert!(deliveries
            .iter()
            .any(|d| d.target == watcher && d.code == 1
                && d.interface == WATCHER_CALLBACK_DESCRIPTOR));
        {
            let inner = state.inner();
            assert!(inner.host_refs.contains(&callback.0));
            assert!(inner.host_refs.contains(&watcher.0));
        }

        let mut stopped = call(&mut host, token, TOKEN_DESCRIPTOR, 2, |_| {});
        assert_eq!(stopped.read_int32().expect("exception"), 0);
        assert!(!is_current(&mut host, manager, token));
        let deliveries = host.take_deliveries();
        assert!(deliveries
            .iter()
            .any(|d| d.target == callback && d.code == 1));
        assert!(deliveries
            .iter()
            .any(|d| d.target == watcher && d.code == 2));
        {
            let inner = state.inner();
            assert!(!inner.host_refs.contains(&callback.0));
            assert!(inner.host_refs.contains(&watcher.0));
        }
        let mut removed = call(&mut host, manager, MANAGER_DESCRIPTOR, 11, |data| {
            data.write_strong_binder_opt(Some(watcher));
        });
        assert_eq!(removed.read_int32().expect("exception"), 0);
        assert!(!state.inner().host_refs.contains(&watcher.0));
    }

    #[test]
    fn token_is_valid_rejects_reuse_and_stops_projection() {
        let (mut host, state, manager, package) = setup();
        let token = create_token(&mut host, manager, 1, &package);
        {
            let mut inner = state.inner();
            inner.tokens.get_mut(&token.0).expect("token").is_privileged = true;
        }
        let callback = BinderId(0x9201);
        let mut started = start_token(&mut host, token, callback);
        assert_eq!(started.read_int32().expect("exception"), 0);
        let mut created = call(&mut host, token, TOKEN_DESCRIPTOR, 12, |data| {
            data.write_int32(7);
        });
        assert_eq!(created.read_int32().expect("exception"), 0);
        let mut reused = call(&mut host, token, TOKEN_DESCRIPTOR, 11, |_| {});
        assert_eq!(call_exception(&reused), EX_SECURITY);
        let mut reused = reused;
        reused.set_data_position(4);
        let mut reply = reused;
        let _ = reply.read_int32();
        let message = {
            let mut fresh = call(&mut host, token, TOKEN_DESCRIPTOR, 11, |_| {});
            let code = fresh.read_int32().expect("code");
            assert_eq!(code, EX_SECURITY);
            fresh.read_string16().expect("message").unwrap_or_default()
        };
        assert_eq!(message, REUSE_ERROR);
        assert!(!is_current(&mut host, manager, token));
        let deliveries = host.take_deliveries();
        assert!(deliveries
            .iter()
            .any(|d| d.target == callback && d.code == 1));
    }

    #[test]
    fn manager_has_projection_permission_and_active_info() {
        let (mut host, _state, manager, package) = setup();
        let mut reply = call(&mut host, manager, MANAGER_DESCRIPTOR, 1, |data| {
            data.write_int32(1);
            data.write_string16(&package).expect("pkg");
        });
        assert_eq!(reply.read_int32().expect("exception"), 0);
        assert_eq!(reply.read_int32().expect("bool"), 0);
        let mut info = call(&mut host, manager, MANAGER_DESCRIPTOR, 6, |_| {});
        assert_eq!(info.read_int32().expect("exception"), 0);
        assert_eq!(info.read_int32().expect("present"), 0);
    }
}

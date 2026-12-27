use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use acos_parcel::{BinderId, Parcel};

use crate::error::{Result, ServiceError};
use crate::exception::{
    write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT, EX_SECURITY,
    EX_UNSUPPORTED_OPERATION,
};
use crate::host::{CallResult, NodeRegistrar, PendingDelivery, ServiceObject};
use crate::modules::camera::{sink_code, FRAME_SINK_DESCRIPTOR};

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
    pub(crate) sink: Option<u64>,
    pub(crate) next_frame: Instant,
    pub(crate) frame_number: u64,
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
        let uid = acos_parcel::calling_uid() as i32;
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
        method: &acos_aidl::MethodInfo,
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
                        "Requires MANAGE_MEDIA_PROJECTION to get projection",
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
                    eprintln!("acos-services: media_projection reusing token: consent review recorded");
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
                        "Requires MANAGE_MEDIA_PROJECTION to set review granted consent result.",
                    );
                }
                let inner = self.state.inner();
                if inner.current.is_some() && inner.current == projection.map(|binder| binder.0) {
                    eprintln!("acos-services: media_projection review consent result recorded");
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
        inner.captures.values().map(|capture| capture.next_frame).min()
    }

    fn advance_timed(&mut self, _now: Instant) {}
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
                "acos-services: media_projection UID {uid} attempted to start already started MediaProjection"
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
        method: &acos_aidl::MethodInfo,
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
        inner.captures.values().map(|capture| capture.next_frame).min()
    }

    fn advance_timed(&mut self, _now: Instant) {}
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

        acos_parcel::registry::push_calling_identity(10_555, 100);
        let mut reply = call(&mut host, manager, MANAGER_DESCRIPTOR, 2, |data| {
            data.write_int32(10_555);
            data.write_string16(&package).expect("pkg");
            data.write_int32(TYPE_SCREEN_CAPTURE);
            data.write_bool(false);
        });
        acos_parcel::registry::pop_calling_identity();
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

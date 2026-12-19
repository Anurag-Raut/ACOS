//! One View = one DevTools target in the session's browser context.
//!
//! Everything the guest provider needs from a page lives here: viewport and
//! device metrics, navigation + the callbacks derived from DevTools events,
//! JavaScript both ways, deterministic frames, input, request-interception
//! pauses and the accessibility tree exported in **display coordinates**.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ax::{self, AxNode};
use crate::broker::Browser;
use crate::error::{Error, Result};
use crate::cdp::{CdpError, PendingReply};
use crate::fair::{Attempt, AttemptCtx, FramePriority};
use crate::wire::{code, FMT_PNG};

/// The page's size in device pixels and the Android density it maps to.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub density: f64,
}

impl Viewport {
    pub fn new(width: u32, height: u32, density: f64) -> Result<Self> {
        if width == 0 || height == 0 || width > 20_000 || height > 20_000 {
            return Err(Error::proto(
                code::INVALID_VIEWPORT,
                format!("viewport {width}x{height} is out of range"),
            ));
        }
        if !(density.is_finite() && density > 0.0 && density <= 16.0) {
            return Err(Error::proto(
                code::INVALID_VIEWPORT,
                format!("density {density} is out of range"),
            ));
        }
        Ok(Self {
            width,
            height,
            density,
        })
    }
}

/// The two `WebSettings` viewport switches the wire (`view.settings`,
/// WIRE.md §4.2) can carry, and what each one means in the engine.
///
/// Android's contract (WV8 decision, recorded in `DECISIONS.md`):
///
/// * `useWideViewPort = false` (the **default**, exactly what Chromium's
///   `WebView` does) — the layout viewport is the View's width in CSS px
///   (`device px / density`) and `<meta name="viewport">` is ignored.
/// * `useWideViewPort = true` — the page's `<meta viewport>` is honoured and,
///   without one, Chromium's Android default layout viewport of 980 CSS px is
///   used (`Emulation.setDeviceMetricsOverride` with `mobile: true`).
/// * `loadWithOverviewMode = true` — after the page lays out, the page is
///   scaled down so its whole width fits the View
///   (`Emulation.setPageScaleFactor(cssWidth / layoutWidth)`), which is what
///   `WebView.setLoadWithOverviewMode` does; the layout width does not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewportOptions {
    /// `WebSettings.setUseWideViewPort`.
    pub wide: bool,
    /// `WebSettings.setLoadWithOverviewMode`.
    pub overview: bool,
}

#[derive(Debug, Clone)]
pub struct EngineSettings {
    cache_mode: i64,
    loads_images: bool,
    block_network_image: bool,
    block_network_loads: bool,
    dom_storage_enabled: bool,
    dom_storage_script: Option<String>,
    support_zoom: bool,
    built_in_zoom_controls: bool,
    display_zoom_controls: bool,
    text_zoom: i64,
    font_families: HashMap<String, String>,
    font_families_applied: bool,
    font_sizes: HashMap<String, i64>,
    text_zoom_script: Option<String>,
    mixed_content_mode: i64,
    support_multiple_windows: bool,
    popup_block_script: Option<String>,
    allow_file_access: Option<bool>,
    allow_file_access_from_file_urls: Option<bool>,
    accept_third_party_cookies: Option<bool>,
    network_enabled: bool,
}


fn is_trustworthy_url(url: &str) -> bool {
    if url.starts_with("https://") || url.starts_with("wss://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if let Some(bracketed) = host.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or(host)
    }
    .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::Ipv4Addr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
        || host
            .parse::<std::net::Ipv6Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

fn is_restricting_document(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("wss://")
}

fn mixed_content_blocked_by(
    mode: i64,
    url: &str,
    resource_type: &str,
    frame_url: &str,
    is_main_doc: bool,
) -> bool {
    if mode == 0 || !url.starts_with("http://") || is_trustworthy_url(url) {
        return false;
    }
    if !is_restricting_document(frame_url) {
        return false;
    }
    if resource_type == "Document" && is_main_doc {
        return false;
    }
    if mode == 1 {
        return true;
    }
    !matches!(resource_type, "Image" | "Media")
}

fn is_android_asset(url: &str) -> bool {
    url.starts_with("file:///android_asset/")
}

fn is_android_res(url: &str) -> bool {
    url.starts_with("file:///android_res/")
}

fn is_script_read_resource(resource_type: &str) -> bool {
    matches!(resource_type, "XHR" | "Fetch" | "EventSource" | "Ping" | "Other")
}

fn file_request_denied_by_policy(
    allow_file_access: Option<bool>,
    from_file_urls: Option<bool>,
    url: &str,
    resource_type: &str,
    is_main_doc: bool,
) -> bool {
    if is_android_res(url) {
        return true;
    }
    if !url.starts_with("file://") {
        return false;
    }
    let asset = is_android_asset(url);
    if !asset && allow_file_access == Some(false) {
        return true;
    }
    if is_main_doc {
        return false;
    }
    if is_script_read_resource(resource_type) {
        if asset {
            return from_file_urls != Some(true);
        }
        return from_file_urls == Some(false);
    }
    false
}

fn response_allows_file_origin(headers: &Value) -> bool {
    headers
        .as_object()
        .map(|obj| {
            obj.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("access-control-allow-origin") && v.as_str() == Some("*")
            })
        })
        .unwrap_or(false)
}

fn file_response_denied_by_policy(
    allow_file_access: Option<bool>,
    from_file_urls: Option<bool>,
    url: &str,
    resource_type: &str,
    is_main_doc: bool,
    headers: &Value,
) -> bool {
    if !url.starts_with("file://") {
        return false;
    }
    if is_android_res(url) {
        return true;
    }
    let asset = is_android_asset(url);
    if !asset && allow_file_access == Some(false) {
        return true;
    }
    if is_main_doc {
        return false;
    }
    if is_script_read_resource(resource_type) {
        if asset {
            return from_file_urls != Some(true);
        }
        return match from_file_urls {
            Some(true) => false,
            Some(false) => true,
            None => !response_allows_file_origin(headers),
        };
    }
    false
}

const POPUP_BLOCK_SOURCE: &str = "(function(){if(window.__acos_popup_orig_open)return;var o=window.open;window.__acos_popup_orig_open=o;window.open=function(){try{var w=o.apply(window,arguments);if(w){w.close();}}catch(e){}return null;};})();";
const POPUP_RESTORE_SOURCE: &str = "(()=>{if(window.__acos_popup_orig_open){try{window.open=window.__acos_popup_orig_open;}catch(e){}try{delete window.__acos_popup_orig_open;}catch(e){}}})();";
const FILE_FETCH_SHIM_SOURCE: &str = r#"
(() => {
  if (location.protocol !== 'file:' || !window.fetch) return;
  const nativeFetch = window.fetch;
  const NativeXHR = window.XMLHttpRequest;
  const NativeURL = window.URL;
  window.fetch = function (input, init) {
    const raw = typeof input === 'string' ? input : (input && input.url) ? input.url : String(input);
    let target;
    try { target = new NativeURL(raw, document.baseURI); } catch (e) { return nativeFetch.apply(this, arguments); }
    if (target.protocol !== 'file:') return nativeFetch.apply(this, arguments);
    const opts = init || {};
    const method = (opts.method || (input && input.method) || 'GET').toUpperCase();
    const headers = new Headers(opts.headers || (input && input.headers) || undefined);
    const xhr = new NativeXHR();
    xhr.open(method, target.href, true);
    xhr.responseType = 'arraybuffer';
    try { headers.forEach((v, k) => xhr.setRequestHeader(k, v)); } catch (e) {}
    if (opts.credentials === 'include') xhr.withCredentials = true;
    const signal = opts.signal || (input && input.signal);
    if (signal) {
      if (signal.aborted) return Promise.reject(new DOMException('The operation was aborted.', 'AbortError'));
      signal.addEventListener('abort', () => xhr.abort(), { once: true });
    }
    const readBody = () => {
      if (opts.body !== undefined) return Promise.resolve(opts.body);
      if (input && typeof input !== 'string' && input.body !== undefined && input.body !== null) {
        if (typeof input.arrayBuffer === 'function') return input.arrayBuffer();
        if (typeof input.text === 'function') return input.text();
        return Promise.resolve(input.body);
      }
      return Promise.resolve(undefined);
    };
    return readBody().catch(() => undefined).then((body) => new Promise((resolve, reject) => {
      xhr.onload = () => {
        const status = xhr.status || 200;
        const h = new Headers();
        String(xhr.getAllResponseHeaders() || '').trim().split(/[\r\n]+/).forEach((line) => {
          const i = line.indexOf(':');
          if (i > 0) {
            try { h.append(line.slice(0, i).trim(), line.slice(i + 1).trim()); } catch (e) {}
          }
        });
        const buf = xhr.response || new ArrayBuffer(0);
        const allowBody = status >= 200 && status !== 204 && status !== 205 && status !== 304;
        try {
          const response = new Response(allowBody ? buf : null, { status, statusText: xhr.statusText || '', headers: h });
          try { Object.defineProperty(response, 'url', { value: target.href }); } catch (e) {}
          resolve(response);
        } catch (e) {
          reject(new TypeError('Failed to fetch'));
        }
      };
      xhr.onerror = () => reject(new TypeError('Failed to fetch'));
      xhr.onabort = () => reject(new DOMException('The operation was aborted.', 'AbortError'));
      xhr.ontimeout = () => reject(new TypeError('Failed to fetch'));
      try { xhr.send(body === undefined ? null : body); } catch (e) { reject(e); }
    }));
  };
})();
"#;

const DOM_STORAGE_DISABLE_SOURCE: &str = "(()=>{for(const k of ['localStorage','sessionStorage']){try{Object.defineProperty(window,k,{get:()=>null,enumerable:true,configurable:false});}catch(e){}}})();";

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            cache_mode: -1,
            loads_images: true,
            block_network_image: false,
            block_network_loads: false,
            dom_storage_enabled: true,
            dom_storage_script: None,
            support_zoom: true,
            built_in_zoom_controls: false,
            display_zoom_controls: true,
            text_zoom: 100,
            font_families: HashMap::new(),
            font_families_applied: false,
            font_sizes: HashMap::new(),
            text_zoom_script: None,
            mixed_content_mode: 1,
            support_multiple_windows: false,
            popup_block_script: None,
            allow_file_access: None,
            allow_file_access_from_file_urls: None,
            accept_third_party_cookies: None,
            network_enabled: false,
        }
    }
}

fn resolve_zoom_settings(
    current_built_in: bool,
    current_display: bool,
    built_in: Option<bool>,
    display: Option<bool>,
) -> (Option<bool>, Option<bool>, bool) {
    let final_built_in = built_in.unwrap_or(current_built_in);
    let final_display = display.unwrap_or(current_display);
    if final_built_in && final_display {
        return (None, None, false);
    }
    (built_in, display, true)
}

impl EngineSettings {
    fn blocked_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        if !self.loads_images || self.block_network_image {
            urls.extend(
                [
                    "*.png", "*.jpg", "*.jpeg", "*.gif", "*.webp", "*.svg", "*.avif",
                ]
                .iter()
                .map(|s| (*s).to_string()),
            );
        }
        if self.block_network_loads {
            urls.push("http://*".to_string());
            urls.push("https://*".to_string());
        }
        urls
    }
}

/// The newest frame the engine handed over, kept so a `render` for an
/// unchanged page answers with the surface's own pixels instead of asking the
/// compositor for a frame it will not produce.
///
/// Why not a device-resolution capture: this pinned `chrome-headless-shell`
/// cannot produce one under `--enable-begin-frame-control`.
/// `HeadlessExperimental.beginFrame`'s own `screenshot` captures at the **CSS**
/// size and ignores `deviceScaleFactor` (measured: a 900x560 device-pixel View
/// came back 343x213 = /density); `Page.captureScreenshot` never answers (every
/// variant times out); and `Page.startScreencast` also carries CSS pixels. The
/// guest therefore scales the frame into the View (letterbox, `FILTER_BITMAP`),
/// and the wire reports the frame's real pixel size (WIRE.md §4.2).
#[derive(Default)]
pub struct Frames {
    last: Mutex<Option<(Vec<u8>, u32, u32)>>,
}

impl Frames {
    fn store(&self, png: Vec<u8>, width: u32, height: u32) {
        *self.last.lock().expect("frames") = Some((png, width, height));
    }

    fn latest(&self) -> Option<(Vec<u8>, u32, u32)> {
        self.last.lock().expect("frames").clone()
    }
}

/// How long one input event is given for its ack before the broker produces the
/// frame the engine acknowledges input on ([`View::wait_input_ack`]).
const ACK_WAIT: Duration = Duration::from_millis(150);

/// How many follow-up frames an input event may cost. Measured: one is the
/// number the engine needs (the ack rides the frame **after** the event's own);
/// two leaves room for the `Another frame is pending` a preempted attempt leaves
/// behind, and still bounds an unacknowledged event at a few hundred ms instead
/// of the 2 s it used to cost.
const ACK_FRAMES: usize = 2;

/// An ack that took longer than this is worth a line in the broker's log even
/// when it arrived (the normal case is 1-2 ms).
const ACK_SLOW: Duration = Duration::from_millis(250);

/// What the engine confirmed for the input events a call dispatched.
///
/// `events` is what was sent and `acked` how many the engine acknowledged; the
/// guest's reply carries both (`delivered` = the events were dispatched and a
/// compositor frame produced for them, `acked` = the engine confirmed them).
///
/// `frame_ms` and `ack_ms` split the time the guest spent inside its touch
/// dispatch: the compositor frames the gesture needed, and the wait for the
/// engine's acknowledgement. They are what a slow `input.touch` is diagnosed
/// from (`slow input` in the broker's log), instead of guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAcks {
    pub events: u32,
    pub acked: u32,
    pub frame_ms: u64,
    pub ack_ms: u64,
}

impl InputAcks {
    #[must_use]
    pub fn all_acked(self) -> bool {
        self.acked == self.events
    }

    /// The whole time the call spent inside the engine, in milliseconds.
    #[must_use]
    pub fn total_ms(self) -> u64 {
        self.frame_ms + self.ack_ms
    }
}

/// How one `beginFrame` reply wait ended ([`View::await_reply`]).
enum Reply {
    /// A queued input frame needs the engine: the attempt is abandoned (the reply
    /// is kept as [`View::pending_frame`] and drained by the next attempt).
    Preempted,
    /// The attempt's budget is gone, the engine has not answered yet.
    Late,
    /// The request failed (the engine said no, or the pipe is gone).
    Failed(String),
}

/// Navigation bookkeeping shared with the pump thread. `load_url` waits on it,
/// the pump advances it; there is exactly one event consumer per view.
#[derive(Default)]
pub struct NavState {
    inner: Mutex<NavInner>,
    cv: Condvar,
}

#[derive(Default)]
struct NavInner {
    started: u64,
    finished: u64,
    last_url: String,
    last_title: String,
    can_go_back: bool,
    can_go_forward: bool,
    load_error: Option<(String, String)>,
    next_waiter: u64,
    dispatching: Option<u64>,
    waiters: HashMap<u64, Waiter>,
    loaders: HashMap<String, LoaderState>,
    loader_order: VecDeque<String>,
    current_main_loader: Option<String>,
}

#[derive(Default)]
struct Waiter {
    requested_url: String,
    requested_cross_document: bool,
    loader_id: Option<String>,
    provisional_loader: Option<String>,
    provisional_closed: bool,
    superseded: bool,
    dispatch_begun: bool,
    has_result: bool,
    same_document_start: bool,
    cross_document_start: bool,
    result: Option<(String, String)>,
}

#[derive(Default)]
struct LoaderState {
    started: bool,
    started_by_event: bool,
    url: String,
    committed_url: Option<String>,
    title: String,
    finished: Option<(String, String)>,
    failure: Option<(String, String)>,
    waiter: Option<u64>,
    retired: bool,
}

enum WaitResult {
    Loaded { url: String, title: String },
    Superseded,
    Failed { code: String, message: String },
}

const MAX_LOADER_HISTORY: usize = 8;

fn same_document_url(a: &str, b: &str) -> bool {
    fn base(url: &str) -> &str {
        url.split('#').next().unwrap_or(url)
    }
    base(a) == base(b)
}

fn current_document_url(g: &NavInner) -> String {
    g.current_main_loader
        .as_deref()
        .and_then(|id| g.loaders.get(id))
        .and_then(|state| {
            state
                .committed_url
                .as_deref()
                .or_else(|| (!state.url.is_empty()).then_some(state.url.as_str()))
        })
        .map(str::to_string)
        .unwrap_or_else(|| g.last_url.clone())
}

fn current_document_title(g: &NavInner) -> String {
    g.current_main_loader
        .as_deref()
        .and_then(|id| g.loaders.get(id))
        .map(|state| state.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| g.last_title.clone())
}

fn loader_has_live_waiter(g: &NavInner, loader_id: &str) -> bool {
    g.waiters.values().any(|waiter| {
        waiter.loader_id.as_deref() == Some(loader_id)
            || waiter.provisional_loader.as_deref() == Some(loader_id)
    })
}

fn loader_is_pinned(g: &NavInner, loader_id: &str) -> bool {
    g.current_main_loader.as_deref() == Some(loader_id)
        || loader_has_live_waiter(g, loader_id)
}

fn touch_loader(g: &mut NavInner, loader_id: &str) {
    if let Some(pos) = g.loader_order.iter().position(|id| id == loader_id) {
        g.loader_order.remove(pos);
    }
    g.loader_order.push_back(loader_id.to_string());
}

fn prune_loaders(g: &mut NavInner) {
    let mut unpinned = Vec::new();
    for id in &g.loader_order {
        if g.loaders.contains_key(id) && !loader_is_pinned(g, id) {
            unpinned.push(id.clone());
        }
    }
    let excess = unpinned.len().saturating_sub(MAX_LOADER_HISTORY);
    for id in unpinned.iter().take(excess) {
        g.loaders.remove(id);
    }
    let live_ids: Vec<String> = g
        .waiters
        .values()
        .flat_map(|waiter| {
            waiter
                .loader_id
                .iter()
                .chain(waiter.provisional_loader.iter())
                .cloned()
        })
        .collect();
    let current = g.current_main_loader.clone();
    for (id, state) in g.loaders.iter_mut() {
        let live = live_ids.iter().any(|live| live == id);
        if !live && (state.finished.is_some() || state.failure.is_some() || state.retired) {
            state.url = String::new();
            state.committed_url = None;
            if current.as_deref() != Some(id.as_str()) {
                state.title = String::new();
            }
            if state.finished.is_some() {
                state.finished = Some((String::new(), String::new()));
            }
            if state.failure.is_some() {
                state.failure = Some((String::new(), String::new()));
            }
        }
    }
    g.loader_order.retain(|id| g.loaders.contains_key(id));
}

fn retire_waiter(g: &mut NavInner, waiter: u64) {
    if let Some(w) = g.waiters.remove(&waiter) {
        if let Some(loader_id) = w.loader_id {
            if let Some(loader) = g.loaders.get_mut(&loader_id) {
                if loader.waiter == Some(waiter) {
                    loader.waiter = None;
                }
            }
        }
    }
    if g.dispatching == Some(waiter) {
        g.dispatching = None;
    }
    prune_loaders(g);
}

impl NavState {
    fn register_waiter(&self, requested_url: &str) -> u64 {
        let mut g = self.inner.lock().expect("nav");
        let id = g.next_waiter;
        g.next_waiter += 1;
        let current_url = current_document_url(&g);
        let waiter = Waiter {
            requested_url: requested_url.to_string(),
            requested_cross_document: !current_url.is_empty()
                && !same_document_url(requested_url, &current_url),
            ..Waiter::default()
        };
        let superseded_loaders: Vec<String> = g
            .waiters
            .values()
            .filter_map(|waiter| waiter.loader_id.clone())
            .collect();
        for waiter in g.waiters.values_mut() {
            waiter.superseded = true;
        }
        for loader_id in superseded_loaders {
            if let Some(loader) = g.loaders.get_mut(&loader_id) {
                loader.retired = true;
            }
        }
        if let Some(current) = g.current_main_loader.clone() {
            if let Some(loader) = g.loaders.get_mut(&current) {
                loader.retired = true;
            }
        }
        g.waiters.insert(id, waiter);
        g.dispatching = Some(id);
        prune_loaders(&mut g);
        self.cv.notify_all();
        id
    }

    fn release_waiter(&self, waiter: u64) {
        let mut g = self.inner.lock().expect("nav");
        let loader_ids: Vec<String> = g
            .waiters
            .get(&waiter)
            .map(|w| {
                w.loader_id
                    .iter()
                    .chain(w.provisional_loader.iter())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for loader_id in loader_ids {
            if let Some(loader) = g.loaders.get_mut(&loader_id) {
                loader.retired = true;
            }
        }
        retire_waiter(&mut g, waiter);
        self.cv.notify_all();
    }

    fn bind_waiter(&self, waiter: u64, loader_id: &str) {
        let mut g = self.inner.lock().expect("nav");
        let (superseded, previous) = match g.waiters.get_mut(&waiter) {
            Some(w) => {
                let previous = w.loader_id.replace(loader_id.to_string());
                (w.superseded, previous)
            }
            None => return,
        };
        if let Some(previous) = previous {
            if previous != loader_id {
                if let Some(loader) = g.loaders.get_mut(&previous) {
                    loader.retired = true;
                    if loader.waiter == Some(waiter) {
                        loader.waiter = None;
                    }
                }
            }
        }
        {
            let state = g.loaders.entry(loader_id.to_string()).or_default();
            if !superseded && state.retired {
                state.retired = false;
                state.finished = None;
                state.failure = None;
            }
            state.waiter = Some(waiter);
            if superseded {
                state.retired = true;
            }
        }
        if let Some(w) = g.waiters.get_mut(&waiter) {
            w.provisional_loader = None;
            w.provisional_closed = true;
        }
        touch_loader(&mut g, loader_id);
        prune_loaders(&mut g);
        self.cv.notify_all();
    }

    fn reply_received(&self, waiter: u64, loader_id: Option<&str>) {
        let bind_to = {
            let mut g = self.inner.lock().expect("nav");
            let Some(w) = g.waiters.get_mut(&waiter) else {
                return;
            };
            let explicit = loader_id
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            let bind_to = if let Some(explicit) = explicit {
                Some(explicit)
            } else if w.loader_id.is_none() {
                w.provisional_loader.take()
            } else {
                None
            };
            w.provisional_closed = true;
            w.provisional_loader = None;
            bind_to
        };
        if let Some(loader_id) = bind_to {
            self.bind_waiter(waiter, &loader_id);
        } else {
            self.cv.notify_all();
        }
    }

    fn dispatch_begun(&self, waiter: u64) -> bool {
        let g = self.inner.lock().expect("nav");
        g.waiters.get(&waiter).is_some_and(|w| w.dispatch_begun)
    }

    fn is_superseded(&self, waiter: u64) -> bool {
        let g = self.inner.lock().expect("nav");
        g.waiters
            .get(&waiter)
            .is_none_or(|w| w.superseded)
    }

    fn started_navigating(&self, loader_id: &str, url: &str, is_main: bool) {
        self.started_navigating_with_type(loader_id, url, is_main, None);
    }

    fn started_navigating_with_type(
        &self,
        loader_id: &str,
        url: &str,
        is_main: bool,
        navigation_type: Option<&str>,
    ) {
        if !is_main {
            return;
        }
        let same_document = navigation_type == Some("sameDocument");
        if same_document {
            let mut g = self.inner.lock().expect("nav");
            if let Some(id) = g.dispatching {
                if let Some(w) = g.waiters.get_mut(&id) {
                    if !w.superseded {
                        w.same_document_start = true;
                        w.dispatch_begun = true;
                    }
                }
            }
            self.cv.notify_all();
            return;
        }
        if loader_id.is_empty() {
            return;
        }
        let mut g = self.inner.lock().expect("nav");
        if g.loaders
            .get(loader_id)
            .is_some_and(|state| state.retired)
        {
            return;
        }
        {
            let state = g.loaders.entry(loader_id.to_string()).or_default();
            state.started = true;
            state.started_by_event = true;
            if !url.is_empty() {
                state.url = url.to_string();
            }
        }
        touch_loader(&mut g, loader_id);
        let usable = g
            .loaders
            .get(loader_id)
            .is_some_and(|state| !state.retired);
        if let Some(id) = g.dispatching {
            let (matches, closed, superseded) = match g.waiters.get(&id) {
                Some(w) => {
                    if !w.superseded && !w.same_document_start {
                        if let Some(w) = g.waiters.get_mut(&id) {
                            w.cross_document_start = true;
                        }
                    }
                    let w = g.waiters.get(&id).expect("waiter");
                    (
                        w.loader_id
                            .as_deref()
                            .map_or(true, |bound| bound == loader_id),
                        w.provisional_closed,
                        w.superseded,
                    )
                }
                None => (false, true, true),
            };
            if usable && !closed && !superseded && matches {
                if let Some(state) = g.loaders.get_mut(loader_id) {
                    state.waiter = Some(id);
                }
                if let Some(w) = g.waiters.get_mut(&id) {
                    if w.loader_id.is_none() {
                        w.loader_id = Some(loader_id.to_string());
                    }
                    w.provisional_loader = Some(loader_id.to_string());
                    w.dispatch_begun = true;
                }
                let superseded = g.waiters.get(&id).is_some_and(|w| w.superseded);
                if superseded {
                    if let Some(state) = g.loaders.get_mut(loader_id) {
                        state.retired = true;
                    }
                }
            }
        }
        prune_loaders(&mut g);
        self.cv.notify_all();
    }

    fn bump_started(&self, url: &str) {
        let mut g = self.inner.lock().expect("nav");
        g.started += 1;
        g.last_url = url.to_string();
        self.cv.notify_all();
    }

    fn commit_main(&self, loader_id: &str, url: &str) -> bool {
        if loader_id.is_empty() {
            return false;
        }
        let mut g = self.inner.lock().expect("nav");
        let competing = g.waiters.values().any(|w| {
            !w.superseded
                && w.loader_id
                    .as_deref()
                    .is_some_and(|bound| bound != loader_id)
        });
        let stale = g.loaders.get(loader_id).is_some_and(|state| {
            state.retired
                && g.current_main_loader.as_deref() != Some(loader_id)
                && !g
                    .waiters
                    .values()
                    .any(|w| !w.superseded && w.loader_id.as_deref() == Some(loader_id))
                && competing
        });
        if stale {
            return false;
        }
        if g.current_main_loader.as_deref() != Some(loader_id) {
            let old_current = g.current_main_loader.clone();
            if let Some(old) = old_current {
                if let Some(loader) = g.loaders.get_mut(&old) {
                    loader.retired = true;
                }
            }
            let bindings: Vec<(u64, Option<String>)> = g
                .waiters
                .iter()
                .map(|(id, waiter)| (*id, waiter.loader_id.clone()))
                .collect();
            for (waiter_id, bound) in bindings {
                if let Some(bound) = bound {
                    if bound != loader_id {
                        if let Some(waiter) = g.waiters.get_mut(&waiter_id) {
                            waiter.superseded = true;
                        }
                        if let Some(loader) = g.loaders.get_mut(&bound) {
                            loader.retired = true;
                            if loader.waiter == Some(waiter_id) {
                                loader.waiter = None;
                            }
                        }
                    }
                }
            }
            g.current_main_loader = Some(loader_id.to_string());
        }
        let loader_started_by_event = g
            .loaders
            .get(loader_id)
            .is_some_and(|state| state.started_by_event);
        let has_live_waiter = g.waiters.values().any(|w| !w.superseded);
        let revive = if !has_live_waiter {
            true
        } else {
            g.dispatching.is_some_and(|id| {
                g.waiters.get(&id).is_some_and(|w| {
                    !w.superseded
                        && (!w.provisional_closed
                            || (!loader_started_by_event && w.loader_id.is_none()))
                        && w.loader_id
                            .as_deref()
                            .map_or(true, |bound| bound == loader_id)
                })
            })
        };
        let claim_waiter = if !loader_started_by_event {
            g.dispatching.filter(|id| {
                g.waiters.get(id).is_some_and(|w| {
                    !w.superseded
                        && w.provisional_closed
                        && w.loader_id.is_none()
                        && w.requested_url == url
                })
            })
        } else {
            None
        };
        let emit = {
            let state = g.loaders.entry(loader_id.to_string()).or_default();
            if revive && state.retired {
                state.retired = false;
                state.finished = None;
                state.failure = None;
            }
            state.started = true;
            state.committed_url = Some(url.to_string());
            if !url.is_empty() {
                state.url = url.to_string();
            }
            !state.retired
        };
        if let Some(id) = claim_waiter {
            if let Some(w) = g.waiters.get_mut(&id) {
                w.loader_id = Some(loader_id.to_string());
            }
            if let Some(state) = g.loaders.get_mut(loader_id) {
                state.waiter = Some(id);
            }
        }
        if let Some(id) = g.dispatching {
            if let Some(w) = g.waiters.get_mut(&id) {
                if !w.provisional_closed && !w.superseded && w.loader_id.is_none() {
                    w.provisional_loader = Some(loader_id.to_string());
                }
            }
        }
        g.last_url = url.to_string();
        touch_loader(&mut g, loader_id);
        prune_loaders(&mut g);
        self.cv.notify_all();
        emit
    }

    fn navigated_within_document(&self, url: &str) -> Option<(String, String)> {
        let mut g = self.inner.lock().expect("nav");
        let target_waiter = g
            .dispatching
            .filter(|id| g.waiters.contains_key(id));
        let mut completed = None;
        if let Some(id) = target_waiter {
            if let Some(w) = g.waiters.get(&id) {
                if !w.superseded && !w.has_result && w.result.is_none() {
                    let own_same_document = w.same_document_start
                        || (!w.requested_cross_document
                            && !w.cross_document_start
                            && w.loader_id.is_none()
                            && w.provisional_loader.is_none());
                    if own_same_document {
                        let in_flight = !w.same_document_start
                            && w
                                .loader_id
                                .iter()
                                .chain(w.provisional_loader.iter())
                                .any(|loader_id| {
                                    g.loaders.get(loader_id).is_none_or(|state| {
                                        state.finished.is_none() && state.failure.is_none()
                                    })
                                });
                        let current_url = current_document_url(&g);
                        let matches = (!w.requested_url.is_empty()
                            && same_document_url(url, &w.requested_url))
                            || same_document_url(url, &current_url);
                        if !in_flight && matches {
                            let title = current_document_title(&g);
                            completed = Some((url.to_string(), title));
                        }
                    }
                }
            }
        }
        if let (Some(id), Some((url, title))) = (target_waiter, completed.clone()) {
            if let Some(w) = g.waiters.get_mut(&id) {
                w.result = Some((url, title));
                w.has_result = true;
            }
        }
        let title = completed
            .map(|(_, title)| title)
            .or_else(|| {
                target_waiter.and_then(|id| {
                    g.waiters
                        .get(&id)
                        .and_then(|w| w.result.as_ref().map(|(_, title)| title.clone()))
                })
            })
            .unwrap_or_default();
        let title = if title.is_empty() {
            current_document_title(&g)
        } else {
            title
        };
        g.finished += 1;
        g.last_url = url.to_string();
        if !title.is_empty() {
            g.last_title = title.clone();
        }
        self.cv.notify_all();
        Some((url.to_string(), title))
    }

    fn loader_needs_completion(&self, loader_id: &str) -> bool {
        let g = self.inner.lock().expect("nav");
        g.loaders
            .get(loader_id)
            .is_some_and(|state| !state.retired && state.finished.is_none() && state.failure.is_none())
    }

    fn is_current_main_loader(&self, loader_id: &str) -> bool {
        self.inner
            .lock()
            .expect("nav")
            .current_main_loader
            .as_deref()
            == Some(loader_id)
    }

    fn record_loader_title(&self, loader_id: &str, title: &str) {
        let mut g = self.inner.lock().expect("nav");
        if let Some(state) = g.loaders.get_mut(loader_id) {
            state.title = title.to_string();
        }
    }

    fn complete_loader(
        &self,
        loader_id: &str,
        back: bool,
        forward: bool,
    ) -> Option<(String, String)> {
        let mut g = self.inner.lock().expect("nav");
        let (url, title) = {
            let fallback = g.last_url.clone();
            let state = g.loaders.get(loader_id)?;
            if state.retired || state.finished.is_some() || state.failure.is_some() {
                return None;
            }
            let url = if !state.url.is_empty() {
                state.url.clone()
            } else if let Some(url) = &state.committed_url {
                url.clone()
            } else {
                fallback
            };
            (url, state.title.clone())
        };
        let waiter_id = {
            let state = g.loaders.get_mut(loader_id).expect("loader");
            state.finished = Some((url.clone(), title.clone()));
            state.waiter
        };
        if let Some(waiter_id) = waiter_id {
            if let Some(w) = g.waiters.get_mut(&waiter_id) {
                w.has_result = true;
            }
        }
        g.finished += 1;
        g.last_url = url.clone();
        g.last_title = title.clone();
        g.can_go_back = back;
        g.can_go_forward = forward;
        prune_loaders(&mut g);
        self.cv.notify_all();
        Some((url, title))
    }

    fn fail_loader(&self, loader_id: &str, code: &str, message: &str) -> Option<String> {
        if loader_id.is_empty() {
            return None;
        }
        let mut g = self.inner.lock().expect("nav");
        let (url, waiter_id) = {
            let fallback = g.last_url.clone();
            let state = g.loaders.entry(loader_id.to_string()).or_default();
            if state.retired || state.finished.is_some() || state.failure.is_some() {
                return None;
            }
            state.failure = Some((code.to_string(), message.to_string()));
            let url = if !state.url.is_empty() {
                state.url.clone()
            } else if let Some(url) = &state.committed_url {
                url.clone()
            } else {
                fallback
            };
            (url, state.waiter)
        };
        if let Some(waiter_id) = waiter_id {
            if let Some(w) = g.waiters.get_mut(&waiter_id) {
                w.has_result = true;
            }
        }
        g.load_error = Some((code.to_string(), message.to_string()));
        touch_loader(&mut g, loader_id);
        prune_loaders(&mut g);
        self.cv.notify_all();
        Some(url)
    }

    fn current_main_loader(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("nav")
            .current_main_loader
            .clone()
    }

    fn wait_load(&self, waiter: u64, timeout: Duration) -> Result<WaitResult> {
        let deadline = Instant::now() + timeout;
        let mut g = self.inner.lock().expect("nav");
        loop {
            let mut terminal = None;
            if let Some(w) = g.waiters.get(&waiter) {
                if w.superseded {
                    terminal = Some(WaitResult::Superseded);
                } else if let Some((url, title)) = &w.result {
                    terminal = Some(WaitResult::Loaded {
                        url: url.clone(),
                        title: title.clone(),
                    });
                } else if let Some(loader_id) = &w.loader_id {
                    if let Some(loader) = g.loaders.get(loader_id) {
                        if let Some((failure_code, message)) = &loader.failure {
                            terminal = Some(WaitResult::Failed {
                                code: failure_code.clone(),
                                message: message.clone(),
                            });
                        } else if let Some((url, title)) = &loader.finished {
                            terminal = Some(WaitResult::Loaded {
                                url: url.clone(),
                                title: title.clone(),
                            });
                        }
                    }
                }
            } else {
                terminal = Some(WaitResult::Superseded);
            }
            if let Some(result) = terminal {
                retire_waiter(&mut g, waiter);
                self.cv.notify_all();
                return Ok(result);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if g.waiters.get(&waiter).is_some_and(|w| w.superseded) {
                    retire_waiter(&mut g, waiter);
                    self.cv.notify_all();
                    return Ok(WaitResult::Superseded);
                }
                return Err(Error::proto(
                    code::TIMEOUT,
                    format!("navigation {waiter} never finished"),
                ));
            }
            let (next, _) = self.cv.wait_timeout(g, left).expect("nav wait");
            g = next;
        }
    }

    pub fn snapshot(&self) -> Value {
        let g = self.inner.lock().expect("nav");
        json!({
            "url": g.last_url,
            "title": g.last_title,
            "canGoBack": g.can_go_back,
            "canGoForward": g.can_go_forward,
            "started": g.started,
            "finished": g.finished,
            "error": g.load_error.as_ref().map(|(c, m)| json!({"code": c, "message": m})),
        })
    }
}
struct NavOrder {
    next_ticket: u64,
    next_run: u64,
}

struct NavigationWait {
    waiter: u64,
    reply: PendingReply,
    early: Option<std::result::Result<Value, CdpError>>,
    t0: Instant,
    deadline: Instant,
}

const POPUP_MATCH_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_POPUP_QUEUE: usize = 16;
const MAX_POPUP_RETAINED: usize = 64;

struct PendingPopup {
    target_id: String,
    opener: String,
    info_url: String,
    deadline: Instant,
    order: u64,
    ambiguous: bool,
    created_uncertain: bool,
}

struct PendingOpen {
    url: String,
    opener: String,
    gesture: bool,
    deadline: Instant,
    order: u64,
    after_expired: bool,
    ambiguous: bool,
    uncertain: bool,
}

struct ExpiredPopup {
    url: String,
    opener: String,
    deadline: Instant,
}

struct PopupCorrelator {
    opens: VecDeque<PendingOpen>,
    pending: VecDeque<PendingPopup>,
    held: VecDeque<PendingPopup>,
    resolved: VecDeque<(String, String, String)>,
    expired: VecDeque<ExpiredPopup>,
    cancelled: VecDeque<String>,
    ready: VecDeque<ViewEvent>,
    evicted: VecDeque<String>,
    next_order: u64,
    blank_uncertain_until: Option<Instant>,
}

fn concrete_popup_url(url: &str) -> bool {
    !url.is_empty() && url != "about:blank"
}

impl PopupCorrelator {
    fn new() -> Self {
        Self {
            opens: VecDeque::new(),
            pending: VecDeque::new(),
            held: VecDeque::new(),
            resolved: VecDeque::new(),
            expired: VecDeque::new(),
            cancelled: VecDeque::new(),
            ready: VecDeque::new(),
            evicted: VecDeque::new(),
            next_order: 0,
            blank_uncertain_until: None,
        }
    }

    fn record_blank_uncertainty(&mut self, now: Instant) {
        let deadline = now + POPUP_MATCH_TIMEOUT;
        self.blank_uncertain_until = Some(match self.blank_uncertain_until {
            Some(existing) if existing > deadline => existing,
            _ => deadline,
        });
    }

    fn blank_uncertain(&self, now: Instant) -> bool {
        self.blank_uncertain_until
            .is_some_and(|deadline| now < deadline)
    }

    fn record_expired(&mut self, url: &str, opener: &str, now: Instant) {
        if !concrete_popup_url(url) {
            return;
        }
        let deadline = now + POPUP_MATCH_TIMEOUT;
        self.expired.push_back(ExpiredPopup {
            url: url.to_string(),
            opener: opener.to_string(),
            deadline,
        });
        while self.expired.len() > MAX_POPUP_RETAINED {
            self.expired.pop_front();
        }
    }

    fn finalize_unmatched(&mut self, popup: PendingPopup, now: Instant) {
        self.record_expired(&popup.info_url, &popup.opener, now);
        self.ready.push_back(Self::new_window_event(
            popup.target_id,
            popup.info_url,
            String::new(),
            false,
        ));
    }

    fn expire(&mut self, now: Instant) {
        while self.opens.front().is_some_and(|open| open.deadline <= now) {
            self.opens.pop_front();
        }
        while self
            .pending
            .front()
            .is_some_and(|popup| popup.deadline <= now)
        {
            let popup = self.pending.pop_front().expect("pending");
            if !concrete_popup_url(&popup.info_url) {
                self.record_blank_uncertainty(now);
            }
            self.finalize_unmatched(popup, now);
        }
        while self
            .held
            .front()
            .is_some_and(|popup| popup.deadline <= now)
        {
            let popup = self.held.pop_front().expect("held");
            if !concrete_popup_url(&popup.info_url) {
                self.record_blank_uncertainty(now);
            }
            self.finalize_unmatched(popup, now);
        }
        while self
            .expired
            .front()
            .is_some_and(|expired| expired.deadline <= now)
        {
            self.expired.pop_front();
        }
        if self
            .blank_uncertain_until
            .is_some_and(|deadline| deadline <= now)
        {
            self.blank_uncertain_until = None;
        }
    }

    fn retire_uncertain_blanks(&mut self) {
        let mut kept = VecDeque::with_capacity(self.pending.len());
        while let Some(mut popup) = self.pending.pop_front() {
            if !concrete_popup_url(&popup.info_url) && popup.created_uncertain {
                popup.ambiguous = true;
                self.held.push_back(popup);
            } else {
                kept.push_back(popup);
            }
        }
        self.pending = kept;
    }

    fn pair(&mut self, _now: Instant) {
        loop {
            if self.opens.iter().any(|open| open.after_expired) {
                self.opens.retain(|open| !open.after_expired);
            }
            if self.pending.is_empty() || self.opens.is_empty() {
                return;
            }
            while self.opens.front().is_some_and(|open| {
                !self.pending.iter().any(|popup| popup.opener == open.opener)
            }) {
                self.opens.pop_front();
            }
            if self.opens.is_empty() {
                return;
            }
            let mut url_match = None;
            for (pi, popup) in self.pending.iter().enumerate() {
                if !concrete_popup_url(&popup.info_url) {
                    continue;
                }
                if let Some(oi) = self.opens.iter().position(|open| {
                    open.opener == popup.opener && open.url == popup.info_url
                }) {
                    url_match = Some((pi, oi, popup.info_url.clone(), popup.opener.clone()));
                    break;
                }
            }
            if let Some((pi, _oi, url, opener)) = url_match {
                let target_count = self
                    .pending
                    .iter()
                    .filter(|popup| popup.opener == opener && popup.info_url == url)
                    .count();
                let open_count = self
                    .opens
                    .iter()
                    .filter(|open| open.opener == opener && open.url == url)
                    .count();
                if target_count > 1 || open_count > 1 {
                    for popup in self.pending.iter_mut() {
                        if popup.opener == opener && popup.info_url == url {
                            popup.ambiguous = true;
                        }
                    }
                    for open in self.opens.iter_mut() {
                        if open.opener == opener && open.url == url {
                            open.ambiguous = true;
                        }
                    }
                }
                let popup = self.pending.remove(pi).expect("pending");
                let oi = self
                    .opens
                    .iter()
                    .position(|open| open.opener == popup.opener && open.url == popup.info_url)
                    .expect("open");
                let open = self.opens.remove(oi).expect("open");
                let gesture = open.gesture && !open.ambiguous && !popup.ambiguous;
                let opened_url = open.url.clone();
                self.emit_pair(popup, gesture, opened_url);
                continue;
            }
            let popup_head = &self.pending[0];
            let open_head = &self.opens[0];
            if popup_head.opener != open_head.opener {
                self.opens.pop_front();
                continue;
            }
            let popup_concrete = concrete_popup_url(&popup_head.info_url);
            if popup_concrete && popup_head.info_url != open_head.url {
                if popup_head.order < open_head.order {
                    return;
                }
                self.opens.pop_front();
                continue;
            }
            if open_head.after_expired {
                self.opens.pop_front();
                continue;
            }
            if !popup_concrete && open_head.uncertain {
                self.opens.pop_front();
                self.retire_uncertain_blanks();
                continue;
            }
            let opener = popup_head.opener.clone();
            let target_count = self
                .pending
                .iter()
                .filter(|popup| popup.opener == opener && !concrete_popup_url(&popup.info_url))
                .count();
            let open_count = self
                .opens
                .iter()
                .filter(|open| open.opener == opener)
                .count();
            let ambiguous = target_count > 1 || open_count > 1;
            if ambiguous {
                for popup in self.pending.iter_mut() {
                    if popup.opener == opener && !concrete_popup_url(&popup.info_url) {
                        popup.ambiguous = true;
                    }
                }
                for open in self.opens.iter_mut() {
                    if open.opener == opener {
                        open.ambiguous = true;
                    }
                }
            }
            let popup = self.pending.pop_front().expect("pending");
            let open = self.opens.pop_front().expect("open");
            let ambiguous = ambiguous || popup.ambiguous || open.ambiguous;
            let gesture = open.gesture && !ambiguous;
            let opened_url = if ambiguous {
                String::new()
            } else {
                open.url.clone()
            };
            self.emit_pair(popup, gesture, opened_url);
        }
    }

    fn emit_pair(&mut self, popup: PendingPopup, gesture: bool, opened_url: String) {
        self.resolved.push_back((
            popup.target_id.clone(),
            opened_url.clone(),
            popup.opener.clone(),
        ));
        while self.resolved.len() > MAX_POPUP_RETAINED {
            self.resolved.pop_front();
        }
        self.ready.push_back(Self::new_window_event(
            popup.target_id,
            popup.info_url,
            opened_url,
            gesture,
        ));
    }

    #[cfg(test)]
    fn on_window_open(&mut self, url: String, gesture: bool, now: Instant) {
        self.on_window_open_from("", url, gesture, now);
    }

    fn on_window_open_from(&mut self, opener: &str, url: String, gesture: bool, now: Instant) {
        self.expire(now);
        let uncertain = self.blank_uncertain(now);
        let mut after_expired = false;
        if concrete_popup_url(&url) {
            if let Some(pos) = self.expired.iter().position(|expired| {
                expired.url == url && (expired.opener.is_empty() || expired.opener == opener)
            }) {
                self.expired.remove(pos);
                after_expired = true;
            }
        }
        let order = self.next_order;
        self.next_order += 1;
        self.opens.push_back(PendingOpen {
            url,
            opener: opener.to_string(),
            gesture,
            deadline: now + POPUP_MATCH_TIMEOUT,
            order,
            after_expired,
            ambiguous: false,
            uncertain,
        });
        while self.opens.len() > MAX_POPUP_QUEUE {
            self.opens.pop_front();
        }
        self.pair(now);
    }

    #[cfg(test)]
    fn on_popup(&mut self, target_id: String, info_url: String, now: Instant) {
        self.on_popup_from("", target_id, info_url, now);
    }

    fn on_popup_from(&mut self, opener: &str, target_id: String, info_url: String, now: Instant) {
        if self.cancelled.iter().any(|cancelled| cancelled == &target_id) {
            return;
        }
        self.expire(now);
        let order = self.next_order;
        self.next_order += 1;
        let created_uncertain = !concrete_popup_url(&info_url) && self.blank_uncertain(now);
        self.pending.push_back(PendingPopup {
            target_id,
            opener: opener.to_string(),
            info_url,
            deadline: now + POPUP_MATCH_TIMEOUT,
            order,
            ambiguous: false,
            created_uncertain,
        });
        while self.pending.len() > MAX_POPUP_QUEUE {
            if let Some(evicted) = self.pending.pop_front() {
                self.evicted.push_back(evicted.target_id);
            }
        }
        self.pair(now);
    }

    fn cancel(&mut self, target_id: &str, now: Instant) {
        let pending = self
            .pending
            .iter()
            .find(|popup| popup.target_id == target_id)
            .or_else(|| self.held.iter().find(|popup| popup.target_id == target_id))
            .map(|popup| (popup.info_url.clone(), popup.opener.clone()));
        if let Some((url, opener)) = pending {
            if concrete_popup_url(&url) {
                self.record_expired(&url, &opener, now);
            } else {
                self.record_blank_uncertainty(now);
            }
        } else if let Some((url, opener)) = self.ready.iter().find_map(|event| match event {
            ViewEvent::NewWindow {
                target_id: id, url, ..
            } if id == target_id => Some((
                url.clone(),
                self.resolved
                    .iter()
                    .find(|(resolved_id, _, _)| resolved_id == target_id)
                    .map(|(_, _, opener)| opener.clone())
                    .unwrap_or_default(),
            )),
            _ => None,
        }) {
            self.record_expired(&url, &opener, now);
        }
        self.pending.retain(|popup| popup.target_id != target_id);
        self.held.retain(|popup| popup.target_id != target_id);
        self.ready.retain(|event| {
            !matches!(
                event,
                ViewEvent::NewWindow { target_id: id, .. } if id == target_id
            )
        });
        self.resolved.retain(|(id, _, _)| id != target_id);
        if !self.cancelled.iter().any(|cancelled| cancelled == target_id) {
            self.cancelled.push_front(target_id.to_string());
            while self.cancelled.len() > MAX_POPUP_RETAINED {
                self.cancelled.pop_back();
            }
        }
    }

    fn is_cancelled(&self, target_id: &str) -> bool {
        self.cancelled.iter().any(|cancelled| cancelled == target_id)
    }

    fn take_opened_url(&mut self, target_id: &str) -> Option<String> {
        let pos = self
            .resolved
            .iter()
            .position(|(id, _, _)| id == target_id)?;
        self.resolved.remove(pos).map(|(_, url, _)| url)
    }

    fn flush(&mut self, now: Instant) -> Vec<ViewEvent> {
        self.pair(now);
        self.expire(now);
        self.pair(now);
        let mut out: Vec<ViewEvent> = self.ready.drain(..).collect();
        for target_id in self.evicted.drain(..) {
            out.push(ViewEvent::PopupEvicted { target_id });
        }
        out
    }

    fn new_window_event(
        target_id: String,
        info_url: String,
        opened_url: String,
        gesture: bool,
    ) -> ViewEvent {
        let url = if !concrete_popup_url(&info_url) {
            opened_url
        } else {
            info_url
        };
        ViewEvent::NewWindow {
            target_id,
            url,
            is_dialog: false,
            is_user_gesture: gesture,
        }
    }
}

/// One derived event, produced by [`View::pump_once`] and sent to the guest by
/// the connection that owns the view.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    NavigationStarted {
        url: String,
        is_new: bool,
        is_redirect: bool,
    },
    NavigationRequested {
        url: String,
        is_redirect: bool,
    },
    NavigationCommitted {
        url: String,
    },
    NavigationFinished {
        url: String,
        title: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    NavigationFailed {
        url: String,
        code: String,
        message: String,
    },
    RenderInvalidated {
        reason: String,
    },
    RequestPaused {
        request_id: String,
        url: String,
        method: String,
        resource_type: String,
        frame_id: String,
        headers: Value,
        is_asset: bool,
    },
    BindingCalled {
        name: String,
        payload: String,
        execution_context_id: Option<i64>,
    },
    NewWindow {
        target_id: String,
        url: String,
        is_dialog: bool,
        is_user_gesture: bool,
    },
    PopupEvicted {
        target_id: String,
    },
    DownloadBegin {
        url: String,
        suggested_filename: String,
    },
}

/// A rendered frame (`render`).
#[derive(Debug, Clone)]
pub struct FrameData {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub density: f64,
    pub format: u8,
    /// Byte length of the encoded frame (`png`: the PNG's size).
    pub stride: u32,
    pub bytes: Vec<u8>,
    /// Device-pixel damage rectangle; the whole viewport when Chromium reports
    /// damage without a rect (`beginFrame` reports a boolean, not a region).
    pub damage: (u32, u32, u32, u32),
    pub has_damage: bool,
    pub engine_ms: f64,
}

/// Process-wide view ids (the fair gate's key, see [`View::uid`]).
static NEXT_UID: AtomicU64 = AtomicU64::new(1);

/// The JavaScript bridge shim: one binding, one pending table, one installer.
const JSI_SHIM: &str = r#"
(() => {
  if (window.__acos_jsi_installed) return 'already';
  window.__acos_jsi_installed = true;
  window.__acos_jsi_pending = new Map();
  window.__acos_jsi_seq = 0;
  window.__acos_jsi_resolve = (callId, resultJson, error) => {
    const p = window.__acos_jsi_pending.get(String(callId));
    if (!p) return false;
    window.__acos_jsi_pending.delete(String(callId));
    if (error) { p.reject(new Error(String(error))); }
    else { try { p.resolve(JSON.parse(resultJson)); } catch (e) { p.resolve(resultJson); } }
    return true;
  };
  window.__acos_jsi_install = (name, methods) => {
    const iface = {};
    for (const m of methods) {
      iface[m] = (...args) => new Promise((resolve, reject) => {
        const callId = String(++window.__acos_jsi_seq);
        window.__acos_jsi_pending.set(callId, { resolve, reject });
        window.__acos_jsi(JSON.stringify({ name, method: m, args, callId }));
      });
    }
    window[name] = iface;
    return methods.length;
  };
  return 'installed';
})()
"#;

const MAX_VIEWPORT_RETRIES: u32 = 8;

struct ViewportState {
    current: Mutex<Viewport>,
    apply: Mutex<()>,
    pending: AtomicBool,
    transient_failures: AtomicU32,
    next_retry: Mutex<Option<std::time::Instant>>,
}

impl ViewportState {
    fn new(viewport: Viewport) -> Self {
        Self {
            current: Mutex::new(viewport),
            apply: Mutex::new(()),
            pending: AtomicBool::new(true),
            transient_failures: AtomicU32::new(0),
            next_retry: Mutex::new(None),
        }
    }

    fn set(&self, viewport: Viewport) {
        *self.current.lock().expect("viewport") = viewport;
        self.pending.store(true, Ordering::SeqCst);
        self.transient_failures.store(0, Ordering::SeqCst);
        *self.next_retry.lock().expect("viewport retry") = None;
    }

    fn mark_pending(&self) {
        self.pending.store(true, Ordering::SeqCst);
        self.transient_failures.store(0, Ordering::SeqCst);
        *self.next_retry.lock().expect("viewport retry") = None;
    }

    fn get(&self) -> Viewport {
        *self.current.lock().expect("viewport")
    }

    fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }
}

fn apply_pending_viewport_state<F, T>(
    state: &ViewportState,
    apply: F,
    transient: T,
) -> Result<()>
where
    F: FnOnce(Viewport) -> Result<()>,
    T: Fn(&Error) -> bool,
{
    let _guard = state.apply.lock().expect("viewport apply");
    if let Some(until) = *state.next_retry.lock().expect("viewport retry") {
        if std::time::Instant::now() < until {
            return Ok(());
        }
        *state.next_retry.lock().expect("viewport retry") = None;
    }
    if !state.pending.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    let vp = state.get();
    match apply(vp) {
        Ok(()) => {
            state.transient_failures.store(0, Ordering::SeqCst);
            Ok(())
        }
        Err(e) if transient(&e) => {
            let n = state.transient_failures.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= MAX_VIEWPORT_RETRIES {
                state.transient_failures.store(0, Ordering::SeqCst);
                state.pending.store(true, Ordering::SeqCst);
                *state.next_retry.lock().expect("viewport retry") =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(100));
                Err(Error::proto(
                    code::FRAME_FAILED,
                    format!(
                        "viewport apply failed after {n} transient engine errors: {e}"
                    ),
                ))
            } else {
                state.pending.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
        Err(e) => Err(e),
    }
}

pub(crate) enum LoadOutcome {
    Loaded(Value),
    Aborted(String),
}

/// One target = one WebView instance.
pub struct View {
    /// The guest's id for this view (`render {view}`); unique per session only.
    pub id: i64,
    /// A process-wide id, unique across sessions: the fair frame gate's key.
    /// Two sessions may both call their first view `0`, and a gate keyed by the
    /// guest id would coalesce *their* frames into one pull.
    pub uid: u64,
    pub browser: Arc<Browser>,
    pub context_id: String,
    pub target_id: String,
    pub cdp_session: String,
    pub events: Arc<crate::cdp::EventQueue>,
    viewport_state: ViewportState,
    /// The `WebSettings` viewport switches (`useWideViewPort`,
    /// `loadWithOverviewMode`); both default to Android's `false`.
    pub viewport_options: Mutex<ViewportOptions>,
    engine_settings: Mutex<EngineSettings>,
    page_scale: Mutex<f64>,
    pinch_last: Mutex<Option<f64>>,
    pinch_limits: Mutex<PageScaleLimits>,
    intercept_all: AtomicBool,
    mixed_patterns: AtomicBool,
    pub nav: Arc<NavState>,
    nav_order: Mutex<NavOrder>,
    nav_cv: Condvar,
    pub seq: AtomicU64,
    pub bindings: Mutex<Vec<String>>,
    /// Registered JS interfaces, re-installed on every navigation: the page
    /// shim lives in the document, and a new document (a `view.loadUrl` after
    /// `addJavascriptInterface`) drops it. Android's interfaces survive
    /// navigation; this keeps that contract (measured: the page's button ran
    /// its JS but `window.acosBridge.report(...)` was gone after the load).
    pub interfaces: Mutex<HashMap<String, Vec<String>>>,
    jsi_script: Mutex<Option<String>>,
    pub main_frame: Mutex<Option<String>>,
    frame_ids: Mutex<std::collections::HashSet<String>>,
    frame_urls: Mutex<HashMap<String, String>>,
    user_agent: Mutex<Option<String>>,
    main_url: Mutex<String>,
    base_url: Mutex<Option<String>>,
    deferred_url: Mutex<Option<String>>,
    popups: Mutex<PopupCorrelator>,
    /// The newest painted frame (see [`Frames`]).
    pub frames: Frames,
    /// A `beginFrame` this view issued whose reply nobody waits on any more (the
    /// fair gate abandoned the attempt at its budget, or an input frame took the
    /// engine). DevTools has no cancel: the engine still finishes that frame, and
    /// a **second** `beginFrame` for the same page while this one is outstanding
    /// is what makes the pinned engine's compositor receive an overlapping
    /// `IssueExternalBeginFrame` — measured as a GPU-process crash
    /// (`exit_code=133`), a browser death, and therefore an engine restart that
    /// empties every session's view map (`results/handoff/WVTAIL/evidence/`). The
    /// next attempt therefore drains it first and keeps its pixels.
    pending_frame: Mutex<Option<PendingReply>>,
    screencast_started: AtomicBool,
    pub closed: AtomicBool,
    pub created: Instant,
}

impl View {
    /// Create the target in `context_id`, attach a flattened CDP session and
    /// enable the domains the broker uses.
    pub fn create(
        browser: Arc<Browser>,
        context_id: &str,
        id: i64,
        viewport: Viewport,
    ) -> Result<Arc<Self>> {
        let cdp = &browser.cdp;
        let target = cdp.call(
            "Target.createTarget",
            json!({"url": "about:blank", "browserContextId": context_id}),
            None,
            browser.call_timeout,
        )?;
        let target_id = target["targetId"]
            .as_str()
            .ok_or_else(|| Error::proto(code::INTERNAL, "Target.createTarget: no targetId"))?
            .to_string();
        let attached = cdp.call(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
            None,
            browser.call_timeout,
        )?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| Error::proto(code::INTERNAL, "attachToTarget: no sessionId"))?
            .to_string();
        Self::init_view(browser, context_id, id, viewport, target_id, session, None)
    }

    pub(crate) fn create_from_target(
        browser: Arc<Browser>,
        context_id: &str,
        id: i64,
        viewport: Viewport,
        target_id: &str,
        session: &str,
        initial_settings: Option<EngineSettings>,
    ) -> Result<Arc<Self>> {
        Self::init_view(
            browser,
            context_id,
            id,
            viewport,
            target_id.to_string(),
            session.to_string(),
            initial_settings,
        )
    }

    pub(crate) fn create_from_target_deferred(
        browser: Arc<Browser>,
        context_id: &str,
        id: i64,
        viewport: Viewport,
        target_id: &str,
        session: &str,
        initial_settings: Option<EngineSettings>,
        deferred_url: Option<String>,
    ) -> Self {
        let cdp = &browser.cdp;
        let events = cdp.queue(session);
        let view = Self {
            id,
            uid: NEXT_UID.fetch_add(1, Ordering::SeqCst),
            browser,
            context_id: context_id.to_string(),
            target_id: target_id.to_string(),
            cdp_session: session.to_string(),
            events,
            viewport_state: ViewportState::new(viewport),
            viewport_options: Mutex::new(ViewportOptions::default()),
            engine_settings: Mutex::new(EngineSettings::default()),
            page_scale: Mutex::new(1.0),
            pinch_last: Mutex::new(None),
            pinch_limits: Mutex::new(PageScaleLimits::default()),
            intercept_all: AtomicBool::new(false),
            mixed_patterns: AtomicBool::new(false),
            nav: Arc::new(NavState::default()),
            nav_order: Mutex::new(NavOrder {
                next_ticket: 0,
                next_run: 0,
            }),
            nav_cv: Condvar::new(),
            seq: AtomicU64::new(0),
            bindings: Mutex::new(Vec::new()),
            interfaces: Mutex::new(HashMap::new()),
            jsi_script: Mutex::new(None),
            main_frame: Mutex::new(None),
            frame_ids: Mutex::new(std::collections::HashSet::new()),
            frame_urls: Mutex::new(HashMap::new()),
            user_agent: Mutex::new(None),
            main_url: Mutex::new(String::new()),
            base_url: Mutex::new(None),
            deferred_url: Mutex::new(deferred_url),
            popups: Mutex::new(PopupCorrelator::new()),
            frames: Frames::default(),
            pending_frame: Mutex::new(None),
            screencast_started: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            created: Instant::now(),
        };
        if let Some(settings) = initial_settings {
            *view.engine_settings.lock().expect("engine settings") = settings;
        }
        view
    }

    pub fn finish_deferred_init(&self) -> Result<()> {
        self.set_viewport(self.viewport())?;
        self.apply_fetch_patterns()?;
        Ok(())
    }

    fn init_view(
        browser: Arc<Browser>,
        context_id: &str,
        id: i64,
        viewport: Viewport,
        target_id: String,
        session: String,
        initial_settings: Option<EngineSettings>,
    ) -> Result<Arc<Self>> {
        let cdp = &browser.cdp;
        let events = cdp.queue(&session);
        let view = Arc::new(Self {
            id,
            uid: NEXT_UID.fetch_add(1, Ordering::SeqCst),
            browser: Arc::clone(&browser),
            context_id: context_id.to_string(),
            target_id,
            cdp_session: session,
            events,
            viewport_state: ViewportState::new(viewport),
            viewport_options: Mutex::new(ViewportOptions::default()),
            engine_settings: Mutex::new(EngineSettings::default()),
            page_scale: Mutex::new(1.0),
            pinch_last: Mutex::new(None),
            pinch_limits: Mutex::new(PageScaleLimits::default()),
            intercept_all: AtomicBool::new(false),
            mixed_patterns: AtomicBool::new(false),
            nav: Arc::new(NavState::default()),
            nav_order: Mutex::new(NavOrder {
                next_ticket: 0,
                next_run: 0,
            }),
            nav_cv: Condvar::new(),
            seq: AtomicU64::new(0),
            bindings: Mutex::new(Vec::new()),
            interfaces: Mutex::new(HashMap::new()),
            jsi_script: Mutex::new(None),
            main_frame: Mutex::new(None),
            frame_ids: Mutex::new(std::collections::HashSet::new()),
            frame_urls: Mutex::new(HashMap::new()),
            user_agent: Mutex::new(None),
            main_url: Mutex::new(String::new()),
            base_url: Mutex::new(None),
            deferred_url: Mutex::new(None),
            popups: Mutex::new(PopupCorrelator::new()),
            frames: Frames::default(),
            pending_frame: Mutex::new(None),
            screencast_started: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            created: Instant::now(),
        });
        if let Some(settings) = initial_settings {
            *view.engine_settings.lock().expect("engine settings") = settings;
        }
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
            ("Runtime.enable", json!({})),
            ("DOM.enable", json!({})),
            ("Accessibility.enable", json!({})),
            ("Log.enable", json!({})),
        ] {
            view.call(method, params, browser.call_timeout)?;
        }
        view.apply_fetch_patterns()?;
        view.set_viewport(viewport)?;
        let res = view.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": POPUP_BLOCK_SOURCE}),
            browser.call_timeout,
        )?;
        view.engine_settings.lock().expect("engine settings").popup_block_script =
            res["identifier"].as_str().map(str::to_string);
        view.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": FILE_FETCH_SHIM_SOURCE}),
            browser.call_timeout,
        )?;
        Ok(view)
    }

    fn mixed_content_patterns_needed(&self) -> bool {
        if self
            .engine_settings
            .lock()
            .expect("engine settings")
            .mixed_content_mode
            == 0
        {
            return false;
        }
        if is_restricting_document(&self.main_url.lock().expect("main url")) {
            return true;
        }
        self.frame_urls
            .lock()
            .expect("frame urls")
            .values()
            .any(|url| is_restricting_document(url))
    }

    fn fetch_patterns_with(&self, force_mixed: bool) -> Vec<Value> {
        if self.intercept_all.load(Ordering::SeqCst) {
            return vec![json!({"urlPattern": "*", "requestStage": "Request"})];
        }
        let mut patterns = vec![
            json!({"urlPattern": "file://*", "requestStage": "Request"}),
            json!({"urlPattern": "content://*", "requestStage": "Request"}),
        ];
        let settings = self.engine_settings.lock().expect("engine settings");
        let block_loads = settings.block_network_loads;
        let mode = settings.mixed_content_mode;
        drop(settings);
        let block_mixed = (force_mixed && mode != 0) || self.mixed_content_patterns_needed();
        const TYPES: &[&str] = &[
            "Document", "Stylesheet", "Image", "Media", "Font", "Script", "XHR", "Fetch",
            "EventSource", "Ping", "CSPViolationReport", "Other",
        ];
        if block_loads {
            patterns.push(json!({"urlPattern": "http://*", "requestStage": "Request"}));
            patterns.push(json!({"urlPattern": "https://*", "requestStage": "Request"}));
        } else if block_mixed {
            for t in TYPES {
                patterns.push(json!({"urlPattern": "http://*", "resourceType": t, "requestStage": "Request"}));
            }
        }
        patterns
    }

    fn apply_fetch_patterns(&self) -> Result<()> {
        self.apply_fetch_patterns_with(false)
    }

    fn apply_fetch_patterns_with(&self, force_mixed: bool) -> Result<()> {
        let patterns = self.fetch_patterns_with(force_mixed);
        self.call(
            "Fetch.enable",
            json!({"patterns": patterns}),
            self.browser.call_timeout,
        )?;
        let mode = self.engine_settings.lock().expect("engine settings").mixed_content_mode;
        self.mixed_patterns.store(
            (force_mixed && mode != 0) || self.mixed_content_patterns_needed(),
            Ordering::SeqCst,
        );
        Ok(())
    }

    pub(crate) fn popup_initial_settings(&self) -> EngineSettings {
        let prev = self.engine_settings.lock().expect("engine settings");
        EngineSettings {
            allow_file_access: prev.allow_file_access,
            allow_file_access_from_file_urls: prev.allow_file_access_from_file_urls,
            mixed_content_mode: prev.mixed_content_mode,
            ..EngineSettings::default()
        }
    }

    pub(crate) fn arm_popup_paused(&self, session: &str) -> Result<EngineSettings> {
        let settings = self.popup_initial_settings();
        self.browser.cdp.call(
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            Some(session),
            self.browser.call_timeout,
        )?;
        Ok(settings)
    }

    pub(crate) fn install_deferred_view(&self) -> Result<()> {
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
            ("Runtime.enable", json!({})),
            ("DOM.enable", json!({})),
            ("Accessibility.enable", json!({})),
            ("Log.enable", json!({})),
        ] {
            self.call(method, params, self.browser.call_timeout)?;
        }
        let res = self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": POPUP_BLOCK_SOURCE}),
            self.browser.call_timeout,
        )?;
        self.engine_settings
            .lock()
            .expect("engine settings")
            .popup_block_script = res["identifier"].as_str().map(str::to_string);
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": FILE_FETCH_SHIM_SOURCE}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    pub(crate) fn take_deferred_url(&self) -> Option<String> {
        self.deferred_url.lock().expect("deferred url").take()
    }

    pub(crate) fn release_deferred_pause(&self) -> Result<()> {
        self.call(
            "Runtime.runIfWaitingForDebugger",
            json!({}),
            Duration::from_secs(5),
        )?;
        Ok(())
    }

    pub(crate) fn take_popup_opened_url(&self, target_id: &str) -> Option<String> {
        self.popups
            .lock()
            .expect("popups")
            .take_opened_url(target_id)
    }

    pub(crate) fn cancel_popup(&self, target_id: &str) {
        self.events.drain_matching(|ev| {
            ev.get("method").and_then(Value::as_str) == Some("__acos_popup__")
                && ev.pointer("/params/targetId").and_then(Value::as_str) == Some(target_id)
        });
        self.popups
            .lock()
            .expect("popups")
            .cancel(target_id, Instant::now());
    }

    pub(crate) fn is_popup_cancelled(&self, target_id: &str) -> bool {
        self.popups
            .lock()
            .expect("popups")
            .is_cancelled(target_id)
    }

    fn refresh_fetch_patterns(&self) {
        if self.intercept_all.load(Ordering::SeqCst)
            || self.blocks_network_loads()
        {
            return;
        }
        let wanted = self.mixed_content_patterns_needed();
        if wanted != self.mixed_patterns.load(Ordering::SeqCst) {
            let _ = self.apply_fetch_patterns();
        }
    }

    pub fn blocks_network_loads(&self) -> bool {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .block_network_loads
    }

    /// One CDP call in this view's session.
    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        Ok(self
            .browser
            .cdp
            .call(method, params, Some(&self.cdp_session), timeout)?)
    }

    fn send(&self, method: &str, params: Value) -> Result<crate::cdp::PendingReply> {
        Ok(self
            .browser
            .cdp
            .send(method, params, Some(&self.cdp_session))?)
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport_state.get()
    }

    /// The `WebSettings` viewport switches in force.
    pub fn viewport_options(&self) -> ViewportOptions {
        *self.viewport_options.lock().expect("viewport options")
    }

    /// Opt in to pausing every request (`shouldInterceptRequest` fidelity).
    pub fn set_intercept_all(&self, enabled: bool) -> Result<()> {
        self.intercept_all.store(enabled, Ordering::SeqCst);
        self.apply_fetch_patterns()
    }

    pub fn intercepts_all(&self) -> bool {
        self.intercept_all.load(Ordering::SeqCst)
    }

    pub fn set_viewport(&self, vp: Viewport) -> Result<()> {
        self.viewport_state.set(vp);
        self.apply_pending_viewport()
    }

    fn apply_pending_viewport(&self) -> Result<()> {
        apply_pending_viewport_state(
            &self.viewport_state,
            |vp| self.apply_viewport_cdp(vp),
            |e| Self::is_transient_engine_error(&e.to_string()),
        )
    }

    fn apply_viewport_cdp(&self, vp: Viewport) -> Result<()> {
        let css_width = (vp.width as f64 / vp.density).round().max(1.0) as u32;
        let css_height = (vp.height as f64 / vp.density).round().max(1.0) as u32;
        let text_zoom = self
            .engine_settings
            .lock()
            .expect("engine settings")
            .text_zoom;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": css_width,
                "height": css_height,
                "deviceScaleFactor": vp.density,
                "mobile": self.viewport_options().wide,
                "textLayoutMode": if text_zoom != 100 { "mobile" } else { "default" },
                "screenWidth": css_width,
                "screenHeight": css_height,
            }),
            self.browser.call_timeout,
        )?;
        self.call(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": true, "maxTouchPoints": 5}),
            self.browser.call_timeout,
        )?;
        if !self.screencast_started.load(Ordering::SeqCst) {
            let _ = self.call("Page.stopScreencast", json!({}), self.browser.call_timeout);
            self.call(
                "Page.startScreencast",
                json!({
                    "format": "png",
                    "maxWidth": vp.width,
                    "maxHeight": vp.height,
                    "everyNthFrame": 1,
                }),
                self.browser.call_timeout,
            )?;
            self.screencast_started.store(true, Ordering::SeqCst);
        }
        self.apply_overview_scale()?;
        Ok(())
    }

    fn retry_pending_viewport(&self) -> Result<bool> {
        if self.closed.load(Ordering::SeqCst) {
            self.viewport_state.pending.store(false, Ordering::SeqCst);
            return Ok(false);
        }
        if !self.viewport_state.is_pending() {
            return Ok(false);
        }
        self.apply_pending_viewport()?;
        Ok(self.viewport_state.is_pending())
    }

    /// Read the document's viewport `minimum-scale`, `maximum-scale` and
    /// `user-scalable` through `Runtime.evaluate` and parse them for pinch
    /// clamping.
    fn read_page_scale_limits(&self) -> PageScaleLimits {
        let script = "(function(){var m=document.querySelector('meta[name=\"viewport\"]');return m?(m.getAttribute('content')||''):'';})()";
        let content = self
            .call(
                "Runtime.evaluate",
                json!({"expression": script, "returnByValue": true}),
                self.browser.call_timeout,
            )
            .ok()
            .and_then(|res| res["result"]["value"].as_str().map(str::to_string))
            .unwrap_or_default();
        parse_viewport_scale_limits(&content)
    }

    /// `WebSettings.setLoadWithOverviewMode`: zoom the page out so its whole
    /// width fits the View, or back to 100 % when the switch is off.
    ///
    /// The engine's own numbers decide the scale (`Page.getLayoutMetrics`'
    /// `contentSize.width` in CSS px, which is the layout viewport width), never
    /// the requested View width: with `useWideViewPort` the two differ by design
    /// (411 vs 980 CSS px for a page without `<meta viewport>`).
    pub fn apply_overview_scale(&self) -> Result<f64> {
        let vp = self.viewport();
        let css_width = (vp.width as f64 / vp.density).round().max(1.0);
        let scale = if self.viewport_options().overview {
            let m = self.call(
                "Page.getLayoutMetrics",
                json!({}),
                self.browser.call_timeout,
            )?;
            let layout = m["contentSize"]["width"]
                .as_f64()
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(css_width);
            if layout > css_width {
                css_width / layout
            } else {
                1.0
            }
        } else {
            1.0
        };
        self.call(
            "Emulation.setPageScaleFactor",
            json!({"pageScaleFactor": scale}),
            self.browser.call_timeout,
        )?;
        *self.page_scale.lock().expect("page scale") = scale;
        Ok(scale)
    }

    // --- navigation --------------------------------------------------------

    pub(crate) fn reserve_navigation_ticket(&self) -> u64 {
        let mut g = self.nav_order.lock().expect("nav order");
        let ticket = g.next_ticket;
        g.next_ticket += 1;
        ticket
    }

    fn run_navigation_ticket<F, T>(&self, ticket: u64, f: F) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        let mut g = self.nav_order.lock().expect("nav order");
        while g.next_run != ticket {
            if self.closed.load(Ordering::SeqCst) {
                if ticket == g.next_run {
                    g.next_run = ticket + 1;
                    self.nav_cv.notify_all();
                }
                return Err(Error::proto(code::NO_VIEW, "the view is closed"));
            }
            let (next, _) = self
                .nav_cv
                .wait_timeout(g, Duration::from_millis(50))
                .expect("nav order wait");
            g = next;
        }
        if self.closed.load(Ordering::SeqCst) {
            g.next_run = ticket + 1;
            self.nav_cv.notify_all();
            return Err(Error::proto(code::NO_VIEW, "the view is closed"));
        }
        drop(g);
        let result = f();
        let mut g = self.nav_order.lock().expect("nav order");
        if ticket == g.next_run {
            g.next_run = ticket + 1;
        }
        self.nav_cv.notify_all();
        result
    }

    pub(crate) fn load_url_with_ticket(&self, url: &str, ticket: u64) -> Result<LoadOutcome> {
        let wait = self.run_navigation_ticket(ticket, || self.begin_navigation(url, None))?;
        self.finish_navigation(wait, url)
    }

    pub fn load_url(&self, url: &str) -> Result<Value> {
        let ticket = self.reserve_navigation_ticket();
        match self.load_url_with_ticket(url, ticket)? {
            LoadOutcome::Loaded(value) => Ok(value),
            LoadOutcome::Aborted(message) => {
                Err(Error::proto(code::NAVIGATION_FAILED, message))
            }
        }
    }

    fn begin_navigation(
        &self,
        url: &str,
        base_url: Option<&str>,
    ) -> Result<NavigationWait> {
        *self.base_url.lock().expect("base url") = base_url.filter(|b| !b.is_empty()).map(str::to_string);
        if is_restricting_document(base_url.unwrap_or(url)) {
            let mode = self.engine_settings.lock().expect("engine settings").mixed_content_mode;
            if mode != 0 && !self.intercept_all.load(Ordering::SeqCst) && !self.blocks_network_loads() && !self.mixed_patterns.load(Ordering::SeqCst) {
                self.apply_fetch_patterns_with(true)?;
            }
        }
        // A page scale left over from the previous document would be the *initial*
        // scale of the next one, and with `mobile: true` Chromium then lays the new
        // document out at `viewport / scale` instead of at the page's own layout
        // width (measured: the wide arm's 980 CSS px page came out at 343 with a
        // 0.35 overview scale still in force). Reset to 100 % before the
        // navigation; `apply_overview_scale` re-fits the new document afterwards.
        if self.viewport_options().overview {
            self.call(
                "Emulation.setPageScaleFactor",
                json!({"pageScaleFactor": 1.0}),
                self.browser.call_timeout,
            )?;
            *self.page_scale.lock().expect("page scale") = 1.0;
        }
        let waiter = self.nav.register_waiter(url);
        let t0 = Instant::now();
        let deadline = t0 + self.browser.nav_timeout;
        let reply = match self.send("Page.navigate", json!({"url": url})) {
            Ok(reply) => reply,
            Err(e) => {
                self.nav.release_waiter(waiter);
                return Err(e);
            }
        };
        let mut early = None;
        loop {
            if self.nav.dispatch_begun(waiter) {
                break;
            }
            if let Some(result) = reply.try_wait() {
                early = Some(result);
                break;
            }
            if self.closed.load(Ordering::SeqCst) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(NavigationWait {
            waiter,
            reply,
            early,
            t0,
            deadline,
        })
    }

    fn finish_navigation(&self, wait: NavigationWait, url: &str) -> Result<LoadOutcome> {
        let NavigationWait {
            waiter,
            reply,
            early,
            t0,
            deadline,
        } = wait;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let res = match early {
            Some(result) => result,
            None => reply.wait(remaining),
        };
        let res = match res {
            Ok(value) => value,
            Err(e) => {
                let superseded = self.nav.is_superseded(waiter);
                self.nav.release_waiter(waiter);
                if superseded {
                    return Ok(LoadOutcome::Aborted(format!("{url}: superseded")));
                }
                return Err(e.into());
            }
        };
        let loader_id = res
            .get("loaderId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        self.nav.reply_received(waiter, loader_id);
        if let Some(err) = res.get("errorText").and_then(Value::as_str) {
            let superseded = self.nav.is_superseded(waiter);
            self.nav.release_waiter(waiter);
            if superseded {
                return Ok(LoadOutcome::Aborted(format!("{url}: superseded")));
            }
            if err.contains("ERR_ABORTED") {
                return Ok(LoadOutcome::Aborted(format!("{url}: {err}")));
            }
            return Err(Error::proto(
                code::NAVIGATION_FAILED,
                format!("{url}: {err}"),
            ));
        }
        let outcome = match self.nav.wait_load(
            waiter,
            deadline.saturating_duration_since(Instant::now()),
        ) {
            Ok(outcome) => outcome,
            Err(e) => {
                let superseded = self.nav.is_superseded(waiter);
                self.nav.release_waiter(waiter);
                if superseded {
                    return Ok(LoadOutcome::Aborted(format!("{url}: superseded")));
                }
                return Err(e);
            }
        };
        match outcome {
            WaitResult::Loaded { url: final_url, title } => {
                let _ = self.retry_pending_viewport();
                if self.viewport_options().overview && !self.viewport_state.is_pending() {
                    self.apply_overview_scale()?;
                }
                Ok(LoadOutcome::Loaded(json!({
                    "url": final_url,
                    "title": title,
                    "loadMs": round1(t0.elapsed().as_secs_f64() * 1000.0),
                })))
            }
            WaitResult::Superseded => Ok(LoadOutcome::Aborted(format!("{url}: superseded"))),
            WaitResult::Failed { code: failure_code, message } => Err(Error::proto(
                code::NAVIGATION_FAILED,
                format!("{failure_code}: {message}"),
            )),
        }
    }

    pub fn load_data(
        &self,
        data: &str,
        mime: &str,
        encoding: &str,
        base_url: Option<&str>,
    ) -> Result<Value> {
        let url = match encoding {
            "base64" => format!("data:{mime};base64,{data}"),
            "utf8" | "utf-8" => {
                let b64 = base64_encode(data.as_bytes());
                format!("data:{mime};base64,{b64}")
            }
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("encoding {other:?} (use utf8 or base64)"),
                ))
            }
        };
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || self.begin_navigation(&url, base_url))?;
        match self.finish_navigation(wait, &url)? {
            LoadOutcome::Loaded(value) => Ok(value),
            LoadOutcome::Aborted(message) => {
                Err(Error::proto(code::NAVIGATION_FAILED, message))
            }
        }
    }

    pub fn reload(&self) -> Result<()> {
        self.call("Page.reload", json!({}), self.browser.call_timeout)?;
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        self.call("Page.stopLoading", json!({}), self.browser.call_timeout)?;
        Ok(())
    }

    pub fn set_user_agent(&self, ua: &str) -> Result<()> {
        self.call(
            "Emulation.setUserAgentOverride",
            json!({"userAgent": ua}),
            self.browser.call_timeout,
        )?;
        *self.user_agent.lock().expect("user agent") = Some(ua.to_string());
        Ok(())
    }

    pub fn user_agent_string(&self) -> String {
        self.user_agent
            .lock()
            .expect("user agent")
            .clone()
            .unwrap_or_else(|| self.browser.version.user_agent.clone())
    }

    pub fn support_multiple_windows(&self) -> bool {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .support_multiple_windows
    }

    pub fn allow_file_access(&self) -> Option<bool> {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .allow_file_access
    }

    pub fn allow_file_access_from_file_urls(&self) -> Option<bool> {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .allow_file_access_from_file_urls
    }

    pub fn is_main_frame(&self, frame_id: &str) -> bool {
        self.main_frame
            .lock()
            .expect("main frame")
            .as_deref()
            .map_or(true, |main| main == frame_id)
    }

    pub fn file_request_denied(&self, url: &str, resource_type: &str, frame_id: &str) -> bool {
        let is_main_doc = resource_type == "Document" && self.is_main_frame(frame_id);
        file_request_denied_by_policy(
            self.allow_file_access(),
            self.allow_file_access_from_file_urls(),
            url,
            resource_type,
            is_main_doc,
        )
    }

    pub fn file_response_denied(
        &self,
        url: &str,
        resource_type: &str,
        frame_id: &str,
        headers: &Value,
    ) -> bool {
        let is_main_doc = resource_type == "Document" && self.is_main_frame(frame_id);
        file_response_denied_by_policy(
            self.allow_file_access(),
            self.allow_file_access_from_file_urls(),
            url,
            resource_type,
            is_main_doc,
            headers,
        )
    }

    pub fn mixed_content_blocked(&self, url: &str, resource_type: &str, frame_id: &str) -> bool {
        let mode = self
            .engine_settings
            .lock()
            .expect("engine settings")
            .mixed_content_mode;
        if mode == 0 || !url.starts_with("http://") || is_trustworthy_url(url) {
            return false;
        }
        let main_url = self.main_url.lock().expect("main url").clone();
        let frame_url = self
            .frame_urls
            .lock()
            .expect("frame urls")
            .get(frame_id)
            .cloned()
            .unwrap_or(main_url);
        let is_main_doc = resource_type == "Document" && self.is_main_frame(frame_id);
        mixed_content_blocked_by(mode, url, resource_type, &frame_url, is_main_doc)
    }

    pub fn owns_frame(&self, frame_id: &str) -> bool {
        self.frame_ids
            .lock()
            .expect("frame ids")
            .contains(frame_id)
    }

    // --- v1.1: visibility, settings, engine scroll -------------------------

    /// `view.setVisibility`: the provider stops pulling frames while hidden.
    /// `Page.setWebLifecycleState` frozen/active is not used because the pinned
    /// engine leaves its compositor stuck after the transition (measured: Joplin's
    /// startup hide/show blanked every later frame).
    pub fn set_visibility(&self, visible: bool, window_visible: bool) -> Result<()> {
        let _ = (visible, window_visible);
        Ok(())
    }

    /// `view.settings`: apply the fields the pinned engine can honour and name
    /// every field it cannot. A field is never silently dropped.
    pub fn apply_settings(&self, settings: &Value) -> Result<(Vec<String>, Vec<String>)> {
        let Some(map) = settings.as_object() else {
            return Err(Error::proto(
                code::BAD_REQUEST,
                "settings must be an object",
            ));
        };
        let prev = self
            .engine_settings
            .lock()
            .expect("engine settings")
            .clone();
        let mut next = prev.clone();
        let mut viewport = self.viewport_options();
        let mut applied: Vec<String> = Vec::new();
        let mut rejected: Vec<String> = Vec::new();
        let mut wide_changed = false;
        let mut overview_changed = false;
        let mut network_changed = false;
        let mut cache_changed = false;
        let mut text_zoom_changed = false;
        let mut support_zoom_changed = false;
        let mut fonts_changed = false;
        let mut sizes_changed = false;
        let mut fetch_changed = false;
        let mut popup_changed = false;
        let mut accept_third_party: Option<bool> = None;
        let mut built_in_zoom: Option<bool> = None;
        let mut display_zoom: Option<bool> = None;
        for (key, value) in map {
            match key.as_str() {
                "javascriptEnabled" => {
                    let enabled = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "javascriptEnabled must be a boolean")
                    })?;
                    self.call(
                        "Emulation.setScriptExecutionDisabled",
                        json!({"value": !enabled}),
                        self.browser.call_timeout,
                    )?;
                    applied.push(key.clone());
                }
                "userAgent" => {
                    let ua = value.as_str().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "userAgent must be a string")
                    })?;
                    self.set_user_agent(ua)?;
                    applied.push(key.clone());
                }
                "cacheMode" => {
                    let mode = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "cacheMode must be an integer")
                    })?;
                    if mode == -1 || mode == 2 {
                        next.cache_mode = mode;
                        cache_changed = true;
                        applied.push(key.clone());
                    } else {
                        rejected.push(key.clone());
                    }
                }
                "useWideViewPort" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "useWideViewPort must be a boolean")
                    })?;
                    viewport.wide = on;
                    wide_changed = true;
                    applied.push(key.clone());
                }
                "loadWithOverviewMode" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "loadWithOverviewMode must be a boolean")
                    })?;
                    viewport.overview = on;
                    overview_changed = true;
                    applied.push(key.clone());
                }
                "loadsImagesAutomatically" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "loadsImagesAutomatically must be a boolean",
                        )
                    })?;
                    next.loads_images = on;
                    network_changed = true;
                    applied.push(key.clone());
                }
                "blockNetworkImage" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "blockNetworkImage must be a boolean")
                    })?;
                    next.block_network_image = on;
                    network_changed = true;
                    applied.push(key.clone());
                }
                "blockNetworkLoads" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "blockNetworkLoads must be a boolean")
                    })?;
                    if next.block_network_loads != on {
                        fetch_changed = true;
                    }
                    next.block_network_loads = on;
                    network_changed = true;
                    applied.push(key.clone());
                }
                "supportMultipleWindows" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "supportMultipleWindows must be a boolean")
                    })?;
                    if next.support_multiple_windows != on {
                        popup_changed = true;
                    }
                    next.support_multiple_windows = on;
                    applied.push(key.clone());
                }
                "mixedContentMode" => {
                    let mode = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "mixedContentMode must be an integer")
                    })?;
                    if (0..=2).contains(&mode) {
                        if next.mixed_content_mode != mode {
                            fetch_changed = true;
                        }
                        next.mixed_content_mode = mode;
                        applied.push(key.clone());
                    } else {
                        rejected.push(key.clone());
                    }
                }
                "acceptThirdPartyCookies" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "acceptThirdPartyCookies must be a boolean")
                    })?;
                    accept_third_party = Some(on);
                    applied.push(key.clone());
                }
                "allowFileAccess" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "allowFileAccess must be a boolean")
                    })?;
                    next.allow_file_access = Some(on);
                    applied.push(key.clone());
                }
                "allowFileAccessFromFileURLs" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "allowFileAccessFromFileURLs must be a boolean",
                        )
                    })?;
                    next.allow_file_access_from_file_urls = Some(on);
                    applied.push(key.clone());
                }
                "domStorageEnabled" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "domStorageEnabled must be a boolean")
                    })?;
                    next.dom_storage_enabled = on;
                    applied.push(key.clone());
                }
                "supportZoom" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "supportZoom must be a boolean")
                    })?;
                    if next.support_zoom != on {
                        support_zoom_changed = true;
                    }
                    next.support_zoom = on;
                    applied.push(key.clone());
                }
                "builtInZoomControls" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "builtInZoomControls must be a boolean")
                    })?;
                    built_in_zoom = Some(on);
                }
                "displayZoomControls" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "displayZoomControls must be a boolean")
                    })?;
                    display_zoom = Some(on);
                }
                "textZoom" => {
                    let zoom = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "textZoom must be an integer")
                    })?;
                    if zoom > 0 {
                        next.text_zoom = zoom;
                        text_zoom_changed = true;
                        applied.push(key.clone());
                    } else {
                        rejected.push(key.clone());
                    }
                }
                "standardFontFamily"
                | "fixedFontFamily"
                | "sansSerifFontFamily"
                | "serifFontFamily"
                | "cursiveFontFamily"
                | "fantasyFontFamily" => {
                    let font = value.as_str().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, format!("{key} must be a string"))
                    })?;
                    let cdp_key = match key.as_str() {
                        "standardFontFamily" => "standard",
                        "fixedFontFamily" => "fixed",
                        "sansSerifFontFamily" => "sansSerif",
                        "serifFontFamily" => "serif",
                        "cursiveFontFamily" => "cursive",
                        _ => "fantasy",
                    };
                    if next.font_families.get(cdp_key).map(String::as_str) == Some(font) {
                        applied.push(key.clone());
                    } else if prev.font_families_applied {
                        rejected.push(key.clone());
                    } else {
                        next.font_families.insert(cdp_key.to_string(), font.to_string());
                        fonts_changed = true;
                        applied.push(key.clone());
                    }
                }
                "defaultFontSize" | "defaultFixedFontSize" => {
                    let size = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, format!("{key} must be an integer"))
                    })?;
                    let clamped = size.clamp(1, 72);
                    let cdp_key = if key == "defaultFontSize" {
                        "standard"
                    } else {
                        "fixed"
                    };
                    next.font_sizes.insert(cdp_key.to_string(), clamped);
                    sizes_changed = true;
                    applied.push(key.clone());
                }
                _ => rejected.push(key.clone()),
            }
        }
        let (accepted_built_in, accepted_display, valid_zoom) = resolve_zoom_settings(
            next.built_in_zoom_controls,
            next.display_zoom_controls,
            built_in_zoom,
            display_zoom,
        );
        if !valid_zoom {
            if built_in_zoom.is_some() {
                rejected.push("builtInZoomControls".to_string());
            }
            if display_zoom.is_some() {
                rejected.push("displayZoomControls".to_string());
            }
        } else {
            if let Some(on) = accepted_built_in {
                next.built_in_zoom_controls = on;
                applied.push("builtInZoomControls".to_string());
            }
            if let Some(on) = accepted_display {
                next.display_zoom_controls = on;
                applied.push("displayZoomControls".to_string());
            }
        }
        let cookie_changed = accept_third_party
            .map(|accept| prev.accept_third_party_cookies != Some(accept))
            .unwrap_or(false);
        if (cache_changed || network_changed || cookie_changed) && !next.network_enabled {
            self.call("Network.enable", json!({}), self.browser.call_timeout)?;
            next.network_enabled = true;
        }
        if cache_changed {
            self.call(
                "Network.setCacheDisabled",
                json!({"cacheDisabled": next.cache_mode == 2}),
                self.browser.call_timeout,
            )?;
        }
        if network_changed {
            self.call(
                "Network.setBlockedURLs",
                json!({"urls": next.blocked_urls()}),
                self.browser.call_timeout,
            )?;
        }
        if fonts_changed {
            let fonts: serde_json::Map<String, Value> = next
                .font_families
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            self.call(
                "Page.setFontFamilies",
                json!({"fontFamilies": fonts}),
                self.browser.call_timeout,
            )?;
            next.font_families_applied = true;
            let mut live = self.engine_settings.lock().expect("engine settings");
            live.font_families = next.font_families.clone();
            live.font_families_applied = true;
        }
        if sizes_changed {
            let sizes: serde_json::Map<String, Value> = next
                .font_sizes
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            self.call(
                "Page.setFontSizes",
                json!({"fontSizes": sizes}),
                self.browser.call_timeout,
            )?;
        }
        if next.dom_storage_enabled != prev.dom_storage_enabled {
            if next.dom_storage_enabled {
                if let Some(id) = prev.dom_storage_script.as_deref() {
                    self.call(
                        "Page.removeScriptToEvaluateOnNewDocument",
                        json!({"identifier": id}),
                        self.browser.call_timeout,
                    )?;
                }
                next.dom_storage_script = None;
            } else {
                let res = self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"runImmediately": true, "source": DOM_STORAGE_DISABLE_SOURCE}),
                    self.browser.call_timeout,
                )?;
                next.dom_storage_script = res["identifier"].as_str().map(str::to_string);
            }
        }
        if text_zoom_changed {
            next.text_zoom_script =
                self.set_text_zoom_style(next.text_zoom, prev.text_zoom_script.as_deref())?;
        }
        if wide_changed || overview_changed {
            *self.viewport_options.lock().expect("viewport options") = viewport;
        }
        let reset_zoom = support_zoom_changed && !next.support_zoom;
        if popup_changed {
            if let Some(id) = prev.popup_block_script.as_deref() {
                let _ = self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                );
                next.popup_block_script = None;
            }
            if !next.support_multiple_windows {
                let res = self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"runImmediately": true, "source": POPUP_BLOCK_SOURCE}),
                    self.browser.call_timeout,
                )?;
                next.popup_block_script = res["identifier"].as_str().map(str::to_string);
            } else {
                let _ = self.call(
                    "Runtime.evaluate",
                    json!({"expression": POPUP_RESTORE_SOURCE}),
                    self.browser.call_timeout,
                );
            }
        }
        if let Some(accept) = accept_third_party {
            if cookie_changed {
                self.call(
                    "Network.setCookieControls",
                    json!({"enableThirdPartyCookieRestriction": !accept}),
                    self.browser.call_timeout,
                )?;
                next.accept_third_party_cookies = Some(accept);
            }
        }
        *self.engine_settings.lock().expect("engine settings") = next;
        if fetch_changed {
            self.apply_fetch_patterns()?;
        }
        if wide_changed {
            self.set_viewport(self.viewport())?;
        } else if text_zoom_changed {
            self.set_viewport(self.viewport())?;
        }
        if !(wide_changed || text_zoom_changed) && (overview_changed || reset_zoom) {
            self.apply_overview_scale()?;
        }
        Ok((applied, rejected))
    }

    fn set_text_zoom_style(&self, zoom: i64, prev_script: Option<&str>) -> Result<Option<String>> {
        if let Some(id) = prev_script {
            let _ = self.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": id}),
                self.browser.call_timeout,
            );
        }
        if zoom == 100 {
            let _ = self.call(
                "Runtime.evaluate",
                json!({"expression": "(function(){var s=document.getElementById('__acos_text_zoom');if(s)s.remove();})()"}),
                self.browser.call_timeout,
            );
            return Ok(None);
        }
        let css = format!(
            "html{{-webkit-text-size-adjust:{zoom}% !important;text-size-adjust:{zoom}% !important;}}"
        );
        let css_literal = serde_json::to_string(&css)
            .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?;
        let source = format!(
            "(()=>{{const apply=()=>{{if(!document.documentElement)return false;let s=document.getElementById('__acos_text_zoom');if(!s){{s=document.createElement('style');s.id='__acos_text_zoom';document.documentElement.appendChild(s);}}s.textContent={css_literal};return true;}};if(!apply()){{const o=new MutationObserver(()=>{{if(apply())o.disconnect();}});o.observe(document,{{childList:true,subtree:true}});}}}})();"
        );
        let res = self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": source}),
            self.browser.call_timeout,
        )?;
        let id = res["identifier"].as_str().map(str::to_string);
        let _ = self.call(
            "Runtime.evaluate",
            json!({"expression": source}),
            self.browser.call_timeout,
        )?;
        Ok(id)
    }

    /// `view.scrollTo`: move the page, in device pixels, and answer with the
    /// engine's own content/scroll metrics so the guest never invents one.
    pub fn scroll_to(&self, x: f64, y: f64) -> Result<Value> {
        let d = self.viewport().density;
        let _ = self.evaluate(
            &format!("window.scrollTo({}, {})", x / d, y / d),
            self.browser.call_timeout,
            false,
        )?;
        self.layout_metrics()
    }

    /// Content size and scroll offset from the engine, in display pixels.
    pub fn layout_metrics(&self) -> Result<Value> {
        let m = self.call(
            "Page.getLayoutMetrics",
            json!({}),
            self.browser.call_timeout,
        )?;
        let d = self.viewport().density;
        let content = &m["contentSize"];
        let vv = &m["visualViewport"];
        let f = |v: &Value, key: &str| v[key].as_f64().unwrap_or(0.0);
        Ok(json!({
            "contentWidth": round1(f(content, "width") * d),
            "contentHeight": round1(f(content, "height") * d),
            "scrollX": round1(f(vv, "pageX") * d),
            "scrollY": round1(f(vv, "pageY") * d),
        }))
    }

    /// `view.focusChanged` (v1.1): whether the page has a focused editable
    /// field, so the guest can answer `onCheckIsTextEditor` and open a real IME
    /// connection. The report is the page's own `document.activeElement`.
    pub fn focus_report(&self) -> Result<Value> {
        let script = r#"(() => {
            const a = document.activeElement;
            if (!a || a === document.body || a === document.documentElement) {
                return {focused: false, editable: false, type: '', tag: ''};
            }
            const tag = (a.tagName || '').toLowerCase();
            const type = (a.getAttribute && a.getAttribute('type')) || '';
            const nonText = ['button','submit','reset','checkbox','radio','range','file','color','image','hidden'];
            const editable = !!(a.isContentEditable || tag === 'textarea'
                || (tag === 'input' && nonText.indexOf(type.toLowerCase()) < 0));
            return {focused: true, editable: editable, type: type, tag: tag};
        })()"#;
        let res = self.call(
            "Runtime.evaluate",
            json!({"expression": script, "returnByValue": true}),
            self.browser.call_timeout,
        )?;
        Ok(res["result"]["value"].clone())
    }

    fn navigation_history(&self) -> Result<(Vec<Value>, i64)> {
        let hist = self.call(
            "Page.getNavigationHistory",
            json!({}),
            self.browser.call_timeout,
        )?;
        let mut entries = hist["entries"].as_array().cloned().unwrap_or_default();
        let mut current = hist["currentIndex"].as_i64().unwrap_or(0);
        if entries.len() > 1
            && current > 0
            && entries[0]["url"].as_str() == Some("about:blank")
        {
            entries.remove(0);
            current -= 1;
        }
        Ok((entries, current))
    }

    pub fn history(&self, action: &str) -> Result<Value> {
        if action == "state" {
            let (entries, current) = self.navigation_history()?;
            return Ok(json!({
                "index": current,
                "canGoBack": current > 0,
                "canGoForward": current + 1 < entries.len() as i64,
                "entries": entries,
            }));
        }
        let delta = match action {
            "back" => -1i64,
            "forward" => 1,
            "clear" => {
                return Err(Error::proto(
                    code::UNSUPPORTED,
                    "history.clear is not reachable through DevTools; the provider must \
                     replace the target (destroy + create) to clear history",
                ))
            }
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("history action {other:?} (back|forward)"),
                ))
            }
        };
        let (entries, current) = self.navigation_history()?;
        let target = current + delta;
        if target < 0 || target as usize >= entries.len() {
            return Err(Error::proto(
                code::NAVIGATION_FAILED,
                "no history entry in that direction",
            ));
        }
        let entry_id = entries[target as usize]["id"].as_i64().unwrap_or(target);
        self.call(
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry_id}),
            self.browser.call_timeout,
        )?;
        Ok(self.nav.snapshot())
    }

    // --- javascript -------------------------------------------------------

    pub fn evaluate(&self, script: &str, timeout: Duration, user_gesture: bool) -> Result<Value> {
        self.evaluate_in_context(script, timeout, user_gesture, None)
    }

    fn evaluate_in_context(
        &self,
        script: &str,
        timeout: Duration,
        user_gesture: bool,
        context_id: Option<i64>,
    ) -> Result<Value> {
        let mut params = json!({
            "expression": script,
            "returnByValue": true,
            "awaitPromise": true,
            "userGesture": user_gesture,
            "timeout": timeout.as_millis() as u64,
        });
        if let Some(id) = context_id {
            params["contextId"] = json!(id);
        }
        let res = self.call(
            "Runtime.evaluate",
            params,
            timeout + Duration::from_secs(1),
        )?;
        if let Some(exc) = res.get("exceptionDetails") {
            let text = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("javascript exception");
            return Err(Error::proto(code::JS_EXCEPTION, truncate(text, 2000)));
        }
        let result = &res["result"];
        let value_json = match result.get("value") {
            Some(v) => {
                serde_json::to_string(v).map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?
            }
            None => "null".to_string(),
        };
        Ok(json!({
            "valueJson": value_json,
            "type": result.get("type").and_then(Value::as_str).unwrap_or("undefined"),
        }))
    }

    /// Register a JS interface: binding + shim. The shim exposes only the
    /// methods the guest listed, so an unlisted method is a page `TypeError`
    /// (the `@JavascriptInterface` rule, enforced here rather than in the page).
    pub fn add_javascript_interface(&self, name: &str, methods: &[String]) -> Result<()> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(Error::proto(
                code::BAD_REQUEST,
                format!("interface name {name:?} must be [A-Za-z0-9_]+"),
            ));
        }
        self.interfaces
            .lock()
            .expect("interfaces")
            .insert(name.to_string(), methods.to_vec());
        self.install_javascript_interface(name, methods)
    }

    fn install_javascript_interface(&self, _name: &str, _methods: &[String]) -> Result<()> {
        let needs_binding = !self
            .bindings
            .lock()
            .expect("bindings")
            .iter()
            .any(|b| b == "__acos_jsi");
        if needs_binding {
            self.call(
                "Runtime.addBinding",
                json!({"name": "__acos_jsi"}),
                self.browser.call_timeout,
            )?;
            let mut bindings = self.bindings.lock().expect("bindings");
            if !bindings.iter().any(|b| b == "__acos_jsi") {
                bindings.push("__acos_jsi".to_string());
            }
        }
        self.sync_javascript_interfaces_script()
    }

    fn sync_javascript_interfaces_script(&self) -> Result<()> {
        let mut source = String::from(JSI_SHIM);
        let interfaces = self.interfaces.lock().expect("interfaces").clone();
        for (name, methods) in &interfaces {
            let name_json = serde_json::to_string(name)
                .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?;
            let methods_json = serde_json::to_string(methods)
                .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?;
            source.push_str(&format!(
                "\nwindow.__acos_jsi_install({name_json}, {methods_json});"
            ));
        }
        if let Some(id) = self.jsi_script.lock().expect("jsi script").take() {
            let _ = self.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": id}),
                self.browser.call_timeout,
            );
        }
        let mut bindings = self.bindings.lock().expect("bindings");
        bindings.retain(|b| b == "__acos_jsi");
        for name in interfaces.keys() {
            if !bindings.iter().any(|b| b == name) {
                bindings.push(name.clone());
            }
        }
        drop(bindings);
        if interfaces.is_empty() {
            return Ok(());
        }
        let res = self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": source}),
            self.browser.call_timeout,
        )?;
        *self.jsi_script.lock().expect("jsi script") =
            res["identifier"].as_str().map(str::to_string);
        Ok(())
    }

    pub fn remove_javascript_interface(&self, name: &str) -> Result<()> {
        let script = format!(
            "delete window[{}]",
            serde_json::to_string(name).map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?
        );
        let _ = self.evaluate(&script, self.browser.call_timeout, false);
        self.interfaces.lock().expect("interfaces").remove(name);
        self.sync_javascript_interfaces_script()
    }

    /// Resolve (or reject) a page-side pending call created by the shim.
    pub fn resolve_js_call(
        &self,
        call_id: &str,
        result_json: Option<&str>,
        error: Option<&str>,
        execution_context_id: Option<i64>,
    ) -> Result<()> {
        let cid = serde_json::to_string(call_id)
            .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?;
        let script = match (result_json, error) {
            (_, Some(err)) => format!(
                "window.__acos_jsi_resolve({cid}, null, {})",
                serde_json::to_string(err)
                    .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?
            ),
            (Some(r), None) => {
                let parsed: Value = serde_json::from_str(r).unwrap_or(Value::String(r.to_string()));
                format!(
                    "window.__acos_jsi_resolve({cid}, {}, null)",
                    serde_json::to_string(
                        &serde_json::to_string(&parsed).unwrap_or_else(|_| "null".into())
                    )
                    .map_err(|e| Error::proto(code::INTERNAL, e.to_string()))?
                )
            }
            (None, None) => format!("window.__acos_jsi_resolve({cid}, 'null', null)"),
        };
        self.evaluate_in_context(
            &script,
            self.browser.call_timeout,
            false,
            execution_context_id,
        )?;
        Ok(())
    }

    // --- frames ------------------------------------------------------------

    /// Deterministic frame: `HeadlessExperimental.beginFrame` renders exactly one
    /// compositor frame. PNG only (`WIRE.md` §4.2).
    ///
    /// Frame production is **serialised per engine** (`beginFrame` is a
    /// browser-global command: two targets asking at once crashed the pinned
    /// engine), and the serialisation is a *fair* queue with one attempted
    /// frame in flight per view — see [`crate::fair`]. A guest `render` is a
    /// pull-priority pull; the frames the input path needs use
    /// [`Self::render_input`].
    pub fn render(&self, format: &str, timeout: Duration) -> Result<Arc<FrameData>> {
        self.render_with(format, timeout, FramePriority::Pull)
    }

    /// A frame the input path needs (tap/touch/key/setFocus): granted ahead of
    /// guest pull frames, still behind at most the attempt already running.
    pub fn render_input(&self, timeout: Duration) -> Result<Arc<FrameData>> {
        self.render_with("png", timeout, FramePriority::Input)
    }

    pub fn render_with(
        &self,
        format: &str,
        timeout: Duration,
        priority: FramePriority,
    ) -> Result<Arc<FrameData>> {
        if format != "png" {
            return Err(Error::proto(
                code::UNSUPPORTED,
                format!(
                    "frame format {format:?}: v1 emits png (the guest decodes it into the View)"
                ),
            ));
        }
        self.browser
            .frames
            .pull(self.uid, priority, timeout, |ctx| self.begin_frame(ctx))
    }

    /// Exactly one `beginFrame` attempt (the gate bounds it and serialises it).
    ///
    /// The reply is awaited **in slices** ([`AttemptCtx::wait_slice`]) so a
    /// queued input frame takes the engine without waiting for this attempt's
    /// whole budget: when [`AttemptCtx::preempted`] turns true the attempt is
    /// abandoned with [`Attempt::Yield`], the frame it would have produced is
    /// finished by the engine anyway and its reply is dropped, and the pull
    /// re-enters the fair queue behind the gesture.
    ///
    /// `beginFrame` can answer "not attached to an active page" while a
    /// navigation is committing, `Another frame is pending` while an abandoned
    /// attempt is still finishing in the engine, and it omits `screenshotData`
    /// when the compositor produced no new frame. All three are transient: the
    /// gate re-queues a bounded number of retries (behind every other waiting
    /// view) rather than hand the guest the previous frame as if it were this
    /// one, or block it for the whole call timeout.
    fn begin_frame(&self, ctx: AttemptCtx<'_>) -> Attempt {
        let t0 = Instant::now();
        if let Err(e) = self.retry_pending_viewport() {
            return Attempt::Failed {
                code: e.code().to_string(),
                message: format!("view {}: {e}", self.uid),
            };
        }
        // One `beginFrame` per view at a time, always: the request a previous
        // attempt left behind is drained (and its pixels kept) before a new one
        // is issued, because two outstanding frames for one page make the
        // engine's compositor fail. See [`View::pending_frame`].
        if let Some(outstanding) = self.pending_frame.lock().expect("pending frame").take() {
            match self.await_reply(&outstanding, &ctx, t0) {
                Ok(res) => {
                    // A guest pull may keep the pixels of the frame an abandoned
                    // attempt produced — they are real, and newer than the
                    // surface's last one. A gesture may not: the frame has to be
                    // the one produced *after* its event was dispatched, or the
                    // engine routes nothing and the click is lost.
                    if ctx.prio != FramePriority::Input {
                        let frame = self.frame_from_begin_frame(&res, t0, ctx.final_attempt);
                        if let Attempt::Frame(_) = frame {
                            return frame;
                        }
                    }
                }
                Err(Reply::Preempted) => {
                    *self.pending_frame.lock().expect("pending frame") = Some(outstanding);
                    return Attempt::Yield(format!(
                        "view {}: frame abandoned after {}ms for a queued input frame",
                        self.uid,
                        t0.elapsed().as_millis()
                    ));
                }
                Err(Reply::Late) => {
                    // Still outstanding: keep it, and do **not** issue a second
                    // one for this page. The pull retries behind the other views
                    // and picks the frame up when the engine answers.
                    *self.pending_frame.lock().expect("pending frame") = Some(outstanding);
                    return Attempt::Retry(format!(
                        "view {}: the engine is still finishing the frame this view abandoned",
                        self.uid
                    ));
                }
                Err(Reply::Failed(message)) => {
                    return self.engine_error(message, t0, ctx.final_attempt);
                }
            }
        }
        // `beginFrame` renders exactly one compositor frame and captures it.
        // Its screenshot is CSS-sized (the engine has no device-resolution
        // capture path — see [`Frames`]), so the frame's real size is reported.
        let reply = match self.send(
            "HeadlessExperimental.beginFrame",
            json!({"screenshot": {"format": "png", "optimizeForSpeed": true}}),
        ) {
            Ok(reply) => reply,
            Err(e) => {
                return self.engine_error(e.to_string(), t0, ctx.final_attempt);
            }
        };
        match self.await_reply(&reply, &ctx, t0) {
            Ok(res) => self.frame_from_begin_frame(&res, t0, ctx.final_attempt),
            Err(Reply::Preempted) => {
                // The engine keeps finishing this frame; keep the request so the
                // next attempt for this view can drain it instead of overlaying
                // a second `beginFrame` on it.
                *self.pending_frame.lock().expect("pending frame") = Some(reply);
                Attempt::Yield(format!(
                    "view {}: frame abandoned after {}ms for a queued input frame",
                    self.uid,
                    t0.elapsed().as_millis()
                ))
            }
            Err(Reply::Late) => {
                *self.pending_frame.lock().expect("pending frame") = Some(reply);
                self.last_frame_or_retry(
                    format!(
                        "view {}: beginFrame did not answer within {:?}",
                        self.uid, ctx.timeout
                    ),
                    t0.elapsed().as_secs_f64() * 1000.0,
                )
            }
            Err(Reply::Failed(message)) => self.engine_error(message, t0, ctx.final_attempt),
        }
    }

    /// One `beginFrame` result, turned into an attempt outcome.
    fn frame_from_begin_frame(&self, res: &Value, t0: Instant, final_attempt: bool) -> Attempt {
        let engine_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let has_damage = res["hasDamage"].as_bool().unwrap_or(true);
        if let Some(png) = res["screenshotData"].as_str().and_then(base64_decode) {
            return Attempt::Frame(Arc::new(self.store_frame(png, has_damage, engine_ms)));
        }
        let message = format!("beginFrame returned no screenshotData (hasDamage={has_damage})");
        if has_damage && !final_attempt {
            return Attempt::Retry(message);
        }
        self.last_frame_or_retry(message, engine_ms)
    }

    /// Await one `beginFrame` reply in slices, so a queued input frame takes the
    /// engine ([`AttemptCtx::preempted`]) and so the attempt's budget is honoured
    /// (DevTools has no cancel: giving up means the reply arrives later, which is
    /// why it is handed back to [`View::pending_frame`] and drained, never
    /// overlapped).
    fn await_reply(
        &self,
        reply: &PendingReply,
        ctx: &AttemptCtx<'_>,
        _t0: Instant,
    ) -> std::result::Result<Value, Reply> {
        let mut left = ctx.timeout;
        loop {
            let slice = ctx.wait_slice(left);
            match reply.wait_shared(slice) {
                Ok(res) => return Ok(res),
                Err(CdpError::Timeout(..)) => {
                    left = left.saturating_sub(slice);
                    if ctx.preempted() {
                        return Err(Reply::Preempted);
                    }
                    if left.is_zero() {
                        return Err(Reply::Late);
                    }
                }
                Err(e) => return Err(Reply::Failed(e.to_string())),
            }
        }
    }

    /// Classify a failed `beginFrame` attempt.
    ///
    /// A *transient* engine answer is retried (the gate re-queues behind the
    /// other views) so the pull gets a frame the engine really produced for it:
    /// `Not attached to an active page` (a navigation is committing) and
    /// `Another frame is pending` (an abandoned attempt — this view's, or one an
    /// input frame preempted — is still finishing inside the engine). On the
    /// pull's last attempt, or for a permanent error, the surface's last frame is
    /// the honest answer before the first paint nothing exists and the pull
    /// fails with the engine's own words.
    fn engine_error(&self, message: String, t0: Instant, final_attempt: bool) -> Attempt {
        let engine_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if !final_attempt && Self::is_transient_engine_error(&message) {
            return Attempt::Retry(message);
        }
        self.last_frame_or_retry(message, engine_ms)
    }

    fn is_transient_engine_error(message: &str) -> bool {
        message.contains("Not attached to an active page") || message.contains("Another frame is pending")
    }

    /// No new frame this attempt: the surface still holds the last one, which
    /// is real pixels and therefore honest to return. Before the first paint
    /// there is nothing to return and the pull retries.
    fn last_frame_or_retry(&self, message: String, engine_ms: f64) -> Attempt {
        match self.frames.latest() {
            Some((png, w, h)) => {
                let _ = (w, h);
                Attempt::Frame(Arc::new(self.frame_data(png, false, engine_ms)))
            }
            None => Attempt::Retry(if message.is_empty() {
                "no compositor frame yet (the page has not painted once)".to_string()
            } else {
                message
            }),
        }
    }

    fn store_frame(&self, png: Vec<u8>, has_damage: bool, engine_ms: f64) -> FrameData {
        let (w, h) = png_dimensions(&png).unwrap_or((0, 0));
        self.frames.store(png.clone(), w, h);
        self.frame_data(png, has_damage, engine_ms)
    }

    fn frame_data(&self, bytes: Vec<u8>, has_damage: bool, engine_ms: f64) -> FrameData {
        let (png_w, png_h) = png_dimensions(&bytes).unwrap_or((0, 0));
        let vp = self.viewport();
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        FrameData {
            seq,
            // The frame's real pixel size: the engine rounds the scaled size
            // down (900x559 for a 900x560 View), so the wire never claims more
            // pixels than the PNG has.
            width: png_w.min(vp.width).max(1),
            height: png_h.min(vp.height).max(1),
            density: vp.density,
            format: FMT_PNG,
            stride: bytes.len() as u32,
            damage: if has_damage {
                (0, 0, vp.width, vp.height)
            } else {
                (0, 0, 0, 0)
            },
            has_damage,
            engine_ms,
            bytes,
        }
    }

    // --- accessibility -----------------------------------------------------

    pub fn ax(&self, max_nodes: Option<usize>, include_ignored: bool) -> Result<Value> {
        ax::export(self, max_nodes, include_ignored)
    }

    // --- input ------------------------------------------------------------

    /// Display pixels (what the wire uses, and what the AX export reports) to
    /// the CSS pixels DevTools input expects. Getting this wrong taps a point
    /// `density` times too far right and down — measured in the first gate run.
    fn to_css(&self, x: f64, y: f64) -> (f64, f64) {
        let d = self.viewport().density;
        (x / d, y / d)
    }

    fn touch_event(&self, kind: &str, points: Value) -> Result<crate::cdp::PendingReply> {
        self.send(
            "Input.dispatchTouchEvent",
            json!({"type": kind, "touchPoints": points}),
        )
    }

    /// Down → frame → up → frame, then the engine's acks.
    ///
    /// Under `--enable-begin-frame-control` DevTools only routes touch into the
    /// page when a compositor frame is produced, and the ack for an event is
    /// delivered **on the frame that follows** the event's own frame
    /// ([`Self::wait_input_ack`]). A tap's `up` frame is exactly that frame for
    /// the `down`, so the acks are collected at the end, as before; what changed
    /// in WVTAIL is that a missing ack now costs one follow-up frame instead of
    /// the whole 2 s wait.
    pub fn tap(&self, x: f64, y: f64, hold: Duration) -> Result<InputAcks> {
        let (cx, cy) = self.to_css(x, y);
        let down = self.touch_event(
            "touchStart",
            json!([{"x": cx, "y": cy, "radiusX": 4, "radiusY": 4, "force": 1, "id": 1}]),
        )?;
        let t0 = Instant::now();
        let first = self.render_input(self.browser.frame_timeout)?;
        std::thread::sleep(hold);
        let up = self.touch_event("touchEnd", json!([]))?;
        let _second = self.render_input(self.browser.frame_timeout)?;
        let _ = first;
        let frame_ms = t0.elapsed().as_millis() as u64;
        let ack_started = Instant::now();
        let down_acked = self.wait_input_ack(&down, "tap touchStart");
        let up_acked = self.wait_input_ack(&up, "tap touchEnd");
        Ok(InputAcks {
            events: 2,
            acked: u32::from(down_acked) + u32::from(up_acked),
            frame_ms,
            ack_ms: ack_started.elapsed().as_millis() as u64,
        })
    }

    /// Wait for one dispatched input event's engine ack — producing the
    /// compositor frame the engine acknowledges input on when it did not arrive
    /// with the event's own frame.
    ///
    /// Measured in `results/handoff/WVTAIL/`: under `--enable-begin-frame-control`
    /// the renderer routes a dispatched touch event *in* a compositor frame and
    /// acks it at the end of the frame that **follows** that one. The old code
    /// waited a flat 2 s for the ack of every event; with a second, expensive
    /// WebView on the engine the follow-up frame was the guest's own next draw —
    /// and the guest cannot draw it while it sits inside the touch dispatch, so
    /// every `input.touch` that did not get its ack inline blocked for 2000 ms:
    /// a tap measured 2004-2604 ms end to end (`evidence/base/`, `evidence/ops3/`).
    /// The broker therefore produces that following frame itself (input
    /// priority, so it is granted ahead of every guest pull) and asks again.
    ///
    /// `false` is information, not a failure: the event's own frame is what
    /// routes a gesture in this engine, so a missing ack is reported to the guest
    /// (`acked`) and logged instead of being turned into a lost tap.
    fn wait_input_ack(&self, reply: &PendingReply, what: &str) -> bool {
        let t0 = Instant::now();
        let acked = self.wait_input_ack_inner(reply, what);
        if !acked || t0.elapsed() >= ACK_SLOW {
            eprintln!(
                "acos-webview: input {what} on view {} {} after {}ms",
                self.uid,
                if acked { "acked" } else { "NOT acked" },
                t0.elapsed().as_millis()
            );
        }
        acked
    }

    fn wait_input_ack_inner(&self, reply: &PendingReply, what: &str) -> bool {
        for attempt in 0..=ACK_FRAMES {
            match reply.wait_shared(ACK_WAIT) {
                Ok(_) => return true,
                Err(CdpError::Timeout(..)) => {}
                Err(e) => {
                    eprintln!(
                        "acos-webview: {what} on view {}: the ack failed: {e}",
                        self.uid
                    );
                    return false;
                }
            }
            if attempt < ACK_FRAMES {
                // The frame that follows the event's own frame carries the ack.
                let _ = self.render_input(self.browser.frame_timeout);
            }
        }
        false
    }

    pub fn touch(&self, action: &str, mut points: Value) -> Result<InputAcks> {
        let kind = match action {
            "down" => "touchStart",
            "move" => "touchMove",
            "up" => "touchEnd",
            "cancel" => "touchCancel",
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("touch action {other:?} (down|move|up|cancel)"),
                ))
            }
        };
        if kind == "touchEnd" || kind == "touchCancel" {
            points = json!([]);
        } else if let Some(list) = points.as_array_mut() {
            let d = self.viewport().density;
            for p in list.iter_mut() {
                for key in ["x", "y", "radiusX", "radiusY"] {
                    if let Some(v) = p.get(key).and_then(Value::as_f64) {
                        p[key] = json!(v / d);
                    }
                }
            }
        }
        let pinch_distance = if kind != "touchEnd" && kind != "touchCancel" {
            points.as_array().and_then(|list| {
                if list.len() != 2 {
                    return None;
                }
                let x0 = list[0].get("x").and_then(Value::as_f64)?;
                let y0 = list[0].get("y").and_then(Value::as_f64)?;
                let x1 = list[1].get("x").and_then(Value::as_f64)?;
                let y1 = list[1].get("y").and_then(Value::as_f64)?;
                Some(((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt())
            })
        } else {
            None
        };
        if pinch_distance.is_none() {
            *self.pinch_last.lock().expect("pinch") = None;
            *self.pinch_limits.lock().expect("pinch limits") = PageScaleLimits::default();
        } else {
            let enabled = {
                let s = self.engine_settings.lock().expect("engine settings");
                s.support_zoom && s.built_in_zoom_controls
            };
            if !enabled {
                *self.pinch_last.lock().expect("pinch") = None;
                *self.pinch_limits.lock().expect("pinch limits") = PageScaleLimits::default();
            } else if kind == "touchMove" {
                let distance = pinch_distance.unwrap_or(0.0);
                let prev = self.pinch_last.lock().expect("pinch").replace(distance);
                if let Some(old) = prev {
                    let limits = *self.pinch_limits.lock().expect("pinch limits");
                    let current = *self.page_scale.lock().expect("page scale");
                    if let Some(next) = zoomed_page_scale(current, old, distance, limits) {
                        self.call(
                            "Emulation.setPageScaleFactor",
                            json!({"pageScaleFactor": next}),
                            self.browser.call_timeout,
                        )?;
                        *self.page_scale.lock().expect("page scale") = next;
                    }
                }
            } else {
                *self.pinch_limits.lock().expect("pinch limits") = self.read_page_scale_limits();
                *self.pinch_last.lock().expect("pinch") = pinch_distance;
            }
        }
        let reply = self.touch_event(kind, points)?;
        // The event's own frame is what routes the touch into the page.
        let frame_started = Instant::now();
        let _ = self.render_input(self.browser.frame_timeout)?;
        let frame_ms = frame_started.elapsed().as_millis() as u64;
        let ack_started = Instant::now();
        let acked = self.wait_input_ack(&reply, &format!("touch {kind}"));
        Ok(InputAcks {
            events: 1,
            acked: u32::from(acked),
            frame_ms,
            ack_ms: ack_started.elapsed().as_millis() as u64,
        })
    }

    pub fn scroll(&self, x: f64, y: f64, dx: f64, dy: f64) -> Result<()> {
        // Wheel deltas are CSS pixels too; the wire passes display pixels.
        let d = self.viewport().density;
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseWheel", "x": x / d, "y": y / d, "deltaX": dx / d, "deltaY": dy / d}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    pub fn key(
        &self,
        action: &str,
        key: &str,
        code_name: &str,
        modifiers: &[String],
    ) -> Result<()> {
        let mut mask = 0i64;
        for m in modifiers {
            mask |= match m.as_str() {
                "alt" => 1,
                "ctrl" | "control" => 2,
                "meta" | "cmd" => 4,
                "shift" => 8,
                other => {
                    return Err(Error::proto(
                        code::BAD_REQUEST,
                        format!("modifier {other:?} (alt|ctrl|meta|shift)"),
                    ))
                }
            };
        }
        let (vk, text) = key_info(key);
        let mut ev = json!({
            "key": key,
            "code": code_name,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
            "modifiers": mask,
        });
        match action {
            "down" | "press" => {
                if let Some(t) = text {
                    ev["text"] = json!(t);
                    ev["unmodifiedText"] = json!(t);
                    ev["type"] = json!("keyDown");
                } else {
                    ev["type"] = json!("rawKeyDown");
                }
                self.call(
                    "Input.dispatchKeyEvent",
                    ev.clone(),
                    self.browser.call_timeout,
                )?;
                if action == "press" {
                    ev["type"] = json!("keyUp");
                    ev["text"] = json!("");
                    self.call("Input.dispatchKeyEvent", ev, self.browser.call_timeout)?;
                }
            }
            "up" => {
                ev["type"] = json!("keyUp");
                self.call("Input.dispatchKeyEvent", ev, self.browser.call_timeout)?;
            }
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("key action {other:?} (down|up|press)"),
                ))
            }
        }
        Ok(())
    }

    pub fn insert_text(&self, text: &str) -> Result<()> {
        self.call(
            "Input.insertText",
            json!({"text": text}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    pub fn set_focus(&self, focused: bool) -> Result<()> {
        if !focused {
            self.evaluate(
                "document.activeElement && document.activeElement.blur()",
                self.browser.call_timeout,
                false,
            )?;
        } else {
            self.call(
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
                self.browser.call_timeout,
            )?;
        }
        Ok(())
    }

    // --- Fetch interception ------------------------------------------------

    pub fn fulfill(
        &self,
        request_id: &str,
        body: &[u8],
        status: u16,
        mime: &str,
        headers: Value,
    ) -> Result<()> {
        let mut hdrs = vec![json!({"name": "content-type", "value": mime})];
        if let Some(obj) = headers.as_object() {
            for (k, v) in obj {
                if let Some(v) = v.as_str() {
                    hdrs.push(json!({"name": k, "value": v}));
                }
            }
        }
        self.call(
            "Fetch.fulfillRequest",
            json!({
                "requestId": request_id,
                "responseCode": status,
                "responseHeaders": hdrs,
                "body": base64_encode(body),
            }),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    pub fn continue_request(&self, request_id: &str) -> Result<()> {
        self.call(
            "Fetch.continueRequest",
            json!({"requestId": request_id}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    pub fn fail_request(&self, request_id: &str, reason: &str) -> Result<()> {
        let normalized = match reason.trim_start_matches("net::") {
            "ERR_ABORTED" => "Aborted",
            "ERR_TIMED_OUT" => "TimedOut",
            "ERR_ACCESS_DENIED" => "AccessDenied",
            "ERR_CONNECTION_CLOSED" => "ConnectionClosed",
            "ERR_CONNECTION_RESET" => "ConnectionReset",
            "ERR_CONNECTION_REFUSED" => "ConnectionRefused",
            "ERR_CONNECTION_ABORTED" => "ConnectionAborted",
            "ERR_CONNECTION_FAILED" => "ConnectionFailed",
            "ERR_NAME_NOT_RESOLVED" => "NameNotResolved",
            "ERR_INTERNET_DISCONNECTED" => "InternetDisconnected",
            "ERR_ADDRESS_UNREACHABLE" => "AddressUnreachable",
            "ERR_BLOCKED_BY_CLIENT" => "BlockedByClient",
            "ERR_BLOCKED_BY_RESPONSE" => "BlockedByResponse",
            other => other,
        };
        let error_reason = if [
            "Failed",
            "Aborted",
            "TimedOut",
            "AccessDenied",
            "ConnectionClosed",
            "ConnectionReset",
            "ConnectionRefused",
            "ConnectionAborted",
            "ConnectionFailed",
            "NameNotResolved",
            "InternetDisconnected",
            "AddressUnreachable",
            "BlockedByClient",
            "BlockedByResponse",
        ]
        .contains(&normalized)
        {
            normalized
        } else {
            "Failed"
        };
        self.call(
            "Fetch.failRequest",
            json!({"requestId": request_id, "errorReason": error_reason}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    // --- event pump --------------------------------------------------------

    /// Drain the view's DevTools event queue once (blocking up to `wait`).
    /// Returns the derived events; navigation state is advanced here because
    /// this is the only consumer of the queue.
    pub fn pump_once(&self, wait: Duration) -> Vec<ViewEvent> {
        let mut out = self.flush_pending_popups();
        let first = match self.events.wait_for(|_| true, wait) {
            Some(ev) => ev,
            None => {
                out.extend(self.flush_pending_popups());
                return out;
            }
        };
        let mut batch = vec![first];
        // Coalesce everything already queued so a burst of asset pauses does
        // not cost a thread wake-up each.
        batch.extend(self.events.drain_matching(|_| true));
        for ev in batch {
            if let Some(derived) = self.handle_event(ev) {
                out.push(derived);
            }
        }
        out.extend(self.flush_pending_popups());
        out
    }

    fn flush_pending_popups(&self) -> Vec<ViewEvent> {
        self.popups
            .lock()
            .expect("popups")
            .flush(Instant::now())
    }

    fn complete_loader_event(&self, loader_id: &str) -> Option<ViewEvent> {
        if !self.nav.loader_needs_completion(loader_id) {
            return None;
        }
        let _ = self.retry_pending_viewport();
        if self.nav.is_current_main_loader(loader_id) {
            if let Ok(res) = self.call(
                "Runtime.evaluate",
                json!({
                    "expression": "document.title",
                    "returnByValue": true,
                }),
                self.browser.call_timeout,
            ) {
                let title = res["result"]["value"].as_str().unwrap_or("");
                self.nav.record_loader_title(loader_id, title);
            }
        }
        let (url, title) = self.nav.complete_loader(loader_id, false, false)?;
        Some(ViewEvent::NavigationFinished {
            url,
            title,
            can_go_back: false,
            can_go_forward: false,
        })
    }

    fn handle_event(&self, ev: Value) -> Option<ViewEvent> {
        let method = ev.get("method")?.as_str()?;
        let p = ev.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "__pipe_closed__" => None,
            "__acos_popup__" => {
                let target_id = p["targetId"].as_str().unwrap_or("").to_string();
                if target_id.is_empty() {
                    return None;
                }
                let opener = p["opener"].as_str().unwrap_or(&self.target_id);
                let info_url = p["url"].as_str().unwrap_or("").to_string();
                self.popups
                    .lock()
                    .expect("popups")
                    .on_popup_from(opener, target_id, info_url, Instant::now());
                None
            }
            "Page.windowOpen" => {
                let url = p["url"].as_str().unwrap_or("").to_string();
                let gesture = p["userGesture"].as_bool().unwrap_or(false);
                self.popups
                    .lock()
                    .expect("popups")
                    .on_window_open_from(&self.target_id, url, gesture, Instant::now());
                None
            }
            "__acos_download__" => Some(ViewEvent::DownloadBegin {
                url: p["url"].as_str().unwrap_or("").to_string(),
                suggested_filename: p["suggestedFilename"].as_str().unwrap_or("").to_string(),
            }),
            "Page.frameStartedNavigating" => {
                let frame_id = p["frameId"].as_str().unwrap_or("");
                let loader_id = p["loaderId"].as_str().unwrap_or("");
                let url = p["url"].as_str().unwrap_or("");
                let is_main = self
                    .main_frame
                    .lock()
                    .expect("main frame")
                    .as_deref()
                    .map_or(true, |id| id == frame_id);
                let navigation_type = p["navigationType"].as_str();
                self.nav
                    .started_navigating_with_type(loader_id, url, is_main, navigation_type);
                None
            }
            "Page.frameRequestedNavigation" => {
                let url = p["url"].as_str().unwrap_or("").to_string();
                let is_redirect = p["reason"].as_str() == Some("redirect");
                self.nav.bump_started(&url);
                Some(ViewEvent::NavigationRequested {
                    url: url.clone(),
                    is_redirect,
                })
            }
            "Page.frameNavigated" => {
                let frame = &p["frame"];
                let url = frame["url"].as_str().unwrap_or("").to_string();
                let loader_id = frame["loaderId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                let id = frame["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                if let Some(id) = &id {
                    self.frame_ids
                        .lock()
                        .expect("frame ids")
                        .insert(id.clone());
                }
                let parent = frame.get("parentId").and_then(Value::as_str);
                let mut committed = false;
                let main_navigated = if parent.is_none() {
                    let base = self.base_url.lock().expect("base url").clone();
                    let effective = if url.starts_with("data:") {
                        base.unwrap_or_else(|| url.clone())
                    } else {
                        self.base_url.lock().expect("base url").take();
                        url.clone()
                    };
                    *self.main_url.lock().expect("main url") = effective.clone();
                    *self.main_frame.lock().expect("main frame") = id.clone();
                    let mut urls = self.frame_urls.lock().expect("frame urls");
                    urls.clear();
                    if let Some(id) = &id {
                        urls.insert(id.clone(), effective.clone());
                    }
                    committed = match loader_id.as_deref() {
                        Some(loader_id) => self.nav.commit_main(loader_id, &effective),
                        None => true,
                    };
                    true
                } else {
                    if let Some(id) = &id {
                        self.frame_urls
                            .lock()
                            .expect("frame urls")
                            .insert(id.clone(), url.clone());
                    }
                    false
                };
                self.refresh_fetch_patterns();
                if main_navigated {
                    if url.starts_with("about:") && url != "about:blank" {
                        return None;
                    }
                    self.viewport_state.mark_pending();
                    if committed {
                        return Some(ViewEvent::NavigationCommitted { url });
                    }
                    return None;
                }
                None
            }
            "Page.navigatedWithinDocument" => {
                let frame_id = p["frameId"].as_str().unwrap_or("");
                let main = self.main_frame.lock().expect("main frame").clone();
                if main.as_deref().is_some_and(|id| id != frame_id) {
                    return None;
                }
                let url = p["url"].as_str().unwrap_or("").to_string();
                if url.is_empty() {
                    return None;
                }
                *self.main_url.lock().expect("main url") = url.clone();
                if let Some(id) = main {
                    self.frame_urls
                        .lock()
                        .expect("frame urls")
                        .insert(id, url.clone());
                }
                let (url, title) = self.nav.navigated_within_document(&url)?;
                Some(ViewEvent::NavigationFinished {
                    url,
                    title,
                    can_go_back: false,
                    can_go_forward: false,
                })
            }
            "Page.frameDetached" => {
                if let Some(id) = p["frameId"].as_str() {
                    self.frame_urls.lock().expect("frame urls").remove(id);
                }
                self.refresh_fetch_patterns();
                None
            }
            "Page.loadEventFired" => {
                let loader_id = self.nav.current_main_loader()?;
                self.complete_loader_event(&loader_id)
            }
            "Page.lifecycleEvent" => {
                if p["name"].as_str() != Some("load") {
                    return None;
                }
                let frame_id = p["frameId"].as_str().unwrap_or("");
                let main = self.main_frame.lock().expect("main frame").clone();
                if main.as_deref().is_some_and(|id| id != frame_id) {
                    return None;
                }
                let loader_id = p["loaderId"].as_str().unwrap_or("");
                if loader_id.is_empty() {
                    return None;
                }
                self.complete_loader_event(loader_id)
            }
            "Page.loadingFailed" => {
                let failed = p["errorText"].as_str().unwrap_or("load failed").to_string();
                let canceled = p["canceled"].as_bool().unwrap_or(false)
                    || failed.contains("ERR_ABORTED");
                if canceled {
                    return None;
                }
                let frame_id = p["frameId"].as_str().unwrap_or("");
                let main = self.main_frame.lock().expect("main frame").clone();
                if main.as_deref().is_some_and(|id| id != frame_id) {
                    return None;
                }
                let loader_id = p["loaderId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .or_else(|| self.nav.current_main_loader())
                    .unwrap_or_default();
                let url = self
                    .nav
                    .fail_loader(&loader_id, "NAVIGATION_FAILED", &failed)?;
                Some(ViewEvent::NavigationFailed {
                    url,
                    code: failed,
                    message: "Page.loadingFailed".to_string(),
                })
            }
            "Page.frameStoppedLoading" => None,
            "Page.screencastFrame" => {
                // See `set_viewport`: the stream exists to keep this target
                // producing frames, and an unacked frame stops it. The payload
                // is not used (frames come from `render`'s own `beginFrame`).
                if let Some(sid) = p["sessionId"].as_i64() {
                    let _ = self.call(
                        "Page.screencastFrameAck",
                        json!({"sessionId": sid}),
                        Duration::from_secs(5),
                    );
                }
                None
            }
            "Page.javascriptDialogOpening" => {
                // A modal dialog would wedge a headless page with no UI to show
                // it; auto-accept and record it as an invalidated render.
                let _ = self.call(
                    "Page.handleJavaScriptDialog",
                    json!({"accept": true, "promptText": ""}),
                    Duration::from_secs(5),
                );
                Some(ViewEvent::RenderInvalidated {
                    reason: "load".to_string(),
                })
            }
            "Runtime.bindingCalled" => {
                let name = p["name"].as_str().unwrap_or("").to_string();
                let payload = p["payload"].as_str().unwrap_or("").to_string();
                let execution_context_id = p["executionContextId"].as_i64();
                Some(ViewEvent::BindingCalled {
                    name,
                    payload,
                    execution_context_id,
                })
            }
            "Fetch.requestPaused" => {
                let url = p["request"]["url"].as_str().unwrap_or("").to_string();
                Some(ViewEvent::RequestPaused {
                    request_id: p["requestId"].as_str().unwrap_or("").to_string(),
                    is_asset: url.starts_with("file:///android_asset/")
                        || url.starts_with("content://"),
                    url,
                    method: p["request"]["method"].as_str().unwrap_or("GET").to_string(),
                    resource_type: p["resourceType"].as_str().unwrap_or("Other").to_string(),
                    frame_id: p["frameId"].as_str().unwrap_or("").to_string(),
                    headers: p["request"]["headers"].clone(),
                })
            }
            _ => None,
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let cdp = &self.browser.cdp;
        let _ = cdp.call(
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            None,
            Duration::from_secs(10),
        );
        self.nav_cv.notify_all();
    }
}

/// DOM key name → (windows virtual key code, printable text).
fn key_info(key: &str) -> (i64, Option<&'static str>) {
    match key {
        "Enter" => (13, Some("\r")),
        "Tab" => (9, Some("\t")),
        "Backspace" => (8, None),
        "Delete" => (46, None),
        "Escape" => (27, None),
        " " => (32, Some(" ")),
        "ArrowLeft" => (37, None),
        "ArrowUp" => (38, None),
        "ArrowRight" => (39, None),
        "ArrowDown" => (40, None),
        "Home" => (36, None),
        "End" => (35, None),
        "PageUp" => (33, None),
        "PageDown" => (34, None),
        k if k.chars().count() == 1 => {
            let c = k.chars().next().unwrap_or(' ');
            (c.to_ascii_uppercase() as i64, None)
        }
        _ => (0, None),
    }
}

pub(crate) fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

// --- base64 (no dependency: the wire uses it for asset bodies and frames) ----

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Clone, Copy, PartialEq)]
struct PageScaleLimits {
    min: f64,
    max: f64,
    scalable: bool,
}

impl Default for PageScaleLimits {
    fn default() -> Self {
        Self {
            min: 0.25,
            max: 5.0,
            scalable: true,
        }
    }
}

/// Parse a viewport meta content string into pinch scale limits: tokens are
/// split on commas, semicolons and whitespace, `key = value` spacing is joined,
/// each key is lowercased, and the result defaults to 0.25..=5.0 scalable.
fn parse_viewport_scale_limits(content: &str) -> PageScaleLimits {
    let mut limits = PageScaleLimits::default();
    let mut saw_min = false;
    let mut saw_max = false;
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in content.chars() {
        if ch == ',' || ch == ';' || ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    let mut clauses: Vec<String> = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let mut clause = tokens[index].clone();
        index += 1;
        if clause.ends_with('=') {
            if index < tokens.len() {
                clause.push_str(&tokens[index]);
                index += 1;
            }
        } else if index < tokens.len() && tokens[index] == "=" {
            index += 1;
            if index < tokens.len() {
                clause.push('=');
                clause.push_str(&tokens[index]);
                index += 1;
            }
        }
        clauses.push(clause);
    }
    for part in clauses {
        let mut kv = part.splitn(2, '=');
        let key = kv.next().unwrap_or("").trim().to_ascii_lowercase();
        let raw = kv.next().unwrap_or("").trim().to_ascii_lowercase();
        match key.as_str() {
            "user-scalable" => {
                let numeric_zero = raw.parse::<f64>().map(|v| v == 0.0).unwrap_or(false);
                if raw == "no" || raw == "0" || numeric_zero {
                    limits.scalable = false;
                }
            }
            "minimum-scale" => {
                if let Ok(v) = raw.parse::<f64>() {
                    if v.is_finite() && v > 0.0 {
                        limits.min = v;
                        saw_min = true;
                    }
                }
            }
            "maximum-scale" => {
                if let Ok(v) = raw.parse::<f64>() {
                    if v.is_finite() && v > 0.0 {
                        limits.max = v;
                        saw_max = true;
                    }
                }
            }
            _ => {}
        }
    }
    if limits.min > limits.max {
        if saw_min && !saw_max {
            limits.max = limits.min;
        } else {
            limits.min = limits.max;
        }
    }
    limits
}

fn zoomed_page_scale(
    current: f64,
    old_distance: f64,
    new_distance: f64,
    limits: PageScaleLimits,
) -> Option<f64> {
    if !(current.is_finite()
        && old_distance.is_finite()
        && new_distance.is_finite()
        && old_distance > 0.0
        && new_distance > 0.0
        && limits.scalable)
    {
        return None;
    }
    let next = (current * new_distance / old_distance).clamp(limits.min, limits.max);
    if (next - current).abs() > 0.0001 {
        Some(next)
    } else {
        None
    }
}

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The pixel size of a PNG, from its IHDR (bytes 16..24). A capture that is not
/// a PNG is `None`, never a guess.
fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Some((w, h))
}

pub(crate) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut rev = [255u8; 256];
    for (i, c) in B64.iter().enumerate() {
        rev[*c as usize] = i as u8;
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for quad in bytes.chunks(4) {
        let mut n = 0u32;
        let mut pad = 0;
        for (i, b) in quad.iter().enumerate() {
            let v = if *b == b'=' {
                pad += 1;
                0
            } else {
                let v = rev[*b as usize];
                if v == 255 {
                    return None;
                }
                v as u32
            };
            n |= v << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// A synthetic AX-facing helper used by the tests and by `ax::export`.
pub fn status_of(view: &View) -> Value {
    json!({
        "view": view.id,
        "targetId": view.target_id,
        "viewport": view.viewport(),
        "seq": view.seq.load(Ordering::SeqCst),
        "aliveMs": view.created.elapsed().as_millis() as u64,
    })
}

/// Accessibility export type re-exported so callers need one import.
pub type AxExport = (Vec<AxNode>, bool);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_update_during_apply_is_not_lost() {
        let w1 = Viewport::new(1080, 2400, 2.625).unwrap();
        let w2 = Viewport::new(720, 1280, 2.0).unwrap();
        let state = Arc::new(ViewportState::new(w1));
        let applied = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker_applied = Arc::clone(&applied);
        let handle = std::thread::spawn(move || {
            apply_pending_viewport_state(
                &worker_state,
                |vp| {
                    worker_applied.lock().unwrap().push(vp);
                    if vp == w1 {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                    }
                    Ok(())
                },
                |_| false,
            )
        });
        started_rx.recv().unwrap();
        state.set(w2);
        release_tx.send(()).unwrap();
        handle.join().unwrap().unwrap();
        assert!(state.is_pending(), "newer viewport must remain pending");
        apply_pending_viewport_state(
            &state,
            |vp| {
                applied.lock().unwrap().push(vp);
                Ok(())
            },
            |_| false,
        )
        .unwrap();
        assert_eq!(*applied.lock().unwrap(), vec![w1, w2]);
        assert!(!state.is_pending());
    }

    #[test]
    fn viewport_transient_retries_are_bounded() {
        let state = ViewportState::new(Viewport::new(1080, 2400, 2.625).unwrap());
        for attempt in 1..=MAX_VIEWPORT_RETRIES {
            let result = apply_pending_viewport_state(
                &state,
                |_| Err(Error::proto(code::TIMEOUT, "transient")),
                |_| true,
            );
            if attempt < MAX_VIEWPORT_RETRIES {
                assert!(result.is_ok(), "attempt {attempt}");
                assert!(state.is_pending());
            } else {
                let error = result.expect_err("retries must stop");
                assert_eq!(error.code(), code::FRAME_FAILED);
                assert!(error.to_string().contains("8 transient"), "{error}");
                assert!(state.is_pending());
            }
        }
    }

    #[test]
    fn trustworthy_and_restricting_urls_follow_chromium_rules() {
        assert!(is_trustworthy_url("https://example.test/"));
        assert!(is_trustworthy_url("http://localhost:8080/"));
        assert!(is_trustworthy_url("http://sub.localhost/"));
        assert!(is_trustworthy_url("http://127.0.0.1/"));
        assert!(is_trustworthy_url("http://127.0.0.2/"));
        assert!(is_trustworthy_url("http://[::1]:8080/"));
        assert!(!is_trustworthy_url("http://127.evil.com/"));
        assert!(!is_trustworthy_url("http://10.0.0.1/"));
        assert!(is_restricting_document("https://example.test/"));
        assert!(is_restricting_document("wss://example.test/"));
        assert!(!is_restricting_document("http://localhost/"));
        assert!(!is_restricting_document("http://127.0.0.1/"));
        assert!(!is_restricting_document("file:///data/page.html"));
    }

    #[test]
    fn mixed_content_blocking_uses_requesting_frame_and_mode() {
        let https = "https://example.test/";
        let lan = "http://192.0.2.10/x.js";
        assert!(mixed_content_blocked_by(1, lan, "Image", https, false));
        assert!(mixed_content_blocked_by(1, "http://192.0.2.10/frame", "Document", https, false));
        assert!(!mixed_content_blocked_by(1, "http://192.0.2.10/", "Document", https, true));
        assert!(mixed_content_blocked_by(
            1,
            lan,
            "Image",
            "https://iframe.test/",
            false
        ));
        assert!(!mixed_content_blocked_by(
            1,
            lan,
            "Image",
            "http://127.0.0.1/",
            false
        ));
        assert!(!mixed_content_blocked_by(
            1,
            "http://127.0.0.1/img",
            "Image",
            https,
            false
        ));
        assert!(mixed_content_blocked_by(
            1,
            "http://127.evil.com/x.js",
            "Script",
            https,
            false
        ));
        assert!(!mixed_content_blocked_by(2, lan, "Image", https, false));
        assert!(mixed_content_blocked_by(2, lan, "Script", https, false));
        assert!(!mixed_content_blocked_by(0, lan, "Script", https, false));
    }

    #[test]
    fn file_policy_enforces_per_view_file_access() {
        let star = json!({"Access-Control-Allow-Origin": "*"});
        let none = json!({});
        let page = "file:///data/user/0/app/files/page.html";
        let sibling = "file:///data/user/0/app/files/other.txt";
        let asset = "file:///android_asset/test.html";
        let res = "file:///android_res/raw/x.html";
        assert!(file_request_denied_by_policy(
            Some(false),
            Some(true),
            page,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            asset,
            "Document",
            true
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(true),
            res,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Stylesheet",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Font",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Media",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "EventSource",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "XHR",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Script",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(true),
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            None,
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            None,
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            None,
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(true),
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            asset,
            "Stylesheet",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            asset,
            "Script",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(false),
            Some(false),
            asset,
            "XHR",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(true),
            asset,
            "XHR",
            false
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            sibling,
            "Image",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "Image",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            sibling,
            "Script",
            false,
            &none
        ));
        assert!(file_response_denied_by_policy(
            Some(true),
            Some(false),
            sibling,
            "XHR",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(true),
            sibling,
            "XHR",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            asset,
            "Image",
            false,
            &star
        ));
        assert!(file_response_denied_by_policy(
            Some(true),
            None,
            asset,
            "XHR",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(true),
            asset,
            "XHR",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(false),
            Some(false),
            asset,
            "Stylesheet",
            false,
            &none
        ));
    }

    #[test]
    fn viewport_validation_is_structured() {
        assert!(Viewport::new(1080, 2400, 2.625).is_ok());
        assert_eq!(
            Viewport::new(0, 10, 1.0).unwrap_err().code(),
            code::INVALID_VIEWPORT
        );
        assert_eq!(
            Viewport::new(10, 10, f64::NAN).unwrap_err().code(),
            code::INVALID_VIEWPORT
        );
    }

    #[test]
    fn base64_round_trips_binary() {
        for n in 0..64usize {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            let enc = base64_encode(&data);
            assert_eq!(base64_decode(&enc).as_deref(), Some(&data[..]), "n={n}");
        }
        assert!(base64_decode("!!!!").is_none());
        assert!(base64_decode("abc").is_none());
    }

    #[test]
    fn popup_correlation_does_not_block_and_keeps_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("t1".into(), "https://example.test/".into(), now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        correlator.on_window_open("https://example.test/".into(), true, now);
        let events = correlator.flush(now + Duration::from_millis(1));
        assert_eq!(
            events,
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://example.test/".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );

        correlator.on_window_open("https://example.test/blank".into(), true, now);
        correlator.on_popup("t2".into(), "about:blank".into(), now);
        let immediate = correlator.flush(now + Duration::from_millis(1));
        assert_eq!(
            immediate,
            vec![ViewEvent::NewWindow {
                target_id: "t2".into(),
                url: "https://example.test/blank".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );

        correlator.on_popup("t3".into(), "https://slow.test/".into(), now);
        assert!(correlator
            .flush(now + Duration::from_millis(499))
            .is_empty());
        let expired = correlator.flush(now + Duration::from_millis(600));
        assert_eq!(
            expired,
            vec![ViewEvent::NewWindow {
                target_id: "t3".into(),
                url: "https://slow.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_correlation_pairs_heads_in_interleaved_four_event_order() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "https://a.test/".into(), now);
        correlator.on_window_open("https://a.test/".into(), true, now);
        correlator.on_popup("tb".into(), "https://b.test/".into(), now);
        correlator.on_window_open("https://b.test/".into(), false, now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![
                ViewEvent::NewWindow {
                    target_id: "ta".into(),
                    url: "https://a.test/".into(),
                    is_dialog: false,
                    is_user_gesture: true,
                },
                ViewEvent::NewWindow {
                    target_id: "tb".into(),
                    url: "https://b.test/".into(),
                    is_dialog: false,
                    is_user_gesture: false,
                },
            ]
        );
    }

    #[test]
    fn popup_correlation_matches_url_before_order() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_window_open("https://ad.test/landing".into(), true, now);
        correlator.on_window_open("https://app.test/real".into(), false, now);
        correlator.on_popup("t1".into(), "https://app.test/real".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://app.test/real".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        correlator.on_popup("t2".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t2".into(),
                url: "https://ad.test/landing".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );
    }

    #[test]
    fn popup_correlation_expires_orphan_open_and_late_open() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_window_open("https://ad.test/landing".into(), true, now);
        correlator.on_window_open("https://app.test/real".into(), false, now);
        correlator.on_popup("t1".into(), "https://app.test/real".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://app.test/real".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        assert!(correlator
            .flush(now + Duration::from_millis(600))
            .is_empty());

        let late = now + Duration::from_secs(1);
        correlator.on_popup("t2".into(), "https://late.test/".into(), late);
        assert_eq!(
            correlator.flush(late + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "t2".into(),
                url: "https://late.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        correlator.on_window_open("https://late.test/".into(), true, late + Duration::from_millis(550));
        correlator.on_window_open("https://next.test/".into(), false, late + Duration::from_millis(550));
        correlator.on_popup("t3".into(), "about:blank".into(), late + Duration::from_millis(550));
        assert_eq!(
            correlator.flush(late + Duration::from_millis(551)),
            vec![ViewEvent::NewWindow {
                target_id: "t3".into(),
                url: "https://next.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_concrete_target_waits_for_matching_open() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tx".into(), "https://x.test/".into(), now);
        correlator.on_window_open("https://y.test/".into(), false, now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        correlator.on_window_open("https://x.test/".into(), true, now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(2)),
            vec![ViewEvent::NewWindow {
                target_id: "tx".into(),
                url: "https://x.test/".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );
        assert!(correlator
            .flush(now + Duration::from_millis(600))
            .is_empty());
    }

    #[test]
    fn popup_correlation_delays_incompatible_target_until_deadline() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("old".into(), "https://old.test/".into(), now);
        correlator.on_window_open("https://new.test/".into(), true, now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        correlator.on_popup("new".into(), "https://new.test/".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(2)),
            vec![ViewEvent::NewWindow {
                target_id: "new".into(),
                url: "https://new.test/".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );
        assert_eq!(
            correlator.flush(now + Duration::from_millis(600)),
            vec![ViewEvent::NewWindow {
                target_id: "old".into(),
                url: "https://old.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_cancellation_retires_late_opens() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tc".into(), "about:blank".into(), now);
        correlator.cancel("tc", now);
        assert!(correlator.is_cancelled("tc"));
        correlator.on_window_open("https://closed.test/".into(), true, now);
        correlator.on_window_open("https://next.test/".into(), false, now);
        correlator.on_popup("tn".into(), "about:blank".into(), now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(501)),
            vec![ViewEvent::NewWindow {
                target_id: "tn".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );

        let mut concrete = PopupCorrelator::new();
        concrete.on_popup("tc".into(), "https://closed.test/".into(), now);
        concrete.cancel("tc", now);
        concrete.on_window_open("https://closed.test/".into(), true, now);
        concrete.on_window_open("https://next.test/".into(), false, now);
        concrete.on_popup("tn".into(), "about:blank".into(), now);
        assert_eq!(
            concrete.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "tn".into(),
                url: "https://next.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        concrete.on_popup("live".into(), "https://live.test/".into(), now);
        concrete.on_window_open("https://live.test/".into(), true, now);
        concrete.cancel("live", now);
        assert!(concrete
            .flush(now + Duration::from_secs(2))
            .is_empty());
    }

    #[test]
    fn popup_blank_expiry_does_not_transfer_late_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "ta".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        correlator.on_window_open("https://a.test/".into(), true, now + Duration::from_millis(550));
        correlator.on_window_open("https://b.test/".into(), false, now + Duration::from_millis(550));
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(550));
        assert!(correlator
            .flush(now + Duration::from_millis(551))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1051)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_blank_cancel_late_open_does_not_take_next_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        correlator.cancel("ta", now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        correlator.on_window_open("https://z.test/".into(), true, now + Duration::from_millis(50));
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(60));
        assert!(correlator
            .flush(now + Duration::from_millis(61))
            .is_empty());
        correlator.on_window_open("https://b.test/".into(), false, now + Duration::from_millis(70));
        assert!(correlator
            .flush(now + Duration::from_millis(71))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(561)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_blank_uncertain_withholds_next_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        correlator.cancel("ta", now);
        let later = now + Duration::from_millis(100);
        correlator.on_popup("tb".into(), "about:blank".into(), later);
        correlator.on_window_open("https://b.test/".into(), true, later + Duration::from_millis(10));
        assert!(correlator
            .flush(later + Duration::from_millis(11))
            .is_empty());
        assert_eq!(
            correlator.flush(later + Duration::from_millis(501)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_blank_expiry_late_open_does_not_take_next_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "ta".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        correlator.on_window_open("https://z.test/".into(), true, now + Duration::from_millis(550));
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(550));
        assert!(correlator
            .flush(now + Duration::from_millis(551))
            .is_empty());
        correlator.on_window_open("https://b.test/".into(), false, now + Duration::from_millis(560));
        assert!(correlator
            .flush(now + Duration::from_millis(561))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1051)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_uncertain_open_expiry_order_does_not_take_next_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        correlator.cancel("ta", now);
        correlator.on_window_open(
            "https://z.test/".into(),
            true,
            now + Duration::from_millis(450),
        );
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(510));
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            now + Duration::from_millis(520),
        );
        assert_eq!(
            correlator.flush(now + Duration::from_millis(521)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: "https://b.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_uncertain_open_reverse_order_does_not_take_next_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        correlator.cancel("ta", now);
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(50));
        correlator.on_window_open(
            "https://z.test/".into(),
            true,
            now + Duration::from_millis(60),
        );
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            now + Duration::from_millis(70),
        );
        assert!(correlator
            .flush(now + Duration::from_millis(71))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(551)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_stale_same_url_open_after_expiry_is_withheld() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("t1".into(), "https://retry.test/".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://retry.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        correlator.on_window_open("https://retry.test/".into(), true, now + Duration::from_millis(600));
        correlator.on_popup("t2".into(), "https://retry.test/".into(), now + Duration::from_millis(600));
        assert!(correlator
            .flush(now + Duration::from_millis(601))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1200)),
            vec![ViewEvent::NewWindow {
                target_id: "t2".into(),
                url: "https://retry.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_same_url_retry_after_expiry_window_keeps_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("t1".into(), "https://retry.test/".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://retry.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        let later = now + Duration::from_millis(1100);
        correlator.on_window_open("https://retry.test/".into(), true, later);
        correlator.on_popup("t2".into(), "https://retry.test/".into(), later);
        assert_eq!(
            correlator.flush(later + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t2".into(),
                url: "https://retry.test/".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );
    }

    #[test]
    fn popup_ambiguous_targets_withhold_gesture_for_every_member() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "https://same.test/".into(), now);
        correlator.on_popup("tb".into(), "https://same.test/".into(), now);
        correlator.on_window_open("https://same.test/".into(), true, now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "ta".into(),
                url: "https://same.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: "https://same.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_ambiguous_opens_withhold_gesture_for_last_survivor() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_window_open("https://same.test/".into(), false, now);
        correlator.on_window_open("https://same.test/".into(), true, now);
        correlator.on_popup("ta".into(), "https://same.test/".into(), now);
        correlator.on_popup("tb".into(), "https://same.test/".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![
                ViewEvent::NewWindow {
                    target_id: "ta".into(),
                    url: "https://same.test/".into(),
                    is_dialog: false,
                    is_user_gesture: false,
                },
                ViewEvent::NewWindow {
                    target_id: "tb".into(),
                    url: "https://same.test/".into(),
                    is_dialog: false,
                    is_user_gesture: false,
                },
            ]
        );
    }

    #[test]
    fn popup_stale_cancelled_open_does_not_grant_late_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "https://late.test/".into(), now);
        correlator.cancel("ta", now);
        correlator.on_window_open("https://late.test/".into(), true, now);
        correlator.on_popup("tb".into(), "https://late.test/".into(), now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: "https://late.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_ambiguous_blank_target_keeps_no_url() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_window_open("https://ad.test/landing".into(), true, now);
        correlator.on_window_open("https://app.test/real".into(), false, now);
        correlator.on_popup("t1".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        assert_eq!(correlator.take_opened_url("t1"), Some(String::new()));
    }

    #[test]
    fn popup_different_opener_never_pairs() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup_from("o1", "t1".into(), "https://same.test/".into(), now);
        correlator.on_window_open_from("o2", "https://same.test/".into(), true, now);
        assert!(correlator
            .flush(now + Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            correlator.flush(now + Duration::from_millis(600)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://same.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_cancelled_blank_withholds_next_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tc".into(), "about:blank".into(), now);
        correlator.cancel("tc", now);
        let later = now + Duration::from_millis(100);
        correlator.on_window_open("https://real.test/".into(), true, later);
        correlator.on_popup("tr".into(), "about:blank".into(), later);
        assert!(correlator
            .flush(later + Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            correlator.flush(later + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "tr".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_expired_blank_withholds_next_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tz".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "tz".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
        let later = now + Duration::from_millis(600);
        correlator.on_window_open("https://real.test/".into(), true, later);
        correlator.on_popup("tr".into(), "about:blank".into(), later);
        assert!(correlator
            .flush(later + Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            correlator.flush(later + Duration::from_millis(500)),
            vec![ViewEvent::NewWindow {
                target_id: "tr".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_ambiguous_open_withholds_gesture() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_window_open("https://same.test/".into(), true, now);
        correlator.on_window_open("https://same.test/".into(), true, now);
        correlator.on_popup("t1".into(), "https://same.test/".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::NewWindow {
                target_id: "t1".into(),
                url: "https://same.test/".into(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }

    #[test]
    fn popup_overflow_emits_eviction_for_oldest_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        for i in 0..17 {
            correlator.on_popup(
                format!("t{i}"),
                format!("https://popup{i}.test/"),
                now,
            );
        }
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
            vec![ViewEvent::PopupEvicted {
                target_id: "t0".into(),
            }]
        );
        let expired = correlator.flush(now + Duration::from_millis(600));
        assert_eq!(expired.len(), 16);
        assert!(expired.iter().all(|event| matches!(
            event,
            ViewEvent::NewWindow { is_user_gesture: false, .. }
        )));
        assert!(expired.iter().any(|event| matches!(
            event,
            ViewEvent::NewWindow { target_id, .. } if target_id == "t1"
        )));
    }

    #[test]
    fn zoom_setting_pair_is_validated_by_final_state_not_key_order() {
        assert_eq!(
            resolve_zoom_settings(false, true, Some(true), Some(false)),
            (Some(true), Some(false), true)
        );
        assert_eq!(
            resolve_zoom_settings(true, false, Some(false), Some(true)),
            (Some(false), Some(true), true)
        );
        assert_eq!(
            resolve_zoom_settings(false, true, Some(true), None),
            (None, None, false)
        );
        assert_eq!(
            resolve_zoom_settings(true, false, None, Some(true)),
            (None, None, false)
        );
        assert_eq!(
            resolve_zoom_settings(false, true, Some(true), Some(true)),
            (None, None, false)
        );
    }

    #[test]
    fn pinch_scale_zooms_in_out_clamps_and_rejects_bad_distances() {
        let defaults = PageScaleLimits::default();
        assert_eq!(zoomed_page_scale(1.0, 100.0, 200.0, defaults), Some(2.0));
        assert_eq!(zoomed_page_scale(2.0, 200.0, 100.0, defaults), Some(1.0));
        assert_eq!(
            zoomed_page_scale(1.0, 100.0, 1000.0, defaults),
            Some(5.0)
        );
        assert_eq!(
            zoomed_page_scale(1.0, 1000.0, 100.0, defaults),
            Some(0.25)
        );
        assert_eq!(zoomed_page_scale(1.0, 100.0, 100.0, defaults), None);
        assert_eq!(zoomed_page_scale(1.0, 0.0, 100.0, defaults), None);
        assert_eq!(
            zoomed_page_scale(f64::NAN, 100.0, 200.0, defaults),
            None
        );
    }

    #[test]
    fn viewport_meta_limits_clamp_pinch_scale() {
        let limits = parse_viewport_scale_limits(
            "width=device-width, initial-scale=1, maximum-scale=2",
        );
        assert_eq!(limits.min, 0.25);
        assert_eq!(limits.max, 2.0);
        assert!(limits.scalable);
        assert_eq!(zoomed_page_scale(1.0, 100.0, 800.0, limits), Some(2.0));
        assert_eq!(zoomed_page_scale(2.0, 100.0, 800.0, limits), None);

        let bounded =
            parse_viewport_scale_limits("minimum-scale=0.5; maximum-scale=1.5; user-scalable=yes");
        assert_eq!(bounded.min, 0.5);
        assert_eq!(bounded.max, 1.5);
        assert!(bounded.scalable);
        assert_eq!(
            zoomed_page_scale(1.0, 100.0, 50.0, bounded),
            Some(0.5)
        );
        assert_eq!(
            zoomed_page_scale(1.0, 100.0, 400.0, bounded),
            Some(1.5)
        );

        let locked = parse_viewport_scale_limits("width=device-width, user-scalable=no");
        assert!(!locked.scalable);
        assert_eq!(zoomed_page_scale(1.0, 100.0, 800.0, locked), None);

        let locked_zero = parse_viewport_scale_limits("user-scalable = 0");
        assert!(!locked_zero.scalable);
    }

    #[test]
    fn key_info_covers_text_and_named_keys() {
        assert_eq!(key_info("Enter"), (13, Some("\r")));
        assert_eq!(key_info("a").0, 'A' as i64);
        assert_eq!(key_info("F13").1, None);
    }

    #[test]
    fn superseded_navigation_wait_returns_only_its_own_result() {
        let nav = NavState::default();
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        let b = nav.register_waiter("https://b.test/");
        nav.started_navigating("L-b", "https://b.test/", true);
        assert!(nav.commit_main("L-b", "https://b.test/"));
        assert!(nav.complete_loader("L-a", false, false).is_none());
        assert!(matches!(
            nav.wait_load(a, Duration::from_millis(1)).expect("a"),
            WaitResult::Superseded
        ));
        assert!(matches!(
            nav.wait_load(b, Duration::from_millis(20)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        nav.record_loader_title("L-b", "B");
        let (url, title) = nav
            .complete_loader("L-b", false, false)
            .expect("complete B");
        assert_eq!(url, "https://b.test/");
        assert_eq!(title, "B");
        match nav.wait_load(b, Duration::from_millis(1)).expect("b") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://b.test/");
                assert_eq!(title, "B");
            }
            _ => panic!("expected B result"),
        }
    }

    #[test]
    fn navigation_failure_stays_with_its_own_waiter() {
        let nav = Arc::new(NavState::default());
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        nav.commit_main("L-a", "https://a.test/");
        let waiting = {
            let nav = Arc::clone(&nav);
            std::thread::spawn(move || nav.wait_load(a, Duration::from_millis(500)))
        };
        let b = nav.register_waiter("https://b.test/");
        nav.started_navigating("L-b", "https://b.test/", true);
        nav.commit_main("L-b", "https://b.test/");
        let url = nav
            .fail_loader("L-b", "NAVIGATION_FAILED", "net::ERR_FAILED")
            .expect("failure url");
        assert_eq!(url, "https://b.test/");
        let a_result = waiting.join().expect("join").expect("a wait");
        assert!(matches!(a_result, WaitResult::Superseded));
        match nav.wait_load(b, Duration::from_millis(1)).expect("b") {
            WaitResult::Failed { code: failure_code, message } => {
                assert_eq!(failure_code, "NAVIGATION_FAILED");
                assert!(message.contains("ERR_FAILED"));
            }
            _ => panic!("expected B failure"),
        }
    }

    #[test]
    fn explicit_navigation_reply_after_completion_returns_its_final_url() {
        for (loader, started, committed, expected) in [
            ("L-blank", "about:blank", "about:blank", "about:blank"),
            (
                "L-data",
                "data:text/html,hi",
                "data:text/html,hi",
                "data:text/html,hi",
            ),
            (
                "L-redirect",
                "https://a.test/",
                "https://b.test/",
                "https://b.test/",
            ),
        ] {
            let nav = NavState::default();
            let waiter = nav.register_waiter(expected);
            nav.started_navigating(loader, started, true);
            assert!(nav.commit_main(loader, committed));
            let completed = nav
                .complete_loader(loader, false, false)
                .expect("completion before reply");
            assert_eq!(completed.0, expected);
            nav.reply_received(waiter, Some(loader));
            match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
                WaitResult::Loaded { url, .. } => assert_eq!(url, expected),
                _ => panic!("expected loaded"),
            }
        }
    }

    #[test]
    fn same_document_fragment_reuses_last_loader_without_reply_id() {
        let nav = NavState::default();
        let first = nav.register_waiter("https://site.test/page");
        nav.started_navigating("L1", "https://site.test/page", true);
        assert!(nav.commit_main("L1", "https://site.test/page"));
        nav.record_loader_title("L1", "Page");
        assert!(nav.complete_loader("L1", false, false).is_some());
        match nav.wait_load(first, Duration::from_millis(20)).expect("first") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://site.test/page");
                assert_eq!(title, "Page");
            }
            _ => panic!("expected first page"),
        }
        let second = nav.register_waiter("https://site.test/page#frag");
        nav.reply_received(second, None);
        let (url, title) = nav
            .navigated_within_document("https://site.test/page#frag")
            .expect("same document completion");
        assert_eq!(url, "https://site.test/page#frag");
        assert_eq!(title, "Page");
        match nav.wait_load(second, Duration::from_millis(20)).expect("second") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://site.test/page#frag");
                assert_eq!(title, "Page");
            }
            _ => panic!("expected same document result"),
        }
    }

    #[test]
    fn no_id_reply_binds_committed_loader_completed_before_reply() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://a.test/");
        assert!(nav.commit_main("L-new", "https://a.test/"));
        assert!(nav.complete_loader("L-new", false, false).is_some());
        nav.reply_received(waiter, None);
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, .. } => assert_eq!(url, "https://a.test/"),
            _ => panic!("expected loaded"),
        }
    }

    #[test]
    fn no_id_reply_binds_loader_committed_after_reply_without_start() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://a.test/");
        nav.reply_received(waiter, None);
        assert!(nav.commit_main("L-new", "https://a.test/"));
        assert!(nav.complete_loader("L-new", false, false).is_some());
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, .. } => assert_eq!(url, "https://a.test/"),
            _ => panic!("expected loaded"),
        }
    }

    #[test]
    fn no_id_reply_closes_binding_against_later_start() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://requested.test/");
        nav.reply_received(waiter, None);
        nav.started_navigating("L-late", "https://late.test/", true);
        assert!(nav.commit_main("L-late", "https://late.test/"));
        assert!(nav.complete_loader("L-late", false, false).is_some());
        assert!(matches!(
            nav.wait_load(waiter, Duration::from_millis(10)),
            Err(e) if e.code() == code::TIMEOUT
        ));
    }

    #[test]
    fn replacement_without_waiter_supersedes_and_keeps_own_completion_url() {
        let nav = NavState::default();
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        nav.started_navigating("L-b", "https://b.test/", true);
        assert!(nav.commit_main("L-b", "https://b.test/"));
        let (url, _) = nav
            .complete_loader("L-b", false, false)
            .expect("complete B");
        assert_eq!(url, "https://b.test/");
        assert!(matches!(
            nav.wait_load(a, Duration::from_millis(1)).expect("a"),
            WaitResult::Superseded
        ));
        assert!(nav.complete_loader("L-a", false, false).is_none());
    }

    #[test]
    fn released_waiter_loader_ignores_late_commit() {
        let nav = NavState::default();
        let old = nav.register_waiter("https://old.test/");
        nav.started_navigating("L-old", "https://old.test/", true);
        nav.reply_received(old, Some("L-old"));
        nav.release_waiter(old);
        let new = nav.register_waiter("https://new.test/");
        nav.started_navigating("L-new", "https://new.test/", true);
        assert!(!nav.commit_main("L-old", "https://old.test/"));
        assert!(nav.commit_main("L-new", "https://new.test/"));
        assert!(nav.complete_loader("L-new", false, false).is_some());
        match nav.wait_load(new, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, .. } => assert_eq!(url, "https://new.test/"),
            _ => panic!("expected loaded"),
        }
    }

    #[test]
    fn completion_uses_loader_record_not_global_navigation_state() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        nav.record_loader_title("L-a", "Loader A");
        nav.bump_started("https://other.test/");
        let (url, title) = nav.complete_loader("L-a", false, false).expect("complete");
        assert_eq!(url, "https://a.test/");
        assert_eq!(title, "Loader A");
        nav.reply_received(waiter, Some("L-a"));
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://a.test/");
                assert_eq!(title, "Loader A");
            }
            _ => panic!("expected loaded"),
        }
    }

    #[test]
    fn superseded_waiter_retires_before_failure_or_timeout() {
        let nav = NavState::default();
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        assert!(nav
            .fail_loader("L-a", "NAVIGATION_FAILED", "net::ERR_FAILED")
            .is_some());
        let _b = nav.register_waiter("https://b.test/");
        assert!(matches!(
            nav.wait_load(a, Duration::from_millis(1)).expect("a"),
            WaitResult::Superseded
        ));
        let c = nav.register_waiter("https://c.test/");
        let d = nav.register_waiter("https://d.test/");
        nav.release_waiter(d);
        assert!(matches!(
            nav.wait_load(c, Duration::from_millis(0)),
            Ok(WaitResult::Superseded)
        ));
    }

    #[test]
    fn loader_table_stays_bounded_with_large_urls_and_subframes() {
        let nav = NavState::default();
        let big = format!("data:text/html;base64,{}", "A".repeat(32768));
        for i in 0..128 {
            let waiter = nav.register_waiter(&big);
            let main = format!("L-{i}");
            let sub = format!("S-{i}");
            nav.started_navigating(&main, &big, true);
            nav.started_navigating(&sub, &big, false);
            assert!(nav.commit_main(&main, &big));
            assert!(nav.complete_loader(&main, false, false).is_some());
            match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
                WaitResult::Loaded { url, .. } => assert_eq!(url, big),
                _ => panic!("expected loaded"),
            }
        }
        let g = nav.inner.lock().expect("nav");
        assert!(g.loaders.len() <= MAX_LOADER_HISTORY + 1);
        assert!(!g.loaders.keys().any(|id| id.starts_with("S-")));
        let bytes: usize = g
            .loaders
            .values()
            .map(|loader| {
                loader.url.len()
                    + loader
                        .committed_url
                        .as_ref()
                        .map_or(0, |url| url.len())
                    + loader
                        .finished
                        .as_ref()
                        .map_or(0, |(url, title)| url.len() + title.len())
                    + loader
                        .failure
                        .as_ref()
                        .map_or(0, |(code, message)| code.len() + message.len())
            })
            .sum();
        assert!(bytes <= 4 * big.len());
        let capacity: usize = g
            .loaders
            .values()
            .map(|loader| {
                loader.url.capacity()
                    + loader
                        .committed_url
                        .as_ref()
                        .map_or(0, |url| url.capacity())
                    + loader.title.capacity()
                    + loader
                        .finished
                        .as_ref()
                        .map_or(0, |(url, title)| url.capacity() + title.capacity())
                    + loader
                        .failure
                        .as_ref()
                        .map_or(0, |(code, message)| code.capacity() + message.capacity())
            })
            .sum::<usize>()
            + g.loader_order.iter().map(|id| id.capacity()).sum::<usize>()
            + g.last_url.capacity()
            + g.last_title.capacity();
        assert!(capacity < 64 * 1024, "capacity {capacity}");
    }

    #[test]
    fn stale_same_document_event_does_not_finish_pending_cross_document_load() {
        let nav = NavState::default();
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        nav.record_loader_title("L-a", "A");
        assert!(nav.complete_loader("L-a", false, false).is_some());
        assert!(matches!(
            nav.wait_load(a, Duration::from_millis(20)).expect("a"),
            WaitResult::Loaded { .. }
        ));
        let b = nav.register_waiter("https://b.test/");
        nav.started_navigating("L-b", "https://b.test/", true);
        let event = nav
            .navigated_within_document("https://a.test/#old")
            .expect("same-document event");
        assert_eq!(event.0, "https://a.test/#old");
        assert!(nav.loader_needs_completion("L-b"));
        assert!(matches!(
            nav.wait_load(b, Duration::from_millis(5)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        nav.reply_received(b, Some("L-b"));
        assert!(nav.commit_main("L-b", "https://b.test/"));
        nav.record_loader_title("L-b", "B");
        let (url, title) = nav.complete_loader("L-b", false, false).expect("complete B");
        assert_eq!(url, "https://b.test/");
        assert_eq!(title, "B");
        match nav.wait_load(b, Duration::from_millis(20)).expect("b") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://b.test/");
                assert_eq!(title, "B");
            }
            _ => panic!("expected B result"),
        }
    }

    #[test]
    fn same_document_event_during_cross_document_load_keeps_load_pending() {
        let nav = NavState::default();
        let b = nav.register_waiter("https://b.test/");
        nav.started_navigating("L-b", "https://b.test/", true);
        assert!(nav.commit_main("L-b", "https://b.test/"));
        nav.record_loader_title("L-b", "Loading");
        let event = nav
            .navigated_within_document("https://b.test/#early")
            .expect("same-document event");
        assert_eq!(event.0, "https://b.test/#early");
        assert_eq!(event.1, "Loading");
        assert!(nav.loader_needs_completion("L-b"));
        assert!(matches!(
            nav.wait_load(b, Duration::from_millis(5)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        nav.reply_received(b, Some("L-b"));
        let (url, title) = nav.complete_loader("L-b", false, false).expect("complete B");
        assert_eq!(url, "https://b.test/");
        assert_eq!(title, "Loading");
        match nav.wait_load(b, Duration::from_millis(20)).expect("b") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://b.test/");
                assert_eq!(title, "Loading");
            }
            _ => panic!("expected B result"),
        }
    }

    #[test]
    fn first_matching_same_document_event_wins_before_no_id_reply() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://site.test/page#requested");
        let (url, _) = nav
            .navigated_within_document("https://site.test/page#requested")
            .expect("first event");
        assert_eq!(url, "https://site.test/page#requested");
        let (second_url, _) = nav
            .navigated_within_document("https://site.test/page#script")
            .expect("second event");
        assert_eq!(second_url, "https://site.test/page#script");
        assert!(nav.inner.lock().expect("nav").loaders.is_empty());
        nav.reply_received(waiter, None);
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, .. } => {
                assert_eq!(url, "https://site.test/page#requested");
            }
            _ => panic!("expected requested fragment"),
        }
    }

    #[test]
    fn same_document_event_does_not_clear_failure() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        assert!(nav
            .fail_loader("L-a", "NAVIGATION_FAILED", "net::ERR_FAILED")
            .is_some());
        let event = nav
            .navigated_within_document("https://a.test/#frag")
            .expect("same-document event");
        assert_eq!(event.0, "https://a.test/#frag");
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Failed { code: failure_code, .. } => {
                assert_eq!(failure_code, "NAVIGATION_FAILED");
            }
            _ => panic!("expected failure"),
        }
    }

    #[test]
    fn closed_no_id_waiter_does_not_claim_unrelated_commit_completion() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://requested.test/");
        nav.reply_received(waiter, None);
        assert!(nav.commit_main("L-x", "https://unrelated.test/"));
        assert!(nav.complete_loader("L-x", false, false).is_some());
        assert!(matches!(
            nav.wait_load(waiter, Duration::from_millis(10)),
            Err(e) if e.code() == code::TIMEOUT
        ));
    }

    #[test]
    fn closed_no_id_waiter_does_not_claim_unrelated_commit_failure() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://requested.test/");
        nav.reply_received(waiter, None);
        assert!(nav.commit_main("L-x", "https://unrelated.test/"));
        assert!(nav
            .fail_loader("L-x", "NAVIGATION_FAILED", "net::ERR_FAILED")
            .is_some());
        assert!(matches!(
            nav.wait_load(waiter, Duration::from_millis(10)),
            Err(e) if e.code() == code::TIMEOUT
        ));
    }

    #[test]
    fn pa_same_document_event_during_reply_completed_load_keeps_loader_pending() {
        let nav = NavState::default();
        let waiter = nav.register_waiter("https://spa.test/");
        nav.started_navigating("LX", "https://spa.test/", true);
        nav.reply_received(waiter, Some("LX"));
        assert!(nav.commit_main("LX", "https://spa.test/"));
        nav.record_loader_title("LX", "SPA");
        let event = nav
            .navigated_within_document("https://spa.test/#/home")
            .expect("same-document event");
        assert_eq!(event.0, "https://spa.test/#/home");
        assert_eq!(event.1, "SPA");
        assert!(nav.loader_needs_completion("LX"));
        assert!(matches!(
            nav.wait_load(waiter, Duration::from_millis(5)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        let (url, title) = nav.complete_loader("LX", false, false).expect("real load completion");
        assert_eq!(url, "https://spa.test/");
        assert_eq!(title, "SPA");
        match nav.wait_load(waiter, Duration::from_millis(20)).expect("wait") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://spa.test/");
                assert_eq!(title, "SPA");
            }
            _ => panic!("expected real load result"),
        }
    }

    #[test]
    fn pg_same_document_event_without_waiter_keeps_loader_for_real_load() {
        let nav = NavState::default();
        nav.started_navigating("LY", "https://spa.test/", true);
        assert!(nav.commit_main("LY", "https://spa.test/"));
        let event = nav
            .navigated_within_document("https://spa.test/#/boot")
            .expect("same-document event");
        assert_eq!(event.0, "https://spa.test/#/boot");
        assert!(nav.loader_needs_completion("LY"));
        {
            let g = nav.inner.lock().expect("nav");
            assert_eq!(g.loaders.len(), 1);
            assert!(!g.loaders.keys().any(|id| id.starts_with("__same_document_")));
        }
        nav.record_loader_title("LY", "Real Title");
        let (url, title) = nav.complete_loader("LY", false, false).expect("real load completion");
        assert_eq!(url, "https://spa.test/");
        assert_eq!(title, "Real Title");
        assert_eq!(nav.snapshot()["title"], json!("Real Title"));
    }

    #[test]
    fn pb_current_page_same_document_event_does_not_complete_other_waiter() {
        let nav = NavState::default();
        let a = nav.register_waiter("https://a.test/");
        nav.started_navigating("L-a", "https://a.test/", true);
        assert!(nav.commit_main("L-a", "https://a.test/"));
        nav.record_loader_title("L-a", "A");
        assert!(nav.complete_loader("L-a", false, false).is_some());
        assert!(matches!(
            nav.wait_load(a, Duration::from_millis(20)).expect("a"),
            WaitResult::Loaded { .. }
        ));
        let b = nav.register_waiter("https://b.test/");
        let event = nav
            .navigated_within_document("https://a.test/#slide2")
            .expect("same-document event");
        assert_eq!(event.0, "https://a.test/#slide2");
        assert_eq!(event.1, "A");
        assert!(matches!(
            nav.wait_load(b, Duration::from_millis(5)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        nav.started_navigating("L-b", "https://b.test/", true);
        nav.reply_received(b, Some("L-b"));
        assert!(nav.commit_main("L-b", "https://b.test/"));
        nav.record_loader_title("L-b", "B");
        let (url, title) = nav.complete_loader("L-b", false, false).expect("complete B");
        assert_eq!(url, "https://b.test/");
        assert_eq!(title, "B");
        match nav.wait_load(b, Duration::from_millis(20)).expect("b") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://b.test/");
                assert_eq!(title, "B");
            }
            _ => panic!("expected B result"),
        }
    }

    #[test]
    fn pc_same_document_event_after_cross_document_start_keeps_load_pending() {
        let nav = NavState::default();
        let c = nav.register_waiter("https://c.test/");
        nav.started_navigating("L-c", "https://c.test/", true);
        let event = nav
            .navigated_within_document("https://a.test/#slide3")
            .expect("same-document event");
        assert_eq!(event.0, "https://a.test/#slide3");
        assert!(nav.loader_needs_completion("L-c"));
        assert!(matches!(
            nav.wait_load(c, Duration::from_millis(5)),
            Err(e) if e.code() == code::TIMEOUT
        ));
        nav.reply_received(c, Some("L-c"));
        assert!(nav.commit_main("L-c", "https://c.test/"));
        nav.record_loader_title("L-c", "C");
        let (url, title) = nav.complete_loader("L-c", false, false).expect("C completion");
        assert_eq!(url, "https://c.test/");
        assert_eq!(title, "C");
        match nav.wait_load(c, Duration::from_millis(20)).expect("c") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://c.test/");
                assert_eq!(title, "C");
            }
            _ => panic!("expected C result"),
        }
    }

    #[test]
    fn same_document_navigation_type_completes_waiter_without_touching_loader() {
        let nav = NavState::default();
        let first = nav.register_waiter("https://site.test/page");
        nav.started_navigating("L1", "https://site.test/page", true);
        assert!(nav.commit_main("L1", "https://site.test/page"));
        nav.record_loader_title("L1", "Page");
        assert!(nav.complete_loader("L1", false, false).is_some());
        assert!(matches!(
            nav.wait_load(first, Duration::from_millis(20)).expect("first"),
            WaitResult::Loaded { .. }
        ));
        let second = nav.register_waiter("https://site.test/page#frag");
        nav.started_navigating_with_type(
            "L1",
            "https://site.test/page#frag",
            true,
            Some("sameDocument"),
        );
        let event = nav
            .navigated_within_document("https://site.test/page#frag")
            .expect("same-document event");
        assert_eq!(event.0, "https://site.test/page#frag");
        assert_eq!(event.1, "Page");
        match nav.wait_load(second, Duration::from_millis(20)).expect("second") {
            WaitResult::Loaded { url, title } => {
                assert_eq!(url, "https://site.test/page#frag");
                assert_eq!(title, "Page");
            }
            _ => panic!("expected same document result"),
        }
    }

    #[test]
    fn cancelled_blank_uncertain_window_holds_earlier_blank_target() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("ta".into(), "about:blank".into(), now);
        correlator.cancel("ta", now);
        assert!(correlator.flush(now + Duration::from_millis(100)).is_empty());
        correlator.on_popup("tb".into(), "about:blank".into(), now + Duration::from_millis(100));
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            now + Duration::from_millis(110),
        );
        assert!(correlator.flush(now + Duration::from_millis(111)).is_empty());
        correlator.on_window_open(
            "https://c.test/".into(),
            true,
            now + Duration::from_millis(520),
        );
        correlator.on_popup("tc".into(), "about:blank".into(), now + Duration::from_millis(530));
        assert_eq!(
            correlator.flush(now + Duration::from_millis(531)),
            vec![ViewEvent::NewWindow {
                target_id: "tc".into(),
                url: "https://c.test/".into(),
                is_dialog: false,
                is_user_gesture: true,
            }]
        );
        assert_eq!(correlator.take_opened_url("tc"), Some("https://c.test/".into()));
        let late = correlator.flush(now + Duration::from_millis(1100));
        assert!(!late.iter().any(|event| matches!(
            event,
            ViewEvent::NewWindow { target_id, .. } if target_id == "tc"
        )));
        assert_eq!(
            late,
            vec![ViewEvent::NewWindow {
                target_id: "tb".into(),
                url: String::new(),
                is_dialog: false,
                is_user_gesture: false,
            }]
        );
    }
}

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
use crate::cdp::{CdpError, PendingReply, QueueItem};
use crate::fair::{Attempt, AttemptCtx, FramePriority};
use crate::wire::{code, FMT_PNG};

pub(crate) mod bridge;
pub mod page;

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
    java_script_can_open_windows_automatically: bool,
    popup_block_script: Option<String>,
    image_script: Option<String>,
    file_iframe_script: Option<String>,
    allow_file_access: Option<bool>,
    allow_file_access_from_file_urls: Option<bool>,
    allow_content_access: Option<bool>,
    allow_universal_access_from_file_urls: Option<bool>,
    media_playback_requires_user_gesture: bool,
    default_text_encoding_name: String,
    default_text_encoding_set: bool,
    minimum_font_size: i64,
    minimum_logical_font_size: i64,
    layout_algorithm: i64,
    need_initial_focus: bool,
    offscreen_pre_raster: bool,
    safe_browsing_enabled: Option<bool>,
    disabled_action_mode_menu_items: i64,
    accept_third_party_cookies: Option<bool>,
    network_enabled: bool,
    prefers_color_scheme_dark: bool,
    algorithmic_darkening_allowed: bool,
    force_dark: i64,
    dark_default_script: Option<String>,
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

fn host_of_url(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("").to_string()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    }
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

/// A request is third-party when its site (scheme plus registrable host)
/// differs from the document's site. IP addresses and single-label hosts use
/// the complete host.
fn url_site(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next()?.to_ascii_lowercase()
    } else {
        host_port.split(':').next().unwrap_or("").to_ascii_lowercase()
    };
    if host.is_empty() {
        return None;
    }
    let registrable = if host.parse::<std::net::Ipv4Addr>().is_ok()
        || host.parse::<std::net::Ipv6Addr>().is_ok()
    {
        host
    } else {
        let labels: Vec<&str> = host.split('.').collect();
        if labels.len() <= 2 {
            host
        } else {
            labels[labels.len() - 2..].join(".")
        }
    };
    Some((scheme.to_ascii_lowercase(), registrable))
}

fn is_android_res(url: &str) -> bool {
    url.starts_with("file:///android_res/")
}

fn is_script_read_resource(resource_type: &str) -> bool {
    matches!(resource_type, "XHR" | "Fetch" | "EventSource" | "Ping" | "Other")
}

fn contains_ascii_ci(haystack: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

pub(crate) fn mime_is_textual(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base.starts_with("text/")
        || matches!(
            base.as_str(),
            "application/xhtml+xml"
                | "application/xml"
                | "application/json"
                | "application/javascript"
                | "application/x-javascript"
                | "image/svg+xml"
        )
}

pub(crate) fn declares_document_charset(bytes: &[u8], mime: &str) -> bool {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
    {
        return true;
    }
    let lower = mime.to_ascii_lowercase();
    if !(lower.contains("html") || lower.contains("xml") || lower.contains("svg")) {
        return false;
    }
    let head = &bytes[..bytes.len().min(1024)];
    (contains_ascii_ci(head, "<meta") && contains_ascii_ci(head, "charset"))
        || (contains_ascii_ci(head, "<?xml") && contains_ascii_ci(head, "encoding"))
}

fn charset_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')))
    .then(|| trimmed.to_string())
}

fn header_value_for<'a>(headers: &'a [Value], name: &str) -> Option<&'a str> {
    headers.iter().find_map(|header| {
        header["name"]
            .as_str()
            .filter(|header_name| header_name.eq_ignore_ascii_case(name))
            .and_then(|_| header["value"].as_str())
    })
}

fn set_header(headers: &mut Vec<Value>, name: &str, value: String) -> bool {
    let mut changed = false;
    let mut seen = false;
    headers.retain(|header| {
        let matches = header["name"]
            .as_str()
            .is_some_and(|header_name| header_name.eq_ignore_ascii_case(name));
        if !matches {
            return true;
        }
        if !seen && header["value"].as_str() == Some(value.as_str()) {
            seen = true;
            changed = true;
            return true;
        }
        changed = true;
        false
    });
    if !seen {
        headers.push(json!({"name": name, "value": value}));
        changed = true;
    }
    changed
}

fn request_header_value<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params["request"]["headers"].as_object().and_then(|headers| {
        headers.iter().find_map(|(key, value)| {
            key.eq_ignore_ascii_case(name)
                .then(|| value.as_str())
                .flatten()
        })
    })
}

fn add_universal_cors_headers(headers: &mut Vec<Value>, params: &Value) -> bool {
    let origin = request_header_value(params, "origin");
    let mut changed = set_header(
        headers,
        "access-control-allow-origin",
        origin.unwrap_or("*").to_string(),
    );
    if origin.is_some() {
        changed |= set_header(
            headers,
            "access-control-allow-credentials",
            "true".to_string(),
        );
    }
    if params["request"]["method"].as_str() == Some("OPTIONS") {
        let methods = request_header_value(params, "access-control-request-method")
            .map(str::to_string)
            .unwrap_or_else(|| "*".to_string());
        changed |= set_header(headers, "access-control-allow-methods", methods);
        let wanted = request_header_value(params, "access-control-request-headers")
            .map(str::to_string)
            .unwrap_or_else(|| "*".to_string());
        changed |= set_header(headers, "access-control-allow-headers", wanted);
    }
    changed
}

fn response_body_prefix(body: &Value) -> Option<Vec<u8>> {
    let text = body["body"].as_str()?;
    if body["base64Encoded"].as_bool().unwrap_or(false) {
        let take = text.len().min(2048);
        let take = take - (take % 4);
        let decoded = base64_decode(&text[..take])?;
        Some(decoded.into_iter().take(1024).collect())
    } else {
        Some(text.as_bytes().iter().take(1024).copied().collect())
    }
}

fn file_request_denied_by_policy(
    allow_file_access: Option<bool>,
    from_file_urls: Option<bool>,
    allow_content_access: Option<bool>,
    universal: Option<bool>,
    url: &str,
    resource_type: &str,
    is_main_doc: bool,
) -> bool {
    if is_android_res(url) {
        return true;
    }
    if url.starts_with("content://") {
        return allow_content_access == Some(false);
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
        if universal == Some(true) {
            return false;
        }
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
    allow_content_access: Option<bool>,
    universal: Option<bool>,
    url: &str,
    resource_type: &str,
    is_main_doc: bool,
    headers: &Value,
) -> bool {
    if url.starts_with("content://") {
        return allow_content_access == Some(false);
    }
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
        if universal == Some(true) {
            return false;
        }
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
const AUTO_POPUP_BLOCK_SOURCE: &str = "(function(){if(window.__acos_auto_popup_orig)return;var o=window.open;window.__acos_auto_popup_orig=o;window.open=function(){try{if(!navigator.userActivation||!navigator.userActivation.isActive)return null;}catch(e){}return o.apply(window,arguments);};})();";
const AUTO_POPUP_RESTORE_SOURCE: &str = "(()=>{if(window.__acos_auto_popup_orig){try{window.open=window.__acos_auto_popup_orig;}catch(e){}try{delete window.__acos_auto_popup_orig;}catch(e){}}})();";

const IMAGE_CONTROL_TEMPLATE: &str = r#"
(() => {
  const mode = "__RAYDO_MODE__";
  if (window.__acosImagesSetMode) { window.__acosImagesSetMode(mode); return; }
  const ATTR = 'data-raydo-blocked-src';
  let currentMode = mode;
  let observer = null;
  const isNetwork = (src) => {
    try {
      const protocol = new URL(src, document.baseURI).protocol;
      return protocol === 'http:' || protocol === 'https:';
    } catch (e) { return false; }
  };
  const shouldBlock = (src) => {
    if (!src) return false;
    if (currentMode === 'block-all') return true;
    if (currentMode === 'block-network') return isNetwork(src);
    return false;
  };
  const stripImg = (img) => {
    if (!img || img.tagName !== 'IMG' || img.hasAttribute(ATTR)) return;
    const src = img.getAttribute('src');
    if (!src || !shouldBlock(src)) return;
    img.setAttribute(ATTR, src);
    img.removeAttribute('src');
  };
  const scan = (node) => {
    if (!node) return;
    if (node.nodeType === 1) {
      stripImg(node);
      if (node.querySelectorAll) for (const img of node.querySelectorAll('img')) stripImg(img);
    } else if ((node.nodeType === 9 || node.nodeType === 11) && node.querySelectorAll) {
      for (const img of node.querySelectorAll('img')) stripImg(img);
    }
  };
  const startObserver = () => {
    if (observer) return;
    observer = new MutationObserver((records) => {
      for (const record of records) {
        if (record.type === 'attributes') stripImg(record.target);
        else for (const node of record.addedNodes) scan(node);
      }
    });
    observer.observe(document, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['src'],
    });
  };
  const stopObserver = () => {
    if (observer) { observer.disconnect(); observer = null; }
  };
  const retry = () => {
    for (const img of Array.from(document.images || [])) {
      const saved = img.getAttribute(ATTR);
      if (saved !== null) {
        img.removeAttribute(ATTR);
        img.setAttribute('src', saved);
        continue;
      }
      const src = img.getAttribute('src');
      if (!src) continue;
      if (!img.complete || img.naturalWidth === 0) {
        img.removeAttribute('src');
        img.setAttribute('src', src);
      }
    }
  };
  window.__acosImagesSetMode = (next) => {
    const prev = currentMode;
    currentMode = next || 'allow';
    if (currentMode === 'allow') {
      stopObserver();
      if (prev !== 'allow') retry();
      return;
    }
    scan(document);
    startObserver();
  };
  window.__acosImagesSetMode(currentMode);
})();
"#;

const FILE_IFRAME_ACCESS_SOURCE: &str = r#"
(() => {
  if (location.protocol !== 'file:') return;
  if (window.__acosFileIframeCwDesc) return;
  const desc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'contentWindow');
  if (!desc || typeof desc.get !== 'function') return;
  window.__acosFileIframeCwDesc = desc;
  const origGet = desc.get;
  const makeLocation = (frame) => ({
    get href() { return frame.src || 'about:blank'; },
    set href(value) { frame.src = String(value); },
    get origin() {
      try { return new URL(frame.src || 'about:blank').origin; } catch (e) { return 'null'; }
    },
    get protocol() {
      try { return new URL(frame.src || 'about:blank').protocol; } catch (e) { return ':'; }
    },
    get host() {
      try { return new URL(frame.src || 'about:blank').host; } catch (e) { return ''; }
    },
    get hostname() {
      try { return new URL(frame.src || 'about:blank').hostname; } catch (e) { return ''; }
    },
    get port() {
      try { return new URL(frame.src || 'about:blank').port; } catch (e) { return ''; }
    },
    get pathname() {
      try { return new URL(frame.src || 'about:blank').pathname; } catch (e) { return ''; }
    },
    get search() {
      try { return new URL(frame.src || 'about:blank').search; } catch (e) { return ''; }
    },
    get hash() {
      try { return new URL(frame.src || 'about:blank').hash; } catch (e) { return ''; }
    },
    assign(value) { frame.src = String(value); },
    replace(value) { frame.src = String(value); },
    reload() {
      const src = frame.src;
      if (!src) return;
      frame.src = 'about:blank';
      frame.src = src;
    },
    toString() { return this.href; },
  });
  const proxyFor = (frame, target) => new Proxy(target, {
    get(obj, prop) {
      if (prop === 'location') return makeLocation(frame);
      if (prop === 'postMessage') {
        return typeof obj.postMessage === 'function' ? obj.postMessage.bind(obj) : function () {};
      }
      if (prop === Symbol.toStringTag) return 'Window';
      try {
        const value = Reflect.get(obj, prop, obj);
        return typeof value === 'function' ? value.bind(obj) : value;
      } catch (e) {
        return undefined;
      }
    },
    set(obj, prop, value) {
      if (prop === 'location') {
        frame.src = String(value && value.href ? value.href : value);
        return true;
      }
      try { obj[prop] = value; } catch (e) {}
      return true;
    },
  });
  try {
    Object.defineProperty(HTMLIFrameElement.prototype, 'contentWindow', {
      configurable: true,
      enumerable: desc.enumerable,
      get() {
        const real = origGet.call(this);
        if (!real) return real;
        return proxyFor(this, real);
      },
    });
  } catch (e) {
    delete window.__acosFileIframeCwDesc;
  }
})();
"#;

const FILE_IFRAME_ACCESS_UNDO_SOURCE: &str = "(()=>{const d=window.__acosFileIframeCwDesc;if(d){try{Object.defineProperty(HTMLIFrameElement.prototype,'contentWindow',d);}catch(e){}try{delete window.__acosFileIframeCwDesc;}catch(e){}}})();";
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

const DARK_DEFAULT_SOURCE: &str = r#"(function(){
  function add() {
    if (document.getElementById('raydo-dark-light-default')) return;
    var style = document.createElement('style');
    style.id = 'raydo-dark-light-default';
    var css = '@layer raydo-default{:where(html){color-scheme:__RAYDO_COLOR_SCHEME__}';
    if (location.href === 'about:blank' || location.href === 'about:srcdoc') {
      css += ':where(body){background-color:Canvas}';
    }
    css += '}';
    style.textContent = css;
    (document.head || document.documentElement).appendChild(style);
  }
  if (document.documentElement) {
    add();
  } else {
    new MutationObserver(function(records, observer) {
      if (document.documentElement) {
        add();
        observer.disconnect();
      }
    }).observe(document, {childList: true});
  }
})();"#;
const DARK_LIGHT_DEFAULT_UNDO: &str =
    "(()=>{const s=document.getElementById('raydo-dark-light-default');if(s)s.remove();})();";


/// Page and worker side of `CookieManager.setAcceptCookie(false)`.
///
/// The engine itself strips the `Cookie` header and disables `document.cookie`.
/// This script covers what DevTools cannot reach: it empties
/// `cookieStore`, and it refuses service workers, shared workers, nested workers
/// and speculation rules, whose requests no DevTools session can pause.
const COOKIES_OFF_SOURCE: &str = r#"
(() => {
  if ('__acosCookiesOn' in self) return;
  const undo = [];
  const refuse = (what) => {
    const text = `Raydo UNSUPPORTED: ${what} while CookieManager.setAcceptCookie(false) is active`;
    console.error(text);
    return new DOMException(text, 'NotSupportedError');
  };
  const swap = (owner, key, value) => {
    const old = owner && Object.getOwnPropertyDescriptor(owner, key);
    if (!old) return;
    Object.defineProperty(owner, key, { ...old, value });
    undo.push(() => Object.defineProperty(owner, key, old));
  };
  const store = self.CookieStore && CookieStore.prototype;
  const rejectWrite = async () => {
    throw new DOMException('An unknown error occurred while writing the cookie.', 'UnknownError');
  };
  swap(store, 'getAll', async () => []);
  swap(store, 'get', async () => null);
  swap(store, 'set', rejectWrite);
  swap(store, 'delete', rejectWrite);
  if (self.cookieStore) {
    const drop = (event) => event.stopImmediatePropagation();
    cookieStore.addEventListener('change', drop);
    undo.push(() => cookieStore.removeEventListener('change', drop));
  }
  swap(self, 'SharedWorker', function SharedWorker() { throw refuse('a shared worker'); });
  if (self.document) {
    const rules = (node) => node.localName === 'script' && /^\s*speculationrules\s*$/i.test(node.type);
    const observer = new MutationObserver((records) => {
      for (const record of records) for (const node of record.addedNodes) {
        if (node.nodeType !== 1) continue;
        for (const script of [node, ...node.querySelectorAll('script')]) {
          if (rules(script)) { script.remove(); refuse('speculation rules'); }
        }
      }
    });
    observer.observe(document, { childList: true, subtree: true });
    undo.push(() => observer.disconnect());
  } else {
    swap(self, 'Worker', function Worker() { throw refuse('a nested worker'); });
  }
  Object.defineProperty(self, '__acosCookiesOn', {
    configurable: true,
    value: () => { undo.forEach((step) => step()); delete self.__acosCookiesOn; },
  });
})();
"#;
const COOKIES_ON_SOURCE: &str = "self.__acosCookiesOn && self.__acosCookiesOn();";

/// Turn cookies off for the page behind one DevTools session. The engine then has
/// no `document.cookie`. The `Fetch` patterns that strip the `Cookie` header from
/// every request are set by the caller. `Network` stays on, because a WebSocket
/// handshake cannot be paused and its headers are checked after the fact.
fn engine_block_cookies(browser: &Browser, session: &str, blocked: bool) -> Result<()> {
    for (method, params) in [
        ("Network.enable", json!({})),
        (
            "Emulation.setDocumentCookieDisabled",
            json!({"disabled": blocked}),
        ),
    ] {
        browser
            .cdp
            .call(method, params, Some(session), browser.call_timeout)?;
    }
    Ok(())
}

/// The worker half of [`engine_block_cookies`]; a worker has no
/// `document.cookie`, and the page's `Fetch` patterns already cover its requests.
fn engine_block_worker(browser: &Browser, worker: &str) -> Result<()> {
    for (method, params) in [
        ("Network.enable", json!({})),
        ("Runtime.evaluate", json!({"expression": COOKIES_OFF_SOURCE})),
    ] {
        browser
            .cdp
            .call(method, params, Some(worker), browser.call_timeout)?;
    }
    Ok(())
}

fn carries_cookie(headers: &Value) -> bool {
    headers.as_object().is_some_and(|headers| {
        headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("cookie") && value.as_str().is_some_and(|v| !v.is_empty())
        })
    })
}

/// The `Cookie: ""` override makes the engine ignore the cookie store for this
/// request. An absent header does not: the engine would add the stored cookies.
fn headers_without_cookies(headers: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = headers
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("cookie"))
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    out.push(json!({"name": "Cookie", "value": ""}));
    out
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            cache_mode: -1,
            loads_images: true,
            block_network_image: false,
            block_network_loads: false,
            dom_storage_enabled: false,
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
            java_script_can_open_windows_automatically: true,
            popup_block_script: None,
            image_script: None,
            file_iframe_script: None,
            allow_file_access: None,
            allow_file_access_from_file_urls: None,
            allow_content_access: None,
            allow_universal_access_from_file_urls: None,
            media_playback_requires_user_gesture: true,
            default_text_encoding_name: "UTF-8".to_string(),
            default_text_encoding_set: false,
            minimum_font_size: 8,
            minimum_logical_font_size: 8,
            layout_algorithm: 2,
            need_initial_focus: true,
            offscreen_pre_raster: false,
            safe_browsing_enabled: None,
            disabled_action_mode_menu_items: 0,
            accept_third_party_cookies: None,
            network_enabled: false,
            prefers_color_scheme_dark: false,
            algorithmic_darkening_allowed: false,
            force_dark: 1,
            dark_default_script: None,
        }
    }
}

fn resolve_zoom_settings(
    _current_built_in: bool,
    _current_display: bool,
    built_in: Option<bool>,
    display: Option<bool>,
) -> (Option<bool>, Option<bool>, bool) {
    (built_in, display, true)
}

impl EngineSettings {
    fn image_mode(&self) -> &'static str {
        if !self.loads_images {
            "block-all"
        } else if self.block_network_image {
            "block-network"
        } else {
            "allow"
        }
    }

    fn file_iframe_access_allowed(&self) -> bool {
        self.allow_file_access_from_file_urls == Some(true)
            || self.allow_universal_access_from_file_urls == Some(true)
    }

    /// URLs the engine refuses itself. `blockNetworkLoads` is not one of them: the
    /// app may still answer such a request from `shouldInterceptRequest`, so the
    /// paused request is refused only after the app had its turn.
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
pub const HANG_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// The attempt's budget is gone, the engine has not answered yet.
    Late,
    /// The request failed (the engine said no, or the pipe is gone).
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavOutcome {
    Loaded { url: String, title: String },
    Failed { code: String, message: String },
    Aborted(String),
}

#[derive(Default)]
struct NavSlot {
    result: Mutex<Option<NavOutcome>>,
    cv: Condvar,
}

impl NavSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn settle(&self, outcome: NavOutcome) {
        let mut g = self.result.lock().expect("nav result");
        if g.is_none() {
            *g = Some(outcome);
            self.cv.notify_all();
        }
    }

    fn get(&self) -> Option<NavOutcome> {
        self.result.lock().expect("nav result").clone()
    }

    fn wait(&self, timeout: Duration) -> Option<NavOutcome> {
        let deadline = Instant::now() + timeout;
        let mut g = self.result.lock().expect("nav result");
        loop {
            if let Some(outcome) = g.clone() {
                return Some(outcome);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next, _) = self.cv.wait_timeout(g, left).expect("nav result wait");
            g = next;
        }
    }
}

struct NavCall {
    id: u64,
    slot: Arc<NavSlot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptState {
    Held(u64),
    Bound(u64),
    Renderer,
    Cancelled,
}

struct NavDocument {
    id: u64,
    loader_id: Option<String>,
    url: String,
    /// The engine's own URL for this document (never a `loadDataWithBaseURL`
    /// override), so consecutive same-document URLs compare like with like.
    engine_url: String,
    title: String,
    loaded: bool,
}

struct NavAttempt {
    loader_id: String,
    /// `NavInner::context_epoch` when the attempt started: an unchanged epoch at
    /// commit means the known main context still belongs to the old document.
    start_epoch: u64,
    frame_id: Option<String>,
    started_url: String,
    state: AttemptState,
    base_override: Option<String>,
    raw_commit_url: Option<String>,
    committed: bool,
    committed_applied: bool,
    error_page: bool,
    loaded_seen: bool,
    read_requested: bool,
    failure: Option<String>,
    failure_handled: bool,
    finished: bool,
}

struct ActiveCall {
    id: u64,
    cdp_id: u64,
    slot: Arc<NavSlot>,
    requested_url: String,
    base_override: Option<String>,
    origin_doc_id: Option<u64>,
    deadline: Instant,
    pending: Option<crate::cdp::PendingOrderedReply>,
    fence_seen: bool,
    ticket_released: bool,
    ticket_deferred: bool,
    reply_no_id: bool,
    reply_loader: Option<String>,
    /// The engine-normalized URL of this call's own `sameDocument` start.
    same_doc_start: Option<String>,
    same_doc_candidate: Option<String>,
    same_doc_read_token: Option<u64>,
}

enum ReadKind {
    Load { loader: String, doc_id: u64 },
    SameDocument { call_id: u64, url: String, doc_id: u64 },
}

struct ActiveRead {
    token: u64,
    context_id: i64,
    context_epoch: u64,
    kind: ReadKind,
}

struct NavRead {
    token: u64,
    context_id: i64,
}

struct MainCommitEffect {
    frame_id: Option<String>,
    url: String,
}

#[derive(Default)]
struct NavEffects {
    events: Vec<ViewEvent>,
    reads: Vec<NavRead>,
    main_commit: Option<MainCommitEffect>,
    doc_url: Option<String>,
    main_frame_id: Option<String>,
}

impl NavEffects {
    fn push_event(&mut self, event: ViewEvent) {
        self.events.push(event);
    }
}

struct NavInner {
    main_frame: Option<String>,
    document: Option<NavDocument>,
    attempt: Option<NavAttempt>,
    /// The committed attempt of `document`, set aside while a newer navigation
    /// is in flight and restored when that navigation never commits.
    live: Option<NavAttempt>,
    call: Option<ActiveCall>,
    next_call: u64,
    next_doc: u64,
    main_context: Option<i64>,
    context_epoch: u64,
    read: Option<ActiveRead>,
    next_read: u64,
    closed: bool,
    started_count: u64,
    finished_count: u64,
    last_error: Option<(String, String)>,
}

impl Default for NavInner {
    fn default() -> Self {
        Self {
            main_frame: None,
            document: None,
            attempt: None,
            live: None,
            call: None,
            next_call: 1,
            next_doc: 1,
            main_context: None,
            context_epoch: 0,
            read: None,
            next_read: 1,
            closed: false,
            started_count: 0,
            finished_count: 0,
            last_error: None,
        }
    }
}

fn same_loader(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && a == b
}

fn effective_url(raw: &str, base_override: Option<&str>) -> String {
    if raw.starts_with("data:") {
        if let Some(base) = base_override {
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    raw.to_string()
}

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn is_error_page_url(url: &str) -> bool {
    url.starts_with("chrome-error://")
}

fn is_abort_cdp_error(err: &CdpError) -> bool {
    match err {
        CdpError::Remote { message, .. } => {
            let lower = message.to_ascii_lowercase();
            lower.contains("inspected target navigated or closed")
                || lower.contains("err_aborted")
                || lower.contains("target closed")
                || lower.contains("session closed")
                || lower.contains("no session with given id")
        }
        _ => false,
    }
}

fn cdp_error_outcome(err: &CdpError, url: &str) -> NavOutcome {
    match err {
        CdpError::Remote { message, .. } => NavOutcome::Failed {
            code: code::NAVIGATION_FAILED.to_string(),
            message: format!("{url}: {message}"),
        },
        CdpError::PipeClosed => NavOutcome::Failed {
            code: code::ENGINE_CRASHED.to_string(),
            message: "devtools pipe is closed (engine exited)".to_string(),
        },
        CdpError::Timeout(..) => NavOutcome::Failed {
            code: code::TIMEOUT.to_string(),
            message: format!("navigation to {url} timed out"),
        },
        CdpError::Io(e) => NavOutcome::Failed {
            code: code::INTERNAL.to_string(),
            message: format!("{url}: navigation io: {e}"),
        },
    }
}

fn settle_active(inner: &mut NavInner, outcome: NavOutcome) {
    if let Some(call) = inner.call.take() {
        if let NavOutcome::Failed { code, message } = &outcome {
            inner.last_error = Some((code.clone(), message.clone()));
        }
        call.slot.settle(outcome);
    }
}

fn cancel_attempt(attempt: &mut NavAttempt) {
    attempt.state = AttemptState::Cancelled;
    attempt.frame_id = None;
    attempt.base_override = None;
    attempt.raw_commit_url = None;
    attempt.started_url = String::new();
    attempt.loaded_seen = false;
    attempt.read_requested = false;
    attempt.failure = None;
    attempt.failure_handled = true;
    attempt.finished = false;
}

fn new_attempt(
    loader_id: String,
    frame_id: Option<String>,
    started_url: String,
    state: AttemptState,
    start_epoch: u64,
) -> NavAttempt {
    NavAttempt {
        loader_id,
        start_epoch,
        frame_id,
        started_url,
        state,
        base_override: None,
        raw_commit_url: None,
        committed: false,
        committed_applied: false,
        error_page: false,
        loaded_seen: false,
        read_requested: false,
        failure: None,
        failure_handled: false,
        finished: false,
    }
}

fn attempted_url(attempt: &NavAttempt) -> String {
    if !attempt.started_url.is_empty() {
        effective_url(&attempt.started_url, attempt.base_override.as_deref())
    } else if let Some(raw) = attempt.raw_commit_url.as_deref() {
        effective_url(raw, attempt.base_override.as_deref())
    } else {
        "about:blank".to_string()
    }
}

fn invalidate_context(inner: &mut NavInner) {
    inner.main_context = None;
    inner.context_epoch = inner.context_epoch.wrapping_add(1);
}

/// Set the committed attempt of the current document aside before a newer
/// navigation takes `attempt`, leaving a tombstone for its late events. An
/// uncommitted attempt is not the document's, so the one already set aside stays.
fn stash_live_attempt(inner: &mut NavInner) {
    let Some(attempt) = inner.attempt.as_ref() else {
        return;
    };
    if !attempt.committed || matches!(attempt.state, AttemptState::Cancelled) {
        return;
    }
    let is_document = attempt.committed_applied
        && !attempt.error_page
        && attempt.failure.is_none()
        && !attempt.failure_handled;
    let mut tombstone = new_attempt(
        attempt.loader_id.clone(),
        None,
        String::new(),
        AttemptState::Cancelled,
        attempt.start_epoch,
    );
    tombstone.failure_handled = true;
    let previous = inner.attempt.replace(tombstone);
    inner.live = previous.filter(|_| is_document).map(|mut live| {
        live.state = AttemptState::Renderer;
        live.read_requested = false;
        live
    });
}

/// The newer navigation ended without a commit: the old document is still the
/// page, so its attempt is current again and any load it finished meanwhile is
/// reported now.
fn restore_live_attempt(inner: &mut NavInner, effects: &mut NavEffects) {
    let Some(live) = inner.live.take() else {
        return;
    };
    let is_document = inner
        .document
        .as_ref()
        .and_then(|doc| doc.loader_id.as_deref())
        .is_some_and(|loader| same_loader(loader, &live.loader_id));
    if is_document {
        flush_attempt(inner, live, effects);
    }
}

fn record_commit_evidence(
    attempt: &mut NavAttempt,
    raw_url: &str,
    frame_id: Option<String>,
    loader_id: &str,
) {
    attempt.raw_commit_url = Some(raw_url.to_string());
    attempt.committed = true;
    if attempt.frame_id.is_none() {
        attempt.frame_id = frame_id;
    }
    if !loader_id.is_empty() {
        attempt.loader_id = loader_id.to_string();
    }
    attempt.error_page = is_error_page_url(raw_url);
}

fn apply_commit_effect(inner: &mut NavInner, attempt: &mut NavAttempt, effects: &mut NavEffects) {
    let Some(raw) = attempt.raw_commit_url.clone() else {
        return;
    };
    attempt.error_page = is_error_page_url(&raw);
    if attempt.error_page {
        return;
    }
    let effective = effective_url(&raw, attempt.base_override.as_deref());
    if attempt.committed_applied {
        if let Some(doc) = inner.document.as_mut() {
            if doc.loader_id.as_deref() == Some(attempt.loader_id.as_str()) {
                doc.url = effective.clone();
                doc.engine_url = raw;
            }
        }
        effects.doc_url = Some(effective);
        return;
    }
    inner.live = None;
    if inner.context_epoch == attempt.start_epoch {
        invalidate_context(inner);
    }
    let doc_id = inner.next_doc;
    inner.next_doc += 1;
    let frame = attempt.frame_id.clone();
    let loader = if attempt.loader_id.is_empty() {
        None
    } else {
        Some(attempt.loader_id.clone())
    };
    inner.document = Some(NavDocument {
        id: doc_id,
        loader_id: loader.clone(),
        url: effective.clone(),
        engine_url: raw,
        title: String::new(),
        loaded: false,
    });
    attempt.committed_applied = true;
    effects.main_commit = Some(MainCommitEffect {
        frame_id: frame,
        url: effective.clone(),
    });
    effects.doc_url = Some(effective.clone());
    if !(effective.starts_with("about:") && effective != "about:blank") {
        effects.push_event(ViewEvent::NavigationCommitted { url: effective });
    }
}

fn cancel_attempt_for_call(inner: &mut NavInner, call_id: u64) {
    if let Some(attempt) = inner.attempt.as_mut() {
        if matches!(
            attempt.state,
            AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
        ) {
            cancel_attempt(attempt);
        }
    }
}

fn bound_to_call(inner: &NavInner, attempt: &NavAttempt) -> bool {
    match attempt.state {
        AttemptState::Bound(call_id) if !attempt.finished => inner.call.as_ref().is_some_and(|c| {
            c.id == call_id
                && c.slot.get().is_none()
                && c.reply_loader.as_deref() == Some(attempt.loader_id.as_str())
        }),
        _ => false,
    }
}

fn read_belongs_to_call(inner: &NavInner, call_id: u64) -> bool {
    match inner.read.as_ref().map(|read| &read.kind) {
        Some(ReadKind::SameDocument { call_id: cid, .. }) => *cid == call_id,
        Some(ReadKind::Load { loader, .. }) => inner.attempt.as_ref().is_some_and(|attempt| {
            matches!(
                attempt.state,
                AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
            ) && same_loader(&attempt.loader_id, loader)
        }),
        None => false,
    }
}

fn clear_read_for_call(inner: &mut NavInner, call_id: u64) {
    if read_belongs_to_call(inner, call_id) {
        inner.read = None;
    }
}

fn retire_no_id(inner: &mut NavInner, call_id: u64, reason: &str, effects: &mut NavEffects) {
    clear_read_for_call(inner, call_id);
    cancel_attempt_for_call(inner, call_id);
    settle_active(inner, NavOutcome::Aborted(reason.to_string()));
    restore_live_attempt(inner, effects);
}

fn fail_attempt_for_caller(inner: &mut NavInner, attempt: &mut NavAttempt, message: String) {
    let url = attempted_url(attempt);
    attempt.failure_handled = true;
    settle_active(
        inner,
        NavOutcome::Failed {
            code: code::NAVIGATION_FAILED.to_string(),
            message: format!("{url}: {message}"),
        },
    );
    cancel_attempt(attempt);
}

fn fail_attempt_unprompted(
    inner: &mut NavInner,
    attempt: &mut NavAttempt,
    effects: &mut NavEffects,
    message: String,
) {
    let url = attempted_url(attempt);
    cancel_attempt(attempt);
    inner.last_error = Some((
        code::NAVIGATION_FAILED.to_string(),
        format!("{url}: {message}"),
    ));
    effects.push_event(ViewEvent::NavigationFailed {
        url,
        code: code::NAVIGATION_FAILED.to_string(),
        message,
    });
}

fn fail_current_read_attempt(
    inner: &mut NavInner,
    loader: &str,
    message: String,
    effects: &mut NavEffects,
) {
    let matching = inner.attempt.as_ref().is_some_and(|attempt| {
        !attempt.finished && same_loader(&attempt.loader_id, loader)
    });
    if !matching {
        return;
    }
    let Some(mut attempt) = inner.attempt.take() else {
        return;
    };
    if matches!(attempt.state, AttemptState::Cancelled) {
        inner.attempt = Some(attempt);
        return;
    }
    if bound_to_call(inner, &attempt) {
        fail_attempt_for_caller(inner, &mut attempt, message);
    } else if attempt.state == AttemptState::Renderer {
        fail_attempt_unprompted(inner, &mut attempt, effects, message);
    } else {
        cancel_attempt(&mut attempt);
    }
    inner.attempt = Some(attempt);
}

fn flush_attempt(inner: &mut NavInner, mut attempt: NavAttempt, effects: &mut NavEffects) {
    if matches!(attempt.state, AttemptState::Held(_) | AttemptState::Cancelled) {
        inner.attempt = Some(attempt);
        return;
    }
    if attempt.finished || attempt.failure_handled {
        inner.attempt = Some(attempt);
        return;
    }
    if let Some(message) = attempt.failure.clone() {
        if bound_to_call(inner, &attempt) {
            fail_attempt_for_caller(inner, &mut attempt, message);
        } else {
            fail_attempt_unprompted(inner, &mut attempt, effects, message);
        }
        inner.attempt = Some(attempt);
        return;
    }
    if attempt.raw_commit_url.is_some() && !attempt.committed_applied && !attempt.error_page {
        apply_commit_effect(inner, &mut attempt, effects);
    }
    if attempt.error_page {
        inner.live = None;
        if attempt.loaded_seen {
            if bound_to_call(inner, &attempt) {
                fail_attempt_for_caller(inner, &mut attempt, "chrome-error".to_string());
            } else if attempt.state == AttemptState::Renderer {
                fail_attempt_unprompted(inner, &mut attempt, effects, "chrome-error".to_string());
            } else {
                cancel_attempt(&mut attempt);
            }
        }
        inner.attempt = Some(attempt);
        return;
    }
    if attempt.loaded_seen && attempt.committed_applied && !attempt.read_requested {
        let eligible = match attempt.state {
            AttemptState::Bound(_) => bound_to_call(inner, &attempt),
            AttemptState::Renderer => inner.call.is_none(),
            _ => false,
        };
        if eligible {
            if let Some(context_id) = inner.main_context {
                if inner.read.is_none() {
                    let token = inner.next_read;
                    inner.next_read += 1;
                    let doc_id = inner.document.as_ref().map(|doc| doc.id).unwrap_or(0);
                    inner.read = Some(ActiveRead {
                        token,
                        context_id,
                        context_epoch: inner.context_epoch,
                        kind: ReadKind::Load {
                            loader: attempt.loader_id.clone(),
                            doc_id,
                        },
                    });
                    attempt.read_requested = true;
                    effects.reads.push(NavRead { token, context_id });
                }
            }
        }
    }
    inner.attempt = Some(attempt);
}

fn start_pending_reads(inner: &mut NavInner, effects: &mut NavEffects) {
    if inner.closed || inner.read.is_some() {
        return;
    }
    let Some(context_id) = inner.main_context else {
        return;
    };
    let epoch = inner.context_epoch;
    if let Some(call) = inner.call.as_ref() {
        let doc_id = inner.document.as_ref().map(|doc| doc.id);
        let has_live_attempt = inner
            .attempt
            .as_ref()
            .is_some_and(|attempt| !matches!(attempt.state, AttemptState::Cancelled));
        let ready = call.fence_seen
            && call.reply_no_id
            && call.reply_loader.is_none()
            && call.same_doc_start.is_some()
            && call.same_doc_read_token.is_none()
            && !has_live_attempt
            && call.origin_doc_id.is_some()
            && call.origin_doc_id == doc_id;
        if let Some(url) = call.same_doc_candidate.clone().filter(|_| ready) {
            let token = inner.next_read;
            inner.next_read += 1;
            let call_id = call.id;
            let doc = doc_id.expect("same-document document");
            if let Some(call) = inner.call.as_mut() {
                call.same_doc_read_token = Some(token);
            }
            inner.read = Some(ActiveRead {
                token,
                context_id,
                context_epoch: epoch,
                kind: ReadKind::SameDocument {
                    call_id,
                    url,
                    doc_id: doc,
                },
            });
            effects.reads.push(NavRead { token, context_id });
            return;
        }
    }
    let launch = match inner.attempt.as_ref() {
        Some(attempt)
            if attempt.loaded_seen
                && attempt.committed_applied
                && !attempt.error_page
                && !attempt.finished
                && !attempt.failure_handled
                && attempt.failure.is_none()
                && !attempt.read_requested =>
        {
            let doc_id = inner.document.as_ref().map(|doc| doc.id).unwrap_or(0);
            match attempt.state {
                AttemptState::Bound(_) if bound_to_call(inner, attempt) => {
                    Some((attempt.loader_id.clone(), doc_id))
                }
                AttemptState::Renderer if inner.call.is_none() => {
                    Some((attempt.loader_id.clone(), doc_id))
                }
                _ => None,
            }
        }
        _ => None,
    };
    if let Some((loader, doc_id)) = launch {
        let token = inner.next_read;
        inner.next_read += 1;
        if let Some(attempt) = inner.attempt.as_mut() {
            attempt.read_requested = true;
        }
        inner.read = Some(ActiveRead {
            token,
            context_id,
            context_epoch: epoch,
            kind: ReadKind::Load { loader, doc_id },
        });
        effects.reads.push(NavRead { token, context_id });
    }
}

fn settle_timeout(inner: &mut NavInner, call: &NavCall, now: Instant) -> NavOutcome {
    if let Some(outcome) = call.slot.get() {
        return outcome;
    }
    let Some(active) = inner.call.as_ref().filter(|c| c.id == call.id) else {
        let outcome = NavOutcome::Aborted("navigation retired".to_string());
        call.slot.settle(outcome.clone());
        return outcome;
    };
    let call_id = active.id;
    let bound = inner
        .attempt
        .as_ref()
        .is_some_and(|attempt| bound_to_call(inner, attempt));
    let outcome = if active.reply_no_id && !bound {
        NavOutcome::Aborted("no-loader reply closed without matching evidence".to_string())
    } else {
        NavOutcome::Failed {
            code: code::TIMEOUT.to_string(),
            message: format!(
                "navigation to {} did not finish before the deadline ({} ms overdue)",
                effective_url(&active.requested_url, active.base_override.as_deref()),
                now.saturating_duration_since(active.deadline).as_millis()
            ),
        }
    };
    let read_related = match inner.read.as_ref() {
        Some(read) => match &read.kind {
            ReadKind::SameDocument { call_id: cid, .. } => *cid == call_id,
            ReadKind::Load { loader, .. } => inner.attempt.as_ref().is_some_and(|attempt| {
                matches!(
                    attempt.state,
                    AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
                ) && same_loader(&attempt.loader_id, loader)
            }),
        },
        None => false,
    };
    if read_related {
        inner.read = None;
    }
    if let Some(attempt) = inner.attempt.as_mut() {
        if matches!(
            attempt.state,
            AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
        ) {
            cancel_attempt(attempt);
        }
    }
    if matches!(outcome, NavOutcome::Aborted(_)) {
        if let Some(live) = inner.live.take() {
            inner.attempt = Some(live);
        }
    }
    settle_active(inner, outcome.clone());
    outcome
}

/// Navigation bookkeeping shared with the pump thread. `load_url` waits on it,
/// the pump advances it; there is exactly one event consumer per view.
#[derive(Default)]
pub struct NavState {
    inner: Mutex<NavInner>,
    cv: Condvar,
    /// Orders the wire writes of an explicit load and of an override's stop.
    /// Taken before `inner` and never held while waiting for a reply.
    submit: Mutex<()>,
}

impl NavState {
    pub fn snapshot(&self) -> Value {
        let g = self.inner.lock().expect("nav");
        let (url, title) = g
            .document
            .as_ref()
            .map(|doc| (doc.url.clone(), doc.title.clone()))
            .unwrap_or_default();
        json!({
            "url": url,
            "title": title,
            "canGoBack": false,
            "canGoForward": false,
            "started": g.started_count,
            "finished": g.finished_count,
            "error": g.last_error.as_ref().map(|(c, m)| json!({"code": c, "message": m})),
        })
    }

    pub(crate) fn seed_frame(&self, frame_id: &str, loader_id: Option<&str>, url: &str) {
        let mut g = self.inner.lock().expect("nav");
        if g.main_frame.is_none() && !frame_id.is_empty() {
            g.main_frame = Some(frame_id.to_string());
        }
        if g.document.is_none() && !frame_id.is_empty() {
            let id = g.next_doc;
            g.next_doc += 1;
            g.document = Some(NavDocument {
                id,
                loader_id: loader_id.filter(|s| !s.is_empty()).map(str::to_string),
                url: url.to_string(),
                engine_url: url.to_string(),
                title: String::new(),
                loaded: false,
            });
        }
    }

    /// Retire a pending explicit call for `url` that a newer identical call is
    /// about to replace, so stopping its load is not reported as an engine
    /// abort. Returns whether there was one.
    fn supersede_same_url(&self, url: &str) -> bool {
        let mut g = self.inner.lock().expect("nav");
        let pending = g
            .call
            .as_ref()
            .is_some_and(|call| call.slot.get().is_none() && call.requested_url == url);
        if pending {
            settle_active(&mut g, NavOutcome::Aborted("superseded".to_string()));
            self.cv.notify_all();
        }
        pending
    }

    /// Whether an explicit load was sent and the engine has not answered it yet.
    fn explicit_load_unanswered(&self) -> bool {
        let g = self.inner.lock().expect("nav");
        g.call
            .as_ref()
            .is_some_and(|call| call.slot.get().is_none() && call.reply_loader.is_none())
    }

    fn explicit_navigation_matches(&self, url: &str) -> bool {
        let g = self.inner.lock().expect("nav");
        g.call.as_ref().is_some_and(|call| {
            call.slot.get().is_none()
                && without_fragment(&call.requested_url) == without_fragment(url)
        })
    }

    /// Submit the stop for an overridden link with `send`, unless an explicit
    /// load already replaces that link. No load can register or be sent between
    /// the check and `send`, so the stop never reaches a newer load.
    fn submit_override_stop<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        let _order = self.submit.lock().expect("nav submit");
        if self.explicit_load_unanswered() {
            return None;
        }
        Some(send())
    }

    /// Register an explicit load and write its command with `send` as one step
    /// against [`Self::submit_override_stop`]. A failed write settles the call.
    fn submit_call(
        &self,
        url: &str,
        base_override: Option<&str>,
        cdp_id: u64,
        deadline: Instant,
        ticket_deferred: bool,
        send: impl FnOnce() -> std::result::Result<crate::cdp::PendingOrderedReply, CdpError>,
    ) -> Result<NavCall> {
        let _order = self.submit.lock().expect("nav submit");
        let call = self
            .begin_call(url, base_override, cdp_id, deadline, ticket_deferred)
            .ok_or_else(|| Error::proto(code::NO_VIEW, "the view is closed"))?;
        match send() {
            Ok(reply) => self.attach_pending(call.id, reply),
            Err(err) => {
                self.fail_send(call.id, &err, url);
                return Err(err.into());
            }
        }
        Ok(call)
    }

    fn begin_call(
        &self,
        url: &str,
        base_override: Option<&str>,
        cdp_id: u64,
        deadline: Instant,
        ticket_deferred: bool,
    ) -> Option<NavCall> {
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return None;
        }
        if let Some(old) = g.call.take() {
            old.slot.settle(NavOutcome::Aborted("superseded".to_string()));
        }
        stash_live_attempt(&mut g);
        if let Some(attempt) = g.attempt.as_mut() {
            if !matches!(attempt.state, AttemptState::Cancelled) {
                cancel_attempt(attempt);
            }
        }
        g.read = None;
        g.last_error = None;
        let id = g.next_call;
        g.next_call += 1;
        let slot = NavSlot::new();
        let base = base_override.filter(|b| !b.is_empty()).map(str::to_string);
        let call = ActiveCall {
            id,
            cdp_id,
            slot: Arc::clone(&slot),
            requested_url: url.to_string(),
            base_override: base,
            origin_doc_id: g.document.as_ref().map(|doc| doc.id),
            deadline,
            pending: None,
            fence_seen: false,
            ticket_released: false,
            ticket_deferred,
            reply_no_id: false,
            reply_loader: None,
            same_doc_start: None,
            same_doc_candidate: None,
            same_doc_read_token: None,
        };
        g.call = Some(call);
        self.cv.notify_all();
        Some(NavCall { id, slot })
    }

    fn attach_pending(&self, call_id: u64, pending: crate::cdp::PendingOrderedReply) {
        let mut keep = Some(pending);
        let mut g = self.inner.lock().expect("nav");
        if let Some(call) = g.call.as_mut().filter(|call| call.id == call_id) {
            if call.slot.get().is_none() {
                call.pending = keep.take();
            }
        }
        drop(g);
        drop(keep);
    }

    fn fail_send(&self, call_id: u64, err: &CdpError, url: &str) {
        let mut g = self.inner.lock().expect("nav");
        if g.call.as_ref().is_some_and(|call| call.id == call_id) {
            let base = g
                .call
                .as_ref()
                .and_then(|call| call.base_override.clone());
            let display_url = effective_url(url, base.as_deref());
            cancel_attempt_for_call(&mut g, call_id);
            let outcome = if is_abort_cdp_error(err) {
                NavOutcome::Aborted(err.to_string())
            } else {
                cdp_error_outcome(err, &display_url)
            };
            settle_active(&mut g, outcome);
        }
        self.cv.notify_all();
    }

    fn wait_ticket_release(&self, call_id: u64, deadline: Instant) {
        let mut g = self.inner.lock().expect("nav");
        loop {
            if g.closed {
                return;
            }
            match g.call.as_ref() {
                Some(call) if call.id == call_id => {
                    if call.ticket_released {
                        return;
                    }
                }
                _ => return,
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            let (next, _) = self.cv.wait_timeout(g, left).expect("nav ticket wait");
            g = next;
        }
    }

    fn on_fence(&self, cdp_id: u64) -> NavEffects {
        let mut g = self.inner.lock().expect("nav");
        if let Some(call) = g.call.as_mut().filter(|call| call.cdp_id == cdp_id) {
            call.fence_seen = true;
        }
        self.cv.notify_all();
        NavEffects::default()
    }

    fn on_disconnect(&self) -> NavEffects {
        let mut g = self.inner.lock().expect("nav");
        if g.call.is_some() {
            g.read = None;
            if let Some(attempt) = g.attempt.as_mut() {
                if matches!(attempt.state, AttemptState::Held(_) | AttemptState::Bound(_)) {
                    cancel_attempt(attempt);
                }
            }
            settle_active(
                &mut g,
                NavOutcome::Failed {
                    code: code::ENGINE_CRASHED.to_string(),
                    message: "devtools pipe is closed (engine exited)".to_string(),
                },
            );
        }
        self.cv.notify_all();
        NavEffects::default()
    }

    fn close(&self) {
        let mut g = self.inner.lock().expect("nav");
        g.closed = true;
        g.read = None;
        g.attempt = None;
        g.live = None;
        g.document = None;
        g.last_error = None;
        settle_active(&mut g, NavOutcome::Aborted("view closed".to_string()));
        self.cv.notify_all();
    }

    fn timeout(&self, call: &NavCall, now: Instant) -> NavOutcome {
        let mut g = self.inner.lock().expect("nav");
        let outcome = settle_timeout(&mut g, call, now);
        self.cv.notify_all();
        outcome
    }

    /// Wait until no navigation call is pending on this view.
    ///
    /// `view.clearCache` uses this under its navigation ticket so a load that
    /// started before the clear finishes first and cannot repopulate the cache
    /// after the clear. A closed view or an expired deadline is an error, never
    /// a silent success.
    fn wait_pending_loads(&self, deadline: Instant) -> Result<()> {
        let mut g = self.inner.lock().expect("nav");
        loop {
            if g.closed {
                return Err(Error::proto(code::NO_VIEW, "the view is closed"));
            }
            if g.call.is_none() {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::proto(
                    code::TIMEOUT,
                    "timed out waiting for a pending load before cache clear",
                ));
            }
            let (next, _) = self
                .cv
                .wait_timeout(g, left.min(Duration::from_millis(50)))
                .expect("nav idle wait");
            g = next;
        }
    }

    fn pending_display_url(&self, cdp_id: u64) -> Option<String> {
        let g = self.inner.lock().expect("nav");
        let call = g.call.as_ref().filter(|call| call.cdp_id == cdp_id)?;
        Some(effective_url(
            &call.requested_url,
            call.base_override.as_deref(),
        ))
    }

    fn attempt_display_url(&self, frame_id: Option<&str>, loader_id: Option<&str>) -> Option<String> {
        let g = self.inner.lock().expect("nav");
        if let Some(frame) = frame_id.filter(|id| !id.is_empty()) {
            if g.main_frame
                .as_deref()
                .is_some_and(|main| main != frame)
            {
                return None;
            }
        }
        let attempt = g.attempt.as_ref()?;
        if let Some(loader) = loader_id.filter(|id| !id.is_empty()) {
            if attempt.loader_id != loader && !same_loader(&attempt.loader_id, loader) {
                return None;
            }
        }
        Some(attempted_url(attempt))
    }

    fn on_reply(
        &self,
        cdp_id: u64,
        outcome: std::result::Result<Value, CdpError>,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut drop_pending = None;
        {
            let mut g = self.inner.lock().expect("nav");
            if g.closed {
                return effects;
            }
            let call_id = match g.call.as_ref() {
                Some(call) if call.cdp_id == cdp_id && call.slot.get().is_none() => call.id,
                _ => return effects,
            };
            let requested_url = g
                .call
                .as_ref()
                .map(|call| call.requested_url.clone())
                .unwrap_or_default();
            let base = g.call.as_ref().and_then(|call| call.base_override.clone());
            let display_url = effective_url(&requested_url, base.as_deref());
            if let Some(call) = g.call.as_mut() {
                call.fence_seen = true;
                call.ticket_released = true;
                drop_pending = call.pending.take();
            }
            match outcome {
                Err(err) => {
                    clear_read_for_call(&mut g, call_id);
                    cancel_attempt_for_call(&mut g, call_id);
                    let outcome = if is_abort_cdp_error(&err) {
                        NavOutcome::Aborted(err.to_string())
                    } else {
                        cdp_error_outcome(&err, &display_url)
                    };
                    settle_active(&mut g, outcome);
                    restore_live_attempt(&mut g, &mut effects);
                }
                Ok(res) => {
                    if let Some(frame_id) = res
                        .get("frameId")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                    {
                        if g.main_frame.is_none() {
                            g.main_frame = Some(frame_id.to_string());
                            effects.main_frame_id = Some(frame_id.to_string());
                        }
                    }
                    let reply_frame = res
                        .get("frameId")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string);
                    let error_text = res
                        .get("errorText")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let loader = res
                        .get("loaderId")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string);
                    if let Some(err) = error_text {
                        clear_read_for_call(&mut g, call_id);
                        let matched_loader = loader.as_deref();
                        let mut failed_url = display_url.clone();
                        if let Some(attempt) = g.attempt.as_mut() {
                            let tied = matches!(
                                attempt.state,
                                AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
                            );
                            let loader_match = matched_loader.is_some_and(|id| {
                                same_loader(&attempt.loader_id, id)
                            });
                            if tied || loader_match {
                                if let Some(id) = matched_loader {
                                    attempt.loader_id = id.to_string();
                                }
                                if !attempt.started_url.is_empty() {
                                    failed_url =
                                        effective_url(&attempt.started_url, base.as_deref());
                                }
                                cancel_attempt(attempt);
                            }
                        }
                        let aborted = err.to_ascii_lowercase().contains("err_aborted");
                        if aborted {
                            settle_active(
                                &mut g,
                                NavOutcome::Aborted(format!("{display_url}: {err}")),
                            );
                            // Stock finishes a load the engine aborted (204,
                            // stopLoading) and stays silent for a download. No
                            // loader means no navigation ever started.
                            let is_download =
                                res.get("isDownload").and_then(Value::as_bool) == Some(true);
                            if loader.is_some() && !is_download {
                                effects.push_event(ViewEvent::NavigationFailed {
                                    url: failed_url,
                                    code: ERR_ABORTED.to_string(),
                                    message: err.clone(),
                                });
                            }
                        } else {
                            settle_active(
                                &mut g,
                                NavOutcome::Failed {
                                    code: code::NAVIGATION_FAILED.to_string(),
                                    message: format!("{display_url}: {err}"),
                                },
                            );
                        }
                        if !aborted && loader.is_some() {
                            // The engine commits its error page.
                            g.live = None;
                        }
                        if g.attempt.is_none() {
                            if let Some(loader_id) = loader {
                                let mut tombstone = new_attempt(
                                    loader_id,
                                    reply_frame,
                                    String::new(),
                                    AttemptState::Cancelled,
                                    g.context_epoch,
                                );
                                tombstone.failure_handled = true;
                                g.attempt = Some(tombstone);
                            }
                        }
                        restore_live_attempt(&mut g, &mut effects);
                    } else if let Some(loader_id) = loader {
                        clear_read_for_call(&mut g, call_id);
                        if let Some(call) = g.call.as_mut() {
                            call.reply_no_id = false;
                            call.reply_loader = Some(loader_id.clone());
                            call.same_doc_start = None;
                            call.same_doc_candidate = None;
                            call.same_doc_read_token = None;
                        }
                        let existing = g.attempt.take();
                        let mut bound_existing = false;
                        if let Some(mut attempt) = existing {
                            if !matches!(attempt.state, AttemptState::Cancelled)
                                && same_loader(&attempt.loader_id, &loader_id)
                            {
                                match attempt.state {
                                    AttemptState::Held(cid) if cid == call_id => {
                                        attempt.state = AttemptState::Bound(call_id);
                                        attempt.base_override = base.clone();
                                        if attempt.started_url.is_empty() {
                                            attempt.started_url = requested_url.clone();
                                        }
                                        flush_attempt(&mut g, attempt, &mut effects);
                                        bound_existing = true;
                                    }
                                    AttemptState::Bound(cid) if cid == call_id => {
                                        flush_attempt(&mut g, attempt, &mut effects);
                                        bound_existing = true;
                                    }
                                    AttemptState::Renderer => {
                                        attempt.state = AttemptState::Bound(call_id);
                                        attempt.base_override = base.clone();
                                        if attempt.started_url.is_empty() {
                                            attempt.started_url = requested_url.clone();
                                        }
                                        flush_attempt(&mut g, attempt, &mut effects);
                                        bound_existing = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        if !bound_existing {
                            g.read = None;
                            g.last_error = None;
                            let mut fresh = new_attempt(
                                loader_id,
                                reply_frame,
                                requested_url,
                                AttemptState::Bound(call_id),
                                g.context_epoch,
                            );
                            fresh.base_override = base;
                            g.started_count = g.started_count.wrapping_add(1);
                            flush_attempt(&mut g, fresh, &mut effects);
                        }
                    } else {
                        clear_read_for_call(&mut g, call_id);
                        cancel_attempt_for_call(&mut g, call_id);
                        if let Some(call) = g.call.as_mut() {
                            call.reply_no_id = true;
                        }
                        start_pending_reads(&mut g, &mut effects);
                    }
                }
            }
            self.cv.notify_all();
        }
        drop(drop_pending);
        effects
    }

    fn on_frame_started_navigating(
        &self,
        frame_id: &str,
        loader_id: &str,
        url: &str,
        navigation_type: &str,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if g.main_frame.as_deref() != Some(frame_id) {
            return effects;
        }
        match navigation_type {
            "historySameDocument" => {
                let retire = g.call.as_ref().is_some_and(|call| {
                    call.fence_seen && call.reply_no_id && call.same_doc_start.is_none()
                });
                if retire {
                    if let Some(call_id) = g.call.as_ref().map(|call| call.id) {
                        retire_no_id(&mut g, call_id, "unrelated start", &mut effects);
                    }
                    self.cv.notify_all();
                }
                return effects;
            }
            "sameDocument" => {
                let doc_id = g.document.as_ref().map(|doc| doc.id);
                let active_attempt = g
                    .attempt
                    .as_ref()
                    .is_some_and(|attempt| !matches!(attempt.state, AttemptState::Cancelled));
                let eligible = g.call.as_ref().is_some_and(|call| {
                    call.fence_seen
                        && call.reply_loader.is_none()
                        && !active_attempt
                        && call.origin_doc_id.is_some()
                        && call.origin_doc_id == doc_id
                        && (call.same_doc_start.is_none() || !call.reply_no_id)
                });
                if eligible {
                    // Only a browser-initiated fragment load has this typed
                    // start, so after the fence it is this call's own. Its URL is
                    // the engine's normalized form of the requested one.
                    if let Some(call) = g.call.as_mut() {
                        call.same_doc_start = Some(url.to_string());
                        call.same_doc_candidate = None;
                    }
                    start_pending_reads(&mut g, &mut effects);
                    self.cv.notify_all();
                    return effects;
                }
                let retire = g.call.as_ref().is_some_and(|call| {
                    call.fence_seen && call.reply_no_id && call.same_doc_start.is_none()
                });
                if retire {
                    if let Some(call_id) = g.call.as_ref().map(|call| call.id) {
                        retire_no_id(&mut g, call_id, "unrelated start", &mut effects);
                    }
                    self.cv.notify_all();
                }
                return effects;
            }
            "differentDocument" | "reload" | "historyDifferentDocument" => {}
            _ => return effects,
        }
        if let Some(call) = g.call.as_mut() {
            if call.fence_seen && !call.ticket_deferred {
                call.ticket_released = true;
            }
        }
        let loader = loader_id.to_string();
        if !loader.is_empty() {
            if let Some(attempt) = g.attempt.as_ref() {
                if same_loader(&attempt.loader_id, &loader) {
                    self.cv.notify_all();
                    return effects;
                }
            } else if g.document.as_ref().is_some_and(|doc| {
                doc.loader_id.as_deref() == Some(loader.as_str())
            }) {
                self.cv.notify_all();
                return effects;
            }
        }
        let mut abort_call = None;
        let mut next_state = AttemptState::Renderer;
        if let Some(call) = g.call.as_ref().filter(|call| call.fence_seen && call.slot.get().is_none()) {
            let call_id = call.id;
            let held_by_call = matches!(
                g.attempt.as_ref().map(|attempt| attempt.state),
                Some(AttemptState::Held(cid) | AttemptState::Bound(cid)) if cid == call_id
            );
            let bound_old = held_by_call
                || call
                    .reply_loader
                    .as_deref()
                    .is_some_and(|id| id != loader.as_str());
            let named_match = call.requested_url == url
                || call.reply_loader.as_deref() == Some(loader.as_str());
            if bound_old || call.reply_no_id {
                abort_call = Some(call_id);
            } else {
                if let Some(call) = g.call.as_mut() {
                    call.same_doc_start = None;
                    call.same_doc_candidate = None;
                    call.same_doc_read_token = None;
                }
                clear_read_for_call(&mut g, call_id);
                if named_match {
                    next_state = AttemptState::Held(call_id);
                }
            }
        }
        stash_live_attempt(&mut g);
        if let Some(call_id) = abort_call {
            if let Some(call) = g.call.as_mut() {
                call.same_doc_start = None;
                call.same_doc_candidate = None;
                call.same_doc_read_token = None;
            }
            if let Some(attempt) = g.attempt.as_mut() {
                if matches!(
                    attempt.state,
                    AttemptState::Held(cid) | AttemptState::Bound(cid) if cid == call_id
                ) {
                    cancel_attempt(attempt);
                }
            }
            clear_read_for_call(&mut g, call_id);
            settle_active(
                &mut g,
                NavOutcome::Aborted("navigation replaced".to_string()),
            );
        }
        // The old document stays the page until this navigation commits, so its
        // context stays known; `apply_commit_effect` drops it.
        g.read = None;
        g.last_error = None;
        g.started_count = g.started_count.wrapping_add(1);
        let epoch = g.context_epoch;
        g.attempt = Some(new_attempt(
            loader,
            Some(frame_id.to_string()),
            url.to_string(),
            next_state,
            epoch,
        ));
        self.cv.notify_all();
        effects
    }

    fn on_request_paused(&self, frame_id: &str, url: &str) -> NavEffects {
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return NavEffects::default();
        }
        let main_matches = g.main_frame.is_none()
            || frame_id.is_empty()
            || g.main_frame.as_deref() == Some(frame_id);
        if main_matches {
            if let Some(call) = g.call.as_mut().filter(|call| {
                call.fence_seen && call.ticket_deferred && call.requested_url == url
            }) {
                call.ticket_released = true;
                self.cv.notify_all();
            }
        }
        NavEffects::default()
    }

    fn on_frame_navigated(
        &self,
        frame_id: &str,
        loader_id: &str,
        url: &str,
        parent_id: Option<&str>,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        if parent_id.is_some() || frame_id.is_empty() {
            return effects;
        }
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if g.main_frame.is_none() {
            g.main_frame = Some(frame_id.to_string());
            effects.main_frame_id = Some(frame_id.to_string());
        } else if g.main_frame.as_deref() != Some(frame_id) {
            return effects;
        }
        let loader = loader_id.to_string();
        let frame = frame_id.to_string();
        let raw = url.to_string();
        if g.attempt.is_none()
            && !loader.is_empty()
            && g.document
                .as_ref()
                .is_some_and(|doc| doc.loader_id.as_deref() == Some(loader.as_str()))
        {
            self.cv.notify_all();
            return effects;
        }
        let existing = g.attempt.take();
        if let Some(mut attempt) = existing {
            let same = if attempt.loader_id.is_empty() && loader.is_empty() {
                true
            } else {
                same_loader(&attempt.loader_id, &loader)
            };
            if matches!(attempt.state, AttemptState::Cancelled) {
                if same {
                    g.attempt = Some(attempt);
                    self.cv.notify_all();
                    return effects;
                }
            } else if same {
                if attempt.finished || attempt.failure_handled || attempt.failure.is_some() {
                    g.attempt = Some(attempt);
                    self.cv.notify_all();
                    return effects;
                }
                match attempt.state {
                    AttemptState::Held(_) => {
                        record_commit_evidence(
                            &mut attempt,
                            &raw,
                            Some(frame.clone()),
                            &loader,
                        );
                        g.attempt = Some(attempt);
                        self.cv.notify_all();
                        return effects;
                    }
                    AttemptState::Bound(_) | AttemptState::Renderer => {
                        if attempt.committed_applied {
                            g.attempt = Some(attempt);
                            self.cv.notify_all();
                            return effects;
                        }
                        record_commit_evidence(
                            &mut attempt,
                            &raw,
                            Some(frame.clone()),
                            &loader,
                        );
                        if attempt.error_page {
                            flush_attempt(&mut g, attempt, &mut effects);
                            self.cv.notify_all();
                            return effects;
                        }
                        apply_commit_effect(&mut g, &mut attempt, &mut effects);
                        flush_attempt(&mut g, attempt, &mut effects);
                        self.cv.notify_all();
                        return effects;
                    }
                    AttemptState::Cancelled => {}
                }
            } else {
                let active_call = |g: &NavInner, cid: u64| {
                    g.call.as_ref().is_some_and(|call| {
                        call.id == cid && call.fence_seen && call.slot.get().is_none()
                    })
                };
                match attempt.state {
                    AttemptState::Held(cid) if active_call(&g, cid) => {
                        g.attempt = Some(attempt);
                        self.cv.notify_all();
                        return effects;
                    }
                    AttemptState::Bound(cid) if active_call(&g, cid) => {
                        g.attempt = Some(attempt);
                        self.cv.notify_all();
                        return effects;
                    }
                    AttemptState::Renderer if !attempt.finished => {
                        let call_wants_commit = g.call.as_ref().is_some_and(|call| {
                            call.fence_seen
                                && call.slot.get().is_none()
                                && call.reply_loader.is_none()
                                && !call.reply_no_id
                                && call.requested_url == raw
                        });
                        if !call_wants_commit {
                            g.attempt = Some(attempt);
                            self.cv.notify_all();
                            return effects;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut create_held = None;
        let mut retire_call = false;
        let call_state = g
            .call
            .as_ref()
            .filter(|call| call.fence_seen && call.slot.get().is_none())
            .map(|call| {
                (
                    call.id,
                    call.reply_no_id,
                    call.reply_loader.as_deref().map(str::to_string),
                )
            });
        if let Some((call_id, reply_no_id, reply_loader)) = call_state {
            if reply_no_id {
                retire_call = true;
            } else if reply_loader.is_some() {
                if reply_loader.as_deref() == Some(loader.as_str()) {
                    create_held = Some(call_id);
                } else {
                    self.cv.notify_all();
                    return effects;
                }
            } else {
                if let Some(call) = g.call.as_mut() {
                    call.same_doc_start = None;
                    call.same_doc_candidate = None;
                    call.same_doc_read_token = None;
                }
                clear_read_for_call(&mut g, call_id);
                create_held = Some(call_id);
            }
        }
        if retire_call {
            if let Some(call_id) = g.call.as_ref().map(|call| call.id) {
                if let Some(call) = g.call.as_mut() {
                    call.same_doc_start = None;
                    call.same_doc_candidate = None;
                    call.same_doc_read_token = None;
                }
                cancel_attempt_for_call(&mut g, call_id);
                clear_read_for_call(&mut g, call_id);
            }
            settle_active(
                &mut g,
                NavOutcome::Aborted("navigation replaced".to_string()),
            );
        }
        if let Some(call_id) = create_held {
            invalidate_context(&mut g);
            g.read = None;
            g.last_error = None;
            let started_url = g
                .call
                .as_ref()
                .map(|call| call.requested_url.clone())
                .unwrap_or_else(|| raw.clone());
            let mut attempt = new_attempt(
                loader.clone(),
                Some(frame.clone()),
                started_url,
                AttemptState::Held(call_id),
                // Already dropped above: a context seen from here on is new.
                g.context_epoch.wrapping_sub(1),
            );
            record_commit_evidence(&mut attempt, &raw, Some(frame.clone()), &loader);
            g.started_count = g.started_count.wrapping_add(1);
            g.attempt = Some(attempt);
            self.cv.notify_all();
            return effects;
        }
        invalidate_context(&mut g);
        g.read = None;
        g.last_error = None;
        let mut attempt = new_attempt(
            loader.clone(),
            Some(frame.clone()),
            raw.clone(),
            AttemptState::Renderer,
            g.context_epoch.wrapping_sub(1),
        );
        record_commit_evidence(&mut attempt, &raw, Some(frame.clone()), &loader);
        g.started_count = g.started_count.wrapping_add(1);
        apply_commit_effect(&mut g, &mut attempt, &mut effects);
        flush_attempt(&mut g, attempt, &mut effects);
        self.cv.notify_all();
        effects
    }

    fn on_lifecycle_event(
        &self,
        frame_id: &str,
        loader_id: &str,
        name: &str,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        if name != "load" {
            return effects;
        }
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if g.main_frame.as_deref() != Some(frame_id) {
            return effects;
        }
        if let Some(live) = g.live.as_mut() {
            if same_loader(&live.loader_id, loader_id) {
                live.loaded_seen = true;
            }
        }
        let retire = g.call.as_ref().is_some_and(|call| {
            call.fence_seen && call.reply_no_id && call.same_doc_start.is_none()
        });
        if retire {
            let call_id = g.call.as_ref().map(|call| call.id).expect("call");
            retire_no_id(&mut g, call_id, "no-loader reply without matching start", &mut effects);
            self.cv.notify_all();
            return effects;
        }
        let Some(mut attempt) = g.attempt.take() else {
            self.cv.notify_all();
            return effects;
        };
        if matches!(attempt.state, AttemptState::Cancelled)
            || attempt.finished
            || attempt.loader_id.is_empty()
            || !same_loader(&attempt.loader_id, loader_id)
            || attempt.loaded_seen
        {
            g.attempt = Some(attempt);
            self.cv.notify_all();
            return effects;
        }
        attempt.loaded_seen = true;
        flush_attempt(&mut g, attempt, &mut effects);
        self.cv.notify_all();
        effects
    }

    /// `Page.frameStoppedLoading` of the main frame: nothing is loading any more.
    ///
    /// A renderer navigation that has not committed by now (204, download,
    /// cancelled link) never will, so the document it left in place becomes
    /// current again. A committed document that stopped without its `load` event
    /// (`stopLoading()`) is finished as it stands, like stock WebView. Explicit
    /// uncommitted loads end through their own reply instead.
    fn on_frame_stopped_loading(&self, frame_id: &str) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut g = self.inner.lock().expect("nav");
        if g.closed || g.main_frame.as_deref() != Some(frame_id) {
            return effects;
        }
        if let Some(live) = g.live.as_mut() {
            live.loaded_seen = true;
        }
        let uncommitted_renderer = g.attempt.as_ref().is_some_and(|attempt| {
            attempt.state == AttemptState::Renderer
                && !attempt.committed
                && attempt.failure.is_none()
                && !attempt.failure_handled
        });
        if uncommitted_renderer {
            g.attempt = None;
            restore_live_attempt(&mut g, &mut effects);
        } else if let Some(mut attempt) = g.attempt.take() {
            if attempt.committed && !attempt.finished {
                attempt.loaded_seen = true;
            }
            flush_attempt(&mut g, attempt, &mut effects);
        }
        self.cv.notify_all();
        effects
    }

    /// `Page.navigatedWithinDocument`: always moves the document URL, completes
    /// an explicit fragment load whose own start named this URL, and reports an
    /// unprompted change of a loaded page. Only a change of the fragment alone
    /// finishes, as in Chromium's `isPrimaryMainFrameFragmentNavigation`; any
    /// other History API route is a `RouteChanged`.
    fn on_navigated_within_document(
        &self,
        frame_id: &str,
        url: &str,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if g.main_frame.as_deref() != Some(frame_id) {
            return effects;
        }
        let had_call = g.call.is_some();
        let doc_id = g.document.as_ref().map(|doc| doc.id);
        let mut retire_call = false;
        if let Some(call) = g.call.as_mut() {
            if call.fence_seen && call.reply_loader.is_none() {
                let origin_ok =
                    call.origin_doc_id.is_some() && call.origin_doc_id == doc_id;
                let exact = origin_ok && call.same_doc_start.as_deref() == Some(url);
                if call.reply_no_id && call.same_doc_start.is_none() && !origin_ok {
                    retire_call = true;
                } else if exact && call.same_doc_candidate.is_none() {
                    call.same_doc_candidate = Some(url.to_string());
                }
            }
        }
        if retire_call {
            if let Some(call_id) = g.call.as_ref().map(|call| call.id) {
                retire_no_id(&mut g, call_id, "no-loader reply without matching start", &mut effects);
            }
        }
        let suppressed_doc = match g.attempt.as_ref() {
            Some(attempt) if attempt.state != AttemptState::Cancelled => {
                attempt.error_page || attempt.failure.is_some()
            }
            _ => g.last_error.is_some(),
        };
        let mut is_fragment = false;
        if !suppressed_doc {
            if let Some(doc) = g.document.as_mut() {
                is_fragment = without_fragment(&doc.engine_url) == without_fragment(url);
                doc.engine_url = url.to_string();
                doc.url = url.to_string();
                effects.doc_url = Some(url.to_string());
            }
        }
        start_pending_reads(&mut g, &mut effects);
        if !had_call && g.call.is_none() && !suppressed_doc {
            let doc = g
                .document
                .as_ref()
                .filter(|doc| doc.loaded)
                .map(|doc| (doc.url.clone(), doc.title.clone(), doc.loader_id.clone()));
            if let Some((doc_url, title, doc_loader)) = doc {
                let attempt_ok = match g.attempt.as_ref() {
                    None => true,
                    Some(attempt) => {
                        if matches!(attempt.state, AttemptState::Cancelled) {
                            false
                        } else {
                            let loader_ok = if attempt.loader_id.is_empty() {
                                doc_loader.is_none()
                            } else {
                                doc_loader.as_deref() == Some(attempt.loader_id.as_str())
                            };
                            attempt.finished
                                && attempt.committed_applied
                                && !attempt.error_page
                                && attempt.failure.is_none()
                                && !attempt.failure_handled
                                && loader_ok
                        }
                    }
                };
                if attempt_ok && is_fragment {
                    effects.push_event(ViewEvent::NavigationFinished {
                        url: doc_url,
                        title,
                        can_go_back: false,
                        can_go_forward: false,
                    });
                } else if attempt_ok {
                    effects.push_event(ViewEvent::RouteChanged {
                        url: doc_url,
                        title,
                    });
                }
            }
        }
        self.cv.notify_all();
        effects
    }

    fn on_loading_failed(
        &self,
        frame_id: Option<&str>,
        loader_id: Option<&str>,
        error_text: &str,
        canceled: bool,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        if canceled || error_text.to_ascii_lowercase().contains("err_aborted") {
            return effects;
        }
        let frame = frame_id.filter(|id| !id.is_empty());
        let loader = loader_id.filter(|id| !id.is_empty());
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if let Some(id) = frame {
            if g.main_frame.as_deref() != Some(id) {
                return effects;
            }
        }
        let mut matched = false;
        if let Some(mut attempt) = g.attempt.take() {
            if matches!(attempt.state, AttemptState::Cancelled)
                || attempt.finished
                || attempt.failure.is_some()
                || attempt.failure_handled
            {
                g.attempt = Some(attempt);
            } else {
                let frame_ok = frame.is_none() || g.main_frame.as_deref() == frame;
                let loader_ok = loader.is_none()
                    || loader.is_some_and(|id| same_loader(&attempt.loader_id, id));
                if frame_ok && loader_ok {
                    matched = true;
                    attempt.failure = Some(if error_text.is_empty() {
                        "Page.loadingFailed".to_string()
                    } else {
                        error_text.to_string()
                    });
                    flush_attempt(&mut g, attempt, &mut effects);
                } else {
                    g.attempt = Some(attempt);
                }
            }
        }
        if !matched {
            let loader_matches_current = match loader {
                None => true,
                Some(id) => match g.attempt.as_ref() {
                    Some(attempt) => same_loader(&attempt.loader_id, id),
                    None => true,
                },
            };
            let main_evidence = (frame.is_none() || g.main_frame.as_deref() == frame)
                && loader_matches_current;
            let retire = main_evidence
                && g.call.as_ref().is_some_and(|call| {
                    call.fence_seen && call.reply_no_id && call.same_doc_start.is_none()
                });
            if retire {
                if let Some(call_id) = g.call.as_ref().map(|call| call.id) {
                    retire_no_id(&mut g, call_id, "unrelated failure", &mut effects);
                }
            }
        }
        self.cv.notify_all();
        effects
    }

    fn on_context_created(
        &self,
        id: i64,
        frame_id: &str,
        is_default: bool,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if is_default && g.main_frame.as_deref() == Some(frame_id) {
            if g.main_context != Some(id) {
                g.main_context = Some(id);
                g.context_epoch = g.context_epoch.wrapping_add(1);
            }
            start_pending_reads(&mut g, &mut effects);
            self.cv.notify_all();
        }
        effects
    }

    fn on_context_destroyed(&self, id: i64) -> NavEffects {
        let mut g = self.inner.lock().expect("nav");
        if g.main_context == Some(id) {
            g.main_context = None;
            g.context_epoch = g.context_epoch.wrapping_add(1);
        }
        self.cv.notify_all();
        NavEffects::default()
    }

    fn on_contexts_cleared(&self) -> NavEffects {
        let mut g = self.inner.lock().expect("nav");
        g.main_context = None;
        g.context_epoch = g.context_epoch.wrapping_add(1);
        self.cv.notify_all();
        NavEffects::default()
    }

    fn apply_read(
        &self,
        token: u64,
        result: std::result::Result<Value, String>,
        _now: Instant,
    ) -> NavEffects {
        let mut effects = NavEffects::default();
        let mut g = self.inner.lock().expect("nav");
        if g.closed {
            return effects;
        }
        if g.read.as_ref().map(|read| read.token) != Some(token) {
            self.cv.notify_all();
            return effects;
        }
        let read = g.read.take().expect("read");
        let context_ok =
            g.main_context == Some(read.context_id) && g.context_epoch == read.context_epoch;
        match read.kind {
            ReadKind::Load { loader, doc_id } => {
                let ownership = match g.attempt.as_ref() {
                    Some(attempt)
                        if !matches!(attempt.state, AttemptState::Cancelled)
                            && !attempt.finished
                            && same_loader(&attempt.loader_id, &loader)
                            && attempt.committed_applied
                            && !attempt.error_page
                            && attempt.failure.is_none()
                            && !attempt.failure_handled =>
                    {
                        let state_ok = match attempt.state {
                            AttemptState::Bound(call_id) => {
                                g.call.as_ref().is_some_and(|call| {
                                    call.id == call_id
                                        && call.slot.get().is_none()
                                        && call.reply_loader.as_deref()
                                            == Some(attempt.loader_id.as_str())
                                })
                            }
                            AttemptState::Renderer => g.call.is_none(),
                            _ => false,
                        };
                        let doc_ok = g.document.as_ref().is_some_and(|doc| {
                            doc.id == doc_id
                                && doc.loader_id.as_deref() == Some(loader.as_str())
                        });
                        state_ok && doc_ok
                    }
                    _ => false,
                };
                if !context_ok {
                    fail_current_read_attempt(
                        &mut g,
                        &loader,
                        "document execution context is no longer current".to_string(),
                        &mut effects,
                    );
                    self.cv.notify_all();
                    return effects;
                }
                if !ownership {
                    self.cv.notify_all();
                    return effects;
                }
                let parsed = result.ok().and_then(|value| {
                    let u = value.pointer("/result/value/u")?.as_str()?.to_string();
                    let t = value.pointer("/result/value/t")?.as_str()?.to_string();
                    Some((u, t))
                });
                let Some((raw_u, title)) = parsed else {
                    fail_current_read_attempt(
                        &mut g,
                        &loader,
                        "document read failed".to_string(),
                        &mut effects,
                    );
                    self.cv.notify_all();
                    return effects;
                };
                let Some(mut attempt) = g.attempt.take() else {
                    self.cv.notify_all();
                    return effects;
                };
                let still_current = !matches!(attempt.state, AttemptState::Cancelled)
                    && !attempt.finished
                    && same_loader(&attempt.loader_id, &loader)
                    && g.document.as_ref().is_some_and(|doc| {
                        doc.id == doc_id && doc.loader_id.as_deref() == Some(loader.as_str())
                    });
                if !still_current {
                    g.attempt = Some(attempt);
                    self.cv.notify_all();
                    return effects;
                }
                let base = attempt.base_override.clone();
                let final_url = effective_url(&raw_u, base.as_deref());
                let bound_call = bound_to_call(&g, &attempt);
                let renderer = attempt.state == AttemptState::Renderer;
                if let Some(doc) = g.document.as_mut() {
                    doc.url = final_url.clone();
                    doc.engine_url = raw_u;
                    doc.title = title.clone();
                    doc.loaded = true;
                }
                g.last_error = None;
                g.finished_count = g.finished_count.wrapping_add(1);
                effects.doc_url = Some(final_url.clone());
                attempt.finished = true;
                attempt.base_override = None;
                attempt.raw_commit_url = None;
                attempt.started_url = String::new();
                attempt.failure = None;
                attempt.frame_id = None;
                g.attempt = Some(attempt);
                if bound_call {
                    inner_loaded_and_finish(&mut g, &mut effects, final_url, title);
                } else if renderer {
                    effects.push_event(ViewEvent::NavigationFinished {
                        url: final_url,
                        title,
                        can_go_back: false,
                        can_go_forward: false,
                    });
                }
            }
            ReadKind::SameDocument {
                call_id,
                url,
                doc_id,
            } => {
                let no_live_attempt = g
                    .attempt
                    .as_ref()
                    .is_none_or(|attempt| matches!(attempt.state, AttemptState::Cancelled));
                let ownership = no_live_attempt
                    && g.call.as_ref().is_some_and(|call| {
                        call.id == call_id
                            && call.slot.get().is_none()
                            && call.fence_seen
                            && call.reply_no_id
                            && call.reply_loader.is_none()
                            && call.same_doc_candidate.as_deref() == Some(url.as_str())
                            && call.same_doc_read_token == Some(token)
                            && call.origin_doc_id == Some(doc_id)
                    })
                    && g.document.as_ref().is_some_and(|doc| doc.id == doc_id);
                if !ownership {
                    self.cv.notify_all();
                    return effects;
                }
                if !context_ok {
                    settle_active(
                        &mut g,
                        NavOutcome::Failed {
                            code: code::NAVIGATION_FAILED.to_string(),
                            message: format!(
                                "{url}: document execution context is no longer current"
                            ),
                        },
                    );
                    self.cv.notify_all();
                    return effects;
                }
                let parsed = result.ok().and_then(|value| {
                    let t = value.pointer("/result/value/t")?.as_str()?.to_string();
                    Some(t)
                });
                let Some(title) = parsed else {
                    settle_active(
                        &mut g,
                        NavOutcome::Failed {
                            code: code::NAVIGATION_FAILED.to_string(),
                            message: format!("{url}: document read failed"),
                        },
                    );
                    restore_live_attempt(&mut g, &mut effects);
                    self.cv.notify_all();
                    return effects;
                };
                if let Some(doc) = g.document.as_mut() {
                    doc.url = url.clone();
                    doc.engine_url = url.clone();
                    doc.title = title.clone();
                    doc.loaded = true;
                }
                g.last_error = None;
                g.finished_count = g.finished_count.wrapping_add(1);
                effects.doc_url = Some(url.clone());
                inner_loaded_and_finish(&mut g, &mut effects, url, title);
                restore_live_attempt(&mut g, &mut effects);
            }
        }
        self.cv.notify_all();
        effects
    }
}
fn inner_loaded_and_finish(
    g: &mut NavInner,
    effects: &mut NavEffects,
    url: String,
    title: String,
) {
    settle_active(
        g,
        NavOutcome::Loaded {
            url: url.clone(),
            title: title.clone(),
        },
    );
    effects.push_event(ViewEvent::NavigationFinished {
        url,
        title,
        can_go_back: false,
        can_go_forward: false,
    });
}


struct NavOrder {
    next_ticket: u64,
    next_run: u64,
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
}

struct PendingOpen {
    url: String,
    opener: String,
    gesture: bool,
    deadline: Instant,
    order: u64,
    after_expired: bool,
    ambiguous: bool,
}

struct ExpiredPopup {
    url: String,
    opener: String,
    deadline: Instant,
}

struct PopupCorrelator {
    opens: VecDeque<PendingOpen>,
    pending: VecDeque<PendingPopup>,
    resolved: VecDeque<(String, String, String)>,
    expired: VecDeque<ExpiredPopup>,
    cancelled: VecDeque<String>,
    ready: VecDeque<ViewEvent>,
    evicted: VecDeque<String>,
    quarantines: HashMap<String, Instant>,
    quarantine_overflow: Option<Instant>,
    next_order: u64,
    /// `setJavaScriptCanOpenWindowsAutomatically(false)`. A raw wire client
    /// that never sends the setting is offered every popup.
    block_automatic: bool,
}

fn concrete_popup_url(url: &str) -> bool {
    !url.is_empty() && url != "about:blank"
}

impl PopupCorrelator {
    fn new() -> Self {
        Self {
            opens: VecDeque::new(),
            pending: VecDeque::new(),
            resolved: VecDeque::new(),
            expired: VecDeque::new(),
            cancelled: VecDeque::new(),
            ready: VecDeque::new(),
            evicted: VecDeque::new(),
            quarantines: HashMap::new(),
            quarantine_overflow: None,
            next_order: 0,
            block_automatic: false,
        }
    }

    fn expire_quarantines(&mut self, now: Instant) {
        self.quarantines.retain(|_, deadline| *deadline > now);
        if self.quarantine_overflow.is_some_and(|deadline| deadline <= now) {
            self.quarantine_overflow = None;
        }
    }

    fn is_quarantined(&mut self, opener: &str, now: Instant) -> bool {
        self.expire_quarantines(now);
        self.quarantines
            .get(opener)
            .is_some_and(|deadline| *deadline > now)
            || self
                .quarantine_overflow
                .is_some_and(|deadline| deadline > now)
    }

    fn mark_opener_ambiguous(&mut self, opener: &str) {
        for open in self.opens.iter_mut() {
            if open.opener == opener {
                open.ambiguous = true;
            }
        }
        for popup in self.pending.iter_mut() {
            if popup.opener == opener && !concrete_popup_url(&popup.info_url) {
                popup.ambiguous = true;
            }
        }
    }

    fn quarantine(&mut self, opener: &str, now: Instant) {
        self.expire_quarantines(now);
        let deadline = now + POPUP_MATCH_TIMEOUT;
        if let Some(existing) = self.quarantines.get_mut(opener) {
            if *existing < deadline {
                *existing = deadline;
            }
        } else if self.quarantines.len() < MAX_POPUP_RETAINED {
            self.quarantines.insert(opener.to_string(), deadline);
        } else {
            self.quarantine_overflow = Some(
                self.quarantine_overflow
                    .map_or(deadline, |existing| existing.max(deadline)),
            );
        }
        self.mark_opener_ambiguous(opener);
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
        if !concrete_popup_url(&popup.info_url) {
            self.quarantine(&popup.opener, now);
        }
        self.record_expired(&popup.info_url, &popup.opener, now);
        self.ready.push_back(Self::new_window_event(
            popup.target_id,
            popup.info_url,
            String::new(),
            false,
        ));
    }

    fn expire(&mut self, now: Instant) {
        self.expire_quarantines(now);
        while self.opens.front().is_some_and(|open| open.deadline <= now) {
            self.opens.pop_front();
        }
        while self
            .pending
            .front()
            .is_some_and(|popup| popup.deadline <= now)
        {
            let popup = self.pending.pop_front().expect("pending");
            self.finalize_unmatched(popup, now);
        }
        while self
            .expired
            .front()
            .is_some_and(|expired| expired.deadline <= now)
        {
            self.expired.pop_front();
        }
    }

    fn pair(&mut self, now: Instant) {
        self.expire(now);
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
        let quarantined = self.is_quarantined(opener, now);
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
            ambiguous: quarantined,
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
        let ambiguous =
            !concrete_popup_url(&info_url) && self.is_quarantined(opener, now);
        let order = self.next_order;
        self.next_order += 1;
        self.pending.push_back(PendingPopup {
            target_id,
            opener: opener.to_string(),
            info_url,
            deadline: now + POPUP_MATCH_TIMEOUT,
            order,
            ambiguous,
        });
        while self.pending.len() > MAX_POPUP_QUEUE {
            if let Some(evicted) = self.pending.pop_front() {
                if !concrete_popup_url(&evicted.info_url) {
                    self.quarantine(&evicted.opener, now);
                }
                self.evicted.push_back(evicted.target_id);
            }
        }
        self.pair(now);
    }

    fn cancel(&mut self, target_id: &str, now: Instant) {
        self.expire(now);
        let pending = self
            .pending
            .iter()
            .find(|popup| popup.target_id == target_id)
            .map(|popup| (popup.info_url.clone(), popup.opener.clone()));
        if let Some((url, opener)) = pending {
            if concrete_popup_url(&url) {
                self.record_expired(&url, &opener, now);
            } else {
                self.quarantine(&opener, now);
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

    /// Hand over the popups whose gesture is decided. With `block_automatic`
    /// set, one without a user gesture is evicted (its target closes) and never
    /// reaches the guest, like stock `CanCreateWindow`.
    fn flush(&mut self, now: Instant) -> Vec<ViewEvent> {
        self.expire(now);
        self.pair(now);
        let mut out = Vec::new();
        for event in self.ready.drain(..) {
            match event {
                ViewEvent::NewWindow {
                    target_id,
                    is_user_gesture: false,
                    ..
                } if self.block_automatic => self.evicted.push_back(target_id),
                event => out.push(event),
            }
        }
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

/// The `navigation.failed` code of a load the engine or the app aborted.
pub const ERR_ABORTED: &str = "ERR_ABORTED";

/// One derived event, produced by [`View::pump_once`] and sent to the guest by
/// the connection that owns the view.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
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
    /// `code` [`ERR_ABORTED`] is an aborted load, which stock reports as a
    /// finish without an error.
    NavigationFailed {
        url: String,
        code: String,
        message: String,
    },
    /// The History API moved a loaded document to another route. Stock changes
    /// `getUrl()` for it but does not call `onPageFinished`.
    RouteChanged {
        url: String,
        title: String,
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
        post_data: Option<String>,
        is_asset: bool,
        /// The engine follows a redirect. Android asks the app only for the
        /// first URL.
        is_redirect: bool,
        /// The request belongs to a service worker, not the page.
        service_worker: bool,
    },
    /// A request of the page, for the app's resource callbacks.
    Resource {
        name: &'static str,
        fields: Value,
    },
    Console {
        level: &'static str,
        text: String,
        url: String,
        line: i64,
    },
    /// The page closed its own window.
    Closed,
    /// A WebSocket handshake carried a cookie while cookies are off.
    CookieLeaked {
        url: String,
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
    FileChooser {
        request_id: String,
        mode: String,
        accept: Vec<String>,
        capture: bool,
        title: Option<String>,
        filename_hint: Option<String>,
    },
    AuthRequired {
        request_id: String,
        host: String,
        realm: String,
        scheme: String,
        is_proxy: bool,
        first_attempt: bool,
    },
    SslError {
        event_id: i64,
        error_type: String,
        url: String,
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

const MAX_VIEWPORT_RETRIES: u32 = 8;
const FRAME_PROBE_WAIT: Duration = Duration::from_millis(50);
const FRAME_PROBE_STEADY: Duration = Duration::from_millis(10);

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

fn map_load_outcome(outcome: Result<LoadOutcome>) -> Result<Value> {
    match outcome? {
        LoadOutcome::Loaded(value) => Ok(value),
        LoadOutcome::Aborted(message) => Err(Error::proto(code::NAVIGATION_ABORTED, message)),
    }
}

struct PendingNavigation {
    call: NavCall,
    t0: Instant,
    deadline: Instant,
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
    /// The page's script execution is disabled by `setJavaScriptEnabled(false)`.
    script_disabled: AtomicBool,
    /// Serialises `Runtime.evaluate` on this view, so the temporary script
    /// toggle for provider-initiated evaluations cannot interleave.
    evaluate_lock: Mutex<()>,
    page_scale: Mutex<f64>,
    pinch_last: Mutex<Option<f64>>,
    pinch_limits: Mutex<PageScaleLimits>,
    intercept_all: AtomicBool,
    mixed_patterns: AtomicBool,
    pub nav: Arc<NavState>,
    nav_order: Mutex<NavOrder>,
    nav_cv: Condvar,
    pub seq: AtomicU64,
    /// JavaScript interfaces, message listeners, start scripts and ports.
    bridge: bridge::Bridge,
    main_requests: Mutex<page::MainRequests>,
    mixed_http: Mutex<page::MixedHttp>,
    /// The load in progress takes the place of the whole history.
    replace_history: AtomicBool,
    resource_events: AtomicBool,
    initial_override: Mutex<Option<String>>,
    icon_downloads: AtomicBool,
    resources: Mutex<HashMap<String, page::Resource>>,
    /// A JavaScript dialog is open, so the page answers no DevTools call.
    dialog_open: AtomicBool,
    file_choosers: Mutex<HashMap<String, i64>>,
    file_chooser_seq: AtomicU64,
    webapi_contexts: Mutex<HashMap<String, i64>>,
    fullscreen_supported: AtomicBool,
    fullscreen_script: Mutex<Option<String>>,
    timers_paused: AtomicBool,
    timers_ready: AtomicBool,
    loopback_intercepts: AtomicBool,
    navigation_intercepts: AtomicBool,
    history_navigation: AtomicBool,
    timers_script: Mutex<Option<String>>,
    http_auth_enabled: AtomicBool,
    auth_attempts: Mutex<std::collections::HashSet<String>>,
    pending_auth: Mutex<std::collections::HashSet<String>>,
    ssl_error_enabled: AtomicBool,
    pending_ssl: Mutex<std::collections::HashSet<i64>>,
    pending_ssl_urls: Mutex<HashMap<i64, String>>,
    allowed_ssl_hosts: Mutex<std::collections::HashSet<String>>,
    /// The newest main-frame navigation is a reload.
    reloading: AtomicBool,
    /// The last input that gives the page transient user activation.
    last_input: Mutex<Option<Instant>>,
    pub main_frame: Mutex<Option<String>>,
    frame_ids: Mutex<std::collections::HashSet<String>>,
    frame_urls: Mutex<HashMap<String, String>>,
    user_agent: Mutex<Option<String>>,
    main_url: Mutex<String>,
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
    /// Render ops received from the guest and render ops finished, so a
    /// navigation waits for earlier frame pulls first: the pinned engine
    /// stalls a `Fetch.requestPaused` by ~20 s when the first `beginFrame`
    /// of a view overlaps the start of a navigation.
    render_ops: Mutex<(u64, u64)>,
    render_ops_cv: Condvar,
    /// A cheap main-thread answer used to tell a responsive page from one busy
    /// in script before asking the shared engine for a frame ([`View::await_frame_probe`]).
    frame_probe: Mutex<Option<PendingReply>>,
    screencast_started: AtomicBool,
    /// `CookieManager.setAcceptCookie(false)` is active for this page.
    cookies_blocked: AtomicBool,
    cookies_off_script: Mutex<Option<String>>,
    cookies_off_workers: Mutex<Vec<String>>,
    /// Attached DevTools sessions of service workers owned by this page.
    service_worker_sessions: Mutex<Vec<String>>,
    /// DevTools session that owns each paused request; absent means the page.
    request_sessions: Mutex<HashMap<String, String>>,
    /// Clear the context's cookie store after every response. Held during the
    /// clear, so a restore never races with it.
    discard_cookies: Mutex<bool>,
    visible: AtomicBool,
    unresponsive: AtomicBool,
    js_calls: Mutex<std::collections::HashSet<String>>,
    js_calls_cv: Condvar,
    hang_cb: Mutex<Option<Arc<dyn Fn(bool) + Send + Sync>>>,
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
            script_disabled: AtomicBool::new(false),
            evaluate_lock: Mutex::new(()),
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
            bridge: bridge::Bridge::default(),
            main_requests: Mutex::new(page::MainRequests::default()),
            mixed_http: Mutex::new(page::MixedHttp::default()),
            replace_history: AtomicBool::new(false),
            resource_events: AtomicBool::new(false),
            initial_override: Mutex::new(None),
            icon_downloads: AtomicBool::new(false),
            resources: Mutex::new(HashMap::new()),
            dialog_open: AtomicBool::new(false),
            file_choosers: Mutex::new(HashMap::new()),
            file_chooser_seq: AtomicU64::new(0),
            webapi_contexts: Mutex::new(HashMap::new()),
            fullscreen_supported: AtomicBool::new(true),
            fullscreen_script: Mutex::new(None),
            timers_paused: AtomicBool::new(false),
            timers_ready: AtomicBool::new(false),
            loopback_intercepts: AtomicBool::new(false),
            navigation_intercepts: AtomicBool::new(false),
            history_navigation: AtomicBool::new(false),
            timers_script: Mutex::new(None),
            http_auth_enabled: AtomicBool::new(false),
            auth_attempts: Mutex::new(std::collections::HashSet::new()),
            pending_auth: Mutex::new(std::collections::HashSet::new()),
            ssl_error_enabled: AtomicBool::new(false),
            pending_ssl: Mutex::new(std::collections::HashSet::new()),
            pending_ssl_urls: Mutex::new(HashMap::new()),
            allowed_ssl_hosts: Mutex::new(std::collections::HashSet::new()),
            reloading: AtomicBool::new(false),
            last_input: Mutex::new(None),
            main_frame: Mutex::new(None),
            frame_ids: Mutex::new(std::collections::HashSet::new()),
            frame_urls: Mutex::new(HashMap::new()),
            user_agent: Mutex::new(None),
            main_url: Mutex::new(String::new()),
            deferred_url: Mutex::new(deferred_url),
            popups: Mutex::new(PopupCorrelator::new()),
            frames: Frames::default(),
            pending_frame: Mutex::new(None),
            render_ops: Mutex::new((0, 0)),
            render_ops_cv: Condvar::new(),
            frame_probe: Mutex::new(None),
            screencast_started: AtomicBool::new(false),
            cookies_blocked: AtomicBool::new(false),
            cookies_off_script: Mutex::new(None),
            cookies_off_workers: Mutex::new(Vec::new()),
            service_worker_sessions: Mutex::new(Vec::new()),
            request_sessions: Mutex::new(HashMap::new()),
            discard_cookies: Mutex::new(false),
            visible: AtomicBool::new(true),
            unresponsive: AtomicBool::new(false),
            js_calls: Mutex::new(std::collections::HashSet::new()),
            js_calls_cv: Condvar::new(),
            hang_cb: Mutex::new(None),
            closed: AtomicBool::new(false),
            created: Instant::now(),
        };
        if let Some(settings) = initial_settings {
            *view.engine_settings.lock().expect("engine settings") = settings;
        }
        view
    }

    fn seed_frame_tree(&self) {
        let Ok(res) = self.call("Page.getFrameTree", json!({}), self.browser.call_timeout) else {
            return;
        };
        let Some(tree) = res.get("frameTree") else {
            return;
        };
        fn collect(
            node: &Value,
            root_id: &mut Option<String>,
            root_loader: &mut Option<String>,
            root_url: &mut String,
            ids: &mut std::collections::HashSet<String>,
            urls: &mut HashMap<String, String>,
        ) {
            let Some(frame) = node.get("frame") else {
                return;
            };
            let id = frame["id"].as_str().filter(|id| !id.is_empty());
            let url = frame["url"].as_str().unwrap_or("");
            let parent = frame
                .get("parentId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            if let Some(id) = id {
                ids.insert(id.to_string());
                urls.insert(id.to_string(), url.to_string());
                if parent.is_none() && root_id.is_none() {
                    *root_id = Some(id.to_string());
                    *root_loader = frame["loaderId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_string);
                    *root_url = url.to_string();
                }
            }
            if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
                for child in children {
                    collect(child, root_id, root_loader, root_url, ids, urls);
                }
            }
        }
        let mut root_id = None;
        let mut root_loader = None;
        let mut root_url = String::new();
        let mut ids = std::collections::HashSet::new();
        let mut urls = HashMap::new();
        collect(
            tree,
            &mut root_id,
            &mut root_loader,
            &mut root_url,
            &mut ids,
            &mut urls,
        );
        let Some(root_id) = root_id else {
            return;
        };
        {
            let mut main = self.main_frame.lock().expect("main frame");
            if main.is_none() {
                *main = Some(root_id.clone());
            } else if main.as_deref() != Some(root_id.as_str()) {
                return;
            }
        }
        *self.main_url.lock().expect("main url") = root_url.clone();
        {
            let mut frame_ids = self.frame_ids.lock().expect("frame ids");
            for id in ids {
                frame_ids.insert(id);
            }
        }
        {
            let mut frame_urls = self.frame_urls.lock().expect("frame urls");
            frame_urls.clear();
            for (id, url) in urls {
                frame_urls.insert(id, url);
            }
        }
        self.nav
            .seed_frame(&root_id, root_loader.as_deref(), &root_url);
        self.refresh_fetch_patterns();
    }

    pub(crate) fn intercepts_loopback(&self) -> bool {
        self.loopback_intercepts.load(Ordering::SeqCst)
    }

    pub(crate) fn explicit_navigation_matches(&self, url: &str) -> bool {
        self.nav.explicit_navigation_matches(url)
    }

    pub fn allow_initial_override(&self, url: &str) {
        *self.initial_override.lock().expect("initial override") = Some(url.to_string());
    }

    pub(crate) fn take_initial_override(&self, url: &str) -> bool {
        let mut pending = self.initial_override.lock().expect("initial override");
        if pending.as_deref() == Some(url) {
            *pending = None;
            true
        } else {
            false
        }
    }

    pub fn enable_navigation_intercepts(&self) -> Result<()> {
        if self.navigation_intercepts.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if self.timers_ready() {
            self.apply_fetch_patterns()?;
        }
        Ok(())
    }

    fn finish_history_navigation(&self) {
        if self.history_navigation.swap(false, Ordering::SeqCst) {
            let _ = self.apply_fetch_patterns();
        }
    }

    pub fn enable_loopback_intercepts(&self) -> Result<()> {
        if self.loopback_intercepts.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if self.timers_ready() {
            self.apply_fetch_patterns()?;
        }
        Ok(())
    }

    pub fn finish_deferred_init(&self) -> Result<()> {
        self.set_viewport(self.viewport())?;
        self.apply_fetch_patterns()?;
        self.seed_frame_tree();
        self.call(
            "Emulation.setDefaultBackgroundColorOverride",
            json!({"color": {"r": 0, "g": 0, "b": 0, "a": 0}}),
            self.browser.call_timeout,
        )?;
        self.call(
            "Target.setAutoAttach",
            json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": true,
                "flatten": true,
                "filter": [{"type": "worker"}, {"type": "service_worker"}],
            }),
            self.browser.call_timeout,
        )?;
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
            script_disabled: AtomicBool::new(false),
            evaluate_lock: Mutex::new(()),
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
            bridge: bridge::Bridge::default(),
            main_requests: Mutex::new(page::MainRequests::default()),
            mixed_http: Mutex::new(page::MixedHttp::default()),
            replace_history: AtomicBool::new(false),
            resource_events: AtomicBool::new(false),
            initial_override: Mutex::new(None),
            icon_downloads: AtomicBool::new(false),
            resources: Mutex::new(HashMap::new()),
            dialog_open: AtomicBool::new(false),
            file_choosers: Mutex::new(HashMap::new()),
            file_chooser_seq: AtomicU64::new(0),
            webapi_contexts: Mutex::new(HashMap::new()),
            fullscreen_supported: AtomicBool::new(true),
            fullscreen_script: Mutex::new(None),
            timers_paused: AtomicBool::new(false),
            timers_ready: AtomicBool::new(true),
            loopback_intercepts: AtomicBool::new(false),
            navigation_intercepts: AtomicBool::new(false),
            history_navigation: AtomicBool::new(false),
            timers_script: Mutex::new(None),
            http_auth_enabled: AtomicBool::new(false),
            auth_attempts: Mutex::new(std::collections::HashSet::new()),
            pending_auth: Mutex::new(std::collections::HashSet::new()),
            ssl_error_enabled: AtomicBool::new(false),
            pending_ssl: Mutex::new(std::collections::HashSet::new()),
            pending_ssl_urls: Mutex::new(HashMap::new()),
            allowed_ssl_hosts: Mutex::new(std::collections::HashSet::new()),
            reloading: AtomicBool::new(false),
            last_input: Mutex::new(None),
            main_frame: Mutex::new(None),
            frame_ids: Mutex::new(std::collections::HashSet::new()),
            frame_urls: Mutex::new(HashMap::new()),
            user_agent: Mutex::new(None),
            main_url: Mutex::new(String::new()),
            deferred_url: Mutex::new(None),
            popups: Mutex::new(PopupCorrelator::new()),
            frames: Frames::default(),
            pending_frame: Mutex::new(None),
            render_ops: Mutex::new((0, 0)),
            render_ops_cv: Condvar::new(),
            frame_probe: Mutex::new(None),
            screencast_started: AtomicBool::new(false),
            cookies_blocked: AtomicBool::new(false),
            cookies_off_script: Mutex::new(None),
            cookies_off_workers: Mutex::new(Vec::new()),
            service_worker_sessions: Mutex::new(Vec::new()),
            request_sessions: Mutex::new(HashMap::new()),
            discard_cookies: Mutex::new(false),
            visible: AtomicBool::new(true),
            unresponsive: AtomicBool::new(false),
            js_calls: Mutex::new(std::collections::HashSet::new()),
            js_calls_cv: Condvar::new(),
            hang_cb: Mutex::new(None),
            closed: AtomicBool::new(false),
            created: Instant::now(),
        });
        if let Some(settings) = initial_settings {
            *view.engine_settings.lock().expect("engine settings") = settings;
        }
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
            ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
            ("Runtime.enable", json!({})),
            ("Runtime.addBinding", json!({"name": bridge::WEBAPI_BINDING})),
            ("DOM.enable", json!({})),
            ("Accessibility.enable", json!({})),
            ("Log.enable", json!({})),
            (
                "Emulation.setDefaultBackgroundColorOverride",
                json!({"color": {"r": 0, "g": 0, "b": 0, "a": 0}}),
            ),
            (
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                    "filter": [{"type": "worker"}, {"type": "service_worker"}],
                }),
            ),
        ] {
            view.call(method, params, browser.call_timeout)?;
        }
        view.apply_fetch_patterns()?;
        view.set_viewport(viewport)?;
        view.seed_frame_tree();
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
        view.install_webapi_shims()?;
        view.install_dom_storage_default_script()?;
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
        if self.cookies_blocked.load(Ordering::SeqCst) {
            return vec![
                json!({"urlPattern": "*", "requestStage": "Request"}),
                json!({"urlPattern": "*", "requestStage": "Response"}),
            ];
        }
        let settings = self.engine_settings.lock().expect("engine settings");
        let block_loads = settings.block_network_loads;
        let mode = settings.mixed_content_mode;
        let universal = settings.allow_universal_access_from_file_urls == Some(true);
        let custom_encoding = settings.default_text_encoding_set;
        drop(settings);
        let mut patterns = Vec::new();
        if self.intercept_all.load(Ordering::SeqCst)
            || self.http_auth_enabled.load(Ordering::SeqCst)
        {
            patterns.push(json!({"urlPattern": "*", "requestStage": "Request"}));
        } else {
            if self.navigation_intercepts.load(Ordering::SeqCst)
                && !self.history_navigation.load(Ordering::SeqCst)
            {
                patterns.push(json!({"urlPattern": "*", "resourceType": "Document", "requestStage": "Request"}));
            }
            patterns.push(json!({"urlPattern": "file://*", "requestStage": "Request"}));
            patterns.push(json!({"urlPattern": "content://*", "requestStage": "Request"}));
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
            if self.loopback_intercepts.load(Ordering::SeqCst) {
                patterns.push(json!({"urlPattern": "http://127.0.0.1*", "requestStage": "Request"}));
                patterns.push(json!({"urlPattern": "http://localhost*", "requestStage": "Request"}));
                patterns.push(json!({"urlPattern": "https://127.0.0.1*", "requestStage": "Request"}));
                patterns.push(json!({"urlPattern": "https://localhost*", "requestStage": "Request"}));
            }
            patterns.extend(self.main_request_patterns());
            patterns.extend(self.mixed_http_patterns());
        }
        if universal {
            patterns.push(json!({"urlPattern": "http://*", "requestStage": "Response"}));
            patterns.push(json!({"urlPattern": "https://*", "requestStage": "Response"}));
        } else if custom_encoding {
            patterns.push(json!({"urlPattern": "http://*", "resourceType": "Document", "requestStage": "Response"}));
            patterns.push(json!({"urlPattern": "https://*", "resourceType": "Document", "requestStage": "Response"}));
        }
        patterns
    }

    fn apply_fetch_patterns(&self) -> Result<()> {
        self.apply_fetch_patterns_with(false)
    }

    fn apply_fetch_patterns_with(&self, force_mixed: bool) -> Result<()> {
        let patterns = self.fetch_patterns_with(force_mixed);
        let handle_auth = self.http_auth_enabled.load(Ordering::SeqCst);
        self.call(
            "Fetch.enable",
            json!({"patterns": patterns, "handleAuthRequests": handle_auth}),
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
            allow_content_access: prev.allow_content_access,
            allow_universal_access_from_file_urls: prev.allow_universal_access_from_file_urls,
            media_playback_requires_user_gesture: prev.media_playback_requires_user_gesture,
            default_text_encoding_name: prev.default_text_encoding_name.clone(),
            default_text_encoding_set: prev.default_text_encoding_set,
            minimum_font_size: prev.minimum_font_size,
            minimum_logical_font_size: prev.minimum_logical_font_size,
            layout_algorithm: prev.layout_algorithm,
            need_initial_focus: prev.need_initial_focus,
            offscreen_pre_raster: prev.offscreen_pre_raster,
            safe_browsing_enabled: prev.safe_browsing_enabled,
            disabled_action_mode_menu_items: prev.disabled_action_mode_menu_items,
            mixed_content_mode: prev.mixed_content_mode,
            prefers_color_scheme_dark: prev.prefers_color_scheme_dark,
            algorithmic_darkening_allowed: prev.algorithmic_darkening_allowed,
            force_dark: prev.force_dark,
            ..EngineSettings::default()
        }
    }

    /// Apply or lift `CookieManager.setAcceptCookie(false)` for this page, its
    /// frames and its workers.
    pub(crate) fn set_cookies_blocked(&self, blocked: bool) -> Result<()> {
        if blocked && self.cookies_blocked.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !blocked {
            self.cookies_blocked.store(false, Ordering::SeqCst);
        }
        let timeout = self.browser.call_timeout;
        engine_block_cookies(&self.browser, &self.cdp_session, blocked)?;
        self.engine_settings
            .lock()
            .expect("engine settings")
            .network_enabled = true;
        let run_in_all_frames = |source: &str| -> Result<Option<String>> {
            let res = self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": true, "source": source}),
                timeout,
            )?;
            Ok(res["identifier"].as_str().map(str::to_string))
        };
        if blocked {
            *self.cookies_off_script.lock().expect("cookies off script") =
                run_in_all_frames(COOKIES_OFF_SOURCE)?;
        } else {
            let off = self
                .cookies_off_script
                .lock()
                .expect("cookies off script")
                .take();
            let on = run_in_all_frames(COOKIES_ON_SOURCE)?;
            for id in [off, on].into_iter().flatten() {
                self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    timeout,
                )?;
            }
            for worker in self
                .cookies_off_workers
                .lock()
                .expect("cookies off workers")
                .drain(..)
            {
                let _ = self.browser.cdp.send(
                    "Runtime.evaluate",
                    json!({"expression": COOKIES_ON_SOURCE}),
                    Some(&worker),
                );
            }
            for worker in self
                .service_worker_sessions
                .lock()
                .expect("service worker sessions")
                .clone()
            {
                let _ = self.browser.cdp.call(
                    "Runtime.evaluate",
                    json!({"expression": COOKIES_ON_SOURCE}),
                    Some(worker.as_str()),
                    timeout,
                );
                let _ = self.browser.cdp.call(
                    "Fetch.enable",
                    json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
                    Some(worker.as_str()),
                    timeout,
                );
            }
        }
        self.cookies_blocked.store(blocked, Ordering::SeqCst);
        let attach = json!({
            "autoAttach": true,
            "waitForDebuggerOnStart": true,
            "flatten": true,
            "filter": [{"type": "worker"}, {"type": "service_worker"}],
        });
        self.call("Target.setAutoAttach", attach, timeout)?;
        self.apply_fetch_patterns()
    }

    pub(crate) fn set_discard_cookies(&self, discard: bool) {
        *self.discard_cookies.lock().expect("discard cookies") = discard;
    }

    /// Prepare a dedicated worker of a page whose cookies are off. A new worker
    /// is paused before its first statement. If a control fails it stays paused,
    /// because it could otherwise send cookies on a WebSocket.
    fn arm_cookies_off_worker(&self, params: &Value) {
        let Some(worker) = params["sessionId"].as_str() else {
            return;
        };
        let cdp = &self.browser.cdp;
        if self.cookies_blocked.load(Ordering::SeqCst) {
            self.cookies_off_workers
                .lock()
                .expect("cookies off workers")
                .push(worker.to_string());
            if let Err(e) = engine_block_worker(&self.browser, worker) {
                eprintln!(
                    "raydo-webview: UNSUPPORTED: a worker is not resumed, its cookies cannot be turned off: {e}"
                );
                return;
            }
        }
        let _ = cdp.send("Runtime.runIfWaitingForDebugger", json!({}), Some(worker));
    }

    fn discard_stored_cookies(&self) {
        let discard = self.discard_cookies.lock().expect("discard cookies");
        if *discard {
            if let Err(e) = self.browser.clear_cookies(&self.context_id) {
                eprintln!("raydo-webview: clearing the page cookies failed: {e}");
            }
        }
    }

    /// WebSockets run while cookies are off, as on Android. The page's cookie
    /// store is already empty, so a handshake has no cookie to send. A response
    /// can store one just before the handshake starts, and no DevTools command
    /// can pause that: the handshake headers are the proof, and a cookie in them
    /// is reported. The cookies of the handshake response are discarded.
    fn check_web_socket(&self, method: &str, params: &Value) -> Vec<ViewEvent> {
        if !self.cookies_blocked.load(Ordering::SeqCst) {
            return Vec::new();
        }
        match method {
            "Network.webSocketCreated" | "Network.webSocketHandshakeResponseReceived" => {
                self.discard_stored_cookies();
                Vec::new()
            }
            "Network.webSocketWillSendHandshakeRequest" => {
                let headers = &params["request"]["headers"];
                if !carries_cookie(headers) {
                    return Vec::new();
                }
                let url = headers
                    .as_object()
                    .and_then(|h| h.iter().find(|(name, _)| name.eq_ignore_ascii_case("host")))
                    .and_then(|(_, host)| host.as_str())
                    .unwrap_or("unknown host")
                    .to_string();
                vec![ViewEvent::CookieLeaked { url }]
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn blocks_third_party_cookies_for(
        &self,
        frame_id: &str,
        request_url: &str,
        is_main_frame: bool,
    ) -> bool {
        if is_main_frame {
            return false;
        }
        let blocked = self
            .engine_settings
            .lock()
            .expect("engine settings")
            .accept_third_party_cookies
            == Some(false);
        if !blocked {
            return false;
        }
        let document_url = {
            let urls = self.frame_urls.lock().expect("frame urls");
            urls.get(frame_id)
                .cloned()
                .or_else(|| {
                    self.main_frame
                        .lock()
                        .expect("main frame")
                        .as_ref()
                        .and_then(|id| urls.get(id).cloned())
                })
                .unwrap_or_else(|| self.main_url.lock().expect("main url").clone())
        };
        let Some(document_site) = url_site(&document_url) else {
            return false;
        };
        let Some(request_site) = url_site(request_url) else {
            return false;
        };
        document_site != request_site
    }

    fn frame_document_is_file(&self, frame_id: Option<&str>) -> bool {
        let main = self.main_frame.lock().expect("main frame").clone();
        let frame_url = {
            let urls = self.frame_urls.lock().expect("frame urls");
            frame_id
                .and_then(|id| urls.get(id))
                .or_else(|| main.as_deref().and_then(|id| urls.get(id)))
                .cloned()
        };
        frame_url
            .unwrap_or_else(|| self.main_url.lock().expect("main url").clone())
            .starts_with("file://")
    }

    fn inject_default_charset(
        &self,
        request_id: &Value,
        headers: &[Value],
    ) -> Option<(Vec<Value>, Value)> {
        let content_type = header_value_for(headers, "content-type").map(str::to_string)?;
        let mime = content_type.split(';').next().unwrap_or("").trim();
        if !mime_is_textual(mime) || contains_ascii_ci(content_type.as_bytes(), "charset=") {
            return None;
        }
        let token = charset_token(&self.default_text_encoding_name())?;
        let body = self
            .call(
                "Fetch.getResponseBody",
                json!({"requestId": request_id}),
                self.browser.call_timeout,
            )
            .ok()?;
        let prefix = response_body_prefix(&body)?;
        if declares_document_charset(&prefix, mime) {
            return None;
        }
        let value = format!("{}; charset={token}", content_type.trim_end());
        let mut updated = headers.to_vec();
        set_header(&mut updated, "content-type", value);
        Some((updated, body))
    }

    fn fulfill_with_default_charset(
        &self,
        request_id: &Value,
        params: &Value,
        headers: Vec<Value>,
        body: &Value,
    ) -> Result<()> {
        let headers: Vec<Value> = headers
            .into_iter()
            .filter(|header| {
                !header["name"].as_str().is_some_and(|name| {
                    name.eq_ignore_ascii_case("content-encoding")
                        || name.eq_ignore_ascii_case("content-length")
                        || name.eq_ignore_ascii_case("transfer-encoding")
                })
            })
            .collect();
        let mut request = json!({
            "requestId": request_id,
            "responseCode": params["responseStatusCode"],
            "responseHeaders": headers,
        });
        if let Some(phrase) = params["responseStatusText"]
            .as_str()
            .filter(|phrase| !phrase.is_empty())
        {
            request["responsePhrase"] = json!(phrase);
        }
        if let Some(text) = body["body"].as_str() {
            if body["base64Encoded"].as_bool().unwrap_or(false) {
                request["body"] = json!(text);
            } else {
                request["body"] = json!(base64_encode(text.as_bytes()));
            }
        }
        match self.call("Fetch.fulfillRequest", request, self.browser.call_timeout) {
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = self.call(
                    "Fetch.continueRequest",
                    json!({"requestId": request_id}),
                    self.browser.call_timeout,
                );
                Err(e)
            }
        }
    }

    /// A paused response: drop cookies when cookies are off, add the default
    /// document encoding when the page does not declare one, and grant the
    /// cross-origin headers that `allowUniversalAccessFromFileURLs` disables
    /// web security for.
    fn continue_response(&self, params: &Value) {
        if self.cookies_blocked.load(Ordering::SeqCst) {
            self.discard_stored_cookies();
        }
        let request_id = &params["requestId"];
        let url = params
            .pointer("/request/url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let http = url.starts_with("http://") || url.starts_with("https://");
        let resource_type = params["resourceType"].as_str().unwrap_or("");
        let mut headers: Vec<Value> = params["responseHeaders"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut changed = false;
        if self.cookies_blocked.load(Ordering::SeqCst) {
            let before = headers.len();
            headers.retain(|header| {
                !header["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("speculation-rules"))
            });
            changed |= headers.len() != before;
        }
        let mut fulfill_body = None;
        if http {
            if self.allow_universal_access_from_file_urls() == Some(true)
                && self.frame_document_is_file(params["frameId"].as_str())
            {
                changed |= add_universal_cors_headers(&mut headers, params);
            }
            let status_code = params["responseStatusCode"].as_u64().unwrap_or(0);
            if resource_type == "Document" && (200..300).contains(&status_code) && status_code != 204 {
                if let Some((updated, body)) = self.inject_default_charset(request_id, &headers) {
                    headers = updated;
                    fulfill_body = Some(body);
                }
            }
        }
        let result = if let Some(body) = fulfill_body.as_ref() {
            self.fulfill_with_default_charset(request_id, params, headers, body)
        } else if changed {
            self.call(
                "Fetch.continueResponse",
                json!({
                    "requestId": request_id,
                    "responseCode": params["responseStatusCode"],
                    "responseHeaders": headers,
                }),
                self.browser.call_timeout,
            )
            .map(|_| ())
        } else {
            self.call(
                "Fetch.continueRequest",
                json!({"requestId": request_id}),
                self.browser.call_timeout,
            )
            .map(|_| ())
        };
        if let Err(e) = result {
            eprintln!("raydo-webview: continuing a paused response failed: {e}");
        }
    }

    pub(crate) fn arm_popup_paused(
        &self,
        session: &str,
        cookies_blocked: bool,
    ) -> Result<EngineSettings> {
        let settings = self.popup_initial_settings();
        if cookies_blocked {
            engine_block_cookies(&self.browser, session, true)?;
        }
        self.browser.cdp.call(
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            Some(session),
            self.browser.call_timeout,
        )?;
        Ok(settings)
    }

    fn install_dom_storage_default_script(&self) -> Result<()> {
        if self
            .engine_settings
            .lock()
            .expect("engine settings")
            .dom_storage_enabled
        {
            return Ok(());
        }
        let res = self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": DOM_STORAGE_DISABLE_SOURCE}),
            self.browser.call_timeout,
        )?;
        self.engine_settings
            .lock()
            .expect("engine settings")
            .dom_storage_script = res["identifier"].as_str().map(str::to_string);
        Ok(())
    }

    pub(crate) fn install_deferred_view(&self) -> Result<()> {
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
            ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
            ("Runtime.enable", json!({})),
            ("Runtime.addBinding", json!({"name": bridge::WEBAPI_BINDING})),
            ("DOM.enable", json!({})),
            ("Accessibility.enable", json!({})),
            ("Log.enable", json!({})),
            (
                "Emulation.setDefaultBackgroundColorOverride",
                json!({"color": {"r": 0, "g": 0, "b": 0, "a": 0}}),
            ),
            (
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                    "filter": [{"type": "worker"}, {"type": "service_worker"}],
                }),
            ),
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
        self.install_webapi_shims()?;
        self.install_dom_storage_default_script()?;
        self.timers_ready.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn timers_ready(&self) -> bool {
        self.timers_ready.load(Ordering::SeqCst)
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

    /// `blockNetworkLoads` refuses this URL unless the app answers it.
    pub(crate) fn network_load_blocked(&self, url: &str) -> bool {
        (url.starts_with("http://") || url.starts_with("https://")) && self.blocks_network_loads()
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

    /// Enable request interception on a paused service worker target and let it
    /// run. Its paused requests are drained by [`View::pump_once`] like the page's.
    pub(crate) fn attach_service_worker(&self, session: &str) -> Result<()> {
        let blocked = self.cookies_blocked.load(Ordering::SeqCst);
        if blocked {
            engine_block_worker(&self.browser, session)?;
        }
        let patterns = if blocked {
            json!([
                {"urlPattern": "*", "requestStage": "Request"},
                {"urlPattern": "*", "requestStage": "Response"}
            ])
        } else {
            json!([{"urlPattern": "*", "requestStage": "Request"}])
        };
        self.browser.cdp.call(
            "Fetch.enable",
            json!({"patterns": patterns}),
            Some(session),
            self.browser.call_timeout,
        )?;
        {
            let mut sessions = self
                .service_worker_sessions
                .lock()
                .expect("service worker sessions");
            if !sessions.iter().any(|known| known == session) {
                sessions.push(session.to_string());
            }
        }
        self.browser.cdp.send(
            "Runtime.runIfWaitingForDebugger",
            json!({}),
            Some(session),
        )?;
        Ok(())
    }

    pub(crate) fn detach_service_worker(&self, session: &str) {
        self.service_worker_sessions
            .lock()
            .expect("service worker sessions")
            .retain(|known| known != session);
        self.request_sessions
            .lock()
            .expect("request sessions")
            .retain(|_, owner| owner != session);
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
        if self.viewport_options().overview {
            self.apply_overview_scale()?;
        }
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
        self.wait_prior_renders();
        let wait = self.run_navigation_ticket(ticket, || self.begin_navigation(url, None))?;
        self.finish_navigation(wait)
    }

    pub fn load_url(&self, url: &str) -> Result<Value> {
        let ticket = self.reserve_navigation_ticket();
        map_load_outcome(self.load_url_with_ticket(url, ticket))
    }

    fn fetch_pauses_navigation(&self, url: &str) -> bool {
        if self.intercept_all.load(Ordering::SeqCst) || self.main_request_armed() {
            return true;
        }
        if url.starts_with("file://") || url.starts_with("content://") {
            return true;
        }
        let settings = self.engine_settings.lock().expect("engine settings");
        let block_loads = settings.block_network_loads;
        let mode = settings.mixed_content_mode;
        drop(settings);
        if block_loads && (url.starts_with("http://") || url.starts_with("https://")) {
            return true;
        }
        mode != 0 && url.starts_with("http://") && self.mixed_patterns.load(Ordering::SeqCst)
    }

    fn begin_navigation(
        &self,
        url: &str,
        base_url: Option<&str>,
    ) -> Result<PendingNavigation> {
        self.sync_page_scripts_if_pending()?;
        *self.last_input.lock().expect("last input") = None;
        let restricting = base_url.filter(|b| !b.is_empty()).unwrap_or(url);
        if is_restricting_document(restricting) {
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
        let reset_scale = self.viewport_options().overview
            || (*self.page_scale.lock().expect("page scale") - 1.0).abs() > f64::EPSILON;
        if reset_scale {
            self.call(
                "Emulation.setPageScaleFactor",
                json!({"pageScaleFactor": 1.0}),
                self.browser.call_timeout,
            )?;
            *self.page_scale.lock().expect("page scale") = 1.0;
        }
        if self.nav.supersede_same_url(url) {
            let _ = self.call("Page.stopLoading", json!({}), self.browser.call_timeout);
        }
        let t0 = Instant::now();
        let deadline = t0 + self.browser.nav_timeout;
        let cdp_id = self.browser.cdp.reserve_id();
        let ticket_deferred = self.fetch_pauses_navigation(url);
        let call = self
            .nav
            .submit_call(url, base_url, cdp_id, deadline, ticket_deferred, || {
                self.browser.cdp.send_ordered_with_id(
                    cdp_id,
                    "Page.navigate",
                    json!({"url": url}),
                    Some(&self.cdp_session),
                )
            })?;
        self.nav.wait_ticket_release(call.id, deadline);
        Ok(PendingNavigation { call, t0, deadline })
    }

    pub fn set_hang_callback(&self, cb: Arc<dyn Fn(bool) + Send + Sync>) {
        *self.hang_cb.lock().expect("hang cb") = Some(cb);
    }

    pub(crate) fn begin_js_call(&self, call_id: &str) {
        self.js_calls
            .lock()
            .expect("js calls")
            .insert(call_id.to_string());
    }

    pub(crate) fn end_js_call(&self, call_id: &str) {
        let mut calls = self.js_calls.lock().expect("js calls");
        calls.remove(call_id);
        if calls.is_empty() {
            self.js_calls_cv.notify_all();
        }
    }

    pub(crate) fn clear_js_calls(&self) {
        self.js_calls.lock().expect("js calls").clear();
        self.js_calls_cv.notify_all();
    }

    fn should_report_hang(&self) -> bool {
        !self.dialog_open.load(Ordering::SeqCst)
            && self.visible.load(Ordering::SeqCst)
            && !self.closed.load(Ordering::SeqCst)
    }

    fn emit_hang(&self, unresponsive: bool) {
        if unresponsive {
            self.unresponsive.store(true, Ordering::SeqCst);
        } else if !self.unresponsive.swap(false, Ordering::SeqCst) {
            return;
        }
        let cb = self.hang_cb.lock().expect("hang cb").clone();
        if let Some(cb) = cb {
            cb(unresponsive);
        }
    }

    fn wait_js_calls_if_active(&self, deadline: Instant) {
        let mut calls = self.js_calls.lock().expect("js calls");
        while !calls.is_empty() && !self.closed.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, timed_out) = self
                .js_calls_cv
                .wait_timeout(calls, left.min(HANG_TIMEOUT))
                .expect("js calls wait");
            calls = next;
            if timed_out.timed_out() && !calls.is_empty() && self.should_report_hang() {
                drop(calls);
                self.emit_hang(true);
                calls = self.js_calls.lock().expect("js calls");
            }
        }
        drop(calls);
        self.emit_hang(false);
    }

    fn call_with_hang(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let reply = self.send(method, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.emit_hang(false);
                return Err(CdpError::Timeout(timeout, method.to_string()).into());
            }
            match reply.wait_shared(left.min(HANG_TIMEOUT)) {
                Ok(val) => {
                    self.wait_js_calls_if_active(deadline);
                    return Ok(val);
                }
                Err(CdpError::Timeout(..)) => {
                    if self.closed.load(Ordering::SeqCst) {
                        self.emit_hang(false);
                        return Err(CdpError::PipeClosed.into());
                    }
                    if self.should_report_hang() {
                        self.emit_hang(true);
                    }
                }
                Err(err) => {
                    self.emit_hang(false);
                    return Err(err.into());
                }
            }
        }
    }

    fn finish_navigation(&self, pending: PendingNavigation) -> Result<LoadOutcome> {
        let outcome = loop {
            let left = pending.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.emit_hang(false);
                break self.nav.timeout(&pending.call, Instant::now());
            }
            match pending.call.slot.wait(left.min(HANG_TIMEOUT)) {
                Some(outcome) => {
                    self.emit_hang(false);
                    break outcome;
                }
                None => {
                    if self.closed.load(Ordering::SeqCst) {
                        self.emit_hang(false);
                        break self.nav.timeout(&pending.call, Instant::now());
                    }
                    if self.should_report_hang() {
                        self.emit_hang(true);
                    }
                }
            }
        };
        match outcome {
            NavOutcome::Loaded { url, title } => {
                let _ = self.retry_pending_viewport();
                // A new document lays out at its own width, so `loadWithOverviewMode`
                // re-fits it (Chromium's own `WebView` does the same on `onPageFinished`).
                if self.viewport_options().overview && !self.viewport_state.is_pending() {
                    self.apply_overview_scale()?;
                }
                Ok(LoadOutcome::Loaded(json!({
                    "url": url,
                    "title": title,
                    "loadMs": round1(pending.t0.elapsed().as_secs_f64() * 1000.0),
                })))
            }
            NavOutcome::Failed {
                code: err_code,
                message,
            } => Err(Error::proto(err_code, message)),
            NavOutcome::Aborted(message) => Ok(LoadOutcome::Aborted(message)),
        }
    }

    pub fn load_data(
        &self,
        data: &str,
        mime: &str,
        encoding: &str,
        base_url: Option<&str>,
    ) -> Result<Value> {
        self.wait_prior_renders();
        let inject_base = base_url.filter(|base| {
            !base.is_empty()
                && !base.to_ascii_lowercase().starts_with("data:")
                && mime.to_ascii_lowercase().contains("html")
        });
        let url = match encoding {
            "base64" => {
                if let Some(base) = inject_base {
                    let bytes = base64_decode(data).ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "loadData: invalid base64 data")
                    })?;
                    let injected = inject_base_tag(&String::from_utf8_lossy(&bytes), base);
                    format!("data:{mime};base64,{}", base64_encode(injected.as_bytes()))
                } else {
                    format!("data:{mime};base64,{data}")
                }
            }
            "dataurl" => {
                let payload = match inject_base {
                    Some(base) => inject_base_tag(data, base),
                    None => data.to_string(),
                };
                format!("data:{mime},{payload}")
            }
            "utf8" | "utf-8" => {
                let payload = match inject_base {
                    Some(base) => inject_base_tag(data, base),
                    None => data.to_string(),
                };
                let b64 = base64_encode(payload.as_bytes());
                format!("data:{mime};base64,{b64}")
            }
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("encoding {other:?} (use utf8, base64 or dataurl)"),
                ))
            }
        };
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || self.begin_navigation(&url, base_url))?;
        map_load_outcome(self.finish_navigation(wait))
    }

    pub fn reload(&self) -> Result<()> {
        self.call("Page.reload", json!({}), self.browser.call_timeout)?;
        Ok(())
    }

    /// Cancel a link the app overrode. An explicit load the engine has not
    /// answered already replaces that link (`view.loadUrl(url); return true`),
    /// so stopping then would only abort the app's own load.
    pub fn cancel_overridden_navigation(&self) -> Result<()> {
        let Some(stop) = self
            .nav
            .submit_override_stop(|| self.send("Page.stopLoading", json!({})))
        else {
            return Ok(());
        };
        stop?.wait(self.browser.call_timeout)?;
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        self.call("Page.stopLoading", json!({}), self.browser.call_timeout)?;
        Ok(())
    }

    /// Clear the HTTP cache for this view's `BrowserContext` with the command
    /// proven by W0 (`Network.clearBrowserCache` on a target in that context).
    ///
    /// `includeDiskFiles` is Android's flag:
    /// Raydo Session contexts have a memory-only HTTP cache, so both boolean
    /// values evict the context's cached responses. A navigation ticket waits
    /// for an earlier pending load to settle and makes a later navigation wait
    /// for the real CDP clear to finish; cookies, DOM storage and history are
    /// untouched.
    pub fn clear_cache(&self, include_disk_files: bool) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::proto(code::NO_VIEW, "the view is closed"));
        }
        let ticket = self.reserve_navigation_ticket();
        self.run_navigation_ticket(ticket, || {
            let deadline = Instant::now() + self.browser.nav_timeout + Duration::from_secs(1);
            self.nav.wait_pending_loads(deadline)?;
            if self.closed.load(Ordering::SeqCst) {
                return Err(Error::proto(code::NO_VIEW, "the view is closed"));
            }
            self.call(
                "Network.clearBrowserCache",
                json!({}),
                self.browser.call_timeout,
            )
            .map_err(|e| {
                if e.is_target_loss() {
                    Error::proto(
                        code::NO_VIEW,
                        format!("view {} target is gone: {e}", self.id),
                    )
                } else {
                    e
                }
            })?;
            Ok(())
        })?;
        Ok(json!({
            "view": self.id,
            "includeDiskFiles": include_disk_files,
            "cleared": true,
        }))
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

    pub fn allow_content_access(&self) -> Option<bool> {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .allow_content_access
    }

    pub fn allow_universal_access_from_file_urls(&self) -> Option<bool> {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .allow_universal_access_from_file_urls
    }

    pub fn default_text_encoding_name(&self) -> String {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .default_text_encoding_name
            .clone()
    }

    pub fn media_playback_requires_user_gesture(&self) -> bool {
        self.engine_settings
            .lock()
            .expect("engine settings")
            .media_playback_requires_user_gesture
    }

    fn grant_media_user_gesture(&self, context_id: Option<i64>) {
        let mut params = json!({"expression": "void 0", "userGesture": true});
        if let Some(id) = context_id {
            params["contextId"] = json!(id);
        }
        let _ = self.call("Runtime.evaluate", params, self.browser.call_timeout);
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
            self.allow_content_access(),
            self.allow_universal_access_from_file_urls(),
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
            self.allow_content_access(),
            self.allow_universal_access_from_file_urls(),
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
    /// The pinned headless shell has no command that changes page visibility:
    /// `Page.setWebLifecycleState` accepts only `frozen`/`active`, leaves
    /// `document.visibilityState` `visible` and timers running, and leaves the
    /// compositor stuck after the transition (measured: Joplin's startup
    /// hide/show blanked every later frame); focus and target options change
    /// focus only.
    pub fn set_visibility(&self, visible: bool, window_visible: bool) -> Result<()> {
        self.visible
            .store(visible && window_visible, Ordering::SeqCst);
        Ok(())
    }

    pub fn set_network_available(&self, available: bool) -> Result<()> {
        self.call("Network.enable", json!({}), self.browser.call_timeout)?;
        self.call(
            "Network.emulateNetworkConditions",
            json!({
                "offline": !available,
                "latency": 0,
                "downloadThroughput": -1,
                "uploadThroughput": -1
            }),
            self.browser.call_timeout,
        )?;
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
                    self.script_disabled.store(!enabled, Ordering::SeqCst);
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
                    if next.cache_mode != mode {
                        cache_changed = true;
                    }
                    next.cache_mode = mode;
                    applied.push(key.clone());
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
                "javaScriptCanOpenWindowsAutomatically" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "javaScriptCanOpenWindowsAutomatically must be a boolean",
                        )
                    })?;
                    self.popups.lock().expect("popups").block_automatic = !on;
                    next.java_script_can_open_windows_automatically = on;
                    applied.push(key.clone());
                }
                "mixedContentMode" => {
                    let mode = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "mixedContentMode must be an integer")
                    })?;
                    let effective = if (0..=2).contains(&mode) { mode } else { 1 };
                    if next.mixed_content_mode != effective {
                        fetch_changed = true;
                    }
                    next.mixed_content_mode = effective;
                    applied.push(key.clone());
                }
                "allowContentAccess" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "allowContentAccess must be a boolean")
                    })?;
                    next.allow_content_access = Some(on);
                    applied.push(key.clone());
                }
                "allowUniversalAccessFromFileURLs" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "allowUniversalAccessFromFileURLs must be a boolean",
                        )
                    })?;
                    if next.allow_universal_access_from_file_urls != Some(on) {
                        fetch_changed = true;
                    }
                    next.allow_universal_access_from_file_urls = Some(on);
                    applied.push(key.clone());
                }
                "mediaPlaybackRequiresUserGesture" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "mediaPlaybackRequiresUserGesture must be a boolean",
                        )
                    })?;
                    next.media_playback_requires_user_gesture = on;
                    applied.push(key.clone());
                }
                "defaultTextEncodingName" => {
                    let encoding = value.as_str().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "defaultTextEncodingName must be a string",
                        )
                    })?;
                    next.default_text_encoding_name = encoding.to_string();
                    if !next.default_text_encoding_set {
                        next.default_text_encoding_set = true;
                        fetch_changed = true;
                    }
                    applied.push(key.clone());
                }
                "minimumFontSize" | "minimumLogicalFontSize" => {
                    let size = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, format!("{key} must be an integer"))
                    })?;
                    let clamped = size.clamp(1, 72);
                    if key == "minimumFontSize" {
                        next.minimum_font_size = clamped;
                    } else {
                        next.minimum_logical_font_size = clamped;
                    }
                    applied.push(key.clone());
                }
                "layoutAlgorithm" => {
                    let algorithm = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "layoutAlgorithm must be an integer")
                    })?;
                    if (0..=3).contains(&algorithm) {
                        next.layout_algorithm = algorithm;
                        applied.push(key.clone());
                    } else {
                        rejected.push(key.clone());
                    }
                }
                "needInitialFocus" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "needInitialFocus must be a boolean")
                    })?;
                    next.need_initial_focus = on;
                    applied.push(key.clone());
                }
                "offscreenPreRaster" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "offscreenPreRaster must be a boolean")
                    })?;
                    next.offscreen_pre_raster = on;
                    applied.push(key.clone());
                }
                "safeBrowsingEnabled" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "safeBrowsingEnabled must be a boolean")
                    })?;
                    next.safe_browsing_enabled = Some(on);
                    applied.push(key.clone());
                }
                "disabledActionModeMenuItems" => {
                    let items = value.as_i64().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "disabledActionModeMenuItems must be an integer",
                        )
                    })?;
                    next.disabled_action_mode_menu_items = items;
                    applied.push(key.clone());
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
                    if next.text_zoom != zoom {
                        next.text_zoom = zoom;
                        text_zoom_changed = true;
                    }
                    applied.push(key.clone());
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
                "prefersColorSchemeDark" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "prefersColorSchemeDark must be a boolean",
                        )
                    })?;
                    next.prefers_color_scheme_dark = on;
                    applied.push(key.clone());
                }
                "algorithmicDarkeningAllowed" => {
                    let on = value.as_bool().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "algorithmicDarkeningAllowed must be a boolean",
                        )
                    })?;
                    next.algorithmic_darkening_allowed = on;
                    applied.push(key.clone());
                }
                "forceDark" => {
                    let mode = value.as_i64().ok_or_else(|| {
                        Error::proto(code::BAD_REQUEST, "forceDark must be an integer")
                    })?;
                    if (0..=2).contains(&mode) {
                        next.force_dark = mode;
                        applied.push(key.clone());
                    } else {
                        rejected.push(key.clone());
                    }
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
        let image_changed = prev.image_mode() != next.image_mode();
        let file_iframe_changed = prev.file_iframe_access_allowed()
            != next.file_iframe_access_allowed();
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
            if (next.cache_mode == 3) != (prev.cache_mode == 3) {
                self.call(
                    "Network.emulateNetworkConditions",
                    json!({
                        "offline": next.cache_mode == 3,
                        "latency": 0,
                        "downloadThroughput": -1,
                        "uploadThroughput": -1,
                    }),
                    self.browser.call_timeout,
                )?;
            }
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
        if next.dom_storage_enabled {
            if let Some(id) = next.dom_storage_script.take() {
                self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                )?;
            }
        } else if next.dom_storage_script.is_none() {
            let res = self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": true, "source": DOM_STORAGE_DISABLE_SOURCE}),
                self.browser.call_timeout,
            )?;
            next.dom_storage_script = res["identifier"].as_str().map(str::to_string);
        }
        if text_zoom_changed {
            let effective = if next.text_zoom > 0 { next.text_zoom } else { 100 };
            next.text_zoom_script =
                self.set_text_zoom_style(effective, prev.text_zoom_script.as_deref())?;
        }
        if wide_changed || overview_changed {
            *self.viewport_options.lock().expect("viewport options") = viewport;
        }
        let reset_zoom = support_zoom_changed && !next.support_zoom;
        let auto_popup_changed = prev.java_script_can_open_windows_automatically
            != next.java_script_can_open_windows_automatically;
        if popup_changed || auto_popup_changed {
            if let Some(id) = prev.popup_block_script.as_deref() {
                let _ = self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                );
                next.popup_block_script = None;
            }
            for restore in [POPUP_RESTORE_SOURCE, AUTO_POPUP_RESTORE_SOURCE] {
                let _ = self.call(
                    "Runtime.evaluate",
                    json!({"expression": restore}),
                    self.browser.call_timeout,
                );
            }
            let block_source = if !next.support_multiple_windows {
                Some(POPUP_BLOCK_SOURCE)
            } else if !next.java_script_can_open_windows_automatically {
                Some(AUTO_POPUP_BLOCK_SOURCE)
            } else {
                None
            };
            if let Some(source) = block_source {
                let res = self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"runImmediately": true, "source": source}),
                    self.browser.call_timeout,
                )?;
                next.popup_block_script = res["identifier"].as_str().map(str::to_string);
            }
        }
        if image_changed {
            if let Some(id) = prev.image_script.as_deref() {
                let _ = self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                );
                next.image_script = None;
            }
            let source = IMAGE_CONTROL_TEMPLATE.replace("__RAYDO_MODE__", next.image_mode());
            let res = self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": true, "source": source}),
                self.browser.call_timeout,
            )?;
            next.image_script = res["identifier"].as_str().map(str::to_string);
        }
        if file_iframe_changed {
            if let Some(id) = prev.file_iframe_script.as_deref() {
                let _ = self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                );
                next.file_iframe_script = None;
            }
            if next.file_iframe_access_allowed() {
                let res = self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"runImmediately": true, "source": FILE_IFRAME_ACCESS_SOURCE}),
                    self.browser.call_timeout,
                )?;
                next.file_iframe_script = res["identifier"].as_str().map(str::to_string);
            } else {
                let _ = self.call(
                    "Runtime.evaluate",
                    json!({"expression": FILE_IFRAME_ACCESS_UNDO_SOURCE}),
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
        let grant_media_gesture = !next.media_playback_requires_user_gesture
            && prev.media_playback_requires_user_gesture;
        let dark_changed = prev.prefers_color_scheme_dark != next.prefers_color_scheme_dark
            || prev.algorithmic_darkening_allowed != next.algorithmic_darkening_allowed
            || prev.force_dark != next.force_dark;
        let dark = next.prefers_color_scheme_dark;
        let darken = dark && (next.algorithmic_darkening_allowed || next.force_dark == 2);
        let mut dark_script = next.dark_default_script.clone();
        *self.engine_settings.lock().expect("engine settings") = next;
        if grant_media_gesture {
            self.grant_media_user_gesture(None);
        }
        if dark_changed {
            self.call(
                "Emulation.setEmulatedMedia",
                json!({"features": [{
                    "name": "prefers-color-scheme",
                    "value": if dark { "dark" } else { "light" }
                }]}),
                self.browser.call_timeout,
            )?;
            self.call(
                "Emulation.setAutoDarkModeOverride",
                json!({"enabled": darken}),
                self.browser.call_timeout,
            )?;
            if let Some(id) = dark_script.take() {
                let _ = self.call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    self.browser.call_timeout,
                );
            }
            let _ = self.call(
                "Runtime.evaluate",
                json!({"expression": DARK_LIGHT_DEFAULT_UNDO}),
                self.browser.call_timeout,
            );
            if dark {
                let source = DARK_DEFAULT_SOURCE.replace(
                    "__RAYDO_COLOR_SCHEME__",
                    if darken { "dark" } else { "light" },
                );
                let res = self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"runImmediately": true, "source": source}),
                    self.browser.call_timeout,
                )?;
                dark_script = res["identifier"].as_str().map(str::to_string);
            }
        }
        self.engine_settings
            .lock()
            .expect("engine settings")
            .dark_default_script = dark_script;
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
        self.layout_metrics(false)
    }

    /// Content size, scroll offset (display pixels) and page scale from the
    /// engine. A page with an open dialog cannot answer.
    pub fn layout_metrics(&self, pumped: bool) -> Result<Value> {
        if self.dialog_open.load(Ordering::SeqCst)
            || !self.pending_auth.lock().expect("pending auth").is_empty()
            || !self.pending_ssl.lock().expect("pending ssl").is_empty()
        {
            return Err(Error::proto(code::TIMEOUT, "the page has an open dialog"));
        }
        let m = if pumped {
            self.pumped_call("Page.getLayoutMetrics", json!({}), self.browser.call_timeout)?
        } else {
            self.call("Page.getLayoutMetrics", json!({}), self.browser.call_timeout)?
        };
        let d = self.viewport().density;
        let content = &m["contentSize"];
        let vv = &m["visualViewport"];
        let f = |v: &Value, key: &str| v[key].as_f64().unwrap_or(0.0);
        Ok(json!({
            "contentWidth": round1(f(content, "width") * d),
            "contentHeight": round1(f(content, "height") * d),
            "scrollX": round1(f(vv, "pageX") * d),
            "scrollY": round1(f(vv, "pageY") * d),
            "contentCssWidth": f(content, "width"),
            "contentCssHeight": f(content, "height"),
            "scale": *self.page_scale.lock().expect("page scale"),
        }))
    }

    /// A page call on the thread that also answers paused requests. The engine holds
    /// page calls back while a new document waits for its request or a dialog is open,
    /// so this one gives up when the queue holds one of them.
    fn pumped_call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let reply = self.send(method, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::proto(
                    code::TIMEOUT,
                    format!("{method} did not answer within {timeout:?}"),
                ));
            }
            match reply.wait_shared(left.min(Duration::from_millis(10))) {
                Err(CdpError::Timeout(..)) => {
                    if !self.pending_auth.lock().expect("pending auth").is_empty()
                        || !self.pending_ssl.lock().expect("pending ssl").is_empty()
                        || self.events.holds(|event| {
                            event["method"] == "Page.javascriptDialogOpening"
                                || event["method"] == "Fetch.authRequired"
                                || event["method"] == "Security.certificateError"
                                || (event["method"] == "Fetch.requestPaused"
                                    && event["params"]["resourceType"] == "Document")
                        })
                    {
                        return Err(Error::proto(code::TIMEOUT, "the page cannot answer now"));
                    }
                }
                other => return Ok(other?),
            }
        }
    }

    /// The metrics for a View that takes its height from the page. The engine
    /// reports at least the viewport height, so a page that fills the viewport is
    /// measured by its content instead.
    pub fn content_metrics(&self) -> Result<Value> {
        let mut metrics = self.layout_metrics(false)?;
        let script = r#"(() => {
            const root = document.documentElement, body = document.body;
            if (!root || !body) return null;
            const full = root.getBoundingClientRect();
            if (full.height > innerHeight + 0.5) return Math.ceil(full.height);
            const range = document.createRange();
            range.selectNodeContents(body);
            const style = getComputedStyle(body);
            const bottom = range.getBoundingClientRect().bottom - full.top
                + parseFloat(style.paddingBottom) + parseFloat(style.marginBottom);
            return Math.max(0, Math.ceil(bottom));
        })()"#;
        let res = self.call(
            "Runtime.evaluate",
            json!({"expression": script, "returnByValue": true}),
            self.browser.call_timeout,
        )?;
        if let Some(height) = res["result"]["value"].as_f64() {
            metrics["preferredCssHeight"] = json!(height);
        }
        Ok(metrics)
    }

    /// `view.focusChanged` (v1.1): whether the page has a focused editable
    /// field, so the guest can answer `onCheckIsTextEditor` and open a real IME
    /// connection. The report is the page's own `document.activeElement`.
    pub fn focus_report(&self, pumped: bool) -> Result<Value> {
        if self.dialog_open.load(Ordering::SeqCst)
            || !self.pending_auth.lock().expect("pending auth").is_empty()
            || !self.pending_ssl.lock().expect("pending ssl").is_empty()
        {
            return Err(Error::proto(code::TIMEOUT, "the page has an open dialog"));
        }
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
        let params = json!({"expression": script, "returnByValue": true});
        let res = if pumped {
            self.pumped_call("Runtime.evaluate", params, self.browser.call_timeout)?
        } else {
            self.call("Runtime.evaluate", params, self.browser.call_timeout)?
        };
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
        if entries.len() == 1 && entries[0]["url"].as_str() == Some("about:blank") {
            return Ok((Vec::new(), -1));
        }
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
            "clear" => return self.clear_history(),
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("history action {other:?} (back|forward)"),
                ))
            }
        };
        self.history_go(delta)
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
        let _evaluate_guard = self.evaluate_lock.lock().expect("evaluate lock");
        let temporarily_enabled = self.script_disabled.load(Ordering::SeqCst);
        if temporarily_enabled {
            self.call(
                "Emulation.setScriptExecutionDisabled",
                json!({"value": false}),
                self.browser.call_timeout,
            )?;
        }
        let evaluated = self.call(
            "Runtime.evaluate",
            params,
            timeout + Duration::from_secs(1),
        );
        if temporarily_enabled {
            let _ = self.call(
                "Emulation.setScriptExecutionDisabled",
                json!({"value": true}),
                self.browser.call_timeout,
            );
        }
        let res = evaluated?;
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

    /// `WebView.createPrintDocumentAdapter`: render the current document to PDF
    /// with the engine's own print pipeline (`Page.printToPDF`). The guest owns
    /// the Android `PrintDocumentAdapter` callbacks and file descriptor; the
    /// engine answers the PDF bytes.
    pub fn print_to_pdf(&self, options: &Value) -> Result<Value> {
        let mut params = json!({"printBackground": true, "preferCSSPageSize": false});
        const ALLOWED: &[&str] = &[
            "paperWidth",
            "paperHeight",
            "marginTop",
            "marginBottom",
            "marginLeft",
            "marginRight",
            "pageRanges",
            "scale",
            "printBackground",
        ];
        if let Some(obj) = options.as_object() {
            for (key, value) in obj {
                if ALLOWED.contains(&key.as_str()) && !value.is_null() {
                    params[key] = value.clone();
                }
            }
        }
        let res = self.call("Page.printToPDF", params, Duration::from_secs(60))?;
        let data = res["data"]
            .as_str()
            .ok_or_else(|| Error::proto(code::INTERNAL, "Page.printToPDF returned no data"))?;
        if !data.starts_with("JVBERi") {
            return Err(Error::proto(
                code::INTERNAL,
                "Page.printToPDF returned a document that is not a PDF",
            ));
        }
        Ok(json!({"data": data}))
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
    pub(crate) fn note_render_queued(&self) {
        let mut g = self.render_ops.lock().expect("render ops");
        g.0 += 1;
    }

    pub(crate) fn note_render_done(&self) {
        let mut g = self.render_ops.lock().expect("render ops");
        g.1 += 1;
        self.render_ops_cv.notify_all();
    }

    fn wait_prior_renders(&self) {
        let deadline = Instant::now() + self.browser.frame_timeout;
        let mut g = self.render_ops.lock().expect("render ops");
        let target = g.0;
        while g.1 < target {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, _) = self
                .render_ops_cv
                .wait_timeout(g, left)
                .expect("render ops wait");
            g = next;
        }
    }

    pub fn render(&self, format: &str, timeout: Duration) -> Result<Arc<FrameData>> {
        self.render_with(format, timeout, FramePriority::Pull)
    }

    /// A frame the input path needs (tap/touch/key/setFocus): granted ahead of
    /// guest pull frames, still behind at most the attempt already running.
    pub fn render_input(&self, timeout: Duration) -> Result<Arc<FrameData>> {
        self.render_with("png", timeout, FramePriority::Input)
    }

    /// Render a frame for `format` under the fair gate.
    ///
    /// The pending viewport is applied before the gate is taken, so a slow
    /// page's viewport retry cannot hold the engine or block other views. With
    /// more than one open view, a short main-thread probe skips `beginFrame`
    /// for a page that is busy in script: a guest pull gets its last real frame,
    /// and an input frame waits for the page to answer before asking for the
    /// compositor frame the page must produce for the gesture.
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
        let deadline = Instant::now() + timeout;
        self.retry_pending_viewport()?;
        let probe = self.browser.frames.open_views() > 1
            && !self.dialog_open.load(Ordering::SeqCst)
            && self.pending_auth.lock().expect("pending auth").is_empty()
            && self.pending_ssl.lock().expect("pending ssl").is_empty();
        if probe {
            let blocking = priority == FramePriority::Input || self.frames.latest().is_none();
            let steady = priority == FramePriority::Pull;
            let mut ready = false;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                if !self.await_frame_probe(left.min(FRAME_PROBE_WAIT)) {
                    if !blocking {
                        break;
                    }
                    continue;
                }
                if steady {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    std::thread::sleep(FRAME_PROBE_STEADY.min(left));
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero()
                        || !self.await_frame_probe(left.min(FRAME_PROBE_WAIT))
                    {
                        if !blocking {
                            break;
                        }
                        continue;
                    }
                }
                ready = true;
                break;
            }
            if !ready {
                if blocking {
                    return Err(Error::proto(
                        code::TIMEOUT,
                        format!(
                            "render: view {} page main thread did not answer within {timeout:?}",
                            self.uid
                        ),
                    ));
                }
                if let Some((png, _, _)) = self.frames.latest() {
                    return Ok(Arc::new(self.frame_data(png, false, 0.0)));
                }
            }
        }
        self.browser
            .frames
            .pull(self.uid, priority, timeout, |ctx| self.begin_frame(ctx))
    }

    fn await_frame_probe(&self, wait: Duration) -> bool {
        let mut slot = self.frame_probe.lock().expect("frame probe");
        if slot.is_none() {
            match self.send("Runtime.evaluate", json!({"expression": "0"})) {
                Ok(reply) => *slot = Some(reply),
                Err(_) => return true,
            }
        }
        let Some(reply) = slot.as_ref() else {
            return true;
        };
        match reply.wait_shared(wait) {
            Ok(_) => {
                *slot = None;
                true
            }
            Err(CdpError::Timeout(..)) => false,
            Err(_) => {
                *slot = None;
                true
            }
        }
    }

    /// Exactly one `beginFrame` attempt (the gate bounds it and serialises it).
    ///
    /// The reply is awaited until the engine answers, so a second `beginFrame`
    /// never overlaps the first (the pinned engine crashes on overlapping
    /// `IssueExternalBeginFrame`). Preempting a running frame would overlap it
    /// with the input frame's request, so the page probe keeps a busy page out
    /// of `beginFrame` instead.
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
        if self.dialog_open.load(Ordering::SeqCst) {
            return self.last_frame_or_retry("the page has an open dialog".to_string(), 0.0);
        }
        // One `beginFrame` per view at a time, always: the request a previous
        // attempt left behind is drained (and its pixels kept) before a new one
        // is issued, because two outstanding frames for one page make the
        // engine's compositor fail. See [`View::pending_frame`].
        if let Some(outstanding) = self.pending_frame.lock().expect("pending frame").take() {
            match self.await_reply(&outstanding) {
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
                Err(Reply::Late) => {
                    // Still outstanding: keep it, and do **not** issue a second
                    // one for this page. The pull retries behind the other views
                    // and picks the frame up when the engine answers.
                    *self.pending_frame.lock().expect("pending frame") = Some(outstanding);
                    return Attempt::Retry(format!(
                        "view {}: the engine is still finishing the previous frame for this view",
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
        match self.await_reply(&reply) {
            Ok(res) => self.frame_from_begin_frame(&res, t0, ctx.final_attempt),
            Err(Reply::Late) => {
                *self.pending_frame.lock().expect("pending frame") = Some(reply);
                self.last_frame_or_retry(
                    format!(
                        "view {}: beginFrame did not answer within {:?}",
                        self.uid, self.browser.frame_timeout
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

    /// Await one `beginFrame` reply until the engine answers or the browser frame
    /// timeout expires (DevTools has no cancel: giving up means the reply arrives
    /// later, which is why it is handed back to [`View::pending_frame`] and
    /// drained, never overlapped).
    fn await_reply(&self, reply: &PendingReply) -> std::result::Result<Value, Reply> {
        let mut left = self.browser.frame_timeout;
        loop {
            let slice = left.min(Duration::from_millis(50)).max(Duration::from_millis(1));
            match reply.wait_shared(slice) {
                Ok(res) => return Ok(res),
                Err(CdpError::Timeout(..)) => {
                    left = left.saturating_sub(slice);
                    if left.is_zero() || self.dialog_open.load(Ordering::SeqCst) {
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
    /// `Another frame is pending` (an earlier attempt — this view's — is still
    /// finishing inside the engine). On the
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
        if self.dialog_open.load(Ordering::SeqCst) {
            return Err(Error::proto(code::TIMEOUT, "the page has an open dialog"));
        }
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
        self.mark_user_gesture();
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
                "raydo-webview: input {what} on view {} {} after {}ms",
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
                Err(CdpError::Timeout(..)) => {
                    if self.dialog_open.load(Ordering::SeqCst) {
                        return true;
                    }
                }
                Err(e) => {
                    eprintln!(
                        "raydo-webview: {what} on view {}: the ack failed: {e}",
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
        if kind == "touchEnd" {
            self.mark_user_gesture();
        }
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
        self.call_with_hang(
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
        typed: Option<&str>,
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
        self.mark_user_gesture();
        let (vk, named) = key_info(key);
        let text = typed.or(named);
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
                self.call_with_hang(
                    "Input.dispatchKeyEvent",
                    ev.clone(),
                    self.browser.call_timeout,
                )?;
                if action == "press" {
                    ev["type"] = json!("keyUp");
                    ev["text"] = json!("");
                    self.call_with_hang("Input.dispatchKeyEvent", ev, self.browser.call_timeout)?;
                }
            }
            "up" => {
                ev["type"] = json!("keyUp");
                self.call_with_hang("Input.dispatchKeyEvent", ev, self.browser.call_timeout)?;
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
        self.call_with_hang(
            "Input.insertText",
            json!({"text": text}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    /// The View's focus. The page keeps its active element, as on Android. A page
    /// with an open dialog cannot answer, and gets the focus back when it closes.
    pub fn set_focus(&self, focused: bool) -> Result<()> {
        if self.dialog_open.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.call(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": focused}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    /// `WebSettings.setNeedInitialFocus`: focus the first focusable page node
    /// when the View takes focus; a node keeps its focus when it already has one.
    pub fn focus_initial_node(&self) -> Result<bool> {
        let script = r#"(() => {
            const active = document.activeElement;
            if (active && active !== document.body && active !== document.documentElement) {
                return false;
            }
            const nodes = document.querySelectorAll(
                'a[href],area[href],button,input,select,textarea,summary,[tabindex],[contenteditable]');
            for (const el of nodes) {
                if (el.disabled || el.hidden || el.tabIndex < 0
                        || (el.tagName === 'INPUT' && el.type === 'hidden')) {
                    continue;
                }
                const style = getComputedStyle(el);
                if (style.display === 'none' || style.visibility === 'hidden') {
                    continue;
                }
                el.focus();
                if (document.activeElement === el) {
                    return true;
                }
            }
            return false;
        })()"#;
        let res = self.evaluate(script, self.browser.call_timeout, false)?;
        Ok(res["valueJson"].as_str() == Some("true"))
    }

    // --- Fetch interception ------------------------------------------------

    pub(crate) fn dialog_opened(&self) {
        self.dialog_open.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_reloading(&self) -> bool {
        self.reloading.load(Ordering::SeqCst)
    }

    /// Whether a paused request is the navigation of the main frame.
    pub(crate) fn is_main_frame_request(&self, resource_type: &str, frame_id: &str) -> bool {
        let main_frame = self.main_frame.lock().expect("main frame");
        resource_type == "Document" && main_frame.as_deref().is_none_or(|main| main == frame_id)
    }

    /// Chromium's transient user activation: an input in the last five seconds.
    pub(crate) fn has_user_gesture(&self) -> bool {
        const ACTIVATION: Duration = Duration::from_secs(5);
        let last = *self.last_input.lock().expect("last input");
        last.is_some_and(|at| at.elapsed() < ACTIVATION)
    }

    fn mark_user_gesture(&self) {
        *self.last_input.lock().expect("last input") = Some(Instant::now());
    }

    fn request_cdp_session(&self, request_id: &str) -> String {
        self.request_sessions
            .lock()
            .expect("request sessions")
            .remove(request_id)
            .unwrap_or_else(|| self.cdp_session.clone())
    }

    pub fn fulfill(
        &self,
        request_id: &str,
        body: &[u8],
        status: u16,
        reason: Option<&str>,
        mime: Option<&str>,
        mut headers: Value,
    ) -> Result<()> {
        let default_encoding = self.default_text_encoding_name();
        let mut effective_mime = mime.map(str::to_string);
        if effective_mime.is_none() {
            effective_mime = headers.as_object().and_then(|obj| {
                obj.iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                    .and_then(|(_, value)| value.as_str().map(str::to_string))
            });
        }
        if let Some(current) = effective_mime.clone() {
            let base = current.split(';').next().unwrap_or("").trim();
            if let Some(token) = charset_token(&default_encoding) {
                if mime_is_textual(base)
                    && !contains_ascii_ci(current.as_bytes(), "charset=")
                    && !declares_document_charset(body, base)
                {
                    let updated = format!("{}; charset={}", current.trim_end(), token);
                    if mime.is_some() {
                        effective_mime = Some(updated);
                    } else if let Some(obj) = headers.as_object_mut() {
                        for (name, value) in obj.iter_mut() {
                            if name.eq_ignore_ascii_case("content-type") {
                                *value = json!(updated);
                            }
                        }
                    }
                }
            }
        }
        let effective_mime = effective_mime;
        let mime = effective_mime.as_deref();
        let mut hdrs: Vec<Value> = mime
            .iter()
            .map(|mime| json!({"name": "content-type", "value": mime}))
            .collect();
        if let Some(obj) = headers.as_object() {
            for (k, v) in obj {
                if (self.cookies_blocked.load(Ordering::SeqCst)
                    && k.eq_ignore_ascii_case("set-cookie"))
                    || (mime.is_some() && k.eq_ignore_ascii_case("content-type"))
                {
                    continue;
                }
                if let Some(v) = v.as_str() {
                    hdrs.push(json!({"name": k, "value": v}));
                }
            }
        }
        let mut params = json!({
            "requestId": request_id,
            "responseCode": status,
            "responseHeaders": hdrs,
            "body": base64_encode(body),
        });
        if let Some(reason) = reason {
            params["responsePhrase"] = json!(reason);
        }
        let session = self.request_cdp_session(request_id);
        self.browser
            .cdp
            .call(
                "Fetch.fulfillRequest",
                params,
                Some(&session),
                self.browser.call_timeout,
            )
            .map_err(Error::from)?;
        Ok(())
    }

    pub fn continue_request(&self, request_id: &str, headers: &Value) -> Result<()> {
        let mut params = json!({"requestId": request_id});
        if let Some(url) = self.take_original_address(request_id) {
            params["url"] = json!(url);
        }
        if self.cookies_blocked.load(Ordering::SeqCst) {
            params["headers"] = json!(headers_without_cookies(headers));
        }
        let session = self.request_cdp_session(request_id);
        self.browser
            .cdp
            .call(
                "Fetch.continueRequest",
                params,
                Some(&session),
                self.browser.call_timeout,
            )
            .map_err(Error::from)?;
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
        let session = self.request_cdp_session(request_id);
        self.browser
            .cdp
            .call(
                "Fetch.failRequest",
                json!({"requestId": request_id, "errorReason": error_reason}),
                Some(&session),
                self.browser.call_timeout,
            )
            .map_err(Error::from)?;
        Ok(())
    }

    // --- event pump --------------------------------------------------------

    /// Drain the view's DevTools event queue once (blocking up to `wait`).
    /// Returns the derived events; navigation state is advanced here because
    /// this is the only consumer of the queue.
    pub fn pump_once(self: &Arc<Self>, wait: Duration) -> Vec<ViewEvent> {
        let mut out = self.flush_pending_popups();
        out.extend(self.pump_cookies_off_workers());
        out.extend(self.pump_service_workers());
        let first = match self.events.pop_item(wait) {
            Some(item) => item,
            None => {
                out.extend(self.flush_pending_popups());
                return out;
            }
        };
        let mut batch = vec![first];
        // Coalesce everything already queued so a burst of asset pauses does
        // not cost a thread wake-up each.
        batch.extend(self.events.drain_items());
        for item in batch {
            match item {
                QueueItem::Event(ev) => {
                    let events = self.handle_event(ev);
                    out.extend(events);
                }
                QueueItem::Fence(fence) => {
                    let effects = self.nav.on_fence(fence.id);
                    out.extend(self.apply_nav_effects(effects));
                }
                QueueItem::Ordered(reply) => {
                    let id = reply.id;
                    let command = reply.command.clone();
                    let outcome = reply.take_outcome();
                    let outcome = self.translate_navigation_outcome(id, &command, outcome);
                    let effects = self.nav.on_reply(id, outcome, Instant::now());
                    out.extend(self.apply_nav_effects(effects));
                }
            }
        }
        out.extend(self.flush_pending_popups());
        out
    }

    /// Paused request and socket events of attached service worker sessions.
    fn pump_service_workers(&self) -> Vec<ViewEvent> {
        let sessions = self
            .service_worker_sessions
            .lock()
            .expect("service worker sessions")
            .clone();
        let mut out = Vec::new();
        for session in &sessions {
            for item in self.browser.cdp.queue(session).drain_items() {
                let QueueItem::Event(ev) = item else {
                    continue;
                };
                let method = ev["method"].as_str().unwrap_or("");
                let p = ev["params"].clone();
                if method == "Fetch.requestPaused"
                    && (p.get("responseStatusCode").is_some()
                        || p.get("responseErrorReason").is_some())
                {
                    if self.cookies_blocked.load(Ordering::SeqCst) {
                        self.discard_stored_cookies();
                        let headers: Vec<Value> = p["responseHeaders"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|header| {
                                !header["name"]
                                    .as_str()
                                    .is_some_and(|name| name.eq_ignore_ascii_case("set-cookie"))
                            })
                            .collect();
                        let mut params = json!({
                            "requestId": p["requestId"],
                            "responseCode": p["responseStatusCode"],
                            "responseHeaders": headers,
                        });
                        if let Some(phrase) = p["responseStatusText"]
                            .as_str()
                            .filter(|phrase| !phrase.is_empty())
                        {
                            params["responsePhrase"] = json!(phrase);
                        }
                        let _ = self.browser.cdp.call(
                            "Fetch.continueResponse",
                            params,
                            Some(session.as_str()),
                            self.browser.call_timeout,
                        );
                    } else {
                        let _ = self.browser.cdp.call(
                            "Fetch.continueRequest",
                            json!({"requestId": p["requestId"]}),
                            Some(session.as_str()),
                            self.browser.call_timeout,
                        );
                    }
                } else if method == "Fetch.requestPaused"
                    && p.get("responseStatusCode").is_none()
                    && p.get("responseErrorReason").is_none()
                {
                    let request_id = p["requestId"].as_str().unwrap_or("").to_string();
                    self.request_sessions
                        .lock()
                        .expect("request sessions")
                        .insert(request_id.clone(), session.clone());
                    let url = p["request"]["url"].as_str().unwrap_or("").to_string();
                    out.push(ViewEvent::RequestPaused {
                        request_id,
                        is_asset: url.starts_with("file:///android_asset/")
                            || url.starts_with("content://"),
                        url,
                        method: p["request"]["method"].as_str().unwrap_or("GET").to_string(),
                        resource_type: p["resourceType"].as_str().unwrap_or("Other").to_string(),
                        frame_id: p["frameId"].as_str().unwrap_or("").to_string(),
                        headers: p["request"]["headers"].clone(),
                        post_data: p["request"]["postData"].as_str().map(str::to_string),
                        is_redirect: p.get("redirectedRequestId").is_some(),
                        service_worker: true,
                    });
                } else if method.starts_with("Network.webSocket") {
                    out.extend(self.check_web_socket(method, &p));
                }
            }
        }
        out
    }

    /// The handshakes of the workers of a page whose cookies are off.
    fn pump_cookies_off_workers(&self) -> Vec<ViewEvent> {
        let workers = self.cookies_off_workers.lock().expect("cookies off workers").clone();
        let mut out = Vec::new();
        for worker in workers {
            for item in self.browser.cdp.queue(&worker).drain_items() {
                if let QueueItem::Event(ev) = item {
                    let method = ev["method"].as_str().unwrap_or("");
                    if method.starts_with("Network.webSocket") {
                        out.extend(self.check_web_socket(method, &ev["params"]));
                    }
                }
            }
        }
        out
    }

    fn flush_pending_popups(&self) -> Vec<ViewEvent> {
        self.popups
            .lock()
            .expect("popups")
            .flush(Instant::now())
    }

    fn apply_nav_effects(&self, effects: NavEffects) -> Vec<ViewEvent> {
        let mut out = Vec::new();
        let mut url_changed = false;
        if let Some(frame_id) = effects.main_frame_id {
            *self.main_frame.lock().expect("main frame") = Some(frame_id.clone());
            self.frame_ids.lock().expect("frame ids").insert(frame_id);
        }
        if let Some(commit) = effects.main_commit {
            self.bump_port_epoch();
            let main_id = commit
                .frame_id
                .clone()
                .or_else(|| self.main_frame.lock().expect("main frame").clone());
            if let Some(id) = &commit.frame_id {
                *self.main_frame.lock().expect("main frame") = Some(id.clone());
                self.frame_ids.lock().expect("frame ids").insert(id.clone());
            }
            {
                let mut urls = self.frame_urls.lock().expect("frame urls");
                urls.clear();
                if let Some(id) = main_id {
                    urls.insert(id, commit.url.clone());
                }
            }
            *self.main_url.lock().expect("main url") = commit.url.clone();
            *self.last_input.lock().expect("last input") = None;
            if !(commit.url.starts_with("about:") && commit.url != "about:blank") {
                self.viewport_state.mark_pending();
            }
            url_changed = true;
        }
        if let Some(url) = effects.doc_url {
            *self.main_url.lock().expect("main url") = url.clone();
            if let Some(id) = self.main_frame.lock().expect("main frame").clone() {
                self.frame_urls
                    .lock()
                    .expect("frame urls")
                    .insert(id, url);
            }
            url_changed = true;
        }
        if url_changed {
            self.refresh_fetch_patterns();
        }
        out.extend(effects.events);
        for read in effects.reads {
            let result = self
                .call(
                    "Runtime.evaluate",
                    json!({
                        "expression": "({u: location.href, t: document.title})",
                        "contextId": read.context_id,
                        "returnByValue": true,
                    }),
                    self.browser.call_timeout,
                )
                .map_err(|err| err.to_string());
            let next = self.nav.apply_read(read.token, result, Instant::now());
            out.extend(self.apply_nav_effects(next));
        }
        out
    }

    fn handle_event(self: &Arc<Self>, ev: Value) -> Vec<ViewEvent> {
        let Some(method) = ev.get("method").and_then(Value::as_str) else {
            return Vec::new();
        };
        let p = ev.get("params").cloned().unwrap_or(Value::Null);
        let now = Instant::now();
        match method {
            "__pipe_closed__" => {
                let effects = self.nav.on_disconnect();
                self.apply_nav_effects(effects)
            }
            "__acos_popup__" => {
                let target_id = p["targetId"].as_str().unwrap_or("").to_string();
                if target_id.is_empty() {
                    return Vec::new();
                }
                let opener = p["opener"].as_str().unwrap_or(&self.target_id);
                let info_url = p["url"].as_str().unwrap_or("").to_string();
                self.popups
                    .lock()
                    .expect("popups")
                    .on_popup_from(opener, target_id, info_url, now);
                Vec::new()
            }
            "Page.windowOpen" => {
                let url = p["url"].as_str().unwrap_or("").to_string();
                let gesture = p["userGesture"].as_bool().unwrap_or(false);
                self.popups
                    .lock()
                    .expect("popups")
                    .on_window_open_from(&self.target_id, url, gesture, now);
                Vec::new()
            }
            "__acos_download__" => vec![ViewEvent::DownloadBegin {
                url: p["url"].as_str().unwrap_or("").to_string(),
                suggested_filename: p["suggestedFilename"].as_str().unwrap_or("").to_string(),
            }],
            "Page.frameStartedNavigating" => {
                let frame_id = p["frameId"].as_str().unwrap_or("");
                if self.main_frame.lock().expect("main frame").as_deref() == Some(frame_id) {
                    let reload = p["navigationType"]
                        .as_str()
                        .is_some_and(|kind| kind.starts_with("reload"));
                    self.reloading.store(reload, Ordering::SeqCst);
                }
                let effects = self.nav.on_frame_started_navigating(
                    frame_id,
                    p["loaderId"].as_str().unwrap_or(""),
                    p["url"].as_str().unwrap_or(""),
                    p["navigationType"].as_str().unwrap_or(""),
                    now,
                );
                self.apply_nav_effects(effects)
            }
            "Page.frameRequestedNavigation" => {
                let url = p["url"].as_str().unwrap_or("").to_string();
                let is_redirect = p["reason"].as_str() == Some("redirect");
                let main_frame = self.main_frame.lock().expect("main frame").clone();
                let is_main = main_frame
                    .as_deref()
                    .is_none_or(|main| p["frameId"].as_str() == Some(main));
                if (url.starts_with("http://") || url.starts_with("https://"))
                    && !is_main
                {
                    return Vec::new();
                }
                if is_main
                    && (url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with("file://")
                        || url.starts_with("content://"))
                {
                    return Vec::new();
                }
                vec![ViewEvent::NavigationRequested { url, is_redirect }]
            }
            "Page.frameNavigated" => {
                let frame = &p["frame"];
                let url = frame["url"].as_str().unwrap_or("").to_string();
                let loader_id = frame["loaderId"].as_str().unwrap_or("");
                let id = frame["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                if let Some(id) = &id {
                    self.frame_ids.lock().expect("frame ids").insert(id.clone());
                }
                let parent = frame
                    .get("parentId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                if parent.is_none() {
                    let effects = self.nav.on_frame_navigated(
                        id.as_deref().unwrap_or(""),
                        loader_id,
                        &url,
                        None,
                        now,
                    );
                    let out = self.apply_nav_effects(effects);
                    self.finish_history_navigation();
                    out
                } else {
                    if let Some(id) = &id {
                        self.frame_urls
                            .lock()
                            .expect("frame urls")
                            .insert(id.clone(), url);
                    }
                    self.refresh_fetch_patterns();
                    Vec::new()
                }
            }
            "Page.frameDetached" => {
                if let Some(id) = p["frameId"].as_str() {
                    self.frame_urls.lock().expect("frame urls").remove(id);
                    self.frame_ids.lock().expect("frame ids").remove(id);
                }
                self.refresh_fetch_patterns();
                Vec::new()
            }
            "Page.lifecycleEvent" => {
                let name = p["name"].as_str().unwrap_or("");
                if name != "load" {
                    return Vec::new();
                }
                let effects = self.nav.on_lifecycle_event(
                    p["frameId"].as_str().unwrap_or(""),
                    p["loaderId"].as_str().unwrap_or(""),
                    name,
                    now,
                );
                self.apply_nav_effects(effects)
            }
            "Page.loadEventFired" => {
                let _ = self.retry_pending_viewport();
                Vec::new()
            }
            "Page.loadingFailed" => {
                let frame_id = p.get("frameId").and_then(Value::as_str);
                let loader_id = p.get("loaderId").and_then(Value::as_str);
                let raw = p["errorText"].as_str().unwrap_or("load failed");
                let error_text = match self.nav.attempt_display_url(frame_id, loader_id) {
                    Some(url) => self.network_error_text(&url, raw),
                    None => raw.to_string(),
                };
                let effects = self.nav.on_loading_failed(
                    frame_id,
                    loader_id,
                    &error_text,
                    p["canceled"].as_bool().unwrap_or(false),
                    now,
                );
                self.apply_nav_effects(effects)
            }
            "Page.navigatedWithinDocument" => {
                let effects = self.nav.on_navigated_within_document(
                    p["frameId"].as_str().unwrap_or(""),
                    p["url"].as_str().unwrap_or(""),
                    now,
                );
                self.apply_nav_effects(effects)
            }
            "Runtime.executionContextCreated" => {
                let context = &p["context"];
                let Some(id) = context["id"].as_i64() else {
                    return Vec::new();
                };
                let frame_id = context
                    .pointer("/auxData/frameId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let is_default = context
                    .pointer("/auxData/isDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_default && !self.media_playback_requires_user_gesture() {
                    self.grant_media_user_gesture(Some(id));
                }
                let effects = self.nav.on_context_created(id, frame_id, is_default, now);
                self.apply_nav_effects(effects)
            }
            "Runtime.executionContextDestroyed" => {
                let Some(id) = p["executionContextId"].as_i64() else {
                    return Vec::new();
                };
                let effects = self.nav.on_context_destroyed(id);
                self.apply_nav_effects(effects)
            }
            "Runtime.executionContextsCleared" => {
                let effects = self.nav.on_contexts_cleared();
                self.apply_nav_effects(effects)
            }
            "Page.frameStoppedLoading" => {
                let frame_id = p["frameId"].as_str().unwrap_or("");
                let effects = self.nav.on_frame_stopped_loading(frame_id);
                let out = self.apply_nav_effects(effects);
                if self.main_frame.lock().expect("main frame").as_deref() == Some(frame_id) {
                    self.finish_history_navigation();
                }
                out
            }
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
                Vec::new()
            }
            "Page.javascriptDialogClosed" => {
                self.dialog_open.store(false, Ordering::SeqCst);
                Vec::new()
            }
            "Page.fileChooserOpened" => self.file_chooser_event(&p),
            "Fetch.authRequired" => self.auth_required_event(&p),
            "Security.certificateError" => self.ssl_error_event(&p),
            "__acos_closed__" => vec![ViewEvent::Closed],
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" | "Log.entryAdded" => {
                self.console_event(method, &p)
            }
            "Network.requestWillBeSent" | "Network.responseReceived"
            | "Network.loadingFailed" | "Network.loadingFinished" => {
                self.resource_event(method, &p)
            }
            "Fetch.requestPaused"
                if p.get("responseStatusCode").is_some()
                    || p.get("responseErrorReason").is_some() =>
            {
                self.continue_response(&p);
                Vec::new()
            }
            "Target.attachedToTarget" => {
                let kind = p["targetInfo"]["type"].as_str().unwrap_or("");
                if kind == "service_worker" {
                    let child = p["sessionId"].as_str().unwrap_or("");
                    if !child.is_empty() {
                        let view = Arc::clone(self);
                        let child = child.to_string();
                        let _ = std::thread::Builder::new()
                            .name("wv-sw-attach".into())
                            .spawn(move || {
                                if view.attach_service_worker(&child).is_err() {
                                    let _ = view.browser.cdp.call(
                                        "Runtime.runIfWaitingForDebugger",
                                        json!({}),
                                        Some(child.as_str()),
                                        Duration::from_secs(5),
                                    );
                                    let _ = view.browser.cdp.call(
                                        "Target.detachFromTarget",
                                        json!({"sessionId": child}),
                                        None,
                                        Duration::from_secs(5),
                                    );
                                }
                            });
                    }
                    return Vec::new();
                }
                self.arm_cookies_off_worker(&p);
                Vec::new()
            }
            _ if method.starts_with("Network.webSocket") => self.check_web_socket(method, &p),
            "Fetch.requestPaused" => {
                let url = p["request"]["url"].as_str().unwrap_or("").to_string();
                let resource_type = p["resourceType"].as_str().unwrap_or("Other").to_string();
                let frame_id = p["frameId"].as_str().unwrap_or("").to_string();
                if resource_type == "Document" {
                    let effects = self.nav.on_request_paused(&frame_id, &url);
                    self.apply_nav_effects(effects);
                }
                vec![ViewEvent::RequestPaused {
                    request_id: p["requestId"].as_str().unwrap_or("").to_string(),
                    is_asset: url.starts_with("file:///android_asset/")
                        || url.starts_with("content://"),
                    url,
                    method: p["request"]["method"].as_str().unwrap_or("GET").to_string(),
                    resource_type,
                    frame_id,
                    headers: p["request"]["headers"].clone(),
                    post_data: p["request"]["postData"].as_str().map(str::to_string),
                    is_redirect: p.get("redirectedRequestId").is_some(),
                    service_worker: false,
                }]
            }
            _ => Vec::new(),
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.clear_js_calls();
        self.nav.close();
        self.nav_cv.notify_all();
        let cdp = &self.browser.cdp;
        let _ = cdp.call(
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            None,
            Duration::from_secs(10),
        );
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

/// Adds the document base URL that `loadDataWithBaseURL` gives a data
/// document. Chromium ignores a data URL's base for custom schemes such as
/// `fake://`, so an explicit `<base>` tag supplies it unless the HTML has one.
fn inject_base_tag(html: &str, base: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if lower.contains("<base") {
        return html.to_string();
    }
    let escaped = base
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("<base href=\"{escaped}\">{html}")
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
    fn third_party_sites_compare_scheme_and_registrable_host() {
        assert_eq!(
            url_site("http://localhost:8080/a"),
            Some(("http".to_string(), "localhost".to_string()))
        );
        assert_ne!(
            url_site("http://localhost:8080/a"),
            url_site("http://127.0.0.1:8080/b")
        );
        assert_eq!(
            url_site("https://a.example.com/x"),
            url_site("https://example.com/y")
        );
        assert_ne!(
            url_site("http://example.com/x"),
            url_site("https://example.com/y")
        );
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
            None,
            None,
            page,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            None,
            None,
            asset,
            "Document",
            true
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(true),
            None,
            None,
            res,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Stylesheet",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Font",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Media",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "EventSource",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "XHR",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Script",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Document",
            true
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            Some(true),
            None,
            None,
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            sibling,
            "Document",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            None,
            None,
            None,
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(true),
            None,
            None,
            asset,
            "Image",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            None,
            None,
            asset,
            "Stylesheet",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(false),
            None,
            None,
            asset,
            "Script",
            false
        ));
        assert!(file_request_denied_by_policy(
            Some(false),
            Some(false),
            None,
            None,
            asset,
            "XHR",
            false
        ));
        assert!(!file_request_denied_by_policy(
            Some(false),
            Some(true),
            None,
            None,
            asset,
            "XHR",
            false
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            sibling,
            "Image",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "Image",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            sibling,
            "Script",
            false,
            &none
        ));
        assert!(file_response_denied_by_policy(
            Some(true),
            Some(false),
            None,
            None,
            sibling,
            "XHR",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(true),
            None,
            None,
            sibling,
            "XHR",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            asset,
            "Image",
            false,
            &star
        ));
        assert!(file_response_denied_by_policy(
            Some(true),
            None,
            None,
            None,
            asset,
            "XHR",
            false,
            &star
        ));
        assert!(!file_response_denied_by_policy(
            Some(true),
            Some(true),
            None,
            None,
            asset,
            "XHR",
            false,
            &none
        ));
        assert!(!file_response_denied_by_policy(
            Some(false),
            Some(false),
            None,
            None,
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

    /// `setJavaScriptCanOpenWindowsAutomatically` decides popups without a user
    /// gesture in both directions and never touches one with a gesture.
    #[test]
    fn popup_without_gesture_follows_the_automatic_windows_setting() {
        let now = Instant::now();
        let url = "https://example.test/auto";
        let mut correlator = PopupCorrelator::new();
        for (target, blocked, gesture) in [
            ("blocked", true, false),
            ("tapped", true, true),
            ("allowed", false, false),
        ] {
            correlator.block_automatic = blocked;
            correlator.on_popup(target.into(), url.into(), now);
            correlator.on_window_open(url.into(), gesture, now);
            let expected = if blocked && !gesture {
                ViewEvent::PopupEvicted {
                    target_id: target.into(),
                }
            } else {
                popup_event(target, url, gesture)
            };
            assert_eq!(correlator.flush(now), vec![expected], "{target}");
        }
        correlator.block_automatic = true;
        correlator.on_popup("unpaired".into(), url.into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(600)),
            vec![ViewEvent::PopupEvicted {
                target_id: "unpaired".into(),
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
        assert_eq!(
            correlator.flush(now + Duration::from_millis(1)),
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

    fn popup_event(target: &str, url: &str, gesture: bool) -> ViewEvent {
        ViewEvent::NewWindow {
            target_id: target.to_string(),
            url: url.to_string(),
            is_dialog: false,
            is_user_gesture: gesture,
        }
    }

    #[test]
    fn popup_cancelled_blank_does_not_taint_next_open() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tc".into(), "about:blank".into(), now);
        correlator.cancel("tc", now);
        let later = now + Duration::from_millis(100);
        correlator.on_window_open("https://real.test/".into(), true, later);
        correlator.on_popup("tr".into(), "about:blank".into(), later);
        assert_eq!(
            correlator.flush(later + Duration::from_millis(1)),
            vec![popup_event("tr", "", false)]
        );
        assert_eq!(correlator.take_opened_url("tr"), Some(String::new()));
        let recovered = now + Duration::from_millis(1100);
        correlator.on_window_open("https://real.test/".into(), true, recovered);
        correlator.on_popup("tr2".into(), "about:blank".into(), recovered);
        assert_eq!(
            correlator.flush(recovered + Duration::from_millis(1)),
            vec![popup_event("tr2", "https://real.test/", true)]
        );
        assert_eq!(
            correlator.take_opened_url("tr2"),
            Some("https://real.test/".to_string())
        );
    }

    #[test]
    fn popup_expired_blank_does_not_taint_next_open() {
        let now = Instant::now();
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("tz".into(), "about:blank".into(), now);
        assert_eq!(
            correlator.flush(now + Duration::from_millis(500)),
            vec![popup_event("tz", "", false)]
        );
        let later = now + Duration::from_millis(600);
        correlator.on_window_open("https://real.test/".into(), true, later);
        correlator.on_popup("tr".into(), "about:blank".into(), later);
        assert_eq!(
            correlator.flush(later + Duration::from_millis(1)),
            vec![popup_event("tr", "", false)]
        );
        assert_eq!(correlator.take_opened_url("tr"), Some(String::new()));
        let recovered = now + Duration::from_millis(1100);
        correlator.on_window_open("https://real.test/".into(), true, recovered);
        correlator.on_popup("tr2".into(), "about:blank".into(), recovered);
        assert_eq!(
            correlator.flush(recovered + Duration::from_millis(1)),
            vec![popup_event("tr2", "https://real.test/", true)]
        );
        assert_eq!(
            correlator.take_opened_url("tr2"),
            Some("https://real.test/".to_string())
        );
    }

    #[test]
    fn popup_cancel_quarantines_late_and_reverse_orders() {
        let now = Instant::now();
        let forward = now + Duration::from_secs(10);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), forward);
        correlator.cancel("A", forward);
        assert!(correlator
            .flush(forward + Duration::from_millis(1))
            .is_empty());
        correlator.on_window_open(
            "https://late.test/".into(),
            true,
            forward + Duration::from_millis(450),
        );
        assert!(correlator
            .flush(forward + Duration::from_millis(451))
            .is_empty());
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            forward + Duration::from_millis(510),
        );
        assert_eq!(
            correlator.flush(forward + Duration::from_millis(511)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        assert_eq!(correlator.take_opened_url("B"), None);
        correlator.on_window_open(
            "https://late.test/".into(),
            false,
            forward + Duration::from_millis(520),
        );
        assert!(correlator
            .flush(forward + Duration::from_millis(1100))
            .is_empty());

        let reverse = now + Duration::from_secs(20);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), reverse);
        correlator.cancel("A", reverse);
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            reverse + Duration::from_millis(50),
        );
        correlator.on_window_open(
            "https://late.test/".into(),
            true,
            reverse + Duration::from_millis(60),
        );
        assert_eq!(
            correlator.flush(reverse + Duration::from_millis(61)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        correlator.on_window_open(
            "https://late.test/".into(),
            false,
            reverse + Duration::from_millis(70),
        );
        assert!(correlator
            .flush(reverse + Duration::from_millis(600))
            .is_empty());

        let evict = now + Duration::from_secs(30);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup_from("o", "old".into(), "about:blank".into(), evict);
        for i in 1..16 {
            correlator.on_popup_from(
                "o",
                format!("f{i}"),
                "about:blank".into(),
                evict,
            );
        }
        correlator.on_popup_from("o", "new".into(), "about:blank".into(), evict);
        assert_eq!(
            correlator.flush(evict + Duration::from_millis(1)),
            vec![ViewEvent::PopupEvicted {
                target_id: "old".into(),
            }]
        );
        correlator.on_window_open_from(
            "o",
            "https://evicted.test/".into(),
            true,
            evict + Duration::from_millis(100),
        );
        assert_eq!(
            correlator.flush(evict + Duration::from_millis(101)),
            vec![popup_event("f1", "", false)]
        );
        assert_eq!(correlator.take_opened_url("f1"), Some(String::new()));
        let rest = correlator.flush(evict + Duration::from_millis(600));
        assert_eq!(rest.len(), 15);
        assert!(rest.iter().all(|event| matches!(
            event,
            ViewEvent::NewWindow {
                url,
                is_user_gesture: false,
                ..
            } if url.is_empty()
        )));
        let recovered = evict + Duration::from_millis(1200);
        correlator.on_window_open_from(
            "o",
            "https://recovered.test/".into(),
            true,
            recovered,
        );
        correlator.on_popup_from("o", "ok".into(), "about:blank".into(), recovered);
        assert_eq!(
            correlator.flush(recovered + Duration::from_millis(1)),
            vec![popup_event("ok", "https://recovered.test/", true)]
        );
    }

    #[test]
    fn popup_quarantine_boundary_orders_and_extension() {
        let now = Instant::now();
        let base = now + Duration::from_secs(10);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), base);
        correlator.cancel("A", base);
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            base + Duration::from_millis(100),
        );
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            base + Duration::from_millis(110),
        );
        assert_eq!(
            correlator.flush(base + Duration::from_millis(111)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        let next = base + Duration::from_millis(520);
        correlator.on_window_open("https://c.test/".into(), true, next);
        correlator.on_popup(
            "C".into(),
            "about:blank".into(),
            base + Duration::from_millis(530),
        );
        assert_eq!(
            correlator.flush(base + Duration::from_millis(531)),
            vec![popup_event("C", "https://c.test/", true)]
        );
        assert_eq!(
            correlator.take_opened_url("C"),
            Some("https://c.test/".to_string())
        );

        let forward = now + Duration::from_secs(20);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), forward);
        correlator.cancel("A", forward);
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            forward + Duration::from_millis(495),
        );
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            forward + Duration::from_millis(505),
        );
        assert_eq!(
            correlator.flush(forward + Duration::from_millis(506)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        assert_eq!(correlator.take_opened_url("B"), None);
        correlator.on_window_open(
            "https://c.test/".into(),
            true,
            forward + Duration::from_millis(750),
        );
        correlator.on_popup(
            "C".into(),
            "about:blank".into(),
            forward + Duration::from_millis(760),
        );
        assert_eq!(
            correlator.flush(forward + Duration::from_millis(761)),
            vec![popup_event("C", "https://c.test/", true)]
        );
        assert_eq!(correlator.take_opened_url("C"), Some("https://c.test/".to_string()));
        assert!(correlator
            .flush(forward + Duration::from_millis(1200))
            .is_empty());

        let reverse = now + Duration::from_secs(30);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), reverse);
        correlator.cancel("A", reverse);
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            reverse + Duration::from_millis(495),
        );
        correlator.on_window_open(
            "https://b.test/".into(),
            false,
            reverse + Duration::from_millis(505),
        );
        assert_eq!(
            correlator.flush(reverse + Duration::from_millis(506)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        correlator.on_window_open(
            "https://c.test/".into(),
            true,
            reverse + Duration::from_millis(750),
        );
        correlator.on_popup(
            "C".into(),
            "about:blank".into(),
            reverse + Duration::from_millis(760),
        );
        assert_eq!(
            correlator.flush(reverse + Duration::from_millis(761)),
            vec![popup_event("C", "https://c.test/", true)]
        );

        for (offset, expected) in [(499, false), (500, true), (501, true)] {
            let t = now + Duration::from_secs(40) + Duration::from_millis(offset);
            let start = t - Duration::from_millis(offset);
            let mut correlator = PopupCorrelator::new();
            correlator.on_popup("A".into(), "about:blank".into(), start);
            correlator.cancel("A", start);
            correlator.on_window_open("https://edge.test/".into(), true, t);
            correlator.on_popup("B".into(), "about:blank".into(), t);
            let expected_url = if expected { "https://edge.test/" } else { "" };
            assert_eq!(
                correlator.flush(t + Duration::from_millis(1)),
                vec![popup_event("B", expected_url, expected)],
                "offset {offset}"
            );
        }

        let ext = now + Duration::from_secs(50);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A1".into(), "about:blank".into(), ext);
        correlator.cancel("A1", ext);
        correlator.on_popup(
            "A2".into(),
            "about:blank".into(),
            ext + Duration::from_millis(100),
        );
        correlator.cancel("A2", ext + Duration::from_millis(200));
        correlator.on_window_open(
            "https://ext.test/".into(),
            true,
            ext + Duration::from_millis(600),
        );
        correlator.on_popup(
            "B".into(),
            "about:blank".into(),
            ext + Duration::from_millis(600),
        );
        assert_eq!(
            correlator.flush(ext + Duration::from_millis(601)),
            vec![popup_event("B", "", false)]
        );
        assert_eq!(correlator.take_opened_url("B"), Some(String::new()));
        correlator.on_window_open(
            "https://after.test/".into(),
            true,
            ext + Duration::from_millis(750),
        );
        correlator.on_popup(
            "C".into(),
            "about:blank".into(),
            ext + Duration::from_millis(750),
        );
        assert_eq!(
            correlator.flush(ext + Duration::from_millis(751)),
            vec![popup_event("C", "https://after.test/", true)]
        );
    }

    #[test]
    fn popup_quarantine_keeps_concrete_url_stale_guard_and_preflush_cancel() {
        let now = Instant::now();
        let base = now + Duration::from_secs(10);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), base);
        correlator.cancel("A", base);
        correlator.on_window_open(
            "https://known.test/".into(),
            true,
            base + Duration::from_millis(100),
        );
        correlator.on_popup(
            "T".into(),
            "https://known.test/".into(),
            base + Duration::from_millis(110),
        );
        assert_eq!(
            correlator.flush(base + Duration::from_millis(111)),
            vec![popup_event("T", "https://known.test/", false)]
        );
        assert_eq!(
            correlator.take_opened_url("T"),
            Some("https://known.test/".to_string())
        );
        assert_eq!(correlator.take_opened_url("T"), None);

        let stale = now + Duration::from_secs(20);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), stale);
        correlator.cancel("A", stale);
        correlator.on_popup(
            "S".into(),
            "https://stale.test/".into(),
            stale + Duration::from_millis(100),
        );
        assert_eq!(
            correlator.flush(stale + Duration::from_millis(600)),
            vec![popup_event("S", "https://stale.test/", false)]
        );
        correlator.on_window_open(
            "https://stale.test/".into(),
            true,
            stale + Duration::from_millis(700),
        );
        correlator.on_popup(
            "S2".into(),
            "https://stale.test/".into(),
            stale + Duration::from_millis(700),
        );
        assert!(correlator
            .flush(stale + Duration::from_millis(701))
            .is_empty());
        assert_eq!(
            correlator.flush(stale + Duration::from_millis(1200)),
            vec![popup_event("S2", "https://stale.test/", false)]
        );

        let pre = now + Duration::from_secs(30);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("P".into(), "about:blank".into(), pre);
        correlator.cancel("P", pre);
        assert!(correlator
            .flush(pre + Duration::from_millis(1))
            .is_empty());
        assert_eq!(correlator.take_opened_url("P"), None);
        correlator.on_window_open(
            "https://blocked.test/".into(),
            true,
            pre + Duration::from_millis(100),
        );
        correlator.on_popup(
            "Q".into(),
            "about:blank".into(),
            pre + Duration::from_millis(100),
        );
        assert_eq!(
            correlator.flush(pre + Duration::from_millis(101)),
            vec![popup_event("Q", "", false)]
        );
        assert_eq!(correlator.take_opened_url("Q"), Some(String::new()));
        correlator.cancel("P", pre + Duration::from_millis(400));
        correlator.on_window_open(
            "https://recovered.test/".into(),
            true,
            pre + Duration::from_millis(600),
        );
        correlator.on_popup(
            "R".into(),
            "about:blank".into(),
            pre + Duration::from_millis(600),
        );
        assert_eq!(
            correlator.flush(pre + Duration::from_millis(601)),
            vec![popup_event("R", "https://recovered.test/", true)]
        );
        assert_eq!(correlator.cancelled.len(), 1);
    }

    #[test]
    fn popup_quarantine_drains_sixty_four_pairs_and_bounds_floods() {
        let now = Instant::now();
        let base = now + Duration::from_secs(10);
        let mut correlator = PopupCorrelator::new();
        correlator.on_popup("A".into(), "about:blank".into(), base);
        correlator.cancel("A", base);
        for i in 0..64 {
            let t = base + Duration::from_millis(5 * (i + 1));
            let target = format!("b{i}");
            let url = format!("https://burst{i}.test/");
            if i % 2 == 0 {
                correlator.on_window_open(url, true, t);
                correlator.on_popup(target.clone(), "about:blank".into(), t);
            } else {
                correlator.on_popup(target.clone(), "about:blank".into(), t);
                correlator.on_window_open(url, true, t);
            }
            assert_eq!(
                correlator.flush(t + Duration::from_millis(1)),
                vec![popup_event(&target, "", false)],
                "pair {i}"
            );
            assert_eq!(correlator.pending.len(), 0);
            assert_eq!(correlator.opens.len(), 0);
            assert_eq!(correlator.take_opened_url(&target), Some(String::new()));
            assert_eq!(correlator.take_opened_url(&target), None);
            assert!(correlator
                .flush(t + Duration::from_millis(1))
                .is_empty());
        }
        assert!(correlator.ready.is_empty());
        assert!(correlator.evicted.is_empty());
        assert_eq!(correlator.flush(base + Duration::from_millis(600)), vec![]);
        assert!(correlator.quarantines.is_empty());
        correlator.on_window_open(
            "https://after.test/".into(),
            true,
            base + Duration::from_millis(650),
        );
        correlator.on_popup(
            "after".into(),
            "about:blank".into(),
            base + Duration::from_millis(650),
        );
        assert_eq!(
            correlator.flush(base + Duration::from_millis(651)),
            vec![popup_event("after", "https://after.test/", true)]
        );

        let flood = now + Duration::from_secs(20);
        let mut correlator = PopupCorrelator::new();
        for i in 0..65 {
            correlator.on_popup_from(
                "flood",
                format!("f{i}"),
                "about:blank".into(),
                flood,
            );
            assert!(correlator.pending.len() <= MAX_POPUP_QUEUE);
            assert!(correlator.opens.len() <= MAX_POPUP_QUEUE);
        }
        let evicted = correlator.flush(flood + Duration::from_millis(1));
        assert_eq!(evicted.len(), 49);
        assert!(evicted.iter().all(|event| matches!(
            event,
            ViewEvent::PopupEvicted { .. }
        )));
        assert_eq!(correlator.pending.len(), MAX_POPUP_QUEUE);
        let expired = correlator.flush(flood + Duration::from_millis(600));
        assert_eq!(expired.len(), MAX_POPUP_QUEUE);
        assert!(expired.iter().all(|event| matches!(
            event,
            ViewEvent::NewWindow {
                url,
                is_user_gesture: false,
                ..
            } if url.is_empty()
        )));

        let overflow = now + Duration::from_secs(30);
        let mut correlator = PopupCorrelator::new();
        for i in 0..64 {
            let opener = format!("o{i}");
            let target = format!("a{i}");
            correlator.on_popup_from(&opener, target.clone(), "about:blank".into(), overflow);
            correlator.cancel(&target, overflow);
        }
        assert_eq!(correlator.quarantines.len(), MAX_POPUP_RETAINED);
        correlator.on_popup_from("o64", "a64".into(), "about:blank".into(), overflow);
        correlator.cancel("a64", overflow);
        assert_eq!(correlator.quarantines.len(), MAX_POPUP_RETAINED);
        assert!(correlator.quarantine_overflow.is_some());
        assert!(correlator
            .flush(overflow + Duration::from_millis(1))
            .is_empty());
        for (opener, target, url) in [
            ("o64", "x64", "https://o64.test/"),
            ("o0", "x0", "https://o0.test/"),
            ("stranger", "xs", "https://stranger.test/"),
        ] {
            let t = overflow + Duration::from_millis(100);
            correlator.on_window_open_from(opener, url.into(), true, t);
            correlator.on_popup_from(opener, target.into(), "about:blank".into(), t);
            assert_eq!(
                correlator.flush(t + Duration::from_millis(1)),
                vec![popup_event(target, "", false)],
                "opener {opener}"
            );
            assert_eq!(correlator.take_opened_url(target), Some(String::new()));
        }
        assert!(correlator
            .flush(overflow + Duration::from_millis(600))
            .is_empty());
        assert!(correlator.quarantines.is_empty());
        assert!(correlator.quarantine_overflow.is_none());
        let recovered = overflow + Duration::from_millis(650);
        correlator.on_window_open_from("o64", "https://o64.test/".into(), true, recovered);
        correlator.on_popup_from(
            "o64",
            "recovered".into(),
            "about:blank".into(),
            recovered,
        );
        assert_eq!(
            correlator.flush(recovered + Duration::from_millis(1)),
            vec![popup_event("recovered", "https://o64.test/", true)]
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
            (Some(true), None, true)
        );
        assert_eq!(
            resolve_zoom_settings(true, false, None, Some(true)),
            (None, Some(true), true)
        );
        assert_eq!(
            resolve_zoom_settings(false, true, Some(true), Some(true)),
            (Some(true), Some(true), true)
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
    fn test_nav() -> (NavState, Instant) {
        let nav = NavState::default();
        nav.seed_frame("F", Some("setup"), "about:blank");
        (nav, Instant::now())
    }

    fn begin_test(
        nav: &NavState,
        cdp: u64,
        url: &str,
        base: Option<&str>,
        now: Instant,
    ) -> NavCall {
        nav.begin_call(url, base, cdp, now + Duration::from_secs(30), false)
            .expect("navigation call")
    }

    fn collect(
        effects: NavEffects,
        events: &mut Vec<ViewEvent>,
        reads: &mut Vec<NavRead>,
    ) {
        events.extend(effects.events);
        reads.extend(effects.reads);
    }

    fn test_start(
        nav: &NavState,
        frame: &str,
        loader: &str,
        url: &str,
        kind: &str,
    ) -> NavEffects {
        nav.on_frame_started_navigating(frame, loader, url, kind, Instant::now())
    }

    fn test_reply(
        nav: &NavState,
        cdp: u64,
        frame: &str,
        loader: Option<&str>,
        error: Option<&str>,
    ) -> NavEffects {
        let mut value = json!({"frameId": frame});
        if let Some(loader) = loader {
            value["loaderId"] = json!(loader);
        }
        if let Some(error) = error {
            value["errorText"] = json!(error);
        }
        nav.on_reply(cdp, Ok(value), Instant::now())
    }

    fn test_commit(nav: &NavState, frame: &str, loader: &str, url: &str) -> NavEffects {
        nav.on_frame_navigated(frame, loader, url, None, Instant::now())
    }

    fn test_context(nav: &NavState, id: i64) -> NavEffects {
        nav.on_context_created(id, "F", true, Instant::now())
    }

    fn test_load(nav: &NavState, frame: &str, loader: &str) -> NavEffects {
        nav.on_lifecycle_event(frame, loader, "load", Instant::now())
    }

    fn test_read_ok(nav: &NavState, read: &NavRead, u: &str, t: &str) -> NavEffects {
        nav.apply_read(
            read.token,
            Ok(json!({"result": {"value": {"u": u, "t": t}}})),
            Instant::now(),
        )
    }

    fn finish_reads(nav: &NavState, reads: &[NavRead], u: &str, t: &str) -> Vec<ViewEvent> {
        let mut events = Vec::new();
        for read in reads {
            let effects = test_read_ok(nav, read, u, t);
            assert!(effects.reads.is_empty());
            events.extend(effects.events);
        }
        events
    }

    fn complete_load_with_title(
        nav: &NavState,
        cdp: u64,
        loader: &str,
        url: &str,
        title: &str,
        context: i64,
        now: Instant,
    ) -> NavCall {
        let call = begin_test(nav, cdp, url, None, now);
        nav.on_fence(cdp);
        let mut events = Vec::new();
        let mut reads = Vec::new();
        collect(
            test_start(nav, "F", loader, url, "differentDocument"),
            &mut events,
            &mut reads,
        );
        collect(
            test_reply(nav, cdp, "F", Some(loader), None),
            &mut events,
            &mut reads,
        );
        collect(
            test_commit(nav, "F", loader, url),
            &mut events,
            &mut reads,
        );
        collect(test_context(nav, context), &mut events, &mut reads);
        collect(test_load(nav, "F", loader), &mut events, &mut reads);
        assert_eq!(reads.len(), 1);
        let finished = finish_reads(nav, &reads, url, title);
        assert_eq!(finished.len(), 1);
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: url.to_string(),
                title: title.to_string(),
            })
        );
        call
    }

    fn ticket_released(nav: &NavState, call_id: u64) -> bool {
        let g = nav.inner.lock().expect("nav");
        g.call
            .as_ref()
            .is_some_and(|call| call.id == call_id && call.ticket_released)
    }

    fn run_success_order(
        order: &str,
        base: Option<&str>,
        requested: &str,
        commit_url: &str,
        read_url: &str,
        title: &str,
    ) -> (NavState, NavCall, Vec<ViewEvent>) {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, requested, base, now);
        nav.on_fence(1);
        let mut events = Vec::new();
        let mut reads = Vec::new();
        match order {
            "ordered" => {
                collect(
                    test_start(&nav, "F", "L1", requested, "differentDocument"),
                    &mut events,
                    &mut reads,
                );
                assert!(ticket_released(&nav, call.id));
                collect(
                    test_reply(&nav, 1, "F", Some("L1"), None),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_commit(&nav, "F", "L1", commit_url),
                    &mut events,
                    &mut reads,
                );
                assert!(reads.is_empty());
                collect(test_context(&nav, 7), &mut events, &mut reads);
                collect(test_load(&nav, "F", "L1"), &mut events, &mut reads);
            }
            "reply_first" => {
                collect(
                    test_reply(&nav, 1, "F", Some("L1"), None),
                    &mut events,
                    &mut reads,
                );
                assert!(ticket_released(&nav, call.id));
                collect(
                    test_start(&nav, "F", "L1", requested, "differentDocument"),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_commit(&nav, "F", "L1", commit_url),
                    &mut events,
                    &mut reads,
                );
                collect(test_context(&nav, 7), &mut events, &mut reads);
                collect(test_load(&nav, "F", "L1"), &mut events, &mut reads);
            }
            "completion_first" => {
                collect(
                    test_start(&nav, "F", "L1", requested, "differentDocument"),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_commit(&nav, "F", "L1", commit_url),
                    &mut events,
                    &mut reads,
                );
                collect(test_context(&nav, 7), &mut events, &mut reads);
                collect(test_load(&nav, "F", "L1"), &mut events, &mut reads);
                assert!(reads.is_empty());
                collect(
                    test_reply(&nav, 1, "F", Some("L1"), None),
                    &mut events,
                    &mut reads,
                );
            }
            "redirect" => {
                collect(
                    test_start(&nav, "F", "L1", requested, "differentDocument"),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_reply(&nav, 1, "F", Some("L1"), None),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_commit(&nav, "F", "L1", commit_url),
                    &mut events,
                    &mut reads,
                );
                collect(test_context(&nav, 7), &mut events, &mut reads);
                collect(test_load(&nav, "F", "L1"), &mut events, &mut reads);
            }
            _ => unreachable!("unknown order"),
        }
        assert_eq!(reads.len(), 1);
        events.extend(finish_reads(&nav, &reads, read_url, title));
        (nav, call, events)
    }

    #[test]
    fn navigation_success_orders_publish_one_tuple() {
        for order in ["ordered", "reply_first", "completion_first"] {
            let (nav, call, events) = run_success_order(
                order,
                None,
                "https://a.test/start",
                "https://a.test/start",
                "https://a.test/start",
                "Title A",
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: "https://a.test/start".to_string(),
                    title: "Title A".to_string(),
                }),
                "{order}"
            );
            assert_eq!(
                events,
                vec![
                    ViewEvent::NavigationCommitted {
                        url: "https://a.test/start".to_string(),
                    },
                    ViewEvent::NavigationFinished {
                        url: "https://a.test/start".to_string(),
                        title: "Title A".to_string(),
                        can_go_back: false,
                        can_go_forward: false,
                    },
                ],
                "{order}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], "https://a.test/start");
            assert_eq!(snapshot["title"], "Title A");
            assert_eq!(snapshot["started"], 1);
            assert_eq!(snapshot["finished"], 1);
            assert!(snapshot["error"].is_null());
            assert!(nav.inner.lock().expect("nav").call.is_none());
            assert!(nav.inner.lock().expect("nav").read.is_none());
            let g = nav.inner.lock().expect("nav");
            let attempt = g.attempt.as_ref().expect("finished attempt");
            assert!(attempt.finished);
            assert!(attempt.started_url.is_empty());
            assert!(attempt.raw_commit_url.is_none());
            assert!(attempt.base_override.is_none());
            assert!(attempt.frame_id.is_none());
        }
    }

    #[test]
    fn redirects_use_the_reply_loader_and_final_url() {
        let (nav, call, events) = run_success_order(
            "redirect",
            None,
            "https://a.test/start",
            "https://b.test/final",
            "https://b.test/final",
            "Final",
        );
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://b.test/final".to_string(),
                title: "Final".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![
                ViewEvent::NavigationCommitted {
                    url: "https://b.test/final".to_string(),
                },
                ViewEvent::NavigationFinished {
                    url: "https://b.test/final".to_string(),
                    title: "Final".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                },
            ]
        );
        assert_eq!(nav.snapshot()["url"], "https://b.test/final");
    }

    #[test]
    fn blank_reload_link_and_history_navigation_types_work() {
        let (_nav, call, events) = run_success_order(
            "ordered",
            None,
            "about:blank",
            "about:blank",
            "about:blank",
            "",
        );
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: "about:blank".to_string(),
                title: String::new(),
            })
        );
        assert_eq!(
            events,
            vec![
                ViewEvent::NavigationCommitted {
                    url: "about:blank".to_string(),
                },
                ViewEvent::NavigationFinished {
                    url: "about:blank".to_string(),
                    title: String::new(),
                    can_go_back: false,
                    can_go_forward: false,
                },
            ]
        );
        for kind in ["differentDocument", "reload", "historyDifferentDocument"] {
            let (nav, now) = test_nav();
            let url = format!("https://{kind}.test/");
            let call = begin_test(&nav, 2, &url, None, now);
            nav.on_fence(2);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            collect(
                test_start(&nav, "F", "L2", &url, kind),
                &mut events,
                &mut reads,
            );
            collect(
                test_reply(&nav, 2, "F", Some("L2"), None),
                &mut events,
                &mut reads,
            );
            collect(
                test_commit(&nav, "F", "L2", &url),
                &mut events,
                &mut reads,
            );
            collect(test_context(&nav, 9), &mut events, &mut reads);
            collect(test_load(&nav, "F", "L2"), &mut events, &mut reads);
            events.extend(finish_reads(&nav, &reads, &url, kind));
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: url.clone(),
                    title: kind.to_string(),
                }),
                "{kind}"
            );
        }
    }

    #[test]
    fn identical_data_payloads_keep_their_own_base_override() {
        for (base, title) in [
            ("https://one.test/page", "One"),
            ("https://two.test/page", "Two"),
        ] {
            let (nav, call, events) = run_success_order(
                "ordered",
                Some(base),
                "data:text/html,same",
                "data:text/html,same",
                "data:text/html,same",
                title,
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: base.to_string(),
                    title: title.to_string(),
                })
            );
            assert_eq!(
                events,
                vec![
                    ViewEvent::NavigationCommitted {
                        url: base.to_string(),
                    },
                    ViewEvent::NavigationFinished {
                        url: base.to_string(),
                        title: title.to_string(),
                        can_go_back: false,
                        can_go_forward: false,
                    },
                ]
            );
            assert_eq!(nav.snapshot()["url"], base);
        }
        let (nav, now) = test_nav();
        let first = begin_test(&nav, 1, "data:text/html,same", Some("https://first.test/"), now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LA", "data:text/html,same", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LA", "data:text/html,same"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let second = begin_test(&nav, 2, "data:text/html,same", Some("https://second.test/"), now);
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LB", "data:text/html,same", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 2, "F", Some("LB"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit = test_commit(&nav, "F", "LB", "data:text/html,same");
        assert_eq!(
            commit.events,
            vec![ViewEvent::NavigationCommitted {
                url: "https://second.test/".to_string(),
            }]
        );
        collect(test_context(&nav, 3), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LB");
        assert_eq!(load.reads.len(), 1);
        let events = finish_reads(&nav, &load.reads, "data:text/html,same", "Second");
        assert_eq!(
            second.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://second.test/".to_string(),
                title: "Second".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: "https://second.test/".to_string(),
                title: "Second".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(nav.snapshot()["url"], "https://second.test/");
    }

    #[test]
    fn overlap_only_second_caller_receives_second_navigation() {
        let (nav, now) = test_nav();
        let first = begin_test(&nav, 1, "https://a.test/", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LA", "https://a.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", Some("LA"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit_a = test_commit(&nav, "F", "LA", "https://a.test/");
        assert_eq!(
            commit_a.events,
            vec![ViewEvent::NavigationCommitted {
                url: "https://a.test/".to_string(),
            }]
        );
        let second = begin_test(&nav, 2, "https://a.test/", None, now);
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LB", "https://a.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert!(test_load(&nav, "F", "LA").events.is_empty());
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
        collect(
            test_reply(&nav, 2, "F", Some("LB"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit_b = test_commit(&nav, "F", "LB", "https://a.test/");
        assert_eq!(
            commit_b.events,
            vec![ViewEvent::NavigationCommitted {
                url: "https://a.test/".to_string(),
            }]
        );
        assert!(test_load(&nav, "F", "LA").events.is_empty());
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
        collect(test_context(&nav, 4), &mut Vec::new(), &mut Vec::new());
        let load_b = test_load(&nav, "F", "LB");
        assert_eq!(load_b.reads.len(), 1);
        let finished = finish_reads(&nav, &load_b.reads, "https://a.test/", "B");
        assert_eq!(
            finished,
            vec![ViewEvent::NavigationFinished {
                url: "https://a.test/".to_string(),
                title: "B".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(
            second.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://a.test/".to_string(),
                title: "B".to_string(),
            })
        );
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
        let late = test_reply(&nav, 1, "F", Some("LA"), None);
        assert!(late.reads.is_empty() && late.events.is_empty());
        let late_err = nav.on_reply(
            1,
            Err(CdpError::Remote {
                method: "Page.navigate".to_string(),
                message: "late".to_string(),
            }),
            now,
        );
        assert!(late_err.reads.is_empty() && late_err.events.is_empty());
        assert_eq!(nav.snapshot()["finished"], 1);
    }

    #[test]
    fn no_waiter_replacement_ignores_old_generation_events() {
        let (nav, _now) = test_nav();
        collect(
            test_start(&nav, "F", "LA", "https://a.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit_a = test_commit(&nav, "F", "LA", "https://a.test/");
        assert_eq!(
            commit_a.events,
            vec![ViewEvent::NavigationCommitted {
                url: "https://a.test/".to_string(),
            }]
        );
        collect(
            test_start(&nav, "F", "LB", "https://b.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
        let commit_b = test_commit(&nav, "F", "LB", "https://b.test/");
        assert_eq!(
            commit_b.events,
            vec![ViewEvent::NavigationCommitted {
                url: "https://b.test/".to_string(),
            }]
        );
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
        collect(test_context(&nav, 5), &mut Vec::new(), &mut Vec::new());
        let load_b = test_load(&nav, "F", "LB");
        assert_eq!(load_b.reads.len(), 1);
        let finished = finish_reads(&nav, &load_b.reads, "https://b.test/", "B");
        assert_eq!(
            finished,
            vec![ViewEvent::NavigationFinished {
                url: "https://b.test/".to_string(),
                title: "B".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(nav.snapshot()["url"], "https://b.test/");
        assert_eq!(nav.snapshot()["started"], 2);
        assert_eq!(nav.snapshot()["finished"], 1);
    }

    #[test]
    fn malformed_request_and_bound_stall_are_real_errors() {
        let (nav, now) = test_nav();
        let malformed = begin_test(&nav, 1, "not a url", None, now);
        nav.on_fence(1);
        let reply = test_reply(&nav, 1, "F", None, Some("net::ERR_INVALID_URL"));
        assert!(reply.events.is_empty());
        assert!(matches!(
            malformed.slot.get(),
            Some(NavOutcome::Failed { ref code, ref message })
                if code == code::NAVIGATION_FAILED && message.contains("not a url")
                    && message.contains("ERR_INVALID_URL")
        ));
        assert_eq!(nav.snapshot()["error"]["code"], code::NAVIGATION_FAILED);

        let (nav, now) = test_nav();
        let stalled = begin_test(&nav, 2, "https://stall.test/", None, now);
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LS", "https://stall.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 2, "F", Some("LS"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert!(stalled.slot.get().is_none());
        let outcome = nav.timeout(&stalled, now + Duration::from_secs(31));
        assert!(matches!(
            &outcome,
            NavOutcome::Failed { code: err_code, message }
                if err_code == code::TIMEOUT && message.contains("https://stall.test/")
        ));
        assert_eq!(stalled.slot.get(), Some(outcome));
        let g = nav.inner.lock().expect("nav");
        assert!(g.call.is_none());
        assert!(g.read.is_none());
        let attempt = g.attempt.as_ref().expect("tombstone");
        assert_eq!(attempt.state, AttemptState::Cancelled);
        assert!(attempt.started_url.is_empty());
        assert!(attempt.raw_commit_url.is_none());
        assert!(attempt.base_override.is_none());
        assert!(attempt.frame_id.is_none());
    }

    #[test]
    fn no_loader_reply_aborts_quietly_on_unrelated_evidence_and_deadline() {
        for evidence in ["start", "commit", "failure", "load", "deadline"] {
            let (nav, now) = test_nav();
            let call = begin_test(&nav, 1, "https://no-id.test/", None, now);
            nav.on_fence(1);
            collect(
                test_reply(&nav, 1, "F", None, None),
                &mut Vec::new(),
                &mut Vec::new(),
            );
            assert!(call.slot.get().is_none(), "{evidence}");
            let events = match evidence {
                "start" => test_start(
                    &nav,
                    "F",
                    "LX",
                    "https://other.test/",
                    "differentDocument",
                )
                .events,
                "commit" => test_commit(&nav, "F", "LX", "https://other.test/").events,
                "failure" => nav
                    .on_loading_failed(Some("F"), None, "boom", false, Instant::now())
                    .events,
                "load" => test_load(&nav, "F", "LX").events,
                "deadline" => {
                    let outcome = nav.timeout(&call, now + Duration::from_secs(31));
                    assert!(matches!(outcome, NavOutcome::Aborted(_)), "{evidence}");
                    Vec::new()
                }
                _ => unreachable!(),
            };
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(
                        event,
                        ViewEvent::NavigationFailed { .. }
                            | ViewEvent::NavigationFinished { .. }
                    )),
                "{evidence}: {events:?}"
            );
            assert!(
                matches!(call.slot.get(), Some(NavOutcome::Aborted(_))),
                "{evidence}: {:?}",
                call.slot.get()
            );
            let snapshot = nav.snapshot();
            assert!(snapshot["error"].is_null(), "{evidence}: {snapshot}");
            assert_eq!(snapshot["finished"], 0, "{evidence}");
        }
    }

    #[test]
    fn error_page_commit_and_load_suppress_finish_and_fail_once() {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, "http://bad.test/", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LE", "http://bad.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit = test_commit(&nav, "F", "LE", "chrome-error://chromewebdata/");
        assert!(commit.events.is_empty());
        assert!(commit.doc_url.is_none());
        assert!(commit.main_commit.is_none());
        let load = test_load(&nav, "F", "LE");
        assert!(load.events.is_empty());
        assert!(load.reads.is_empty());
        let reply = test_reply(&nav, 1, "F", Some("LE"), Some("net::ERR_UNSAFE_PORT"));
        assert!(reply.events.is_empty());
        assert!(matches!(
            call.slot.get(),
            Some(NavOutcome::Failed { ref code, ref message })
                if code == code::NAVIGATION_FAILED && message.contains("http://bad.test/")
                    && message.contains("ERR_UNSAFE_PORT")
        ));
        let snapshot = nav.snapshot();
        assert_eq!(snapshot["url"], "about:blank");
        assert_eq!(snapshot["finished"], 0);
        assert_eq!(snapshot["error"]["code"], code::NAVIGATION_FAILED);
        let late_commit = test_commit(&nav, "F", "LE", "chrome-error://chromewebdata/");
        let late_load = test_load(&nav, "F", "LE");
        assert!(late_commit.events.is_empty() && late_load.events.is_empty());
        assert!(late_load.reads.is_empty());

        let (nav, now) = test_nav();
        let call = begin_test(&nav, 2, "http://bad.test/", None, now);
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LE2", "http://bad.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LE2", "chrome-error://chromewebdata/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_load(&nav, "F", "LE2"), &mut Vec::new(), &mut Vec::new());
        let reply = test_reply(&nav, 2, "F", Some("LE2"), None);
        assert!(reply.events.is_empty());
        assert!(matches!(
            call.slot.get(),
            Some(NavOutcome::Failed { ref code, .. }) if code == code::NAVIGATION_FAILED
        ));
    }

    #[test]
    fn unprompted_error_page_emits_one_failure_and_never_finishes() {
        let (nav, _now) = test_nav();
        collect(
            test_start(&nav, "F", "LE", "http://bad.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let commit = test_commit(&nav, "F", "LE", "chrome-error://chromewebdata/");
        assert!(commit.events.is_empty());
        let load = test_load(&nav, "F", "LE");
        assert!(load.reads.is_empty());
        assert_eq!(
            load.events,
            vec![ViewEvent::NavigationFailed {
                url: "http://bad.test/".to_string(),
                code: code::NAVIGATION_FAILED.to_string(),
                message: "chrome-error".to_string(),
            }]
        );
        let duplicate = test_load(&nav, "F", "LE");
        assert!(duplicate.events.is_empty() && duplicate.reads.is_empty());
        let snapshot = nav.snapshot();
        assert_eq!(snapshot["url"], "about:blank");
        assert_eq!(snapshot["finished"], 0);
        assert_eq!(snapshot["error"]["code"], code::NAVIGATION_FAILED);
        let fragment = nav.on_navigated_within_document(
            "F",
            "about:blank#late",
            Instant::now(),
        );
        assert!(fragment.events.is_empty());
        assert!(fragment.doc_url.is_none());
    }

    #[test]
    fn destroyed_context_or_failed_read_cannot_succeed() {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, "https://ctx.test/", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LC", "https://ctx.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", Some("LC"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LC", "https://ctx.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 7), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LC");
        assert_eq!(load.reads.len(), 1);
        nav.on_context_destroyed(7);
        let read = &load.reads[0];
        let effects = test_read_ok(&nav, read, "https://ctx.test/", "Ctx");
        assert!(effects.events.is_empty());
        assert!(matches!(
            call.slot.get(),
            Some(NavOutcome::Failed { ref code, ref message })
                if code == code::NAVIGATION_FAILED && message.contains("context")
        ));
        assert_eq!(nav.snapshot()["finished"], 0);
        assert_eq!(nav.snapshot()["title"], "");

        let (nav, now) = test_nav();
        let call = begin_test(&nav, 2, "https://read.test/", None, now);
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LR", "https://read.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 2, "F", Some("LR"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LR", "https://read.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 8), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LR");
        let effects = nav.apply_read(
            load.reads[0].token,
            Err("evaluate failed".to_string()),
            now,
        );
        assert!(effects.events.is_empty());
        assert!(matches!(
            call.slot.get(),
            Some(NavOutcome::Failed { ref code, ref message })
                if code == code::NAVIGATION_FAILED && message.contains("read failed")
        ));
        assert_eq!(nav.snapshot()["finished"], 0);
    }

    #[test]
    fn renderer_failed_read_emits_one_unprompted_failure() {
        let (nav, _now) = test_nav();
        collect(
            test_start(&nav, "F", "LR", "https://renderer.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LR", "https://renderer.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 8), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LR");
        assert_eq!(load.reads.len(), 1);
        nav.on_context_destroyed(8);
        let effects = test_read_ok(&nav, &load.reads[0], "https://renderer.test/", "R");
        assert_eq!(
            effects.events,
            vec![ViewEvent::NavigationFailed {
                url: "https://renderer.test/".to_string(),
                code: code::NAVIGATION_FAILED.to_string(),
                message: "document execution context is no longer current".to_string(),
            }]
        );
        assert_eq!(nav.snapshot()["finished"], 0);
        assert_eq!(nav.snapshot()["error"]["code"], code::NAVIGATION_FAILED);
    }

    #[test]
    fn loading_failed_correlates_main_frame_loader_and_ignores_aborted() {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, "https://fail.test/", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LF", "https://fail.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", Some("LF"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LF", "https://fail.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        for effects in [
            nav.on_loading_failed(Some("child"), Some("LF"), "child bad", false, now),
            nav.on_loading_failed(Some("F"), Some("OTHER"), "late old", false, now),
            nav.on_loading_failed(Some("F"), Some("LF"), "net::ERR_ABORTED", false, now),
            nav.on_loading_failed(Some("F"), Some("LF"), "net::ERR_ABORTED", true, now),
        ] {
            assert!(effects.events.is_empty());
            assert!(call.slot.get().is_none());
        }
        let failed = nav.on_loading_failed(Some("F"), Some("LF"), "boom", false, now);
        assert!(failed.events.is_empty());
        assert!(matches!(
            call.slot.get(),
            Some(NavOutcome::Failed { ref code, ref message })
                if code == code::NAVIGATION_FAILED && message.contains("https://fail.test/")
                    && message.contains("boom")
        ));
        assert_eq!(nav.snapshot()["finished"], 0);
        let duplicate = nav.on_loading_failed(Some("F"), Some("LF"), "boom", false, now);
        assert!(duplicate.events.is_empty());
    }

    #[test]
    fn typed_same_document_fragment_waits_for_start_reply_and_event() {
        for order in ["reply_then_fragment", "fragment_then_reply"] {
            let (nav, now) = test_nav();
            test_context(&nav, 5);
            let url = "about:blank#section";
            let call = begin_test(&nav, 1, url, None, now);
            nav.on_fence(1);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            match order {
                "reply_then_fragment" => {
                    collect(
                        test_start(&nav, "F", "LS", url, "sameDocument"),
                        &mut events,
                        &mut reads,
                    );
                    collect(
                        test_reply(&nav, 1, "F", None, None),
                        &mut events,
                        &mut reads,
                    );
                    assert!(reads.is_empty());
                    collect(
                        nav.on_navigated_within_document("F", url, now),
                        &mut events,
                        &mut reads,
                    );
                }
                "fragment_then_reply" => {
                    collect(
                        test_start(&nav, "F", "LS", url, "sameDocument"),
                        &mut events,
                        &mut reads,
                    );
                    collect(
                        nav.on_navigated_within_document("F", url, now),
                        &mut events,
                        &mut reads,
                    );
                    assert!(reads.is_empty());
                    collect(
                        test_reply(&nav, 1, "F", None, None),
                        &mut events,
                        &mut reads,
                    );
                }
                _ => unreachable!(),
            }
            assert_eq!(reads.len(), 1, "{order}");
            assert!(events.is_empty());
            events.extend(finish_reads(&nav, &reads, url, "Fragment"));
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: url.to_string(),
                    title: "Fragment".to_string(),
                }),
                "{order}"
            );
            assert_eq!(
                events,
                vec![ViewEvent::NavigationFinished {
                    url: url.to_string(),
                    title: "Fragment".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                }],
                "{order}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], url);
            assert_eq!(snapshot["title"], "Fragment");
            assert_eq!(snapshot["started"], 0);
            assert_eq!(snapshot["finished"], 1);
        }
    }

    #[test]
    fn same_document_requires_exact_url_and_ignores_history_typed_start() {
        let (nav, now) = test_nav();
        test_context(&nav, 5);
        let url = "about:blank#wanted";
        let call = begin_test(&nav, 1, url, None, now);
        nav.on_fence(1);
        let mut reads = Vec::new();
        collect(test_start(&nav, "F", "LS", url, "sameDocument"), &mut Vec::new(), &mut reads);
        collect(test_reply(&nav, 1, "F", None, None), &mut Vec::new(), &mut reads);
        collect(
            nav.on_navigated_within_document("F", "about:blank#other", now),
            &mut Vec::new(),
            &mut reads,
        );
        assert!(reads.is_empty());
        let timeout = nav.timeout(&call, now + Duration::from_secs(31));
        assert!(matches!(timeout, NavOutcome::Aborted(_)));
        assert_eq!(nav.snapshot()["finished"], 0);

        let (nav, now) = test_nav();
        test_context(&nav, 5);
        let url = "about:blank";
        let call = begin_test(&nav, 2, url, None, now);
        nav.on_fence(2);
        let mut reads = Vec::new();
        collect(
            test_start(&nav, "F", "LSH", url, "historySameDocument"),
            &mut Vec::new(),
            &mut reads,
        );
        collect(test_reply(&nav, 2, "F", None, None), &mut Vec::new(), &mut reads);
        collect(
            nav.on_navigated_within_document("F", url, now),
            &mut Vec::new(),
            &mut reads,
        );
        assert!(reads.is_empty());
        assert!(call.slot.get().is_none());
        assert_eq!(nav.snapshot()["finished"], 0);
        collect(
            test_start(&nav, "F", "LSE", url, "sameDocument"),
            &mut Vec::new(),
            &mut reads,
        );
        collect(
            nav.on_navigated_within_document("F", url, now),
            &mut Vec::new(),
            &mut reads,
        );
        assert_eq!(reads.len(), 1);
        let events = finish_reads(&nav, &reads, url, "Equal");
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: url.to_string(),
                title: "Equal".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: url.to_string(),
                title: "Equal".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );

        let (nav, now) = test_nav();
        test_context(&nav, 5);
        let call = begin_test(&nav, 3, "about:blank", None, now);
        nav.on_fence(3);
        let mut reads = Vec::new();
        collect(
            test_start(&nav, "F", "LSE", "about:blank", "sameDocument"),
            &mut Vec::new(),
            &mut reads,
        );
        collect(test_reply(&nav, 3, "F", None, None), &mut Vec::new(), &mut reads);
        collect(
            nav.on_navigated_within_document("F", "about:blank", now),
            &mut Vec::new(),
            &mut reads,
        );
        assert_eq!(reads.len(), 1);
        let events = finish_reads(&nav, &reads, "about:blank", "Equal");
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: "about:blank".to_string(),
                title: "Equal".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: "about:blank".to_string(),
                title: "Equal".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
    }

    #[test]
    fn loader_reply_wins_over_provisional_fragment_evidence() {
        let (nav, now) = test_nav();
        let fragment = "about:blank#section";
        let call = begin_test(&nav, 1, fragment, None, now);
        nav.on_fence(1);
        let mut reads = Vec::new();
        collect(
            test_start(&nav, "F", "LS", fragment, "sameDocument"),
            &mut Vec::new(),
            &mut reads,
        );
        collect(
            nav.on_navigated_within_document("F", fragment, now),
            &mut Vec::new(),
            &mut reads,
        );
        let reply = test_reply(&nav, 1, "F", Some("LF"), None);
        assert!(reply.events.is_empty());
        assert!(reply.reads.is_empty());
        assert!(reads.is_empty());
        assert!(call.slot.get().is_none());
        let g = nav.inner.lock().expect("nav");
        assert!(g.call.as_ref().is_some_and(|c| c.reply_loader.as_deref() == Some("LF")));
        drop(g);
        collect(
            test_commit(&nav, "F", "LF", "https://fresh.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 4), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LF");
        assert_eq!(load.reads.len(), 1);
        let events = finish_reads(&nav, &load.reads, "https://fresh.test/", "Fresh");
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://fresh.test/".to_string(),
                title: "Fresh".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: "https://fresh.test/".to_string(),
                title: "Fresh".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
    }

    #[test]
    fn replacement_aborts_provisional_fragment_and_invalidates_candidate() {
        let (nav, now) = test_nav();
        let fragment = "about:blank#section";
        let call = begin_test(&nav, 1, fragment, None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LS", fragment, "sameDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", None, None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            nav.on_navigated_within_document("F", fragment, now),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let start = test_start(&nav, "F", "LR", "https://replace.test/", "differentDocument");
        assert!(start.events.is_empty());
        assert!(matches!(call.slot.get(), Some(NavOutcome::Aborted(_))));
        let load = test_load(&nav, "F", "LR");
        assert!(load.reads.is_empty());
    }

    #[test]
    fn after_load_same_document_update_uses_cached_title_and_no_new_start() {
        let (nav, now) = test_nav();
        collect(
            test_start(&nav, "F", "LA", "https://app.test/home", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LA", "https://app.test/home"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 2), &mut Vec::new(), &mut Vec::new());
        let load = test_load(&nav, "F", "LA");
        finish_reads(&nav, &load.reads, "https://app.test/home", "App Title");
        let snapshot_before = nav.snapshot();
        let update = nav.on_navigated_within_document("F", "https://app.test/#/route", now);
        assert_eq!(
            update.events,
            vec![ViewEvent::RouteChanged {
                url: "https://app.test/#/route".to_string(),
                title: "App Title".to_string(),
            }]
        );
        let snapshot_after = nav.snapshot();
        assert_eq!(snapshot_after["url"], "https://app.test/#/route");
        assert_eq!(snapshot_after["title"], "App Title");
        assert_eq!(snapshot_after["started"], snapshot_before["started"]);
        assert_eq!(snapshot_after["finished"], snapshot_before["finished"]);
    }

    #[test]
    fn boot_route_changes_finish_with_live_route_and_title_once() {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, "https://app.test/home", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LB", "https://app.test/home", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", Some("LB"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LB", "https://app.test/home"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 6), &mut Vec::new(), &mut Vec::new());
        collect(
            nav.on_navigated_within_document("F", "https://app.test/#/boot", now),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert!(call.slot.get().is_none());
        let load = test_load(&nav, "F", "LB");
        assert_eq!(load.reads.len(), 1);
        let events = finish_reads(&nav, &load.reads, "https://app.test/#/boot", "Live Title");
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: "https://app.test/#/boot".to_string(),
                title: "Live Title".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(
            call.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://app.test/#/boot".to_string(),
                title: "Live Title".to_string(),
            })
        );
        assert_eq!(nav.snapshot()["url"], "https://app.test/#/boot");
        assert_eq!(nav.snapshot()["finished"], 1);
    }

    #[test]
    fn old_cleanup_after_new_registration_is_ignored() {
        let (nav, now) = test_nav();
        let first = begin_test(&nav, 1, "https://old.test/", None, now);
        nav.on_fence(1);
        collect(
            test_start(&nav, "F", "LO", "https://old.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 1, "F", Some("LO"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LO", "https://old.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 3), &mut Vec::new(), &mut Vec::new());
        let old_load = test_load(&nav, "F", "LO");
        assert_eq!(old_load.reads.len(), 1);
        let old_read = old_load.reads[0].token;
        let second = begin_test(&nav, 2, "https://new.test/", None, now);
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        let old_result = nav.apply_read(
            old_read,
            Ok(json!({"result": {"value": {"u": "https://old.test/", "t": "Old"}}})),
            now,
        );
        assert!(old_result.events.is_empty() && old_result.reads.is_empty());
        assert!(second.slot.get().is_none());
        nav.on_fence(2);
        collect(
            test_start(&nav, "F", "LN", "https://new.test/", "differentDocument"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_reply(&nav, 2, "F", Some("LN"), None),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(
            test_commit(&nav, "F", "LN", "https://new.test/"),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        collect(test_context(&nav, 4), &mut Vec::new(), &mut Vec::new());
        let new_load = test_load(&nav, "F", "LN");
        let events = finish_reads(&nav, &new_load.reads, "https://new.test/", "New");
        assert_eq!(
            second.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://new.test/".to_string(),
                title: "New".to_string(),
            })
        );
        assert_eq!(
            events,
            vec![ViewEvent::NavigationFinished {
                url: "https://new.test/".to_string(),
                title: "New".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(nav.snapshot()["url"], "https://new.test/");
        assert_eq!(nav.snapshot()["finished"], 1);
    }

    #[test]
    fn bounded_navigation_state_drops_old_allocations_after_many_data_loads() {
        let (nav, now) = test_nav();
        let payload = "x".repeat(32 * 1024);
        for index in 0..128u64 {
            let data_url = format!("data:text/html;base64,{payload}");
            let loader = format!("L{index}");
            let base = format!("https://page{index}.test/");
            let call = begin_test(&nav, index + 1, &data_url, Some(&base), now);
            nav.on_fence(index + 1);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            collect(
                test_start(&nav, "F", &loader, &data_url, "differentDocument"),
                &mut events,
                &mut reads,
            );
            collect(
                test_start(&nav, "child", "child-loader", "https://child.test/", "differentDocument"),
                &mut events,
                &mut reads,
            );
            collect(
                test_reply(&nav, index + 1, "F", Some(&loader), None),
                &mut events,
                &mut reads,
            );
            collect(
                test_commit(&nav, "F", &loader, &data_url),
                &mut events,
                &mut reads,
            );
            collect(test_context(&nav, index as i64 + 10), &mut events, &mut reads);
            collect(test_load(&nav, "F", &loader), &mut events, &mut reads);
            collect(test_load(&nav, "child", "child-loader"), &mut events, &mut reads);
            assert_eq!(reads.len(), 1, "iteration {index}");
            let events = finish_reads(&nav, &reads, &data_url, &format!("T{index}"));
            assert_eq!(events.len(), 1, "iteration {index}");
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: base.clone(),
                    title: format!("T{index}"),
                }),
                "iteration {index}"
            );
            let g = nav.inner.lock().expect("nav");
            assert!(g.call.is_none());
            assert!(g.read.is_none());
            let attempt = g.attempt.as_ref().expect("attempt");
            assert!(attempt.finished);
            assert!(attempt.started_url.is_empty());
            assert!(attempt.raw_commit_url.is_none());
            assert!(attempt.base_override.is_none());
            assert!(attempt.frame_id.is_none());
            assert!(attempt.loader_id.len() < 32);
        }
        let small_url = "data:text/html,ok";
        let small = begin_test(&nav, 300, small_url, Some("https://small.test/"), now);
        nav.on_fence(300);
        let mut events = Vec::new();
        let mut reads = Vec::new();
        collect(
            test_start(&nav, "F", "LS", small_url, "differentDocument"),
            &mut events,
            &mut reads,
        );
        collect(
            test_reply(&nav, 300, "F", Some("LS"), None),
            &mut events,
            &mut reads,
        );
        collect(
            test_commit(&nav, "F", "LS", small_url),
            &mut events,
            &mut reads,
        );
        collect(test_context(&nav, 400), &mut events, &mut reads);
        collect(test_load(&nav, "F", "LS"), &mut events, &mut reads);
        let events = finish_reads(&nav, &reads, small_url, "S");
        assert_eq!(events.len(), 1);
        assert_eq!(
            small.slot.get(),
            Some(NavOutcome::Loaded {
                url: "https://small.test/".to_string(),
                title: "S".to_string(),
            })
        );
        let g = nav.inner.lock().expect("nav");
        let doc = g.document.as_ref().expect("document");
        assert!(doc.url.len() < 64);
        assert!(doc.url.capacity() < 4096);
        assert!(doc.title.len() < 16);
        assert!(doc.title.capacity() < 4096);
        let attempt = g.attempt.as_ref().expect("attempt");
        assert!(attempt.started_url.capacity() == 0);
        assert!(attempt.loader_id.len() < 32);
        assert!(g.call.is_none());
        assert!(g.read.is_none());
        assert_eq!(g.started_count, 129);
        assert_eq!(g.finished_count, 129);
    }

    #[test]
    fn initial_no_reply_deadline_is_timeout_and_ticket_releases_on_reply() {
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 1, "https://initial.test/", None, now);
        assert!(!ticket_released(&nav, call.id));
        let outcome = nav.timeout(&call, now + Duration::from_secs(31));
        assert!(matches!(
            outcome,
            NavOutcome::Failed { ref code, .. } if code == code::TIMEOUT
        ));
        let (nav, now) = test_nav();
        let call = begin_test(&nav, 2, "https://reply.test/", None, now);
        assert!(!ticket_released(&nav, call.id));
        test_reply(&nav, 2, "F", Some("L"), None);
        assert!(ticket_released(&nav, call.id));
    }

    #[test]
    fn load_outcome_maps_success_abort_and_failure_codes() {
        let loaded = json!({"url": "https://ok.test/", "title": "Okay"});
        assert_eq!(
            map_load_outcome(Ok(LoadOutcome::Loaded(loaded.clone()))).expect("loaded"),
            loaded
        );
        let aborted = map_load_outcome(Ok(LoadOutcome::Aborted(
            "navigation replaced".to_string(),
        )))
        .expect_err("aborted");
        assert_eq!(aborted.code(), code::NAVIGATION_ABORTED);
        assert!(aborted.to_string().contains("navigation replaced"));
        let failed = map_load_outcome(Err(Error::proto(
            code::NAVIGATION_FAILED,
            "real failure",
        )))
        .expect_err("failed");
        assert_eq!(failed.code(), code::NAVIGATION_FAILED);
        let timed_out =
            map_load_outcome(Err(Error::proto(code::TIMEOUT, "stalled"))).expect_err("timeout");
        assert_eq!(timed_out.code(), code::TIMEOUT);
    }

    #[test]
    fn fragment_on_loaded_page_reads_title_once_without_start() {
        for order in ["reply_then_event", "event_then_reply"] {
            let (nav, now) = test_nav();
            let page = "https://app.test/page";
            complete_load_with_title(&nav, 1, "LA", page, "Page A", 5, now);
            let fragment = "https://app.test/page#detail";
            let call = begin_test(&nav, 2, fragment, None, now);
            nav.on_fence(2);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            collect(
                test_start(&nav, "F", "LS", fragment, "sameDocument"),
                &mut events,
                &mut reads,
            );
            if order == "reply_then_event" {
                collect(
                    test_reply(&nav, 2, "F", None, None),
                    &mut events,
                    &mut reads,
                );
                assert!(reads.is_empty(), "{order}");
                collect(
                    nav.on_navigated_within_document("F", fragment, now),
                    &mut events,
                    &mut reads,
                );
            } else {
                collect(
                    nav.on_navigated_within_document("F", fragment, now),
                    &mut events,
                    &mut reads,
                );
                assert!(reads.is_empty(), "{order}");
                collect(
                    test_reply(&nav, 2, "F", None, None),
                    &mut events,
                    &mut reads,
                );
            }
            assert_eq!(reads.len(), 1, "{order}");
            assert!(events.is_empty(), "{order}: {events:?}");
            let finished = finish_reads(&nav, &reads, fragment, "Page A");
            assert_eq!(
                finished,
                vec![ViewEvent::NavigationFinished {
                    url: fragment.to_string(),
                    title: "Page A".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                }],
                "{order}"
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: fragment.to_string(),
                    title: "Page A".to_string(),
                }),
                "{order}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], fragment, "{order}");
            assert_eq!(snapshot["title"], "Page A", "{order}");
            assert_eq!(snapshot["started"], 1, "{order}");
            assert_eq!(snapshot["finished"], 2, "{order}");
        }
    }

    #[test]
    fn old_script_history_does_not_release_pending_cross_document_load() {
        for timing in ["before_start", "after_start", "after_commit"] {
            let (nav, now) = test_nav();
            complete_load_with_title(&nav, 1, "LA", "https://a.test/doc", "Page A", 5, now);
            let next = "https://b.test/next";
            let call = begin_test(&nav, 2, next, None, now);
            nav.on_fence(2);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            if timing == "before_start" {
                collect(
                    nav.on_navigated_within_document("F", "https://a.test/doc#old", now),
                    &mut events,
                    &mut reads,
                );
                assert!(call.slot.get().is_none(), "{timing}");
                assert!(events.is_empty() && reads.is_empty(), "{timing}");
                assert_eq!(
                    nav.snapshot()["url"],
                    "https://a.test/doc#old",
                    "{timing}"
                );
                assert_eq!(nav.snapshot()["title"], "Page A", "{timing}");
            }
            collect(
                test_start(&nav, "F", "LB", next, "differentDocument"),
                &mut events,
                &mut reads,
            );
            if timing == "after_start" {
                collect(
                    nav.on_navigated_within_document("F", "https://a.test/doc#old", now),
                    &mut events,
                    &mut reads,
                );
                assert!(call.slot.get().is_none(), "{timing}");
                assert!(events.is_empty() && reads.is_empty(), "{timing}");
                assert_eq!(
                    nav.snapshot()["url"],
                    "https://a.test/doc#old",
                    "{timing}"
                );
                assert_eq!(nav.snapshot()["title"], "Page A", "{timing}");
            }
            collect(
                test_reply(&nav, 2, "F", Some("LB"), None),
                &mut events,
                &mut reads,
            );
            collect(test_commit(&nav, "F", "LB", next), &mut events, &mut reads);
            if timing == "after_commit" {
                collect(
                    nav.on_navigated_within_document("F", "https://a.test/doc#old", now),
                    &mut events,
                    &mut reads,
                );
                assert!(call.slot.get().is_none(), "{timing}");
                assert!(
                    events.iter().all(|event| !matches!(
                        event,
                        ViewEvent::NavigationFinished { .. } | ViewEvent::NavigationFailed { .. }
                    )),
                    "{timing}: {events:?}"
                );
                assert!(reads.is_empty(), "{timing}");
                assert_eq!(nav.snapshot()["title"], "", "{timing}");
            }
            collect(test_context(&nav, 6), &mut events, &mut reads);
            collect(test_load(&nav, "F", "LB"), &mut events, &mut reads);
            assert_eq!(reads.len(), 1, "{timing}");
            let finished = finish_reads(&nav, &reads, next, "B Title");
            assert_eq!(
                finished,
                vec![ViewEvent::NavigationFinished {
                    url: next.to_string(),
                    title: "B Title".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                }],
                "{timing}"
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: next.to_string(),
                    title: "B Title".to_string(),
                }),
                "{timing}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], next, "{timing}");
            assert_eq!(snapshot["title"], "B Title", "{timing}");
            assert_eq!(snapshot["started"], 2, "{timing}");
            assert_eq!(snapshot["finished"], 2, "{timing}");
            assert!(
                events
                    .iter()
                    .all(|event| !matches!(event, ViewEvent::NavigationFailed { .. })),
                "{timing}: {events:?}"
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, ViewEvent::NavigationFinished { .. }))
                    .count(),
                0,
                "{timing}: {events:?}"
            );
        }
    }

    #[test]
    fn old_script_history_before_typed_start_never_completes_or_aborts_fragment() {
        for variant in ["reply_old_typed", "old_typed_reply", "equal_url_old_typed"] {
            let (nav, now) = test_nav();
            let page = "https://a.test/page";
            complete_load_with_title(&nav, 1, "LA", page, "Page A", 5, now);
            let (requested, typed, other, exact) = if variant == "equal_url_old_typed" {
                (
                    page.to_string(),
                    page.to_string(),
                    "https://a.test/page#old".to_string(),
                    page.to_string(),
                )
            } else {
                let fragment = "https://a.test/page#section";
                (
                    fragment.to_string(),
                    fragment.to_string(),
                    "https://a.test/page#old".to_string(),
                    fragment.to_string(),
                )
            };
            let call = begin_test(&nav, 2, &requested, None, now);
            nav.on_fence(2);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            if variant == "reply_old_typed" || variant == "equal_url_old_typed" {
                collect(
                    test_reply(&nav, 2, "F", None, None),
                    &mut events,
                    &mut reads,
                );
                collect(
                    nav.on_navigated_within_document("F", &other, now),
                    &mut events,
                    &mut reads,
                );
                assert!(call.slot.get().is_none(), "{variant}");
                assert!(reads.is_empty(), "{variant}");
                assert!(events.is_empty(), "{variant}: {events:?}");
                collect(
                    test_start(&nav, "F", "LS", &typed, "sameDocument"),
                    &mut events,
                    &mut reads,
                );
            } else {
                collect(
                    nav.on_navigated_within_document("F", &other, now),
                    &mut events,
                    &mut reads,
                );
                assert!(call.slot.get().is_none(), "{variant}");
                collect(
                    test_start(&nav, "F", "LS", &typed, "sameDocument"),
                    &mut events,
                    &mut reads,
                );
                collect(
                    test_reply(&nav, 2, "F", None, None),
                    &mut events,
                    &mut reads,
                );
            }
            collect(
                nav.on_navigated_within_document("F", &other, now),
                &mut events,
                &mut reads,
            );
            assert!(reads.is_empty(), "{variant}");
            assert!(call.slot.get().is_none(), "{variant}");
            assert!(events.is_empty(), "{variant}: {events:?}");
            collect(
                nav.on_navigated_within_document("F", &exact, now),
                &mut events,
                &mut reads,
            );
            assert_eq!(reads.len(), 1, "{variant}");
            assert!(events.is_empty(), "{variant}: {events:?}");
            let finished = finish_reads(&nav, &reads, &exact, "Page A");
            assert_eq!(
                finished,
                vec![ViewEvent::NavigationFinished {
                    url: exact.clone(),
                    title: "Page A".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                }],
                "{variant}"
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: exact.clone(),
                    title: "Page A".to_string(),
                }),
                "{variant}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], exact, "{variant}");
            assert_eq!(snapshot["title"], "Page A", "{variant}");
            assert_eq!(snapshot["started"], 1, "{variant}");
            assert_eq!(snapshot["finished"], 2, "{variant}");
        }
    }

    #[test]
    fn replacement_same_url_isolates_provisional_fragment_callers() {
        let (nav, now) = test_nav();
        let page = "https://a.test/page";
        complete_load_with_title(&nav, 1, "LA", page, "Page A", 5, now);
        let fragment = "https://a.test/page#section";
        let first = begin_test(&nav, 2, fragment, None, now);
        nav.on_fence(2);
        let mut ignored_events = Vec::new();
        let mut reads = Vec::new();
        collect(
            test_start(&nav, "F", "LS1", fragment, "sameDocument"),
            &mut ignored_events,
            &mut reads,
        );
        collect(
            test_reply(&nav, 2, "F", None, None),
            &mut ignored_events,
            &mut reads,
        );
        collect(
            nav.on_navigated_within_document("F", fragment, now),
            &mut ignored_events,
            &mut reads,
        );
        assert_eq!(reads.len(), 1);
        let stale_read = reads.remove(0);
        let second = begin_test(&nav, 3, fragment, None, now);
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        assert!(second.slot.get().is_none());
        let stale = nav.apply_read(
            stale_read.token,
            Ok(json!({"result": {"value": {"t": "Stale Title"}}})),
            now,
        );
        assert!(stale.events.is_empty());
        assert!(stale.reads.is_empty());
        assert!(second.slot.get().is_none());
        assert_eq!(nav.snapshot()["title"], "Page A");
        nav.on_fence(3);
        let mut events = Vec::new();
        let mut new_reads = Vec::new();
        collect(
            test_start(&nav, "F", "LS2", fragment, "sameDocument"),
            &mut events,
            &mut new_reads,
        );
        collect(
            test_reply(&nav, 3, "F", None, None),
            &mut events,
            &mut new_reads,
        );
        collect(
            nav.on_navigated_within_document("F", fragment, now),
            &mut events,
            &mut new_reads,
        );
        assert_eq!(new_reads.len(), 1);
        assert_ne!(new_reads[0].token, stale_read.token);
        assert!(events.is_empty(), "{events:?}");
        let finished = finish_reads(&nav, &new_reads, fragment, "Page A");
        assert_eq!(
            finished,
            vec![ViewEvent::NavigationFinished {
                url: fragment.to_string(),
                title: "Page A".to_string(),
                can_go_back: false,
                can_go_forward: false,
            }]
        );
        assert_eq!(
            second.slot.get(),
            Some(NavOutcome::Loaded {
                url: fragment.to_string(),
                title: "Page A".to_string(),
            })
        );
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        let snapshot = nav.snapshot();
        assert_eq!(snapshot["url"], fragment);
        assert_eq!(snapshot["title"], "Page A");
        assert_eq!(snapshot["started"], 1);
        assert_eq!(snapshot["finished"], 2);
    }

    #[test]
    fn after_load_push_replace_hash_and_back_update_snapshot() {
        let (nav, now) = test_nav();
        let page = "https://app.test/home/index.html";
        complete_load_with_title(&nav, 1, "LA", page, "App Title", 5, now);
        let baseline = nav.snapshot();
        assert_eq!(baseline["url"], page);
        assert_eq!(baseline["title"], "App Title");
        assert_eq!(baseline["started"], 1);
        assert_eq!(baseline["finished"], 1);
        // Stock: `ClientOnPageFinishedTest.testNotCalledForHistoryApi` and
        // `testCalledForHistoryApiFragmentNavigation`.
        for (route, finishes) in [
            ("https://app.test/home/pushed", false),
            ("https://app.test/home/replaced", false),
            ("https://app.test/home/replaced#section", true),
            ("https://app.test/home/replaced", true),
        ] {
            let effects = nav.on_navigated_within_document("F", route, now);
            assert!(effects.reads.is_empty(), "{route}");
            assert_eq!(effects.doc_url.as_deref(), Some(route), "{route}");
            let expected = if finishes {
                finished_event(route, "App Title")
            } else {
                ViewEvent::RouteChanged {
                    url: route.to_string(),
                    title: "App Title".to_string(),
                }
            };
            assert_eq!(effects.events, vec![expected], "{route}");
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], route, "{route}");
            assert_eq!(snapshot["title"], "App Title", "{route}");
            assert_eq!(snapshot["started"], baseline["started"], "{route}");
            assert_eq!(snapshot["finished"], baseline["finished"], "{route}");
        }
    }

    #[test]
    fn boot_routes_after_titled_page_do_not_early_finish_or_rewind() {
        let requested = "https://app.test/root.html";
        for route in [
            "https://app.test/root.html#/home",
            "https://app.test/home",
            "https://app.test/?clean",
        ] {
            let (nav, now) = test_nav();
            complete_load_with_title(&nav, 1, "LA", "https://a.test/old", "Old Title", 5, now);
            let call = begin_test(&nav, 2, requested, None, now);
            nav.on_fence(2);
            let mut events = Vec::new();
            let mut reads = Vec::new();
            collect(
                test_start(&nav, "F", "LB", requested, "differentDocument"),
                &mut events,
                &mut reads,
            );
            collect(
                test_reply(&nav, 2, "F", Some("LB"), None),
                &mut events,
                &mut reads,
            );
            collect(
                test_commit(&nav, "F", "LB", requested),
                &mut events,
                &mut reads,
            );
            collect(test_context(&nav, 7), &mut events, &mut reads);
            collect(
                nav.on_navigated_within_document("F", route, now),
                &mut events,
                &mut reads,
            );
            assert!(reads.is_empty(), "{route}");
            assert!(call.slot.get().is_none(), "{route}");
            assert!(
                events.iter().all(|event| !matches!(
                    event,
                    ViewEvent::NavigationFinished { .. } | ViewEvent::NavigationFailed { .. }
                )),
                "{route}: {events:?}"
            );
            let pending_snapshot = nav.snapshot();
            assert_eq!(pending_snapshot["url"], route, "{route}");
            assert_eq!(pending_snapshot["title"], "", "{route}");
            collect(test_load(&nav, "F", "LB"), &mut events, &mut reads);
            assert_eq!(reads.len(), 1, "{route}");
            let finished = finish_reads(&nav, &reads, route, "B Title");
            assert_eq!(
                finished,
                vec![ViewEvent::NavigationFinished {
                    url: route.to_string(),
                    title: "B Title".to_string(),
                    can_go_back: false,
                    can_go_forward: false,
                }],
                "{route}"
            );
            assert_eq!(
                call.slot.get(),
                Some(NavOutcome::Loaded {
                    url: route.to_string(),
                    title: "B Title".to_string(),
                }),
                "{route}"
            );
            let snapshot = nav.snapshot();
            assert_eq!(snapshot["url"], route, "{route}");
            assert_eq!(snapshot["title"], "B Title", "{route}");
            assert_eq!(snapshot["started"], 2, "{route}");
            assert_eq!(snapshot["finished"], 2, "{route}");
            assert!(
                events
                    .iter()
                    .all(|event| !matches!(event, ViewEvent::NavigationFailed { .. })),
                "{route}: {events:?}"
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, ViewEvent::NavigationFinished { .. }))
                    .count(),
                0,
                "{route}: {events:?}"
            );
            assert!(
                events.iter().all(|event| match event {
                    ViewEvent::NavigationCommitted { url } => url == requested,
                    _ => true,
                }),
                "{route}: {events:?}"
            );
        }
    }

    fn finished_event(url: &str, title: &str) -> ViewEvent {
        ViewEvent::NavigationFinished {
            url: url.to_string(),
            title: title.to_string(),
            can_go_back: false,
            can_go_forward: false,
        }
    }

    /// Run one explicit fragment load the way the engine reports it.
    fn complete_fragment(nav: &NavState, cdp: u64, requested: &str, url: &str) -> Vec<ViewEvent> {
        let now = Instant::now();
        let call = begin_test(nav, cdp, requested, None, now);
        nav.on_fence(cdp);
        let mut events = Vec::new();
        let mut reads = Vec::new();
        collect(test_start(nav, "F", "LS", url, "sameDocument"), &mut events, &mut reads);
        collect(test_reply(nav, cdp, "F", None, None), &mut events, &mut reads);
        collect(nav.on_navigated_within_document("F", url, now), &mut events, &mut reads);
        collect(nav.on_frame_stopped_loading("F"), &mut events, &mut reads);
        assert_eq!(reads.len(), 1, "{requested} must read without waiting");
        events.extend(finish_reads(nav, &reads, url, "Page"));
        assert!(
            matches!(call.slot.get(), Some(NavOutcome::Loaded { url: ref u, .. }) if u == url),
            "{requested}: {:?}",
            call.slot.get()
        );
        events
    }

    #[test]
    fn fragment_loads_match_the_engine_url_and_keep_later_fragments_finishing() {
        let page = "http://a.test/";
        let (nav, now) = test_nav();
        complete_load_with_title(&nav, 1, "LA", page, "Page", 5, now);
        for (cdp, requested, url) in [
            (2, "http://a.test/#a", "http://a.test/#a"),
            (3, "http://a.test/#my note", "http://a.test/#my%20note"),
            (4, "http://a.test#b", "http://a.test/#b"),
        ] {
            assert_eq!(
                complete_fragment(&nav, cdp, requested, url),
                vec![finished_event(url, "Page")]
            );
            let clicked = format!("{page}#clicked{cdp}");
            assert_eq!(
                nav.on_navigated_within_document("F", &clicked, now).events,
                vec![finished_event(&clicked, "Page")]
            );
        }
    }

    #[test]
    fn uncommitted_navigation_restores_the_live_document() {
        let page = "https://a.test/page";
        for case in ["renderer", "explicit", "explicit_download", "invalid"] {
            let (nav, now) = test_nav();
            complete_load_with_title(&nav, 1, "LA", page, "Page", 5, now);
            let mut events = Vec::new();
            let gone = "https://a.test/gone";
            if case == "renderer" {
                events.extend(test_start(&nav, "F", "LB", gone, "differentDocument").events);
            } else {
                let call = begin_test(&nav, 2, gone, None, now);
                nav.on_fence(2);
                let reply = if case == "invalid" {
                    Err(CdpError::Remote {
                        method: "Page.navigate".to_string(),
                        message: "Cannot navigate to invalid URL".to_string(),
                    })
                } else {
                    events.extend(test_start(&nav, "F", "LB", gone, "differentDocument").events);
                    Ok(json!({"frameId": "F", "loaderId": "LB", "errorText": "net::ERR_ABORTED",
                              "isDownload": case == "explicit_download"}))
                };
                events.extend(nav.on_reply(2, reply, now).events);
                assert_eq!(
                    matches!(call.slot.get(), Some(NavOutcome::Aborted(_))),
                    case != "invalid",
                    "{case}"
                );
            }
            events.extend(nav.on_frame_stopped_loading("F").events);
            let expected = if case == "explicit" {
                vec![ViewEvent::NavigationFailed {
                    url: gone.to_string(),
                    code: ERR_ABORTED.to_string(),
                    message: "net::ERR_ABORTED".to_string(),
                }]
            } else {
                Vec::new()
            };
            assert_eq!(events, expected, "{case}");
            let clicked = format!("{page}#clicked");
            assert_eq!(
                nav.on_navigated_within_document("F", &clicked, now).events,
                vec![finished_event(&clicked, "Page")],
                "{case}"
            );
            complete_fragment(&nav, 3, "https://a.test/page#x", "https://a.test/page#x");
        }
    }

    #[test]
    fn a_link_that_never_commits_does_not_swallow_the_loading_page_finish() {
        let (nav, now) = test_nav();
        let page = "https://a.test/page";
        let call = begin_test(&nav, 1, page, None, now);
        nav.on_fence(1);
        test_start(&nav, "F", "LA", page, "differentDocument");
        test_reply(&nav, 1, "F", Some("LA"), None);
        test_commit(&nav, "F", "LA", page);
        test_context(&nav, 5);
        test_start(&nav, "F", "LB", "https://a.test/file", "differentDocument");
        assert!(matches!(call.slot.get(), Some(NavOutcome::Aborted(_))));
        let stopped = nav.on_frame_stopped_loading("F");
        assert_eq!(stopped.reads.len(), 1);
        assert_eq!(
            finish_reads(&nav, &stopped.reads, page, "Page"),
            vec![finished_event(page, "Page")]
        );
        assert!(nav.on_frame_stopped_loading("F").reads.is_empty());
    }

    #[test]
    fn stopping_a_committed_load_finishes_it_once() {
        let (nav, now) = test_nav();
        let page = "https://a.test/page";
        let call = begin_test(&nav, 1, page, None, now);
        nav.on_fence(1);
        test_start(&nav, "F", "LA", page, "differentDocument");
        test_reply(&nav, 1, "F", Some("LA"), None);
        test_commit(&nav, "F", "LA", page);
        test_context(&nav, 5);
        assert!(nav.on_frame_stopped_loading("child").reads.is_empty());
        let stopped = nav.on_frame_stopped_loading("F");
        assert_eq!(stopped.reads.len(), 1);
        assert_eq!(
            finish_reads(&nav, &stopped.reads, page, "Page"),
            vec![finished_event(page, "Page")]
        );
        assert!(matches!(call.slot.get(), Some(NavOutcome::Loaded { .. })));
        assert!(test_load(&nav, "F", "LA").reads.is_empty());
    }

    /// A load that starts while the override's stop is being submitted is
    /// written after that stop, so the stop cannot abort it.
    #[test]
    fn a_load_cannot_start_between_the_override_check_and_its_stop() {
        let (nav, now) = test_nav();
        let wire = Mutex::new(Vec::new());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let stopped = nav.submit_override_stop(|| {
                scope.spawn(|| {
                    started_tx.send(()).expect("started");
                    let _ = nav.submit_call(
                        "https://e.test/own",
                        None,
                        1,
                        now + Duration::from_secs(30),
                        false,
                        || {
                            wire.lock().expect("wire").push("Page.navigate");
                            Err(CdpError::PipeClosed)
                        },
                    );
                });
                started_rx.recv().expect("load started");
                std::thread::sleep(Duration::from_millis(100));
                wire.lock().expect("wire").push("Page.stopLoading");
            });
            assert!(stopped.is_some(), "no load replaced the link yet");
        });
        assert_eq!(
            *wire.lock().expect("wire"),
            ["Page.stopLoading", "Page.navigate"]
        );
    }

    /// Negative twin: a load already on the wire suppresses the stop.
    #[test]
    fn an_unanswered_load_suppresses_the_override_stop() {
        let (nav, now) = test_nav();
        let _call = begin_test(&nav, 1, "https://e.test/own", None, now);
        assert!(nav.submit_override_stop(|| ()).is_none());
    }

    #[test]
    fn superseding_the_same_url_reports_no_engine_abort() {
        let (nav, now) = test_nav();
        let page = "https://a.test/page";
        let first = begin_test(&nav, 1, page, None, now);
        nav.on_fence(1);
        test_start(&nav, "F", "LA", page, "differentDocument");
        assert!(nav.explicit_load_unanswered());
        assert!(!nav.supersede_same_url("https://a.test/other"));
        assert!(nav.supersede_same_url(page));
        assert!(matches!(first.slot.get(), Some(NavOutcome::Aborted(_))));
        let reply = test_reply(&nav, 1, "F", Some("LA"), Some("net::ERR_ABORTED"));
        assert!(reply.events.is_empty());
        assert!(!nav.explicit_load_unanswered());
    }
}

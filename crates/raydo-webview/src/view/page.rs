//! What an app asks of a loaded page beyond navigation: load data under a base
//! URL, POST, extra headers, zoom, history moves, archives and page dialogs, and
//! the resource and console events behind the client callbacks.

use super::*;

/// The next main document request of a view, and what the app wants from it.
#[derive(Debug, Clone, Default)]
pub struct MainRequest {
    pub headers: Vec<(String, String)>,
    pub post: Option<Vec<u8>>,
    /// The committed page becomes the only history entry.
    pub replace_history: bool,
    document: Option<Document>,
}

#[derive(Debug, Clone)]
struct Document {
    mime: String,
    body: Vec<u8>,
}

#[derive(Debug, Default)]
pub(super) struct MainRequests {
    next: Option<(String, MainRequest)>,
    /// Documents the app loaded under a base URL. The engine asks for them again
    /// on reload and on history moves.
    documents: HashMap<String, Document>,
}

const MAX_DOCUMENTS: usize = 16;

const TIMERS_SHIM_SOURCE: &str = r#"
(() => {
  if (Object.prototype.hasOwnProperty.call(window, '__acosSetTimersPaused')) return;
  const getDesc = Object.getOwnPropertyDescriptor;
  const setProp = Object.defineProperty;
  const getProto = Object.getPrototypeOf;
  const slice = Array.prototype.slice;
  const nativeToString = Function.prototype.toString;
  const nativeEval = eval;
  const toNumber = (value) => +value;
  const now = performance.now.bind(performance);
  const texts = new WeakMap();
  const originalToStringDesc = getDesc(Function.prototype, 'toString');
  const patchedToString = ({ toString() {
    const text = texts.get(this);
    return text !== undefined ? text : nativeToString.call(this);
  } }).toString;
  setProp(patchedToString, 'name', { value: nativeToString.name, configurable: true });
  setProp(patchedToString, 'length', { value: nativeToString.length, configurable: true });
  texts.set(patchedToString, nativeToString.call(nativeToString));
  setProp(Function.prototype, 'toString', {
    value: patchedToString,
    writable: originalToStringDesc.writable,
    enumerable: originalToStringDesc.enumerable,
    configurable: originalToStringDesc.configurable,
  });
  const names = [
    'setTimeout',
    'setInterval',
    'clearTimeout',
    'clearInterval',
    'requestAnimationFrame',
    'cancelAnimationFrame',
  ];
  const natives = {};
  for (const name of names) {
    if (typeof window[name] === 'function') natives[name] = window[name];
  }
  const make = (native, impl) => {
    const wrapper = ({ call(...args) { return impl(this, args); } }).call;
    setProp(wrapper, 'name', { value: native.name, configurable: true });
    setProp(wrapper, 'length', { value: native.length, configurable: true });
    texts.set(wrapper, nativeToString.call(native));
    return wrapper;
  };
  const install = (name, wrapper) => {
    let owner = window;
    let desc = getDesc(owner, name);
    while (!desc && owner) {
      owner = getProto(owner);
      if (owner) desc = getDesc(owner, name);
    }
    if (!owner || !desc || !('value' in desc)) return;
    setProp(owner, name, {
      value: wrapper,
      writable: desc.writable,
      enumerable: desc.enumerable,
      configurable: desc.configurable,
    });
  };
  if (!natives.setTimeout || !natives.setInterval || !natives.clearTimeout || !natives.clearInterval) {
    return;
  }
  const origSetTimeout = natives.setTimeout.bind(window);
  const origClearTimeout = natives.clearTimeout.bind(window);
  const origRAF = natives.requestAnimationFrame
    ? natives.requestAnimationFrame.bind(window)
    : null;
  const origCAF = natives.cancelAnimationFrame
    ? natives.cancelAnimationFrame.bind(window)
    : null;
  let paused = false;
  let nextTimerId = 1;
  let nextRafId = 1;
  const timers = new Map();
  const rafs = new Map();
  const requireWindow = (self) => {
    if (self !== window) throw new TypeError('Illegal invocation');
  };
  const prepareHandler = (handler) => {
    if (typeof handler === 'function') return { callable: true, fn: handler };
    return { callable: false, script: '' + handler };
  };
  const runHandler = (handler, args) => {
    if (handler.callable) {
      handler.fn.apply(window, args);
    } else {
      nativeEval(handler.script);
    }
  };
  const toLong = (value) => {
    const number = toNumber(value);
    const int = number | 0;
    return int < 0 ? 0 : int;
  };
  const scheduleEntry = (id, entry) => {
    const delay = entry.remaining;
    entry.fireAt = now() + delay;
    entry.nativeId = origSetTimeout(() => {
      if (timers.get(id) !== entry || paused) return;
      entry.nativeId = null;
      if (entry.kind === 'timeout') {
        timers.delete(id);
        runHandler(entry.handler, entry.args);
      } else {
        entry.remaining = entry.delay;
        try {
          runHandler(entry.handler, entry.args);
        } finally {
          if (timers.get(id) === entry && !paused && entry.nativeId === null) {
            scheduleEntry(id, entry);
          }
        }
      }
    }, delay);
  };
  const scheduleRafEntry = (id, entry) => {
    if (!origRAF) return;
    entry.nativeId = origRAF((timestamp) => {
      if (rafs.get(id) !== entry || paused) return;
      rafs.delete(id);
      entry.nativeId = null;
      entry.handler.fn.apply(window, [timestamp]);
    });
  };
  const schedule = (self, args, kind) => {
    requireWindow(self);
    const handler = prepareHandler(args[0]);
    const delay = toLong(args[1]);
    const extra = slice.call(args, 2);
    const id = nextTimerId++;
    const entry = {
      kind,
      handler,
      args: extra,
      delay,
      remaining: delay,
      fireAt: 0,
      nativeId: null,
    };
    timers.set(id, entry);
    if (!paused) scheduleEntry(id, entry);
    return id;
  };
  const cancelTimer = (self, args) => {
    requireWindow(self);
    const key = toNumber(args[0]) | 0;
    const entry = timers.get(key);
    if (!entry) return;
    timers.delete(key);
    if (entry.nativeId !== null) {
      const nativeId = entry.nativeId;
      entry.nativeId = null;
      origClearTimeout(nativeId);
    }
  };
  const scheduleRaf = (self, args) => {
    requireWindow(self);
    const fn = args[0];
    if (typeof fn !== 'function') return origRAF(fn);
    const id = nextRafId++;
    const entry = { handler: { fn }, nativeId: null };
    rafs.set(id, entry);
    if (!paused) scheduleRafEntry(id, entry);
    return id;
  };
  const cancelRaf = (self, args) => {
    requireWindow(self);
    const key = toNumber(args[0]) | 0;
    const entry = rafs.get(key);
    if (!entry) return;
    rafs.delete(key);
    if (entry.nativeId !== null) {
      const nativeId = entry.nativeId;
      entry.nativeId = null;
      origCAF(nativeId);
    }
  };
  const setPaused = (next) => {
    const want = !!next;
    if (want !== paused) {
      if (want) {
        paused = true;
        const at = now();
        for (const [id, entry] of Array.from(timers.entries())) {
          if (timers.get(id) !== entry) continue;
          if (entry.nativeId !== null) {
            const nativeId = entry.nativeId;
            entry.nativeId = null;
            origClearTimeout(nativeId);
            const remaining = entry.fireAt - at;
            entry.remaining = remaining > 0 ? remaining : 0;
          }
        }
        if (origCAF) {
          for (const [id, entry] of Array.from(rafs.entries())) {
            if (rafs.get(id) !== entry) continue;
            if (entry.nativeId !== null) {
              const nativeId = entry.nativeId;
              entry.nativeId = null;
              origCAF(nativeId);
            }
          }
        }
      } else {
        paused = false;
        for (const [id, entry] of Array.from(timers.entries())) {
          if (timers.get(id) === entry && entry.nativeId === null && !paused) {
            scheduleEntry(id, entry);
          }
        }
        for (const [id, entry] of Array.from(rafs.entries())) {
          if (rafs.get(id) === entry && entry.nativeId === null && !paused) {
            scheduleRafEntry(id, entry);
          }
        }
      }
    }
    const frames = window.frames;
    for (let i = 0; i < frames.length; i++) {
      try {
        const child = frames[i];
        if (!child) continue;
        const fn = child.__acosSetTimersPaused;
        if (typeof fn === 'function') fn(want);
      } catch (_) {}
    }
    return paused;
  };
  install('setTimeout', make(natives.setTimeout, (self, args) => schedule(self, args, 'timeout')));
  install('setInterval', make(natives.setInterval, (self, args) => schedule(self, args, 'interval')));
  install('clearTimeout', make(natives.clearTimeout, cancelTimer));
  install('clearInterval', make(natives.clearInterval, cancelTimer));
  if (origRAF && origCAF) {
    install('requestAnimationFrame', make(natives.requestAnimationFrame, scheduleRaf));
    install('cancelAnimationFrame', make(natives.cancelAnimationFrame, cancelRaf));
  }
  setProp(window, '__acosSetTimersPaused', {
    value: setPaused,
    writable: false,
    enumerable: false,
    configurable: false,
  });
})();
"#;

const DAMAGE_SHIM_SOURCE: &str = r#"
(() => {
  if (window.__acosDamageWatch) return;
  let last = 0;
  let timer = null;
  const report = () => {
    timer = null;
    const now = performance.now();
    if (now - last < 16) {
      timer = setTimeout(report, Math.ceil(16 - (now - last)));
      return;
    }
    last = now;
    if (typeof window.__acos_webapi === 'function') {
      try { window.__acos_webapi(JSON.stringify({ kind: 'damage' })); } catch (e) {}
    }
  };
  const schedule = () => {
    if (timer === null) timer = setTimeout(report, 0);
  };
  const watch = () => {
    if (!document) return;
    new MutationObserver(schedule).observe(document, {
      subtree: true, childList: true, attributes: true, characterData: true,
    });
    window.addEventListener('load', schedule);
    window.addEventListener('resize', schedule);
  };
  Object.defineProperty(window, '__acosDamageWatch', { value: true });
  if (document.documentElement) watch();
  else window.addEventListener('DOMContentLoaded', watch, { once: true });
})();
"#;

const TITLE_SHIM_SOURCE: &str = r#"
(() => {
  if (window.__acosTitleWatch) return;
  let last = null;
  const send = () => {
    const title = document.title || '';
    if (title === last) return;
    last = title;
    if (typeof window.__acos_webapi === 'function') {
      try {
        window.__acos_webapi(JSON.stringify({
          kind: 'title', title, main: window.top === window,
        }));
      } catch (e) {}
    }
  };
  const watch = () => {
    if (document.documentElement) {
      new MutationObserver(send).observe(document, {
        subtree: true, childList: true, characterData: true,
      });
      send();
    }
  };
  Object.defineProperty(window, '__acosTitleWatch', { value: true });
  if (document.documentElement) watch();
  else window.addEventListener('DOMContentLoaded', watch, { once: true });
})();
"#;

const TIMERS_PAUSED_SOURCE: &str = "if (typeof window.__acosSetTimersPaused === 'function') window.__acosSetTimersPaused(true);";
const TIMERS_RESUMED_SOURCE: &str = "if (typeof window.__acosSetTimersPaused === 'function') window.__acosSetTimersPaused(false);";
const TIMERS_CALL_TIMEOUT: Duration = Duration::from_secs(5);

const GEOLOCATION_SHIM_SOURCE: &str = r#"
(() => {
  if (window.__acosWebApiGeo) return;
  const pending = new Map();
  let nextId = 1;
  const send = (msg) => {
    if (typeof window.__acos_webapi === 'function') {
      window.__acos_webapi(JSON.stringify(msg));
    }
  };
  const makeError = (code, message) => ({
    code,
    message: message || '',
    PERMISSION_DENIED: 1,
    POSITION_UNAVAILABLE: 2,
    TIMEOUT: 3,
  });
  const start = (watch, success, error, options) => {
    if (typeof success !== 'function') {
      throw new TypeError("Failed to execute on 'Geolocation': parameter 1 is not of type 'Function'.");
    }
    const id = nextId++;
    const opts = options || {};
    const entry = {
      watch,
      success,
      error: typeof error === 'function' ? error : null,
      timer: null,
    };
    if (typeof opts.timeout === 'number' && Number.isFinite(opts.timeout) && opts.timeout >= 0) {
      entry.timer = setTimeout(() => {
        if (!pending.has(id)) return;
        if (!watch) pending.delete(id);
        send({ kind: 'geo.cancel', id });
        if (entry.error) entry.error(makeError(3, 'Position acquisition timed out'));
      }, opts.timeout);
    }
    pending.set(id, entry);
    send({
      kind: 'geo.request',
      id,
      watch,
      origin: self.origin,
      href: location.href,
      secure: !!window.isSecureContext,
      highAccuracy: !!opts.enableHighAccuracy,
      maximumAge: typeof opts.maximumAge === 'number' && Number.isFinite(opts.maximumAge) ? opts.maximumAge : 0,
    });
    return id;
  };
  Object.defineProperty(window, '__acosWebApiGeo', {
    value: (id, payload) => {
      const entry = pending.get(id);
      if (!entry) return false;
      if (entry.timer !== null) {
        clearTimeout(entry.timer);
        entry.timer = null;
      }
      if (!entry.watch || !payload.ok) {
        pending.delete(id);
      }
      if (payload.ok) {
        const pos = {
          coords: {
            latitude: payload.latitude,
            longitude: payload.longitude,
            accuracy: payload.accuracy,
            altitude: payload.altitude === undefined ? null : payload.altitude,
            altitudeAccuracy: payload.altitudeAccuracy === undefined ? null : payload.altitudeAccuracy,
            heading: payload.heading === undefined ? null : payload.heading,
            speed: payload.speed === undefined ? null : payload.speed,
          },
          timestamp: payload.timestamp || Date.now(),
        };
        entry.success(pos);
      } else if (entry.error) {
        entry.error(makeError(payload.code || 2, payload.message || 'Position unavailable'));
      }
      return true;
    },
  });
  const geo = {
    getCurrentPosition(success, error, options) {
      start(false, success, error, options);
    },
    watchPosition(success, error, options) {
      return start(true, success, error, options);
    },
    clearWatch(id) {
      const entry = pending.get(id);
      if (entry) {
        if (entry.timer !== null) clearTimeout(entry.timer);
        pending.delete(id);
        send({ kind: 'geo.cancel', id });
      }
    },
  };
  try {
    Object.defineProperty(Navigator.prototype, 'geolocation', {
      configurable: true,
      get() { return geo; },
    });
  } catch (_) {
    Object.defineProperty(navigator, 'geolocation', {
      configurable: true,
      get() { return geo; },
    });
  }
})();
"#;

const PERMISSION_SHIM_SOURCE: &str = r#"
(() => {
  if (window.__acosWebApiPerm) return;
  const pending = new Map();
  let nextId = 1;
  const send = (msg) => {
    if (typeof window.__acos_webapi === 'function') {
      window.__acos_webapi(JSON.stringify(msg));
    }
  };
  Object.defineProperty(window, '__acosWebApiPerm', {
    value: (id, payload) => {
      const entry = pending.get(id);
      if (!entry) return false;
      pending.delete(id);
      if (payload.granted) {
        entry.reject(new DOMException(
          payload.message || 'Requested device not found',
          payload.errorName || 'NotFoundError'
        ));
      } else {
        entry.reject(new DOMException(
          payload.message || 'Permission denied',
          payload.errorName || 'NotAllowedError'
        ));
      }
      return true;
    },
  });
  const getUserMedia = (constraints) => {
    if (!window.isSecureContext) {
      return Promise.reject(new DOMException('Only secure origins are allowed', 'NotAllowedError'));
    }
    const c = constraints || {};
    const resources = [];
    if (c.audio) resources.push('android.webkit.resource.AUDIO_CAPTURE');
    if (c.video) resources.push('android.webkit.resource.VIDEO_CAPTURE');
    if (resources.length === 0) {
      return Promise.reject(new TypeError(
        "Failed to execute 'getUserMedia' on 'MediaDevices': At least one of audio and video must be requested"
      ));
    }
    const id = nextId++;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      send({
        kind: 'perm.request',
        id,
        origin: self.origin,
        resources,
      });
    });
  };
  const mediaDevices = navigator.mediaDevices;
  if (mediaDevices) {
    try {
      Object.defineProperty(mediaDevices, 'getUserMedia', {
        configurable: true,
        value: getUserMedia,
      });
    } catch (_) {
      mediaDevices.getUserMedia = getUserMedia;
    }
  } else if (window.isSecureContext) {
    const shim = {
      getUserMedia,
      enumerateDevices: () => Promise.resolve([]),
    };
    try {
      Object.defineProperty(Navigator.prototype, 'mediaDevices', {
        configurable: true,
        get() { return shim; },
      });
    } catch (_) {
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        get() { return shim; },
      });
    }
  }
})();
"#;

const FULLSCREEN_SHIM_SOURCE: &str = r#"
(() => {
  if (window.__acosWebApiFullscreen) return;
  const send = (msg) => {
    if (typeof window.__acos_webapi === 'function') {
      window.__acos_webapi(JSON.stringify(msg));
    }
  };
  const isSupported = () => window.__acosFullscreenSupported !== false;
  let active = false;
  const sync = () => {
    const now = Boolean(document.fullscreenElement);
    if (now && !active) {
      active = true;
      send({ kind: 'fullscreen.enter' });
    } else if (!now && active) {
      active = false;
      send({ kind: 'fullscreen.exit' });
    }
  };
  document.addEventListener('fullscreenchange', sync, true);
  const origRequest = Element.prototype.requestFullscreen;
  if (typeof origRequest === 'function') {
    Element.prototype.requestFullscreen = function(...args) {
      if (!isSupported()) {
        return Promise.reject(new TypeError('Fullscreen is not supported'));
      }
      const p = origRequest.apply(this, args);
      if (p && typeof p.then === 'function') {
        p.then(() => sync(), () => {});
      }
      return p;
    };
  }
  const origExit = Document.prototype.exitFullscreen;
  if (typeof origExit === 'function') {
    Document.prototype.exitFullscreen = function(...args) {
      const p = origExit.apply(this, args);
      if (p && typeof p.then === 'function') {
        p.then(() => sync(), () => {});
      }
      return p;
    };
  }
  const origEnabled = Object.getOwnPropertyDescriptor(Document.prototype, 'fullscreenEnabled');
  if (origEnabled && typeof origEnabled.get === 'function') {
    Object.defineProperty(Document.prototype, 'fullscreenEnabled', {
      configurable: true,
      get() {
        return isSupported() ? Boolean(origEnabled.get.call(this)) : false;
      },
    });
  }
  Object.defineProperty(window, '__acosWebApiFullscreen', {
    value: {
      exit() {
        if (document.fullscreenElement && typeof document.exitFullscreen === 'function') {
          return document.exitFullscreen().then(() => true, () => false);
        }
        return Promise.resolve(false);
      },
    },
  });
})();
"#;

/// How to answer a paused main document request.
#[derive(Debug)]
pub enum MainAnswer {
    Continue(MainRequest),
    Document { mime: String, body: Vec<u8> },
}

/// The bookkeeping of one network request, until it ends.
#[derive(Debug, Clone)]
pub(super) struct Resource {
    url: String,
    method: String,
    main: bool,
}

const MAX_RESOURCES: usize = 4096;

fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{scheme}://{host}").to_ascii_lowercase()
}

fn ssl_host_key(url: &str) -> String {
    let (_, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(rest) = hostport.strip_prefix('[') {
        return rest
            .split(']')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
    }
    hostport
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(hostport)
        .to_ascii_lowercase()
}

fn host_from_origin(origin: &str) -> String {
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((v6, _)) = rest.split_once(']') {
            return format!("[{v6}]");
        }
    }
    authority
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(authority)
        .to_string()
}

/// Whether a base URL can be the real URL of a document that the app supplies.
fn hosts_documents(url: &str) -> bool {
    ["http://", "https://", "file://"]
        .iter()
        .any(|scheme| url.to_ascii_lowercase().starts_with(scheme))
}

fn escape_pattern(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if matches!(c, '*' | '?' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Chromium's name for a console call type, as `ConsoleMessage.MessageLevel`.
fn console_level(kind: &str) -> &'static str {
    match kind {
        "error" | "assert" => "error",
        "warning" => "warning",
        "debug" | "verbose" => "debug",
        _ => "log",
    }
}

fn console_text(args: &Value) -> String {
    let texts: Vec<String> = args
        .as_array()
        .into_iter()
        .flatten()
        .map(|arg| match &arg["value"] {
            Value::String(text) => text.clone(),
            Value::Null => arg["description"]
                .as_str()
                .or_else(|| arg["unserializableValue"].as_str())
                .or_else(|| arg["subtype"].as_str())
                .unwrap_or_else(|| arg["type"].as_str().unwrap_or("undefined"))
                .to_string(),
            other => other.to_string(),
        })
        .collect();
    truncate(&texts.join(" "), 4000)
}

/// `http` resources of an `https` document that may show them. The engine blocks
/// scripts, frames and style sheets, and images of a host without a name, before
/// a request exists. It has no switch for that, so the document names them with
/// `https` and the paused request goes to the original address.
#[derive(Default)]
pub(super) struct MixedHttp {
    /// `https` address in the document -> original address.
    addresses: HashMap<String, String>,
    /// Paused request -> original address.
    requests: HashMap<String, String>,
}

/// The document with `https` in place of `http` for each resource that the engine
/// would block, and the original addresses. `active` includes scripts, frames,
/// objects and style sheets.
fn upgrade_http_resources(document: &[u8], active: bool) -> Option<(Vec<u8>, Vec<String>)> {
    const ACTIVE: [&[u8]; 6] = [b"script", b"iframe", b"frame", b"embed", b"object", b"link"];
    const PASSIVE: [&[u8]; 4] = [b"img", b"video", b"audio", b"source"];
    const ATTRIBUTES: [&[u8]; 3] = [b"src", b"data", b"href"];
    let lower = document.to_ascii_lowercase();
    let mut out = Vec::with_capacity(document.len() + 16);
    let mut addresses = Vec::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(open) = lower[at..].iter().position(|byte| *byte == b'<') {
        let start = at + open + 1;
        let end = lower[start..]
            .iter()
            .position(|byte| *byte == b'>')
            .map_or(lower.len(), |close| start + close);
        at = start;
        let tag = &lower[start..end];
        let name_len = tag.iter().take_while(|byte| byte.is_ascii_alphanumeric()).count();
        let name = &tag[..name_len];
        let passive = PASSIVE.contains(&name);
        if !(passive || active && ACTIVE.contains(&name))
            || (name == b"link" && !tag.windows(10).any(|part| part == b"stylesheet"))
        {
            continue;
        }
        at = end;
        for (offset, _) in tag.windows(7).enumerate().filter(|(_, part)| *part == b"http://") {
            let mut before = tag[..offset].trim_ascii_end();
            let quote = before.last().copied().filter(|byte| matches!(byte, b'"' | b'\''));
            if quote.is_some() {
                before = before[..before.len() - 1].trim_ascii_end();
            }
            let Some(before) = before.strip_suffix(b"=") else { continue };
            let before = before.trim_ascii_end();
            if !ATTRIBUTES.iter().any(|name| {
                before
                    .strip_suffix(*name)
                    .is_some_and(|rest| rest.last().is_some_and(u8::is_ascii_whitespace))
            }) {
                continue;
            }
            let value = &document[start + offset..end];
            let len = value
                .iter()
                .position(|byte| match quote {
                    Some(quote) => *byte == quote,
                    None => byte.is_ascii_whitespace(),
                })
                .unwrap_or(value.len());
            let address = String::from_utf8_lossy(&value[..len]).replace("&amp;", "&");
            if super::is_trustworthy_url(&address) || (passive && !has_ip_host(&address)) {
                continue;
            }
            out.extend_from_slice(&document[copied..start + offset + 4]);
            out.push(b's');
            copied = start + offset + 4;
            addresses.push(address);
        }
    }
    if addresses.is_empty() {
        return None;
    }
    out.extend_from_slice(&document[copied..]);
    Some((out, addresses))
}

fn has_ip_host(address: &str) -> bool {
    let host = address["http://".len()..].split(['/', '?', '#', ':']).next();
    host.is_some_and(|host| host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok())
}

/// `address` as the engine reports it once it has the `https` scheme.
fn upgraded_address(address: &str) -> String {
    let rest = &without_fragment(address)["http://".len()..];
    let host_len = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(host_len);
    let slash = if path.starts_with('/') { "" } else { "/" };
    format!("https://{}{slash}{path}", host.to_ascii_lowercase())
}

impl View {
    /// `WebView.loadUrl(url, headers)` and `WebView.postUrl`: the extra headers
    /// and the body apply to the main document request only.
    pub fn load_request(&self, url: &str, request: MainRequest) -> Result<Value> {
        self.replace_history
            .store(request.replace_history, Ordering::SeqCst);
        if request.headers.is_empty() && request.post.is_none() {
            self.forget_document(url);
            return self.load_url(url);
        }
        self.wait_prior_renders();
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || {
            self.forget_document(url);
            self.arm_main_request(url, request)?;
            self.begin_navigation(url, None)
        })?;
        let outcome = self.finish_navigation(wait);
        self.disarm_main_request();
        map_load_outcome(outcome)
    }

    /// `WebView.loadDataWithBaseURL`: the document gets the base URL as its own
    /// URL, so relative links, the origin and page storage work as on Android.
    /// Without a usable base URL it is a `data:` document.
    pub fn load_document(
        &self,
        data: &str,
        mime: &str,
        encoding: &str,
        base_url: Option<&str>,
    ) -> Result<Value> {
        let base = base_url.map(without_fragment).filter(|base| hosts_documents(base));
        let Some(base) = base else {
            return self.load_data(data, mime, encoding, base_url);
        };
        let body = if encoding == "base64" {
            base64_decode(data)
                .ok_or_else(|| Error::proto(code::BAD_REQUEST, "loadData: invalid base64 data"))?
        } else {
            data.as_bytes().to_vec()
        };
        let mime = if mime.to_ascii_lowercase().contains("charset=") {
            mime.to_string()
        } else {
            format!("{mime}; charset=utf-8")
        };
        let request = MainRequest {
            document: Some(Document { mime, body }),
            ..MainRequest::default()
        };
        self.wait_prior_renders();
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || {
            self.arm_main_request(base, request)?;
            self.begin_navigation(base, None)
        })?;
        let outcome = self.finish_navigation(wait);
        self.disarm_main_request();
        let mut loaded = map_load_outcome(outcome)?;
        if let Some(base) = base_url {
            loaded["url"] = json!(base);
        }
        Ok(loaded)
    }

    /// Prepare a main document for `setMixedContentMode` (see [`MixedHttp`]).
    pub(crate) fn allow_mixed_http(&self, url: &str, mime: Option<&str>, body: Vec<u8>) -> Vec<u8> {
        let html = mime.is_some_and(|mime| mime.to_ascii_lowercase().starts_with("text/html"));
        let mode = self.engine_settings.lock().expect("engine settings").mixed_content_mode;
        if !html || !url.starts_with("https://") || mode == 1 {
            return body;
        }
        let Some((body, addresses)) = upgrade_http_resources(&body, mode == 0) else {
            return body;
        };
        self.mixed_http.lock().expect("mixed http").addresses = addresses
            .into_iter()
            .map(|address| (upgraded_address(&address), address))
            .collect();
        let _ = self.apply_fetch_patterns();
        body
    }

    /// The address a paused request must go to.
    pub(crate) fn original_address(&self, request_id: &str, url: String) -> String {
        let mut active = self.mixed_http.lock().expect("mixed http");
        let Some(address) = active.addresses.get(without_fragment(&url)).cloned() else {
            return url;
        };
        active.requests.insert(request_id.to_string(), address.clone());
        address
    }

    pub(super) fn take_original_address(&self, request_id: &str) -> Option<String> {
        self.mixed_http.lock().expect("mixed http").requests.remove(request_id)
    }

    pub(crate) fn forget_mixed_http(&self) {
        let known = std::mem::take(&mut *self.mixed_http.lock().expect("mixed http"));
        if !known.addresses.is_empty() {
            let _ = self.apply_fetch_patterns();
        }
    }

    pub(super) fn mixed_http_patterns(&self) -> Vec<Value> {
        self.mixed_http
            .lock()
            .expect("mixed http")
            .addresses
            .keys()
            .map(|url| json!({"urlPattern": escape_pattern(url), "requestStage": "Request"}))
            .collect()
    }

    fn arm_main_request(&self, url: &str, request: MainRequest) -> Result<()> {
        self.main_requests.lock().expect("main requests").next =
            Some((origin_of(url), request));
        self.apply_fetch_patterns()
    }

    fn disarm_main_request(&self) {
        let armed = self
            .main_requests
            .lock()
            .expect("main requests")
            .next
            .take()
            .is_some();
        if armed {
            let _ = self.apply_fetch_patterns();
        }
    }

    fn forget_document(&self, url: &str) {
        self.main_requests
            .lock()
            .expect("main requests")
            .documents
            .remove(without_fragment(url));
    }

    pub(super) fn main_request_armed(&self) -> bool {
        self.main_requests
            .lock()
            .expect("main requests")
            .next
            .is_some()
    }

    /// The patterns that pause the main document requests this module answers.
    pub(super) fn main_request_patterns(&self) -> Vec<Value> {
        let requests = self.main_requests.lock().expect("main requests");
        let pattern = |url: &str| {
            json!({"urlPattern": url, "resourceType": "Document", "requestStage": "Request"})
        };
        if requests.next.is_some() {
            return vec![pattern("*")];
        }
        requests
            .documents
            .keys()
            .map(|url| pattern(&escape_pattern(url)))
            .collect()
    }

    /// The app's answer to a paused main document request, if it has one.
    pub fn answer_main_request(
        &self,
        url: &str,
        method: &str,
        resource_type: &str,
        frame_id: &str,
    ) -> Option<MainAnswer> {
        if !self.is_main_frame_request(resource_type, frame_id) {
            return None;
        }
        let url = without_fragment(url);
        let mut requests = self.main_requests.lock().expect("main requests");
        if requests
            .next
            .as_ref()
            .is_some_and(|(origin, _)| *origin == origin_of(url))
        {
            let (_, request) = requests.next.take()?;
            let Some(document) = request.document else {
                return Some(MainAnswer::Continue(request));
            };
            if requests.documents.len() >= MAX_DOCUMENTS {
                requests.documents.clear();
            }
            requests.documents.insert(url.to_string(), document);
        }
        if method != "GET" {
            return None;
        }
        requests
            .documents
            .get(url)
            .map(|document| MainAnswer::Document {
                mime: document.mime.clone(),
                body: document.body.clone(),
            })
    }

    pub fn continue_main_request(
        &self,
        request_id: &str,
        headers: &Value,
        request: &MainRequest,
    ) -> Result<()> {
        let mut merged: Vec<Value> = if self.cookies_blocked.load(Ordering::SeqCst) {
            headers_without_cookies(headers)
        } else {
            headers
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect()
        };
        let mut extra = request.headers.clone();
        if request.post.is_some()
            && !extra.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            extra.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
        }
        for (name, value) in extra {
            merged.retain(|header| {
                !header["name"]
                    .as_str()
                    .is_some_and(|known| known.eq_ignore_ascii_case(&name))
            });
            merged.push(json!({"name": name, "value": value}));
        }
        let mut params = json!({"requestId": request_id, "headers": merged});
        if let Some(body) = &request.post {
            params["method"] = json!("POST");
            params["postData"] = json!(base64_encode(body));
        }
        self.call("Fetch.continueRequest", params, self.browser.call_timeout)?;
        Ok(())
    }

    /// `WebView.goBackOrForward`.
    pub fn history_go(&self, delta: i64) -> Result<Value> {
        let (entries, current) = self.navigation_history()?;
        let target = current + delta;
        if target < 0 || target as usize >= entries.len() {
            return Err(Error::proto(
                code::NAVIGATION_FAILED,
                "no history entry in that direction",
            ));
        }
        let entry_id = entries[target as usize]["id"].as_i64().unwrap_or(target);
        self.history_navigation.store(true, Ordering::SeqCst);
        let _ = self.apply_fetch_patterns();
        let result = self.call(
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry_id}),
            self.browser.call_timeout,
        );
        if let Err(e) = result {
            self.finish_history_navigation();
            return Err(e.into());
        }
        Ok(self.nav.snapshot())
    }

    /// Finish a load that takes the place of the whole history: true when only its
    /// own entry is left. The engine refuses while the commit is still in progress,
    /// so the caller asks at the commit and again at the end of the load.
    pub fn settle_replaced_history(&self) -> bool {
        if !self.replace_history.load(Ordering::SeqCst) {
            return false;
        }
        let entries = self
            .clear_history()
            .ok()
            .and_then(|state| state["entries"].as_array().map(Vec::len));
        let replaced = entries == Some(1);
        if replaced {
            self.replace_history.store(false, Ordering::SeqCst);
        }
        replaced
    }

    /// `WebView.clearHistory`: only the current entry stays.
    pub fn clear_history(&self) -> Result<Value> {
        self.call(
            "Page.resetNavigationHistory",
            json!({}),
            self.browser.call_timeout,
        )?;
        self.history("state")
    }

    /// `WebView.zoomBy` (`factor`) and `WebView.setInitialScale` (`scale`).
    /// The page's own limits apply.
    pub fn zoom(&self, factor: Option<f64>, scale: Option<f64>) -> Result<Value> {
        let mut limits = self.read_page_scale_limits();
        let vp = self.viewport();
        let css_width = (vp.width as f64 / vp.density).round().max(1.0);
        let mobile = self.viewport_options().wide;
        limits.max = limits.max.min(if mobile { 5.0 } else { 4.0 });
        if mobile {
            let layout = self
                .call("Page.getLayoutMetrics", json!({}), self.browser.call_timeout)
                .ok()
                .and_then(|m| m["contentSize"]["width"].as_f64())
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(css_width);
            if layout > css_width {
                limits.min = limits.min.max(css_width / layout);
            } else {
                limits.min = limits.min.max(1.0);
            }
        } else {
            limits.min = limits.min.max(1.0);
        }
        let current = *self.page_scale.lock().expect("page scale");
        let wanted = scale.unwrap_or(current * factor.unwrap_or(1.0));
        if !wanted.is_finite() || wanted <= 0.0 {
            return Err(Error::proto(code::BAD_REQUEST, "zoom needs a positive scale"));
        }
        let next = if scale.is_some() {
            wanted.clamp(0.01, limits.max)
        } else if limits.scalable {
            wanted.clamp(limits.min, limits.max)
        } else {
            current
        };
        if (next - current).abs() > 0.0001 {
            self.call(
                "Emulation.setPageScaleFactor",
                json!({"pageScaleFactor": next}),
                self.browser.call_timeout,
            )?;
            *self.page_scale.lock().expect("page scale") = next;
        }
        Ok(json!({
            "previous": current, "scale": next,
            "min": limits.min, "max": limits.max, "scalable": limits.scalable,
        }))
    }

    /// `WebView.saveWebArchive`: the page as MHTML.
    pub fn archive(&self) -> Result<Value> {
        self.call(
            "Page.captureSnapshot",
            json!({"format": "mhtml"}),
            self.browser.call_timeout,
        )
    }

    /// `WebView.getCertificate`: the DER chain of the page's server, base64.
    pub fn certificate(&self, origin: &str) -> Result<Value> {
        let res = self.call(
            "Network.getCertificate",
            json!({"origin": origin}),
            self.browser.call_timeout,
        )?;
        Ok(json!({"chain": res["tableNames"]}))
    }

    /// `WebStorage.deleteAllData` (`*`) and `deleteOrigin`.
    pub fn clear_storage(&self, origin: &str) -> Result<()> {
        self.call(
            "Storage.clearDataForOrigin",
            json!({"origin": origin, "storageTypes": "local_storage,indexeddb,websql,cache_storage,service_workers"}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    /// `WebStorage.getUsageForOrigin` and `getQuotaForOrigin`.
    pub fn storage_usage(&self, origin: &str) -> Result<Value> {
        let res = self.call(
            "Storage.getUsageAndQuota",
            json!({"origin": origin}),
            self.browser.call_timeout,
        )?;
        Ok(json!({"usage": res["usage"], "quota": res["quota"]}))
    }

    /// Tell the app about the page's requests, for a client that overrides
    /// `onLoadResource`, `onReceivedHttpError` or `onReceivedError`.
    pub fn set_resource_events(&self, enabled: bool) -> Result<()> {
        if enabled {
            self.call("Network.enable", json!({}), self.browser.call_timeout)?;
            self.engine_settings
                .lock()
                .expect("engine settings")
                .network_enabled = true;
        }
        self.resource_events.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.resources.lock().expect("resources").clear();
        }
        Ok(())
    }

    /// Answer the page's open `alert`, `confirm`, `prompt` or `beforeunload`.
    pub fn answer_dialog(&self, accept: bool, text: &str) -> Result<()> {
        self.dialog_open.store(false, Ordering::SeqCst);
        self.close_dialog(accept, text)
    }

    pub(super) fn install_webapi_shims(&self) -> Result<()> {
        for source in [
            TIMERS_SHIM_SOURCE,
            DAMAGE_SHIM_SOURCE,
            TITLE_SHIM_SOURCE,
            GEOLOCATION_SHIM_SOURCE,
            PERMISSION_SHIM_SOURCE,
            FULLSCREEN_SHIM_SOURCE,
        ] {
            self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": true, "source": source}),
                self.browser.call_timeout,
            )?;
        }
        Ok(())
    }

    pub(crate) fn remember_webapi_context(&self, key: String, context_id: i64) {
        let mut map = self.webapi_contexts.lock().expect("webapi contexts");
        if map.len() >= 256 {
            map.clear();
        }
        map.insert(key, context_id);
    }

    pub(crate) fn forget_webapi_context(&self, key: &str) {
        self.webapi_contexts
            .lock()
            .expect("webapi contexts")
            .remove(key);
    }

    /// Deliver a geolocation fix or error back to the page's pending request or watch.
    pub fn answer_geolocation(&self, id: i64, payload: &Value, keep: bool) -> Result<Value> {
        let key = format!("geo:{id}");
        let context_id = {
            let mut map = self.webapi_contexts.lock().expect("webapi contexts");
            if keep && payload["ok"].as_bool() == Some(true) {
                map.get(&key).copied()
            } else {
                map.remove(&key)
            }
        };
        let Some(context_id) = context_id else {
            return Ok(json!({"view": self.id, "id": id, "delivered": false}));
        };
        let encoded = serde_json::to_string(payload)
            .map_err(|e| Error::proto(code::BAD_REQUEST, format!("bad geolocation payload: {e}")))?;
        let expression = format!(
            "Boolean(window.__acosWebApiGeo && window.__acosWebApiGeo({id}, {encoded}))"
        );
        let res = self.call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "contextId": context_id,
                "returnByValue": true,
            }),
            self.browser.call_timeout,
        );
        let delivered = res
            .ok()
            .and_then(|val| val["result"]["value"].as_bool())
            .unwrap_or(false);
        Ok(json!({"view": self.id, "id": id, "delivered": delivered}))
    }

    /// Answer a pending `getUserMedia` permission request with deny or honest no-device error.
    pub fn answer_permission(
        &self,
        id: i64,
        granted: bool,
        error_name: Option<&str>,
        message: Option<&str>,
    ) -> Result<Value> {
        let key = format!("perm:{id}");
        let context_id = self
            .webapi_contexts
            .lock()
            .expect("webapi contexts")
            .remove(&key);
        let Some(context_id) = context_id else {
            return Ok(json!({"view": self.id, "requestId": id, "delivered": false}));
        };
        let payload = json!({
            "granted": granted,
            "errorName": error_name.unwrap_or(if granted { "NotFoundError" } else { "NotAllowedError" }),
            "message": message.unwrap_or(if granted {
                "Requested device not found"
            } else {
                "Permission denied"
            }),
        });
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| Error::proto(code::BAD_REQUEST, format!("bad permission payload: {e}")))?;
        let expression = format!(
            "Boolean(window.__acosWebApiPerm && window.__acosWebApiPerm({id}, {encoded}))"
        );
        let res = self.call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "contextId": context_id,
                "returnByValue": true,
            }),
            self.browser.call_timeout,
        );
        let delivered = res
            .ok()
            .and_then(|val| val["result"]["value"].as_bool())
            .unwrap_or(false);
        Ok(json!({"view": self.id, "requestId": id, "delivered": delivered}))
    }

    /// Pause or resume page JavaScript timers (`setTimeout`, `setInterval`, `requestAnimationFrame`) for this view.
    pub fn set_timers_paused(&self, paused: bool) -> Result<()> {
        let mut script_slot = self.timers_script.lock().expect("timers script");
        if self.timers_paused.load(Ordering::SeqCst) == paused {
            return Ok(());
        }
        if self.dialog_open.load(Ordering::SeqCst)
            || !self.pending_auth.lock().expect("pending auth").is_empty()
            || !self.pending_ssl.lock().expect("pending ssl").is_empty()
        {
            return Err(Error::proto(code::TIMEOUT, "the page cannot answer now"));
        }
        let source = if paused {
            TIMERS_PAUSED_SOURCE
        } else {
            TIMERS_RESUMED_SOURCE
        };
        let res = self.pumped_call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"runImmediately": true, "source": source}),
            TIMERS_CALL_TIMEOUT,
        )?;
        let identifier = res["identifier"]
            .as_str()
            .ok_or_else(|| {
                Error::proto(
                    code::INTERNAL,
                    "addScriptToEvaluateOnNewDocument: no identifier",
                )
            })?
            .to_string();
        let previous = script_slot.replace(identifier);
        let mut cleanup = None;
        if let Some(old_id) = previous {
            if let Err(e) = self.pumped_call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": old_id}),
                TIMERS_CALL_TIMEOUT,
            ) {
                cleanup = Some(e);
            }
        }
        self.timers_paused.store(paused, Ordering::SeqCst);
        if let Some(e) = cleanup {
            return Err(e);
        }
        Ok(())
    }

    /// Control whether `element.requestFullscreen` is allowed (true only when the app overrides `onShowCustomView`).
    pub fn set_fullscreen_supported(&self, supported: bool) -> Result<()> {
        self.fullscreen_supported.store(supported, Ordering::SeqCst);
        let mut script_slot = self.fullscreen_script.lock().expect("fullscreen script");
        if let Some(old_id) = script_slot.take() {
            let _ = self.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": old_id}),
                self.browser.call_timeout,
            );
        }
        if !supported {
            let res = self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": true, "source": "window.__acosFullscreenSupported = false;"}),
                self.browser.call_timeout,
            )?;
            *script_slot = res["identifier"].as_str().map(str::to_string);
        }
        drop(script_slot);
        let expr = if supported {
            "window.__acosFullscreenSupported = true;"
        } else {
            "window.__acosFullscreenSupported = false;"
        };
        let _ = self.call(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true}),
            self.browser.call_timeout,
        );
        Ok(())
    }

    /// Ask the page to leave fullscreen (`CustomViewCallback.onCustomViewHidden`).
    pub fn exit_fullscreen(&self) -> Result<Value> {
        let res = self.call(
            "Runtime.evaluate",
            json!({
                "expression": "window.__acosWebApiFullscreen ? window.__acosWebApiFullscreen.exit() : false",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            self.browser.call_timeout,
        )?;
        let exited = res["result"]["value"].as_bool().unwrap_or(false);
        Ok(json!({"view": self.id, "exited": exited}))
    }

    /// Enable or disable `Fetch.authRequired` interception for `onReceivedHttpAuthRequest`.
    pub fn set_http_auth_enabled(&self, enabled: bool) -> Result<()> {
        let prev = self.http_auth_enabled.swap(enabled, Ordering::SeqCst);
        if prev != enabled {
            if !enabled {
                self.auth_attempts.lock().expect("auth attempts").clear();
                self.pending_auth.lock().expect("pending auth").clear();
            }
            self.apply_fetch_patterns()?;
        }
        Ok(())
    }

    pub(super) fn auth_required_event(&self, p: &Value) -> Vec<ViewEvent> {
        let request_id = p["requestId"].as_str().unwrap_or("").to_string();
        if request_id.is_empty() {
            return Vec::new();
        }
        let challenge = &p["authChallenge"];
        let origin = challenge["origin"].as_str().unwrap_or("");
        let host = host_from_origin(origin);
        let realm = challenge["realm"].as_str().unwrap_or("").to_string();
        let scheme = challenge["scheme"].as_str().unwrap_or("").to_string();
        let is_proxy = challenge["source"].as_str() == Some("Proxy");
        let first_attempt = {
            let mut attempts = self.auth_attempts.lock().expect("auth attempts");
            if attempts.len() >= 256 {
                attempts.clear();
            }
            attempts.insert(request_id.clone())
        };
        {
            let mut pending = self.pending_auth.lock().expect("pending auth");
            if pending.len() >= 256 {
                pending.clear();
            }
            pending.insert(request_id.clone());
        }
        vec![ViewEvent::AuthRequired {
            request_id,
            host,
            realm,
            scheme,
            is_proxy,
            first_attempt,
        }]
    }

    /// Answer a paused HTTP authentication challenge (`proceed` or `cancel`).
    pub fn answer_http_auth(
        &self,
        request_id: &str,
        action: &str,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Value> {
        self.pending_auth
            .lock()
            .expect("pending auth")
            .remove(request_id);
        let response = match action {
            "proceed" => json!({
                "response": "ProvideCredentials",
                "username": username.unwrap_or(""),
                "password": password.unwrap_or(""),
            }),
            "cancel" => json!({"response": "CancelAuth"}),
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("unknown http auth action {other:?}"),
                ));
            }
        };
        self.call(
            "Fetch.continueWithAuth",
            json!({
                "requestId": request_id,
                "authChallengeResponse": response,
            }),
            self.browser.call_timeout,
        )?;
        Ok(json!({
            "view": self.id,
            "requestId": request_id,
            "action": action,
        }))
    }

    /// Enable or disable `Security.certificateError` interception for `onReceivedSslError`.
    pub fn set_ssl_error_enabled(&self, enabled: bool) -> Result<()> {
        let prev = self.ssl_error_enabled.swap(enabled, Ordering::SeqCst);
        if prev != enabled {
            if enabled {
                self.call("Security.enable", json!({}), self.browser.call_timeout)?;
            } else {
                self.pending_ssl.lock().expect("pending ssl").clear();
            }
            self.call(
                "Security.setOverrideCertificateErrors",
                json!({"override": enabled}),
                self.browser.call_timeout,
            )?;
        }
        Ok(())
    }

    pub(super) fn ssl_error_event(&self, p: &Value) -> Vec<ViewEvent> {
        let Some(event_id) = p["eventId"].as_i64() else {
            return Vec::new();
        };
        let error_type = p["errorType"].as_str().unwrap_or("ERR_CERT_INVALID").to_string();
        let url = p["requestURL"].as_str().unwrap_or("").to_string();
        if self
            .allowed_ssl_hosts
            .lock()
            .expect("allowed ssl")
            .contains(&ssl_host_key(&url))
        {
            let _ = self.call(
                "Security.handleCertificateError",
                json!({"eventId": event_id, "action": "continue"}),
                self.browser.call_timeout,
            );
            return Vec::new();
        }
        {
            let mut pending = self.pending_ssl.lock().expect("pending ssl");
            if pending.len() >= 256 {
                pending.clear();
            }
            pending.insert(event_id);
        }
        self.pending_ssl_urls
            .lock()
            .expect("pending ssl urls")
            .insert(event_id, url.clone());
        vec![ViewEvent::SslError {
            event_id,
            error_type,
            url,
        }]
    }

    pub fn clear_ssl_preferences(&self) {
        self.allowed_ssl_hosts
            .lock()
            .expect("allowed ssl")
            .clear();
    }

    /// Answer a paused TLS certificate error (`continue` or `cancel`).
    pub fn answer_ssl_error(&self, event_id: i64, action: &str) -> Result<Value> {
        self.pending_ssl
            .lock()
            .expect("pending ssl")
            .remove(&event_id);
        let cdp_action = match action {
            "proceed" | "continue" => "continue",
            "cancel" => "cancel",
            other => {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("unknown ssl error action {other:?}"),
                ));
            }
        };
        if cdp_action == "continue" {
            if let Some(url) = self
                .pending_ssl_urls
                .lock()
                .expect("pending ssl urls")
                .remove(&event_id)
            {
                let key = ssl_host_key(&url);
                if !key.is_empty() {
                    self.allowed_ssl_hosts
                        .lock()
                        .expect("allowed ssl")
                        .insert(key);
                }
            }
        } else {
            self.pending_ssl_urls
                .lock()
                .expect("pending ssl urls")
                .remove(&event_id);
        }
        self.call(
            "Security.handleCertificateError",
            json!({"eventId": event_id, "action": cdp_action}),
            self.browser.call_timeout,
        )?;
        Ok(json!({
            "view": self.id,
            "eventId": event_id,
            "action": cdp_action,
        }))
    }
}

/// Probe a TLS server with a minimal TLS 1.2 ClientHello to extract its leaf DER X.509 certificate.
pub(crate) fn fetch_peer_certificate_der(url: &str) -> Option<Vec<u8>> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("HTTPS://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (v6, tail) = after_bracket.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(443);
        (v6.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h.to_string(), p.parse::<u16>().ok().unwrap_or(443))
    } else {
        (authority.to_string(), 443)
    };
    if host.is_empty() {
        return None;
    }
    let addr = (host.as_str(), port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let hello = build_tls12_client_hello(&host);
    stream.write_all(&hello).ok()?;

    let mut hs_buf = Vec::new();
    let mut total_read = 0usize;
    let mut header = [0u8; 5];
    while total_read < 65536 {
        if stream.read_exact(&mut header).is_err() {
            break;
        }
        let content_type = header[0];
        let rec_len = u16::from_be_bytes([header[3], header[4]]) as usize;
        if rec_len == 0 || rec_len > 18432 {
            break;
        }
        let mut body = vec![0u8; rec_len];
        if stream.read_exact(&mut body).is_err() {
            break;
        }
        total_read += rec_len;
        if content_type == 21 {
            break;
        }
        if content_type != 22 {
            continue;
        }
        hs_buf.extend_from_slice(&body);
        if let Some(cert) = parse_tls_certificate_from_handshake(&hs_buf) {
            return Some(cert);
        }
    }
    None
}

fn build_tls12_client_hello(host: &str) -> Vec<u8> {
    let mut exts = Vec::new();
    if host.parse::<std::net::IpAddr>().is_err() && !host.is_empty() {
        let name = host.as_bytes();
        let entry_len = 1 + 2 + name.len();
        let list_len = entry_len;
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&((2 + list_len) as u16).to_be_bytes());
        exts.extend_from_slice(&(list_len as u16).to_be_bytes());
        exts.push(0x00);
        exts.extend_from_slice(&(name.len() as u16).to_be_bytes());
        exts.extend_from_slice(name);
    }
    exts.extend_from_slice(&[0x00, 0x0a, 0x00, 0x08, 0x00, 0x06, 0x00, 0x1d, 0x00, 0x17, 0x00, 0x18]);
    exts.extend_from_slice(&[0x00, 0x0b, 0x00, 0x02, 0x01, 0x00]);
    exts.extend_from_slice(&[
        0x00, 0x0d, 0x00, 0x0e, 0x00, 0x0c,
        0x08, 0x04, 0x04, 0x01, 0x04, 0x03, 0x05, 0x01, 0x06, 0x01, 0x02, 0x01,
    ]);

    let suites: &[u8] = &[
        0xc0, 0x2f, 0xc0, 0x30, 0xc0, 0x2b, 0xc0, 0x2c,
        0x00, 0x9c, 0x00, 0x9d, 0x00, 0x2f, 0x00, 0x35,
    ];
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x42u8; 32]);
    body.push(0x00);
    body.extend_from_slice(&(suites.len() as u16).to_be_bytes());
    body.extend_from_slice(suites);
    body.extend_from_slice(&[0x01, 0x00]);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    let hs_len = body.len();
    let mut hs = Vec::with_capacity(4 + hs_len);
    hs.push(0x01);
    hs.push(((hs_len >> 16) & 0xff) as u8);
    hs.push(((hs_len >> 8) & 0xff) as u8);
    hs.push((hs_len & 0xff) as u8);
    hs.extend_from_slice(&body);

    let mut rec = Vec::with_capacity(5 + hs.len());
    rec.push(0x16);
    rec.extend_from_slice(&[0x03, 0x01]);
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

fn parse_tls_certificate_from_handshake(buf: &[u8]) -> Option<Vec<u8>> {
    let mut off = 0usize;
    while off + 4 <= buf.len() {
        let hs_type = buf[off];
        let hs_len = ((buf[off + 1] as usize) << 16)
            | ((buf[off + 2] as usize) << 8)
            | (buf[off + 3] as usize);
        off += 4;
        if off + hs_len > buf.len() {
            return None;
        }
        let msg = &buf[off..off + hs_len];
        off += hs_len;
        if hs_type == 11 {
            if msg.len() < 6 {
                return None;
            }
            let total_len =
                ((msg[0] as usize) << 16) | ((msg[1] as usize) << 8) | (msg[2] as usize);
            if total_len < 3 || 3 + total_len > msg.len() {
                return None;
            }
            let cert_len =
                ((msg[3] as usize) << 16) | ((msg[4] as usize) << 8) | (msg[5] as usize);
            if cert_len == 0 || 6 + cert_len > msg.len() {
                return None;
            }
            return Some(msg[6..6 + cert_len].to_vec());
        }
    }
    None
}

impl View {

    pub(super) fn file_chooser_event(&self, p: &Value) -> Vec<ViewEvent> {
        let Some(backend_node_id) = p["backendNodeId"].as_i64() else {
            return Vec::new();
        };
        let mode = match p["mode"].as_str().unwrap_or("selectSingle") {
            "selectMultiple" => "multiple".to_string(),
            _ => "single".to_string(),
        };
        let seq = self.file_chooser_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let request_id = format!("fc-{seq}");
        {
            let mut map = self.file_choosers.lock().expect("file choosers");
            if map.len() >= 64 {
                map.clear();
            }
            map.insert(request_id.clone(), backend_node_id);
        }
        let mut accept = Vec::new();
        let mut capture = false;
        let mut title = None;
        if let Ok(described) = self.pumped_call(
            "DOM.describeNode",
            json!({"backendNodeId": backend_node_id}),
            self.browser.call_timeout,
        ) {
            if let Some(attrs) = described["node"]["attributes"].as_array() {
                for pair in attrs.chunks_exact(2) {
                    let Some(name) = pair[0].as_str() else {
                        continue;
                    };
                    let val = pair[1].as_str().unwrap_or("");
                    if name.eq_ignore_ascii_case("accept") {
                        accept = val
                            .split(',')
                            .map(str::trim)
                            .filter(|entry| !entry.is_empty())
                            .map(str::to_string)
                            .collect();
                    } else if name.eq_ignore_ascii_case("capture") {
                        capture = true;
                    } else if name.eq_ignore_ascii_case("title") && !val.is_empty() {
                        title = Some(val.to_string());
                    }
                }
            }
        }
        vec![ViewEvent::FileChooser {
            request_id,
            mode,
            accept,
            capture,
            title,
            filename_hint: None,
        }]
    }

    /// Supply the selected files (or cancel when empty) for an intercepted `<input type=file>`.
    pub fn answer_file_chooser(&self, request_id: &str, files: &[Value]) -> Result<Value> {
        let backend_node_id = self
            .file_choosers
            .lock()
            .expect("file choosers")
            .remove(request_id)
            .ok_or_else(|| Error::proto(code::BAD_REQUEST, "unknown file chooser request"))?;
        let mut validated = Vec::with_capacity(files.len());
        for entry in files {
            let name = entry["name"]
                .as_str()
                .ok_or_else(|| Error::proto(code::BAD_REQUEST, "file entry needs name"))?;
            let mime = entry["mime"].as_str().unwrap_or("");
            let data_b64 = entry["dataB64"]
                .as_str()
                .ok_or_else(|| Error::proto(code::BAD_REQUEST, "file entry needs dataB64"))?;
            if base64_decode(data_b64).is_none() {
                return Err(Error::proto(code::BAD_REQUEST, "file entry has invalid dataB64"));
            }
            validated.push(json!({
                "name": name,
                "mime": mime,
                "dataB64": data_b64,
            }));
        }
        let resolved = match self.call(
            "DOM.resolveNode",
            json!({"backendNodeId": backend_node_id}),
            self.browser.call_timeout,
        ) {
            Ok(val) => val,
            Err(_) if validated.is_empty() => {
                return Ok(json!({
                    "view": self.id,
                    "applied": false,
                    "cancelled": true,
                    "count": 0,
                }));
            }
            Err(e) => return Err(e),
        };
        let Some(object_id) = resolved["object"]["objectId"].as_str() else {
            return Ok(json!({
                "view": self.id,
                "applied": false,
                "cancelled": validated.is_empty(),
                "count": 0,
            }));
        };
        if validated.is_empty() {
            let _ = self.call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": "function() { this.dispatchEvent(new Event('cancel', {bubbles: true})); }",
                    "returnByValue": true,
                }),
                self.browser.call_timeout,
            );
            return Ok(json!({
                "view": self.id,
                "applied": false,
                "cancelled": true,
                "count": 0,
            }));
        }
        let apply_fn = r#"function(items) {
            const list = (!this.multiple && items.length > 1) ? [items[0]] : items;
            const dt = new DataTransfer();
            for (const f of list) {
                const bin = atob(f.dataB64);
                const bytes = new Uint8Array(bin.length);
                for (let i = 0; i < bin.length; i++) {
                    bytes[i] = bin.charCodeAt(i);
                }
                dt.items.add(new File([bytes], f.name, {type: f.mime || ''}));
            }
            this.files = dt.files;
            this.dispatchEvent(new Event('input', {bubbles: true, composed: true}));
            this.dispatchEvent(new Event('change', {bubbles: true}));
            return this.files.length;
        }"#;
        let res = self.call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": apply_fn,
                "arguments": [{"value": validated}],
                "returnByValue": true,
            }),
            self.browser.call_timeout,
        )?;
        let count = res["result"]["value"].as_u64().unwrap_or(0);
        Ok(json!({
            "view": self.id,
            "applied": count > 0,
            "cancelled": false,
            "count": count,
        }))
    }

    /// Let the page download favicons (`WebIconDatabase.open`) or keep them off.
    pub fn set_icon_downloads(&self, enabled: bool) -> Result<()> {
        self.icon_downloads.store(enabled, Ordering::SeqCst);
        Ok(())
    }

    /// Collect the page's declared `<link rel="icon">` and `apple-touch-icon` links.
    /// Touch icon links are always reported without a network request; a favicon
    /// is downloaded only after the app opened the icon database.
    pub fn collect_icons(&self, page_url: &str) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst)
            || self.dialog_open.load(Ordering::SeqCst)
            || !self.pending_auth.lock().expect("pending auth").is_empty()
            || !self.pending_ssl.lock().expect("pending ssl").is_empty()
        {
            return Ok(json!({}));
        }
        let links_script = r#"(() => {
  const links = Array.from(document.querySelectorAll('link[rel][href]'));
  const touchIcons = [];
  let iconUrl = null;
  for (const link of links) {
    const rels = (link.getAttribute('rel') || '').toLowerCase().trim().split(/\s+/);
    const href = link.href || '';
    if (!href) continue;
    if (rels.includes('apple-touch-icon-precomposed')) {
      touchIcons.push({ url: href, precomposed: true });
    } else if (rels.includes('apple-touch-icon')) {
      touchIcons.push({ url: href, precomposed: false });
    }
    if (!iconUrl && rels.includes('icon')) {
      iconUrl = href;
    }
  }
  return { pageUrl: location.href, iconUrl, touchIcons };
})()"#;
        let res = self.call(
            "Runtime.evaluate",
            json!({
                "expression": links_script,
                "returnByValue": true,
            }),
            Duration::from_secs(4),
        )?;
        let mut info = res["result"]["value"].clone();
        if !info.is_object() {
            info = json!({"pageUrl": page_url, "iconUrl": null, "touchIcons": []});
        }
        if !self.icon_downloads.load(Ordering::SeqCst) {
            return Ok(info);
        }
        let has_icon = info["iconUrl"].as_str().is_some_and(|url| !url.is_empty());
        if !has_icon {
            let page = info["pageUrl"]
                .as_str()
                .filter(|url| !url.is_empty())
                .unwrap_or(page_url);
            if let Some((scheme, rest)) = page.split_once("://") {
                let scheme = scheme.to_ascii_lowercase();
                let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                if (scheme == "http" || scheme == "https") && !authority.is_empty() {
                    info["iconUrl"] = json!(format!("{scheme}://{authority}/favicon.ico"));
                }
            }
        }
        let Some(icon_url) = info["iconUrl"]
            .as_str()
            .filter(|url| !url.is_empty())
            .map(str::to_string)
        else {
            return Ok(info);
        };
        let url_literal = serde_json::to_string(&icon_url)
            .map_err(|e| Error::proto(code::INTERNAL, format!("icon url encode: {e}")))?;
        let icon_script = format!(
            r#"(async (iconUrl) => {{
  const toBase64 = (buf) => {{
    const bytes = new Uint8Array(buf);
    if (bytes.length === 0 || bytes.length > 1048576) return null;
    let bin = '';
    for (let i = 0; i < bytes.length; i += 8192) {{
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
    }}
    return btoa(bin);
  }};
  try {{
    const resp = await Promise.race([
      fetch(iconUrl),
      new Promise((resolve) => setTimeout(() => resolve(null), 2500)),
    ]);
    if (!resp || !resp.ok || resp.status !== 200) return null;
    const ct = (resp.headers.get('content-type') || '').toLowerCase();
    if (!ct.includes('image/')) return null;
    return toBase64(await resp.arrayBuffer());
  }} catch (e) {{
    return null;
  }}
}})({url_literal})"#
        );
        let loaded = self.call(
            "Runtime.evaluate",
            json!({
                "expression": icon_script,
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Duration::from_secs(4),
        )?;
        if let Some(b64) = loaded["result"]["value"].as_str() {
            info["iconB64"] = json!(b64);
        }
        Ok(info)
    }

    pub(super) fn network_error_text(&self, url: &str, error: &str) -> String {
        if !error.contains("net::ERR_SOCKS_CONNECTION_FAILED") {
            return error.to_string();
        }
        let host = host_of_url(url);
        let replacement = if self
            .browser
            .proxy_failed_dns(&self.context_id, &host)
        {
            "net::ERR_NAME_NOT_RESOLVED"
        } else if self
            .browser
            .proxy_failed_refused(&self.context_id, &host)
        {
            "net::ERR_CONNECTION_REFUSED"
        } else {
            return error.to_string();
        };
        error.replace("net::ERR_SOCKS_CONNECTION_FAILED", replacement)
    }

    pub(super) fn translate_navigation_outcome(
        &self,
        cdp_id: u64,
        command: &str,
        outcome: std::result::Result<Value, CdpError>,
    ) -> std::result::Result<Value, CdpError> {
        if command != "Page.navigate" {
            return outcome;
        }
        match outcome {
            Ok(mut value) => {
                let raw = value
                    .get("errorText")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let (Some(raw), Some(url)) = (raw, self.nav.pending_display_url(cdp_id)) {
                    let translated = self.network_error_text(&url, &raw);
                    if translated != raw {
                        value["errorText"] = json!(translated);
                    }
                }
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn resource_event(&self, method: &str, p: &Value) -> Vec<ViewEvent> {
        if !self.resource_events.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let id = p["requestId"].as_str().unwrap_or("").to_string();
        let mut resources = self.resources.lock().expect("resources");
        match method {
            "Network.requestWillBeSent" => {
                let url = p["request"]["url"].as_str().unwrap_or("").to_string();
                let main = self.is_main_frame_request(
                    p["type"].as_str().unwrap_or(""),
                    p["frameId"].as_str().unwrap_or(""),
                );
                if resources.len() >= MAX_RESOURCES {
                    resources.clear();
                }
                resources.insert(
                    id,
                    Resource {
                        url: url.clone(),
                        method: p["request"]["method"].as_str().unwrap_or("GET").to_string(),
                        main,
                    },
                );
                vec![ViewEvent::Resource {
                    name: "resource.load",
                    fields: json!({"url": url}),
                }]
            }
            "Network.responseReceived" => {
                let status = p["response"]["status"].as_i64().unwrap_or(0);
                let Some(resource) = resources.get(&id).filter(|_| status >= 400) else {
                    return Vec::new();
                };
                vec![ViewEvent::Resource {
                    name: "resource.httpError",
                    fields: json!({
                        "url": resource.url, "method": resource.method,
                        "isForMainFrame": resource.main, "status": status,
                        "reason": p["response"]["statusText"],
                        "mime": p["response"]["mimeType"],
                        "headers": p["response"]["headers"],
                    }),
                }]
            }
            "Network.loadingFailed" => {
                let Some(resource) = resources.remove(&id) else {
                    return Vec::new();
                };
                if resource.main || p["canceled"].as_bool().unwrap_or(false) {
                    return Vec::new();
                }
                let message = self.network_error_text(
                    &resource.url,
                    p["errorText"].as_str().unwrap_or(""),
                );
                vec![ViewEvent::Resource {
                    name: "resource.error",
                    fields: json!({
                        "url": resource.url, "method": resource.method,
                        "message": message,
                    }),
                }]
            }
            "Network.loadingFinished" => {
                resources.remove(&id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A console call, an uncaught exception or an engine message, as
    /// `WebChromeClient.onConsoleMessage` gets it (lines count from 1).
    pub(super) fn console_event(&self, method: &str, p: &Value) -> Vec<ViewEvent> {
        let (level, text, url, line) = match method {
            "Runtime.consoleAPICalled" => {
                let frame = &p["stackTrace"]["callFrames"][0];
                (
                    console_level(p["type"].as_str().unwrap_or("log")),
                    console_text(&p["args"]),
                    frame["url"].as_str().unwrap_or("").to_string(),
                    frame["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
            "Runtime.exceptionThrown" => {
                let details = &p["exceptionDetails"];
                let thrown = details["exception"]["description"]
                    .as_str()
                    .and_then(|text| text.lines().next())
                    .map(str::to_string)
                    .unwrap_or_else(|| console_text(&json!([details["exception"]])));
                let text = details["text"].as_str().unwrap_or("Uncaught");
                (
                    "error",
                    truncate(&format!("{text} {thrown}"), 4000),
                    details["url"].as_str().unwrap_or("").to_string(),
                    details["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
            _ => {
                let entry = &p["entry"];
                (
                    console_level(entry["level"].as_str().unwrap_or("info")),
                    truncate(entry["text"].as_str().unwrap_or(""), 4000),
                    entry["url"].as_str().unwrap_or("").to_string(),
                    entry["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
        };
        let text = self.network_error_text(&url, &text);
        vec![ViewEvent::Console {
            level,
            text,
            url,
            line: line.max(0),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_url_hosts_a_document_only_for_a_scheme_the_engine_can_pause() {
        assert!(hosts_documents("https://media.example.invalid/"));
        assert!(hosts_documents("file:///android_asset/"));
        for base in ["", "about:blank", "data:text/html,x", "app://local/", "content://x/"] {
            assert!(!hosts_documents(base), "{base}");
        }
    }

    #[test]
    fn a_main_request_matches_its_own_origin_and_escapes_its_pattern() {
        assert_eq!(origin_of("https://Media.example.com/a?b#c"), "https://media.example.com");
        assert_ne!(origin_of("https://a.example.com/"), origin_of("http://a.example.com/"));
        assert_eq!(escape_pattern("https://a/x?q=*"), "https://a/x\\?q=\\*");
    }

    #[test]
    fn console_text_joins_values_and_descriptions() {
        let args = json!([
            {"type": "string", "value": "n"}, {"type": "number", "value": 3},
            {"type": "object", "description": "Array(2)"}, {"type": "undefined"},
        ]);
        assert_eq!(console_text(&args), "n 3 Array(2) undefined");
        assert_eq!(console_level("assert"), "error");
        assert_eq!(console_level("info"), "log");
    }

    #[test]
    fn only_http_resources_that_the_engine_blocks_are_upgraded() {
        let page = b"<a href=\"http://a.test/l\">http://a.test/t</a><img src='http://a.test/i.png'>\
            <link rel=canonical href=\"http://a.test/c\"><LINK rel=stylesheet HREF=\"http://a.test/s.css\">\
            <script src = 'http://A.test/j.js?x=1&amp;y=2'></script><iframe title=\"src=http://a.test/n\" src=http://a.test></iframe>\
            <script src=\"http://localhost/l.js\"></script><script data-src=\"http://a.test/d.js\"></script>";
        let (out, addresses) = upgrade_http_resources(page, true).expect("active content");
        let expected = String::from_utf8_lossy(page)
            .replace("http://a.test/s.css", "https://a.test/s.css")
            .replace("http://A.test/j.js", "https://A.test/j.js")
            .replace("src=http://a.test>", "src=https://a.test>");
        assert_eq!(String::from_utf8_lossy(&out), expected);
        assert_eq!(
            addresses,
            ["http://a.test/s.css", "http://A.test/j.js?x=1&y=2", "http://a.test"]
        );
        assert_eq!(upgraded_address(&addresses[1]), "https://a.test/j.js?x=1&y=2");
        assert_eq!(upgraded_address(&addresses[2]), "https://a.test/");
        assert!(upgrade_http_resources(page, false).is_none());
        let (out, _) = upgrade_http_resources(b"<img src=http://10.0.0.2:80/i.png>", false).unwrap();
        assert_eq!(out, b"<img src=https://10.0.0.2:80/i.png>");
    }
}

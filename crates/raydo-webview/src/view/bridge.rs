//! The JavaScript bridges between a page and the app: `addJavascriptInterface`,
//! `androidx.webkit` message listeners and document-start scripts, and
//! `WebMessagePort`.
//!
//! Their DevTools events travel on their own queue, the bridge lane. An interface
//! call and a JavaScript dialog block the page until the app answers, and the
//! event pump may be waiting for that same page.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;

/// The binding of the page's own world: interface calls and listener messages.
pub(crate) const PAGE_BINDING: &str = "__acos_jsi";
/// The binding that a message port uses to report a page reply.
pub(crate) const PORT_BINDING: &str = "__acos_port";
/// The non-blocking binding used by async page APIs (geolocation, permissions, fullscreen).
pub(crate) const WEBAPI_BINDING: &str = "__acos_webapi";
/// `prompt()` text that waits for the answer of one interface call.
pub(crate) const CALL_PROMPT: &str = "__acos_jsi_wait:";

/// An interface call announces itself through the binding, which has no size
/// limit, and then waits in `prompt()`: the only call that blocks a page until
/// DevTools answers it. Android's interface calls block in the same way. A page
/// that may not open dialogs (it is unloading, or it is a sandboxed frame) gets
/// `undefined`.
const INTERFACE_SHIM: &str = r#"
(() => {
  if (window.__acos_jsi_install) return;
  const prompt = window.prompt.bind(window);
  const prefix = Math.random().toString(36).slice(2) + '-';
  let calls = 0;
  Object.defineProperty(window, '__acos_jsi_install', { value: (name, methods) => {
    const iface = {};
    for (const method of methods) {
      iface[method] = (...args) => {
        const callId = prefix + (++calls);
        window.__acos_jsi(JSON.stringify({ name, method, args, callId }));
        const reply = prompt('__acos_jsi_wait:' + callId);
        if (!reply) return undefined;
        const answer = JSON.parse(reply);
        if ('error' in answer) throw new Error(answer.error);
        return answer.value;
      };
    }
    window[name] = iface;
  }});
})();
"#;

/// `(rules) => boolean`: whether this document's origin matches parsed
/// `allowedOriginRules`.
const ORIGIN_MATCHER: &str = r#"((rules) => {
  let at = location;
  if (self.origin !== 'null') at = new URL(self.origin);
  else if (/^https?:$/.test(location.protocol)) return rules.some((r) => r.any);
  return rules.some((r) => r.any || (at.protocol === r.scheme + ':' && (r.host === null ||
    ((r.subdomains ? at.hostname.endsWith('.' + r.host) : at.hostname === r.host) && at.port === r.port))));
})"#;

/// `(name) => void`: the object that `addWebMessageListener` gives to the page.
const LISTENER_SHIM: &str = r#"((name) => {
  if (!window.__acos_listeners) {
    Object.defineProperty(window, '__acos_listeners', { value: new Map() });
  }
  const target = new EventTarget();
  let handler = null;
  target.addEventListener('message', (event) => { if (handler) handler.call(object, event); });
  const object = {
    postMessage(data, ports) {
      if (typeof data !== 'string') {
        throw new TypeError(`Raydo UNSUPPORTED: ${name}.postMessage accepts only a string`);
      }
      if (ports && ports.length) {
        throw new DOMException(`Raydo UNSUPPORTED: ${name}.postMessage cannot transfer a port`, 'NotSupportedError');
      }
      window.__acos_jsi(JSON.stringify({ listener: name, data }));
    },
    addEventListener: (type, listener) => target.addEventListener(type, listener),
    removeEventListener: (type, listener) => target.removeEventListener(type, listener),
    get onmessage() { return handler; },
    set onmessage(value) { handler = typeof value === 'function' ? value : null; },
  };
  window[name] = object;
  window.__acos_listeners.set(name, (data) => target.dispatchEvent(new MessageEvent('message', { data })));
})"#;

/// The app's ends of the page's message channels, by port id.
///
/// A pair id `prefix<n>a` / `prefix<n>b` materializes one JS `MessageChannel`;
/// its two ports stay in the hub until the app transfers one into the page or
/// receives an opaque page port. A transferred or closed id stays in `gone`.
const PORT_HUB: &str = r#"
self.__acosPorts || (self.__acosPorts = (() => {
  const ports = new Map();
  const gone = new Set();
  const started = new Set();
  const epoch = String(self.__acosPortEpoch);
  const prefix = 'x' + Math.random().toString(36).slice(2).replace(/[^a-z0-9]/g, '') + '-';
  let received = 0;
  const pairOf = (id) => {
    const match = /^e([0-9]+)c([0-9]+)([ab])$/.exec(id);
    if (!match || match[1] !== epoch) return null;
    return ['e' + match[1] + 'c' + match[2] + 'a', 'e' + match[1] + 'c' + match[2] + 'b'];
  };
  const materialize = (id) => {
    if (gone.has(id)) return null;
    const known = ports.get(id);
    if (known) return known;
    const pair = pairOf(id);
    if (!pair) return null;
    const channel = new MessageChannel();
    ports.set(pair[0], channel.port1);
    ports.set(pair[1], channel.port2);
    return ports.get(id);
  };
  const take = (id) => {
    const port = materialize(id);
    if (!port) return null;
    ports.delete(id);
    gone.add(id);
    started.delete(id);
    port.onmessage = null;
    return port;
  };
  const keep = (port) => {
    const id = prefix + (++received);
    ports.set(id, port);
    return id;
  };
  const allowed = (target) => {
    if (target === '' || target === '*') return true;
    try {
      const url = new URL(target);
      return url.origin !== 'null' ? url.origin === self.origin
        : url.protocol === location.protocol && url.host === location.host;
    } catch (e) {
      return false;
    }
  };
  return {
    message({ data, targetOrigin, ports: moved }) {
      if (!allowed(targetOrigin)) {
        console.error(`Failed to execute 'postMessage' on 'DOMWindow': The target origin provided ('${targetOrigin}') does not match the recipient window's origin ('${self.origin}').`);
        return false;
      }
      const ids = moved || [];
      const resolved = [];
      for (const id of ids) {
        const port = materialize(id);
        if (!port) return false;
        resolved.push(port);
      }
      for (const id of ids) take(id);
      setTimeout(() => window.dispatchEvent(new MessageEvent('message', { data, origin: '', source: null, ports: resolved })), 0);
      return true;
    },
    post({ port, data, ports: moved }) {
      const from = materialize(port);
      if (!from) return false;
      const ids = moved || [];
      const transfer = [];
      for (const id of ids) {
        if (id === port) return false;
        const movedPort = materialize(id);
        if (!movedPort) return false;
        transfer.push(movedPort);
      }
      for (const id of ids) take(id);
      from.postMessage(data, transfer);
      return true;
    },
    start({ port }) {
      const from = materialize(port);
      if (!from) return false;
      started.add(port);
      from.onmessage = (event) => __acos_port(JSON.stringify({
        port, type: typeof event.data, data: typeof event.data === 'string' ? event.data : null,
        ports: event.ports.map(keep),
      }));
      return true;
    },
    close({ port }) {
      const had = ports.has(port) || pairOf(port) !== null;
      gone.add(port);
      started.delete(port);
      const from = ports.get(port);
      ports.delete(port);
      if (from) from.close();
      return had;
    },
  };
})());
"#;

/// Bridge state of one view.
#[derive(Default)]
pub(crate) struct Bridge {
    lane: Mutex<Option<Arc<crate::cdp::EventQueue>>>,
    interfaces: Mutex<HashMap<String, Vec<String>>>,
    scripts: Mutex<PageScripts>,
    port_binding: Mutex<bool>,
    port_epoch: AtomicU64,
    channel_seq: AtomicU64,
    /// The answer that the next [`CALL_PROMPT`] dialog waits for.
    answer: Mutex<Option<(String, String)>>,
    /// Script contexts created since the lane opened: frame id and origin.
    contexts: Mutex<HashMap<i64, (String, String)>>,
}

/// The scripts of every new document. DevTools runs them in the order in which
/// they were added, and a start script may use an interface or a listener, so
/// each change adds all of them again.
#[derive(Default)]
struct PageScripts {
    listeners: Vec<(String, String)>,
    start: Vec<(u64, String)>,
    next_id: u64,
    installed: Vec<String>,
    pending_sync: bool,
}

/// One bridge event, in the order in which the page produced it.
pub(crate) enum BridgeEvent {
    Call {
        name: String,
        method: String,
        args: Value,
        call_id: String,
    },
    ListenerMessage {
        listener: String,
        data: String,
        context_id: i64,
        origin: String,
        is_main_frame: bool,
    },
    PortMessage(Value),
    Dialog {
        kind: String,
        message: String,
        default_prompt: String,
        url: String,
    },
    WebApi {
        context_id: i64,
        origin: String,
        payload: Value,
    },
}

/// Parse `allowedOriginRules`: `*`, or `scheme://[host[:port]]`, where the host
/// may start with `*.`.
fn parse_origin_rules(rules: &[String]) -> Result<Value> {
    let invalid =
        |rule: &str| Error::proto(code::BAD_REQUEST, format!("allowedOriginRules {rule} is invalid"));
    let mut out = Vec::new();
    for rule in rules {
        if rule == "*" {
            out.push(json!({"any": true}));
            continue;
        }
        let (scheme, rest) = rule.split_once("://").ok_or_else(|| invalid(rule))?;
        let valid_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
        let scheme = scheme.to_ascii_lowercase();
        let web = matches!(scheme.as_str(), "http" | "https");
        if !valid_scheme || rest.contains(['/', '?', '#', '@']) || (web && rest.is_empty()) {
            return Err(invalid(rule));
        }
        if rest.is_empty() {
            out.push(json!({"scheme": scheme, "host": null}));
            continue;
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !port.ends_with(']') => {
                let port: u16 = port.parse().map_err(|_| invalid(rule))?;
                (host, Some(port))
            }
            _ => (rest, None),
        };
        let subdomains = host.starts_with("*.");
        let host = host.trim_start_matches("*.").to_ascii_lowercase();
        if host.is_empty() || host.contains('*') {
            return Err(invalid(rule));
        }
        let default_port = matches!((scheme.as_str(), port), ("http", Some(80)) | ("https", Some(443)));
        let port = port
            .filter(|_| !default_port)
            .map(|port| port.to_string())
            .unwrap_or_default();
        out.push(json!({"scheme": scheme, "host": host, "subdomains": subdomains, "port": port}));
    }
    Ok(json!(out))
}

impl View {
    /// Open the bridge lane. Returns it the first time, for the thread that
    /// serves it.
    pub(crate) fn open_bridge_lane(&self) -> Option<Arc<crate::cdp::EventQueue>> {
        let mut lane = self.bridge.lane.lock().expect("bridge lane");
        if lane.is_some() {
            return None;
        }
        let queue = self.browser.cdp.open_lane(&self.cdp_session);
        *lane = Some(Arc::clone(&queue));
        Some(queue)
    }

    /// Translate one event of the lane. Script contexts are recorded here, so a
    /// message always finds the context it came from.
    pub(crate) fn bridge_event(&self, ev: &Value) -> Option<BridgeEvent> {
        let p = &ev["params"];
        let text = |value: &Value| value.as_str().unwrap_or("").to_string();
        match ev["method"].as_str()? {
            "Runtime.executionContextCreated" => {
                let context = &p["context"];
                if context["auxData"]["isDefault"].as_bool() == Some(true) {
                    let origin = context["origin"].as_str().unwrap_or("");
                    let origin = if origin.is_empty() || origin == "://" { "null" } else { origin };
                    self.bridge.contexts.lock().expect("contexts").insert(
                        context["id"].as_i64()?,
                        (text(&context["auxData"]["frameId"]), origin.to_string()),
                    );
                }
                None
            }
            "Runtime.executionContextDestroyed" => {
                let id = p["executionContextId"].as_i64()?;
                self.bridge.contexts.lock().expect("contexts").remove(&id);
                None
            }
            "Runtime.executionContextsCleared" => {
                self.bridge.contexts.lock().expect("contexts").clear();
                None
            }
            "Page.javascriptDialogOpening" => Some(BridgeEvent::Dialog {
                kind: text(&p["type"]),
                message: text(&p["message"]),
                default_prompt: text(&p["defaultPrompt"]),
                url: text(&p["url"]),
            }),
            "Runtime.bindingCalled" => {
                let payload: Value = serde_json::from_str(p["payload"].as_str()?).ok()?;
                if p["name"].as_str() == Some(PORT_BINDING) {
                    return Some(BridgeEvent::PortMessage(payload));
                }
                if p["name"].as_str() == Some(WEBAPI_BINDING) {
                    let context_id = p["executionContextId"].as_i64()?;
                    let origin = self
                        .bridge
                        .contexts
                        .lock()
                        .expect("contexts")
                        .get(&context_id)
                        .map(|(_, origin)| origin.clone())
                        .filter(|origin| !origin.is_empty() && origin != "null")
                        .unwrap_or_else(|| text(&payload["origin"]));
                    return Some(BridgeEvent::WebApi {
                        context_id,
                        origin,
                        payload,
                    });
                }
                if payload["listener"].is_string() {
                    let context_id = p["executionContextId"].as_i64()?;
                    let (frame, origin) = self
                        .bridge
                        .contexts
                        .lock()
                        .expect("contexts")
                        .get(&context_id)
                        .cloned()?;
                    let main = self.main_frame.lock().expect("main frame").clone();
                    return Some(BridgeEvent::ListenerMessage {
                        listener: text(&payload["listener"]),
                        data: text(&payload["data"]),
                        context_id,
                        origin,
                        is_main_frame: main.as_deref() == Some(&frame),
                    });
                }
                Some(BridgeEvent::Call {
                    name: text(&payload["name"]),
                    method: text(&payload["method"]),
                    args: payload["args"].clone(),
                    call_id: text(&payload["callId"]),
                })
            }
            _ => None,
        }
    }

    /// Keep the app's answer until the page's dialog for `call_id` opens.
    pub(crate) fn answer_js_call(&self, call_id: String, result_json: Option<&str>, error: Option<&str>) {
        let reply = match (error, result_json) {
            (Some(error), _) => json!({"error": error}),
            (None, Some(text)) => {
                let value = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
                json!({"value": value})
            }
            (None, None) => json!({}),
        };
        *self.bridge.answer.lock().expect("bridge answer") = Some((call_id, reply.to_string()));
    }

    pub(crate) fn take_js_answer(&self, call_id: &str) -> Option<String> {
        let mut answer = self.bridge.answer.lock().expect("bridge answer");
        answer.take_if(|(id, _)| id == call_id).map(|(_, reply)| reply)
    }

    pub(crate) fn close_dialog(&self, accept: bool, prompt_text: &str) -> Result<()> {
        self.call(
            "Page.handleJavaScriptDialog",
            json!({"accept": accept, "promptText": prompt_text}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    /// Register a JavaScript interface. The page gets only the methods that the
    /// guest listed, so an unlisted method is a page `TypeError` (the
    /// `@JavascriptInterface` rule). It survives navigation, as on Android.
    pub fn add_javascript_interface(&self, name: &str, methods: &[String]) -> Result<()> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(Error::proto(
                code::BAD_REQUEST,
                format!("interface name {name:?} must be [A-Za-z0-9_]+"),
            ));
        }
        self.bridge
            .interfaces
            .lock()
            .expect("interfaces")
            .insert(name.to_string(), methods.to_vec());
        self.sync_page_scripts()
    }

    pub fn remove_javascript_interface(&self, name: &str) -> Result<()> {
        self.bridge.interfaces.lock().expect("interfaces").remove(name);
        self.bridge.scripts.lock().expect("page scripts").pending_sync = true;
        Ok(())
    }

    /// `WebViewCompat.addWebMessageListener`: from the next navigation on, each
    /// frame whose origin matches `rules` has a `window[name]` object.
    pub(crate) fn add_message_listener(&self, name: &str, rules: &[String]) -> Result<()> {
        let rules = parse_origin_rules(rules)?;
        let source = format!("if ({ORIGIN_MATCHER}({rules})) {LISTENER_SHIM}({});", json!(name));
        {
            let mut scripts = self.bridge.scripts.lock().expect("page scripts");
            if scripts.listeners.iter().any(|(known, _)| known == name) {
                return Err(Error::proto(
                    code::BAD_REQUEST,
                    format!("jsObjectName {name} was already added."),
                ));
            }
            scripts.listeners.push((name.to_string(), source));
        }
        self.sync_page_scripts()
    }

    pub(crate) fn remove_message_listener(&self, name: &str) -> Result<()> {
        self.bridge
            .scripts
            .lock()
            .expect("page scripts")
            .listeners
            .retain(|(known, _)| known != name);
        self.sync_page_scripts()
    }

    /// `JavaScriptReplyProxy.postMessage`: deliver to the frame that sent the
    /// message. A frame that is gone gets nothing, as on Android.
    pub(crate) fn reply_to_listener(&self, name: &str, context_id: i64, data: &str) -> Result<bool> {
        if !self.bridge.contexts.lock().expect("contexts").contains_key(&context_id) {
            return Ok(false);
        }
        self.evaluate_in_context(
            &format!("(window.__acos_listeners.get({})({}), true)", json!(name), json!(data)),
            self.browser.call_timeout,
            false,
            Some(context_id),
        )?;
        Ok(true)
    }

    /// `WebViewCompat.addDocumentStartJavaScript`: run `script` before the page's
    /// own scripts in each frame whose origin matches, from the next navigation.
    pub(crate) fn add_start_script(&self, script: &str, rules: &[String]) -> Result<u64> {
        let parsed = parse_origin_rules(rules)?;
        let source = if rules.iter().any(|rule| rule == "*") {
            script.to_string()
        } else {
            format!("if ({ORIGIN_MATCHER}({parsed})) {{\n{script}\n}}")
        };
        let id = {
            let mut scripts = self.bridge.scripts.lock().expect("page scripts");
            scripts.next_id += 1;
            let id = scripts.next_id;
            scripts.start.push((id, source));
            id
        };
        self.sync_page_scripts()?;
        Ok(id)
    }

    pub(crate) fn remove_start_script(&self, id: u64) -> Result<()> {
        self.bridge
            .scripts
            .lock()
            .expect("page scripts")
            .start
            .retain(|(known, _)| *known != id);
        self.sync_page_scripts()
    }

    pub(crate) fn sync_page_scripts_if_pending(&self) -> Result<()> {
        let pending = self
            .bridge
            .scripts
            .lock()
            .expect("page scripts")
            .pending_sync;
        if pending {
            self.sync_page_scripts()?;
        }
        Ok(())
    }

    fn sync_page_scripts(&self) -> Result<()> {
        let timeout = self.browser.call_timeout;
        let interfaces = self.bridge.interfaces.lock().expect("interfaces").clone();
        let mut scripts = self.bridge.scripts.lock().expect("page scripts");
        scripts.pending_sync = false;
        if !interfaces.is_empty() || !scripts.listeners.is_empty() {
            self.call("Runtime.addBinding", json!({"name": PAGE_BINDING}), timeout)?;
        }
        for id in std::mem::take(&mut scripts.installed) {
            let _ = self.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier": id}),
                timeout,
            );
        }
        let mut sources = Vec::new();
        if !interfaces.is_empty() {
            let mut source = String::from(INTERFACE_SHIM);
            for (name, methods) in &interfaces {
                source.push_str(&format!(
                    "\nwindow.__acos_jsi_install({}, {});",
                    json!(name),
                    json!(methods)
                ));
            }
            sources.push((source, true));
        }
        for (_, source) in &scripts.listeners {
            sources.push((source.clone(), false));
        }
        for (_, source) in &scripts.start {
            sources.push((source.clone(), false));
        }
        for (source, now) in sources {
            let res = self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"runImmediately": now, "source": source}),
                timeout,
            )?;
            if let Some(id) = res["identifier"].as_str() {
                scripts.installed.push(id.to_string());
            }
        }
        Ok(())
    }

    /// One [`PORT_HUB`] operation in the current document of the main frame.
    /// `false` means that nothing received it: the port is gone with its
    /// document, or the target origin does not match.
    pub(crate) fn port_op(&self, op: &str, params: &Value) -> Result<bool> {
        let timeout = self.browser.call_timeout;
        {
            let mut added = self.bridge.port_binding.lock().expect("port binding");
            if !*added {
                self.call("Runtime.addBinding", json!({"name": PORT_BINDING}), timeout)?;
                *added = true;
            }
        }
        let epoch = self.bridge.port_epoch.load(Ordering::SeqCst);
        let result = self.evaluate(
            &format!("self.__acosPortEpoch = {epoch};\n{PORT_HUB}\nself.__acosPorts.{op}({params})"),
            timeout,
            false,
        )?;
        Ok(result["valueJson"].as_str() == Some("true"))
    }

    pub(crate) fn bump_port_epoch(&self) {
        self.bridge.port_epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn create_message_channel(&self) -> (String, String) {
        let epoch = self.bridge.port_epoch.load(Ordering::SeqCst);
        let n = self
            .bridge
            .channel_seq
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        (format!("e{epoch}c{n}a"), format!("e{epoch}c{n}b"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_rules_follow_the_androidx_grammar() {
        let rules = |list: &[&str]| {
            parse_origin_rules(&list.iter().map(|r| r.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(
            rules(&["*", "HTTPS://LocalHost:443", "http://*.example.com:8080", "app-scheme://"])
                .expect("valid rules"),
            json!([
                {"any": true},
                {"scheme": "https", "host": "localhost", "subdomains": false, "port": ""},
                {"scheme": "http", "host": "example.com", "subdomains": true, "port": "8080"},
                {"scheme": "app-scheme", "host": null},
            ])
        );
        for bad in ["", "example.com", "https://", "https://a/", "https://*", "https://a:x", "https://a.*.b"] {
            assert!(rules(&[bad]).is_err(), "{bad} must be refused");
        }
    }
}

//! W-WEBHYBRID: hybrid-app WebView behaviour over the real wire and the pinned
//! engine: `shouldInterceptRequest` for http(s), WebMessage channels and the
//! androidx.webkit listener / start-script boundary.

mod common;

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acos_webview::{serve_shared, Broker, BrokerConfig, EngineCache, ServerHandle, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

const PREREQ: &str =
    "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test";

fn enabled(name: &str) -> bool {
    acos_test_support::require_prereq(
        std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1"),
        name,
        PREREQ,
    )
    .is_some()
}

struct Host {
    root: PathBuf,
    broker: Arc<Broker>,
    handle: Option<ServerHandle>,
    socket: PathBuf,
}

impl Host {
    fn start(tag: &str) -> Self {
        let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("acos-hybrid-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        let mut cfg = BrokerConfig::new(EngineCache::default_cache());
        cfg.run_root = root.join("run");
        cfg.idle_shutdown = Duration::from_secs(120);
        let broker = Broker::new(cfg);
        let socket = root.join("run").join("wv.sock");
        let handle = serve_shared(
            Arc::clone(&broker),
            &socket,
            SharedConfig { idle_exit: None },
        )
        .expect("serve_shared");
        Self {
            root,
            broker,
            handle: Some(handle),
            socket,
        }
    }

    fn session(&self, id: &str) -> WireGuest {
        let guest = WireGuest::connect_attached(&self.socket, id);
        guest.hello();
        guest
            .call("view.create", json!({"view": 1, "width": 900, "height": 560, "density": 2.625}))
            .expect("view.create");
        guest
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        drop(self.handle.take());
        self.broker.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn intercept_all(guest: &WireGuest, view: i64) {
    let reply = guest
        .call("view.setInterceptAll", json!({"view": view, "enabled": true}))
        .expect("view.setInterceptAll");
    assert_eq!(reply["interceptAll"], json!(true), "{reply}");
}

fn fulfill(
    guest: &WireGuest,
    url: &str,
    status: u16,
    reason: Option<&str>,
    mime: Option<&str>,
    encoding: Option<&str>,
    headers: Value,
    body: &str,
) {
    let mut answer = json!({
        "action": "fulfill",
        "status": status,
        "headers": headers,
        "bodyB64": acos_webview::server::asset_body_b64(body.as_bytes()),
    });
    if let Some(reason) = reason {
        answer["reason"] = json!(reason);
    }
    if let Some(mime) = mime {
        answer["mime"] = json!(mime);
    }
    if let Some(encoding) = encoding {
        answer["encoding"] = json!(encoding);
    }
    guest.set_intercept_file(url, answer);
}

fn eval(guest: &WireGuest, view: i64, script: &str) -> Value {
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": view, "script": script, "timeoutMs": 15000}),
        )
        .unwrap_or_else(|e| panic!("evaluate {script}: {e}"));
    serde_json::from_str(reply["valueJson"].as_str().unwrap_or("null"))
        .unwrap_or_else(|e| panic!("bad valueJson {reply}: {e}"))
}

fn eval_string(guest: &WireGuest, view: i64, script: &str) -> String {
    match eval(guest, view, script) {
        Value::String(text) => text,
        other => other.to_string(),
    }
}

fn wait_eval_contains(guest: &WireGuest, view: i64, script: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let last = eval(guest, view, script);
        if last.as_str().is_some_and(|s| s.contains(needle))
            || last.to_string().contains(needle)
        {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {needle:?} in {last}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn intercepts(guest: &WireGuest) -> Vec<Value> {
    guest
        .seen()
        .into_iter()
        .filter(|(_, msg)| msg["op"] == json!("req.intercept"))
        .map(|(_, msg)| msg)
        .collect()
}

fn find_intercept<'a>(requests: &'a [Value], url: &str) -> &'a Value {
    requests
        .iter()
        .find(|msg| msg["url"] == json!(url))
        .unwrap_or_else(|| panic!("no req.intercept for {url}: {requests:?}"))
}

fn has_header(headers: &Value, name: &str) -> bool {
    headers.as_object().is_some_and(|headers| {
        headers
            .iter()
            .any(|(key, value)| key.eq_ignore_ascii_case(name) && value.as_str().is_some_and(|v| !v.is_empty()))
    })
}

fn wait_event_where(guest: &WireGuest, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(found) = guest.events().into_iter().find(|event| predicate(event)) {
            return found;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for event: {:?}", guest.events());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn should_intercept_serves_hybrid_assets_and_reports_request_fields() {
    if !enabled("should_intercept_serves_hybrid_assets_and_reports_request_fields") {
        return;
    }
    let host = Host::start("intercept");
    let guest = host.session("intercept");
    intercept_all(&guest, 1);
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind closed port");
        listener.local_addr().expect("addr").port()
    };
    let base = "https://localhost";
    let continue_url = format!("https://localhost:{closed_port}/continue");
    let index = format!("{base}/index.html");
    let page = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>hybrid-local</title>
<link rel="stylesheet" href="/style.css">
<script type="module" src="/module.js"></script></head><body>
<h1 id="h">hybrid page</h1><div id="t">styled</div>
<iframe id="f" src="/frame.html"></iframe>
<script>
window.__redirect = 'pending';
fetch('/redirect').then(r => r.text()).then(t => {{ window.__redirect = t; }})
  .catch(e => {{ window.__redirect = 'err:' + e; }});
window.__done = (async () => {{
  const fetchText = await (await fetch('/fetch.txt')).text();
  const miss = await fetch('/missing');
  const missText = await miss.text();
  const encoded = await fetch('/encoded.txt');
  const encType = encoded.headers.get('content-type');
  const post = await (await fetch('/post', {{method: 'POST', body: 'payload'}})).text();
  let cont = 'pending';
  try {{ await fetch('{continue_url}'); cont = 'loaded'; }}
  catch (e) {{ cont = 'failed'; }}
  const f = document.getElementById('f');
  const frameText = f.contentDocument
    ? f.contentDocument.getElementById('fh').textContent : 'no-frame';
  return {{
    h: document.getElementById('h').textContent,
    css: getComputedStyle(document.getElementById('t')).color,
    module: String(window.__module || 'missing'),
    fetchText,
    miss: miss.status + ':' + miss.statusText + ':' + missText,
    encType,
    post,
    cont,
    frameText,
    cookie: document.cookie,
    origin: location.origin,
  }};
}})();
</script></body></html>"#
    );
    fulfill(
        &guest,
        &index,
        200,
        Some("OK"),
        Some("text/html"),
        Some("utf-8"),
        json!({"Set-Cookie": "served=1; Path=/"}),
        &page,
    );
    fulfill(
        &guest,
        &format!("{base}/style.css"),
        200,
        None,
        Some("text/css"),
        None,
        json!({}),
        "#t { color: rgb(1, 2, 3); }",
    );
    fulfill(
        &guest,
        &format!("{base}/module.js"),
        200,
        None,
        Some("text/javascript"),
        None,
        json!({}),
        "window.__module = 'module-ok';",
    );
    fulfill(
        &guest,
        &format!("{base}/frame.html"),
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        "<!doctype html><div id=fh>frame-body</div>",
    );
    fulfill(
        &guest,
        &format!("{base}/fetch.txt"),
        200,
        None,
        Some("text/plain"),
        None,
        json!({}),
        "fetched-body",
    );
    fulfill(
        &guest,
        &format!("{base}/encoded.txt"),
        200,
        Some("OK"),
        Some("text/plain"),
        Some("utf-8"),
        json!({"X-Hybrid": "yes"}),
        "encoded-body",
    );
    fulfill(
        &guest,
        &format!("{base}/missing"),
        404,
        Some("Not Found"),
        Some("text/html"),
        None,
        json!({}),
        "missing-body",
    );
    fulfill(
        &guest,
        &format!("{base}/post"),
        201,
        Some("Created"),
        Some("text/plain"),
        None,
        json!({}),
        "posted",
    );
    fulfill(
        &guest,
        &format!("{base}/redirect"),
        302,
        Some("Found"),
        None,
        None,
        json!({"Location": format!("{base}/final.txt")}),
        "",
    );
    fulfill(
        &guest,
        &format!("{base}/final.txt"),
        200,
        None,
        Some("text/plain"),
        None,
        json!({}),
        "redirected",
    );
    guest.set_intercept_file(&continue_url, json!({"action": "continue"}));

    let loaded = guest
        .call("view.loadUrl", json!({"view": 1, "url": index}))
        .expect("load intercepted page");
    assert_eq!(loaded["url"], json!(index), "{loaded}");
    let result = eval(&guest, 1, "window.__done");
    assert_eq!(result["h"], json!("hybrid page"), "{result}");
    assert_eq!(result["css"], json!("rgb(1, 2, 3)"), "CSS must apply: {result}");
    assert_eq!(result["module"], json!("module-ok"), "module script: {result}");
    assert_eq!(result["fetchText"], json!("fetched-body"), "{result}");
    assert_eq!(result["miss"], json!("404:Not Found:missing-body"), "{result}");
    assert_eq!(result["encType"], json!("text/plain; charset=utf-8"), "{result}");
    assert_eq!(result["post"], json!("posted"), "{result}");
    assert_eq!(result["cont"], json!("failed"), "continue reaches the network: {result}");
    assert_eq!(result["frameText"], json!("frame-body"), "{result}");
    assert_eq!(result["origin"], json!("https://localhost"), "{result}");
    assert!(
        result["cookie"].as_str().unwrap_or("").contains("served=1"),
        "Set-Cookie is kept while cookies are on: {result}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while eval_string(&guest, 1, "String(window.__redirect)") != "redirected" {
        assert!(Instant::now() < deadline, "redirect fetch did not finish");
        std::thread::sleep(Duration::from_millis(25));
    }

    let requests = intercepts(&guest);
    let main = find_intercept(&requests, &index);
    assert_eq!(main["method"], json!("GET"), "{main}");
    assert_eq!(main["resourceType"], json!("Document"), "{main}");
    assert_eq!(main["isForMainFrame"], json!(true), "{main}");
    assert_eq!(main["hasGesture"], json!(false), "{main}");
    assert_eq!(main["isRedirect"], json!(false), "{main}");
    assert_eq!(main["isAsset"], json!(false), "{main}");
    let main_frame = main["frameId"].as_str().expect("main frame id");
    assert!(!main_frame.is_empty(), "{main}");
    assert!(has_header(&main["headers"], "user-agent"), "request headers: {main}");
    for path in [
        "style.css", "module.js", "fetch.txt", "encoded.txt", "missing", "post", "redirect",
        "final.txt",
    ] {
        let url = format!("{base}/{path}");
        let request = find_intercept(&requests, &url);
        assert_eq!(request["isForMainFrame"], json!(false), "{request}");
        assert_eq!(request["isAsset"], json!(false), "{request}");
        assert_eq!(request["frameId"], json!(main_frame), "{request}");
    }
    let iframe = find_intercept(&requests, &format!("{base}/frame.html"));
    assert_eq!(iframe["resourceType"], json!("Document"), "{iframe}");
    assert_eq!(iframe["isForMainFrame"], json!(false), "{iframe}");
    assert_ne!(iframe["frameId"], json!(main_frame), "{iframe}");
    let post = find_intercept(&requests, &format!("{base}/post"));
    assert_eq!(post["method"], json!("POST"), "{post}");
    assert!(post.get("postData").is_none(), "no POST body on the wire: {post}");
    let redirected = find_intercept(&requests, &format!("{base}/final.txt"));
    assert_eq!(redirected["isRedirect"], json!(true), "{redirected}");
    let continued = find_intercept(&requests, &continue_url);
    assert_eq!(continued["resourceType"], json!("XHR"), "{continued}");
}

#[test]
fn should_intercept_failure_is_structured_and_recoverable() {
    if !enabled("should_intercept_failure_is_structured_and_recoverable") {
        return;
    }
    let host = Host::start("intercept-fail");
    let guest = host.session("intercept-fail");
    intercept_all(&guest, 1);
    let denied = "https://localhost/denied.html";
    guest.set_fail_intercepts(true);
    let error = guest
        .call("view.loadUrl", json!({"view": 1, "url": denied}))
        .expect_err("failed intercept must fail the load");
    assert_eq!(error["code"], json!("NAVIGATION_FAILED"), "{error}");
    assert!(
        error["message"].as_str().unwrap_or("").contains("ERR_ACCESS_DENIED"),
        "{error}"
    );
    let requests = intercepts(&guest);
    let denied_request = find_intercept(&requests, denied);
    assert_eq!(denied_request["isForMainFrame"], json!(true), "{denied_request}");

    guest.set_fail_intercepts(false);
    let ok_url = "https://localhost/ok.html";
    fulfill(
        &guest,
        ok_url,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        "<!doctype html><title>recovered</title><p id=p>ok</p>",
    );
    let loaded = guest
        .call("view.loadUrl", json!({"view": 1, "url": ok_url}))
        .expect("intercept after recovery");
    assert_eq!(loaded["title"], json!("recovered"), "{loaded}");
    assert_eq!(
        eval_string(&guest, 1, "document.getElementById('p').textContent"),
        "ok"
    );
}

#[test]
fn message_listener_and_document_start_script_round_trip() {
    if !enabled("message_listener_and_document_start_script_round_trip") {
        return;
    }
    let host = Host::start("listener");
    let guest = host.session("listener");
    intercept_all(&guest, 1);
    let base = "https://localhost";
    let index = format!("{base}/listener.html");
    let iframe = format!("{base}/listener-frame.html");
    let other = "https://other.example/page.html";
    let removed = format!("{base}/removed.html");
    fulfill(
        &guest,
        &index,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        &format!(
            r#"<!doctype html><html><body>
<iframe src="{iframe}"></iframe>
<script>
window.__hasBridge = typeof window.hybridBridge === 'object';
window.__pageOrder = (window.__order || '') + 'page';
if (window.hybridBridge) {{
  window.hybridBridge.onmessage = (e) => {{
    window.__fromApp = e.data;
    window.hybridBridge.postMessage('page-said:' + e.data);
  }};
  window.hybridBridge.postMessage('hello-listener');
}}
</script></body></html>"#
        ),
    );
    fulfill(
        &guest,
        &iframe,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        "<!doctype html><body><script>hybridBridge.postMessage('iframe-said');</script></body>",
    );
    fulfill(
        &guest,
        other,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        "<!doctype html><title>other</title><script>window.__otherHasBridge = typeof window.hybridBridge; window.__otherEarly = typeof window.__early;</script>",
    );
    fulfill(
        &guest,
        &removed,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        "<!doctype html><script>window.__removed = typeof window.hybridBridge + '|' + typeof window.__early;</script>",
    );
    let listener = guest
        .call(
            "view.addWebMessageListener",
            json!({"view": 1, "name": "hybridBridge", "allowedOriginRules": [base]}),
        )
        .expect("add listener");
    assert_eq!(listener["name"], json!("hybridBridge"), "{listener}");
    let duplicate = guest
        .call(
            "view.addWebMessageListener",
            json!({"view": 1, "name": "hybridBridge", "allowedOriginRules": [base]}),
        )
        .expect_err("duplicate listener");
    assert_eq!(duplicate["code"], json!("BAD_REQUEST"), "{duplicate}");
    let bad_rule = guest
        .call(
            "view.addWebMessageListener",
            json!({"view": 1, "name": "badRule", "allowedOriginRules": ["not-a-rule"]}),
        )
        .expect_err("invalid origin rule");
    assert_eq!(bad_rule["code"], json!("BAD_REQUEST"), "{bad_rule}");
    let missing_script = guest
        .call(
            "view.addDocumentStartScript",
            json!({"view": 1, "allowedOriginRules": [base]}),
        )
        .expect_err("missing start script");
    assert_eq!(missing_script["code"], json!("BAD_REQUEST"), "{missing_script}");
    let script = guest
        .call(
            "view.addDocumentStartScript",
            json!({
                "view": 1,
                "script": "window.__early = 1; window.__order = (window.__order || '') + 'start;';",
                "allowedOriginRules": [base]
            }),
        )
        .expect("add start script");
    let script_id = script["identifier"].as_u64().expect("identifier");
    assert!(script_id > 0, "{script}");

    guest
        .call("view.loadUrl", json!({"view": 1, "url": index}))
        .expect("load listener page");
    wait_eval_contains(&guest, 1, "String(window.__pageOrder)", "start;page");
    assert_eq!(eval(&guest, 1, "window.__hasBridge"), json!(true));
    assert_eq!(eval(&guest, 1, "window.__early"), json!(1));
    let received = wait_event_where(&guest, |event| {
        event["event"] == json!("webmessage.received")
            && event["listener"] == json!("hybridBridge")
            && event["data"] == json!("hello-listener")
    });
    assert_eq!(received["origin"], json!(base), "{received}");
    assert_eq!(received["isMainFrame"], json!(true), "{received}");
    let context_id = received["contextId"].as_i64().expect("contextId");
    let frame_received = wait_event_where(&guest, |event| {
        event["event"] == json!("webmessage.received")
            && event["data"] == json!("iframe-said")
    });
    assert_eq!(frame_received["origin"], json!(base), "{frame_received}");
    assert_eq!(frame_received["isMainFrame"], json!(false), "{frame_received}");
    assert_ne!(frame_received["contextId"], json!(context_id), "{frame_received}");

    let reply = guest
        .call(
            "view.replyToListener",
            json!({"view": 1, "name": "hybridBridge", "contextId": context_id, "data": "from-app"}),
        )
        .expect("reply to listener");
    assert_eq!(reply["delivered"], json!(true), "{reply}");
    wait_eval_contains(&guest, 1, "String(window.__fromApp)", "from-app");
    let reply_event = wait_event_where(&guest, |event| {
        event["event"] == json!("webmessage.received")
            && event["data"] == json!("page-said:from-app")
    });
    assert_eq!(reply_event["origin"], json!(base), "{reply_event}");
    assert_eq!(reply_event["isMainFrame"], json!(true), "{reply_event}");

    guest
        .call("view.loadUrl", json!({"view": 1, "url": other}))
        .expect("load other origin");
    assert_eq!(eval(&guest, 1, "window.__otherHasBridge"), json!("undefined"));
    assert_eq!(eval(&guest, 1, "window.__otherEarly"), json!("undefined"));

    guest
        .call("view.removeWebMessageListener", json!({"view": 1, "name": "hybridBridge"}))
        .expect("remove listener");
    guest
        .call(
            "view.removeDocumentStartScript",
            json!({"view": 1, "identifier": script_id}),
        )
        .expect("remove start script");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": removed}))
        .expect("load removed page");
    assert_eq!(eval_string(&guest, 1, "window.__removed"), "undefined|undefined");
}

#[test]
fn message_channel_round_trip_origin_and_transfer() {
    if !enabled("message_channel_round_trip_origin_and_transfer") {
        return;
    }
    let host = Host::start("channel");
    let guest = host.session("channel");
    intercept_all(&guest, 1);
    let base = "https://localhost";
    let page = format!("{base}/ports.html");
    fulfill(
        &guest,
        &page,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        r#"<!doctype html><html><body><script>
window.__gotOpen = null;
window.__port = null;
window.__extraPort = null;
window.__extraLog = 'pending';
window.onmessage = (e) => {
  if (e.data === 'open') {
    const p = e.ports[0];
    window.__gotOpen = p;
    window.__port = p;
    p.onmessage = (ev) => {
      if (ev.data === 'ping') {
        p.postMessage('pong:' + ev.data);
      } else if (ev.data === 'extra') {
        window.__extraPort = ev.ports[0];
        window.__extraPort.onmessage = (e2) => { window.__extraLog = e2.data; };
        window.__extraPort.postMessage('extra-ready');
      }
    };
  } else {
    window.__other = e.data;
  }
};
</script></body></html>"#,
    );
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page}))
        .expect("load ports page");

    let first = guest
        .call("webmessage.createChannel", json!({"view": 1}))
        .expect("create channel");
    let first_ports = first["ports"].as_array().expect("ports");
    assert_eq!(first_ports.len(), 2, "{first}");
    let a = first_ports[0].as_str().expect("port a").to_string();
    let b = first_ports[1].as_str().expect("port b").to_string();
    assert_ne!(a, b, "{first}");

    let wrong_origin = guest
        .call(
            "webmessage.postToMainFrame",
            json!({"view": 1, "data": "open", "targetOrigin": "https://other.example", "ports": [a]}),
        )
        .expect("post with wrong origin");
    assert_eq!(wrong_origin["delivered"], json!(false), "{wrong_origin}");
    assert_eq!(eval(&guest, 1, "window.__gotOpen === null"), json!(true));

    let opened = guest
        .call(
            "webmessage.postToMainFrame",
            json!({"view": 1, "data": "open", "targetOrigin": base, "ports": [a]}),
        )
        .expect("post to main frame");
    assert_eq!(opened["delivered"], json!(true), "{opened}");
    wait_eval_contains(&guest, 1, "String(window.__gotOpen !== null)", "true");
    let started = guest
        .call("webmessage.portStart", json!({"view": 1, "port": b}))
        .expect("start port");
    assert_eq!(started["started"], json!(true), "{started}");
    let sent = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": b, "data": "ping", "ports": []}),
        )
        .expect("post on port");
    assert_eq!(sent["delivered"], json!(true), "{sent}");
    let pong = wait_event_where(&guest, |event| {
        event["event"] == json!("webmessage.portMessage") && event["port"] == json!(b)
    });
    assert_eq!(pong["type"], json!("string"), "{pong}");
    assert_eq!(pong["data"], json!("pong:ping"), "{pong}");

    let second = guest
        .call("webmessage.createChannel", json!({"view": 1}))
        .expect("second channel");
    let second_ports = second["ports"].as_array().expect("ports");
    let c = second_ports[0].as_str().expect("port c").to_string();
    let d = second_ports[1].as_str().expect("port d").to_string();
    let started_c = guest
        .call("webmessage.portStart", json!({"view": 1, "port": c}))
        .expect("start transfer port");
    assert_eq!(started_c["started"], json!(true), "{started_c}");
    let moved = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": b, "data": "extra", "ports": [d]}),
        )
        .expect("post moved port");
    assert_eq!(moved["delivered"], json!(true), "{moved}");
    wait_eval_contains(&guest, 1, "String(window.__extraPort !== null)", "true");
    let extra = wait_event_where(&guest, |event| {
        event["event"] == json!("webmessage.portMessage") && event["port"] == json!(c)
    });
    assert_eq!(extra["data"], json!("extra-ready"), "{extra}");
    assert_eq!(eval_string(&guest, 1, "window.__extraLog"), "pending");

    let reused = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": a, "data": "stale", "ports": []}),
        )
        .expect("post to transferred port");
    assert_eq!(reused["delivered"], json!(false), "{reused}");
    let moved_again = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": d, "data": "stale", "ports": []}),
        )
        .expect("post to moved port");
    assert_eq!(moved_again["delivered"], json!(false), "{moved_again}");
    let closed = guest
        .call("webmessage.portClose", json!({"view": 1, "port": c}))
        .expect("close port");
    assert_eq!(closed["closed"], json!(true), "{closed}");
    let after_close = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": c, "data": "closed", "ports": []}),
        )
        .expect("post to closed port");
    assert_eq!(after_close["delivered"], json!(false), "{after_close}");
}

#[test]
fn message_port_ids_do_not_survive_navigation() {
    if !enabled("message_port_ids_do_not_survive_navigation") {
        return;
    }
    let host = Host::start("port-nav");
    let guest = host.session("port-nav");
    intercept_all(&guest, 1);
    let base = "https://localhost";
    let page_one = format!("{base}/ports-one.html");
    let page_two = format!("{base}/ports-two.html");
    fulfill(
        &guest,
        &page_one,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        r#"<!doctype html><html><body><script>
window.__oldSeen = false;
window.onmessage = (e) => { window.__oldSeen = true; if (e.ports[0]) window.__oldPort = e.ports[0]; };
</script></body></html>"#,
    );
    fulfill(
        &guest,
        &page_two,
        200,
        None,
        Some("text/html"),
        None,
        json!({}),
        r#"<!doctype html><html><body><script>
window.__oldSeen = false;
window.__oldPort = null;
window.__newSeen = false;
window.onmessage = (e) => {
  if (e.data === 'old') window.__oldSeen = true;
  if (e.data === 'new') { window.__newSeen = true; window.__newPort = e.ports[0]; }
};
</script></body></html>"#,
    );
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page_one}))
        .expect("load first page");
    let first = guest
        .call("webmessage.createChannel", json!({"view": 1}))
        .expect("create channel before navigation");
    let first_ports = first["ports"].as_array().expect("ports");
    let a = first_ports[0].as_str().expect("port a").to_string();
    let b = first_ports[1].as_str().expect("port b").to_string();
    let opened = guest
        .call(
            "webmessage.postToMainFrame",
            json!({"view": 1, "data": "old", "targetOrigin": base, "ports": [a]}),
        )
        .expect("post to first page");
    assert_eq!(opened["delivered"], json!(true), "{opened}");
    wait_eval_contains(&guest, 1, "String(window.__oldSeen)", "true");

    guest
        .call("view.loadUrl", json!({"view": 1, "url": page_two}))
        .expect("load second page");
    wait_eval_contains(&guest, 1, "location.pathname", "/ports-two.html");

    let stale_message = guest
        .call(
            "webmessage.postToMainFrame",
            json!({"view": 1, "data": "old", "targetOrigin": base, "ports": [a]}),
        )
        .expect("post stale port to new document");
    assert_eq!(stale_message["delivered"], json!(false), "{stale_message}");
    let stale_start = guest
        .call("webmessage.portStart", json!({"view": 1, "port": b}))
        .expect("start stale port in new document");
    assert_eq!(stale_start["started"], json!(false), "{stale_start}");
    let stale_post = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": b, "data": "stale", "ports": []}),
        )
        .expect("post stale port in new document");
    assert_eq!(stale_post["delivered"], json!(false), "{stale_post}");
    let stale_close = guest
        .call("webmessage.portClose", json!({"view": 1, "port": a}))
        .expect("close stale port in new document");
    assert_eq!(stale_close["closed"], json!(false), "{stale_close}");
    assert_eq!(eval(&guest, 1, "window.__oldSeen"), json!(false));
    assert_eq!(eval(&guest, 1, "window.__oldPort === null"), json!(true));

    let second = guest
        .call("webmessage.createChannel", json!({"view": 1}))
        .expect("create channel after navigation");
    let second_ports = second["ports"].as_array().expect("ports");
    let c = second_ports[0].as_str().expect("port c").to_string();
    let d = second_ports[1].as_str().expect("port d").to_string();
    assert_ne!(c, a, "{second}");
    let fresh = guest
        .call(
            "webmessage.postToMainFrame",
            json!({"view": 1, "data": "new", "targetOrigin": base, "ports": [c]}),
        )
        .expect("post new port to new document");
    assert_eq!(fresh["delivered"], json!(true), "{fresh}");
    wait_eval_contains(&guest, 1, "String(window.__newSeen)", "true");
    let started = guest
        .call("webmessage.portStart", json!({"view": 1, "port": d}))
        .expect("start new port");
    assert_eq!(started["started"], json!(true), "{started}");
    let sent = guest
        .call(
            "webmessage.portPost",
            json!({"view": 1, "port": d, "data": "fresh", "ports": []}),
        )
        .expect("post new port");
    assert_eq!(sent["delivered"], json!(true), "{sent}");
}

#[test]
fn unanswered_javascript_interface_call_times_out_and_page_stays_usable() {
    if !enabled("unanswered_javascript_interface_call_times_out_and_page_stays_usable") {
        return;
    }
    let host = Host::start("jsi-timeout");
    let guest = host.session("jsi-timeout");
    guest
        .call(
            "view.addJavascriptInterface",
            json!({"view": 1, "name": "testBridge", "methods": ["ping"]}),
        )
        .expect("add interface");
    guest.set_ignore_js_calls(true);
    let html = r#"<!doctype html><html><body><script>
window.__result = 'pending';
setTimeout(() => {
  try {
    window.testBridge.ping('never');
    window.__result = 'resolved';
  } catch (e) {
    window.__result = 'error:' + e.message;
  }
}, 200);
</script></body></html>"#;
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .expect("load page");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !guest
        .seen()
        .iter()
        .any(|(_, msg)| msg["op"] == json!("js.call"))
    {
        assert!(Instant::now() < deadline, "the page never called the interface");
        std::thread::sleep(Duration::from_millis(25));
    }
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({
                "view": 1,
                "script": "String(window.__result)",
                "timeoutMs": 45000
            }),
        )
        .expect("evaluate after timeout");
    let text = reply["valueJson"].as_str().unwrap_or_default();
    assert!(
        text.contains("guest did not answer js.call"),
        "the page must see a structured timeout error, got {text}"
    );
    assert_eq!(
        eval_string(&guest, 1, "String(window.__result).startsWith('error:')"),
        "true"
    );
    assert_eq!(eval(&guest, 1, "1 + 1"), json!(2), "the page remains usable");

    guest.set_ignore_js_calls(false);
    guest.set_js_responder(|msg| {
        assert_eq!(msg["method"], json!("ping"));
        json!({"resultJson": "\"pong\""})
    });
    let again = guest
        .call(
            "view.evaluateJavascript",
            json!({
                "view": 1,
                "script": "(function(){try{return window.testBridge.ping('again');}catch(e){return 'err:'+e.message;}})()",
                "timeoutMs": 15000
            }),
        )
        .expect("second call");
    assert_eq!(again["valueJson"], json!("\"pong\""), "{again}");
}

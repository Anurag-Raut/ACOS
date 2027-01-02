//! Engine handshake without the sandbox: proves the pinned binary speaks
//! DevTools over `--remote-debugging-pipe` on this host, and keeps the failure
//! mode readable (the engine's own stderr tail) when it does not.
//!
//! Guard: same as `engine_gate` (`RAYDO_WEBVIEW_TEST=1`, run under
//! `run-exclusive` + `guarded.sh`); it starts a real Chromium for ~2 s.
//!
//! ```text
//! tools/art-runtime/run-exclusive.sh --task WVB -- tools/guard/guarded.sh --mem 4G --time 180 -- \
//!   env RAYDO_WEBVIEW_TEST=1 CARGO_TARGET_DIR=$PWD/.cache/wvb-target \
//!   cargo test -p raydo-webview --test engine_bare -- --nocapture --test-threads=1
//! ```

use std::process::Command;
use std::time::{Duration, Instant};

use raydo_webview::cdp::{CdpClient, CdpError, QueueItem};
use raydo_webview::engine::EngineCache;
use raydo_webview::sandbox::engine_args;
use raydo_webview::sandbox::ProfileDir;
use serde_json::{json, Value};

const ENGINE_TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn event_method(event: &Value) -> &str {
    event.get("method").and_then(Value::as_str).unwrap_or("")
}

fn lifecycle_load(event: &Value) -> Option<(&str, &str)> {
    if event_method(event) != "Page.lifecycleEvent" {
        return None;
    }
    if event.pointer("/params/name").and_then(Value::as_str) != Some("load") {
        return None;
    }
    Some((
        event
            .pointer("/params/frameId")
            .and_then(Value::as_str)
            .unwrap_or(""),
        event
            .pointer("/params/loaderId")
            .and_then(Value::as_str)
            .unwrap_or(""),
    ))
}

fn lifecycle_name(event: &Value) -> Option<(&str, &str, &str)> {
    if event_method(event) != "Page.lifecycleEvent" {
        return None;
    }
    Some((
        event
            .pointer("/params/frameId")
            .and_then(Value::as_str)
            .unwrap_or(""),
        event
            .pointer("/params/loaderId")
            .and_then(Value::as_str)
            .unwrap_or(""),
        event
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or(""),
    ))
}

fn default_context_id(event: &Value, frame_id: &str) -> Option<i64> {
    if event_method(event) != "Runtime.executionContextCreated" {
        return None;
    }
    let context = event.pointer("/params/context")?;
    if context.pointer("/auxData/frameId").and_then(Value::as_str) != Some(frame_id) {
        return None;
    }
    if context.pointer("/auxData/isDefault").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    context.get("id").and_then(Value::as_i64)
}

fn eval_document(cdp: &CdpClient, session: &str, context_id: i64) -> Result<Value, CdpError> {
    cdp.call(
        "Runtime.evaluate",
        json!({
            "expression": "({u: location.href, t: document.title})",
            "contextId": context_id,
            "returnByValue": true,
        }),
        Some(session),
        ENGINE_TEST_TIMEOUT,
    )
}

fn enable_domains(cdp: &CdpClient, session: &str) {
    for (method, params) in [
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
    ] {
        cdp.call(method, params, Some(session), ENGINE_TEST_TIMEOUT)
            .unwrap_or_else(|e| panic!("{method} on {session}: {e}"));
    }
}

fn pop_event(queue: &raydo_webview::cdp::EventQueue, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match queue.pop_item(left) {
            Some(QueueItem::Event(event)) => return Some(event),
            Some(QueueItem::Ordered(reply)) => {
                reply.deliver();
                return Some(json!({"method": "__ordered_reply_delivered__"}));
            }
            Some(QueueItem::Fence(_)) => {}
            None => return None,
        }
        if deadline <= Instant::now() {
            return None;
        }
    }
}

fn drain_setup(queue: &raydo_webview::cdp::EventQueue) -> (Vec<Value>, String, Option<i64>) {
    let mut events = Vec::new();
    let deadline = Instant::now() + ENGINE_TEST_TIMEOUT;
    let mut setup_loader: Option<String> = None;
    let mut saw_load = false;
    let mut saw_idle = false;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(event) = pop_event(queue, left.min(Duration::from_millis(200))) else {
            if saw_load && saw_idle {
                break;
            }
            continue;
        };
        if let Some((_, loader, name)) = lifecycle_name(&event) {
            if name == "load" && !loader.is_empty() {
                setup_loader.get_or_insert_with(|| loader.to_string());
                if setup_loader.as_deref() == Some(loader) {
                    saw_load = true;
                }
            }
            if name == "networkIdle"
                && setup_loader.as_deref() == Some(loader)
                && !loader.is_empty()
            {
                saw_idle = true;
            }
        }
        events.push(event);
        if saw_load && saw_idle {
            break;
        }
    }
    let loader = setup_loader.expect("setup document emitted a lifecycle load");
    let frame = events
        .iter()
        .find_map(|event| {
            let (frame, id) = lifecycle_load(event)?;
            (id == loader).then_some(frame)
        })
        .expect("setup load event for setup loader");
    let context = events
        .iter()
        .find_map(|event| default_context_id(event, frame));
    (events, loader, context)
}

fn navigate_ordered(
    cdp: &CdpClient,
    session: &str,
    queue: &raydo_webview::cdp::EventQueue,
    url: &str,
) -> (Value, Vec<Value>, Option<i64>) {
    let pending = cdp
        .send_ordered("Page.navigate", json!({"url": url}), Some(session))
        .expect("send ordered navigate");
    let command_id = pending.id;
    let deadline = Instant::now() + ENGINE_TEST_TIMEOUT;
    let mut events = Vec::new();
    let mut reply: Option<Value> = None;
    let mut fence_seen = false;
    let matches_main_load = |events: &[Value], reply: &Value| {
        let frame_id = reply["frameId"].as_str().unwrap_or("");
        let loader_id = reply["loaderId"].as_str().unwrap_or("");
        events.iter().any(|event| {
            lifecycle_load(event).is_some_and(|(frame, loader)| {
                frame == frame_id && loader == loader_id
            })
        })
    };
    loop {
        if reply
            .as_ref()
            .is_some_and(|reply| matches_main_load(&events, reply))
        {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            panic!(
                "navigation to {url} did not produce a matching lifecycle load; reply={reply:?} events={events:?}"
            );
        }
        match queue.pop_item(left) {
            Some(QueueItem::Fence(fence)) => {
                assert_eq!(fence.id, command_id);
                assert_eq!(fence.command, "Page.navigate");
                fence_seen = true;
            }
            Some(QueueItem::Ordered(ordered)) => {
                assert_eq!(ordered.id, command_id);
                assert_eq!(ordered.command, "Page.navigate");
                ordered.deliver();
                let value = pending
                    .try_wait()
                    .expect("delivered reply is ready")
                    .expect("navigate reply ok");
                reply = Some(value);
            }
            Some(QueueItem::Event(event)) => events.push(event),
            None => panic!("navigation queue closed before matching load"),
        }
    }
    assert!(fence_seen, "ordered navigation queued its dispatch fence");
    let reply = reply.expect("navigate reply");
    let frame_id = reply["frameId"].as_str().unwrap_or("");
    let main_context = events
        .iter()
        .find_map(|event| default_context_id(event, frame_id));
    (reply, events, main_context)
}

fn assert_target_identity(
    cdp: &CdpClient,
    session: &str,
    queue: &raydo_webview::cdp::EventQueue,
    setup_loader: &str,
    setup_context: Option<i64>,
    label: &str,
) {
    let page_url = format!(
        "data:text/html,<title>{label} Title</title><h1>{label}</h1><iframe src='data:text/html,<title>{label} Child</title><p>child</p>'></iframe>"
    );
    let (reply, events, nav_context) = navigate_ordered(cdp, session, queue, &page_url);
    let main_frame = reply["frameId"].as_str().expect("reply frameId").to_string();
    let loader = reply["loaderId"].as_str().expect("reply loaderId").to_string();
    assert!(!loader.is_empty());
    assert_ne!(loader, setup_loader);

    let matching_loads: Vec<&Value> = events
        .iter()
        .filter(|event| {
            lifecycle_load(event).is_some_and(|(frame, id)| frame == main_frame && id == loader)
        })
        .collect();
    assert_eq!(
        matching_loads.len(),
        1,
        "{label}: one main-frame lifecycle load for the navigate loader"
    );

    let committed = events.iter().any(|event| {
        event_method(event) == "Page.frameNavigated"
            && event.pointer("/params/frame/id").and_then(Value::as_str)
                == Some(main_frame.as_str())
            && event.pointer("/params/frame/loaderId").and_then(Value::as_str)
                == Some(loader.as_str())
            && event.pointer("/params/frame/parentId").is_none()
    });
    assert!(committed, "{label}: main-frame commit carries the reply loader");

    let started = events.iter().any(|event| {
        event_method(event) == "Page.frameStartedNavigating"
            && event.pointer("/params/frameId").and_then(Value::as_str)
                == Some(main_frame.as_str())
            && event.pointer("/params/loaderId").and_then(Value::as_str)
                == Some(loader.as_str())
            && event.pointer("/params/navigationType").and_then(Value::as_str)
                == Some("differentDocument")
    });
    assert!(started, "{label}: main-frame start carries the reply loader");

    assert!(
        !events
            .iter()
            .any(|event| lifecycle_load(event).is_some_and(|(_, id)| id == setup_loader)),
        "{label}: setup replay must not qualify as the navigation load"
    );

    let child_load = events
        .iter()
        .find_map(|event| {
            let (frame, id) = lifecycle_load(event)?;
            (frame != main_frame && !frame.is_empty() && !id.is_empty()).then_some((frame, id))
        })
        .expect("child frame lifecycle load");
    assert_ne!(child_load.1, loader);
    assert_ne!(child_load.0, main_frame);

    let main_context = nav_context.expect("new main-frame default execution context");
    assert_ne!(Some(main_context), setup_context);
    let child_context = events
        .iter()
        .find_map(|event| default_context_id(event, child_load.0))
        .expect("child default execution context");

    let main_value = eval_document(cdp, session, main_context)
        .expect("evaluate in main context")
        .pointer("/result/value")
        .cloned()
        .expect("main value");
    assert_eq!(main_value["t"], format!("{label} Title"));
    assert_eq!(main_value["u"], page_url);

    let child_value = eval_document(cdp, session, child_context)
        .expect("evaluate in child context")
        .pointer("/result/value")
        .cloned()
        .expect("child value");
    assert_eq!(child_value["t"], format!("{label} Child"));
    assert!(child_value["u"].as_str().unwrap_or("").contains("Child"));

    if let Some(old) = setup_context {
        assert!(
            eval_document(cdp, session, old).is_err(),
            "{label}: setup context must not answer for the new document"
        );
    }
}

#[test]
fn lifecycle_identity() {
    if raydo_test_support::require_prereq(
        std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1"),
        "lifecycle_identity",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let cache = EngineCache::default_cache();
    let bin = cache.ensure().expect("engine install");
    let profile_root = cache.root().join("run").join("bare-profiles-lifecycle");
    let profile = ProfileDir::create(&profile_root).expect("profile");
    let mut cmd = Command::new(&bin);
    cmd.args(engine_args(profile.path()));
    let cdp = CdpClient::spawn(cmd).expect("spawn engine");

    let fresh = cdp
        .call(
            "Target.createTarget",
            json!({"url": "about:blank"}),
            None,
            ENGINE_TEST_TIMEOUT,
        )
        .expect("create fresh target");
    let fresh_target = fresh["targetId"].as_str().expect("targetId").to_string();
    let fresh_attach = cdp
        .call(
            "Target.attachToTarget",
            json!({"targetId": fresh_target, "flatten": true}),
            None,
            ENGINE_TEST_TIMEOUT,
        )
        .expect("attach fresh target");
    let fresh_session = fresh_attach["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let fresh_queue = cdp.queue(&fresh_session);
    enable_domains(&cdp, &fresh_session);
    let (_, fresh_setup_loader, fresh_setup_context) = drain_setup(&fresh_queue);
    assert_target_identity(
        &cdp,
        &fresh_session,
        &fresh_queue,
        &fresh_setup_loader,
        fresh_setup_context,
        "Fresh",
    );

    let adopted = cdp
        .call(
            "Target.createTarget",
            json!({"url": "data:text/html,<title>Adopted Setup</title><p>setup</p>"}),
            None,
            ENGINE_TEST_TIMEOUT,
        )
        .expect("create adopted target");
    let adopted_target = adopted["targetId"].as_str().expect("targetId").to_string();
    let probe_attach = cdp
        .call(
            "Target.attachToTarget",
            json!({"targetId": adopted_target, "flatten": true}),
            None,
            ENGINE_TEST_TIMEOUT,
        )
        .expect("attach setup probe");
    let probe_session = probe_attach["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let probe_queue = cdp.queue(&probe_session);
    enable_domains(&cdp, &probe_session);
    let setup_deadline = Instant::now() + ENGINE_TEST_TIMEOUT;
    loop {
        let left = setup_deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            panic!("adopted setup target never loaded");
        }
        if let Some(event) = pop_event(&probe_queue, left.min(Duration::from_millis(200))) {
            if lifecycle_load(&event).is_some() {
                break;
            }
        }
    }
    cdp.call(
        "Target.detachFromTarget",
        json!({"sessionId": probe_session}),
        None,
        ENGINE_TEST_TIMEOUT,
    )
    .expect("detach setup probe");

    let adopted_attach = cdp
        .call(
            "Target.attachToTarget",
            json!({"targetId": adopted_target, "flatten": true}),
            None,
            ENGINE_TEST_TIMEOUT,
        )
        .expect("adopt target");
    let adopted_session = adopted_attach["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let adopted_queue = cdp.queue(&adopted_session);
    enable_domains(&cdp, &adopted_session);
    let (adopted_setup_events, adopted_setup_loader, adopted_setup_context) =
        drain_setup(&adopted_queue);
    assert!(
        adopted_setup_events
            .iter()
            .any(|event| lifecycle_load(event).is_some()),
        "adopted target replays its setup lifecycle load"
    );
    assert_target_identity(
        &cdp,
        &adopted_session,
        &adopted_queue,
        &adopted_setup_loader,
        adopted_setup_context,
        "Adopted",
    );

    cdp.shutdown();
    let _ = std::fs::remove_dir_all(profile_root);
}

#[test]
fn engine_handshake_over_the_devtools_pipe() {
    if raydo_test_support::require_prereq(
        std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1"),
        "engine_handshake_over_the_devtools_pipe",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let cache = EngineCache::default_cache();
    let bin = cache.ensure().expect("engine install");
    let profile_root = cache.root().join("run").join("bare-profiles");
    let profile = ProfileDir::create(&profile_root).expect("profile");
    let mut cmd = Command::new(&bin);
    cmd.args(engine_args(profile.path()));
    let cdp = CdpClient::spawn(cmd).unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));
    let version = match cdp.call(
        "Browser.getVersion",
        json!({}),
        None,
        Duration::from_secs(30),
    ) {
        Ok(v) => v,
        Err(e) => panic!(
            "Browser.getVersion failed: {e}\nengine argv: {:?}\nengine stderr (tail):\n{}",
            cdp.argv,
            cdp.stderr_tail()
        ),
    };
    eprintln!("engine: {version}");
    assert!(
        version["product"]
            .as_str()
            .unwrap_or("")
            .starts_with("HeadlessChrome/"),
        "unexpected engine product: {version}"
    );
    assert_eq!(version["protocolVersion"], json!("1.3"));
    cdp.shutdown();
    let _ = std::fs::remove_dir_all(profile_root);
}

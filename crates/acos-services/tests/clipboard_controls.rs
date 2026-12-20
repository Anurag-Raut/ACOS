use std::sync::{Arc, Mutex, MutexGuard};

use acos_parcel::binder::BinderId;
use acos_services::clipboard::{self, ClipboardState, AGENT_SOURCE};
use acos_services::host::GUEST_BINDER_TAG;
use acos_services::module::{ModuleConfig, ModuleRegistry, Profile};
use acos_services::{ServiceError, ServiceHost};
use serde_json::{json, Value};

fn state_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn fresh() -> (ServiceHost, ModuleRegistry, Arc<Mutex<ClipboardState>>) {
    let state = Arc::new(Mutex::new(ClipboardState::new()));
    clipboard::install(Arc::clone(&state));
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    (host, registry, state)
}

#[test]
fn clipboard_controls_set_get_and_notify_listeners() {
    let _guard = state_lock();
    let (mut host, mut registry, state) = fresh();
    let listener = BinderId(GUEST_BINDER_TAG | 0x77);
    state.lock().unwrap().add_listener(Some(listener));

    let set = registry
        .control(
            &mut host,
            "core",
            "clipboard_set",
            &json!({"text": "from agent", "label": "agent-clip"}),
        )
        .expect("clipboard_set");
    assert_eq!(set["set"], true);
    assert_eq!(set["present"], true);
    assert_eq!(set["text"], "from agent");
    assert_eq!(set["label"], "agent-clip");
    assert_eq!(set["mime_types"], json!(["text/plain"]));
    assert_eq!(set["item_count"], 1);
    assert_eq!(set["has_text"], true);
    assert_eq!(set["has_uri"], false);
    assert_eq!(set["has_intent"], false);
    assert_eq!(set["html"], Value::Null);
    assert_eq!(set["uri"], Value::Null);
    assert_eq!(set["source"], AGENT_SOURCE);
    assert_eq!(set["listeners_notified"], 1);

    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, listener);
    assert_eq!(
        deliveries[0].interface,
        "android.content.IOnPrimaryClipChangedListener"
    );
    assert_eq!(deliveries[0].code, 1);
    assert_eq!(deliveries[0].method, "onPrimaryClipChanged");
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    assert_eq!(
        data.peek_interface_token().expect("token"),
        Some("android.content.IOnPrimaryClipChangedListener".to_string())
    );

    let stored = state.lock().unwrap().primary.clone().expect("stored clip");
    assert_eq!(stored.source, AGENT_SOURCE);
    let mut parcel = acos_parcel::Parcel::new();
    parcel.unmarshall(&stored.bytes);
    let shape = acos_services::parcelable::read_clip_shape(&mut parcel).expect("stored bytes");
    assert_eq!(shape.label, "agent-clip");
    assert_eq!(shape.text.as_deref(), Some("from agent"));
    assert_eq!(shape.mime_types, vec!["text/plain".to_string()]);
    assert_eq!(parcel.data_position(), stored.bytes.len());

    let got = registry
        .control(&mut host, "core", "clipboard_get", &json!(null))
        .expect("clipboard_get");
    assert_eq!(got["present"], true);
    assert_eq!(got["label"], "agent-clip");
    assert_eq!(got["mime_types"], json!(["text/plain"]));
    assert_eq!(got["item_count"], 1);
    assert_eq!(got["has_text"], true);
    assert_eq!(got["has_uri"], false);
    assert_eq!(got["has_intent"], false);
    assert_eq!(got["text"], "from agent");
    assert_eq!(got["html"], Value::Null);
    assert_eq!(got["uri"], Value::Null);
    assert_eq!(got["source"], AGENT_SOURCE);
    assert!(host.take_deliveries().is_empty());
}

#[test]
fn clipboard_controls_set_encodes_text_html_and_uri() {
    let _guard = state_lock();
    let (mut host, mut registry, _state) = fresh();
    let cases = [
        (
            json!({"html": "<b>hi</b>", "text": "hi", "label": "site"}),
            "site",
            "text/html",
            json!("hi"),
            json!("<b>hi</b>"),
            Value::Null,
            true,
            false,
        ),
        (
            json!({"html": "<i>only</i>"}),
            "",
            "text/html",
            Value::Null,
            json!("<i>only</i>"),
            Value::Null,
            false,
            false,
        ),
        (
            json!({"uri": "https://example.test/a"}),
            "",
            "text/uri-list",
            Value::Null,
            Value::Null,
            json!("https://example.test/a"),
            false,
            true,
        ),
    ];
    for (args, label, mime, text, html, uri, has_text, has_uri) in cases {
        let set = registry
            .control(&mut host, "core", "clipboard_set", &args)
            .expect("clipboard_set");
        assert_eq!(set["label"], label);
        assert_eq!(set["mime_types"], json!([mime]));
        assert_eq!(set["text"], text);
        assert_eq!(set["html"], html);
        assert_eq!(set["uri"], uri);
        assert_eq!(set["has_text"], has_text);
        assert_eq!(set["has_uri"], has_uri);
        assert_eq!(set["listeners_notified"], 0);

        let got = registry
            .control(&mut host, "core", "clipboard_get", &json!({}))
            .expect("clipboard_get");
        assert_eq!(got["present"], true);
        assert_eq!(got["mime_types"], json!([mime]));
        assert_eq!(got["text"], text);
        assert_eq!(got["html"], html);
        assert_eq!(got["uri"], uri);
        assert_eq!(got["has_text"], has_text);
        assert_eq!(got["has_uri"], has_uri);
        assert_eq!(got["source"], AGENT_SOURCE);
    }
}

#[test]
fn clipboard_controls_reject_invalid_arguments() {
    let _guard = state_lock();
    let (mut host, mut registry, state) = fresh();
    let bad = [
        Value::Null,
        json!("text"),
        json!({}),
        json!({"label": "only-label"}),
        json!({"text": ""}),
        json!({"html": ""}),
        json!({"uri": ""}),
        json!({"text": 5}),
        json!({"text": "ok", "extra": "no"}),
        json!({"text": "ok", "uri": "https://example.test/a"}),
        json!({"html": "<b>x</b>", "uri": "https://example.test/a"}),
    ];
    for args in bad {
        let error = registry
            .control(&mut host, "core", "clipboard_set", &args)
            .expect_err("invalid clipboard_set must be rejected");
        assert!(
            matches!(error, ServiceError::ModuleRejected { module: "core", .. }),
            "{args}: {error}"
        );
    }
    assert!(!state.lock().unwrap().has_primary_clip());
    assert!(host.take_deliveries().is_empty());

    registry
        .control(&mut host, "core", "clipboard_set", &json!({"text": "kept"}))
        .expect("clipboard_set");
    for (op, args) in [
        ("clipboard_get", json!({"text": "x"})),
        ("clipboard_clear", json!({"all": true})),
        ("clipboard_clear", json!([])),
    ] {
        let error = registry
            .control(&mut host, "core", op, &args)
            .expect_err("invalid argument shape must be rejected");
        assert!(
            matches!(error, ServiceError::ModuleRejected { module: "core", .. }),
            "{op} {args}: {error}"
        );
    }
    assert!(state.lock().unwrap().has_primary_clip());
    let error = registry
        .control(&mut host, "core", "clipboard_copy", &json!(null))
        .expect_err("unknown clipboard control must be rejected");
    assert!(matches!(
        error,
        ServiceError::ModuleRejected { module: "core", .. }
    ));
}

#[test]
fn clipboard_controls_clear_notifies_only_when_a_clip_existed() {
    let _guard = state_lock();
    let (mut host, mut registry, state) = fresh();
    let empty = registry
        .control(&mut host, "core", "clipboard_get", &json!(null))
        .expect("clipboard_get");
    assert_eq!(empty["present"], false);
    assert_eq!(empty["label"], Value::Null);
    assert_eq!(empty["mime_types"], json!([]));
    assert_eq!(empty["item_count"], 0);
    assert_eq!(empty["text"], Value::Null);
    assert_eq!(empty["html"], Value::Null);
    assert_eq!(empty["uri"], Value::Null);
    assert_eq!(empty["source"], Value::Null);

    let listener = BinderId(GUEST_BINDER_TAG | 0x78);
    state.lock().unwrap().add_listener(Some(listener));
    let cleared = registry
        .control(&mut host, "core", "clipboard_clear", &json!(null))
        .expect("clipboard_clear");
    assert_eq!(cleared["present"], false);
    assert_eq!(cleared["cleared"], false);
    assert_eq!(cleared["listeners_notified"], 0);
    assert!(host.take_deliveries().is_empty());

    registry
        .control(&mut host, "core", "clipboard_set", &json!({"text": "gone"}))
        .expect("clipboard_set");
    assert_eq!(host.take_deliveries().len(), 1);
    let cleared = registry
        .control(&mut host, "core", "clipboard_clear", &json!({}))
        .expect("clipboard_clear");
    assert_eq!(cleared["present"], false);
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["listeners_notified"], 1);
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, listener);
    assert!(!state.lock().unwrap().has_primary_clip());

    let cleared = registry
        .control(&mut host, "core", "clipboard_clear", &json!(null))
        .expect("clipboard_clear");
    assert_eq!(cleared["cleared"], false);
    assert_eq!(cleared["listeners_notified"], 0);
    assert!(host.take_deliveries().is_empty());
}

#[test]
fn clipboard_get_reports_the_clip_an_app_put_in_the_store() {
    let _guard = state_lock();
    let (mut host, mut registry, state) = fresh();
    state.lock().unwrap().set_primary_clip(
        vec![1, 2, 3, 4],
        clipboard::ClipFacts {
            label: "acos".to_string(),
            mime_types: vec!["text/plain".to_string()],
            item_count: 1,
            has_text: true,
            has_uri: false,
            has_intent: false,
            text: Some("proof-one".to_string()),
            html: None,
            uri: None,
            description_bytes: Vec::new(),
        },
        "dev.acos.fixtures.clipprobe".to_string(),
    );
    let got = registry
        .control(&mut host, "core", "clipboard_get", &json!(null))
        .expect("clipboard_get");
    assert_eq!(got["present"], true);
    assert_eq!(got["label"], "acos");
    assert_eq!(got["mime_types"], json!(["text/plain"]));
    assert_eq!(got["item_count"], 1);
    assert_eq!(got["has_text"], true);
    assert_eq!(got["text"], "proof-one");
    assert_eq!(got["html"], Value::Null);
    assert_eq!(got["uri"], Value::Null);
    assert_eq!(got["source"], "dev.acos.fixtures.clipprobe");
}

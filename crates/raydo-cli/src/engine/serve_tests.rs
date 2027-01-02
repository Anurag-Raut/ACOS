    use super::{
        display_override_arg, idle_kill_seconds_arg, keep_log_record, launch_intent_arg,
        log_level_rank, parse_assert_mode_and_expect, parse_extra_argument,
        validate_assert_settle,
    };
    use raydo_protocol::LogLevel;
    use serde_json::json;

    /// GL1/MPROC7: an absent key and an explicit JSON `null` both mean "not
    /// provided". A client that serialises `Option<u64>` as `null` (the `raydo
    /// launch` CLI did) must not be rejected, and `null` must never be read as
    /// `0` (which would disable the idle kill).
    #[test]
    fn idle_kill_seconds_treats_an_absent_or_null_field_as_not_provided() {
        assert_eq!(idle_kill_seconds_arg(&json!({})), Ok(None));
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": null})),
            Ok(None)
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 0})),
            Ok(Some(0))
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 30})),
            Ok(Some(30))
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 86_400})),
            Ok(Some(86_400))
        );
        // Out of range, a string, a float and a negative all name the value.
        for bad in [json!(86_401), json!("30"), json!(1.5), json!(-1)] {
            let err = idle_kill_seconds_arg(&json!({"idle_kill_seconds": bad}))
                .expect_err("must be rejected");
            assert_eq!(err, bad);
        }
    }

    /// FB6 (5): the default log view is `W` + the app's own package.
    #[test]
    fn default_log_view_drops_framework_info_but_keeps_app_lines_and_warnings() {
        let pkg = Some("dev.acos.fixtures.counter");
        // Framework `I` noise before the app ever spoke.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Info),
            "SoLoader",
            "libworklets.so found",
            5,
            None,
            pkg
        ));
        // The app's own `I` line names the package: kept in the default view.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Info),
            "RaydoCounter",
            "dev.acos.fixtures.counter: onCreate",
            5,
            None,
            pkg
        ));
        // A warning is agent-relevant even when it names nothing.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Warn),
            "ViewRootImpl",
            "sendUserActionEvent() returned",
            5,
            None,
            pkg
        ));
        // An error is kept.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Error),
            "AndroidRuntime",
            "FATAL EXCEPTION",
            5,
            None,
            pkg
        ));
        // `min_priority: "V"` (floor 2) or `all: true` keeps everything, package or not.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Verbose),
            "SoLoader",
            "noise",
            2,
            None,
            pkg
        ));
        // An explicit tag filter is a hard AND filter: nothing else survives it.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Error),
            "AndroidRuntime",
            "FATAL EXCEPTION",
            5,
            Some("acoscounter"),
            pkg
        ));
        // An explicit `tag` narrows but does not lift the priority floor: an
        // `I`-level record of that tag needs `min_priority: "V"` (floor 2) —
        // which is also what `all: true` selects.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Info),
            "RaydoCounter",
            "onCreate",
            5,
            Some("raydocounter"),
            pkg
        ));
        assert!(keep_log_record(
            log_level_rank(LogLevel::Info),
            "RaydoCounter",
            "onCreate",
            2,
            Some("raydocounter"),
            pkg
        ));
    }

    use super::*;

    use raydo_protocol::ui::Bounds;

    #[test]
    fn a_stale_launch_token_is_refused_as_session_replaced() {
        let refusal = |args: Value| {
            check_expected_launch_token("r", "s1", Trust::Trusted, "new", "raydo_service_ctl", &args)
        };
        assert!(refusal(json!({})).is_none());
        assert!(refusal(json!({"expected_launch_token": "new"})).is_none());
        let envelope = refusal(json!({"expected_launch_token": "old"})).expect("refused");
        let wire = serde_json::to_string(&envelope).expect("serialize");
        assert!(wire.contains("SESSION_REPLACED"), "{wire}");
    }
    fn node(id: &str, text: &str, children: Vec<UiNode>) -> UiNode {
        let mut node = UiNode::new("n0", "android.widget.TextView", Bounds::new(0, 0, 10, 10))
            .with_resource_id(id)
            .with_text(text);
        node.children = children;
        node
    }

    fn tree(nodes: Vec<UiNode>) -> UiTree {
        UiTree::new(
            raydo_protocol::FrameMeta::new(1, String::new(), "", 1080, 2400, 420, "", true),
            "dev.acos.fixtures.counter",
            nodes,
        )
    }

    /// REL3C: the launch/observe default is the compact screen, and the full
    /// tree is on disk under the session's artifacts directory.
    #[test]
    fn shaped_tree_defaults_to_the_compact_screen_and_writes_the_full_tree() {
        let mut nodes = Vec::new();
        for i in 0..80 {
            let mut node = node(&format!("row{i}"), &format!("settings row {i}"), Vec::new());
            node.bounds = Bounds::new(0, i * 40, 1080, i * 40 + 36);
            node.visible = true;
            nodes.push(node);
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/raydo-serve-reply-tests")
            .join(format!("{}-{}", std::process::id(), 1));
        let shaped = shaped_tree(&dir, &tree(nodes), 2000, &json!({}));
        assert_eq!(shaped.node_count, 80);
        assert!(!shaped.truncated);
        assert!(shaped.complete);
        assert_eq!(shaped.truncated_by, None);
        assert_eq!(shaped.view["compact"], true);
        assert_eq!(shaped.view["nodes"].as_array().unwrap().len(), 40);
        assert_eq!(shaped.view["next_cursor"], 40);
        let path = shaped.tree_path.expect("full tree path");
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 80);
        // The explicit `full` argument restores the old inline tree when it
        // fits the reply cap.
        let full = shaped_tree(
            &dir,
            &tree(vec![node("row0", "settings row 0", Vec::new())]),
            2000,
            &json!({"full": true}),
        );
        assert!(
            full.view.get("compact").is_none(),
            "full mode must not compact"
        );
        assert_eq!(full.view["complete"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB1: the live channel's selector precedence, field by field.
    #[test]
    fn live_selectors_prefer_id_then_content_desc_then_text() {
        let (selector, describe) = args_selector(&json!({
            "id": "search", "content_desc": "Search the dictionary", "text": "kayou"
        }))
        .unwrap()
        .expect("a selector");
        assert_eq!(selector.id.as_deref(), Some("search"));
        assert_eq!(describe, json!({"id": "search"}));

        let (selector, describe) =
            args_selector(&json!({"content_desc": "Search the dictionary", "text": "x"}))
                .unwrap()
                .expect("a selector");
        assert!(selector.id.is_none() && selector.text.is_none());
        assert_eq!(
            selector.content_desc.and_then(|t| t.exact).as_deref(),
            Some("Search the dictionary")
        );
        assert_eq!(
            describe,
            json!({"content_desc": "Search the dictionary"})
        );

        let (selector, describe) =
            args_selector(&json!({"text": "kayou", "index": 1})).unwrap().expect("a selector");
        assert_eq!(
            selector.text.and_then(|t| t.exact).as_deref(),
            Some("kayou")
        );
        assert_eq!(selector.index, Some(1), "index is ANDed with the field");
        assert_eq!(describe, json!({"text": "kayou", "index": 1}));

        let (selector, describe) = args_selector(&json!({
            "text": "Continue", "bounds": "[0,60][100,120]"
        }))
        .unwrap()
        .expect("a selector");
        assert_eq!(
            selector.bounds,
            Some(raydo_protocol::ui::Bounds::new(0, 60, 100, 120))
        );
        assert_eq!(
            describe,
            json!({"text": "Continue", "bounds": "[0,60][100,120]"})
        );

        let (selector, describe) = args_selector(&json!({"bounds": "[0,60][100,120]"}))
            .unwrap()
            .expect("bounds alone is a selector");
        assert_eq!(
            selector.bounds,
            Some(raydo_protocol::ui::Bounds::new(0, 60, 100, 120))
        );
        assert_eq!(describe, json!({"bounds": "[0,60][100,120]"}));

        let (selector, _) = args_selector(&json!({
            "bounds": "[0,60][100,120]", "index": 1
        }))
        .unwrap()
        .expect("bounds and index alone are a selector");
        assert_eq!(selector.index, Some(1));

        assert!(args_selector(&json!({"x": 10, "y": 20})).unwrap().is_none());
        assert!(args_selector(&json!({"bounds": "not-bounds"})).is_err());
        assert!(args_selector(&json!({"bounds": "[1,2,3][4,5]", "index": -1})).is_err());
        assert!(args_selector(&json!({"bounds": "[1,2][3,4]", "index": "one"})).is_err());
    }

    /// FB1: two visible nodes with the same label are refused with both
    /// candidates in `details`, for input and for assertions.
    #[test]
    fn several_live_matches_are_refused_with_their_candidates() {
        let a = node("continue-a", "Continue", vec![]);
        let b = node("continue-b", "Continue", vec![]);
        let both = tree(vec![a, b]);
        let selector = Selector::by_text("Continue");
        let describe = json!({"text": "Continue"});

        let error = resolve_assert_node(&both, &selector, &describe)
            .expect_err("two matches must not resolve silently");
        match error {
            BackendError::Protocol {
                code,
                details,
                hint,
                ..
            } => {
                assert_eq!(code, ErrorCode::AmbiguousSelector);
                let details = details.expect("structured candidates");
                assert_eq!(details["count"], json!(2));
                let candidates = details["candidates"].as_array().expect("candidates");
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0]["resource_id"], json!("continue-a"));
                assert_eq!(candidates[1]["resource_id"], json!("continue-b"));
                assert_eq!(candidates[0]["text"], json!("Continue"));
                assert!(candidates[0]["bounds"].as_str().unwrap().contains("]["));
                assert!(hint.unwrap_or_default().contains("index"));
            }
            other => panic!("expected a structured ambiguous-selector error, got {other:?}"),
        }

        // One match still resolves; `index` picks explicitly.
        let single = tree(vec![node("only", "Continue", vec![])]);
        assert!(resolve_assert_node(&single, &selector, &describe).is_ok());
    }

    /// FB1: the reply's target is the node that received the input, as the tree
    /// shows it; the echo is masked only for a focused password node, or when
    /// the target is unknown, or when the caller forces it.
    fn typing_node(id: &str, focused: bool, password: bool) -> UiNode {
        let mut node = UiNode::new(id, "android.widget.EditText", Bounds::new(0, 0, 10, 10))
            .with_password(password)
            .with_focused(focused);
        node.window = "main".to_string();
        node
    }

    #[test]
    fn focused_search_field_is_echoed_and_named_as_the_target() {
        // RefApp's case: the search field holds focus; an unfocused credential
        // field sits on the same screen. The reply names the search field and
        // echoes the text -- never the credential field.
        let search = typing_node("search", true, false);
        let token = typing_node("token", false, true);
        let screen = tree(vec![search, token]);
        let decision = echo_decision(&screen, false);
        assert!(
            decision.mask_reason.is_none(),
            "a focused non-password field echoes"
        );
        let target = input_target("kayou", &decision);
        assert_eq!(target["text"], json!("kayou"));
        assert!(target.get("text_masked").is_none());
        assert_eq!(target["node"]["id"], json!("search"));
        assert_eq!(target["node"]["password"], json!(false));
    }

    #[test]
    fn focused_password_field_is_masked_and_its_text_withheld() {
        let secret = typing_node("pw", true, true);
        let screen = tree(vec![secret]);
        let decision = echo_decision(&screen, false);
        assert!(decision.mask_reason.is_some());
        let target = input_target("s3cret", &decision);
        assert_eq!(target["text"], json!("*"));
        assert_eq!(target["text_masked"], json!(true));
        assert_eq!(target["chars"], json!(6));
        assert_eq!(target["node"]["id"], json!("pw"));
        assert_eq!(
            target["node"]["text"],
            Value::Null,
            "password text is withheld"
        );
        assert!(!target.to_string().contains("s3cret"));
    }

    #[test]
    fn unknown_target_is_masked_and_names_no_node() {
        // No focused node at all: even a single password field elsewhere is not
        // substituted as the target; the reply withholds the text with the
        // reason "target unknown" and claims no node.
        let lone_password = typing_node("pw", false, true);
        let tree_with_password = tree(vec![lone_password]);
        let decision = echo_decision(&tree_with_password, false);
        let target = input_target("kayou", &decision);
        assert_eq!(target["text_masked"], json!(true));
        assert!(target["reason"]
            .as_str()
            .unwrap()
            .starts_with("target unknown"));
        assert_eq!(target["node"], Value::Null, "no node is claimed");
        assert!(!target.to_string().contains("kayou"));

        let plain_unfocused = typing_node("plain", false, false);
        let plain_tree = tree(vec![plain_unfocused]);
        let decision = echo_decision(&plain_tree, false);
        assert!(
            decision.mask_reason.is_some(),
            "unknown target is masked by default"
        );
    }

    #[test]
    fn mask_true_forces_masking_on_a_focused_plain_field() {
        let search = typing_node("search", true, false);
        let screen = tree(vec![search]);
        let decision = echo_decision(&screen, true);
        let target = input_target("abc", &decision);
        assert_eq!(target["text_masked"], json!(true));
        assert!(target["reason"].as_str().unwrap().starts_with("requested"));
        assert_eq!(target["node"]["id"], json!("search"));
        assert!(mask_requested(&json!({"mask": true})).unwrap());
        assert!(!mask_requested(&json!({"text": "x"})).unwrap());
        assert!(mask_requested(&json!({"mask": "yes"})).is_err());
    }

    #[test]
    fn engine_argument_is_explicit_and_unknown_engines_are_refused() {
        assert_eq!(parse_engine_arg(&json!({})).unwrap(), None);
        assert_eq!(
            parse_engine_arg(&json!({"engine": "art"})).unwrap(),
            Some(Engine::Art)
        );
        assert_eq!(
            parse_engine_arg(&json!({"engine": "rust-vm"})).unwrap(),
            Some(Engine::RustVm)
        );
        let err = parse_engine_arg(&json!({"engine": "artx"})).unwrap_err();
        assert!(err.contains("unknown engine"), "{err}");
        assert!(err.contains("no silent fallback") || err.contains("No silent fallback"));
        assert!(parse_engine_arg(&json!({"engine": 7})).is_err());
        assert_eq!(parse_engine_flag("art").unwrap(), Engine::Art);
        assert_eq!(parse_engine_flag("rust-vm").unwrap(), Engine::RustVm);
        assert!(parse_engine_flag("native").is_err());
    }

    #[test]
    fn tree_json_full_serializes_every_node_and_keeps_guest_truncation() {
        let child = node("count", "1", vec![]);
        let root = node("", "", vec![child]);
        let mut guest_truncated = tree(vec![root]);
        guest_truncated.truncated = true;
        let value = tree_json_full(&guest_truncated);
        assert_eq!(value["truncated"], json!(true));
        assert_eq!(value["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(
            value["nodes"][0]["children"].as_array().unwrap().len(),
            1
        );
        let complete = tree_json_full(&tree(vec![node("inc", "0", vec![])]));
        assert_eq!(complete["truncated"], json!(false));
        assert_eq!(complete["nodes"][0]["resource_id"], json!("inc"));
        assert_eq!(complete["nodes"][0]["bounds"], json!("[0,0][10,10]"));
        assert!(complete["nodes"][0]["children"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn tree_json_full_emits_virtual_only_when_true_and_full_compact_keep_it() {
        let mut page = node("page", "Page text", vec![]);
        page.r#virtual = true;
        let native = node("native", "Native text", vec![]);
        let value = tree_json_full(&tree(vec![page, native]));
        assert_eq!(value["nodes"][0]["virtual"], json!(true));
        assert!(value["nodes"][1].get("virtual").is_none());
        let compact = raydo_protocol::reply::compact_nodes(&value);
        assert_eq!(compact[0]["virtual"], json!(true));
        assert!(compact[1].get("virtual").is_none());
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/raydo-serve-reply-tests")
            .join(format!("{}-virtual", std::process::id()));
        let full = shaped_tree(&dir, &tree(vec![
            {
                let mut page = node("page", "Page text", vec![]);
                page.r#virtual = true;
                page
            },
            node("native", "Native text", vec![]),
        ]), 2000, &json!({"full": true}));
        assert_eq!(full.view["nodes"][0]["virtual"], json!(true));
        assert!(full.view["nodes"][1].get("virtual").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_json_full_emits_webview_only_when_true_and_compact_keeps_it() {
        let mut host = node("host", "Host", vec![]);
        host.webview = true;
        let plain = node("plain", "Plain", vec![]);
        let value = tree_json_full(&tree(vec![host, plain]));
        assert_eq!(value["nodes"][0]["webview"], json!(true));
        assert!(value["nodes"][1].get("webview").is_none());
        let compact = raydo_protocol::reply::compact_nodes(&value);
        assert_eq!(compact[0]["webview"], json!(true));
        assert!(compact[1].get("webview").is_none());
    }

    /// FB3: `diff:false` must be the pre-FB3 reply, byte for byte; the diff is
    /// only ever an *added* key after the existing ones. REL3E adds `handled`
    /// and `handled_evidence`, and the byte-exact expectation carries them.
    #[test]
    fn fb3_diff_false_reply_is_byte_identical_and_changes_are_appended() {
        let base = input_reply(
            "tap",
            true,
            true,
            Some(true),
            handled_evidence(&None),
            json!([{"seq": 3, "handled": true, "latency_us": 1200}]),
            json!({"id": "inc"}),
            Some(json!({"mode": "strict", "settled": true})),
        );
        let expected = concat!(
            "{\"accepted\":true,\"acks\":[{\"handled\":true,\"latency_us\":1200,\"seq\":3}],",
            "\"action\":\"tap\",\"handled\":true,",
            "\"handled_evidence\":{\"acked\":0,\"published\":0,\"source\":\"none\"},",
            "\"input_evidence\":\"`handled` is the app window's own ",
            "finishInputEvent(handled) answer (guest-asserted, one ack per InputMessage); ",
            "state_changed is the host's own strict pixel+tree comparison in strict mode, the ",
            "content-signature comparison in content mode (icons/geometry animation excluded), ",
            "and the guest's tree-change verdict in fast mode (a fast frame may be mid-animation)\",",
            "\"settle\":{\"mode\":\"strict\",\"settled\":true},\"state_changed\":true,",
            "\"target\":{\"id\":\"inc\"}}"
        );
        assert_eq!(serde_json::to_string(&base).unwrap(), expected);
        // The diff path only adds one key: strip it and the reply is the same
        // object, byte for byte.
        let mut with_changes = base.clone();
        with_changes["changes"] = json!({"baseline": "none"});
        let serialized = serde_json::to_string(&with_changes).unwrap();
        assert!(
            serialized.contains("\"changes\":{\"baseline\":\"none\"}"),
            "the changes block must be present: {serialized}"
        );
        let mut round_tripped: Value = serde_json::from_str(&serialized).unwrap();
        round_tripped
            .as_object_mut()
            .unwrap()
            .remove("changes")
            .expect("the diff is the only added key");
        assert_eq!(
            serde_json::to_string(&round_tripped).unwrap(),
            expected,
            "removing `changes` must give back the pre-FB3 reply exactly"
        );
    }

    /// REL3E: a tap reply answers "did the app handle it", and the target block
    /// names what the point hit plus the clickable node to tap instead.
    #[test]
    fn rel3e_tap_target_names_the_hit_and_the_clickable_sibling() {
        // The RefApp settings row: a non-clickable label whose clickable switch
        // sits beside it, inside a row that is not clickable either.
        let mut label = UiNode::new(
            "n1",
            "android.widget.TextView",
            Bounds::new(40, 300, 460, 360),
        )
        .with_resource_id("title")
        .with_text("Floating button");
        label.window = "main".into();
        let mut switch = UiNode::new(
            "n2",
            "android.widget.Switch",
            Bounds::new(900, 300, 1040, 360),
        )
        .with_resource_id("toggle")
        .with_text("Floating button");
        switch.clickable = true;
        switch.checked = false;
        switch.window = "main".into();
        let mut row = UiNode::new(
            "n0",
            "android.widget.LinearLayout",
            Bounds::new(0, 296, 1080, 364),
        );
        row.window = "main".into();
        row.children = vec![label, switch];
        let screen = tree(vec![row]);

        let target = raydo_protocol::ui::tap_target_json(
            Some(&json!({"text": "Floating button"})),
            None,
            Some(&screen),
            250,
            330,
        );
        assert_eq!(target["selector"], json!({"text": "Floating button"}));
        assert_eq!(target["point"], json!({"x": 250, "y": 330}));
        assert_eq!(target["hit"]["method"], json!("tree-geometry"));
        assert_eq!(target["hit"]["node"]["resource_id"], json!("title"));
        assert_eq!(
            target["hit"]["node"]["class"],
            json!("android.widget.TextView")
        );
        assert_eq!(target["hit"]["node"]["bounds"], json!("[40,300][460,360]"));
        assert_eq!(target["hit"]["clickable"], json!(false));
        assert_eq!(
            target["hit"]["consumer"],
            Value::Null,
            "no ancestor is clickable"
        );
        assert_eq!(target["hit"]["suggest"]["resource_id"], json!("toggle"));
        assert_eq!(target["hit"]["suggest"]["clickable"], json!(true));

        let hint =
            raydo_protocol::ui::handling_hint(Some(&target), Some(false), false).expect("a hint");
        assert!(hint.contains("nothing tappable there"), "{hint}");
        assert!(hint.contains("Floating button"), "{hint}");
        assert!(hint.contains("android.widget.Switch"), "{hint}");
        assert!(hint.contains("nearest clickable"), "{hint}");
        assert!(hint.contains("finishInputEvent(handled) = false"), "{hint}");
    }

    /// REL3E: a hit on a clickable control needs no suggestion, and a handled
    /// input with no visible change explains itself.
    #[test]
    fn rel3e_handled_true_with_or_without_a_change() {
        let mut button = UiNode::new("n1", "android.widget.Button", Bounds::new(0, 0, 100, 60))
            .with_resource_id("inc")
            .with_text("Increment");
        button.clickable = true;
        let screen = tree(vec![button]);
        let target = raydo_protocol::ui::tap_target_json(None, None, Some(&screen), 50, 30);
        assert_eq!(target["hit"]["node"]["resource_id"], json!("inc"));
        assert_eq!(target["hit"]["clickable"], json!(true));
        assert_eq!(target["hit"]["consumer"]["resource_id"], json!("inc"));
        assert_eq!(target["hit"]["suggest"], Value::Null);
        assert_eq!(
            raydo_protocol::ui::handling_hint(Some(&target), Some(true), true),
            None
        );
        let hint =
            raydo_protocol::ui::handling_hint(Some(&target), Some(true), false).expect("a hint");
        assert!(hint.contains("consumed the input"), "{hint}");
        assert!(hint.contains("no change"), "{hint}");
    }

    /// REL3E: a missing ack is "unknown", never "not handled"; a point with no
    /// node and no tree is described as such.
    #[test]
    fn rel3e_unknown_handling_is_reported_as_unknown() {
        let hint = raydo_protocol::ui::handling_hint(None, None, false).expect("a hint");
        assert!(hint.contains("unknown"), "{hint}");
        assert!(!hint.contains("did NOT consume"), "{hint}");

        let empty = tree(vec![UiNode::new(
            "n0",
            "android.view.View",
            Bounds::new(0, 0, 10, 10),
        )]);
        let target = raydo_protocol::ui::tap_target_json(None, None, Some(&empty), 5, 5);
        assert_eq!(target["hit"]["node"]["class"], json!("android.view.View"));
        let hint =
            raydo_protocol::ui::handling_hint(Some(&target), Some(false), false).expect("a hint");
        assert!(hint.contains("nothing tappable there"), "{hint}");
        assert!(hint.contains("no clickable node"), "{hint}");

        let no_tree = raydo_protocol::ui::tap_target_json(None, None, None, 5, 5);
        assert_eq!(no_tree["hit"]["node"], Value::Null);
        assert_eq!(no_tree["hit"]["clickable"], Value::Null);
        assert!(no_tree["hit"]["note"]
            .as_str()
            .unwrap()
            .contains("no bound tree"));
        let hint =
            raydo_protocol::ui::handling_hint(Some(&no_tree), Some(false), false).expect("a hint");
        assert!(hint.contains("no node there"), "{hint}");
    }

    /// REL3E: `target` for a resolved tap carries the node's input fields, and
    /// the delivery evidence counts published vs acked events.
    #[test]
    fn rel3e_reply_carries_handled_and_evidence() {
        let mut button = UiNode::new("n1", "android.widget.Button", Bounds::new(0, 0, 100, 60))
            .with_resource_id("inc")
            .with_text("Increment");
        button.clickable = true;
        button.focused = true;
        button.enabled = false;
        let target = raydo_protocol::ui::tap_target_json(
            Some(&json!({"id": "inc"})),
            Some(&button),
            None,
            50,
            30,
        );
        let node = &target["node"];
        assert_eq!(node["id"], json!("n1"));
        assert_eq!(node["class"], json!("android.widget.Button"));
        assert_eq!(node["text"], json!("Increment"));
        assert_eq!(node["content_desc"], json!(""));
        assert_eq!(node["bounds"], json!("[0,0][100,60]"));
        assert_eq!(node["clickable"], json!(true));
        assert_eq!(node["enabled"], json!(false));
        assert_eq!(node["focused"], json!(true));

        let evidence = handled_evidence(&None);
        assert_eq!(evidence["source"], json!("none"));
        assert_eq!(evidence["published"], json!(0));
        assert_eq!(evidence["acked"], json!(0));
    }

    #[test]
    fn diff_defaults_to_the_bounded_summary_and_rejects_unknown_modes() {
        assert_eq!(diff_mode(&json!({})).unwrap(), DiffMode::Summary);
        assert_eq!(diff_mode(&json!({"diff": true})).unwrap(), DiffMode::Full);
        assert_eq!(diff_mode(&json!({"diff": "full"})).unwrap(), DiffMode::Full);
        assert_eq!(
            diff_mode(&json!({"diff": "summary"})).unwrap(),
            DiffMode::Summary
        );
        assert_eq!(diff_mode(&json!({"diff": false})).unwrap(), DiffMode::None);
        let err = diff_mode(&json!({"diff": "no"})).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(
            err.to_string().contains("`diff` must be a boolean"),
            "{err}"
        );
    }

    #[test]
    fn verbose_and_include_frame_reject_non_booleans() {
        assert!(!verbose_requested(&json!({})).unwrap());
        assert!(verbose_requested(&json!({"verbose": true})).unwrap());
        assert!(verbose_requested(&json!({"verbose": "yes"})).is_err());
        assert!(include_frame_requested(&json!({})).unwrap());
        assert!(!include_frame_requested(&json!({"include_frame": false})).unwrap());
        assert!(include_frame_requested(&json!({"include_frame": "no"})).is_err());
    }

    #[test]
    fn a_module_that_could_not_attach_stays_in_the_launch_reply_with_its_reason() {
        let (rows, off) = attached_modules(&[
            json!({"id": "core", "profile": "real", "state": "attached"}),
            json!({"id": "network", "profile": "off", "state": "off", "auto": "wanted; skipped: no pasta"}),
            json!({"id": "webview", "profile": "off", "state": "off", "auto": null}),
        ]);
        assert_eq!(off, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["profile"], json!("off"));
        assert_eq!(rows[1]["auto"], json!("wanted; skipped: no pasta"));
    }

    #[test]
    fn lean_launch_lists_attached_modules_only_and_drops_verbose_blocks() {
        let modules = vec![
            json!({"id": "core", "profile": "real", "state": "attached", "fidelity": "real",
                   "reason": "x".repeat(400)}),
            json!({"id": "network", "profile": "real", "state": "attached"}),
            json!({"id": "system.permissions", "profile": "real", "state": "attached",
                   "auto": "manifest declares android.permission.CAMERA"}),
            json!({"id": "hw.camera", "profile": "off", "state": "off"}),
        ];
        let (attached, off) = attached_modules(&modules);
        assert_eq!(attached.len(), 3);
        assert_eq!(off, 1);
        assert_eq!(attached[0], json!({"id": "core", "profile": "real"}));
        assert_eq!(
            attached[2],
            json!({"id": "system.permissions", "profile": "real",
                   "auto": "manifest declares android.permission.CAMERA"})
        );

        let mut result = json!({
            "modules": modules,
            "settle": {"mode": "strict", "settled": true, "bound": "strict-event",
                       "ack_ms": 2, "first_change_ms": 120, "meaning": "x".repeat(300)},
            "timing": {"total_ms": 12, "note": "x".repeat(100), "input": {"ack_ms": 2}},
            "first_frame": {"traversals": 1, "waited_ms": 4, "settled": true,
                            "bound": "strict-event", "nodes": 4, "placeholder": false,
                            "placeholder_suspect": false, "frame_seq": 1,
                            "frame_number": 1, "frames_advanced": false,
                            "pixels_changed": true, "window_ms": 4},
            "provenance": {"apk": {"path": "/x.apk", "sha256": "ab".repeat(32),
                                   "sha256_12": "abababababab", "size_bytes": 10},
                           "engine": "art", "fidelity": "art-reference", "warnings": []},
            "boot_image": {"boot_image": "x".repeat(200)},
            "display": {"requested": null, "effective": {"width": 1080}},
        });
        lean_launch_result(&mut result, false);
        assert!(result.get("display").is_none());
        assert_eq!(result["modules"].as_array().unwrap().len(), 3);
        assert_eq!(result["modules_off"], json!(1));
        assert_eq!(result["modules_total"], json!(4));
        assert!(result.get("boot_image").is_none());
        assert!(result["settle"].get("meaning").is_none());
        assert!(result["timing"].get("input").is_none());
        assert!(result["first_frame"].get("window_ms").is_none());
        assert_eq!(
            result["provenance"]["apk"]["sha256_12"],
            json!("abababababab")
        );
        assert!(result["provenance"]["apk"].get("sha256").is_none());

        let mut requested = json!({"modules": modules,
            "settle": {"settled": true}, "display": {"requested": {"width": 720}}});
        lean_launch_result(&mut requested, false);
        assert_eq!(requested["display"]["requested"]["width"], json!(720));

        let mut verbose_result = json!({"modules": modules, "boot_image": {"x": 1}});
        lean_launch_result(&mut verbose_result, true);
        assert_eq!(verbose_result["modules"].as_array().unwrap().len(), 4);
        assert!(verbose_result.get("boot_image").is_some());
    }

    #[test]
    fn lean_art_result_compacts_target_settle_and_timing() {
        let mut result = json!({
            "target": {
                "selector": {"id": "inc"},
                "node": {"id": "n1", "resource_id": "inc", "class": "Button", "text": "Increment",
                         "content_desc": "", "bounds": "[0,0][10,10]", "clickable": true,
                         "enabled": true, "focused": false, "password": false,
                         "scrollable": false, "visible_bounds": "[0,0][10,10]", "window": "main"},
                "point": {"x": 5, "y": 5},
                "hit": {"method": "tree-geometry",
                        "node": {"id": "n1", "resource_id": "inc", "class": "Button",
                                 "text": "Increment", "content_desc": "", "bounds": "[0,0][10,10]",
                                 "clickable": true, "enabled": true, "focused": false,
                                 "password": false, "scrollable": false,
                                 "visible_bounds": "[0,0][10,10]", "window": "main"},
                        "clickable": true, "consumer": null, "suggest": null}
            },
            "settle": {"mode": "strict", "settled": true, "bound": "strict-event",
                       "ack_ms": 2, "first_change_ms": 120, "meaning": "x".repeat(300)},
            "timing": {"total_ms": 12, "note": "x", "input": {"ack_ms": 2}},
        });
        lean_art_result(&mut result, "raydo_tap", false);
        assert_eq!(result["target"]["node"]["resource_id"], json!("inc"));
        assert!(result["target"]["node"].get("visible_bounds").is_none());
        assert_eq!(result["target"]["hit"]["clickable"], json!(true));
        assert!(result["settle"].get("meaning").is_none());
        assert_eq!(result["settle"]["reason"], Value::Null);
        assert!(result["timing"].get("input").is_none());
        assert_eq!(result["timing"], json!({"total_ms": 12}));

        let mut verbose_result = json!({
            "target": {"node": {"id": "n1", "visible_bounds": "x"}},
            "settle": {"mode": "strict", "meaning": "kept"},
            "timing": {"total_ms": 1, "input": {"ack_ms": 2}},
        });
        lean_art_result(&mut verbose_result, "raydo_tap", true);
        assert_eq!(
            verbose_result["target"]["node"]["visible_bounds"],
            json!("x")
        );
        assert_eq!(verbose_result["settle"]["meaning"], json!("kept"));
        assert_eq!(verbose_result["timing"]["input"]["ack_ms"], json!(2));
    }

    #[test]
    fn lean_text_target_keeps_the_echo_and_compacts_only_the_node() {
        let mut result = json!({
            "target": {
                "text": "Ada",
                "text_masked": false,
                "node": {"id": "n1", "text": "Ada", "visible_bounds": "[0,0][10,10]",
                         "password": false, "scrollable": false},
            },
        });
        lean_art_result(&mut result, "raydo_text", false);
        assert_eq!(result["target"]["text"], json!("Ada"));
        assert_eq!(result["target"]["text_masked"], json!(false));
        assert_eq!(result["target"]["node"]["text"], json!("Ada"));
        assert!(result["target"]["node"].get("visible_bounds").is_none());
    }

    #[test]
    fn settle_timeout_envelope_carries_delivery_evidence_and_hint() {
        let settle = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "first_change_ms": 442,
            "pixels_changed": true
        });
        let delivered = json!({
            "action": "tap",
            "accepted": true,
            "handled": true,
            "state_changed": true,
            "acks": [{"seq": 1, "handled": true, "latency_us": 5}],
            "settle": settle
        });
        let envelope = settle_timeout_envelope(
            "req_timeout",
            "s_timeout",
            Trust::Trusted,
            &settle,
            delivered.clone(),
        );
        assert!(!envelope.ok());
        let error = envelope.error().expect("error");
        assert_eq!(error.code, ErrorCode::Timeout);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "settle_timeout");
        assert_eq!(details["delivery"]["handled"], true);
        assert_eq!(details["handled"], true);
        assert_eq!(details["state_changed"], true);
        assert_eq!(details["first_change_ms"], 442);
        assert_eq!(details["acks"][0]["seq"], 1);
        assert_eq!(envelope.result(), Some(&delivered));
        let hint = error.hint.as_str();
        assert!(hint.contains("input landed"), "{hint}");
        assert!(hint.contains("settle: \"content\""), "{hint}");
        assert!(hint.contains("raydo_observe_tree"), "{hint}");
    }

    #[test]
    fn settle_timeout_envelope_surfaces_guest_animation_diagnostics() {
        let settle = json!({
            "mode": "strict",
            "settled": false,
            "reason": "animating",
            "infinite_animators": [{"kind": "value-animator", "label": "ShimmerView"}],
            "active_view_animations": [{"kind": "view-animation", "label": "Blink"}],
            "changing_regions": ["[0,0][1080,100]"]
        });
        let delivered = json!({"action": "tap", "handled": true, "settle": settle});
        let envelope =
            settle_timeout_envelope("req_diag", "s_diag", Trust::Trusted, &settle, delivered);
        let error = envelope.error().expect("error");
        assert_eq!(error.code, ErrorCode::Timeout);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["infinite_animators"], settle["infinite_animators"]);
        assert_eq!(details["active_view_animations"], settle["active_view_animations"]);
        assert_eq!(details["changing_regions"], settle["changing_regions"]);
        let hint = error.hint.as_str();
        assert!(hint.contains("settle: \"content\""), "{hint}");
        assert!(hint.contains("animations: off"), "{hint}");
        assert_eq!(compact_timing(&json!({"total_ms": 5})).get("resolve_kind"), None);
    }

    #[test]
    fn compact_timing_keeps_resolve_fields() {
        let timing = json!({
            "total_ms": 12,
            "input": {
                "resolve_kind": "fresh-fast",
                "resolve_ms": 9,
                "resolve_age_ms": 4,
                "guest_command_ms": 3
            }
        });
        let compact = compact_timing(&timing);
        assert_eq!(compact["resolve_kind"], "fresh-fast");
        assert_eq!(compact["resolve_ms"], 9);
        assert_eq!(compact["resolve_age_ms"], 4);
        assert_eq!(compact["total_ms"], 12);
        assert!(compact.get("guest_command_ms").is_none());
    }

    fn budget_tree() -> Value {
        let nodes: Vec<Value> = (0..4)
            .map(|i| {
                json!({
                    "id": format!("n{i}_dev.acos.fixtures.counter:id/id{i}"),
                    "resource_id": format!("dev.acos.fixtures.counter:id/id{i}"),
                    "class": "android.widget.Button",
                    "text": format!("Control {i}"),
                    "content_desc": "",
                    "bounds": format!("[42,{}][1022,{}]", 300 + i * 120, 420 + i * 120),
                    "clickable": true,
                    "visible": true,
                    "window": "main",
                    "package": "dev.acos.fixtures.counter",
                    "enabled": true,
                    "focused": false,
                    "password": false,
                    "scrollable": false,
                    "checked": false,
                    "selected": false,
                })
            })
            .collect();
        json!({
            "compact": true,
            "complete": true,
            "truncated": false,
            "truncated_by": null,
            "guest_truncated": false,
            "max_nodes_truncated": false,
            "max_nodes": 2000,
            "node_count": 4,
            "returned": 4,
            "cursor": 0,
            "next_cursor": null,
            "windows": [],
            "nodes": nodes,
            "note": "compact view: visible text/content_desc and interactive nodes in reading order; full tree: /run/user/1000/raydo/art-sessions/s_budget-0123456789abcdef/tree/1.json"
        })
    }

    fn budget_settle() -> Value {
        json!({
            "mode": "strict",
            "settled": true,
            "bound": "strict-event",
            "ack_ms": 5,
            "first_change_ms": 120,
            "frame_ms": 606,
            "pixels_changed": true,
            "state_changed": true,
            "meaning": "mode=strict frames are event-settled; ack_ms is publish -> the gesture's own FINISHED, first_change_ms is publish -> the probe sample that differs from the pre-action tree, frame_ms is publish -> the bound C1 store",
            "strict_rule": "event",
        })
    }

    fn budget_timing() -> Value {
        json!({
            "total_ms": 806,
            "note": "total_ms is the whole serve verb; the other fields are measured around the raydo-art round trip and the host-side absorb",
            "input": {
                "absorb_ms": 0,
                "ack_ms": 5,
                "bound": "strict-event",
                "first_change_ms": 120,
                "frame_ms": 606,
                "frame_seq_after": 4,
                "frame_seq_before": 2,
                "guest_command_ms": 805,
                "host_recovery_ms": 0,
                "how": "guest_command_ms is the whole tap/key/type_text round trip (guest delivery + its settle window + C1 capture); input_ack_ms is the guest's own delivery ack; absorb_ms is host PNG read + tree parse; settle_estimate_ms is the remainder",
                "input_ack_ms": 5,
                "mode": "strict",
                "recovery_polls": 0,
                "settle_estimate_ms": 800,
                "settled": true,
            }
        })
    }

    fn budget_launch_result() -> Value {
        let modules: Vec<Value> = (0..32)
            .map(|i| {
                json!({
                    "id": if i == 0 { "core".to_string() } else { format!("module.{i}") },
                    "profile": if i == 0 { "real" } else { "off" },
                    "attach": "hot",
                    "state": if i == 0 { "attached" } else { "off" },
                    "fidelity": if i == 0 { "real" } else { "off" },
                    "reason": "x".repeat(300),
                    "details": {"services": 24, "note": "y".repeat(200)},
                })
            })
            .collect();
        let mut result = json!({
            "session_id": "s_budget",
            "session_token": "0123456789abcdef",
            "launched": true,
            "relaunch": false,
            "reused_live_session": false,
            "restarted_finished_task": false,
            "data_preserved": false,
            "replaced_guest": null,
            "activity": "dev.acos.fixtures.counter/.MainActivity",
            "apk": "/home/user/raydo/fixtures/build/apps/counter.apk",
            "artifacts_dir": "/run/user/1000/raydo/art-sessions/s_budget-0123456789abcdef",
            "stage_reached": "first_frame",
            "isolation": "fresh-guest-process",
            "tree": budget_tree(),
        });
        result["tree_shaped"] = json!(true);
        result["tree_max_nodes"] = json!(2000);
        result["tree_node_count"] = json!(4);
        result["tree_truncated"] = json!(false);
        result["tree_complete"] = json!(true);
        result["tree_truncated_by"] = Value::Null;
        result["tree_guest_truncated"] = json!(false);
        result["tree_max_nodes_truncated"] = json!(false);
        result["tree_path"] = json!("/run/user/1000/raydo/art-sessions/s_budget-0123456789abcdef/tree/1.json");
        result["tree_next_cursor"] = Value::Null;
        result["events"] = json!([]);
        result["boot_ms"] = json!(3);
        result["ms_basis"] = json!("observed_at_ready");
        result["stages"] = json!([
            {"stage": "process", "ok": true, "status": "ok", "ms": 3},
            {"stage": "activity_resumed", "ok": true, "status": "ok", "ms": 3},
            {"stage": "first_frame", "ok": true, "status": "ok", "ms": 3}
        ]);
        result["provenance"] = json!({
            "apk": {"path": "/home/user/raydo/fixtures/build/apps/counter.apk",
                    "sha256": "ab".repeat(32), "sha256_12": "abababababab", "size_bytes": 12756},
            "engine": "art",
            "fidelity": "art-reference",
            "warnings": [],
            "rule": "x".repeat(120),
        });
        result["animations"] = json!("on");
        result["theme"] = json!("light");
        result["insets"] = json!("carve");
        result["modules"] = json!(modules);
        result["extra_apks"] = json!([]);
        result["boot_image"] = json!({"boot_image": "z".repeat(120), "cache": "hit"});
        result["frame"] = json!({"frame_seq": 1, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                                 "buffer_generation": 1, "frame_number": 1, "pixels": false,
                                 "identity": "C1 buffer metadata (no pixel copy)"});
        result["last_frame_seq"] = json!(1);
        result["settle"] = budget_settle();
        result["first_frame"] = json!({"traversals": 1, "waited_ms": 4, "event_waits": 0,
                                       "settled": true, "bound": "strict-event", "nodes": 4,
                                       "placeholder": false, "placeholder_suspect": false,
                                       "budget_ms": 3000, "frame_seq": 1, "frame_number": 1,
                                       "frames": 1, "frames_advanced": false,
                                       "pixels_compared": false, "pixels_changed": false,
                                       "window_ms": 3000, "window_spent": false});
        result["timing"] = json!({"total_ms": 350, "note": "total_ms is the whole serve verb; the other fields are measured around the raydo-art round trip and the host-side absorb"});
        result["engine"] = json!("art");
        result["engine_frozen"] = json!(false);
        result["trust"] = json!("trusted");
        result["evidence_label"] = json!("host-pixel");
        result["evidence"] = json!({"frame": "host-observed", "tree": "guest-asserted",
                                    "logs": "guest-asserted", "input_acks": "guest-asserted",
                                    "state_change": "host-observed"});
        result
    }

    fn budget_tap_result() -> Value {
        let mut button = UiNode::new(
            "n4_dev.acos.fixtures.counter:id/inc",
            "android.widget.Button",
            Bounds::new(42, 368, 273, 494),
        )
        .with_resource_id("dev.acos.fixtures.counter:id/inc")
        .with_text("Increment");
        button.clickable = true;
        button.window = "main".into();
        let target = raydo_protocol::ui::tap_target_json(
            Some(&json!({"id": "inc"})),
            Some(&button),
            None,
            157,
            431,
        );
        let changes = raydo_protocol::TreeChanges::none(Default::default(), "Main").summary(0, 0);
        json!({
            "action": "tap",
            "accepted": true,
            "state_changed": true,
            "handled": true,
            "handled_evidence": {"source": "guest", "published": 2, "acked": 2, "unhandled": []},
            "acks": [{"seq": 1, "handled": true, "latency_us": 5}],
            "target": target,
            "settle": budget_settle(),
            "input_evidence": "`handled` is the app window's own finishInputEvent(handled) answer (guest-asserted, one ack per InputMessage); state_changed is the host's own strict pixel+tree comparison in strict mode, the content-signature comparison in content mode (icons/geometry animation excluded), and the guest's tree-change verdict in fast mode (a fast frame may be mid-animation)",
            "changes": changes,
            "timing": budget_timing(),
            "session_id": "s_budget",
            "animations": "on",
            "theme": "light",
            "insets": "carve",
            "engine": "art",
            "engine_frozen": false,
            "trust": "trusted",
            "evidence_label": "host-pixel",
            "evidence": {"frame": "host-observed", "tree": "guest-asserted",
                         "logs": "guest-asserted", "input_acks": "guest-asserted",
                         "state_change": "host-observed"},
            "modules_summary": {"attached": [{"id": "core", "profile": "real"}], "total": 32},
            "extra_apks": [],
            "frame": {"frame_seq": 4, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                      "buffer_generation": 4, "frame_number": 4, "pixels": false,
                      "identity": "C1 buffer metadata (no pixel copy)"},
            "last_frame_seq": 4,
        })
    }

    fn budget_observe_result() -> Value {
        json!({
            "package": "dev.acos.fixtures.counter",
            "activity": "dev.acos.fixtures.counter/.MainActivity",
            "display": {"w": 1080, "h": 2400},
            "stage_reached": "first_frame",
            "windows": 1,
            "truncated": false,
            "tree_complete": true,
            "tree_truncated_by": null,
            "tree_guest_truncated": false,
            "tree_max_nodes_truncated": false,
            "max_nodes": 2000,
            "node_count": 4,
            "tree": budget_tree(),
            "tree_shaped": true,
            "tree_path": "/run/user/1000/raydo/art-sessions/s_budget-0123456789abcdef/tree/1.json",
            "tree_next_cursor": null,
            "settle": budget_settle(),
            "timing": {"total_ms": 180, "note": "x".repeat(120), "read": {"traverse_ms": 40}},
            "session_id": "s_budget",
            "animations": "on",
            "theme": "light",
            "insets": "carve",
            "engine": "art",
            "engine_frozen": false,
            "trust": "trusted",
            "evidence_label": "guest-asserted",
            "evidence": {"frame": "host-observed", "tree": "guest-asserted",
                         "logs": "guest-asserted", "input_acks": "guest-asserted",
                         "state_change": "host-observed"},
            "modules_summary": {"attached": [{"id": "core", "profile": "real"}], "total": 32},
            "extra_apks": [],
            "frame": {"frame_seq": 1, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                      "buffer_generation": 1, "frame_number": 1, "pixels": false,
                      "identity": "C1 buffer metadata (no pixel copy)"},
            "last_frame_seq": 1,
        })
    }

    fn envelope_bytes(result: Value) -> usize {
        let envelope = Envelope::pass(
            "req_budget",
            ProtocolBackend::RaydoNative,
            Fidelity::ArtReference,
            Metrics::wall_ms(1),
        )
        .with_session_id("s_budget".to_string())
        .with_value_result(result);
        serde_json::to_string(&envelope).unwrap().len()
    }

    #[test]
    fn default_launch_observe_and_tap_envelopes_fit_the_byte_budgets() {
        let mut launch = budget_launch_result();
        lean_launch_result(&mut launch, false);
        let launch_bytes = envelope_bytes(launch);
        assert!(
            launch_bytes < 4096,
            "default counter-shaped launch envelope is {launch_bytes} bytes"
        );

        let mut observe = budget_observe_result();
        lean_art_result(&mut observe, "raydo_observe_tree", false);
        let observe_bytes = envelope_bytes(observe);
        assert!(
            observe_bytes < 8192,
            "default counter-shaped observe_tree envelope is {observe_bytes} bytes"
        );

        let mut tap = budget_tap_result();
        lean_art_result(&mut tap, "raydo_tap", false);
        let tap_bytes = envelope_bytes(tap);
        assert!(
            tap_bytes < 6144,
            "default counter-shaped tap envelope is {tap_bytes} bytes"
        );
    }

    #[test]
    fn unsettled_observe_keeps_the_full_settle_diagnostics() {
        let mut result = budget_observe_result();
        result["settle"] = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "pending": {"views": 2, "messages": 1},
            "stall_pending_ms": 442,
            "stale_samples": [{"seq": 1, "age_ms": 900}],
            "anim_callbacks": 3,
            "meaning": "strict settle could not prove a quiet window",
            "waited_ms": 3000,
        });
        lean_art_result(&mut result, "raydo_observe_tree", false);
        assert_eq!(result["settle"]["settled"], json!(false));
        assert_eq!(result["settle"]["reason"], json!("newer-store"));
        assert!(result["settle"]["meaning"].is_string());
        assert!(result["settle"]["pending"].is_object());
        assert_eq!(result["settle"]["stall_pending_ms"], json!(442));
        assert!(result["settle"]["stale_samples"].is_array());
        assert_eq!(result["settle"]["anim_callbacks"], json!(3));
        assert!(result["settle"]["waited_ms"].is_number());
    }

    #[test]
    fn unsettled_and_placeholder_launches_keep_full_failure_diagnostics() {
        let mut unsettled = budget_launch_result();
        unsettled["settle"] = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "meaning": "strict settle could not prove a quiet window",
            "pending": {"views": 2},
            "stall_pending_ms": 442,
            "stale_samples": [{"seq": 1}],
            "anim_callbacks": 3,
        });
        unsettled["first_frame"]["settled"] = json!(false);
        lean_launch_result(&mut unsettled, false);
        assert_eq!(unsettled["modules"].as_array().unwrap().len(), 1);
        assert_eq!(unsettled["modules_off"], json!(31));
        assert_eq!(unsettled["modules_total"], json!(32));
        assert!(unsettled.get("boot_image").is_some());
        assert!(unsettled.get("evidence").is_some());
        assert!(unsettled["settle"]["meaning"].is_string());
        assert!(unsettled["settle"]["pending"].is_object());
        assert_eq!(unsettled["settle"]["stall_pending_ms"], json!(442));
        assert!(unsettled["settle"]["stale_samples"].is_array());
        assert_eq!(unsettled["settle"]["anim_callbacks"], json!(3));
        assert_eq!(unsettled["first_frame"]["window_ms"], json!(3000));

        let mut placeholder = budget_launch_result();
        placeholder["first_frame"]["placeholder"] = json!(true);
        placeholder["settle"]["settled"] = json!(true);
        lean_launch_result(&mut placeholder, false);
        assert_eq!(placeholder["modules"].as_array().unwrap().len(), 1);
        assert_eq!(placeholder["modules_off"], json!(31));
        assert_eq!(placeholder["modules_total"], json!(32));
        assert!(placeholder.get("boot_image").is_some());
        assert!(placeholder["first_frame"]["placeholder"].is_boolean());
        assert!(placeholder["settle"]["meaning"].is_string());
    }

    #[test]
    fn frozen_label_and_default_engine_are_distinct_strings() {
        // The gate W50 exists for: a caller can tell the frozen Rust VM apart
        // from real ART in every reply.
        assert_eq!(ENGINE_ART, "art");
        assert_eq!(ENGINE_RUST_VM, "rust-vm, frozen");
        assert_ne!(ENGINE_ART, ENGINE_RUST_VM);
    }

    #[test]
    fn session_ids_are_path_safe() {
        assert_eq!(sanitize_session_id("s_w50_counter"), "s_w50_counter");
        assert_eq!(sanitize_session_id("../../etc/passwd"), "_.._etc_passwd");
        assert!(!sanitize_session_id("../../etc/passwd").contains('/'));
        assert!(!sanitize_session_id("../..").contains('/'));
        assert_eq!(sanitize_session_id(""), "session");
    }

    #[test]
    fn labels_are_written_into_results_and_errors() {
        let mut result = json!({"ok": true});
        label_meta(
            &mut result,
            ENGINE_RUST_VM,
            Trust::Untrusted,
            EVIDENCE_NO_GUEST,
        );
        assert_eq!(result["engine"], json!(ENGINE_RUST_VM));
        assert_eq!(result["engine_frozen"], json!(true));
        assert_eq!(result["trust"], json!("untrusted"));
        assert_eq!(result["evidence"]["tree"], json!("guest-asserted"));

        let failure = art_failure(
            "req",
            Some("s"),
            Trust::Trusted,
            ErrorCode::UnsupportedBackend,
            "no swipe",
            json!({"verb": "raydo_swipe"}),
        );
        assert!(!failure.ok());
        let details = failure.error().unwrap().details.clone().unwrap();
        assert_eq!(details["engine"], json!(ENGINE_ART));
        assert_eq!(details["trust"], json!("trusted"));
        assert_eq!(details["verb"], json!("raydo_swipe"));
    }

    /// P9: launch/reset bind with P1's vocabulary, are pixel-free by default,
    /// and refuse the one combination that would let a mid-animation frame back
    /// a pixel claim.
    fn fb2_scratch(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/fb2-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // `CARGO_MANIFEST_DIR/../..` keeps `..` components, which compare
        // component-wise against a canonicalized reply path; resolve it once.
        std::fs::canonicalize(&dir).unwrap_or(dir)
    }

    /// FB2: `screenshot: true` writes the frame's (already compressed) PNG under
    /// the session's artifacts and reports an absolute path, the pixel geometry
    /// and `display_origin`.
    #[test]
    fn a_screenshot_request_writes_a_png_and_reports_its_geometry() {
        let dir = fb2_scratch("shotz");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let mut result = json!({"node_count": 9});
        write_screenshot(
            &artifacts,
            &[],
            None,
            "raydo_observe_tree",
            (&source, 7, "m7", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 128),
            &mut result,
        )
        .expect("the screenshot is written");
        let shot = &result["screenshot"];
        let path = std::path::Path::new(shot["path"].as_str().unwrap());
        assert!(
            path.is_absolute(),
            "the reply names an absolute path: {shot}"
        );
        assert_eq!(
            path.file_name().unwrap(),
            "observe_tree-7.png",
            "the default name carries the verb and the frame sequence: {shot}"
        );
        assert!(
            path.starts_with(&artifacts),
            "the default destination is the session's own artifacts dir: {shot}"
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            crate::engine::fake::TINY_PNG,
            "the PNG is copied byte for byte (never re-encoded)"
        );
        assert_eq!(shot["format"], json!("png"));
        assert_eq!(shot["frame_seq"], json!(7));
        assert_eq!(shot["md5"], json!("m7"));
        assert_eq!(shot["bytes"], json!(crate::engine::fake::TINY_PNG.len()));
        assert_eq!(shot["display_size"], json!([1080, 2400]));
        assert_eq!(
            shot["display_origin"],
            json!([0, 128]),
            "the reply carries the offset between PNG pixels and tree bounds"
        );
        // The pixel size comes from the PNG's own IHDR, not from the display.
        let (w, h) = png_pixel_size(path).expect("a real PNG header");
        assert_eq!(shot["width"], json!(w));
        assert_eq!(shot["height"], json!(h));
        assert!(
            shot["note"].as_str().unwrap().contains("display_origin"),
            "{shot}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2/FB2c: an explicit path is honoured (the CLI's `--screenshot <path>`
    /// form) and made absolute; a **relative** path resolves against the
    /// session's artifacts directory, never the daemon's cwd.
    #[test]
    fn a_screenshot_path_argument_is_honoured_and_made_absolute() {
        let dir = fb2_scratch("path");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let dest = artifacts.join("out/agent.png");
        let mut result = json!({});
        write_screenshot(
            &artifacts,
            &[],
            Some(PathBuf::from("out/agent.png")),
            "raydo_observe",
            (&source, 3, "m3", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut result,
        )
        .unwrap();
        assert_eq!(
            result["screenshot"]["path"],
            json!(std::fs::canonicalize(&dest).unwrap().display().to_string())
        );
        assert!(
            dest.is_file(),
            "a relative path lands under the artifacts dir"
        );
        // An absolute path inside an allowed workspace root or OS temp dir is
        // also permitted.
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws_dest = workspace.join("sub/ws.png");
        let mut ws_result = json!({});
        write_screenshot(
            &artifacts,
            std::slice::from_ref(&workspace),
            Some(ws_dest.clone()),
            "raydo_observe",
            (&source, 4, "m4", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut ws_result,
        )
        .unwrap();
        assert!(ws_dest.is_file(), "allowed workspace root should succeed");

        let tmp_dest = std::env::temp_dir()
            .join(format!("raydo-shot-tmp-{}", std::process::id()))
            .join("capture.png");
        let mut tmp_result = json!({});
        write_screenshot(
            &artifacts,
            &[],
            Some(tmp_dest.clone()),
            "raydo_observe",
            (&source, 5, "m5", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut tmp_result,
        )
        .unwrap();
        assert!(tmp_dest.is_file(), "temp dir destination should succeed");
        let _ = std::fs::remove_dir_all(tmp_dest.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_screenshot_path_strips_one_level_of_literal_quotes() {
        assert_eq!(screenshot_path("\"quoted.png\"").unwrap(), "quoted.png");
        assert_eq!(screenshot_path(" 'quoted.png' ").unwrap(), "quoted.png");
        assert_eq!(screenshot_path("relshot.png").unwrap(), "relshot.png");
        assert_eq!(screenshot_path("\"\"x.png\"\"").unwrap(), "\"x.png\"");
        assert!(screenshot_path("\"unbalanced.png").is_err());
        assert!(screenshot_path("unbalanced.png\"").is_err());
        assert!(screenshot_path("\"\"").is_err());
        match screenshot_request(&json!({"screenshot": "\"quoted.png\""})).unwrap() {
            ScreenshotRequest::Path(path) => assert_eq!(path, PathBuf::from("quoted.png")),
            other => panic!("expected a path request, got {other:?}"),
        }
    }

    /// FB2c item 5: the screenshot destination is caller input, so it is confined
    /// to safe allowed roots: `..`, an absolute path outside them, a symlink that
    /// leaves them and the frame artifact itself are all refused, and a refusal
    /// writes nothing.
    #[test]
    fn a_screenshot_destination_cannot_leave_the_session_artifacts() {
        let dir = fb2_scratch("confine");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(artifacts.join("screenshots")).unwrap();
        // A controlled temp root: `outside.png` and the symlink target below
        // sit outside the artifacts dir, every allowed root *and* the temp
        // root, even when this checkout itself lives under `/tmp`.
        let fake_temp = dir.join("fake-temp");
        std::fs::create_dir_all(&fake_temp).unwrap();
        let attempt = |dest: Option<PathBuf>| {
            let mut result = json!({});
            write_screenshot_with_temp_root(
                &artifacts,
                &[],
                dest,
                "raydo_observe",
                (&source, 3, "m3", crate::engine::fake::TINY_PNG.len() as u64),
                (1080, 2400),
                (0, 0),
                &mut result,
                &fake_temp,
            )
        };
        for (why, dest) in [
            ("a `..` component", PathBuf::from("../../../escape.png")),
            ("an absolute path outside", dir.join("outside.png")),
            (
                "a `..` even when it lands inside",
                PathBuf::from("screenshots/../x.png")
                    .join("..")
                    .join("y.png"),
            ),
        ] {
            let error = attempt(Some(dest)).expect_err(why);
            match error {
                BackendError::Error { code, detail } => {
                    assert_eq!(code, ErrorCode::InvalidArgument, "{why}: {detail}");
                    assert!(detail.contains("artifacts directory"), "{why}: {detail}");
                }
                other => panic!("{why}: expected an argument error, got {other:?}"),
            }
        }
        // A symlink inside the artifacts dir that points outside it.
        let link = artifacts.join("screenshots/escape.png");
        std::os::unix::fs::symlink(dir.join("target-dir"), &link).unwrap();
        std::fs::create_dir_all(dir.join("target-dir")).unwrap();
        let error = attempt(Some(PathBuf::from("screenshots/escape.png/x.png")))
            .expect_err("a symlink out of the directory is refused");
        assert!(matches!(error, BackendError::Error { .. }), "{error:?}");
        assert!(
            !dir.join("target-dir/x.png").exists(),
            "nothing may be created through the symlink"
        );
        // The frame artifact itself: copying it onto itself truncates it to 0.
        let error = attempt(Some(source.clone())).expect_err("the source is refused");
        assert!(matches!(error, BackendError::Error { .. }), "{error:?}");
        assert_eq!(
            std::fs::read(&source).unwrap(),
            crate::engine::fake::TINY_PNG,
            "the frame artifact is untouched"
        );
        // Nothing was created outside the artifacts dir by any refusal.
        assert!(!dir.join("escape.png").exists());
        assert!(!dir.join("outside.png").exists());
        // ... and the controlled temp root itself is still a permitted root.
        let inside_temp = fake_temp.join("ok.png");
        attempt(Some(inside_temp.clone())).expect("the temp root is permitted");
        assert!(inside_temp.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CWE-367: the leaf is opened `O_NOFOLLOW` relative to the verified parent
    /// descriptor, so a symlink that appears at the destination after
    /// confinement is refused instead of followed, while a regular file is
    /// overwritten in place on repeated captures.
    #[test]
    fn a_screenshot_write_refuses_a_symlink_leaf_atomically() {
        let dir = fb2_scratch("nofollow");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let roots = vec![std::fs::canonicalize(&dir).unwrap()];
        let dest = roots[0].join("shot.png");
        // Repeated overwrites of a regular file succeed.
        for _ in 0..2 {
            let (w, h) = copy_screenshot_no_follow(&source, &dest, &roots).expect("regular file");
            assert_eq!((w, h), png_pixel_size(&source).expect("a real PNG header"));
            assert_eq!(std::fs::read(&dest).unwrap(), crate::engine::fake::TINY_PNG);
        }
        // A symlink swapped in at the leaf (the race window) is refused.
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let link = roots[0].join("swapped.png");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let error = copy_screenshot_no_follow(&source, &link, &roots).expect_err("symlink leaf");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"precious",
            "never followed"
        );
        // A parent outside the permitted roots is refused by its opened path.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let narrow = vec![std::fs::canonicalize(&source).unwrap()];
        let error = copy_screenshot_no_follow(&source, &other.join("x.png"), &narrow)
            .expect_err("outside roots");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert!(!other.join("x.png").exists());
        // The source itself is refused through its inode, untouched.
        let error = copy_screenshot_no_follow(&source, &roots[0].join("frame.png"), &roots)
            .expect_err("source");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(
            std::fs::read(&source).unwrap(),
            crate::engine::fake::TINY_PNG
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `png: true` — the documented shorthand (MCP `raydo_observe {png: true}`,
    /// docs/AGENT_API.md, `tools/art-runtime/agent_loop.py`) — asks for this
    /// frame's PNG. On the ART daemon it means `screenshot: true` unless a
    /// destination is named; before this it was read by nobody on this route, so
    /// a documented, accepted argument quietly produced no file.
    #[test]
    fn png_true_writes_the_frame_and_a_named_destination_wins() {
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({"png": true})),
            ScreenshotRequest::Default
        );
        assert_eq!(
            png_shorthand(
                ScreenshotRequest::Path(PathBuf::from("out/x.png")),
                &json!({"png": true, "screenshot": "out/x.png"})
            ),
            ScreenshotRequest::Path(PathBuf::from("out/x.png"))
        );
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({"png": false})),
            ScreenshotRequest::None
        );
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({})),
            ScreenshotRequest::None
        );
    }

    #[test]
    fn the_screenshot_argument_is_true_or_a_path_and_nothing_else() {
        assert_eq!(
            screenshot_request(&json!({})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": false})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": true})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "out/x.png"})).unwrap(),
            ScreenshotRequest::Path(PathBuf::from("out/x.png"))
        );
        // A value the verb cannot honour is an argument error, never a silent
        // no-op (the reported bug: no file, no error, no screenshot field).
        let err = screenshot_request(&json!({"screenshot": 7})).unwrap_err();
        match err {
            BackendError::Error { code, detail } => {
                assert_eq!(code, ErrorCode::InvalidArgument);
                assert!(detail.contains("`screenshot` must be"), "{detail}");
            }
            other => panic!("expected an argument error, got {other:?}"),
        }
        let err = screenshot_request(&json!({"screenshot": ""})).unwrap_err();
        assert!(matches!(err, BackendError::Error { .. }));
    }

    /// FB2: a placeholder/no-pixel frame is a structured `NO_FRESH_FRAME`, not an
    /// empty success.
    #[test]
    fn a_placeholder_frame_has_no_screenshot_to_give() {
        let err = placeholder_screenshot_error("raydo_observe_tree");
        match err {
            BackendError::Error { code, detail } => {
                assert_eq!(code, ErrorCode::NoFreshFrame);
                assert_eq!(code.as_str(), "NO_FRESH_FRAME");
                assert!(detail.contains("placeholder"), "{detail}");
                assert!(detail.contains("raydo_observe_tree"), "{detail}");
            }
            other => panic!("expected NO_FRESH_FRAME, got {other:?}"),
        }
    }

    /// The serve reply keeps the engine's own class and retryability for a
    /// `NO_FRESH_FRAME` that follows an input removing the app's last window,
    /// and keeps the code's defaults for every other missing frame.
    #[test]
    fn the_serve_reply_keeps_the_task_finished_classification() {
        use raydo_protocol::error::ErrorClass;
        let finished = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "raydo-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(json!({"task_finished": true})),
        };
        let envelope = art_error("r1", Some("s1"), Trust::Trusted, &finished);
        let error = envelope.error().expect("an error envelope");
        assert_eq!(error.code, ErrorCode::NoFreshFrame);
        assert_eq!(error.class, ErrorClass::Assertion);
        assert!(!error.retryable);
        assert_eq!(error.hint, raydo_protocol::NO_FRAME_TASK_FINISHED_HINT);

        let plain = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "raydo-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: None,
        };
        let envelope = art_error("r2", Some("s1"), Trust::Trusted, &plain);
        let error = envelope.error().expect("an error envelope");
        assert_eq!(error.class, ErrorClass::InfraTimeout);
        assert!(error.retryable);
    }

    /// FB2: a launch that reached only the window skeleton is `blocked` with
    /// reason `placeholder-content` — never `pass` / `first_frame`.
    fn placeholder_report(nodes: usize, placeholder: bool) -> crate::engine::art::FirstFrameReport {
        crate::engine::art::FirstFrameReport {
            traversals: 2,
            waited_ms: 5003,
            event_waits: 1,
            settled: true,
            bound: Some("strict-event".to_string()),
            frame_block: None,
            nodes,
            placeholder,
            suspect: false,
            frame_seq: Some(7),
            frame_number: Some(1),
            frames: 2,
            frames_advanced: false,
            pixels_compared: true,
            pixels_changed: false,
            budget_ms: 5000,
            window_ms: 5000,
            window_spent: true,
        }
    }

    #[test]
    fn a_placeholder_launch_is_blocked_not_a_pass() {
        let error = placeholder_launch_error(
            "s_refapp",
            &placeholder_report(9, true),
            Some(1),
            Some("E SoLoader: couldn't find libworklets.so".to_string()),
        );
        let envelope = Envelope::failure(
            "req_fb2",
            ProtocolBackend::RaydoNative,
            Fidelity::ArtReference,
            error.clone(),
            Metrics::wall_ms(0),
        );
        assert!(
            !envelope.status().is_pass(),
            "a placeholder is never a pass"
        );
        assert_eq!(envelope.status(), raydo_protocol::Status::Blocked);
        assert_eq!(error.code, ErrorCode::PlaceholderContent);
        assert_eq!(error.code.as_str(), "PLACEHOLDER_CONTENT");
        assert_eq!(
            error.details.as_ref().unwrap()["reason"],
            json!("placeholder-content")
        );
        assert_eq!(error.details.as_ref().unwrap()["nodes"], json!(9));
        assert_eq!(error.details.as_ref().unwrap()["frame_number"], json!(1));
        assert_eq!(
            error.details.as_ref().unwrap()["session_id"],
            json!("s_refapp")
        );
        // The hint carries the log line that names the cause, so an agent does
        // not have to guess why the content never mounted.
        let hint = error.hint.clone();
        assert!(
            hint.contains("libworklets.so"),
            "the hint quotes the explaining log line: {hint}"
        );
        assert!(hint.contains("raydo_inspect"), "{hint}");
        assert!(
            error.message.contains("placeholder-content"),
            "the message names the reason: {}",
            error.message
        );
        // FB2c: the budget and its env knob are named, and the frame number is
        // quoted as a *measured* fact, never asserted as "did not advance" when
        // nothing measured it.
        assert!(
            error.message.contains("RAYDO_ART_FIRST_FRAME_MS=5000"),
            "the message names the budget it spent: {}",
            error.message
        );
        assert!(
            error.message.contains("frame_number stayed 1"),
            "a measured frame number is quoted: {}",
            error.message
        );
        assert!(
            error.hint.contains("RAYDO_ART_FIRST_FRAME_MS"),
            "the hint says a longer timeout cannot help: {}",
            error.hint
        );

        // The same facts with no explaining log line still name the reason and
        // point at the log, never at a guessed cause.
        let bare = placeholder_launch_error("s_x", &placeholder_report(9, true), None, None);
        assert_eq!(bare.code, ErrorCode::PlaceholderContent);
        assert!(bare.hint.contains("raydo_logs"), "{}", bare.hint);
        assert_eq!(
            bare.details.as_ref().unwrap().get("log_hint"),
            None,
            "no guessed cause"
        );
        // A report that never measured a frame number says so instead of
        // claiming it did not advance.
        let mut unmeasured = placeholder_report(9, true);
        unmeasured.frame_number = None;
        let unmeasured = placeholder_launch_error("s_y", &unmeasured, None, None);
        assert!(
            !unmeasured.message.contains("did not advance"),
            "an unmeasured frame number is never asserted: {}",
            unmeasured.message
        );
    }

    #[test]
    fn the_placeholder_hint_line_prefers_the_missing_native_library() {
        let lines = vec![
            "I SoLoader: libappmodules.so not found on /data/app/lib/x86_64".to_string(),
            "E SoLoader: couldn't find libworklets.so".to_string(),
            r#"E SoLoader: java.lang.UnsatisfiedLinkError: dlopen failed: library "libworklets.so" not found"#
                .to_string(),
            "E unknown: FATAL EXCEPTION: mqt_native_modules".to_string(),
        ];
        assert_eq!(
            placeholder_hint_line(&lines).as_deref(),
            Some(
                r#"E SoLoader: java.lang.UnsatisfiedLinkError: dlopen failed: library "libworklets.so" not found"#
            )
        );
        // A SoLoader "couldn't find" line is next, then a fatal runtime line,
        // then any error-level line, then nothing.
        let without_symbol = [lines[1].clone(), lines[3].clone()];
        assert_eq!(
            placeholder_hint_line(&without_symbol).as_deref(),
            Some("E SoLoader: couldn't find libworklets.so")
        );
        assert_eq!(
            placeholder_hint_line(&lines[3..]).as_deref(),
            Some("E unknown: FATAL EXCEPTION: mqt_native_modules")
        );
        assert_eq!(
            placeholder_hint_line(&["W Choreographer: skipped 32 frames".to_string()]).as_deref(),
            None
        );
        assert_eq!(placeholder_hint_line(&[]), None);
    }

    /// The normal path is untouched: a content report is not turned into a
    /// failure by any of the placeholder machinery.
    #[test]
    fn a_content_launch_stays_the_normal_pass_path() {
        let report = placeholder_report(243, false);
        let envelope = Envelope::pass(
            "req_fb2_ok",
            ProtocolBackend::RaydoNative,
            Fidelity::ArtReference,
            Metrics::wall_ms(0),
        );
        assert!(envelope.status().is_pass());
        assert!(
            !report.placeholder,
            "content must never be labelled a placeholder"
        );
    }

    #[test]
    fn launch_bind_defaults_to_strict_pixel_free_and_refuses_fast_pixels() {
        assert_eq!(launch_bind(&json!({})).unwrap(), ("strict", false));
        assert_eq!(
            launch_bind(&json!({"settle": "strict", "pixels": true})).unwrap(),
            ("strict", true)
        );
        assert_eq!(
            launch_bind(&json!({"settle": "fast"})).unwrap(),
            ("fast", false)
        );
        // Unknown settle values are refused, never coerced to fast.
        let err = launch_bind(&json!({"settle": "quick"})).unwrap_err();
        assert!(err.to_string().contains("settle must be"), "{err}");
        // A non-boolean `pixels` is a typed argument error.
        let err = launch_bind(&json!({"pixels": "yes"})).unwrap_err();
        assert!(
            err.to_string().contains("`pixels` must be a boolean"),
            "{err}"
        );
        // fast + pixels would be a pixel claim from a possibly mid-animation
        // frame; the launcher refuses it and so does serve.
        let err = launch_bind(&json!({"settle": "fast", "pixels": true})).unwrap_err();
        assert!(
            err.to_string().contains("tree-only mode"),
            "fast+pixels must be refused, got {err}"
        );
        // SE2: content settle is tree-content evidence only; a PNG claim from it
        // is refused exactly like fast.
        assert_eq!(
            launch_bind(&json!({"settle": "content"})).unwrap(),
            ("content", false)
        );
        let err = launch_bind(&json!({"settle": "content", "pixels": true})).unwrap_err();
        assert!(
            err.to_string().contains("tree-only mode"),
            "content+pixels must be refused, got {err}"
        );
    }

    #[test]
    fn daemon_assert_rejects_invalid_settle_mode_and_missing_expect() {
        for settle in [json!("fast"), json!("quick"), json!(true), json!(null)] {
            let error = validate_assert_settle(&json!({"settle": settle}))
                .expect_err("invalid settle must be rejected");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{settle}");
        }
        assert!(validate_assert_settle(&json!({})).is_ok());
        assert!(validate_assert_settle(&json!({"settle": "strict"})).is_ok());

        for mode in [json!("fuzzy"), json!(true), json!(null)] {
            let error = parse_assert_mode_and_expect(&json!({
                "mode": mode,
                "id": "status",
                "expect": "ready"
            }))
            .expect_err("invalid mode must be rejected");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{mode}");
        }
        assert_eq!(
            parse_assert_mode_and_expect(&json!({"id": "status", "expect": "ready"})).unwrap(),
            ("exact".to_string(), "ready".to_string())
        );
        assert_eq!(
            parse_assert_mode_and_expect(&json!({
                "mode": "regex",
                "id": "status",
                "expect": "^ready$"
            }))
            .unwrap(),
            ("regex".to_string(), "^ready$".to_string())
        );

        for args in [
            json!({"id": "status"}),
            json!({"id": "status", "expect": 5}),
            json!({"id": "status", "expect": null, "text": "ready"}),
        ] {
            let error = parse_assert_mode_and_expect(&args)
                .expect_err("missing or non-string expect must be rejected");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{args}");
        }
    }

    /// SE2b finding 2: a content-mode `raydo_assert` must take a **new** content
    /// settle, never the cached bound tree. Before the fix the assert served the
    /// sticky cache, so it could pass on a screen that had moved since the
    /// content step.
    #[test]
    fn a_content_assert_reproves_the_settle_instead_of_reading_the_cache() {
        let content = json!({"mode": "content", "settled": true, "frame_seq": 5});
        assert!(
            assert_needs_fresh_content_settle(Some(&content)),
            "a content-bound assert must re-settle"
        );
        // An *unsettled* content record is still a content session (the rule is
        // the one in force) - re-settling is what says whether it holds now.
        let unsettled = json!({"mode": "content", "settled": false});
        assert!(assert_needs_fresh_content_settle(Some(&unsettled)));
        // Strict/fast sessions keep their single traversal.
        assert!(!assert_needs_fresh_content_settle(Some(
            &json!({"mode": "strict", "settled": true})
        )));
        assert!(!assert_needs_fresh_content_settle(Some(
            &json!({"mode": "fast", "settled": true})
        )));
        assert!(!assert_needs_fresh_content_settle(None));
    }

    /// SE2b finding 6: `raydo_reset{settle:"content"}` must be a structured
    /// INVALID_ARGUMENT, never a silent mapping to strict.
    #[test]
    fn reset_refuses_a_content_settle_instead_of_silently_binding_strict() {
        let err = reset_bind(&json!({"settle": "content"})).expect_err("content reset is refused");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(
            err.to_string()
                .contains("does not bind a content-stable frame"),
            "the refusal must say why: {err}"
        );
        // The accepted shapes are unchanged.
        assert_eq!(reset_bind(&json!({})).unwrap(), ("strict", false));
        assert_eq!(
            reset_bind(&json!({"settle": "strict"})).unwrap(),
            ("strict", false)
        );
        assert_eq!(
            reset_bind(&json!({"settle": "fast"})).unwrap(),
            ("fast", false)
        );
    }

    /// SE2b finding 7: `expect_change` is a pixel claim, so BOTH unmeasured
    /// settle rules are refused up front (before any input is injected) - the
    /// content combination was previously refused only by accident, at the
    /// pixel-change check after the tap.
    #[test]
    fn expect_change_is_refused_with_every_unmeasured_settle() {
        let err = reject_expect_change_without_pixel_evidence(
            &json!({"settle": "content", "expect_change": true}),
        )
        .expect_err("content + expect_change is a pixel claim with no pixel evidence");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(err.to_string().contains("settle: content"), "{err}");
        let err = reject_expect_change_without_pixel_evidence(
            &json!({"settle": "fast", "expect_change": true}),
        )
        .expect_err("fast + expect_change is refused as before");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        // Strict (the default) still measures the pixels, and a content step
        // that does not claim a pixel change is fine.
        assert!(reject_expect_change_without_pixel_evidence(
            &json!({"settle": "strict", "expect_change": true})
        )
        .is_ok());
        assert!(reject_expect_change_without_pixel_evidence(&json!({"settle": "content"})).is_ok());
        assert!(
            reject_expect_change_without_pixel_evidence(&json!({"expect_change": true})).is_ok()
        );
    }

    /// LAUNCHEXTRAS: the `raydo_launch`/`raydo launch --keep` arguments become the
    /// `LaunchIntent` the session-start Intent carries, so each extra's Java
    /// type must arrive unchanged. `float` and a small `long` are the two the
    /// untyped JSON spelling loses, so they are asserted by type here (the
    /// protocol write/read is `raydo-protocol`'s test; this is the daemon's
    /// argument reader).
    #[test]
    fn launch_intent_arguments_keep_each_extras_java_type() {
        let (intent, requested) = launch_intent_arg(&json!({
            "intent_action": "dev.raydo.test.ACTION",
            "data": "raydo://x/y",
            "extras": {
                "s": "hello",
                "i": 42,
                "l": {"type": "long", "value": 7},
                "b": true,
                "f": {"type": "float", "value": 1.5},
                "d": 0.25,
                "a": ["x", "y"]
            }
        }))
        .expect("a full Intent");
        assert!(requested);
        assert_eq!(intent.action.as_deref(), Some("dev.raydo.test.ACTION"));
        assert_eq!(intent.data.as_deref(), Some("raydo://x/y"));
        use raydo_protocol::ExtraValue as E;
        for (key, expected) in [
            ("s", E::String("hello".to_string())),
            ("i", E::Int(42)),
            ("l", E::Long(7)),
            ("b", E::Boolean(true)),
            ("f", E::Float(1.5)),
            ("d", E::Double(0.25)),
            ("a", E::StringArray(vec!["x".to_string(), "y".to_string()])),
        ] {
            assert_eq!(intent.extras.get(key), Some(&expected), "extra `{key}`");
        }
        assert!(intent.unsupported_extra().is_none());
    }

    /// The one honest refusal: a `Parcelable` is named by key and class before
    /// any guest exists, and a mistyped argument is `INVALID_ARGUMENT`, never
    /// silently ignored (the WVFAIR silent-drop class).
    #[test]
    fn a_parcelable_extra_is_named_and_a_mistyped_argument_is_refused() {
        let (intent, requested) = launch_intent_arg(&json!({
            "extras": {"device": {"type": "parcelable", "value": "android.os.Bundle"}}
        }))
        .expect("a legal declaration");
        assert!(requested);
        assert_eq!(
            intent.unsupported_extra(),
            Some(("device", "android.os.Bundle"))
        );
        // Nothing declared is not a request (a live session may be re-addressed).
        assert_eq!(
            launch_intent_arg(&json!({})).expect("empty"),
            (Default::default(), false)
        );
        assert_eq!(
            launch_intent_arg(&json!({"intent_action": null})).expect("null"),
            (Default::default(), false)
        );
        let error = launch_intent_arg(&json!({"intent_action": 5})).expect_err("not a string");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.to_string().contains("intent_action"), "{error}");
        let error = launch_intent_arg(&json!({"extras": [1, 2]})).expect_err("not a map");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        let error = launch_intent_arg(&json!({"extras": {"x": {"type": "nope", "value": 1}}}))
            .expect_err("unknown type");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.to_string().contains("unknown extra type"), "{error}");
    }

    /// `--extra` is the same spelling on the CLI and in the launcher.
    #[test]
    fn the_cli_extra_argument_is_the_protocol_parser() {
        assert_eq!(
            parse_extra_argument("f={\"type\":\"float\",\"value\":1.5}").expect("float"),
            ("f".to_string(), raydo_protocol::ExtraValue::Float(1.5))
        );
        assert!(parse_extra_argument("novalue").is_err());
    }

    #[test]
    fn modules_summary_keeps_only_attached_modules_and_stays_compact() {
        let mut catalog = vec![
            json!({
                "id": "core",
                "profile": "real",
                "attach": "at-launch",
                "state": "attached",
                "fidelity": "real",
                "reason": "core binder services",
                "details": {"services": 24, "note": "long catalog details"}
            }),
            json!({
                "id": "network",
                "profile": "real",
                "attach": "hot",
                "state": "attached",
                "fidelity": "real",
                "reason": "host pasta relay",
                "details": {"relay": "active"}
            }),
        ];
        for i in 0..26 {
            catalog.push(json!({
                "id": format!("mod.{i}"),
                "profile": "off",
                "attach": "hot",
                "state": "off",
                "fidelity": "off",
                "reason": "not attached at launch; attach with raydo_services",
                "details": {"large_field": "x".repeat(400)}
            }));
        }
        let summary = modules_summary(&catalog);
        assert_eq!(
            summary,
            json!({
                "attached": [
                    {"id": "core", "profile": "real"},
                    {"id": "network", "profile": "real"}
                ],
                "total": 28
            })
        );
        assert!(
            serde_json::to_string(&summary).unwrap().len() < 200,
            "modules_summary must stay compact: {summary}"
        );
    }

    #[test]
    fn shaped_tree_excludes_occluded_nodes_and_counts_them() {
        let dir = fb2_scratch("occluded");
        let mut hidden = node("hidden", "Covered", vec![]);
        hidden.visible = true;
        hidden.occluded = true;
        let mut shown = node("shown", "Visible", vec![]);
        shown.visible = true;
        let t = tree(vec![shown, hidden]);

        let default = shaped_tree(&dir, &t, 2000, &json!({}));
        assert_eq!(default.node_count, 1);
        assert_eq!(default.view["occluded_hidden"], json!(1));
        assert_eq!(default.view["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(default.view["nodes"][0]["text"], json!("Visible"));

        let included = shaped_tree(&dir, &t, 2000, &json!({"include_occluded": true}));
        assert_eq!(included.node_count, 2);
        assert_eq!(included.view["occluded_hidden"], json!(1));
        assert_eq!(included.view["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(included.view["nodes"][1]["text"], json!("Covered"));
        assert_eq!(included.view["nodes"][1]["occluded"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shaped_tree_with_small_max_nodes_writes_full_tree_to_disk_and_handles_cursor() {
        let mut nodes = Vec::new();
        for i in 0..15 {
            let mut n = node(&format!("row{i}"), &format!("item {i}"), Vec::new());
            n.bounds = Bounds::new(0, i * 40, 1080, i * 40 + 36);
            n.visible = true;
            nodes.push(n);
        }
        let dir = fb2_scratch("max-nodes-disk");
        let shaped = shaped_tree(&dir, &tree(nodes.clone()), 3, &json!({}));
        assert_eq!(shaped.max_nodes, 3);
        assert!(shaped.truncated, "inline reply must report max_nodes truncation");
        assert_eq!(
            shaped.node_count, 3,
            "inline compact count reflects max_nodes cap"
        );
        assert_eq!(shaped.next_cursor, None);
        assert_eq!(shaped.view["nodes"].as_array().unwrap().len(), 3);
        assert!(!shaped.complete);
        assert_eq!(shaped.truncated_by, Some("max_nodes"));
        assert!(!shaped.guest_truncated);
        assert!(shaped.max_nodes_truncated);
        assert_eq!(shaped.view["complete"], json!(false));
        assert_eq!(shaped.view["truncated_by"], json!("max_nodes"));
        assert_eq!(shaped.view["guest_truncated"], json!(false));
        assert_eq!(shaped.view["max_nodes_truncated"], json!(true));
        let path = shaped.tree_path.expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk["nodes"].as_array().unwrap().len(),
            15,
            "on-disk tree JSON must keep all 15 nodes even when max_nodes=3"
        );
        assert_eq!(on_disk["truncated"], json!(false));

        let oor = shaped_tree(&dir, &tree(nodes), 2000, &json!({"cursor": 99}));
        assert_eq!(oor.node_count, 15);
        assert_eq!(oor.next_cursor, None);
        assert_eq!(oor.view["cursor"], json!(99));
        assert_eq!(oor.view["cursor_out_of_range"], json!(true));
        assert_eq!(oor.view["returned"], json!(0));
        assert_eq!(oor.view["nodes"], json!([]));
        let note = oor.view["note"].as_str().unwrap();
        assert!(note.contains("out of range"), "{note}");
        assert!(note.contains(&oor.tree_path.expect("path")), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shaped_tree_caps_visible_compact_nodes_not_raw_wrappers() {
        let dir = fb2_scratch("max-nodes-compact");
        let mut nodes = Vec::new();
        for _ in 0..50 {
            nodes.push(node("", "", vec![]));
        }
        let mut first = node("first", "First visible", vec![]);
        first.visible = true;
        let mut second = node("second", "Second visible", vec![]);
        second.visible = true;
        nodes.push(first);
        nodes.push(second);

        let one = shaped_tree(&dir, &tree(nodes.clone()), 1, &json!({}));
        assert_eq!(one.node_count, 1);
        assert_eq!(one.view["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(one.view["nodes"][0]["text"], json!("First visible"));
        assert!(!one.complete);
        assert_eq!(one.truncated_by, Some("max_nodes"));
        let path = one.tree_path.expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 52);

        let all = shaped_tree(&dir, &tree(nodes), 2, &json!({}));
        assert_eq!(all.node_count, 2);
        assert_eq!(all.view["nodes"].as_array().unwrap().len(), 2);
        assert!(all.complete);
        assert_eq!(all.truncated_by, None);

        let mut guest_truncated = tree(vec![node("only", "Only", vec![])]);
        guest_truncated.truncated = true;
        let guest = shaped_tree(&dir, &guest_truncated, 2000, &json!({}));
        assert_eq!(guest.node_count, 1);
        assert!(!guest.complete);
        assert_eq!(guest.truncated_by, Some("guest"));
        assert!(guest.guest_truncated);
        assert!(!guest.max_nodes_truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_daemon_tree_reply_shapes_and_echoes_max_nodes() {
        let dir = fb2_scratch("legacy-max-nodes");
        let mut raw_nodes = Vec::new();
        for i in 0..10 {
            raw_nodes.push(json!({
                "id": format!("w{i}"),
                "class": "android.view.View",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1,1]",
                "visible": true,
                "clickable": false,
                "children": []
            }));
        }
        for (id, text, top) in [("a", "First visible", 0), ("b", "Second visible", 10)] {
            raw_nodes.push(json!({
                "id": id,
                "class": "android.widget.TextView",
                "resource_id": format!("app:id/{id}"),
                "text": text,
                "content_desc": "",
                "bounds": format!("[0,{top}][100,{}]", top + 10),
                "visible": true,
                "clickable": false,
                "children": []
            }));
        }
        let raw = json!({"nodes": raw_nodes, "truncated": false, "windows": []});
        let envelope = Envelope::pass(
            "req_legacy_tree",
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_session_id("s_legacy".to_string())
        .with_value_result(json!({"session_id": "s_legacy", "tree": raw}));
        let shaped =
            shape_legacy_tree_reply(envelope.clone(), "s_legacy", &json!({"max_nodes": 1}), &dir);
        let result = shaped.result().expect("result");
        assert_eq!(result["max_nodes"], json!(1));
        assert_eq!(result["tree_max_nodes"], json!(1));
        assert_eq!(result["tree_node_count"], json!(1));
        assert_eq!(result["tree_returned"], json!(1));
        assert_eq!(result["tree_complete"], json!(false));
        assert_eq!(result["tree_truncated_by"], json!("max_nodes"));
        assert_eq!(result["tree"]["complete"], json!(false));
        assert_eq!(result["tree"]["truncated_by"], json!("max_nodes"));
        assert_eq!(result["tree"]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["tree"]["nodes"][0]["text"],
            json!("First visible")
        );
        let path = result["tree_path"].as_str().expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 12);

        let default = shape_legacy_tree_reply(envelope, "s_legacy", &json!({}), &dir);
        let result = default.result().expect("result");
        assert_eq!(result["max_nodes"], json!(2000));
        assert_eq!(result["tree_max_nodes"], json!(2000));
        assert_eq!(result["tree_node_count"], json!(2));
        assert_eq!(result["tree_complete"], json!(true));
        assert_eq!(result["tree_truncated_by"], Value::Null);
        assert_eq!(result["tree"]["nodes"].as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screenshot_string_booleans_and_non_overwrite_filenames() {
        assert_eq!(
            screenshot_request(&json!({"screenshot": "true"})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": " TRUE "})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "false"})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": " FALSE "})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "out/shot.png"})).unwrap(),
            ScreenshotRequest::Path(PathBuf::from("out/shot.png"))
        );

        let dir = fb2_scratch("shot-no-overwrite");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();

        let mut paths = Vec::new();
        for _ in 0..3 {
            let mut result = json!({});
            write_screenshot(
                &artifacts,
                &[],
                None,
                "raydo_observe_tree",
                (&source, 7, "m7", crate::engine::fake::TINY_PNG.len() as u64),
                (1080, 2400),
                (0, 128),
                &mut result,
            )
            .unwrap();
            paths.push(result["screenshot"]["path"].as_str().unwrap().to_string());
        }
        assert!(paths[0].ends_with("/observe_tree-7.png"), "{paths:?}");
        assert!(paths[1].ends_with("/observe_tree-7-1.png"), "{paths:?}");
        assert!(paths[2].ends_with("/observe_tree-7-2.png"), "{paths:?}");
        for path in &paths {
            assert!(Path::new(path).is_file(), "missing {path}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn placeholder_hint_skips_benign_soloader_warnings_and_quotes_real_errors() {
        let lines = vec![
            "I SoLoader: Initializing SoLoader".to_string(),
            "W SoLoader: libfoo.so already loaded from backup source".to_string(),
            "E ReactNativeJS: TypeError: undefined is not a function".to_string(),
        ];
        assert_eq!(
            placeholder_hint_line(&lines).as_deref(),
            Some("E ReactNativeJS: TypeError: undefined is not a function")
        );
        let err = placeholder_launch_error(
            "s_rn",
            &placeholder_report(9, true),
            Some(1),
            placeholder_hint_line(&lines),
        );
        assert!(
            err.hint.contains("ReactNativeJS: TypeError"),
            "hint should quote the real error line: {}",
            err.hint
        );
        assert!(
            !err.hint.contains("host ABI"),
            "non-native error should not blame host ABI: {}",
            err.hint
        );
    }

    #[test]
    fn logs_empty_note_distinguishes_empty_sink_from_filtered_buffer() {
        assert_eq!(logs_empty_note(10, 3), "");
        assert!(logs_empty_note(0, 0).contains("guest logd sink is empty"));
        let filtered = logs_empty_note(42, 0);
        assert!(
            filtered.contains("0 of 42 buffered log records matched"),
            "unexpected filtered note: {filtered}"
        );
        assert!(!filtered.contains("guest logd sink is empty"));
    }

    fn test_serve_engine(artifacts_root: PathBuf) -> ServeEngine {
        let cli =
            raydo_mcp::CliBackend::new(raydo_mcp::BackendConfig::for_binary("/nonexistent/raydo"));
        let legacy = Arc::new(LegacyBackend::with_cli(
            cli,
            raydo_runtime::session::SessionOptions::default(),
        ));
        ServeEngine::new(legacy, Engine::Art, 4, artifacts_root)
    }

    fn serve_held_art_from_script(
        dir: &Path,
        script: &Path,
    ) -> (ServeEngine, Arc<HeldArtSession>) {
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        std::env::set_var("RAYDO_ART_BIN", script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.to_path_buf(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_serve", &held, &held.session.lock().unwrap());
        (engine, held)
    }

    fn serve_write_files_script(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-raydo-art-files-serve.sh");
        let body = format!(
            "#!/bin/sh\n\
             echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"tree\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Ready\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[]}}}}'\n\
                   ;;\n\
               esac\n\
             done\n",
            png.display(),
            png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[test]
    fn files_verb_rejects_host_paths_outside_roots_for_every_op_and_warns_live_cache() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = fb2_scratch("serve-files-host-root");
        let script = serve_write_files_script(&dir);
        let _guard = crate::engine::art::tests::art_bin_env_lock();
        let (_engine, held) = serve_held_art_from_script(&dir, &script);
        let session = held.session.lock().unwrap();
        let data = session.app_data_dir().expect("app data").to_path_buf();
        let pkg = raydo_art::session_data::create_dir_nofollow(&data, "dev.test").unwrap();
        std::fs::create_dir_all(pkg.join("files/dir")).unwrap();
        std::fs::write(pkg.join("files/dir/a.txt"), b"x").unwrap();
        std::fs::create_dir_all(pkg.join("shared_prefs")).unwrap();
        std::fs::set_permissions(pkg.join("shared_prefs"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(pkg.join("shared_prefs/app.xml"), b"x").unwrap();

        let allowed_dir = dir.join("allowed");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        let allowed = vec![allowed_dir.clone()];
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        for (op, expected) in [
            ("push", ErrorCode::UnsafePath),
            ("pull", ErrorCode::UnsafePath),
            ("ls", ErrorCode::InvalidArgument),
            ("rm", ErrorCode::InvalidArgument),
            ("read", ErrorCode::InvalidArgument),
        ] {
            let error = files_verb(
                &session,
                &json!({"op": op, "path": "files/x", "host_path": outside}),
                &allowed,
            )
            .expect_err("host_path must be rejected");
            assert_eq!(error.code(), expected, "op {op}: {error}");
        }

        let host = allowed_dir.join("seed.xml");
        std::fs::write(&host, b"seed").unwrap();
        let pushed = files_verb(
            &session,
            &json!({"op": "push", "path": "shared_prefs/new.xml", "host_path": host}),
            &allowed,
        )
        .expect("push");
        assert!(pushed["live_cache_warning"].as_str().is_some());
        let pushed = files_verb(
            &session,
            &json!({"op": "push", "path": "files/plain.txt", "host_path": host}),
            &allowed,
        )
        .expect("push plain");
        assert!(pushed.get("live_cache_warning").is_none());
        let removed = files_verb(
            &session,
            &json!({"op": "rm", "path": "shared_prefs/app.xml"}),
            &allowed,
        )
        .expect("rm prefs");
        assert!(removed["live_cache_warning"].as_str().is_some());
        let removed = files_verb(
            &session,
            &json!({"op": "rm", "path": "files/plain.txt"}),
            &allowed,
        )
        .expect("rm plain");
        assert!(removed.get("live_cache_warning").is_none());

        symlink(&outside, pkg.join("files/leaf")).unwrap();
        let error =
            files_verb(&session, &json!({"op": "read", "path": "files/leaf"}), &allowed)
                .expect_err("symlink");
        assert_eq!(error.code(), ErrorCode::UnsafePath);
        let error =
            files_verb(&session, &json!({"op": "rm", "path": "files/dir"}), &allowed)
                .expect_err("non-empty dir");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        let error = files_verb(
            &session,
            &json!({"op": "ls", "path": "files/dir/a.txt"}),
            &allowed,
        )
        .expect_err("not a directory");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);

        let shared_host = allowed_dir.join("shared.txt");
        std::fs::write(&shared_host, b"shared-bytes").unwrap();
        let put = files_verb(
            &session,
            &json!({
                "op": "shared_put",
                "path": "Download/notes.txt",
                "host_path": shared_host,
            }),
            &allowed,
        )
        .expect("shared_put");
        assert_eq!(put["scope"], "shared");
        assert_eq!(put["guest_path"], "/storage/emulated/0/Download/notes.txt");
        assert_eq!(put["bytes"], 12);
        assert_eq!(put["overwritten"], false);
        let duplicate = files_verb(
            &session,
            &json!({
                "op": "shared_put",
                "path": "Download/notes.txt",
                "host_path": shared_host,
            }),
            &allowed,
        )
        .expect_err("existing shared file without overwrite");
        assert_eq!(duplicate.code(), ErrorCode::InvalidArgument);
        let replaced = files_verb(
            &session,
            &json!({
                "op": "shared_put",
                "path": "Download/notes.txt",
                "host_path": shared_host,
                "overwrite": true,
            }),
            &allowed,
        )
        .expect("shared_put overwrite");
        assert_eq!(replaced["overwritten"], true);
        let nested = files_verb(
            &session,
            &json!({
                "op": "shared_put",
                "path": "Pictures/album/pic.bin",
                "host_path": shared_host,
            }),
            &allowed,
        )
        .expect("shared_put nested");
        assert_eq!(nested["guest_path"], "/storage/emulated/0/Pictures/album/pic.bin");
        let listed = files_verb(
            &session,
            &json!({"op": "shared_ls", "path": "Download"}),
            &allowed,
        )
        .expect("shared_ls");
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["entries"][0]["name"], "notes.txt");
        let root = files_verb(&session, &json!({"op": "shared_ls", "path": "."}), &allowed)
            .expect("shared_ls root");
        assert!(root["count"].as_u64().unwrap_or(0) >= 12);
        let read_back = files_verb(
            &session,
            &json!({"op": "shared_read", "path": "Download/notes.txt"}),
            &allowed,
        )
        .expect("shared_read");
        assert_eq!(read_back["content"], "shared-bytes");
        let removed = files_verb(
            &session,
            &json!({"op": "shared_rm", "path": "Download/notes.txt"}),
            &allowed,
        )
        .expect("shared_rm");
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["kind"], "file");
        let missing = files_verb(
            &session,
            &json!({"op": "shared_read", "path": "Download/notes.txt"}),
            &allowed,
        )
        .expect_err("removed shared file");
        assert_eq!(missing.code(), ErrorCode::ElementNotFound);

        for bad in ["../escape", "/storage/emulated/0/Download/x", "Download//x", "Download/./x"] {
            let error = files_verb(
                &session,
                &json!({"op": "shared_ls", "path": bad}),
                &allowed,
            )
            .expect_err("bad shared path");
            assert_eq!(error.code(), ErrorCode::UnsafePath, "path {bad}: {error}");
        }
        let error = files_verb(
            &session,
            &json!({
                "op": "shared_put",
                "path": "Download/x",
                "host_path": outside,
            }),
            &allowed,
        )
        .expect_err("shared host path outside roots");
        assert_eq!(error.code(), ErrorCode::UnsafePath);
        let error = files_verb(
            &session,
            &json!({"op": "shared_ls", "path": ".", "host_path": shared_host}),
            &allowed,
        )
        .expect_err("host_path on shared_ls");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);

        drop(session);
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn serve_write_swipe_script(dir: &Path, swipe_reply: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-raydo-art-swipe-serve.sh");
        let reply = swipe_reply.replace("__PNG__", &png.display().to_string());
        let body = format!(
            "#!/bin/sh\n\
             echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"swipe\"'*)\n\
                   printf '%s\\n' '{reply}'\n\
                   ;;\n\
                 *'\"cmd\":\"tree\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}}'\n\
                   ;;\n\
               esac\n\
             done\n",
            png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[test]
    fn swipe_strict_settle_timeout_is_not_a_pass() {
        use crate::engine::art::tests::art_bin_env_lock;
        let dir = fb2_scratch("serve-swipe-timeout");
        let script = serve_write_swipe_script(
            &dir,
            r#"{"ok":true,"cmd":"swipe","frame_seq":1,"probe_seq":1,"md5":"m1","png":"__PNG__","tree":{"nodes":[{"class":"android.widget.TextView","text":"Counter","bounds":"[0,0][100,100]","visible":true,"window":"main"}]},"gesture":{"seqs":[1,2],"acks":[{"seq":1,"handled":true,"latency_us":10},{"seq":2,"handled":true,"latency_us":10}]},"settle":{"mode":"strict","settled":false,"bound":"timeout","reason":"newer-store","first_change_ms":442,"pixels_changed":true}}"#,
        );
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let reply = engine.call_art(
            "r",
            "s_serve",
            &held,
            "raydo_swipe",
            &json!({"from":{"x":1,"y":1},"to":{"x":2,"y":2},"settle":"strict","settle_timeout_ms":100}),
            &[],
        );
        assert!(!reply.ok(), "{reply:?}");
        let error = reply.error().expect("error envelope");
        assert_eq!(error.code, ErrorCode::Timeout, "{error:?}");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "settle_timeout");
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swipe_expect_change_fails_when_the_frame_did_not_change() {
        use crate::engine::art::tests::art_bin_env_lock;
        let dir = fb2_scratch("serve-swipe-expect-change");
        let script = serve_write_swipe_script(
            &dir,
            r#"{"ok":true,"cmd":"swipe","frame_seq":1,"probe_seq":1,"md5":"m1","png":"__PNG__","tree":{"nodes":[{"class":"android.widget.TextView","text":"Counter","bounds":"[0,0][100,100]","visible":true,"window":"main"}]},"gesture":{"seqs":[1,2],"acks":[{"seq":1,"handled":true,"latency_us":10},{"seq":2,"handled":true,"latency_us":10}]},"settle":{"mode":"strict","settled":true,"bound":"strict-event","pixels_changed":false}}"#,
        );
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let reply = engine.call_art(
            "r",
            "s_serve",
            &held,
            "raydo_swipe",
            &json!({"from":{"x":1,"y":1},"to":{"x":2,"y":2},"expect_change":true}),
            &[],
        );
        assert!(!reply.ok(), "{reply:?}");
        let error = reply.error().expect("error envelope");
        assert_eq!(error.code, ErrorCode::AssertionFailed, "{error:?}");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "expect_change");
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_press_rejects_out_of_range_duration_and_selector_with_point() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        let dir = fb2_scratch("serve-long-press-validation");
        let script = fake_art_binary(&dir);
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let too_long = engine.call_art(
            "r",
            "s_serve",
            &held,
            "raydo_action",
            &json!({"action":{"kind":"long_press","x":1,"y":2,"duration_ms":30001}}),
            &[],
        );
        assert_eq!(
            too_long.error().map(|error| error.code),
            Some(ErrorCode::InvalidArgument),
            "{too_long:?}"
        );
        let both = engine.call_art(
            "r",
            "s_serve",
            &held,
            "raydo_action",
            &json!({"action":{"kind":"long_press","selector":{"id":"inc"},"x":1,"y":2}}),
            &[],
        );
        assert_eq!(
            both.error().map(|error| error.code),
            Some(ErrorCode::InvalidArgument),
            "{both:?}"
        );
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_scope_is_honoured_and_invalid_scope_is_refused_before_destruction() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-scope");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let app_data = session
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_scope", &held, &held.session.lock().unwrap());
        let guest_token = held.guest_token();

        let invalid = engine.call_art(
            "r",
            "s_scope",
            &held,
            "raydo_reset",
            &json!({"scope": "bogus"}),
            &[],
        );
        assert!(!invalid.ok());
        assert_eq!(
            invalid.error().unwrap().code,
            ErrorCode::InvalidArgument,
            "{invalid:?}"
        );
        assert_eq!(held.guest_token(), guest_token);
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let numeric = engine.call_art(
            "r",
            "s_scope",
            &held,
            "raydo_reset",
            &json!({"scope": 7}),
            &[],
        );
        assert_eq!(numeric.error().unwrap().code, ErrorCode::InvalidArgument);
        let null_scope = engine.call_art(
            "r",
            "s_scope",
            &held,
            "raydo_reset",
            &json!({"scope": null}),
            &[],
        );
        assert_eq!(null_scope.error().unwrap().code, ErrorCode::InvalidArgument);
        assert_eq!(held.guest_token(), guest_token);
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let task = engine.call_art(
            "r",
            "s_scope",
            &held,
            "raydo_reset",
            &json!({"scope": "task"}),
            &[],
        );
        assert!(task.ok(), "{task:?}");
        assert_eq!(task.result().unwrap()["scope"], json!("task"));
        assert_eq!(task.result().unwrap()["data_cleared"], json!(false));
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        for scope in ["app", "data", "all"] {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, b"clear").unwrap();
            let reply = engine.call_art(
                "r",
                "s_scope",
                &held,
                "raydo_reset",
                &json!({"scope": scope}),
                &[],
            );
            assert!(reply.ok(), "{reply:?}");
            assert_eq!(reply.result().unwrap()["scope"], json!(scope));
            assert_eq!(reply.result().unwrap()["data_cleared"], json!(true));
            assert!(!state.exists(), "scope {scope} must clear app data");
        }

        held.session.lock().unwrap().close().expect("close");
        assert!(!app_data.exists(), "close removes session app-data");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_guest_allows_a_different_apk_in_the_same_session_id() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-launch-dead-different-apk");
        let script = fake_art_binary(&dir);
        let apk_a = dir.join("first.apk");
        let apk_b = dir.join("second.apk");
        std::fs::write(&apk_a, b"not-a-real-apk-a").unwrap();
        std::fs::write(&apk_b, b"not-a-real-apk-b").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);
        let base = json!({"request_id": "r1", "session_id": "s_switch"});

        let first = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk_a, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(first.ok(), "{first:?}");

        let live_refusal = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk_b, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert_eq!(
            live_refusal.error().unwrap().code,
            ErrorCode::InvalidArgument,
            "{live_refusal:?}"
        );
        let message = &live_refusal.error().unwrap().message;
        assert!(message.contains("raydo session destroy"), "{message}");
        assert_eq!(
            live_refusal.error().unwrap().hint.as_str().contains("raydo session destroy"),
            true
        );
        assert_eq!(
            engine.held("s_switch").expect("held").apk(),
            std::fs::canonicalize(&apk_a).unwrap()
        );

        let held = engine.held("s_switch").expect("held");
        held.session.lock().unwrap().close().expect("close old guest");

        let replaced = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk_b, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(replaced.ok(), "{replaced:?}");
        let result = replaced.result().unwrap();
        assert_eq!(
            result["replaced_guest"]["previous_apk"],
            json!(std::fs::canonicalize(&apk_a).unwrap().display().to_string()),
            "{result}"
        );
        assert_eq!(
            engine.held("s_switch").expect("held").apk(),
            std::fs::canonicalize(&apk_b).unwrap()
        );
        engine.held("s_switch").unwrap().session.lock().unwrap().close().expect("close");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_relaunch_is_honest_and_replace_restarts_the_task() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-launch-reuse");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);
        let base = json!({"request_id": "r1", "session_id": "s_live"});

        let first = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(first.ok(), "{first:?}");
        assert_eq!(first.result().unwrap()["reused_live_session"], json!(false));
        assert_eq!(first.result().unwrap()["relaunch"], json!(false));
        let app_data = engine
            .held("s_live")
            .expect("held session")
            .session
            .lock()
            .unwrap()
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        assert_eq!(first.result().unwrap()["data_preserved"], json!(false));
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();

        let reused = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(reused.ok(), "{reused:?}");
        assert_eq!(reused.result().unwrap()["reused_live_session"], json!(true));
        assert_eq!(reused.result().unwrap()["relaunch"], json!(false));

        let bad = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk, "replace": "yes"}),
            &ctx,
        );
        assert_eq!(bad.error().unwrap().code, ErrorCode::InvalidArgument);

        let replaced = engine.call(
            "raydo_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false, "replace": true}),
            &ctx,
        );
        assert!(replaced.ok(), "{replaced:?}");
        assert_eq!(replaced.result().unwrap()["reused_live_session"], json!(false));
        assert_eq!(replaced.result().unwrap()["relaunch"], json!(true));
        assert_eq!(replaced.result().unwrap()["data_preserved"], json!(true));
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let destroyed = engine.call("raydo_destroy", &json!({"base": base}), &ctx);
        assert!(destroyed.ok(), "{destroyed:?}");
        assert!(!app_data.exists(), "destroy removes session app-data");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The app shows "Second" while the launch waits. The reply is about the
    /// screen at the end of the wait, on a fresh, a reused and a replaced guest.
    #[test]
    fn a_stable_for_launch_answers_with_the_screen_at_its_end() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-stable-for");
        let script = dir.join("fake-raydo-art-stable.sh");
        let node = |text: &str| {
            format!(
                r#"{{"class":"android.widget.TextView","text":"{text}","bounds":"[0,0][100,100]","visible":true,"window":"main"}}"#
            )
        };
        let reply = |seq: u32, text: &str| {
            format!(
                r#"{{"ok":true,"cmd":"tree","frame_seq":{seq},"probe_seq":{seq},"pixels":false,"settle":{{"mode":"strict","settled":true,"bound":"strict-event"}},"tree":{{"nodes":[{}]}}}}"#,
                node(text)
            )
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 echo '{}'\n\
                 start=$(date +%s%N)\n\
                 while IFS= read -r line; do\n\
                   case \"$line\" in\n\
                     *'\"cmd\":\"tree\"'*)\n\
                       if [ $(( $(date +%s%N) - start )) -lt 200000000 ]; then echo '{}'; else echo '{}'; fi ;;\n\
                     *'\"cmd\":\"close\"'*) echo '{}'; exit 0 ;;\n\
                     *) echo '{}' ;;\n\
                   esac\n\
                 done\n",
                r#"{"ok":true,"cmd":"ready","package":"dev.test","activity":"dev.test/.Main","width":1080,"height":2400,"density":420}"#,
                reply(1, "First"),
                reply(2, "Second"),
                r#"{"ok":true,"cmd":"close"}"#,
                r#"{"ok":false,"code":"UNSUPPORTED_ANDROID_API","error":"unsupported"}"#,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);
        let launch = |id: &str, extra: Value| {
            let mut args = json!({
                "base": {"request_id": "r1", "session_id": id}, "apk": apk, "pixels": false,
            });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let reply = engine.call("raydo_launch", &args, &ctx);
            assert!(reply.ok(), "{reply:?}");
            reply.result().unwrap()["tree"].to_string()
        };
        assert!(launch("s_plain", json!({})).contains("First"));
        assert!(launch("s_stable", json!({"stable_for_ms": 400})).contains("Second"));
        assert!(launch("s_plain", json!({"stable_for_ms": 400})).contains("Second"));
        assert!(launch("s_plain", json!({"replace": true, "stable_for_ms": 400}))
            .contains("Second"));
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_task_finished_after_the_last_window_is_gone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-task-finished");
        let script = dir.join("fake-raydo-art-gone.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"key\"'*)\n\
                   echo '{\"ok\":true,\"cmd\":\"key\",\"frame_seq\":1,\"window_gone\":true,\"task_finished\":true,\"tree\":{\"nodes\":[],\"windows\":[]},\"gesture\":{\"seqs\":[1,2],\"acks\":[],\"window_removed\":true},\"settle\":{\"mode\":\"strict\",\"settled\":true,\"bound\":\"window-gone\",\"task_finished\":true,\"window_gone\":true}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{\"ok\":true,\"cmd\":\"close\"}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n\
                   ;;\n\
               esac\n\
             done\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = crate::engine::art::tests::art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.key("back").expect("key finishes the task");
        assert!(session.task_finished());
        let status = status_value(&session);
        assert_eq!(status["launched"], json!(false));
        assert_eq!(status["reason"], json!("task_finished"));
        assert_eq!(status["task_finished"], json!(true));
        session.close().expect("clean close");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `raydo_reset` replaces the guest, so a control op validated against the
    /// old one (`expected_launch_token`) is refused, including one that was
    /// already waiting for the session when the reset ran.
    #[test]
    fn a_reset_refuses_control_ops_bound_to_the_replaced_guest() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-token");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_reset", &held, &held.session.lock().unwrap());
        let published = || -> String {
            let reads = crate::live_registry::read_entries(&dir.join("live"));
            assert_eq!(reads.len(), 1);
            reads[0].doc["launch_token"].as_str().unwrap().to_string()
        };
        let ctl_env = |token: &str| {
            engine.call_art(
                "r",
                "s_reset",
                &held,
                "raydo_service_ctl",
                &json!({"module": "intents", "op": "list", "expected_launch_token": token}),
                &[],
            )
        };
        let ctl = |token: &str| serde_json::to_string(&ctl_env(token)).unwrap();
        let first = published();
        let first_reply = ctl_env(&first);
        assert!(first_reply.ok(), "{first_reply:?}");

        // A refused reset leaves the guest, and its identity, alone.
        let refused = engine.call_art(
            "r",
            "s_reset",
            &held,
            "raydo_reset",
            &json!({"settle": "content"}),
            &[],
        );
        assert!(!refused.ok());
        assert_eq!(published(), first);

        let reset = engine.call_art("r", "s_reset", &held, "raydo_reset", &json!({}), &[]);
        assert!(reset.ok(), "{reset:?}");
        let second = published();
        assert_ne!(second, first);
        assert_eq!(second, held.guest_token());
        assert!(ctl(&first).contains("SESSION_REPLACED"));
        let second_reply = ctl_env(&second);
        assert!(second_reply.ok(), "{second_reply:?}");

        // An op that arrives while the session is busy resetting.
        std::thread::scope(|scope| {
            let mut session = held.session.lock().unwrap();
            let waiting = scope.spawn(|| ctl(&second));
            std::thread::sleep(std::time::Duration::from_millis(200));
            engine
                .reset_guest("s_reset", &held, &mut session, &json!({}))
                .expect("reset");
            drop(session);
            assert!(waiting.join().unwrap().contains("SESSION_REPLACED"));
        });

        // A destroyed entry is not recreated by a late republish.
        let _ = engine
            .live
            .remove_if_token("s_reset", held.published_guest_token().as_deref());
        engine
            .reset_guest(
                "s_reset",
                &held,
                &mut held.session.lock().unwrap(),
                &json!({}),
            )
            .expect("reset");
        assert!(crate::live_registry::read_entries(&dir.join("live")).is_empty());

        held.session.lock().unwrap().close().expect("close");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_recovers_live_registry_after_failed_publication() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-reset-recover");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_rec", &held, &held.session.lock().unwrap());
        let published = || -> String {
            let reads = crate::live_registry::read_entries(&live_dir);
            assert_eq!(reads.len(), 1);
            reads[0].doc["launch_token"].as_str().unwrap().to_string()
        };
        let first = published();

        // Fail registry writes during reset: active guest_token must still
        // rotate (refusing `first`), while `published_guest_token` stays `first`.
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reset1 = engine.call_art("r", "s_rec", &held, "raydo_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reset1.ok(), "{reset1:?}");
        let second_active = held.guest_token();
        assert_ne!(second_active, first);
        assert_eq!(published(), first);
        let stale_reply = engine.call_art(
            "r",
            "s_rec",
            &held,
            "raydo_service_ctl",
            &json!({"module": "intents", "op": "list", "expected_launch_token": first}),
            &[],
        );
        assert!(serde_json::to_string(&stale_reply)
            .unwrap()
            .contains("SESSION_REPLACED"));

        // Once writes recover, a subsequent reset compares against `first` and
        // replaces the stale entry on disk.
        let reset2 = engine.call_art("r", "s_rec", &held, "raydo_reset", &json!({}), &[]);
        assert!(reset2.ok(), "{reset2:?}");
        let third = published();
        assert_ne!(third, first);
        assert_ne!(third, second_active);
        assert_eq!(third, held.guest_token());

        // A failed reset immediately before destroy must still remove the disk entry.
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reset3 = engine.call_art("r", "s_rec", &held, "raydo_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reset3.ok(), "{reset3:?}");
        assert_eq!(published(), third);
        engine
            .art
            .lock()
            .unwrap()
            .insert("s_rec".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_rec", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_reset_removes_old_live_entry_without_publishing_closed_session() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-fail");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_fail_reset", &held, &held.session.lock().unwrap());
        let initial_token = held.guest_token();
        assert_eq!(crate::live_registry::read_entries(&live_dir).len(), 1);

        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"ok\":false,\"code\":\"ART_CRASH\",\"error\":\"relaunch failed\"}'\nexit 1\n",
        )
        .unwrap();

        let reset = engine.call_art("r", "s_fail_reset", &held, "raydo_reset", &json!({}), &[]);
        assert!(!reset.ok(), "relaunch failure must fail raydo_reset");
        assert_ne!(held.guest_token(), initial_token);
        assert_eq!(held.published_guest_token_state(), PublishedGuestToken::Gone);
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_reset_retains_published_token_when_registry_removal_fails() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-reset-rm-err");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_rm_err", &held, &held.session.lock().unwrap());
        let initial_token = held.guest_token();

        let bad_script = dir.join("bad-art");
        std::fs::write(&bad_script, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad_script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("RAYDO_ART_BIN", &bad_script);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

        let reset = engine.call_art("r", "s_rm_err", &held, "raydo_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!reset.ok(), "relaunch failure must fail raydo_reset");
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(initial_token)
        );
        assert_eq!(crate::live_registry::read_entries(&live_dir).len(), 1);

        engine
            .art
            .lock()
            .unwrap()
            .insert("s_rm_err".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_rm_err", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_retains_published_token_on_registry_read_parse_error() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-parse-err");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: Mutex::new(apk.clone()),
            splits: Vec::new(),
            split_report: None,
            _split_extract_dir: None,
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_parse_err", &held, &held.session.lock().unwrap());
        let entry_path = live_dir.join(engine.live.file_name("s_parse_err", std::process::id()));
        let original_text = std::fs::read_to_string(&entry_path).unwrap();
        let first_token = held.guest_token();

        std::fs::write(&entry_path, b"{truncated").unwrap();
        let reset1 = engine.call_art("r", "s_parse_err", &held, "raydo_reset", &json!({}), &[]);
        assert!(reset1.ok(), "{reset1:?}");
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(first_token.clone())
        );

        std::fs::write(&entry_path, &original_text).unwrap();
        let reset2 = engine.call_art("r", "s_parse_err", &held, "raydo_reset", &json!({}), &[]);
        assert!(reset2.ok(), "{reset2:?}");
        let second_token = held.guest_token();
        assert_ne!(second_token, first_token);
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(second_token.clone())
        );
        let reads = crate::live_registry::read_entries(&live_dir);
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].doc["launch_token"].as_str(), Some(second_token.as_str()));

        engine
            .art
            .lock()
            .unwrap()
            .insert("s_parse_err".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_parse_err", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_call_ctx(dir: &Path) -> CallContext {
        CallContext {
            cancel: raydo_mcp::CancelToken::new(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
            wall_budget_ms: 30_000,
            budget: raydo_protocol::ResourceBudget::default(),
            allowed_roots: vec![dir.to_path_buf()],
            artifacts_dir: dir.to_path_buf(),
            max_arg_chars: 8 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
        }
    }

    #[test]
    fn failed_art_launch_and_rn_true_do_not_misreport_rust_vm_frozen() {
        let dir = fb2_scratch("serve-engine-fail");
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);

        // Plain failed ART launch followed by raydo_status & raydo_destroy.
        let launch = engine.call(
            "raydo_launch",
            &json!({"base": {"request_id": "r1", "session_id": "s_fail"}, "apk": "/nonexistent/app.apk"}),
            &ctx,
        );
        assert!(!launch.ok());
        let launch_details = launch.error().unwrap().details.as_ref().unwrap();
        assert_eq!(launch_details["engine"], json!(ENGINE_ART));
        assert_eq!(launch_details["engine_frozen"], json!(false));

        let status = engine.call(
            "raydo_status",
            &json!({"base": {"request_id": "r2", "session_id": "s_fail"}}),
            &ctx,
        );
        assert!(!status.ok());
        assert_eq!(status.error().unwrap().code, ErrorCode::SessionNotFound);
        let status_details = status.error().unwrap().details.as_ref().unwrap();
        assert_eq!(status_details["engine"], json!(ENGINE_ART));
        assert_eq!(status_details["engine_frozen"], json!(false));

        let destroy = engine.call(
            "raydo_destroy",
            &json!({"base": {"request_id": "r3", "session_id": "s_fail"}}),
            &ctx,
        );
        assert!(destroy.ok());
        let destroy_result = destroy.result().unwrap();
        assert_eq!(destroy_result["engine"], json!(ENGINE_ART));
        assert_eq!(destroy_result["engine_frozen"], json!(false));
        assert_eq!(destroy_result["already_absent"], json!(true));
        assert!(destroy_result.get("note").is_none(), "{destroy_result}");

        // `rn: true` on default ART engine routes to ART (not legacy `rn-bridge-probe.dex`).
        let rn_launch = engine.call(
            "raydo_launch",
            &json!({"base": {"request_id": "r4", "session_id": "s_rn"}, "apk": "/nonexistent/rn.apk", "rn": true}),
            &ctx,
        );
        assert!(!rn_launch.ok());
        let rn_details = rn_launch.error().unwrap().details.as_ref().unwrap();
        assert_eq!(rn_details["engine"], json!(ENGINE_ART));
        assert_eq!(rn_details["engine_frozen"], json!(false));

        let rn_status = engine.call(
            "raydo_status",
            &json!({"base": {"request_id": "r5", "session_id": "s_rn"}}),
            &ctx,
        );
        assert!(!rn_status.ok());
        assert_eq!(rn_status.error().unwrap().code, ErrorCode::SessionNotFound);
        assert_eq!(
            rn_status.error().unwrap().details.as_ref().unwrap()["engine"],
            json!(ENGINE_ART)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_child_route_preserves_label_and_failed_legacy_launch_clears_route() {
        let dir = fb2_scratch("serve-engine-legacy");
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);

        // Failed legacy native-child launch must not leave Route::Legacy behind.
        let failed_legacy = engine.call(
            "raydo_launch",
            &json!({
                "base": {"request_id": "r1", "session_id": "s_leg_fail"},
                "apk": "/nonexistent/app.apk",
                "engine": "rust-vm",
                "flutter": true
            }),
            &ctx,
        );
        assert!(!failed_legacy.ok());
        assert!(engine.route_of("s_leg_fail").is_none());

        // Stored Route::Legacy { native_child: true } preserves ENGINE_NATIVE_CHILD on follow-ups.
        engine.set_route("s_nc", Route::Legacy { native_child: true });
        let status = engine.call(
            "raydo_status",
            &json!({"base": {"request_id": "r2", "session_id": "s_nc"}}),
            &ctx,
        );
        assert!(status.ok());
        assert_eq!(
            status.result().unwrap()["engine"],
            json!(ENGINE_NATIVE_CHILD)
        );
        assert_eq!(status.result().unwrap()["engine_frozen"], json!(false));

        let destroy = engine.call(
            "raydo_destroy",
            &json!({"base": {"request_id": "r3", "session_id": "s_nc"}}),
            &ctx,
        );
        assert!(destroy.ok());
        assert_eq!(
            destroy.result().unwrap()["engine"],
            json!(ENGINE_NATIVE_CHILD)
        );
        assert_eq!(destroy.result().unwrap()["engine_frozen"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// METRO6: polling `raydo_logs` on the same error asks Metro once. The work
    /// is done by `PendingRn::finish`, which has no session to hold.
    #[test]
    fn repeated_log_polls_symbolicate_one_error_once() {
        use super::PendingRn;
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(0));
        let count = Arc::clone(&requests);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while !raw.ends_with(b"]}") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                *count.lock().unwrap() += 1;
                let body =
                    json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]}).to_string();
                let _ = stream.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            }
        });
        let record = |seq, tag: &str, message: String| raydo_verify::backend::LogRecord {
            seq,
            timestamp_ms: seq,
            level: LogLevel::Error,
            tag: tag.to_string(),
            message,
        };
        assert!(
            PendingRn::from_records(&[record(1, "RaydoFixture", "Error: x".into())], None, &[])
                .is_none()
        );

        let thrown = |seq| {
            record(
                seq,
                "ReactNativeJS",
                format!("TypeError: x\n    at onPress (http://localhost:{port}/index.bundle?platform=android:1:120)"),
            )
        };
        let memo = Mutex::default();
        let poll_with = |records: &[raydo_verify::backend::LogRecord], configured, opened: &[u16]| {
            let mut reply = json!({});
            PendingRn::from_records(records, configured, opened)
                .expect("a React Native error")
                .finish(&memo, &mut reply);
            reply["rn"]["js_error"].clone()
        };
        // Guest log URL alone never authorizes a host request.
        let denied = poll_with(&[thrown(1)], None, &[]);
        assert_eq!(denied["symbolicated"], json!(false));
        assert_eq!(*requests.lock().unwrap(), 0);
        // Same occurrence on a different record seq is unauthorized if another port is opened.
        let wrong_port = poll_with(&[thrown(9)], Some(port + 1), &[port + 1]);
        assert_eq!(wrong_port["symbolicated"], json!(false));
        assert_eq!(*requests.lock().unwrap(), 0);

        // Authorized via host-configured `debug_http_host` (or opened `hostport`): asked once.
        let first = poll_with(&[thrown(1)], Some(port), &[]);
        assert_eq!(first["symbolicated"], json!(true), "{first}");
        assert_eq!(first["frames"][0]["file"], json!("App.js"));
        assert_eq!(poll_with(&[thrown(1)], Some(port), &[]), first);
        assert_eq!(*requests.lock().unwrap(), 1);
        // A later informational log naming another Metro never redirects the selected error.
        let later_hint = record(
            2,
            "ReactNative",
            format!("Loading from http://localhost:{}/index.bundle", port + 1),
        );
        let with_later = poll_with(&[thrown(1), later_hint], Some(port), &[port, port + 1]);
        assert_eq!(with_later, first);
        assert_eq!(*requests.lock().unwrap(), 1);
        // The same text thrown again is a new occurrence (authorized via opened hostport).
        let second = poll_with(&[thrown(1), thrown(3)], None, &[port]);
        assert_eq!(second["symbolicated"], json!(true));
        assert_eq!(*requests.lock().unwrap(), 2);
    }

    /// A frame that names no server is never mapped against a port the session
    /// merely opened: only the configured `debug_http_host` may answer for it.
    #[test]
    fn a_bare_bundle_frame_is_not_mapped_against_an_opened_port() {
        use super::PendingRn;
        use std::sync::Mutex;

        let (port, asked, release) = gated_metro();
        release.send(()).unwrap();
        let record = raydo_verify::backend::LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: "TypeError: x\n    at onPress (index.bundle:1:120)".to_string(),
        };
        let memo = Mutex::default();
        let poll = |configured, opened: &[u16]| {
            let mut reply = json!({});
            PendingRn::from_records(std::slice::from_ref(&record), configured, opened)
                .expect("a React Native error")
                .finish(&memo, &mut reply);
            reply["rn"]["js_error"].clone()
        };

        let unconfigured = poll(None, &[port]);
        assert_eq!(unconfigured["symbolicated"], json!(false), "{unconfigured}");
        assert_eq!(unconfigured["frames"][0]["file"], json!("index.bundle"));
        assert_eq!(unconfigured["frames"][0]["line"], json!(1));
        let reason = unconfigured["symbolication_reason"].as_str().unwrap();
        assert!(reason.contains("no configured `debug_http_host`"), "{reason}");
        assert!(asked.try_recv().is_err(), "metro was asked");

        // a fresh memo: the failure above is otherwise replayed for a while
        let memo = Mutex::default();
        let mut reply = json!({});
        PendingRn::from_records(std::slice::from_ref(&record), Some(port), &[])
            .expect("a React Native error")
            .finish(&memo, &mut reply);
        let mapped = &reply["rn"]["js_error"];
        assert_eq!(mapped["symbolicated"], json!(true), "{mapped}");
        assert_eq!(mapped["frames"][0]["file"], json!("App.js"));
        asked.try_recv().expect("metro was asked");
    }

    /// One `/symbolicate` answer, sent only once the returned sender fires; the
    /// receiver fires when the request has arrived.
    fn gated_metro() -> (
        u16,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head);
            let _ = asked_tx.send(());
            let _ = released.recv_timeout(std::time::Duration::from_secs(10));
            let body =
                json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]}).to_string();
            let _ = stream.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                    .as_bytes(),
            );
        });
        (port, asked, release)
    }

    /// METRO6: a `memo` held past the budget never holds an `raydo_logs` poll,
    /// before the Metro request or after it.
    #[test]
    fn pending_rn_finish_gives_up_on_a_busy_memo_at_its_deadline() {
        use super::PendingRn;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let record = |port| {
            raydo_verify::backend::LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: format!("TypeError: x\n    at onPress (http://localhost:{port}/index.bundle?platform=android:1:120)"),
        }
        };
        let wait = Duration::from_secs(5);
        let poll = |memo: Arc<Mutex<raydo_verify::symbolicate::SymbolicationMemo>>, port, budget| {
            let (done, reply) = std::sync::mpsc::channel();
            let line = record(port);
            std::thread::spawn(move || {
                let mut reply = json!({});
                PendingRn::from_records(&[line], Some(port), &[])
                    .unwrap()
                    .finish_within(budget, &memo, &mut reply);
                let _ = done.send(reply);
            });
            reply
        };

        // held before the poll: no request, an honest reason, back on time
        let (port, asked, _release) = gated_metro();
        let memo = Arc::new(Mutex::new(
            raydo_verify::symbolicate::SymbolicationMemo::default(),
        ));
        let held = memo.lock().unwrap();
        let started = Instant::now();
        let reply = poll(Arc::clone(&memo), port, Duration::from_millis(100))
            .recv_timeout(wait)
            .expect("the poll returns while the memo is still held");
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(reply["rn"]["js_error"]["symbolicated"], json!(false));
        assert!(reply["rn"]["js_error"]["symbolication_reason"]
            .as_str()
            .unwrap()
            .contains("memo stayed busy"));
        assert!(asked.try_recv().is_err(), "Metro is not asked after the budget");
        drop(held);

        // taken while Metro is being asked: the answer still arrives on time
        let (port, asked, release) = gated_metro();
        let reply = poll(Arc::clone(&memo), port, Duration::from_millis(1500));
        asked.recv_timeout(wait).expect("Metro asked");
        let held = memo.lock().unwrap();
        release.send(()).unwrap();
        let reply = reply
            .recv_timeout(wait)
            .expect("the poll returns while the memo is still held");
        assert_eq!(reply["rn"]["js_error"]["symbolicated"], json!(true), "{reply}");
        drop(held);
    }

    /// METRO6: `PendingRn::finish` starts the budget before locking `memo` and
    /// releases `memo` before talking to Metro, so a memo hit never waits behind
    /// another poll's slow Metro request.
    #[test]
    fn pending_rn_finish_does_not_hold_memo_lock_across_metro_io() {
        use super::PendingRn;
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        // A Metro that says when it was asked and answers only when released.
        let (slow_port, slow_asked, release_slow) = gated_metro();

        let fast_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let fast_port = fast_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in fast_listener.incoming().flatten() {
                let body = json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]})
                    .to_string();
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });

        let record = |seq, p| {
            raydo_verify::backend::LogRecord {
            seq,
            timestamp_ms: seq,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: format!("TypeError: x\n    at onPress (http://localhost:{p}/index.bundle?platform=android:1:120)"),
        }
        };

        let memo = Arc::new(Mutex::new(
            raydo_verify::symbolicate::SymbolicationMemo::default(),
        ));
        let mut warm_reply = json!({});
        PendingRn::from_records(&[record(1, fast_port)], Some(fast_port), &[])
            .unwrap()
            .finish(&memo, &mut warm_reply);
        assert_eq!(warm_reply["rn"]["js_error"]["symbolicated"], json!(true));

        let slow_memo = Arc::clone(&memo);
        let (slow_done, slow_reply) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reply = json!({});
            let mut pending =
                PendingRn::from_records(&[record(2, slow_port)], Some(slow_port), &[]).unwrap();
            pending.symbolicator.timeout = std::time::Duration::from_secs(10);
            pending.finish(&slow_memo, &mut reply);
            let _ = slow_done.send(reply);
        });
        let wait = std::time::Duration::from_secs(5);
        slow_asked.recv_timeout(wait).expect("the slow poll reached Metro");
        let started = std::time::Instant::now();
        let mut hit_reply = json!({});
        PendingRn::from_records(&[record(1, fast_port)], Some(fast_port), &[])
            .unwrap()
            .finish(&memo, &mut hit_reply);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
        assert_eq!(hit_reply["rn"]["js_error"]["symbolicated"], json!(true));
        assert!(slow_reply.try_recv().is_err(), "the slow poll is still waiting for Metro");
        release_slow.send(()).unwrap();
        let slow = slow_reply.recv_timeout(wait).expect("the released poll ends");
        assert_eq!(slow["rn"]["js_error"]["symbolicated"], json!(true), "{slow}");
    }

    #[test]
    fn guest_token_rotation_rejects_stale_token_with_session_replaced() {
        let initial_token = new_launch_token();
        let token_slot = Mutex::new(initial_token.clone());

        // Matching token is accepted (idempotent launch retains the same guest token).
        let ok = check_expected_launch_token(
            "req-1",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "raydo_annotations",
            &json!({ "expected_launch_token": initial_token }),
        );
        assert!(ok.is_none(), "matching token must be accepted");

        // Omitting expected_launch_token is also accepted for direct MCP callers.
        let omitted = check_expected_launch_token(
            "req-2",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "raydo_annotations",
            &json!({}),
        );
        assert!(omitted.is_none(), "missing expected_launch_token must be accepted");

        // Simulate raydo_reset rotating the guest token under the session lock.
        let rotated_token = new_launch_token();
        assert_ne!(initial_token, rotated_token);
        *token_slot.lock().unwrap() = rotated_token.clone();

        // Stale pre-reset token is rejected with SESSION_REPLACED.
        let rejected = check_expected_launch_token(
            "req-3",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "raydo_annotations",
            &json!({ "expected_launch_token": initial_token }),
        )
        .expect("stale pre-reset token must be rejected");
        assert!(!rejected.ok());
        let err = rejected.error().expect("error envelope");
        assert_eq!(err.code, ErrorCode::SessionNotFound);
        assert!(
            err.message.contains("SESSION_REPLACED"),
            "expected SESSION_REPLACED message, got: {}",
            err.message
        );
        assert_eq!(
            err.details.as_ref().unwrap()["reason"],
            json!("SESSION_REPLACED")
        );

        // Fresh post-reset token is accepted.
        let accepted = check_expected_launch_token(
            "req-4",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "raydo_annotations",
            &json!({ "expected_launch_token": rotated_token }),
        );
        assert!(accepted.is_none(), "post-reset token must be accepted");
    }
    #[test]
    fn type_checks_focus_on_the_fresh_post_action_tree() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-type-fresh-tree");
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-type-art.sh");
        let body = format!(
            "#!/bin/sh\n\
echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
while IFS= read -r line; do\n\
  case \"$line\" in\n\
    *'\"cmd\":\"tree\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{png}\",\"tree\":{{\"nodes\":[{{\"id\":\"field\",\"class\":\"android.widget.EditText\",\"text\":\"\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"focused\":true,\"window\":\"main\",\"children\":[]}}]}}}}'\n\
      ;;\n\
    *'\"cmd\":\"type_text\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"type_text\",\"frame_seq\":2,\"probe_seq\":2,\"md5\":\"m2\",\"png\":\"{png}\",\"tree\":{{\"nodes\":[{{\"id\":\"field\",\"class\":\"android.widget.EditText\",\"text\":\"\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"focused\":false,\"window\":\"main\",\"children\":[]}}]}},\"gesture\":{{\"seqs\":[1],\"acks\":[{{\"seq\":1,\"handled\":false,\"latency_us\":10}}]}},\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"event\",\"first_change_ms\":1}}}}'\n\
      ;;\n\
    *'\"cmd\":\"close\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
      exit 0\n\
      ;;\n\
    *)\n\
      echo '{{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}}'\n\
      ;;\n\
  esac\n\
done\n",
            png = png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();

        let _guard = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.frame().expect("bind focused pre-action tree");
        let error = type_text(&mut session, &json!({"text": "abc"}), &[])
            .expect_err("focus lost after typing must not pass");
        assert_eq!(error.code(), ErrorCode::InputNotHandled);
        let details = error.to_protocol_error().details.expect("details");
        assert_eq!(details["focused_node"], Value::Null);
        assert_eq!(details["acks"][0]["handled"], json!(false));

        let empty = type_text(&mut session, &json!({"text": ""}), &[])
            .expect_err("empty text is a caller error");
        assert_eq!(empty.code(), ErrorCode::InvalidArgument);
        let details = empty.to_protocol_error().details.expect("details");
        assert_eq!(details["field"], json!("text"));

        let _ = session.close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settle_timeout_ms_rejects_zero_negative_and_non_integer_values() {
        for bad in [
            json!({"settle_timeout_ms": 0}),
            json!({"settle_timeout_ms": -5}),
            json!({"settle_timeout_ms": 1.5}),
            json!({"settle_timeout_ms": "10"}),
        ] {
            let error = settle_timeout_arg(&bad).expect_err(&format!("{bad} must be rejected"));
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad}");
            let details = error.to_protocol_error().details.expect("details");
            assert_eq!(details["field"], json!("settle_timeout_ms"), "{bad}");
            assert!(details["reason"].as_str().is_some(), "{bad}: {details}");
        }
        let too_large = settle_timeout_arg(&json!({"settle_timeout_ms": 900000}))
            .expect_err("above the schema maximum must be rejected");
        assert_eq!(too_large.code(), ErrorCode::InvalidArgument);
        let details = too_large.to_protocol_error().details.expect("details");
        assert_eq!(details["field"], json!("settle_timeout_ms"));
        assert_eq!(
            settle_timeout_arg(&json!({})).unwrap(),
            None
        );
        assert_eq!(
            settle_timeout_arg(&json!({"settle_timeout_ms": null})).unwrap(),
            None
        );
        assert_eq!(
            settle_timeout_arg(&json!({"settle_timeout_ms": 200})).unwrap(),
            Some(200)
        );
    }

    #[test]
    fn nested_action_from_file_is_treated_as_secret_file_input() {
        assert!(secret_file_input(&json!({"from_file": "/allowed/a.txt"})));
        assert!(secret_file_input(
            &json!({"action": {"kind": "type", "from_file": "/allowed/a.txt"}})
        ));
        assert!(!secret_file_input(&json!({"from_file": null})));
        assert!(!secret_file_input(
            &json!({"action": {"kind": "type", "from_file": null}})
        ));
        assert!(!secret_file_input(&json!({"action": {"kind": "type", "clear": true}})));
        assert!(!secret_file_input(&json!({"action": {"kind": "tap"}})));
    }

    #[test]
    fn corrupt_final_dump_is_invalid_evidence_not_an_empty_buffer() {
        let dir = repo_root_for_test().join(format!(
            "serve-corrupt-dump-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        std::fs::write(
            dir.join("art-frames/logd-final.jsonl"),
            "{\"seq\":1,\"tag\":\"t\",\"message\":\"ok\"}\nnot json\n",
        )
        .unwrap();
        let error = flush_logcat_from_final(&dir).expect_err("corrupt dump must fail");
        assert_eq!(error.reason, "dump_invalid", "{}", error.detail);
        assert!(!dir.join("logs/logcat.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_display_argument_validation() {
        assert_eq!(display_override_arg(&json!({})).unwrap(), None);
        assert_eq!(display_override_arg(&json!({"display": null})).unwrap(), None);
        let parsed = display_override_arg(&json!({"display": "1125x2436"}))
            .unwrap()
            .expect("plain display");
        assert_eq!(
            (parsed.width, parsed.height, parsed.density_dpi),
            (1125, 2436, 420)
        );
        let parsed = display_override_arg(&json!({"display": "1125x2436@420"}))
            .unwrap()
            .expect("density display");
        assert_eq!(parsed.width, 1125);
        assert_eq!(parsed.height, 2436);
        for bad in [
            json!({"display": ""}),
            json!({"display": "not-a-size"}),
            json!({"display": "0x2436"}),
            json!({"display": 1125}),
            json!({"display": ["1125x2436"]}),
        ] {
            let error = display_override_arg(&bad).expect_err("invalid display");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad}");
            let protocol = error.to_protocol_error();
            let details = protocol.details.expect("details");
            assert_eq!(details["field"], json!("display"), "{bad}");
        }
    }

    /// PiP: observe/observe_tree attach the launcher's `pip` snapshot only
    /// while a task is pinned, cache it on the session, and clear it when a
    /// later tree or screenshot reply has no `pip` key. Non-PiP replies keep
    /// their shape.
    #[test]
    fn observe_attaches_pip_snapshot_only_while_pinned_and_clears_when_absent() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;
        let dir = fb2_scratch("serve-observe-pip");
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let pip_path = dir.join("pip.json");
        let script = dir.join("fake-raydo-art-pip.sh");
        let body = r#"#!/bin/sh
echo '{"ok":true,"cmd":"ready","package":"dev.test","activity":"dev.test/.Main","width":1080,"height":2400,"density":420}'
seq=0
pipf='__PIP__'
png='__PNG__'
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"tree"'*)
      seq=$((seq+1))
      extra=''
      if [ -f "$pipf" ]; then extra=",\"pip\":$(cat "$pipf")"; fi
      printf '{"ok":true,"cmd":"tree","frame_seq":%d,"probe_seq":%d,"md5":"m%d","png":"%s","settle":{"mode":"strict","settled":true,"bound":"strict-event"},"tree":{"nodes":[{"class":"android.widget.TextView","text":"PiP","bounds":"[0,0][100,100]","visible":true,"window":"main"}]}%s}\n' "$seq" "$seq" "$seq" "$png" "$extra"
      ;;
    *'"cmd":"screenshot"'*)
      seq=$((seq+1))
      extra=''
      if [ -f "$pipf" ]; then extra=",\"pip\":$(cat "$pipf")"; fi
      printf '{"ok":true,"cmd":"screenshot","frame_seq":%d,"md5":"m%d","png":"%s","width":1080,"height":2400%s}\n' "$seq" "$seq" "$png" "$extra"
      ;;
    *'"cmd":"close"'*)
      echo '{"ok":true,"cmd":"close"}'
      exit 0
      ;;
    *)
      echo '{"ok":false,"code":"BAD_REQUEST","error":"no"}'
      ;;
  esac
done
"#
        .replace("__PIP__", &pip_path.display().to_string())
        .replace("__PNG__", &png.display().to_string());
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let allowed = [dir.clone()];

        let _guard = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");

        let pinned = r#"{"mode":"pinned","active":true,"task_id":7}"#;
        std::fs::write(&pip_path, pinned).unwrap();
        let result = observe_tree(&mut session, &artifacts, &allowed, &json!({}))
            .expect("observe_tree while pinned");
        assert_eq!(result["pip"]["mode"], "pinned");
        assert_eq!(result["pip"]["task_id"], 7);
        assert_eq!(session.last_pip(), Some(&json!({
            "mode": "pinned",
            "active": true,
            "task_id": 7,
        })));

        std::fs::remove_file(&pip_path).unwrap();
        let result = observe_tree(&mut session, &artifacts, &allowed, &json!({}))
            .expect("observe_tree after unpin");
        assert!(result.get("pip").is_none(), "{result}");
        assert!(session.last_pip().is_none());

        std::fs::write(&pip_path, r#"{"mode":"pinned","active":true,"task_id":8}"#).unwrap();
        let result = observe(&mut session, &artifacts, &allowed, &json!({"tree": true}))
            .expect("observe tree while pinned");
        assert_eq!(result["pip"]["task_id"], 8, "{result}");
        std::fs::remove_file(&pip_path).unwrap();
        let result = observe(&mut session, &artifacts, &allowed, &json!({"tree": true}))
            .expect("observe tree after unpin");
        assert!(result.get("pip").is_none(), "{result}");

        std::fs::write(&pip_path, r#"{"mode":"pinned","active":true,"task_id":9}"#).unwrap();
        let result = observe(&mut session, &artifacts, &allowed, &json!({}))
            .expect("observe frame-only while pinned");
        assert_eq!(result["pip"]["task_id"], 9, "{result}");
        assert!(result.get("tree").is_none());
        std::fs::remove_file(&pip_path).unwrap();
        let result = observe(&mut session, &artifacts, &allowed, &json!({}))
            .expect("observe frame-only after unpin");
        assert!(result.get("pip").is_none(), "{result}");
        assert!(session.last_pip().is_none());

        let _ = session.close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn observe_screenshot_reports_same_as_previous_from_frame_hash() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;
        let dir = fb2_scratch("serve-observe-same");
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let md5_path = dir.join("md5.txt");
        std::fs::write(&md5_path, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let script = dir.join("fake-raydo-art-same.sh");
        let body = r#"#!/bin/sh
echo '{"ok":true,"cmd":"ready","package":"dev.test","activity":"dev.test/.Main","width":1080,"height":2400,"density":420}'
seq=0
md5f='__MD5__'
png='__PNG__'
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"tree"'*)
      seq=$((seq+1))
      md5=$(cat "$md5f")
      printf '{"ok":true,"cmd":"tree","frame_seq":%d,"probe_seq":%d,"md5":"%s","png":"%s","settle":{"mode":"strict","settled":true,"bound":"strict-event"},"tree":{"nodes":[{"class":"android.widget.TextView","text":"Same","bounds":"[0,0][100,100]","visible":true,"window":"main"}]}}\n' "$seq" "$seq" "$md5" "$png"
      ;;
    *'"cmd":"screenshot"'*)
      seq=$((seq+1))
      md5=$(cat "$md5f")
      printf '{"ok":true,"cmd":"screenshot","frame_seq":%d,"md5":"%s","png":"%s","width":1080,"height":2400}\n' "$seq" "$md5" "$png"
      ;;
    *'"cmd":"close"'*)
      echo '{"ok":true,"cmd":"close"}'
      exit 0
      ;;
    *)
      echo '{"ok":false,"code":"BAD_REQUEST","error":"no"}'
      ;;
  esac
done
"#
        .replace("__MD5__", &md5_path.display().to_string())
        .replace("__PNG__", &png.display().to_string());
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let allowed = [dir.clone()];

        let _guard = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");

        let first = observe_tree(
            &mut session,
            &artifacts,
            &allowed,
            &json!({"screenshot": true}),
        )
        .expect("first screenshot");
        assert_eq!(first["same_as_previous"], json!(false), "{first}");
        assert_eq!(first["screenshot"]["same_as_previous"], json!(false), "{first}");
        let second = observe_tree(
            &mut session,
            &artifacts,
            &allowed,
            &json!({"screenshot": true}),
        )
        .expect("same screenshot");
        assert_eq!(second["same_as_previous"], json!(true), "{second}");
        assert_eq!(second["screenshot"]["same_as_previous"], json!(true), "{second}");

        std::fs::write(&md5_path, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let changed = observe_tree(
            &mut session,
            &artifacts,
            &allowed,
            &json!({"screenshot": true}),
        )
        .expect("changed screenshot");
        assert_eq!(changed["same_as_previous"], json!(false), "{changed}");

        std::fs::write(&md5_path, "cccccccccccccccccccccccccccccccc").unwrap();
        let frame_first = observe(
            &mut session,
            &artifacts,
            &allowed,
            &json!({"screenshot": true}),
        )
        .expect("first frame screenshot");
        assert_eq!(frame_first["same_as_previous"], json!(false), "{frame_first}");
        let frame_same = observe(
            &mut session,
            &artifacts,
            &allowed,
            &json!({"screenshot": true}),
        )
        .expect("same frame screenshot");
        assert_eq!(frame_same["same_as_previous"], json!(true), "{frame_same}");

        let _ = session.close();
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_display_artifacts_and_unsupported_calls() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;
        let dir = fb2_scratch("serve-status-unsupported");
        let script = dir.join("fake-status-art.sh");
        let body = r#"#!/bin/sh
echo '{"ok":true,"cmd":"ready","package":"dev.test","activity":"dev.test/.Main","width":1125,"height":2436,"density":480}'
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"key"'*)
      echo '{"ok":false,"cmd":"key","code":"UNSUPPORTED_ANDROID_API","error":"refused","unsupported":{"code":"UNSUPPORTED_ANDROID_API","call":"android.view.Fake#refuse","detail":"not implemented"}}'
      ;;
    *'"cmd":"close"'*)
      echo '{"ok":true,"cmd":"close"}'
      exit 0
      ;;
    *)
      echo '{"ok":false,"code":"BAD_REQUEST","error":"unexpected"}'
      ;;
  esac
done
"#;
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("RAYDO_ART_BIN", &script);

        let mut fresh = ArtSession::start(&apk, &dir).expect("fake session starts");
        let initial = status_value(&fresh);
        assert_eq!(initial["unsupported"], json!([]), "{initial}");
        assert_eq!(
            initial["display"],
            json!({"width": 1125, "height": 2436, "density": 480}),
            "{initial}"
        );
        assert_eq!(
            initial["artifacts_dir"],
            json!(std::fs::canonicalize(&dir).unwrap().display().to_string()),
            "{initial}"
        );
        fresh.close().expect("close");

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let error = session.key("back").expect_err("unsupported key must fail");
        assert_eq!(error.code(), ErrorCode::UnsupportedAndroidApi);
        let status = status_value(&session);
        let calls = status["unsupported"].as_array().expect("unsupported array");
        assert_eq!(calls.len(), 1, "{status}");
        assert_eq!(calls[0]["call"], json!("android.view.Fake#refuse"));
        session.close().expect("close");

        std::env::set_var("RAYDO_ART_BIN", &script);
        let mut with_log = ArtSession::start(&apk, &dir).expect("fake session starts");
        let log = dir.join("art-frames").join("unsupported.jsonl");
        std::fs::write(
            &log,
            "{\"kind\":\"UNSUPPORTED_ANDROID_API\",\"descriptor\":\"android.os.IFake\",\"code\":7,\"method\":\"refuse\",\"error\":\"UNSUPPORTED_ANDROID_API\",\"message\":\"not implemented\"}\n",
        )
        .unwrap();
        let status = status_value(&with_log);
        assert_eq!(status["unsupported"][0]["method"], json!("refuse"), "{status}");
        assert!(with_log.key("back").is_err());
        let status = status_value(&with_log);
        assert_eq!(status["unsupported"].as_array().unwrap().len(), 2, "{status}");
        with_log.close().expect("close");
        std::env::remove_var("RAYDO_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clickable_only_selects_unique_button_over_same_text_title_and_refuses_two_buttons() {
        let make_node = |id: &str, class: &str, text: &str, clickable: bool, enabled: bool| {
            let mut n = UiNode::new(id, class, Bounds::new(0, 0, 200, 80))
                .with_resource_id(format!("com.example:id/{id}"))
                .with_text(text);
            n.clickable = clickable;
            n.enabled = enabled;
            n.visible = true;
            n.window = "main".into();
            n
        };
        let t = tree(vec![
            make_node("title", "android.widget.TextView", "Continue", false, true),
            make_node("cta", "android.widget.Button", "Continue", true, true),
        ]);
        let selector = Selector::by_text("Continue");
        let describe = json!({"text": "Continue"});

        assert_eq!(
            resolve_input_node_in(&t, &selector, &describe, false)
                .unwrap_err()
                .code(),
            ErrorCode::AmbiguousSelector
        );
        let picked = resolve_input_node_in(&t, &selector, &describe, true).unwrap();
        assert_eq!(picked.id, "cta");

        let two_buttons = tree(vec![
            make_node("btn1", "android.widget.Button", "Continue", true, true),
            make_node("btn2", "android.widget.Button", "Continue", true, true),
        ]);
        assert_eq!(
            resolve_input_node_in(&two_buttons, &selector, &describe, true)
                .unwrap_err()
                .code(),
            ErrorCode::AmbiguousSelector
        );
    }

    #[test]
    fn lean_tap_reply_trims_diagnostics_when_handled_and_keeps_them_on_verbose_or_unhandled() {
        let base = || {
            json!({
                "action": "tap",
                "accepted": true,
                "handled": true,
                "settle": {"mode": "strict", "settled": true, "waited_ms": 12},
                "input_evidence": {"delivered": true, "acks": [{"seq": 1}]},
                "evidence": {"frame_seq": 2},
                "acks": [{"seq": 1, "handled": true}],
                "modules_summary": {"attached": 1},
                "target": {
                    "selector": {"text": "Save"},
                    "point": [100, 140],
                    "node": {"id": "n1", "text": "Save", "clickable": true},
                    "hit": {
                        "method": "bounds",
                        "clickable": true,
                        "node": {"id": "n1", "text": "Save", "clickable": true},
                        "consumer": {"id": "n1", "text": "Save", "clickable": true}
                    }
                }
            })
        };

        let mut lean = base();
        lean_art_result(&mut lean, "raydo_tap", false);
        assert!(lean.get("input_evidence").is_none());
        assert!(lean.get("acks").is_none());
        assert!(lean["target"]["hit"].get("node").is_none());
        assert!(lean["target"]["hit"].get("consumer").is_none());
        assert_eq!(lean["target"]["node"]["id"], json!("n1"));

        let mut verbose = base();
        lean_art_result(&mut verbose, "raydo_tap", true);
        assert!(verbose.get("input_evidence").is_some());
        assert!(verbose.get("acks").is_some());

        let mut unhandled = base();
        unhandled["handled"] = json!(false);
        lean_art_result(&mut unhandled, "raydo_tap", false);
        assert!(unhandled.get("input_evidence").is_some());
        assert!(unhandled.get("acks").is_some());
    }


fn repo_root_for_test() -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cache = dir.join(".cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::canonicalize(&cache).unwrap_or(cache)
    }

    use super::*;

    #[test]
    fn recents_key_returns_a_structured_unsupported_reply() {
        for cmd in ["key", "panel_key"] {
            let reply = recents_key_reply(cmd, 187).expect("187 is recents");
            assert_eq!(reply["ok"], serde_json::json!(false));
            assert_eq!(reply["cmd"], serde_json::json!(cmd));
            assert_eq!(reply["code"], serde_json::json!("UNSUPPORTED_ANDROID_API"));
            assert_eq!(reply["error"], serde_json::json!("recents not implemented"));
        }
        assert!(recents_key_reply("key", 3).is_none());
        assert!(recents_key_reply("panel_key", 4).is_none());
    }

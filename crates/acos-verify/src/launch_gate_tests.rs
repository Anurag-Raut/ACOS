    use super::*;
    use crate::backend::ManifestInfo;
    use acos_protocol::scenario::LaunchStep;

    fn gaten_manifest() -> ManifestInfo {
        // The real Gaten shape: the manifest package is `com.gaten` and the
        // activities live under `com.gaten.app`, which is why the old
        // "package part must equal the manifest package" rule rejected
        // `com.gaten.app/.MainActivity`.
        ManifestInfo {
            path: "gaten.apk".to_string(),
            sha256: "0".repeat(64),
            package: "com.gaten".to_string(),
            version_code: 10,
            version_name: "0.1.0".to_string(),
            min_sdk: 29,
            target_sdk: 36,
            label: Some("Gaten".to_string()),
            launcher_activity: Some("com.gaten.app.LauncherIconLight".to_string()),
            activities: vec![
                "com.gaten.app.MainActivity".to_string(),
                "com.gaten.app.LauncherActivity".to_string(),
                "com.gaten.app.LauncherIconLight".to_string(),
            ],
            native_abis: vec!["x86_64".to_string()],
            debuggable: false,
        }
    }

    fn launch(activity: &str) -> LaunchStep {
        LaunchStep {
            activity: Some(activity.to_string()),
            intent_action: None,
            data: None,
            extras: Default::default(),
            clear_state: true,
            settle_timeout_ms: None,
            settle: None,
            idle_kill_seconds: None,
            app_files: Vec::new(),
        }
    }

    #[test]
    fn documented_component_shorthand_passes_the_gate() {
        let manifest = gaten_manifest();
        for activity in [
            "com.gaten.app/.MainActivity",
            "com.gaten.app/MainActivity",
            "com.gaten.app/com.gaten.app.MainActivity",
            "com.gaten.app.MainActivity",
        ] {
            assert!(
                static_launch_assertion(&manifest, &launch(activity)).is_none(),
                "{activity} must pass the launch gate"
            );
        }
    }

    #[test]
    fn undeclared_activity_is_an_invalid_scenario_not_an_assertion() {
        let manifest = gaten_manifest();
        let failure = static_launch_assertion(&manifest, &launch("com.gaten.app/.Nope"))
            .expect("an undeclared target must fail the gate");
        assert_eq!(failure.status, Status::Error, "not an app verdict");
        let error = failure.error.expect("error");
        assert_eq!(error.code, ErrorCode::InvalidScenario);
        assert_ne!(error.code, ErrorCode::AssertionFailed);
        assert_eq!(error.status(), Status::Error);
        let details = error.details.expect("details");
        assert_eq!(details["resolved"], "com.gaten.app.Nope");
        assert_eq!(details["requested"], "com.gaten.app/.Nope");
        assert_eq!(details["error_class"], "invalid_scenario");
        assert!(details["declared_activities"]
            .as_array()
            .expect("declared_activities")
            .iter()
            .any(|v| v == "com.gaten.app.MainActivity"));
        assert!(
            error.message.contains("resolves to `com.gaten.app.Nope`"),
            "the message must show the expansion: {}",
            error.message
        );
    }

    #[test]
    fn a_scenario_without_an_activity_and_no_launcher_is_an_invalid_scenario() {
        let mut manifest = gaten_manifest();
        manifest.launcher_activity = None;
        let step = LaunchStep {
            activity: None,
            intent_action: None,
            data: None,
            extras: Default::default(),
            clear_state: false,
            settle_timeout_ms: None,
            settle: None,
            idle_kill_seconds: None,
            app_files: Vec::new(),
        };
        let failure = static_launch_assertion(&manifest, &step).expect("must fail");
        assert_eq!(failure.status, Status::Error);
        let error = failure.error.expect("error");
        assert_eq!(error.code, ErrorCode::InvalidScenario);
    }

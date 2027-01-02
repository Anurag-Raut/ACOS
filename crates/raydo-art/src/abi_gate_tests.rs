    use super::*;

    fn opts(apk: &str) -> LaunchOpts {
        LaunchOpts {
            apk: PathBuf::from(apk),
            ..LaunchOpts::default()
        }
    }

    #[test]
    fn the_refusal_names_unsupported_abi_and_the_apk_inventory() {
        let policy = raydo_apk::AbiPolicy::from_parts(
            vec!["x86_64".to_string()],
            Some("system/lib64/libndk_translation.so".to_string()),
        );
        let result = abi_gate_result(
            &opts("/tmp/arm64-only.apk"),
            "dev.raydo.arm64",
            &["arm64-v8a".to_string(), "armeabi-v7a".to_string()],
            &[
                "lib/arm64-v8a/libfoo.so".to_string(),
                "lib/armeabi-v7a/libfoo.so".to_string(),
            ],
            &policy,
        );
        assert_eq!(result.outcome, Outcome::Unsupported);
        assert_ne!(result.outcome, Outcome::Ok, "a gate is never a pass");
        assert_eq!(result.code.as_deref(), Some("UNSUPPORTED_ABI"));
        assert!(!result.application_created && !result.activity_launched);
        assert!(result.guest_exit.is_none() && result.guest_signal.is_none());
        let abi = result.abi.as_ref().expect("abi inventory");
        assert_eq!(
            abi["apk_abis"],
            serde_json::json!(["arm64-v8a", "armeabi-v7a"])
        );
        assert_eq!(abi["host_abi"], serde_json::json!("x86_64"));
        assert_eq!(
            abi["libs_sample"],
            serde_json::json!(["lib/arm64-v8a/libfoo.so", "lib/armeabi-v7a/libfoo.so"])
        );
        assert!(result
            .notes
            .iter()
            .any(|n| n.starts_with("UNSUPPORTED_ABI:")
                && n.contains("INSTALL_FAILED_NO_MATCHING_ABIS")
                && n.contains("missing system/lib64/libndk_translation.so")));
        // The serialized result carries the same block (a caller that only
        // keeps the JSON still has the evidence).
        let json = serde_json::to_value(&result).expect("serialize");
        assert_eq!(json["code"], serde_json::json!("UNSUPPORTED_ABI"));
        assert_eq!(json["abi"]["host_abi"], serde_json::json!("x86_64"));
        assert_eq!(
            json["abi"]["arm64_missing"],
            serde_json::json!("system/lib64/libndk_translation.so")
        );
    }

    /// A launch that reached the guest never carries the gate's block, so its
    /// presence is unambiguous evidence of a pre-guest refusal.
    #[test]
    fn a_guest_launch_record_has_no_abi_block() {
        let result = disk_full_result(&opts("/tmp/app.apk"), "dev.raydo.app", 1, 2);
        assert!(result.abi.is_none());
        assert_eq!(result.code.as_deref(), Some("HOST_DISK_FULL"));
    }

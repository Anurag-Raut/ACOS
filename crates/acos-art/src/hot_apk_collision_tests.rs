    use super::*;

    #[test]
    fn hot_apk_name_collision_rejects_existing_name_and_names_it() {
        let apks = vec![(
            PathBuf::from("/run/app/settings.apk"),
            "/data/app/settings.apk".to_string(),
        )];
        let err = hot_apk_name_collision(&apks, Path::new("/x/settings.apk"), "settings.apk")
            .unwrap_err()
            .to_string();
        assert!(err.contains("settings.apk"), "{err}");
        assert!(hot_apk_name_collision(&apks, Path::new("/x/other.apk"), "other.apk").is_ok());
    }

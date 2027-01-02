    use super::*;
    use crate::backend::ManifestInfo;
    use raydo_protocol::scenario::RecordAction;

    struct ReplyBackend(serde_json::Value);

    impl Backend for ReplyBackend {
        fn id(&self) -> &'static str {
            "record-test"
        }
        fn protocol_backend(&self) -> raydo_protocol::Backend {
            raydo_protocol::Backend::RaydoNative
        }
        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn manifest(&mut self, _apk: &Path) -> Result<ManifestInfo, BackendError> {
            Err(BackendError::unsupported("manifest", "not used"))
        }
        fn screen_record(
            &mut self,
            _request: serde_json::Value,
        ) -> Result<serde_json::Value, BackendError> {
            Ok(self.0.clone())
        }
    }

    fn stop_step(expect: Option<serde_json::Value>) -> RecordStep {
        RecordStep {
            action: RecordAction::Stop,
            max_fps: None,
            scale: None,
            format: None,
            max_duration_ms: None,
            max_frames: None,
            max_bytes: None,
            expect,
        }
    }

    fn reply(frames: u64, duration_ms: u64) -> serde_json::Value {
        serde_json::json!({
            "recording_id": "rec-test",
            "active": false,
            "stopped": true,
            "frames": frames,
            "duration_ms": duration_ms,
            "fps": 1.0,
            "variable_frame_rate": true,
            "stop_reason": "stopped"
        })
    }

    #[test]
    fn zero_frame_record_stop_never_passes_silently() {
        let mut backend = ReplyBackend(reply(0, 51));
        let exec = record_step(&mut backend, &stop_step(None));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "zero_frames");
        assert_eq!(details["frames"], 0);
        assert!(!exec.assertions[0].passed);
        assert!(exec.assertions[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("frames=0"));
    }

    #[test]
    fn record_stop_min_frames_and_duration_are_lower_bounds() {
        let expect = serde_json::json!({
            "active": false,
            "variable_frame_rate": true,
            "min_frames": 4,
            "min_duration_ms": 1000
        });
        let mut backend = ReplyBackend(reply(3, 1200));
        let exec = record_step(&mut backend, &stop_step(Some(expect.clone())));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        assert_eq!(error.details.as_ref().unwrap()["reason"], "min_frames");
        assert_eq!(error.details.as_ref().unwrap()["frames"], 3);
        assert_eq!(error.details.as_ref().unwrap()["min_frames"], 4);

        let mut backend = ReplyBackend(reply(4, 999));
        let exec = record_step(&mut backend, &stop_step(Some(expect.clone())));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "min_duration_ms");

        let mut backend = ReplyBackend(reply(4, 1000));
        let exec = record_step(&mut backend, &stop_step(Some(expect)));
        assert_eq!(exec.status, Status::Pass, "{:?}", exec.error);
        assert!(exec.assertions[0].passed);
        assert!(exec.assertions[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("frames=4 duration_ms=1000"));
    }

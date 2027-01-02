    use super::*;
    use raydo_services::alarm_manager::AlarmCompletion;

    fn sleeper() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep")
    }

    #[test]
    fn wait_for_alarm_completion_returns_early_when_peer_drops_delivery() {
        let completion = Arc::new(AlarmCompletion::new(
            3,
            raydo_parcel::BinderId(0x4000_0000_0000_0077),
        ));
        let dropper = Arc::clone(&completion);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            dropper.mark_dropped("no connection");
        });
        let mut child = sleeper();
        let start = Instant::now();
        let completed = wait_for_alarm_completion(&completion, &mut child, Duration::from_secs(5));
        let elapsed = start.elapsed();
        let _ = child.kill();
        let _ = child.wait();
        handle.join().unwrap();
        assert!(!completed);
        assert!(completion.is_dropped());
        assert!(!completion.is_delivered());
        assert!(elapsed < Duration::from_secs(2));
    }

    #[test]
    fn wait_for_alarm_completion_reports_delivered_and_completed() {
        let listener = raydo_parcel::BinderId(0x4000_0000_0000_0078);
        let completion = Arc::new(AlarmCompletion::new(4, listener));
        completion.mark_delivered();
        let acker = Arc::clone(&completion);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            acker.mark_completed(Some(listener));
        });
        let mut child = sleeper();
        let completed = wait_for_alarm_completion(&completion, &mut child, Duration::from_secs(5));
        let _ = child.kill();
        let _ = child.wait();
        handle.join().unwrap();
        assert!(completed);
        assert!(completion.is_delivered());
        assert!(!completion.is_dropped());
    }

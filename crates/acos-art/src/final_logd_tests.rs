    use super::*;

    #[test]
    fn dump_seq_follows_the_sinks_ordinal_even_after_drop_oldest() {
        assert_eq!(logd_dropped(&["logd: 5 entries".to_string()]), 0);
        assert_eq!(
            logd_dropped(&[
                "cgroup: x".to_string(),
                "logd: 3 entries kept of 10 (7 dropped, cap 3 entries)".to_string()
            ]),
            7
        );
        let dir = std::env::temp_dir().join(format!("final-logd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let logs = vec![
            crate::LogEntry { prio: 6, tag: "a".into(), message: "first kept".into(), ts_ms: 0, pid: 0 },
            crate::LogEntry { prio: 7, tag: "b".into(), message: "last".into(), ts_ms: 0, pid: 0 },
        ];
        write_final_logd(&dir, &logs, 7);
        let text = std::fs::read_to_string(dir.join(FINAL_LOGD_FILE)).unwrap();
        let seqs: Vec<u64> = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![8, 9]);
        let _ = std::fs::remove_dir_all(&dir);
    }

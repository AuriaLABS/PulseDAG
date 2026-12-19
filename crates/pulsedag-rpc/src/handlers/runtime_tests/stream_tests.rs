
    use std::{sync::Arc, time::Duration};

    use super::{build_runtime_events_stream, RuntimeEventStreamEnvelope, StreamDeduper};
    use pulsedag_storage::RuntimeEvent;
    use pulsedag_storage::Storage;

    fn runtime_event(ts: u64, kind: &str, message: &str) -> RuntimeEvent {
        RuntimeEvent {
            timestamp_unix: ts,
            level: "info".into(),
            kind: kind.into(),
            message: message.into(),
        }
    }

    #[test]
    fn stream_deduper_emits_first_seen_events() {
        let events = vec![
            runtime_event(10, "sync_phase_change", "headers"),
            runtime_event(11, "p2p_reconnect", "peer-a"),
        ];
        let mut deduper = StreamDeduper::new(32);
        let unseen = deduper.unseen(events.iter());
        assert_eq!(unseen.len(), 2);
        assert_eq!(unseen[0].kind, "sync_phase_change");
    }

    #[test]
    fn stream_deduper_suppresses_replays_between_polls() {
        let events = vec![runtime_event(10, "sync_phase_change", "headers")];
        let mut deduper = StreamDeduper::new(32);
        assert_eq!(deduper.unseen(events.iter()).len(), 1);
        assert!(deduper.unseen(events.iter()).is_empty());
    }

    #[test]
    fn stream_backpressure_policy_drops_oldest_in_batch() {
        let events = vec![
            runtime_event(1, "a", "one"),
            runtime_event(2, "b", "two"),
            runtime_event(3, "c", "three"),
        ];
        let mut deduper = StreamDeduper::new(32);
        let unseen = deduper.unseen(events.iter());
        let emit_limit = 2usize;
        let dropped_count = unseen.len().saturating_sub(emit_limit);
        let emitted: Vec<RuntimeEventStreamEnvelope> = unseen
            .into_iter()
            .skip(dropped_count)
            .enumerate()
            .map(|(i, event)| RuntimeEventStreamEnvelope {
                sequence: (i + 1) as u64,
                dropped_count,
                event,
            })
            .collect();
        assert_eq!(dropped_count, 1);
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].event.kind, "b");
        assert_eq!(emitted[1].event.kind, "c");
    }

    #[test]
    fn stream_ordering_is_monotonic_for_emitted_events() {
        let events = vec![
            runtime_event(2, "sync_phase_change", "header-sync"),
            runtime_event(3, "snapshot", "rebuild-start"),
            runtime_event(4, "snapshot", "rebuild-done"),
        ];
        let mut deduper = StreamDeduper::new(32);
        let unseen = deduper.unseen(events.iter());
        let emitted_kinds: Vec<String> = unseen.into_iter().map(|event| event.kind).collect();
        assert_eq!(
            emitted_kinds,
            vec![
                "sync_phase_change".to_string(),
                "snapshot".to_string(),
                "snapshot".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn stream_client_disconnect_drop_is_safe() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("pulsedag-runtime-stream-drop-{unique}"));
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        storage
            .append_runtime_event("info", "startup_completed", "startup completed")
            .expect("append runtime event");
        let mut stream = Box::pin(build_runtime_events_stream(storage, 100, 20, 10));
        let event = tokio::time::timeout(
            Duration::from_secs(2),
            std::future::poll_fn(|cx| futures_core::Stream::poll_next(stream.as_mut(), cx)),
        )
        .await
        .expect("stream poll timeout")
        .expect("stream ended unexpectedly")
        .expect("stream event result");
        let _ = event;
        drop(stream);
    }

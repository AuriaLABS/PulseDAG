
    use super::*;

    #[test]
    fn same_peer_hash_and_timestamp_must_have_distinct_local_request_ids() {
        let peer = "12D3KooWMuqx3a5cGJ9yj1T6svozkH79ekQArKR38D6XXSuy3Rqi";
        let hash: PulseHash = "a".repeat(64);
        let first = peer_addressed_getblock_local_request_id(peer, &hash, 1794812444, 10);
        let second = peer_addressed_getblock_local_request_id(peer, &hash, 1794812444, 11);
        assert_ne!(
            first, second,
            "second-resolution timestamps must not alias tickets"
        );
        assert!(first.starts_with("getblock:"));
        assert!(first.len() <= 256);
        assert!(first
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b':' | b'-' | b'_' | b'/')));
    }

    #[test]
    fn failed_enqueues_cannot_roll_back_identity_allocator_past_other_inflight_requests() {
        let peer = "same-authenticated-peer";
        let hash: PulseHash = "a".repeat(64);
        let sent_at = 1794812444;
        let mut inner = InnerState::default();

        // A registers ID #1 and releases the mutex for queue submission.
        let a = reserve_peer_addressed_getblock_local_request_id(&mut inner, peer, &hash, sent_at)
            .unwrap();
        inner.getblock_requests_sent_total = 1;
        inner.outstanding_getblock_requests.insert(
            a.clone(),
            OutstandingGetBlockRequest {
                request_id: a.clone(),
                target_peer_id: peer.to_owned(),
                block_hash: hash.clone(),
                completed: false,
            },
        );

        // B registers #2 and queues successfully before A learns that its
        // earlier enqueue failed under backpressure.
        let b = reserve_peer_addressed_getblock_local_request_id(&mut inner, peer, &hash, sent_at)
            .unwrap();
        inner.getblock_requests_sent_total = 2;
        inner.outstanding_getblock_requests.insert(
            b.clone(),
            OutstandingGetBlockRequest {
                request_id: b.clone(),
                target_peer_id: peer.to_owned(),
                block_hash: hash.clone(),
                completed: false,
            },
        );

        // A's enqueue cleanup must only undo its sent metric/ticket. It
        // cannot undo identity sequence #2 already allocated to B.
        inner.outstanding_getblock_requests.remove(&a);
        inner.getblock_requests_sent_total -= 1;
        assert_eq!(inner.getblock_requests_sent_total, 1);
        assert_eq!(inner.peer_addressed_getblock_local_sequence, 2);

        let c = reserve_peer_addressed_getblock_local_request_id(&mut inner, peer, &hash, sent_at)
            .unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(b, c);
        assert!(inner.outstanding_getblock_requests.contains_key(&b));
        assert_eq!(inner.peer_addressed_getblock_local_sequence, 3);
    }

    #[test]
    fn local_correlations_remain_distinct_across_target_and_hash_changes() {
        let hash: PulseHash = "b".repeat(64);
        let different_hash: PulseHash = "c".repeat(64);
        let first = peer_addressed_getblock_local_request_id("peerA", &hash, 100, 1);
        let different_peer = peer_addressed_getblock_local_request_id("peerB", &hash, 100, 1);
        let second_hash =
            peer_addressed_getblock_local_request_id("peerA", &different_hash, 100, 1);
        let different_time = peer_addressed_getblock_local_request_id("peerA", &hash, 101, 1);
        assert_ne!(first, different_peer);
        assert_ne!(first, second_hash);
        assert_ne!(first, different_time);
    }

    #[test]
    fn failed_noise_request_cleans_only_exact_local_ticket_and_records_transport_error_once() {
        let first = PeerAddressedBlockRequest {
            request_id: "getblock:local:failure:1".to_string(),
            requested_peer_id: "auth-peer-a".to_string(),
            block_hash: "a".repeat(64),
            sent_at: 1234,
        };
        let second = PeerAddressedBlockRequest {
            request_id: "getblock:local:healthy:2".to_string(),
            requested_peer_id: "auth-peer-a".to_string(),
            block_hash: "b".repeat(64),
            sent_at: 1234,
        };
        let mut state = InnerState::default();
        for request in [&first, &second] {
            state.outstanding_getblock_requests.insert(
                request.request_id.clone(),
                OutstandingGetBlockRequest {
                    request_id: request.request_id.clone(),
                    target_peer_id: request.requested_peer_id.clone(),
                    block_hash: request.block_hash.clone(),
                    completed: false,
                },
            );
        }
        state.getblock_requests_sent_total = 2;
        let inner = Arc::new(Mutex::new(state));
        let mut forged = first.clone();
        forged.requested_peer_id = "wrong-peer".to_string();
        assert!(!clear_failed_noise_getblock_local_request(&inner, &forged));
        forged = first.clone();
        forged.block_hash = "c".repeat(64);
        assert!(!clear_failed_noise_getblock_local_request(&inner, &forged));
        assert!(clear_failed_noise_getblock_local_request(&inner, &first));
        assert!(!clear_failed_noise_getblock_local_request(&inner, &first));
        let guard = inner.lock().unwrap();
        assert!(!guard
            .outstanding_getblock_requests
            .contains_key(&first.request_id));
        assert!(guard
            .outstanding_getblock_requests
            .contains_key(&second.request_id));
        assert_eq!(guard.outstanding_getblock_requests.len(), 1);
        assert_eq!(guard.peer_addressed_getblock_transport_error_total, 1);
        assert_eq!(guard.getblock_requests_sent_total, 2);
        assert_eq!(guard.peer_addressed_getblock_local_sequence, 0);
    }

    #[test]
    fn failed_gossipsub_getblock_publish_releases_only_exact_local_ticket() {
        let hash: PulseHash = "a".repeat(64);
        let other_hash: PulseHash = "b".repeat(64);
        let first_id = "getblock:failure-local:1".to_string();
        let other_id = "getblock:still-pending:2".to_string();
        let mut state = InnerState::default();
        for (id, block_hash) in [
            (first_id.clone(), hash.clone()),
            (other_id.clone(), other_hash.clone()),
        ] {
            state.outstanding_getblock_requests.insert(
                id.clone(),
                OutstandingGetBlockRequest {
                    request_id: id,
                    target_peer_id: "authenticated-peer-a".to_string(),
                    block_hash,
                    completed: false,
                },
            );
        }
        state.peer_addressed_getblock_local_sequence = 2;
        state.getblock_requests_sent_total = 2;
        let inner = Arc::new(Mutex::new(state));
        assert!(!clear_failed_gossipsub_getblock_publish(
            &inner,
            "forged-peer",
            &hash,
            &first_id,
        ));
        assert!(!clear_failed_gossipsub_getblock_publish(
            &inner,
            "authenticated-peer-a",
            &other_hash,
            &first_id,
        ));
        assert!(clear_failed_gossipsub_getblock_publish(
            &inner,
            "authenticated-peer-a",
            &hash,
            &first_id,
        ));
        assert!(!clear_failed_gossipsub_getblock_publish(
            &inner,
            "authenticated-peer-a",
            &hash,
            &first_id,
        ));
        let guard = inner.lock().unwrap();
        assert!(!guard.outstanding_getblock_requests.contains_key(&first_id));
        assert!(guard.outstanding_getblock_requests.contains_key(&other_id));
        assert_eq!(guard.outstanding_getblock_requests.len(), 1);
        assert_eq!(guard.peer_addressed_getblock_transport_error_total, 1);
        assert_eq!(guard.peer_addressed_getblock_local_sequence, 2);
        assert_eq!(guard.getblock_requests_sent_total, 2);
    }

    #[test]
    fn completed_getblock_ticket_cannot_be_erased_by_late_publish_failure() {
        let id = "getblock:already-completed".to_string();
        let hash: PulseHash = "c".repeat(64);
        let mut state = InnerState::default();
        state.outstanding_getblock_requests.insert(
            id.clone(),
            OutstandingGetBlockRequest {
                request_id: id.clone(),
                target_peer_id: "peer-a".to_string(),
                block_hash: hash.clone(),
                completed: true,
            },
        );
        let inner = Arc::new(Mutex::new(state));
        assert!(!clear_failed_gossipsub_getblock_publish(
            &inner, "peer-a", &hash, &id,
        ));
        let guard = inner.lock().unwrap();
        assert!(guard.outstanding_getblock_requests.contains_key(&id));
        assert_eq!(guard.peer_addressed_getblock_transport_error_total, 0);
    }


    use super::*;

    #[test]
    fn future_direct_mode_rejects_both_legacy_request_and_response() {
        let request = NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: "block-hash".into(),
            request_id: None,
            requesting_peer_id: None,
            requested_peer_id: None,
            request_kind: Some("generic".into()),
        };
        let response = NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: None,
            request_id: None,
            request_hash: Some("block-hash".into()),
        };
        let unrelated = NetworkMessage::GetBlockHeaders {
            chain_id: "testnet".into(),
            hashes: vec![],
        };

        assert!(reject_legacy_getblock_gossip_when_direct_enabled(
            true, &request
        ));
        assert!(reject_legacy_getblock_gossip_when_direct_enabled(
            true, &response
        ));
        assert!(!reject_legacy_getblock_gossip_when_direct_enabled(
            false, &request
        ));
        assert!(!reject_legacy_getblock_gossip_when_direct_enabled(
            false, &response
        ));
        assert!(!reject_legacy_getblock_gossip_when_direct_enabled(
            true, &unrelated
        ));
        assert!(!std::hint::black_box(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED));
    }

    #[test]
    fn memory_mode_same_peer_hash_retries_retain_all_inflight_slots() {
        let (handle, _rx) = MemoryP2pHandle::new("memory-test".into(), vec!["peer-a".into()]);
        let hash: PulseHash = "a".repeat(64);
        let mut ids = std::collections::HashSet::new();
        for _ in 0..32 {
            let requested = handle.request_block_from("peer-a", &hash).unwrap();
            assert!(ids.insert(requested.request_id));
            assert_eq!(requested.requested_peer_id, "peer-a");
            assert_eq!(requested.block_hash, hash);
        }
        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.peer_addressed_getblock_local_sequence, 32);
        assert_eq!(guard.outstanding_getblock_requests.len(), 32);
        assert!(ids
            .iter()
            .all(|request_id| guard.outstanding_getblock_requests.contains_key(request_id)));
    }

    #[test]
    fn memory_mode_exhausted_id_sequence_never_updates_counters_or_overwrites_request() {
        let (handle, _rx) = MemoryP2pHandle::new("memory-test".into(), vec!["peer-a".into()]);
        let hash: PulseHash = "b".repeat(64);
        {
            let mut guard = handle.inner.lock().unwrap();
            guard.peer_addressed_getblock_local_sequence = u64::MAX;
        }
        assert!(handle.request_block_from("peer-a", &hash).is_err());
        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.peer_addressed_getblock_local_sequence, u64::MAX);
        assert_eq!(guard.getblock_requests_sent_total, 0);
        assert_eq!(guard.peer_addressed_getblock_sent_total, 0);
        assert_eq!(guard.publish_attempts, 0);
        assert!(guard.outstanding_getblock_requests.is_empty());
    }

    #[test]
    fn memory_mode_disconnected_request_does_not_consume_identity_sequence() {
        let (handle, _rx) = MemoryP2pHandle::new("memory-test".into(), vec!["peer-a".into()]);
        let hash: PulseHash = "c".repeat(64);
        assert!(handle.request_block_from("not-connected", &hash).is_err());
        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.peer_addressed_getblock_local_sequence, 0);
        assert_eq!(guard.peer_addressed_getblock_transport_error_total, 1);
        assert!(guard.outstanding_getblock_requests.is_empty());
    }

    #[test]
    fn actual_remote_gossipsub_sync_subscriptions_do_not_equal_local_topic_count() {
        let chain = "sync-subscription-observations";
        let sync_topic = format!("{chain}-sync");
        let other_topic = format!("{chain}-blocks");
        let alice = PeerId::from(identity::Keypair::generate_ed25519().public());
        let bob = PeerId::from(identity::Keypair::generate_ed25519().public());
        let mut state = InnerState {
            chain_id: chain.to_string(),
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            subscriptions_active: 3,
            ..InnerState::default()
        };
        assert_eq!(state.subscriptions_active, 3);
        assert!(!record_remote_sync_subscription(
            &mut state,
            &alice,
            &sync_topic,
            true,
            false,
        ));
        assert!(remote_sync_subscribed_peers_snapshot(&state).is_empty());
        assert!(!record_remote_sync_subscription(
            &mut state,
            &alice,
            &other_topic,
            true,
            true,
        ));
        assert!(!record_remote_sync_subscription(
            &mut state,
            &alice,
            "different-chain-sync",
            true,
            true,
        ));
        assert!(remote_sync_subscribed_peers_snapshot(&state).is_empty());
        assert!(record_remote_sync_subscription(
            &mut state,
            &alice,
            &sync_topic,
            true,
            true,
        ));
        assert!(!record_remote_sync_subscription(
            &mut state,
            &alice,
            &sync_topic,
            true,
            true,
        ));
        assert!(record_remote_sync_subscription(
            &mut state,
            &bob,
            &sync_topic,
            true,
            true,
        ));
        assert_eq!(remote_sync_subscribed_peers_snapshot(&state).len(), 2,);
        assert_eq!(state.remote_sync_subscription_events_total, 2);
        assert_eq!(state.remote_sync_unsubscription_events_total, 0);
        assert!(record_remote_sync_subscription(
            &mut state,
            &alice,
            &sync_topic,
            false,
            true,
        ));
        assert!(!record_remote_sync_subscription(
            &mut state,
            &alice,
            &sync_topic,
            false,
            true,
        ));
        assert_eq!(
            remote_sync_subscribed_peers_snapshot(&state),
            vec![bob.to_string()],
        );
        assert_eq!(state.remote_sync_unsubscription_events_total, 1);
        assert!(forget_remote_sync_subscription_on_final_disconnect(
            &mut state, &bob,
        ));
        assert!(!forget_remote_sync_subscription_on_final_disconnect(
            &mut state, &bob,
        ));
        assert!(remote_sync_subscribed_peers_snapshot(&state).is_empty());
        assert_eq!(state.subscriptions_active, 3);
    }

    #[test]
    fn simulated_connections_never_claim_real_remote_gossipsub_subscribers() {
        let mut state = InnerState {
            chain_id: "simulation-domain".to_string(),
            mode: P2P_MODE_MEMORY_SIMULATED.to_string(),
            subscriptions_active: 3,
            ..InnerState::default()
        };
        let remote = PeerId::from(identity::Keypair::generate_ed25519().public());
        assert!(!record_remote_sync_subscription(
            &mut state,
            &remote,
            "simulation-domain-sync",
            true,
            true,
        ));
        assert!(remote_sync_subscribed_peers_snapshot(&state).is_empty());
        assert_eq!(state.remote_sync_subscription_events_total, 0);
    }

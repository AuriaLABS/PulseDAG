
    #![allow(clippy::field_reassign_with_default)]

    use super::*;

    #[test]
    fn peer_zero_state_machine_keeps_genesis_isolated_nodes_recovery_active() {
        let status = evaluate_sync_state_machine(&SyncStateMachineInputs {
            peer_count: 0,
            height: 1,
            fresh_status_has_stable_peers: false,
            inventory_ready: false,
            tip_exchange_ready: false,
            ghostdag_dev_active: false,
            dag_frontier_ready: false,
            missing_parent_recovery_active: false,
            orphan_recovery_active: false,
            rpc_readiness_degraded: false,
            terminal_blocker_reason: None,
        });

        assert_eq!(status.stage, SyncStage::Connectivity);
        assert_eq!(
            status.active_blocker_reason.as_deref(),
            Some("peer_count_zero")
        );
        assert!(!status.selected_final_reconciliation_allowed);
    }

    #[test]
    fn sync_state_machine_blocks_final_reconciliation_during_missing_parent_and_orphans() {
        let missing = evaluate_sync_state_machine(&SyncStateMachineInputs {
            peer_count: 2,
            height: 8,
            fresh_status_has_stable_peers: true,
            inventory_ready: true,
            tip_exchange_ready: true,
            ghostdag_dev_active: false,
            dag_frontier_ready: true,
            missing_parent_recovery_active: true,
            orphan_recovery_active: true,
            rpc_readiness_degraded: false,
            terminal_blocker_reason: None,
        });
        assert_eq!(missing.stage, SyncStage::MissingParentRecovery);
        assert_eq!(
            missing.active_blocker_reason.as_deref(),
            Some("missing_parent_recovery_active")
        );
        assert!(!missing.selected_final_reconciliation_allowed);

        let orphan = evaluate_sync_state_machine(&SyncStateMachineInputs {
            missing_parent_recovery_active: false,
            orphan_recovery_active: true,
            ..SyncStateMachineInputs {
                peer_count: 2,
                height: 8,
                fresh_status_has_stable_peers: true,
                inventory_ready: true,
                tip_exchange_ready: true,
                dag_frontier_ready: true,
                ..SyncStateMachineInputs::default()
            }
        });
        assert_eq!(orphan.stage, SyncStage::OrphanReprocessing);
        assert!(!orphan.selected_final_reconciliation_allowed);
    }

    fn sample_tx(txid: &str) -> Transaction {
        Transaction {
            txid: txid.into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }
    }

    fn sample_block(hash: &str, parent: &str, height: u64) -> Block {
        Block {
            hash: hash.into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![parent.into()],
                timestamp: height.max(1),
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: height,
                height,
            },
            transactions: vec![],
        }
    }

    #[test]
    fn getblock_known_and_unknown_drive_deterministic_blockdata_responses() {
        let known = sample_block("known-block-data", "genesis", 1);
        let (handle, _rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-b".into()]);
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        for requested_hash in [&known.hash, "missing-block-data"] {
            let wire = serde_json::to_vec(&NetworkMessage::GetBlock {
                chain_id: "testnet".into(),
                hash: requested_hash.to_string(),
                request_id: None,
                requesting_peer_id: None,
                requested_peer_id: None,
                request_kind: Some("generic".into()),
            })
            .expect("serialize getblock");
            dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);
            match inbound_rx.try_recv() {
                Ok(InboundEvent::GetBlock { hash, .. }) if hash == known.hash => handle
                    .send_block_data(Some(&known.hash), Some(&known))
                    .expect("known block response is sent"),
                Ok(InboundEvent::GetBlock { hash, .. }) if hash == "missing-block-data" => handle
                    .send_block_data(Some(&"missing-block-data".to_string()), None)
                    .expect("missing block response is sent"),
                other => panic!("unexpected getblock flow event: {other:?}"),
            }
        }

        let status = handle.status().expect("status");
        assert_eq!(status.publish_attempts, 2);
        assert_eq!(status.broadcasted_messages, 2);
        assert_eq!(status.last_message_kind.as_deref(), Some("block-data"));
    }

    #[test]
    fn tips_exchange_requests_only_unknown_remote_tips() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            inner
                .lock()
                .unwrap()
                .known_block_hashes
                .insert("local-tip".into());
        }
        let (handle, _rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-sync".into()]);
        handle.request_tips().expect("gettips broadcast");
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = encode_network_message_for_transport(
            &inner,
            &NetworkMessage::Tips {
                chain_id: "testnet".into(),
                tips: vec!["local-tip".into(), "remote-tip".into()],
                inventory: None,
            },
        )
        .expect("serialize tips");

        dispatch_network_message("testnet", &wire, Some("peer-sync"), &inner, &inbound_tx);

        let mut requested = Vec::new();
        if let Ok(InboundEvent::Tips { tips }) = inbound_rx.try_recv() {
            let known = inner.lock().unwrap().known_block_hashes.clone();
            for tip in tips {
                if !known.contains(&tip) {
                    handle.request_block(&tip).expect("request unknown tip");
                    requested.push(tip);
                }
            }
        }

        assert_eq!(requested, vec!["remote-tip".to_string()]);
        let status = handle.status().expect("status");
        assert_eq!(status.publish_attempts, 2);
        assert_eq!(status.last_message_kind.as_deref(), Some("get-block"));
    }

    #[test]
    fn inbound_transaction_is_relayed_once_after_acceptance_and_duplicates_are_suppressed() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let tx = sample_tx("relay-once-tx");
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx.clone(),
        })
        .expect("serialize tx");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        if let Ok(InboundEvent::Transaction(accepted)) = inbound_rx.try_recv() {
            handle
                .broadcast_transaction(&accepted)
                .expect("accepted transaction relays");
        } else {
            panic!("valid transaction was not accepted by p2p dispatch");
        }
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let inbound_status = inner.lock().unwrap();
        assert_eq!(inbound_status.tx_inbound_accepted, 1);
        assert_eq!(inbound_status.tx_inbound_duplicate, 1);
        assert_eq!(inbound_status.inbound_duplicates_suppressed, 1);
        drop(inbound_status);

        let status = handle.status().expect("status");
        assert_eq!(status.tx_relayed, 1);
        assert_eq!(status.tx_outbound_duplicates_suppressed, 0);
    }

    #[test]
    fn malformed_and_wrong_chain_messages_are_rejected_before_flow_events() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        dispatch_network_message(
            "testnet",
            b"not-json",
            Some("peer-bad"),
            &inner,
            &inbound_tx,
        );
        let wrong_chain = serde_json::to_vec(&NetworkMessage::BlockAnnounce {
            chain_id: "wrongnet".into(),
            hash: "foreign-block".into(),
        })
        .expect("serialize wrong chain block announce");
        dispatch_network_message(
            "testnet",
            &wrong_chain,
            Some("peer-bad"),
            &inner,
            &inbound_tx,
        );

        assert!(inbound_rx.try_recv().is_err());
        let status = inner.lock().unwrap();
        assert_eq!(status.inbound_decode_failed, 1);
        assert_eq!(status.inbound_chain_mismatch_dropped, 1);
        assert_eq!(
            status.last_drop_reason.as_deref(),
            Some("chain_mismatch_block_announce")
        );
        assert!(status.peer_book.get("peer-bad").expect("peer health").score < PEER_SCORE_MAX);
    }

    #[test]
    fn connection_slot_budget_snapshot_is_deterministic() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        state.peer_book.insert(
            "peer-a".into(),
            PeerHealth {
                connected: true,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-b".into(),
            PeerHealth {
                connected: true,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-c".into(),
            PeerHealth {
                connected: true,
                ..PeerHealth::default()
            },
        );

        state.active_connections.insert("peer-a".into(), 1);
        state.active_connections.insert("peer-b".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        assert_eq!(state.connected_peers.len(), 2);
        assert!(state
            .connected_peers
            .iter()
            .all(|peer| { ["peer-a", "peer-b", "peer-c"].contains(&peer.as_str()) }));
    }

    #[test]
    fn connection_established_tracks_active_peer_and_pending_dial() {
        let inner = Arc::new(Mutex::new(InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![],
            ..InnerState::default()
        }));
        let mut pending = HashSet::new();
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        {
            let mut guard = inner.lock().unwrap();
            guard.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        }
        pending.insert(peer);
        handle_connection_established(&inner, &mut pending, &peer, "outbound");
        let guard = inner.lock().unwrap();
        assert!(!pending.contains(&peer));
        assert_eq!(
            guard.active_connections.get(&peer.to_string()).copied(),
            Some(1)
        );
        assert_eq!(guard.connection_established_total, 1);
        assert_eq!(
            guard
                .peer_lifecycle_event_counters
                .get("outbound_connected")
                .copied(),
            Some(1)
        );
        assert_eq!(
            guard
                .peer_connection_final_state
                .get(&peer.to_string())
                .map(|state| state.state.as_str()),
            Some("connected")
        );
    }

    #[test]
    fn connection_closed_decrements_only_target_peer() {
        let key_a = identity::Keypair::generate_ed25519();
        let key_b = identity::Keypair::generate_ed25519();
        let peer_a = PeerId::from(key_a.public());
        let peer_b = PeerId::from(key_b.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.active_connections.insert(peer_a.to_string(), 2);
        state.active_connections.insert(peer_b.to_string(), 1);
        let inner = Arc::new(Mutex::new(state));

        let mut pending = HashSet::new();
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();
        assert!(!handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer_a,
            "closed".into(),
            "outbound"
        ));
        {
            let guard = inner.lock().unwrap();
            assert_eq!(
                guard.active_connections.get(&peer_a.to_string()).copied(),
                Some(1)
            );
            assert_eq!(
                guard.active_connections.get(&peer_b.to_string()).copied(),
                Some(1)
            );
        }
        let mut pending = HashSet::new();
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();
        assert!(handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer_a,
            "closed".into(),
            "outbound"
        ));
        let guard = inner.lock().unwrap();
        assert!(!guard.active_connections.contains_key(&peer_a.to_string()));
        assert_eq!(
            guard.active_connections.get(&peer_b.to_string()).copied(),
            Some(1)
        );
        assert_eq!(
            guard.disconnect_reason_counts.get("closed").copied(),
            Some(2)
        );
        assert_eq!(
            guard
                .peer_connection_final_state
                .get(&peer_a.to_string())
                .map(|state| state.state.as_str()),
            Some("disconnected")
        );
    }

    #[test]
    fn bootnode_reconnect_schedule_bypasses_generic_cooldown() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        state.peer_book.insert(
            peer.to_string(),
            PeerHealth {
                next_retry_unix: 10_100,
                suppressed_until_unix: 10_050,
                ..PeerHealth::default()
            },
        );
        let inner = Arc::new(Mutex::new(state));

        assert!(record_bootnode_reconnect_schedule(&inner, &peer, 10_000));

        let guard = inner.lock().unwrap();
        assert_eq!(guard.bootnode_reconnect_scheduled_total, 1);
        assert_eq!(guard.bootnode_reconnect_skipped_cooldown_total, 1);
        assert_eq!(guard.bootnode_reconnect_forced_from_cooldown_total, 1);
        assert_eq!(guard.bootnode_redial_attempts, 1);
    }

    #[test]
    fn bootnode_cooldown_does_not_suppress_all_reconnect_attempts() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        state.peer_book.insert(
            peer.to_string(),
            PeerHealth {
                next_retry_unix: 20_000,
                ..PeerHealth::default()
            },
        );
        let inner = Arc::new(Mutex::new(state));

        for now in [10_000, 10_003, 10_006] {
            assert!(record_bootnode_reconnect_schedule(&inner, &peer, now));
        }

        let guard = inner.lock().unwrap();
        assert_eq!(guard.bootnode_reconnect_scheduled_total, 3);
        assert_eq!(guard.bootnode_reconnect_forced_from_cooldown_total, 3);
        assert_eq!(guard.bootnode_reconnect_skipped_cooldown_total, 3);
    }

    #[test]
    fn configured_bootnode_reconnect_remains_scheduled_after_disconnect() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.active_connections.insert(peer.to_string(), 1);
        state.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        state.pending_bootnode_dials.insert(peer.to_string());
        state
            .bootnode_redial_backoff_secs
            .insert(peer.to_string(), 4);
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();

        assert!(handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer,
            "closed-by-peer".into(),
            "outbound"
        ));

        let guard = inner.lock().unwrap();
        assert!(!pending.contains(&peer));
        assert!(!guard.pending_bootnode_dials.contains(&peer.to_string()));
        assert!(guard
            .bootnode_next_redial_at
            .contains_key(&peer.to_string()));
        assert!(next_redial.contains_key(&peer));
        assert_eq!(
            guard.bootnode_redial_backoff_secs.get(&peer.to_string()),
            Some(&8)
        );
        assert_eq!(backoff.get(&peer), Some(&8));
        assert_eq!(
            guard
                .peer_connection_final_state
                .get(&peer.to_string())
                .and_then(|state| state.last_disconnect_reason.as_deref()),
            Some("closed-by-peer")
        );
    }

    #[test]
    fn outgoing_connection_error_clears_pending_without_removing_live_peer() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.active_connections.insert(peer.to_string(), 1);
        state.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);

        let should_mark_failed =
            handle_outgoing_connection_error(&inner, &mut pending, &peer, "boom");
        assert!(!should_mark_failed);
        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .last_error_by_peer
                .get(&peer.to_string())
                .map(String::as_str),
            Some("boom")
        );
        assert_eq!(
            guard
                .peer_connection_final_state
                .get(&peer.to_string())
                .map(|state| state.state.as_str()),
            Some("error")
        );
        assert!(!pending.contains(&peer));
        assert_eq!(guard.bootnode_redial_failures, 1);
        assert_eq!(
            guard.active_connections.get(&peer.to_string()).copied(),
            Some(1)
        );
    }

    #[test]
    fn peer_recovery_success_count_does_not_imply_connected_peers() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.peer_recovery_success_count = 5;
        refresh_connected_peers_from_health(&mut state);
        assert!(state.connected_peers.is_empty());
        assert_eq!(state.active_connections.values().copied().sum::<usize>(), 0);
    }

    #[test]
    fn active_chain_compatible_connections_remain_visible_during_recovery() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.active_connections.insert("peer-recovering".into(), 1);
        state.peer_book.insert(
            "peer-recovering".into(),
            PeerHealth {
                connected: false,
                fail_streak: 2,
                next_retry_unix: now_unix().saturating_add(60),
                chain_id_compatible: true,
                ..PeerHealth::default()
            },
        );

        refresh_connected_peers_from_health(&mut state);

        assert_eq!(state.connected_peers, vec!["peer-recovering".to_string()]);
    }

    #[test]
    fn stale_unusable_bootnode_active_slot_forces_redial() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.active_connections.insert(peer.to_string(), 1);
        state.peer_book.insert(
            peer.to_string(),
            PeerHealth {
                connected: false,
                chain_id_compatible: false,
                last_error: Some("chain_mismatch".into()),
                ..PeerHealth::default()
            },
        );

        refresh_connected_peers_from_health(&mut state);

        assert!(state.connected_peers.is_empty());
        assert!(!should_force_bootnode_redial_for_peer(
            &state,
            &peer.to_string()
        ));
        state.active_connections.clear();
        assert!(should_force_bootnode_redial_for_peer(
            &state,
            &peer.to_string()
        ));
    }

    #[test]
    fn parse_bootnode_multiaddr_extracts_peer_id() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let addr = format!("/ip4/127.0.0.1/tcp/19080/p2p/{peer}");
        let parsed = parse_bootnode_multiaddr(&addr).expect("parse bootnode");
        assert_eq!(parsed.0, peer);
        assert_eq!(parsed.1.to_string(), addr);
    }

    #[test]
    fn parse_bootnode_multiaddr_rejects_missing_peer_id() {
        assert!(parse_bootnode_multiaddr("/ip4/127.0.0.1/tcp/19080").is_none());
    }

    #[test]
    fn connection_established_clears_cooldown_and_marks_connected() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        let mut health = PeerHealth::default();
        health.connected = false;
        health.fail_streak = 3;
        health.next_retry_unix = now_unix().saturating_add(99);
        state.peer_book.insert(peer.to_string(), health);
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);

        handle_connection_established(&inner, &mut pending, &peer, "outbound");

        let guard = inner.lock().unwrap();
        let health = guard.peer_book.get(&peer.to_string()).unwrap();
        assert!(health.connected);
        assert_eq!(health.fail_streak, 0);
        assert!(health.next_retry_unix > 0);
        assert!(health.next_retry_unix <= now_unix());
    }

    #[test]
    fn bootnode_redial_backoff_resets_after_success() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        state
            .bootnode_redial_backoff_secs
            .insert(peer.to_string(), 8);
        state
            .bootnode_next_redial_at
            .insert(peer.to_string(), now_unix().saturating_add(10));
        state.pending_bootnode_dials.insert(peer.to_string());
        state.bootnodes_configured = vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")];
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);

        handle_connection_established(&inner, &mut pending, &peer, "outbound");

        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .bootnode_redial_backoff_secs
                .get(&peer.to_string())
                .copied(),
            Some(1)
        );
        assert!(!guard
            .bootnode_next_redial_at
            .contains_key(&peer.to_string()));
        assert!(!guard.pending_bootnode_dials.contains(&peer.to_string()));
    }

    #[test]
    fn non_bootnode_connection_established_does_not_mutate_bootnode_backoff_state() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.bootnodes_configured = vec![];
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);

        handle_connection_established(&inner, &mut pending, &peer, "outbound");

        let guard = inner.lock().unwrap();
        assert!(pending.contains(&peer));
        assert!(!guard.pending_bootnode_dials.contains(&peer.to_string()));
        assert!(!guard
            .bootnode_redial_backoff_secs
            .contains_key(&peer.to_string()));
        assert!(!guard
            .bootnode_next_redial_at
            .contains_key(&peer.to_string()));
    }

    #[test]
    fn peer_zero_with_configured_bootnode_marks_immediate_reconnect_need() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public()).to_string();
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.peer_book.insert(
            peer.clone(),
            PeerHealth {
                connected: false,
                next_retry_unix: 10_100,
                suppressed_until_unix: 10_200,
                ..PeerHealth::default()
            },
        );

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);

        let health = state.peer_book.get(&peer).unwrap();
        assert_eq!(health.next_retry_unix, 10_000);
        assert_eq!(health.suppressed_until_unix, 10_000);
        assert_eq!(state.peer_zero_since_unix, Some(10_000));
        assert_eq!(state.peer_min_target_missed_total, 1);
        assert_eq!(state.peer_cooldown_bypassed_for_connectivity_total, 1);
    }

    #[test]
    fn cooldown_floor_preserves_minimum_useful_private_topology() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-a".into()],
            ..InnerState::default()
        };
        for peer in ["peer-a", "peer-b", "peer-c"] {
            state.peer_book.insert(
                peer.into(),
                PeerHealth {
                    connected: false,
                    next_retry_unix: 5_100,
                    suppressed_until_unix: 5_200,
                    ..PeerHealth::default()
                },
            );
        }

        enforce_connectivity_aware_cooldown_floor(&mut state, 5_000);

        let released = state
            .peer_book
            .values()
            .filter(|health| {
                health.next_retry_unix == 5_000 && health.suppressed_until_unix == 5_000
            })
            .count();
        assert_eq!(released, 2);
        assert_eq!(state.peer_cooldown_bypassed_for_connectivity_total, 2);
    }

    #[test]
    fn rate_limit_flag_does_not_permanently_block_first_peer_reconnect() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-a".into()],
            ..InnerState::default()
        };
        state.peer_book.insert(
            "peer-a".into(),
            PeerHealth {
                connected: false,
                last_rate_limited_unix: Some(9_999),
                next_retry_unix: 10_050,
                ..PeerHealth::default()
            },
        );

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);

        let health = state.peer_book.get("peer-a").unwrap();
        assert_eq!(health.next_retry_unix, 10_000);
        assert_eq!(health.last_rate_limited_unix, None);
        assert_eq!(state.peer_reconnect_suppressed_by_rate_limit_total, 1);
    }

    #[test]
    fn private_rehearsal_recovers_from_peer_zero_after_connection() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-a".into()],
            ..InnerState::default()
        };
        state.peer_book.insert(
            "peer-a".into(),
            PeerHealth {
                connected: false,
                ..PeerHealth::default()
            },
        );
        enforce_connectivity_aware_cooldown_floor(&mut state, 1_000);
        assert!(state.peer_zero_since_unix.is_some());
        state.active_connections.insert("peer-a".into(), 1);
        state.peer_book.get_mut("peer-a").unwrap().connected = true;
        enforce_connectivity_aware_cooldown_floor(&mut state, 1_010);
        assert_eq!(state.peer_zero_since_unix, None);
        assert_eq!(state.peer_zero_reconnect_success_total, 0);
    }

    #[test]
    fn connectivity_floor_counts_zero_peer_bootnode_handoff_once() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);
        enforce_connectivity_aware_cooldown_floor(&mut state, 10_001);

        assert_eq!(state.peer_zero_reconnect_attempt_total, 1);
        assert!(state
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(
            state.bootnode_next_redial_at.get(&peer.to_string()),
            Some(&10_001)
        );
    }

    #[test]
    fn zero_peer_success_requires_pending_attempt() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();

        handle_connection_established(&inner, &mut pending, &peer, "outbound");

        let guard = inner.lock().unwrap();
        assert_eq!(guard.peer_zero_reconnect_attempt_total, 0);
        assert_eq!(guard.peer_zero_reconnect_success_total, 0);
    }

    #[test]
    fn zero_peer_attempt_increments_when_isolated_with_bootnode() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        let inner = Arc::new(Mutex::new(state));

        record_bootnode_reconnect_schedule(&inner, &peer, 10_000);

        let guard = inner.lock().unwrap();
        assert_eq!(guard.peer_zero_reconnect_attempt_total, 1);
        assert!(guard
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(guard.peer_zero_reconnect_success_total, 0);
    }

    #[test]
    fn zero_peer_dial_failure_clears_pending_without_success() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.peer_zero_reconnect_pending.insert(peer.to_string());
        state.pending_bootnode_dials.insert(peer.to_string());
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        pending.insert(peer);

        assert!(handle_outgoing_connection_error(
            &inner,
            &mut pending,
            &peer,
            "dial failed"
        ));

        let guard = inner.lock().unwrap();
        assert!(!guard
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(guard.peer_zero_reconnect_success_total, 0);
        assert_eq!(
            guard.last_peer_reconnect_blocked_reason.as_deref(),
            Some("dial_failed")
        );
    }

    #[test]
    fn peer_zero_transient_connection_established_waits_for_fresh_status_success() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.peer_zero_reconnect_pending.insert(peer.to_string());
        state.peer_zero_reconnect_attempt_total = 1;
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();

        handle_connection_established(&inner, &mut pending, &peer, "outbound");

        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.peer_zero_reconnect_success_total, 0);
            assert!(guard
                .peer_zero_reconnect_pending
                .contains(&peer.to_string()));
        }

        inner
            .lock()
            .unwrap()
            .peer_book
            .entry(peer.to_string())
            .or_default()
            .connected = true;
        enforce_connectivity_aware_cooldown_floor(&mut inner.lock().unwrap(), 10_010);

        let guard = inner.lock().unwrap();
        assert_eq!(guard.peer_zero_reconnect_success_total, 1);
        assert!(!guard
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
    }

    #[test]
    fn peer_zero_reconnect_pending_keeps_redial_active_without_duplicate_attempt() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.peer_zero_reconnect_pending.insert(peer.to_string());

        state.peer_zero_reconnect_attempt_total = 1;

        assert!(should_force_bootnode_redial_for_peer(
            &state,
            &peer.to_string()
        ));
        let inner = Arc::new(Mutex::new(state));
        record_bootnode_reconnect_schedule(&inner, &peer, 10_000);
        record_bootnode_reconnect_schedule(&inner, &peer, 10_001);
        assert_eq!(
            inner.lock().unwrap().peer_zero_reconnect_attempt_total,
            1,
            "pending zero-peer recovery must not count duplicate attempts"
        );
    }

    #[test]
    fn peer_zero_keepalive_timeout_while_isolated_rearms_reconnect() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        state.active_connections.insert(peer.to_string(), 1);
        state.peer_zero_reconnect_pending.insert(peer.to_string());
        state.peer_zero_reconnect_attempt_total = 1;
        let inner = Arc::new(Mutex::new(state));
        let mut pending = HashSet::new();
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();

        assert!(handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer,
            "swarm-connection-closed:Some(KeepAliveTimeout)".into(),
            "outbound"
        ));

        let guard = inner.lock().unwrap();
        let scheduled = guard.bootnode_next_redial_at[&peer.to_string()];
        assert!(scheduled <= now_unix());
        assert!(guard.peer_zero_since_unix.is_some());
        assert!(guard
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(guard.peer_zero_reconnect_success_total, 0);
        assert!(next_redial.get(&peer).copied().unwrap_or(u64::MAX) <= now_unix());
    }

    #[test]
    fn peer_zero_configured_bootnode_schedules_real_reconnect_due() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };

        enforce_connectivity_aware_cooldown_floor(&mut state, 42);

        assert_eq!(
            state.bootnode_next_redial_at.get(&peer.to_string()),
            Some(&42)
        );
        assert!(should_force_bootnode_redial_for_peer(
            &state,
            &peer.to_string()
        ));
    }

    #[test]
    fn zero_peer_without_configured_peers_sets_blocked_reason() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);

        assert_eq!(state.peer_zero_reconnect_attempt_total, 0);
        assert_eq!(
            state.last_peer_reconnect_blocked_reason.as_deref(),
            Some("no_configured_peers")
        );
    }

    #[test]
    fn peer_below_target_schedules_bootnode_reconnect_above_one_peer() {
        let key_a = identity::Keypair::generate_ed25519();
        let key_b = identity::Keypair::generate_ed25519();
        let peer_a = PeerId::from(key_a.public());
        let peer_b = PeerId::from(key_b.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![
                format!("/ip4/127.0.0.1/tcp/1/p2p/{peer_a}"),
                format!("/ip4/127.0.0.1/tcp/2/p2p/{peer_b}"),
            ],
            ..InnerState::default()
        };
        state.active_connections.insert(peer_a.to_string(), 1);
        state.connected_peers = vec![peer_a.to_string()];
        state.peer_book.insert(
            peer_a.to_string(),
            PeerHealth {
                connected: true,
                chain_id_compatible: true,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            peer_b.to_string(),
            PeerHealth {
                connected: false,
                next_retry_unix: 20_000,
                suppressed_until_unix: 20_000,
                ..PeerHealth::default()
            },
        );

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);

        assert_eq!(private_rehearsal_min_useful_peer_target(&state), 2);
        assert!(state
            .bootnode_next_redial_at
            .contains_key(&peer_b.to_string()));
        assert_eq!(state.peer_min_target_reconnect_attempt_total, 1);
        assert_eq!(
            state.peer_below_target_blocked_reason.as_deref(),
            Some("bootnode_redial_scheduled")
        );
    }

    #[test]
    fn five_node_two_miner_style_topology_floor_does_not_leave_two_nodes_isolated() {
        let mut nodes = Vec::new();
        for node_idx in 0..5 {
            let mut state = InnerState {
                mode: P2P_MODE_LIBP2P_REAL.into(),
                bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-0".into()],
                ..InnerState::default()
            };
            for peer_idx in 0..5 {
                if peer_idx != node_idx {
                    state.peer_book.insert(
                        format!("peer-{peer_idx}"),
                        PeerHealth {
                            connected: false,
                            next_retry_unix: 50_300,
                            suppressed_until_unix: 50_300,
                            ..PeerHealth::default()
                        },
                    );
                }
            }
            enforce_connectivity_aware_cooldown_floor(&mut state, 50_000);
            nodes.push(state);
        }

        assert!(nodes.iter().all(|state| {
            state
                .peer_book
                .values()
                .filter(|health| health.next_retry_unix <= 50_000)
                .count()
                >= 2
        }));
    }

    #[test]
    fn is_valid_peer_id_rejects_multiaddr_values() {
        assert!(!is_valid_peer_id("/ip4/127.0.0.1/tcp/19080/p2p/12D3KooW"));
    }
    #[test]
    fn bootnode_inbound_connection_is_counted_as_connected_peer() {
        let inner = Arc::new(Mutex::new(InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        }));
        let mut pending = HashSet::new();
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());

        handle_connection_established(&inner, &mut pending, &peer, "inbound");

        let mut guard = inner.lock().unwrap();
        refresh_connected_peers_from_health(&mut guard);
        assert!(guard.connected_peers.contains(&peer.to_string()));
        assert_eq!(
            guard.active_connections.get(&peer.to_string()).copied(),
            Some(1)
        );
    }

    #[test]
    fn peer_accounting_detects_asymmetric_zero_peer_state() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        state.active_connections.insert("peer-a".into(), 1);
        state.peer_connection_final_state.insert(
            "peer-a".into(),
            PeerConnectionFinalState {
                peer_id: "peer-a".into(),
                direction: "inbound".into(),
                state: "connected".into(),
                active_connections: 1,
                last_event_unix: Some(1_000),
                last_error: None,
                last_disconnect_reason: None,
            },
        );
        let (diagnostics, inbound_unaccounted, bootnode_mismatch, _) =
            connectivity_accounting_diagnostics(&mut state);
        assert_eq!(inbound_unaccounted, 1);
        assert!(!bootnode_mismatch);
        assert!(diagnostics
            .iter()
            .any(|item| item.starts_with("peer_reports_connected_to_us_but_local_zero_peers")));
        assert!(diagnostics
            .iter()
            .any(|item| item.starts_with("inbound_connection_accepted_but_not_counted")));
    }

    #[test]
    fn bootnode_peer_accounting_mismatch_detected_when_clients_connected_but_root_zero() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-a".into()],
            bootstrap_connected_peer_ids: vec!["peer-client".into()],
            ..InnerState::default()
        };
        state.connected_peers.clear();
        let (diagnostics, _, bootnode_mismatch, _) =
            connectivity_accounting_diagnostics(&mut state);
        assert!(bootnode_mismatch);
        assert!(diagnostics
            .iter()
            .any(|item| item == "bootnode_peer_accounting_mismatch"));
    }

    #[test]
    fn node_at_genesis_with_configured_bootnode_remains_recovery_active() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);

        assert!(state.peer_zero_since_unix.is_some());
        assert!(state
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(state.peer_zero_reconnect_attempt_total, 1);
        assert_eq!(state.peer_zero_reconnect_success_total, 0);
        assert!(should_force_bootnode_redial_for_peer(
            &state,
            &peer.to_string()
        ));
    }

    #[test]
    fn reconnect_success_does_not_clear_recovery_if_peer_count_returns_to_zero() {
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            bootnodes_configured: vec![format!("/ip4/127.0.0.1/tcp/1/p2p/{peer}")],
            ..InnerState::default()
        };
        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);
        state.active_connections.insert(peer.to_string(), 1);
        state.connected_peers = vec![peer.to_string()];
        enforce_connectivity_aware_cooldown_floor(&mut state, 10_010);
        assert_eq!(state.peer_zero_reconnect_success_total, 1);
        assert!(state.peer_zero_since_unix.is_none());

        state.active_connections.clear();
        state.connected_peers.clear();
        enforce_connectivity_aware_cooldown_floor(&mut state, 10_020);

        assert!(state.peer_zero_since_unix.is_some());
        assert!(state
            .peer_zero_reconnect_pending
            .contains(&peer.to_string()));
        assert_eq!(state.peer_zero_reconnect_success_total, 1);
        assert_eq!(state.peer_zero_reconnect_attempt_total, 2);
    }

    #[test]
    fn bootnode_with_no_outbound_configured_peers_is_valid_when_inbound_counted() {
        let inner = Arc::new(Mutex::new(InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            listening: vec!["/ip4/127.0.0.1/tcp/19080".into()],
            ..InnerState::default()
        }));
        let mut pending = HashSet::new();
        let key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(key.public());

        handle_connection_established(&inner, &mut pending, &peer, "inbound");

        let mut state = inner.lock().unwrap();
        refresh_connected_peers_from_health(&mut state);
        let (diagnostics, inbound_unaccounted, bootnode_mismatch, inbound_counted) =
            connectivity_accounting_diagnostics(&mut state);
        assert_eq!(inbound_unaccounted, 0);
        assert!(!bootnode_mismatch);
        assert_eq!(inbound_counted, 1);
        assert!(state.bootnodes_configured.is_empty());
        assert!(diagnostics
            .iter()
            .any(|item| item == "bootnode_inbound_peers_counted:1"));
        assert!(!diagnostics
            .iter()
            .any(|item| item.contains("no_configured_peers")));
        assert!(!diagnostics
            .iter()
            .any(|item| item.starts_with("private_topology_below_min_connected_peers")));
    }

    #[test]
    fn five_node_private_profile_fails_when_bootnode_peer_count_zero_after_grace() {
        let mut bootnode = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            listening: vec!["/ip4/127.0.0.1/tcp/19080".into()],
            ..InnerState::default()
        };
        for peer_idx in 1..5 {
            bootnode.peer_book.insert(
                format!("peer-{peer_idx}"),
                PeerHealth {
                    chain_id_compatible: true,
                    ..PeerHealth::default()
                },
            );
        }

        enforce_connectivity_aware_cooldown_floor(&mut bootnode, 10_000);
        let (diagnostics, _, _, inbound_counted) =
            connectivity_accounting_diagnostics(&mut bootnode);

        assert_eq!(inbound_counted, 0);
        assert!(diagnostics
            .iter()
            .any(|item| item == "bootnode_root_no_inbound_peers_counted"));
        assert!(diagnostics
            .iter()
            .any(|item| item
                .starts_with("private_topology_below_min_connected_peers:connected=0,min=")));
    }

    #[test]
    fn five_node_private_profile_passes_topology_when_bootnode_counts_inbound_peers() {
        let inner = Arc::new(Mutex::new(InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            listening: vec!["/ip4/127.0.0.1/tcp/19080".into()],
            ..InnerState::default()
        }));
        let mut pending = HashSet::new();
        let peers = (0..2)
            .map(|_| {
                let key = identity::Keypair::generate_ed25519();
                PeerId::from(key.public())
            })
            .collect::<Vec<_>>();
        for peer in &peers {
            handle_connection_established(&inner, &mut pending, peer, "inbound");
        }

        let mut bootnode = inner.lock().unwrap();
        refresh_connected_peers_from_health(&mut bootnode);
        let (diagnostics, _, mismatch, inbound_counted) =
            connectivity_accounting_diagnostics(&mut bootnode);

        assert!(!mismatch);
        assert_eq!(inbound_counted, 2);
        assert_eq!(bootnode.connected_peers.len(), 2);
        assert!(diagnostics
            .iter()
            .any(|item| item == "bootnode_inbound_peers_counted:2"));
        assert!(!diagnostics
            .iter()
            .any(|item| item.starts_with("private_topology_below_min_connected_peers")));
    }

    #[test]
    fn bootnode_root_private_profile_reports_topology_degraded_without_inbound_peers() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            listening: vec!["/ip4/127.0.0.1/tcp/19080".into()],
            ..InnerState::default()
        };

        enforce_connectivity_aware_cooldown_floor(&mut state, 10_000);
        let (diagnostics, inbound_unaccounted, bootnode_mismatch, _) =
            connectivity_accounting_diagnostics(&mut state);

        assert_eq!(inbound_unaccounted, 0);
        assert!(!bootnode_mismatch);
        assert_eq!(
            state.last_peer_reconnect_blocked_reason.as_deref(),
            Some("bootnode_root_no_inbound_peers_counted")
        );
        assert!(diagnostics
            .iter()
            .any(|item| item == "bootnode_root_no_inbound_peers_counted"));
        assert!(diagnostics
            .iter()
            .any(|item| item.starts_with("private_topology_below_min_connected_peers")));
    }
    #[test]
    fn identity_restart_same_data_dir_keeps_peer_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_p2p_identity_path(dir.path());
        let first = load_or_create_identity(Some(&path)).unwrap();
        let first_peer = first.keypair.public().to_peer_id();
        assert!(first.created_new);
        let second = load_or_create_identity(Some(&path)).unwrap();
        assert!(second.loaded_existing);
        assert_eq!(first_peer, second.keypair.public().to_peer_id());
    }

    #[test]
    fn identity_explicit_file_restart_keeps_peer_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("explicit.key");
        let first = load_or_create_identity(Some(&path)).unwrap();
        let second = load_or_create_identity(Some(&path)).unwrap();
        assert_eq!(
            first.keypair.public().to_peer_id(),
            second.keypair.public().to_peer_id()
        );
    }

    #[test]
    fn identity_different_data_dirs_produce_different_peer_ids() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ka = load_or_create_identity(Some(&default_p2p_identity_path(a.path()))).unwrap();
        let kb = load_or_create_identity(Some(&default_p2p_identity_path(b.path()))).unwrap();
        assert_ne!(
            ka.keypair.public().to_peer_id(),
            kb.keypair.public().to_peer_id()
        );
    }

    #[test]
    fn identity_corrupted_file_fails_without_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_p2p_identity_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not-a-libp2p-key").unwrap();
        let err = load_or_create_identity(Some(&path))
            .unwrap_err()
            .to_string();
        assert!(err.contains("refusing to generate replacement"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"not-a-libp2p-key");
    }

    #[test]
    fn header_sync_uses_reserved_recovery_rate_classes() {
        let get_headers = NetworkMessage::GetHeaders {
            chain_id: "testnet".into(),
            locator: Vec::new(),
            stop_hash: None,
            limit: 128,
            request_id: None,
            requested_peer_id: None,
        };
        let headers = NetworkMessage::Headers {
            chain_id: "testnet".into(),
            headers: Vec::new(),
            request_id: None,
            requested_peer_id: None,
        };
        assert_eq!(
            classify_network_message(&get_headers),
            MessageClass::RecoveryRequest
        );
        assert_eq!(
            classify_network_message(&headers),
            MessageClass::RecoveryResponse
        );
    }

    #[test]
    fn rate_limit_separates_gossip_from_reserved_recovery_classes() {
        let mut state = InnerState::default();
        let peer = "peer-recovery";
        for _ in 0..PEER_MAX_INBOUND_MESSAGES_PER_WINDOW {
            assert!(admit_peer_inbound_message(
                &mut state,
                Some(peer),
                10,
                MessageClass::Gossip,
                "InvBlock",
                None,
            ));
        }
        assert!(!admit_peer_inbound_message(
            &mut state,
            Some(peer),
            10,
            MessageClass::Gossip,
            "InvBlock",
            None,
        ));
        assert!(state
            .peer_book
            .get(peer)
            .unwrap()
            .last_rate_limited_unix
            .is_some());

        let mut recovery_state = InnerState::default();
        for _ in 0..PEER_MAX_INBOUND_MESSAGES_PER_WINDOW {
            assert!(admit_peer_inbound_message(
                &mut recovery_state,
                Some(peer),
                10,
                MessageClass::RecoveryResponse,
                "BlockData",
                Some(true),
            ));
        }
        assert_eq!(recovery_state.peer_message_rate_limited_count, 0);
        assert!(recovery_state
            .peer_book
            .get(peer)
            .unwrap()
            .last_rate_limited_unix
            .is_none());
    }

    #[test]
    fn rate_limited_requested_blockdata_is_delayed_not_health_penalized() {
        let mut state = InnerState::default();
        let peer = "peer-requested-blockdata";
        for _ in 0..(PEER_MAX_INBOUND_MESSAGES_PER_WINDOW * 3) {
            assert!(admit_peer_inbound_message(
                &mut state,
                Some(peer),
                20,
                MessageClass::RecoveryResponse,
                "BlockData",
                Some(true),
            ));
        }
        assert!(!admit_peer_inbound_message(
            &mut state,
            Some(peer),
            20,
            MessageClass::RecoveryResponse,
            "BlockData",
            Some(true),
        ));
        assert_eq!(state.recovery_queue_delayed_total, 1);
        assert_eq!(state.requested_blockdata_rate_limited_total, 1);
        assert_eq!(state.unsolicited_blockdata_rate_limited_total, 0);
        assert_eq!(
            state
                .message_rate_limited_total
                .get("class=recovery_response,kind=BlockData")
                .copied(),
            Some(1)
        );
        assert!(state
            .peer_book
            .get(peer)
            .unwrap()
            .last_rate_limited_unix
            .is_none());
        assert!(!state.peer_health_penalty_total.contains_key("rate_limited"));
    }

    fn tip_inventory_for_test(generation: u64, observed_at_unix: u64) -> TipInventoryStatus {
        TipInventoryStatus {
            chain_id: "test-chain".to_string(),
            selected_tip: Some(format!("selected-{generation}")),
            selected_height: Some(600 + generation),
            selected_blue_score: Some(700 + generation),
            ordered_dag_tip: Some(format!("ordered-{generation}")),
            state_root_digest: Some(format!("state-{generation}")),
            observed_at_unix,
            inventory_generation: generation,
        }
    }

    #[test]
    fn remote_tip_inventory_replaces_by_generation_then_freshness() {
        let mut state = InnerState {
            chain_id: "test-chain".to_string(),
            ..InnerState::default()
        };
        state.active_connections.insert("peer-a".to_string(), 1);

        assert!(note_remote_tip_inventory(
            &mut state,
            "peer-a",
            tip_inventory_for_test(1, 10),
            10,
            "Tips"
        ));
        assert!(!note_remote_tip_inventory(
            &mut state,
            "peer-a",
            tip_inventory_for_test(1, 9),
            11,
            "Tips"
        ));
        assert!(note_remote_tip_inventory(
            &mut state,
            "peer-a",
            tip_inventory_for_test(1, 12),
            12,
            "Tips"
        ));
        assert_eq!(
            state
                .remote_selected_tip_inventory
                .get("peer-a")
                .unwrap()
                .status
                .selected_tip
                .as_deref(),
            Some("selected-1")
        );
        assert!(note_remote_tip_inventory(
            &mut state,
            "peer-a",
            tip_inventory_for_test(2, 11),
            13,
            "Tips"
        ));
        let status = &state.remote_selected_tip_inventory["peer-a"].status;
        assert_eq!(status.inventory_generation, 2);
        assert_eq!(status.selected_height, 602);
    }

    #[test]
    fn remote_tip_inventory_prune_removes_disconnected_expired_and_wrong_chain() {
        let mut state = InnerState {
            chain_id: "test-chain".to_string(),
            ..InnerState::default()
        };
        state.active_connections.insert("connected".to_string(), 1);
        state.active_connections.insert("expired".to_string(), 1);
        assert!(note_remote_tip_inventory(
            &mut state,
            "connected",
            tip_inventory_for_test(1, 100),
            100,
            "Tips"
        ));
        assert!(note_remote_tip_inventory(
            &mut state,
            "expired",
            tip_inventory_for_test(1, 100),
            100,
            "Tips"
        ));
        assert!(note_remote_tip_inventory(
            &mut state,
            "disconnected",
            tip_inventory_for_test(1, 100),
            100,
            "Tips"
        ));
        let mut wrong_chain = tip_inventory_for_test(2, 100);
        wrong_chain.chain_id = "other-chain".to_string();
        assert!(!note_remote_tip_inventory(
            &mut state,
            "wrong-chain",
            wrong_chain,
            100,
            "Tips"
        ));

        prune_remote_tip_inventory(&mut state, 100 + TIP_INVENTORY_TTL_SECS + 1);
        assert!(state.remote_selected_tip_inventory.is_empty());
    }
